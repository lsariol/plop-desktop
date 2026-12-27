//! The library: reading it, and what the person does with its items.

use std::sync::{Arc, Weak};
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use plop_protocol::Id;
use tokio::sync::Notify;

use crate::engine::{Backoff, Core, blocking};
use crate::error::{Error, Result, disk_words};
use crate::recycling::{InUse, move_to_bin};
use crate::store::{StoredTransfer, now};
use crate::view::{
    Choices, Cursor, Day, Event, ItemDetails, LeftAlone, LibraryChange, MissingFile, Page, Query,
    Transfer,
};

/// The most items a page has.
const LONGEST_PAGE: usize = 500;
/// How often what's too old is looked for.
const TIDY_AGAIN: Duration = Duration::from_secs(6 * 3600);
const DAY: i64 = 24 * 3600;
/// How many deleted items are told of at once.
const AT_ONCE: usize = 50;
const NOT_OVER: &str = "It's still on its way. Wait until it's over, or cancel it first.";

// Reading

pub(crate) fn page(
    core: &Core,
    query: &Query,
    after: Option<Cursor>,
    limit: usize,
) -> Result<Page> {
    let limit = limit.clamp(1, LONGEST_PAGE);
    let (items, next) = core.store.find_items(query, after, limit)?;
    Ok(Page { items, next })
}

pub(crate) fn days(core: &Core, query: &Query) -> Result<Vec<Day>> {
    let times = core.store.item_times(query)?;
    Ok(by_day(&times, &TimeZone::system()))
}

/// Counts sorted times by the calendar of a time zone.
fn by_day(times: &[i64], zone: &TimeZone) -> Vec<Day> {
    let mut days: Vec<Day> = Vec::new();
    for at in times {
        let at = Timestamp::from_second(*at).unwrap_or_default();
        let date: Date = at.to_zoned_datetime(zone.clone()).date();
        match days.last_mut() {
            Some(day) if day.date == date => day.count += 1,
            _ => days.push(Day { date, count: 1 }),
        }
    }
    days
}

pub(crate) fn choices(core: &Core) -> Result<Choices> {
    Ok(Choices {
        devices: core.store.device_choices()?,
        formats: core.store.format_choices()?,
    })
}

pub(crate) fn item(core: &Core, id: &Id) -> Result<Option<ItemDetails>> {
    core.store.item_details(id)
}

/// One that can't be looked at, say on a drive that needs a password, isn't called missing.
pub(crate) fn look_for_files(core: &Core, items: &[Id]) -> Result<Vec<MissingFile>> {
    let mut missing = Vec::new();
    for id in items {
        for (position, path) in core.store.paths(id)? {
            let is_missing = match std::fs::metadata(&path) {
                Ok(found) => !found.is_file(),
                Err(error) => is_absent(&error),
            };
            if is_missing {
                missing.push(MissingFile {
                    item: *id,
                    position,
                });
            }
        }
    }
    Ok(missing)
}

pub(crate) fn is_absent(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(error.kind(), NotFound | NotADirectory)
}

// Telling

/// What a transfer's new state means for the library.
pub(crate) fn change(before: Option<&Transfer>, now: &StoredTransfer) -> Option<LibraryChange> {
    let is_item = |t: &Transfer| t.state.is_finished();
    if !is_item(&now.view) {
        return None;
    }
    // One that isn't among the recent ones was there before, unless there's still work to do.
    let was_there = before.map_or(now.settled, is_item);
    if !was_there {
        return Some(LibraryChange {
            added: vec![now.view.id],
            ..LibraryChange::default()
        });
    }
    let shown = |t: &Transfer| {
        let (state, reason) = (t.state, t.reason.clone());
        (
            state,
            reason,
            t.files.clone(),
            t.tags.clone(),
            t.folder.clone(),
            t.also_received_by.clone(),
        )
    };
    let is_same = before.is_some_and(|before| shown(before) == shown(&now.view));
    (!is_same).then(|| changed(vec![now.view.id]))
}

fn changed(items: Vec<Id>) -> LibraryChange {
    LibraryChange {
        changed: items,
        ..LibraryChange::default()
    }
}

pub(crate) fn gone(items: Vec<Id>) -> Event {
    Event::Library(LibraryChange {
        gone: items,
        ..LibraryChange::default()
    })
}

fn tell_changed(core: &Core, items: Vec<Id>) {
    if !items.is_empty() {
        core.emit(Event::Library(changed(items)));
    }
}

/// Tells that items were removed, and that fewer have their tags.
pub(crate) fn tell_gone(core: &Core, items: Vec<Id>) {
    if !items.is_empty() {
        core.emit(gone(items));
        core.emit(Event::Tags);
    }
}

// Leaving no traces

/// Clears the words of what was forgotten out of the database's other files, or has it done soon.
pub(crate) fn clear_traces(core: &Core) {
    if !are_traces_cleared(core) {
        core.traces.notify_one();
    }
}

fn are_traces_cleared(core: &Core) -> bool {
    core.store.clear_traces().unwrap_or_else(|error| {
        tracing::warn!(err = %error.for_log(), "couldn't clear the traces of what was forgotten");
        false
    })
}

/// Clears traces that couldn't be cleared at once, also those of an earlier run that was cut off.
pub(crate) async fn keep_clear(core: Weak<Core>, traces: Arc<Notify>) {
    let Some(mut backoff) = core.upgrade().map(|c| Backoff::new(&c.options.timing)) else {
        return;
    };
    loop {
        traces.notified().await;
        loop {
            tokio::time::sleep(backoff.next()).await;
            let Some(core) = core.upgrade() else { return };
            let clearing = tokio::task::spawn_blocking(move || are_traces_cleared(&core));
            if clearing.await.unwrap_or(false) {
                break;
            }
        }
        backoff.reset();
    }
}

// Changing

pub(crate) fn set_tags(core: &Core, items: &[Id], add: &[Id], remove: &[Id]) -> Result<()> {
    let list = core.store.tag_list()?;
    if add.iter().any(|tag| list.live_id(tag).is_none()) {
        return Err(Error::refused(
            "That tag isn't there any more. Choose another one.",
        ));
    }
    let changed = core.store.set_tags(items, add, remove, now())?;
    if !changed.is_empty() {
        tell_changed(core, changed);
        core.show_tags()?;
    }
    Ok(())
}

pub(crate) fn set_favorite(core: &Core, items: &[Id], on: bool) -> Result<()> {
    tell_changed(core, core.store.set_favorite(items, on)?);
    Ok(())
}

pub(crate) fn set_read(core: &Core, items: &[Id], on: bool) -> Result<()> {
    tell_changed(core, core.store.set_read(items, on)?);
    Ok(())
}

/// Records where a file is now, after it was moved or renamed outside Plop.
pub(crate) fn locate(core: &Core, item: &Id, position: u32, path: &std::path::Path) -> Result<()> {
    let name = path.to_str().and(path.file_name()).and_then(|n| n.to_str());
    // A colon would lead to something hidden behind a file.
    let name = name.filter(|name| path.is_absolute() && !name.contains(':'));
    let name = name.ok_or_else(|| Error::refused("Choose the file itself, by its full path."))?;
    match std::fs::metadata(path) {
        Ok(found) if found.is_file() => {}
        Ok(_) => return Err(Error::refused(format!("\"{name}\" isn't a file."))),
        Err(error) => return Err(Error::disk(path)(error)),
    }
    let saved = core.store.saved(item)?;
    let saved = saved.ok_or_else(|| Error::refused("That isn't in the library any more."))?;
    if !saved.is_finished {
        return Err(Error::refused(NOT_OVER));
    }
    let has_path = |(at, _): &(u32, _)| *at == position;
    if !core.store.paths(item)?.iter().any(has_path) {
        return Err(Error::refused("Plop never saved that file."));
    }
    core.store.locate(item, position, path, name)?;
    core.show(item)?;
    tell_changed(core, vec![*item]);
    Ok(())
}

/// Removes the records of items, and says which are still on their way.
pub(crate) fn forget(core: &Core, items: &[Id]) -> Result<Vec<LeftAlone>> {
    let mut left = Vec::new();
    // One by one what's still on its way, before anything is removed.
    for id in items {
        if core
            .store
            .saved(id)?
            .is_some_and(|saved| !saved.is_finished)
        {
            left.push(LeftAlone {
                item: *id,
                file: None,
                why: NOT_OVER.into(),
            });
        }
    }
    let gone = core.store.forget(items)?;
    if !gone.is_empty() {
        clear_traces(core);
    }
    tell_gone(core, gone);
    Ok(left)
}

/// Moves what Plop saved to the Recycle Bin. An item is forgotten only once all of it is there.
pub(crate) fn delete_files(core: &Core, items: &[Id]) -> Result<Vec<LeftAlone>> {
    let mut in_use = InUse::default();
    let (mut left, mut has_traces) = (Vec::new(), false);
    for some in items.chunks(AT_ONCE) {
        let mut done = Vec::new();
        for id in some {
            let Some(saved) = core.store.saved(id)? else {
                continue;
            };
            // Anew for each, since a send may have been started meanwhile.
            in_use.set(core.store.files_being_sent()?);
            let moved = match saved.is_finished {
                true => move_to_bin(core, id, &saved, &in_use),
                false => Err((None, NOT_OVER.to_owned())),
            };
            match moved {
                // At once, so an item never shows files that are gone, whatever happens next.
                Ok(()) => done.extend(core.store.forget(&[*id])?),
                Err((file, why)) => left.push(LeftAlone {
                    item: *id,
                    file,
                    why,
                }),
            }
        }
        has_traces |= !done.is_empty();
        tell_gone(core, done);
    }
    if has_traces {
        clear_traces(core);
    }
    Ok(left)
}

/// Why a file couldn't be moved, for people.
pub(crate) fn why(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::Unsupported => {
            "There's no Recycle Bin where it is, or it's too large for it. Delete it in File Explorer, then remove the item.".into()
        }
        _ => format!("Disk: {}. Try again later.", disk_words(error)),
    }
}

// Forgetting by age

pub(crate) async fn set_keeps(core: &Arc<Core>, days: Option<u32>) -> Result<()> {
    if days == Some(0) {
        return Err(Error::refused(
            "The library has to keep things for at least a day.",
        ));
    }
    core.set_library_keeps(days)?;
    try_to_tidy(core).await;
    Ok(())
}

/// Forgets what's older than the person wants it kept, after each connection and a few times a day.
pub(crate) async fn keep_tidy(core: Weak<Core>, connected: Arc<Notify>) {
    loop {
        tokio::select! {
            () = tokio::time::sleep(TIDY_AGAIN) => {}
            () = connected.notified() => {}
        }
        let Some(core) = core.upgrade() else { return };
        try_to_tidy(&core).await;
    }
}

async fn try_to_tidy(core: &Arc<Core>) {
    if let Err(error) = tidy(core).await {
        tracing::warn!(err = %error.for_log(), "couldn't forget old items");
    }
}

/// A clock that's far ahead would make everything old, so it's compared with the server's first.
/// Without a connection it waits for the next one.
async fn tidy(core: &Arc<Core>) -> Result<()> {
    let is_wanted = core.library_keeps().is_some() || core.store.has_copies();
    if !is_wanted || !core.is_online() {
        return Ok(());
    }
    let there = core.session()?.api.time().await?;
    if there.is_none_or(|there| there.abs_diff(now()) > DAY.unsigned_abs()) {
        tracing::warn!(
            "nothing is forgotten by age: the server's clock doesn't agree with this PC's"
        );
        return Ok(());
    }
    blocking(core, forget_old).await
}

fn forget_old(core: &Core) -> Result<()> {
    core.store.remove_old_copies()?;
    let Some(days) = core.library_keeps() else {
        return Ok(());
    };
    let moment = now() - i64::from(days) * DAY;
    let old = core.store.items_before(moment)?;
    let forgotten = core.store.forget_old(&old, moment)?;
    if !forgotten.is_empty() {
        tracing::info!(items = forgotten.len(), "forgot items older than wanted");
        clear_traces(core);
    }
    tell_gone(core, forgotten);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_follow_the_calendar_of_the_place() {
        let zone = TimeZone::get("Europe/Berlin").unwrap();
        let at = |text: &str| text.parse::<Timestamp>().unwrap().as_second();
        let times = [
            // The night the clocks go forward: that day has 23 hours.
            at("2026-03-28T22:59:59Z"),
            at("2026-03-28T23:00:00Z"),
            at("2026-03-29T21:59:59Z"),
            at("2026-03-29T22:00:00Z"),
        ];
        let days = by_day(&times, &zone);
        let days: Vec<_> = days.iter().map(|d| (d.date.to_string(), d.count)).collect();
        let want = [("2026-03-28", 1), ("2026-03-29", 2), ("2026-03-30", 1)];
        assert_eq!(days, want.map(|(date, count)| (date.to_owned(), count)));
        assert_eq!(by_day(&[i64::MAX], &zone).len(), 1, "no time breaks it");
    }
}
