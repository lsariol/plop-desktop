//! Finding, reading and changing the library's items.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use plop_protocol::{Hash, Id};
use rusqlite::types::Value;
use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, params, params_from_iter};

use super::{
    SELECT_TRANSFER, Store, blob, copies, fixed, json, moves, now, read_transfer, tags, text,
    to_path, to_text,
};
use crate::error::{Error, Result};
use crate::kinds;
use crate::tags::rules::{List, fold};
use crate::view::{
    Cursor, DeviceChoice, Direction, FormatChoice, HistoryEntry, ITEM_FILES, ITEM_LINKS, ITEM_TEXT,
    Item, ItemDetails, ItemFile, Kind, Order, Query, TransferState,
};

/// Words of a search beyond this many, and letters of one beyond this many, don't count.
const MOST_WORDS: usize = 12;
const LONGEST_WORD: usize = 64;
/// How many formats are offered to filter by.
const MOST_FORMATS: i64 = 200;
/// How many items are changed in one step, and what others get in between for their turn at the
/// database. Taking an item's words out of the index takes some milliseconds.
const MARKED_AT_ONCE: usize = 500;
const FORGOTTEN_AT_ONCE: usize = 20;
const TURN: Duration = Duration::from_millis(1);
/// The index has room for the words of this many files of one item. The protocol allows far fewer.
const MOST_POSITIONS: u32 = (1 << 20) - 1;

/// What a transfer has to be to count as an item. What's still on its way isn't in the library yet.
const IS_ITEM: &str = "t.finished_at IS NOT NULL AND NOT t.damaged";
/// Every filter is in this index, so looking through it never reads the messages.
const LIBRARY: &str = "FROM transfers t INDEXED BY transfers_library WHERE";

/// What it takes to answer the server for a transfer that's over. Nothing else is kept of one that
/// was forgotten.
#[derive(Clone, Debug)]
pub(crate) struct Ended {
    pub id: Id,
    pub direction: Direction,
    pub account: Id,
    pub peer: Id,
    pub key_no: u64,
    pub manifest_hash: Hash,
    pub state: TransferState,
    pub reason: Option<String>,
    pub root: Option<PathBuf>,
    pub settled: bool,
}

/// Where the files of an item are, for moving them to the Recycle Bin.
#[derive(Clone, Debug)]
pub(crate) struct Saved {
    pub is_finished: bool,
    /// Only what was received has one.
    pub folder: Option<PathBuf>,
    pub has_message: bool,
    /// Names and paths.
    pub files: Vec<(String, Option<PathBuf>)>,
}

/// Conditions on `t`, and the values in them.
struct Filter {
    sql: String,
    values: Vec<Value>,
}

impl Filter {
    fn and(&mut self, condition: &str, values: impl IntoIterator<Item = Value>) {
        self.sql.push_str(" AND ");
        self.sql.push_str(condition);
        self.values.extend(values);
    }

    fn of(db: &Connection, query: &Query) -> Result<Self> {
        let mut filter = Self {
            sql: IS_ITEM.to_owned(),
            values: vec![],
        };
        if let Some(direction) = query.direction {
            filter.and("t.direction = ?", [to_text(&direction).into()]);
        }
        if !query.kinds.is_empty() {
            filter.and("t.kinds & ?", [kinds::to_bits(&query.kinds).into()]);
        }
        if !query.formats.is_empty() {
            let sql = format!(
                "t.id IN (SELECT transfer FROM files WHERE format IN ({}))",
                marks(query.formats.len())
            );
            let formats = query.formats.iter().map(|f| f.to_ascii_lowercase().into());
            filter.and(&sql, formats);
        }
        if !query.devices.is_empty() {
            let sql = format!("t.peer IN ({})", marks(query.devices.len()));
            filter.and(&sql, query.devices.iter().map(value));
        }
        for tag in &query.tags {
            filter.and(
                "t.id IN (SELECT item FROM item_tags WHERE tag IN (SELECT id FROM tags
                    WHERE stands_for = (SELECT stands_for FROM tags WHERE id = ?)))",
                [value(tag)],
            );
        }
        if query.untagged {
            filter.and(
                "t.id NOT IN (SELECT i.item FROM item_tags i JOIN tags g ON g.id = i.tag
                    WHERE g.stands_for IS NOT NULL)",
                [],
            );
        }
        if query.favorites {
            filter.and("t.favorite", []);
        }
        if query.unread {
            filter.and("t.unread", []);
        }
        if let Some(from) = query.from {
            filter.and("t.added_at >= ?", [from.into()]);
        }
        if let Some(until) = query.until {
            filter.and("t.added_at < ?", [until.into()]);
        }
        filter.search(db, &query.text)?;
        Ok(filter)
    }

    /// Each word has to be in the message, a file's name, or the name of a tag or the device.
    fn search(&mut self, db: &Connection, typed: &str) -> Result<()> {
        let words = words(typed);
        if words.is_empty() {
            return Ok(());
        }
        let list = tags::read_list(db)?;
        let devices = device_names(db)?;
        for (at, word) in words.iter().enumerate() {
            let is_last = at + 1 == words.len();
            let named = |name: &str| has_word(name, word, is_last);
            let devices: Vec<Id> = devices
                .iter()
                .filter(|(_, name)| named(name))
                .map(|(id, _)| *id)
                .collect();
            let tags = tags_named(&list, named);
            // Quoted, so nothing in it is taken for a command of the search language.
            let wanted = format!("\"{word}\"{}", if is_last { " *" } else { "" });
            let mut sql =
                "(t.rowid IN (SELECT rowid >> 20 FROM search WHERE search MATCH ?)".to_owned();
            if !devices.is_empty() {
                sql += &format!(" OR t.peer IN ({})", marks(devices.len()));
            }
            if !tags.is_empty() {
                let marks = marks(tags.len());
                sql += &format!(" OR t.id IN (SELECT item FROM item_tags WHERE tag IN ({marks}))");
            }
            sql.push(')');
            let ids = devices.iter().chain(&tags).map(value);
            self.and(&sql, std::iter::once(wanted.into()).chain(ids));
        }
        Ok(())
    }
}

/// The IDs of the live tags with such a name, and of all that mean one of them.
fn tags_named(list: &List, named: impl Fn(&str) -> bool) -> Vec<Id> {
    let live = list.live().filter(|(_, tag)| named(&tag.name));
    let live: Vec<Id> = live.map(|(id, _)| *id).collect();
    let meant = |tag: &Option<Id>| tag.is_some_and(|tag| live.contains(&tag));
    let all = list.0.iter().filter(|(_, tag)| meant(&tag.stands_for));
    all.map(|(id, _)| *id).collect()
}

/// The words of a search, cut at everything that separates words in a text. What has neither
/// letters nor digits is left out: the index doesn't have it.
fn words(typed: &str) -> Vec<String> {
    let separates = |c: char| {
        c.is_whitespace()
            || c.is_control()
            || c.is_ascii_punctuation()
            || matches!(c, '\u{2000}'..='\u{206f}' | '\u{3000}'..='\u{303f}')
    };
    typed
        .split(separates)
        .filter(|word| word.contains(char::is_alphanumeric))
        .map(|word| word.chars().take(LONGEST_WORD).collect())
        .take(MOST_WORDS)
        .collect()
}

fn has_word(name: &str, word: &str, as_beginning: bool) -> bool {
    let word = fold(word);
    words(&fold(name)).iter().any(|known| match as_beginning {
        true => known.starts_with(&word),
        false => *known == word,
    })
}

/// What each device is called now, also those that are gone from the account.
fn device_names(db: &Connection) -> Result<Vec<(Id, String)>> {
    let mut query = db.prepare_cached("SELECT id, name FROM devices")?;
    let names = query
        .query_map([], |row| Ok((fixed(row, 0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(names)
}

fn marks(count: usize) -> String {
    vec!["?"; count].join(", ")
}

fn value(id: &Id) -> Value {
    Value::Blob(id.0.to_vec())
}

impl Store {
    /// The items a query finds after a cursor, up to `limit`, and where to go on if there are more.
    pub fn find_items(
        &self,
        query: &Query,
        after: Option<Cursor>,
        limit: usize,
    ) -> Result<(Vec<Item>, Option<Cursor>)> {
        let db = self.reader()?;
        let mut filter = Filter::of(&db, query)?;
        let (than, order) = match query.order {
            Order::NewestFirst => ("<", "DESC"),
            Order::OldestFirst => (">", "ASC"),
        };
        if let Some(Cursor { at, id }) = after {
            let sql = format!("(t.added_at, t.id) {than} (?, ?)");
            filter.and(&sql, [at.into(), value(&id)]);
        }
        let sql = format!(
            "SELECT t.id, t.added_at {LIBRARY} {} ORDER BY t.added_at {order}, t.id {order} LIMIT {}",
            filter.sql,
            limit + 1
        );
        let read = |row: &Row<'_>| {
            Ok(Cursor {
                id: fixed(row, 0)?,
                at: row.get(1)?,
            })
        };
        let mut found: Vec<Cursor> = db
            .prepare_cached(&sql)?
            .query_map(params_from_iter(filter.values), read)?
            .collect::<Result<_, _>>()?;
        let has_more = found.len() > limit;
        found.truncate(limit);
        let mut items = Vec::with_capacity(found.len());
        for Cursor { id, .. } in &found {
            items.extend(read_item(&db, id)?.map(|(item, _)| item));
        }
        Ok((items, found.last().filter(|_| has_more).copied()))
    }

    pub fn count_items(&self, query: &Query) -> Result<u64> {
        let db = self.reader()?;
        let filter = Filter::of(&db, query)?;
        let sql = format!("SELECT count(*) {LIBRARY} {}", filter.sql);
        let count: i64 = db
            .prepare_cached(&sql)?
            .query_row(params_from_iter(filter.values), |row| row.get(0))?;
        Ok(count.cast_unsigned())
    }

    /// When each item is from, in the query's order.
    pub fn item_times(&self, query: &Query) -> Result<Vec<i64>> {
        let db = self.reader()?;
        let filter = Filter::of(&db, query)?;
        let order = match query.order {
            Order::NewestFirst => "DESC",
            Order::OldestFirst => "ASC",
        };
        let sql = format!(
            "SELECT t.added_at {LIBRARY} {} ORDER BY t.added_at {order}, t.id {order}",
            filter.sql
        );
        let times = db
            .prepare_cached(&sql)?
            .query_map(params_from_iter(filter.values), |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(times)
    }

    /// None if it isn't there any more.
    pub fn item_details(&self, id: &Id) -> Result<Option<ItemDetails>> {
        let db = self.reader()?;
        let Some((item, text)) = read_item(&db, id)? else {
            return Ok(None);
        };
        let history = read_history(&db, id)?;
        let tally = moves::read(&db, id)?.tally;
        let files = read_files(&db, id, item.shows_paths())?;
        Ok(Some(ItemDetails {
            item,
            text,
            files,
            history,
            route: tally.route(),
            saved_bytes: tally.saved_bytes,
            retries: tally.retries,
            also_received_by: moves::also_received_by(&db, id)?,
        }))
    }

    pub fn device_choices(&self) -> Result<Vec<DeviceChoice>> {
        let db = self.reader()?;
        let sql = format!(
            "SELECT peer, ifnull((SELECT name FROM devices WHERE id = peer),
                    (SELECT peer_name FROM transfers WHERE peer = known.peer AND NOT damaged
                        LIMIT 1)), found
             FROM (SELECT t.peer, count(*) AS found {LIBRARY} {IS_ITEM} GROUP BY t.peer) AS known
             ORDER BY found DESC, 2"
        );
        let read = |row: &Row<'_>| {
            Ok(DeviceChoice {
                id: fixed(row, 0)?,
                name: row.get(1)?,
                count: row.get::<_, i64>(2)?.cast_unsigned(),
            })
        };
        let devices = db
            .prepare_cached(&sql)?
            .query_map([], read)?
            .collect::<Result<_, _>>()?;
        Ok(devices)
    }

    pub fn format_choices(&self) -> Result<Vec<FormatChoice>> {
        let db = self.reader()?;
        let mut query = db.prepare_cached(
            "SELECT format, count(DISTINCT transfer) AS found FROM files
             WHERE format IS NOT NULL GROUP BY format ORDER BY found DESC, format LIMIT ?1",
        )?;
        let read = |row: &Row<'_>| {
            Ok(FormatChoice {
                format: row.get(0)?,
                count: row.get::<_, i64>(1)?.cast_unsigned(),
            })
        };
        let formats = query
            .query_map([MOST_FORMATS], read)?
            .collect::<Result<_, _>>()?;
        Ok(formats)
    }

    /// Marks items, and returns those it changed.
    pub fn set_favorite(&self, items: &[Id], on: bool) -> Result<Vec<Id>> {
        let sql = "UPDATE transfers SET favorite = ?2 WHERE id = ?1 AND favorite <> ?2";
        self.mark(sql, items, on)
    }

    pub fn set_read(&self, items: &[Id], on: bool) -> Result<Vec<Id>> {
        let sql = "UPDATE transfers SET unread = NOT ?2
             WHERE id = ?1 AND unread = ?2 AND direction = 'incoming' AND state = 'delivered'";
        self.mark(sql, items, on)
    }

    fn mark(&self, sql: &str, items: &[Id], on: bool) -> Result<Vec<Id>> {
        let mut changed = Vec::new();
        for some in items.chunks(MARKED_AT_ONCE) {
            let mut db = self.db();
            let change = db.transaction()?;
            {
                let mut update = change.prepare_cached(sql)?;
                for id in some {
                    if update.execute(params![blob(id), on])? > 0 {
                        changed.push(*id);
                    }
                }
            }
            change.commit()?;
        }
        Ok(changed)
    }

    /// Says where one of an item's files is now, and that it's called that. False if there's no
    /// such file.
    pub fn locate(&self, item: &Id, position: u32, path: &Path, name: &str) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        let changed = change.execute(
            "UPDATE files SET path = ?3, name = ?4, format = ?5
             WHERE transfer = ?1 AND position = ?2",
            params![
                blob(item),
                position,
                to_path(path),
                name,
                kinds::format(name)
            ],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        work_out_kinds(&change, item)?;
        change.commit()?;
        Ok(true)
    }

    // Forgetting

    /// Removes the records of finished transfers, keeping only what's needed to never receive them
    /// again. Returns those it removed.
    pub fn forget(&self, items: &[Id]) -> Result<Vec<Id>> {
        self.forget_if_before(items, None)
    }

    /// The same for what `items_before` found, except what has changed since: a favorite stays.
    pub fn forget_old(&self, items: &[Id], moment: i64) -> Result<Vec<Id>> {
        self.forget_if_before(items, Some(moment))
    }

    fn forget_if_before(&self, items: &[Id], moment: Option<i64>) -> Result<Vec<Id>> {
        let remember = "INSERT INTO forgotten SELECT id, direction, account, peer, key_no,
                manifest_hash, state, reason, CASE WHEN NOT settled THEN root END, settled, ?2
             FROM transfers WHERE id = ?1 AND finished_at IS NOT NULL AND NOT damaged AND (?3 IS NULL
                OR added_at < ?3 AND finished_at < ?3 AND NOT favorite AND settled)";
        let mut gone = Vec::new();
        for (n, some) in items.chunks(FORGOTTEN_AT_ONCE).enumerate() {
            if n > 0 {
                std::thread::sleep(TURN);
            }
            let mut db = self.db();
            let change = db.transaction()?;
            for id in some {
                let kept =
                    change
                        .prepare_cached(remember)?
                        .execute(params![blob(id), now(), moment])?;
                if kept == 0 {
                    continue;
                }
                for sql in [
                    "DELETE FROM item_tags WHERE item = ?1",
                    "DELETE FROM pieces WHERE transfer = ?1",
                    "DELETE FROM history WHERE transfer = ?1",
                    "DELETE FROM files WHERE transfer = ?1",
                    "DELETE FROM moves WHERE transfer = ?1",
                    "DELETE FROM taken_back WHERE item = ?1",
                    "DELETE FROM also_received WHERE item = ?1",
                    "DELETE FROM transfers WHERE id = ?1",
                ] {
                    change.prepare_cached(sql)?.execute([blob(id)])?;
                }
                gone.push(*id);
            }
            change.commit()?;
        }
        if !gone.is_empty() {
            self.copies_must_go.store(true, Ordering::Relaxed);
        }
        Ok(gone)
    }

    /// Clears what was forgotten out of the files beside the database. False if another program is in
    /// the way just now.
    pub fn clear_traces(&self) -> Result<bool> {
        let mut copies = Ok(());
        if let Some(file) = &self.file
            && self.copies_must_go.load(Ordering::Relaxed)
        {
            copies = copies::remove_all(file);
            if copies.is_ok() {
                self.copies_must_go.store(false, Ordering::Relaxed);
            }
        }
        let is_empty = self.empty_log()?;
        copies.map(|()| is_empty)
    }

    /// Empties the database's log, which has everything written lately.
    fn empty_log(&self) -> Result<bool> {
        let db = self.db();
        // Everything here would wait along, so it's better tried again.
        db.busy_timeout(Duration::ZERO)?;
        let emptied = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            row.get::<_, bool>(0)
        });
        db.busy_timeout(super::PATIENCE)?;
        match emptied {
            Ok(is_busy) => Ok(!is_busy),
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn forgotten(&self, id: &Id) -> Result<Option<Ended>> {
        let read = |row: &Row<'_>| {
            Ok(Ended {
                id: fixed(row, 0)?,
                direction: text(row, 1)?,
                account: fixed(row, 2)?,
                peer: fixed(row, 3)?,
                key_no: row.get::<_, i64>(4)?.cast_unsigned(),
                manifest_hash: fixed(row, 5)?,
                state: text(row, 6)?,
                reason: row.get(7)?,
                root: row.get::<_, Option<String>>(8)?.map(PathBuf::from),
                settled: row.get(9)?,
            })
        };
        let db = self.db();
        let found = db
            .prepare_cached(
                "SELECT id, direction, account, peer, key_no, manifest_hash, state, reason, root,
                    settled
                 FROM forgotten WHERE id = ?1",
            )?
            .query_row([blob(id)], read)
            .optional()?;
        Ok(found)
    }

    /// Finished items from before a moment that nobody marked as a favorite. One the server still
    /// has to hear about waits.
    pub fn items_before(&self, moment: i64) -> Result<Vec<Id>> {
        let db = self.db();
        let mut query = db.prepare_cached(
            "SELECT id FROM transfers INDEXED BY transfers_library
             WHERE added_at < ?1 AND finished_at < ?1 AND NOT favorite AND settled
                AND NOT damaged
             ORDER BY added_at",
        )?;
        let found = query
            .query_map([moment], |row| fixed(row, 0))?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    pub fn exists(&self, id: &Id) -> Result<bool> {
        let db = self.db();
        let mut query = db.prepare_cached("SELECT 1 FROM transfers WHERE id = ?1")?;
        Ok(query.exists([blob(id)])?)
    }

    pub fn saved(&self, id: &Id) -> Result<Option<Saved>> {
        let db = self.db();
        let read = |row: &Row<'_>| {
            let (is_saved, folder): (bool, Option<String>) = (row.get(1)?, row.get(2)?);
            Ok(Saved {
                is_finished: row.get(0)?,
                folder: folder.filter(|_| is_saved).map(PathBuf::from),
                has_message: row.get(3)?,
                files: vec![],
            })
        };
        let found = db
            .prepare_cached(
                "SELECT finished_at IS NOT NULL, direction = 'incoming' AND state = 'delivered',
                    folder, ifnull(text, '') <> '' FROM transfers WHERE id = ?1",
            )?
            .query_row([blob(id)], read)
            .optional()?;
        let Some(mut saved) = found else {
            return Ok(None);
        };
        let files = read_files(&db, id, true)?;
        saved.files = files.into_iter().map(|f| (f.name, f.path)).collect();
        Ok(Some(saved))
    }

    /// Where an item's files are, by position.
    pub fn paths(&self, id: &Id) -> Result<Vec<(u32, PathBuf)>> {
        let db = self.reader()?;
        let mut query = db.prepare_cached(
            "SELECT f.position, f.path FROM transfers t JOIN files f ON f.transfer = t.id
             WHERE t.id = ?1 AND f.path IS NOT NULL
                AND (t.direction = 'outgoing' OR t.state = 'delivered') ORDER BY f.position",
        )?;
        let read = |row: &Row<'_>| Ok((row.get(0)?, PathBuf::from(row.get::<_, String>(1)?)));
        let paths = query
            .query_map([blob(id)], read)?
            .collect::<Result<_, _>>()?;
        Ok(paths)
    }

    /// The files of sends that Plop may still have to read.
    pub fn files_being_sent(&self) -> Result<Vec<PathBuf>> {
        let db = self.db();
        let mut query = db.prepare_cached(
            "SELECT f.path FROM transfers t JOIN files f ON f.transfer = t.id
             WHERE t.settled = 0 AND t.state = 'sending' AND f.path IS NOT NULL
                AND NOT t.damaged",
        )?;
        let paths = query
            .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
            .collect::<Result<_, _>>()?;
        Ok(paths)
    }
}

impl Item {
    /// What wasn't saved has no path to show.
    fn shows_paths(&self) -> bool {
        self.direction == Direction::Outgoing || self.state == TransferState::Delivered
    }
}

/// An item, and its whole message.
fn read_item(db: &Connection, id: &Id) -> Result<Option<(Item, Option<String>)>> {
    let read = |row: &Row<'_>| {
        let text: Option<String> = row.get(6)?;
        let text = text.filter(|text| !text.is_empty());
        let state = super::text(row, 3)?;
        let folder: Option<String> = row.get(11)?;
        let folder = folder.filter(|_| state == TransferState::Delivered);
        let item = Item {
            id: *id,
            direction: super::text(row, 0)?,
            peer: fixed(row, 1)?,
            peer_name: row.get(2)?,
            state,
            reason: row.get(4)?,
            at: row.get(5)?,
            text_is_cut: text
                .as_ref()
                .is_some_and(|t| t.chars().nth(ITEM_TEXT).is_some()),
            links: kinds::links(text.as_deref().unwrap_or_default(), ITEM_LINKS),
            text: text.as_ref().map(|t| t.chars().take(ITEM_TEXT).collect()),
            files: vec![],
            file_count: 0,
            total_bytes: row.get::<_, i64>(7)?.cast_unsigned(),
            kinds: kinds::from_bits(row.get(8)?),
            tags: vec![],
            favorite: row.get(9)?,
            read: !row.get::<_, bool>(10)?,
            folder: folder.map(PathBuf::from),
        };
        Ok((item, text))
    };
    let sql = format!(
        "SELECT t.direction, t.peer, ifnull(d.name, t.peer_name), t.state, t.reason, t.added_at,
            t.text, t.total_bytes, t.kinds, t.favorite, t.unread, t.folder
         FROM transfers t LEFT JOIN devices d ON d.id = t.peer WHERE t.id = ?1
            AND NOT t.damaged AND (t.direction = 'outgoing' OR {IS_ITEM})"
    );
    let found = db.prepare_cached(&sql)?.query_row([blob(id)], read);
    let Some((mut item, text)) = found.optional()? else {
        return Ok(None);
    };
    let mut files = read_files(db, id, item.shows_paths())?;
    item.file_count = files.len() as u32;
    if files.len() > ITEM_FILES {
        // The best to look at first, each kind in its own order.
        files.sort_by_key(|file| !matches!(file.kind, Kind::Image | Kind::Video));
        files.truncate(ITEM_FILES);
    }
    item.files = files;
    let mut query = db.prepare_cached(
        "SELECT DISTINCT o.stands_for, g.name FROM item_tags i JOIN tags o ON o.id = i.tag
         JOIN tags g ON g.id = o.stands_for WHERE i.item = ?1 ORDER BY g.name COLLATE NOCASE",
    )?;
    let tags = query.query_map([blob(id)], |row| fixed(row, 0))?;
    item.tags = tags.collect::<Result<_, _>>()?;
    Ok(Some((item, text)))
}

fn read_files(db: &Connection, id: &Id, with_paths: bool) -> Result<Vec<ItemFile>> {
    let mut query = db.prepare_cached(
        "SELECT position, name, size, media_type, path FROM files
         WHERE transfer = ?1 ORDER BY position",
    )?;
    let read = |row: &Row<'_>| {
        let (name, media_type): (String, Option<String>) = (row.get(1)?, row.get(3)?);
        let path: Option<String> = row.get(4)?;
        let path = path.filter(|_| with_paths).map(PathBuf::from);
        Ok(ItemFile {
            position: row.get(0)?,
            kind: kinds::of_file(&name, media_type.as_deref()),
            may_open: path.as_deref().is_some_and(kinds::may_open),
            name,
            size: row.get::<_, i64>(2)?.cast_unsigned(),
            path,
        })
    };
    let files = query
        .query_map([blob(id)], read)?
        .collect::<Result<_, _>>()?;
    Ok(files)
}

fn read_history(db: &Connection, id: &Id) -> Result<Vec<HistoryEntry>> {
    let mut query = db.prepare_cached(
        "SELECT at, state, detail FROM history WHERE transfer = ?1 ORDER BY at, rowid",
    )?;
    let read = |row: &Row<'_>| {
        Ok(HistoryEntry {
            at: row.get(0)?,
            state: super::text(row, 1)?,
            detail: row.get(2)?,
        })
    };
    let history = query
        .query_map([blob(id)], read)?
        .collect::<Result<_, _>>()?;
    Ok(history)
}

/// Records what an item is, from its message and its files' names.
pub(super) fn work_out_kinds(db: &Connection, id: &Id) -> Result<()> {
    let text: Option<String> = db
        .prepare_cached("SELECT text FROM transfers WHERE id = ?1")?
        .query_row([blob(id)], |row| row.get(0))?;
    let files = read_files(db, id, false)?;
    let kinds = kinds::of_item(text.as_deref(), files.iter().map(|file| file.kind));
    db.prepare_cached("UPDATE transfers SET kinds = ?2 WHERE id = ?1")?
        .execute(params![blob(id), kinds::to_bits(&kinds)])?;
    Ok(())
}

/// Brings what an earlier version recorded up to this one: kinds, formats, tags by ID, and the
/// words to search. What can't be read is marked and otherwise left as it is.
pub(super) fn upgrade(db: &Connection) -> Result<()> {
    mark_damaged(db)?;
    db.execute_batch(
        "INSERT INTO search (rowid, words)
            SELECT rowid << 20, ifnull(text, '') || char(10) || peer_name
            FROM transfers WHERE NOT damaged;
         INSERT INTO search (rowid, words)
            SELECT (t.rowid << 20) + f.position + 1, f.name
            FROM files f JOIN transfers t ON t.id = f.transfer WHERE NOT t.damaged;",
    )?;

    let mut query = db.prepare(
        "SELECT f.transfer, f.position, f.name FROM files f JOIN transfers t ON t.id = f.transfer
         WHERE NOT t.damaged",
    )?;
    let files: Vec<(Id, i64, String)> = query
        .query_map([], |row| Ok((fixed(row, 0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut update =
        db.prepare("UPDATE files SET format = ?3 WHERE transfer = ?1 AND position = ?2")?;
    for (id, position, name) in files {
        if let Some(format) = kinds::format(&name) {
            update.execute(params![blob(&id), position, format])?;
        }
    }

    let mut query = db.prepare(
        "SELECT id, tags, added_at FROM transfers WHERE NOT damaged ORDER BY added_at, rowid",
    )?;
    let transfers: Vec<(Id, Vec<String>, i64)> = query
        // Tags that can't be read aren't worth not starting for. They stay where they are.
        .query_map([], |row| {
            Ok((
                fixed(row, 0)?,
                json(row, 1).unwrap_or_default(),
                row.get(2)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut naming = tags::Naming::new(db)?;
    for (id, names, at) in transfers {
        work_out_kinds(db, &id)?;
        naming.put(&id, &names, at)?;
    }
    naming.finish()
}

/// Marks the transfers of which something can't be read, so nothing that reads many trips over one.
fn mark_damaged(db: &Connection) -> Result<()> {
    let mut query = db.prepare("SELECT rowid FROM transfers")?;
    let numbers: Vec<i64> = query
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let mut damaged = 0;
    for number in numbers {
        match read_everything(db, number) {
            Err(Error::Database(error)) if is_unreadable(&error) => {
                let sql = "UPDATE transfers SET damaged = 1 WHERE rowid = ?1";
                db.prepare_cached(sql)?.execute([number])?;
                damaged += 1;
            }
            read => read?,
        }
    }
    if damaged > 0 {
        tracing::warn!(items = damaged, "left out items that can't be read");
    }
    Ok(())
}

/// Reads all of a transfer that anything here ever reads, by its row's number.
fn read_everything(db: &Connection, number: i64) -> Result<()> {
    let sql = format!("{SELECT_TRANSFER} WHERE rowid = ?1");
    let id = db
        .prepare_cached(&sql)?
        .query_row([number], read_transfer)?
        .view
        .id;
    let files = read_files(db, &id, true)?;
    if let Some(file) = files.iter().find(|file| file.position >= MOST_POSITIONS) {
        return Err(rusqlite::Error::IntegralValueOutOfRange(0, file.position.into()).into());
    }
    read_history(db, &id)?;
    Ok(())
}

/// Whether an error is about the value itself, and not about the disk or the database.
fn is_unreadable(error: &rusqlite::Error) -> bool {
    use rusqlite::Error as E;
    matches!(
        error,
        E::FromSqlConversionFailure(..)
            | E::InvalidColumnType(..)
            | E::IntegralValueOutOfRange(..)
            | E::Utf8Error(..)
    )
}
