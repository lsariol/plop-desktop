//! The account's tags: what the person does with them, and lining them up with the server.

pub(crate) mod rules;

use std::collections::HashMap;

use plop_protocol::Id;
use plop_protocol::limits::MAX_TAG_LENGTH;

use crate::account::Session;
use crate::engine::Core;
use crate::error::{Error, Result};
use crate::store::now;
use crate::tags::rules::{Change, List, clean, fold};
use crate::view::{MOST_TAGS, Notice, Tag, TagChange, TagColor};

/// How many quick tags there are, unless more are pinned.
const QUICK: usize = 3;
const MOST_QUICK: usize = 6;
/// A use of a tag counts half as much after this long.
const HALF_LIFE: f64 = 14.0 * 24.0 * 3600.0;
const SUGGESTIONS: usize = 8;
/// The protocol's limit for one request.
const CHANGES_AT_ONCE: usize = 100;

const COLORS: [(&str, TagColor); 8] = [
    ("red", TagColor::Red),
    ("orange", TagColor::Orange),
    ("yellow", TagColor::Yellow),
    ("green", TagColor::Green),
    ("teal", TagColor::Teal),
    ("blue", TagColor::Blue),
    ("purple", TagColor::Purple),
    ("pink", TagColor::Pink),
];

fn color(name: &str) -> Option<TagColor> {
    let known = COLORS.iter().find(|(known, _)| *known == name);
    known.map(|(_, color)| *color)
}

fn color_name(color: TagColor) -> String {
    let known = COLORS.iter().find(|(_, known)| *known == color);
    known.map_or("", |(name, _)| name).to_owned()
}

// Reading

/// Every live tag, by name.
pub(crate) fn all(core: &Core) -> Result<Vec<Tag>> {
    let list = core.store.tag_list()?;
    let counts: HashMap<Id, u64> = core.store.tag_counts()?.into_iter().collect();
    let live = list.live().map(|(id, tag)| Tag {
        id: *id,
        name: tag.name.clone(),
        color: tag.color.as_deref().and_then(color),
        pinned: tag.pinned,
        count: counts.get(id).copied().unwrap_or(0),
    });
    let mut tags: Vec<Tag> = live.collect();
    tags.sort_by_cached_key(|tag| (fold(&tag.name), tag.name.clone()));
    Ok(tags)
}

/// All tags, the most used first. Old uses count for less and less.
fn by_use(core: &Core, now: i64) -> Result<Vec<Tag>> {
    let mut tags = all(core)?;
    let mut uses: HashMap<Id, f64> = HashMap::new();
    for (tag, at) in core.store.tag_uses()? {
        let age = (now - at).max(0) as f64;
        *uses.entry(tag).or_default() += (-age / HALF_LIFE).exp2();
    }
    let used = |tag: &Tag| uses.get(&tag.id).copied().unwrap_or(0.0);
    tags.sort_by(|a, b| used(b).total_cmp(&used(a)));
    Ok(tags)
}

/// The pinned tags by name, then the most used, until there are three.
pub(crate) fn quick(core: &Core) -> Result<Vec<Tag>> {
    let mut quick = all(core)?;
    quick.retain(|tag| tag.pinned);
    quick.truncate(MOST_QUICK);
    if quick.len() < QUICK {
        let more = by_use(core, now())?.into_iter().filter(|tag| !tag.pinned);
        quick.extend(more.take(QUICK - quick.len()));
    }
    Ok(quick)
}

/// Tags whose name begins with what was typed, then those with a word that does, then those that
/// have it anywhere. The most used come first in each group.
pub(crate) fn suggest(core: &Core, typed: &str) -> Result<Vec<Tag>> {
    let typed = fold(&clean(typed));
    let rank = |tag: &Tag| {
        let name = fold(&tag.name);
        if name.starts_with(&typed) {
            Some(0)
        } else if name.split(' ').any(|word| word.starts_with(&typed)) {
            Some(1)
        } else {
            name.contains(&typed).then_some(2)
        }
    };
    let tags = by_use(core, now())?.into_iter();
    let mut fitting: Vec<(i32, Tag)> = tags.filter_map(|t| Some((rank(&t)?, t))).collect();
    fitting.sort_by_key(|(rank, _)| *rank);
    let best = fitting.into_iter().take(SUGGESTIONS);
    Ok(best.map(|(_, tag)| tag).collect())
}

// What the person does

/// Applies a change here at once, and tells the server as soon as it can be reached.
fn change(core: &Core, change: &Change) -> Result<()> {
    core.store.change_tags(change)?;
    core.show_tags()?;
    hand_in(core);
    Ok(())
}

/// Makes sure the server hears of new changes.
pub(crate) fn hand_in(core: &Core) {
    if let Ok(session) = core.session() {
        session.work.tags();
    }
}

fn check_name(name: &str) -> Result<String> {
    let name = clean(name);
    match name.chars().count() {
        0 => Err(Error::refused("Give the tag a name.")),
        1..=MAX_TAG_LENGTH => Ok(name),
        _ => Err(Error::refused(format!(
            "A tag's name has at most {MAX_TAG_LENGTH} characters. Make it shorter."
        ))),
    }
}

fn live(list: &List, tag: &Id) -> Result<Id> {
    let live = list.live_id(tag);
    live.ok_or_else(|| Error::refused("That tag isn't there any more."))
}

pub(crate) fn create(core: &Core, name: &str, color: Option<TagColor>) -> Result<Id> {
    let name = check_name(name)?;
    let list = core.store.tag_list()?;
    if let Some(there) = list.named(&name) {
        return Ok(there);
    }
    if list.live().count() >= MOST_TAGS {
        return Err(Error::refused(format!(
            "There's room for {MOST_TAGS} tags. Delete or merge some first."
        )));
    }
    let id = Id::random();
    let create = Change::Create {
        id,
        name,
        color: color.map(color_name),
        pinned: false,
    };
    change(core, &create)?;
    Ok(id)
}

pub(crate) fn edit(core: &Core, tag: &Id, what: TagChange) -> Result<()> {
    let list = core.store.tag_list()?;
    let id = live(&list, tag)?;
    let (mut name, mut color, mut pinned) = (None, None, None);
    match what {
        TagChange::Name(new) => {
            let new = check_name(&new)?;
            if let Some(other) = list.named(&new).filter(|other| *other != id) {
                return Err(Error::TagExists {
                    name: new,
                    tag: other,
                });
            }
            name = Some(new);
        }
        TagChange::Color(new) => color = Some(new.map(color_name)),
        TagChange::Pinned(new) => pinned = Some(new),
    }
    let edit = Change::Edit {
        id,
        name,
        color,
        pinned,
    };
    change(core, &edit)
}

pub(crate) fn merge(core: &Core, tag: &Id, into: &Id) -> Result<()> {
    let list = core.store.tag_list()?;
    let (id, into) = (live(&list, tag)?, live(&list, into)?);
    if id == into {
        return Err(Error::refused("A tag can't be merged into itself."));
    }
    change(core, &Change::Merge { id, into })
}

/// Deleting one that's gone already is fine.
pub(crate) fn delete(core: &Core, tag: &Id) -> Result<()> {
    match core.store.tag_list()?.live_id(tag) {
        Some(id) => change(core, &Change::Delete { id }),
        None => Ok(()),
    }
}

// The server

/// Hands in what changed here, then takes in what changed elsewhere. Only one may run at a time,
/// so changes reach the server in order.
pub(crate) async fn sync(core: &Core, session: &Session) -> Result<()> {
    let mut is_handed_in = false;
    loop {
        // Asked for first, since a server that was set back would take a change of a tag it lost
        // for a change of a tag that was deleted.
        let known = core.store.tags_revision()?;
        let found = session.api.tags(known).await?;
        if known.is_some_and(|known| found.revision < known) {
            core.store.start_tags_over()?;
            is_handed_in = false;
        } else if !is_handed_in && !core.store.unheard_changes(0, 1)?.is_empty() {
            hand_in_all(core, session).await?;
            is_handed_in = true;
        } else {
            let is_news = core
                .store
                .hear_tags(found.revision, found.complete, &found.tags)?;
            return if is_news { core.show_tags() } else { Ok(()) };
        }
    }
}

async fn hand_in_all(core: &Core, session: &Session) -> Result<()> {
    let mut from = 0;
    loop {
        let sent = core.store.unheard_changes(from, CHANGES_AT_ONCE)?;
        let Some((last, _)) = sent.last() else {
            return Ok(());
        };
        let changes: Vec<&Change> = sent.iter().map(|(_, change)| change).collect();
        let answers = session.api.change_tags(&changes).await?;
        let heard = core.store.hear_answers(&sent, &answers)?;
        if heard.changed {
            core.show_tags()?;
        }
        for (tag, name, existing) in heard.not_renamed {
            core.tell(Notice::TagNotRenamed {
                tag,
                name,
                existing,
            });
        }
        for name in heard.no_room {
            core.tell(Notice::TagsFull { name });
        }
        from = heard.again.unwrap_or(last + 1);
    }
}

/// Whether the server's list is newer than this one.
pub(crate) fn is_news(core: &Core, revision: i64) -> bool {
    let known = core.store.tags_revision().ok().flatten();
    known.is_none_or(|known| known < revision)
}
