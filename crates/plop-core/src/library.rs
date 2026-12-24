//! The library: reading it, and what the person does with its items.

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_protocol::Id;

use crate::engine::Core;
use crate::error::{Error, Result};
use crate::kinds;
use crate::view::{
    Choices, Cursor, Day, Direction, ITEM_FILES, ITEM_LINKS, ITEM_TEXT, Item, ItemDetails,
    ItemFile, MissingFile, Page, Query, Tag, Transfer,
};

fn item_of(transfer: Transfer) -> ItemDetails {
    let text = transfer.text.clone().filter(|text| !text.is_empty());
    let files: Vec<ItemFile> = (0..)
        .zip(transfer.files)
        .map(|(position, file)| ItemFile {
            position,
            kind: kinds::of_file(&file.name, None),
            may_open: file.path.as_deref().is_some_and(kinds::may_open),
            name: file.name,
            size: file.size,
            path: file.path,
        })
        .collect();
    let short = |text: &String| text.chars().take(ITEM_TEXT).collect::<String>();
    let item = Item {
        id: transfer.id,
        direction: transfer.direction,
        peer: transfer.peer,
        peer_name: transfer.peer_name,
        state: transfer.state,
        reason: transfer.reason,
        at: transfer.added_at,
        text_is_cut: text.as_ref().is_some_and(|t| t.chars().count() > ITEM_TEXT),
        links: kinds::links(text.as_deref().unwrap_or_default(), ITEM_LINKS),
        files: files.iter().take(ITEM_FILES).cloned().collect(),
        file_count: files.len() as u32,
        total_bytes: transfer.total_bytes,
        kinds: kinds::of_item(text.as_deref(), files.iter().map(|f| f.kind)),
        text: text.as_ref().map(short),
        tags: vec![],
        favorite: false,
        read: true,
        folder: transfer.folder,
    };
    ItemDetails {
        item,
        text,
        files,
        history: vec![],
    }
}

fn found(core: &Core, query: &Query) -> Result<Vec<ItemDetails>> {
    let is_item = |t: &Transfer| t.direction == Direction::Outgoing || t.state.is_finished();
    let recent = core.store.recent_transfers()?.into_iter();
    let wanted = recent.filter(|t| is_item(t) && query.direction.is_none_or(|d| d == t.direction));
    Ok(wanted.map(item_of).collect())
}

pub(crate) fn page(
    core: &Core,
    query: &Query,
    after: Option<Cursor>,
    limit: usize,
) -> Result<Page> {
    let items = found(core, query)?.into_iter().map(|found| found.item);
    let mut items = items.skip_while(|i| after.is_some_and(|after| i.id != after.id));
    if after.is_some() {
        items.next();
    }
    let items: Vec<Item> = items.by_ref().take(limit).collect();
    let next = items.last().filter(|_| items.len() == limit);
    let next = next.map(|last| Cursor {
        at: last.at,
        id: last.id,
    });
    Ok(Page { items, next })
}

pub(crate) fn count(core: &Core, query: &Query) -> Result<u64> {
    Ok(found(core, query)?.len() as u64)
}

pub(crate) fn days(core: &Core, query: &Query) -> Result<Vec<Day>> {
    let mut days = BTreeMap::new();
    for found in found(core, query)? {
        let at = Timestamp::from_second(found.item.at).unwrap_or_default();
        *days
            .entry(at.to_zoned_datetime(TimeZone::system()).date())
            .or_default() += 1;
    }
    let days = days.into_iter().rev();
    Ok(days.map(|(date, count)| Day { date, count }).collect())
}

pub(crate) fn choices(_: &Core) -> Result<Choices> {
    Ok(Choices::default())
}

pub(crate) fn item(core: &Core, id: &Id) -> Result<Option<ItemDetails>> {
    let found = found(core, &Query::default())?;
    Ok(found.into_iter().find(|found| found.item.id == *id))
}

pub(crate) fn look_for_files(_: &Core, _: &[Id]) -> Result<Vec<MissingFile>> {
    Ok(vec![])
}

pub(crate) fn tags(_: &Core) -> Result<Vec<Tag>> {
    Ok(vec![])
}

pub(crate) fn quick_tags(_: &Core) -> Result<Vec<Tag>> {
    Ok(vec![])
}

pub(crate) fn suggest_tags(_: &Core, _: &str) -> Result<Vec<Tag>> {
    Ok(vec![])
}

pub(crate) fn set_keeps(core: &Core, days: Option<u32>) -> Result<()> {
    if days == Some(0) {
        return Err(Error::refused(
            "The library has to keep things for at least a day.",
        ));
    }
    core.set_library_keeps(days)
}
