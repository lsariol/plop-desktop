//! Tags: the server's list, what it hasn't heard yet, and which items have which.

use std::collections::HashMap;

use plop_protocol::Id;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{Store, blob, fixed, json, optional, to_json};
use crate::api::{Answer, TagRecord, TagState};
use crate::error::{Error, Result};
use crate::tags::rules::{Change, Known, List, fit, key};

/// The revision of the server's list this device has.
const REVISION: &str = "tags_revision";
/// Tags the person was told there's no room for.
const NO_ROOM: &str = "tags_without_room";

/// A change the server hasn't heard yet, by its number.
pub(crate) type Unheard = (i64, Change);

/// What came of the server's answers.
#[derive(Debug, Default)]
pub(crate) struct Heard {
    pub changed: bool,
    /// Send from this change on again: it was about a tag that means another one now.
    pub again: Option<i64>,
    /// Renames that were undone, and the tag that has the name.
    pub not_renamed: Vec<(Id, String, Id)>,
    /// New tags the account has no room for, told once each.
    pub no_room: Vec<String>,
}

impl Store {
    pub fn tag_list(&self) -> Result<List> {
        read_list(&*self.reader()?)
    }

    /// How many items have each live tag.
    pub fn tag_counts(&self) -> Result<Vec<(Id, u64)>> {
        let db = self.reader()?;
        let mut query = db.prepare_cached(
            "SELECT g.stands_for, count(DISTINCT i.item)
             FROM item_tags i JOIN tags g ON g.id = i.tag
             WHERE g.stands_for IS NOT NULL GROUP BY g.stands_for",
        )?;
        let read = |row: &Row<'_>| Ok((fixed(row, 0)?, row.get::<_, i64>(1)?.cast_unsigned()));
        let counts = query.query_map([], read)?.collect::<Result<_, _>>()?;
        Ok(counts)
    }

    /// When each tag was last put on each item that has it, by live tag.
    pub fn tag_uses(&self) -> Result<Vec<(Id, i64)>> {
        let db = self.reader()?;
        let mut query = db.prepare_cached(
            "SELECT g.stands_for, max(i.used_at) FROM item_tags i JOIN tags g ON g.id = i.tag
             WHERE g.stands_for IS NOT NULL GROUP BY i.item, g.stands_for",
        )?;
        let read = |row: &Row<'_>| Ok((fixed(row, 0)?, row.get(1)?));
        let uses = query.query_map([], read)?.collect::<Result<_, _>>()?;
        Ok(uses)
    }

    /// Records a change for the server, and what it does here at once.
    pub fn change_tags(&self, change: &Change) -> Result<()> {
        let mut db = self.db();
        let transaction = db.transaction()?;
        add_change(&transaction, change)?;
        lay_over(&transaction)?;
        transaction.commit()?;
        Ok(())
    }

    /// Puts live tags on items and takes others off. Returns the items it changed.
    pub fn set_tags(&self, items: &[Id], add: &[Id], remove: &[Id], at: i64) -> Result<Vec<Id>> {
        let mut db = self.db();
        let change = db.transaction()?;
        let mut changed = Vec::new();
        {
            let mut off = change.prepare_cached(
                "DELETE FROM item_tags WHERE item = ?1 AND tag IN
                    (SELECT id FROM tags WHERE stands_for =
                        (SELECT stands_for FROM tags WHERE id = ?2))",
            )?;
            // Also if it has one that was merged into it, since the server may not do that merge.
            let mut on = change.prepare_cached(
                "INSERT OR IGNORE INTO item_tags SELECT t.id, g.stands_for, ?3
                 FROM transfers t JOIN tags g ON g.id = ?2
                 WHERE t.id = ?1 AND g.stands_for IS NOT NULL",
            )?;
            for item in items {
                let mut rows = 0;
                for tag in remove {
                    rows += off.execute([blob(item), blob(tag)])?;
                }
                for tag in add {
                    rows += on.execute(params![blob(item), blob(tag), at])?;
                }
                if rows > 0 {
                    changed.push(*item);
                }
            }
        }
        change.commit()?;
        Ok(changed)
    }

    // Lining up with the server

    /// Starts over with a server that lost what it knew: the tags that items here have are handed
    /// in again, under the same IDs, and then everything it hasn't heard yet.
    pub fn start_tags_over(&self) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        let unheard = unheard(&change)?;
        change.execute("DELETE FROM tag_changes", [])?;
        for (id, tag) in server_list(&change)?.0 {
            if unheard.iter().any(|(_, change)| change.needs(&id)) || is_used(&change, &id)? {
                add_change(&change, &create(id, tag))?;
            }
        }
        for (_, unheard) in &unheard {
            add_change(&change, unheard)?;
        }
        change.execute("DELETE FROM server_tags", [])?;
        forget_progress(&change)?;
        lay_over(&change)?;
        change.commit()?;
        Ok(())
    }

    pub fn tags_revision(&self) -> Result<Option<i64>> {
        self.setting(REVISION)
    }

    /// Changes the server hasn't heard yet, from a number on, in order.
    pub fn unheard_changes(&self, from: i64, most: usize) -> Result<Vec<Unheard>> {
        let db = self.db();
        let mut query = db.prepare_cached(
            "SELECT number, change FROM tag_changes WHERE number >= ?1 ORDER BY number LIMIT ?2",
        )?;
        let changes = query
            .query_map([from, most as i64], |row| Ok((row.get(0)?, json(row, 1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(changes)
    }

    /// Takes in what the server answered to `sent`, one answer for each from the first on.
    pub fn hear_answers(&self, sent: &[Unheard], answers: &[Answer]) -> Result<Heard> {
        let told: Vec<Id> = self.setting(NO_ROOM)?.unwrap_or_default();
        let mut without_room = told.clone();
        let mut db = self.db();
        let change = db.transaction()?;
        let before = read_list(&change)?;
        let mut heard = Heard::default();
        // Tags that turned out to be another one.
        let mut replaced = vec![];
        for ((number, sent), answer) in sent.iter().zip(answers) {
            if replaced.iter().any(|tag| sent.needs(tag)) {
                heard.again = heard.again.or(Some(*number));
                continue;
            }
            let id = sent.id();
            match (sent, answer) {
                (Change::Create { .. }, Answer::Is(tag)) => {
                    if tag.id != id {
                        move_items(&change, &id, &tag.id)?;
                        rewrite(&change, |change| Some(change.about(&id, &tag.id)))?;
                        replaced.push(id);
                    }
                    without_room.retain(|known| *known != id);
                    learn(&change, tag)?;
                }
                (Change::Create { name, .. }, Answer::Refused(code, _)) => {
                    // The tag and the items that have it stay as they are here.
                    if code == "quota_full" && !told.contains(&id) {
                        without_room.push(id);
                        heard.no_room.push(name.clone());
                    }
                    continue;
                }
                (_, Answer::Is(tag)) => learn(&change, tag)?,
                // It's about a tag the server doesn't have yet.
                (_, Answer::Refused(..)) if waits_for_a_create(&change, sent)? => continue,
                (sent, Answer::Refused(code, other)) => {
                    if let Some(other) = other {
                        learn(&change, other)?;
                    }
                    if let (Change::Edit { name: Some(n), .. }, Some(other)) = (sent, other)
                        && code == "conflict"
                    {
                        heard.not_renamed.push((id, n.clone(), other.id));
                    }
                }
            }
            change.execute("DELETE FROM tag_changes WHERE number = ?1", [number])?;
        }
        lay_over(&change)?;
        heard.changed = read_list(&change)? != before;
        if without_room != told {
            set(&change, NO_ROOM, &to_json(&without_room))?;
        }
        change.commit()?;
        Ok(heard)
    }

    /// Takes in the server's list: every live tag if it's `complete`, else what changed. Returns
    /// whether that's news here.
    pub fn hear_tags(&self, revision: i64, complete: bool, tags: &[TagRecord]) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        let before = read_list(&change)?;
        // In the order they happened, so a tag merged twice takes its items all the way.
        let mut tags: Vec<&TagRecord> = tags.iter().collect();
        tags.sort_by_key(|tag| tag.revision);
        for tag in &tags {
            learn(&change, tag)?;
        }
        if complete {
            // After the merges, so nothing is lost that has another tag to go to.
            for id in handed_in(&change)? {
                let is_it = |tag: &&TagRecord| tag.id == id && tag.state == TagState::Live;
                if !tags.iter().any(is_it) {
                    be_gone(&change, &id, None)?;
                }
            }
        }
        lay_over(&change)?;
        set(&change, REVISION, &revision.to_string())?;
        let is_news = read_list(&change)? != before;
        change.commit()?;
        Ok(is_news)
    }
}

/// Records what the server says about a tag, and carries it out on every item.
fn learn(db: &Connection, tag: &TagRecord) -> Result<()> {
    match (tag.state, &tag.merged_into) {
        (TagState::Live, _) => {}
        (TagState::Deleted, _) => return be_gone(db, &tag.id, None),
        (TagState::Merged, Some(into)) => return be_gone(db, &tag.id, Some(into)),
        (TagState::Merged, None) => {
            return Err(Error::BadAnswer("a tag merged into nothing".into()));
        }
    }
    db.prepare_cached(
        "INSERT INTO server_tags VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT DO UPDATE SET name = ?2, color = ?3, pinned = ?4, revision = ?5
         WHERE revision <= ?5",
    )?
    .execute(params![
        blob(&tag.id),
        tag.name,
        tag.color,
        tag.pinned,
        tag.revision
    ])?;
    Ok(())
}

/// A tag the server merged or deleted. Nothing more can be done to it.
fn be_gone(db: &Connection, tag: &Id, merged_into: Option<&Id>) -> Result<()> {
    match merged_into {
        Some(into) => {
            move_items(db, tag, into)?;
            rewrite(db, |change| {
                (change.id() != *tag).then(|| change.about(tag, into))
            })?;
        }
        None => {
            db.execute("DELETE FROM item_tags WHERE tag = ?1", [blob(tag)])?;
            rewrite(db, |change| (change.id() != *tag).then_some(change))?;
        }
    }
    db.execute("DELETE FROM server_tags WHERE id = ?1", [blob(tag)])?;
    Ok(())
}

/// Every tag that's known or on an item here, except new ones the server doesn't have yet.
fn handed_in(db: &Connection) -> Result<Vec<Id>> {
    let mut query =
        db.prepare_cached("SELECT id FROM server_tags UNION SELECT tag FROM item_tags")?;
    let mut tags: Vec<Id> = query
        .query_map([], |row| fixed(row, 0))?
        .collect::<Result<_, _>>()?;
    let changes = unheard(db)?;
    let is_new = |tag: &Id| {
        let mut changes = changes.iter();
        changes.any(|(_, change)| matches!(change, Change::Create { id, .. } if id == tag))
    };
    tags.retain(|tag| !is_new(tag));
    Ok(tags)
}

fn move_items(db: &Connection, old: &Id, new: &Id) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO item_tags SELECT item, ?2, used_at FROM item_tags WHERE tag = ?1",
        [blob(old), blob(new)],
    )?;
    db.execute("DELETE FROM item_tags WHERE tag = ?1", [blob(old)])?;
    Ok(())
}

fn unheard(db: &Connection) -> Result<Vec<Unheard>> {
    let mut query = db.prepare_cached("SELECT number, change FROM tag_changes ORDER BY number")?;
    let changes = query
        .query_map([], |row| Ok((row.get(0)?, json(row, 1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(changes)
}

/// Replaces what the server hasn't heard yet, or drops it where there's nothing instead.
fn rewrite(db: &Connection, with: impl Fn(Change) -> Option<Change>) -> Result<()> {
    for (number, change) in unheard(db)? {
        match with(change.clone()) {
            Some(new) if new == change => {}
            Some(new) => {
                let sql = "UPDATE tag_changes SET change = ?2 WHERE number = ?1";
                db.execute(sql, params![number, to_json(&new)])?;
            }
            None => _ = db.execute("DELETE FROM tag_changes WHERE number = ?1", [number])?,
        }
    }
    Ok(())
}

fn waits_for_a_create(db: &Connection, change: &Change) -> Result<bool> {
    let creates = unheard(db)?;
    let mut creates = creates
        .iter()
        .filter(|(_, c)| matches!(c, Change::Create { .. }));
    Ok(creates.any(|(_, create)| change.needs(&create.id())))
}

fn add_change(db: &Connection, change: &Change) -> Result<()> {
    let sql = "INSERT INTO tag_changes (change) VALUES (?1)";
    db.prepare_cached(sql)?.execute([to_json(change)])?;
    Ok(())
}

pub(super) fn read_list(db: &Connection) -> Result<List> {
    let mut query = db.prepare_cached("SELECT id, name, color, pinned, stands_for FROM tags")?;
    let read = |row: &Row<'_>| {
        let tag = Known {
            name: row.get(1)?,
            color: row.get(2)?,
            pinned: row.get(3)?,
            stands_for: optional(row, 4)?,
        };
        Ok((fixed(row, 0)?, tag))
    };
    let tags = query.query_map([], read)?.collect::<Result<_, _>>()?;
    Ok(List(tags))
}

/// The account's live tags as the server last gave them.
fn server_list(db: &Connection) -> Result<List> {
    let mut query = db.prepare_cached("SELECT id, name, color, pinned FROM server_tags")?;
    let read = |row: &Row<'_>| {
        let id = fixed(row, 0)?;
        let tag = Known {
            name: row.get(1)?,
            color: row.get(2)?,
            pinned: row.get(3)?,
            stands_for: Some(id),
        };
        Ok((id, tag))
    };
    let tags = query.query_map([], read)?.collect::<Result<_, _>>()?;
    Ok(List(tags))
}

/// Works out the list anew from the server's and from what the server hasn't heard yet.
fn lay_over(db: &Connection) -> Result<()> {
    let mut list = server_list(db)?;
    let mut query = db.prepare_cached("SELECT change FROM tag_changes ORDER BY number")?;
    for change in query.query_map([], |row| json::<Change>(row, 0))? {
        list.apply(&change?);
    }
    write_list(db, &list)
}

fn write_list(db: &Connection, list: &List) -> Result<()> {
    db.execute("DELETE FROM tags", [])?;
    let mut insert = db.prepare_cached("INSERT INTO tags VALUES (?1, ?2, ?3, ?4, ?5)")?;
    for (id, tag) in &list.0 {
        insert.execute(params![
            blob(id),
            tag.name,
            tag.color,
            tag.pinned,
            tag.stands_for.as_ref().map(blob)
        ])?;
    }
    Ok(())
}

fn set(db: &Connection, key: &str, value: &str) -> Result<()> {
    let sql = "INSERT INTO meta VALUES (?1, ?2) ON CONFLICT DO UPDATE SET value = ?2";
    db.execute(sql, [key, value])?;
    Ok(())
}

/// Puts tags on items by name, making those that aren't there yet.
pub(super) struct Naming<'a> {
    db: &'a Connection,
    list: List,
    by_key: HashMap<String, Id>,
    is_new: bool,
}

impl<'a> Naming<'a> {
    pub fn new(db: &'a Connection) -> Result<Self> {
        let list = read_list(db)?;
        let by_key = list.live().map(|(id, tag)| (key(&tag.name), *id));
        Ok(Self {
            db,
            by_key: by_key.collect(),
            list,
            is_new: false,
        })
    }

    pub fn put(&mut self, item: &Id, names: &[String], at: i64) -> Result<()> {
        for name in names.iter().filter_map(|name| fit(name)) {
            let tag = match self.by_key.get(&key(&name)) {
                Some(tag) => *tag,
                None => self.make(name)?,
            };
            let sql = "INSERT OR IGNORE INTO item_tags VALUES (?1, ?2, ?3)";
            let mut insert = self.db.prepare_cached(sql)?;
            insert.execute(params![blob(item), blob(&tag), at])?;
        }
        Ok(())
    }

    fn make(&mut self, name: String) -> Result<Id> {
        let id = Id::random();
        self.by_key.insert(key(&name), id);
        let create = Change::Create {
            id,
            name,
            color: None,
            pinned: false,
        };
        add_change(self.db, &create)?;
        self.list.apply(&create);
        self.is_new = true;
        Ok(id)
    }

    /// Must be called at the end, in the same transaction.
    pub fn finish(self) -> Result<()> {
        if self.is_new {
            write_list(self.db, &self.list)?;
        }
        Ok(())
    }
}

/// The names of an item's tags, as they're called now.
pub(super) fn names_of(db: &Connection, item: &Id) -> Result<Vec<String>> {
    let mut query = db.prepare_cached(
        "SELECT DISTINCT g.name FROM item_tags i JOIN tags o ON o.id = i.tag
         JOIN tags g ON g.id = o.stands_for WHERE i.item = ?1 ORDER BY g.name COLLATE NOCASE",
    )?;
    let names = query
        .query_map([blob(item)], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(names)
}

/// Leaves the account's list. The tags that items here have are handed in to the next account.
pub(super) fn forget_list(db: &Connection) -> Result<()> {
    let list = read_list(db)?;
    for (id, tag) in list
        .0
        .iter()
        .filter(|(id, tag)| tag.stands_for != Some(**id))
    {
        be_gone(db, id, tag.stands_for.as_ref())?;
    }
    db.execute_batch("DELETE FROM server_tags; DELETE FROM tag_changes;")?;
    for (id, tag) in list.live() {
        if is_used(db, id)? {
            add_change(db, &create(*id, tag.clone()))?;
        }
    }
    forget_progress(db)?;
    lay_over(db)
}

fn is_used(db: &Connection, tag: &Id) -> Result<bool> {
    let used = "SELECT 1 FROM item_tags WHERE tag = ?1 LIMIT 1";
    let used = db.query_row(used, [blob(tag)], |_| Ok(())).optional()?;
    Ok(used.is_some())
}

fn create(id: Id, tag: Known) -> Change {
    Change::Create {
        id,
        name: tag.name,
        color: tag.color,
        pinned: tag.pinned,
    }
}

/// Forgets how far this device was with the server's list.
fn forget_progress(db: &Connection) -> Result<()> {
    let gone = "DELETE FROM meta WHERE key IN (?1, ?2)";
    db.execute(gone, [REVISION, NO_ROOM])?;
    Ok(())
}
