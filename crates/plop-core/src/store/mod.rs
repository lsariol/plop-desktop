//! The database: devices, statements, transfers, settings, and what the library adds to them.

mod copies;
mod direct;
mod library;
#[cfg(test)]
mod library_tests;
mod moves;
mod tags;
#[cfg(test)]
mod upgrade_tests;

use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use plop_protocol::{ContentKey, Fixed, Hash, Id, KeyStatement, Manifest, Signature, Statement};
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::api::{Capabilities, DeviceRecord, DeviceState};
use crate::error::{Error, Result};
use crate::kinds;
use crate::view::{
    Direction, RECENT_TRANSFERS, Stage, Transfer, TransferFile, TransferState, Trouble,
};

use copies::Copied;
pub(crate) use library::{Ended, Saved};
pub(crate) use moves::{Addressed, Replacing, Tally};

/// What SQL can't work out of a migration. It follows in the same transaction.
type Rest = fn(&Connection) -> Result<()>;

/// Applied in order, once each. One that was released never changes.
const MIGRATIONS: [(&str, Rest); 5] = [
    (include_str!("001_initial.sql"), nothing_more),
    (include_str!("002_sending.sql"), nothing_more),
    (include_str!("003_library.sql"), library::upgrade),
    (include_str!("004_moves.sql"), nothing_more),
    (include_str!("005_direct.sql"), nothing_more),
];

fn nothing_more(_: &Connection) -> Result<()> {
    Ok(())
}

/// How long a change waits for another program that uses the database.
const PATIENCE: Duration = Duration::from_secs(5);

pub(crate) struct Store {
    /// Only for the library's questions, so that none waits until a change has reached the disk.
    /// None for a database in memory. It's closed first, so that the other one tidies up.
    reader: Option<Mutex<Connection>>,
    db: Mutex<Connection>,
    /// None only for a database in memory.
    file: Option<PathBuf>,
    /// Something was forgotten that copies from before an upgrade still have.
    copies_must_go: AtomicBool,
}

/// Everything read through one of these is from the same moment, whatever changes meanwhile.
struct Reading<'a>(MutexGuard<'a, Connection>);

impl Deref for Reading<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.0
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        // Nothing was changed, so nothing is lost.
        let _ = self.0.execute_batch("ROLLBACK");
    }
}

/// A device as this one knows it.
#[derive(Clone, Debug)]
pub(crate) struct KnownDevice {
    pub id: Id,
    pub name: String,
    pub kind: String,
    pub platform: String,
    pub state: DeviceState,
    pub keys: KeyStatement,
    pub keys_refused: bool,
    pub capabilities: Capabilities,
    pub listed: bool,
    pub trusted: bool,
    pub last_seen_at: Option<i64>,
    pub default_destination: Option<Id>,
    pub push: bool,
}

/// What the engine needs of a transfer beyond what's shown.
#[derive(Clone, Debug)]
pub(crate) struct StoredTransfer {
    pub view: Transfer,
    pub account: Id,
    pub settled: bool,
    pub paused: bool,
    /// The device it goes to instead, once the server gave it back.
    pub redirect_to: Option<Id>,
    pub tally: Tally,
    pub root: Option<PathBuf>,
    pub key_no: u64,
    pub manifest_hash: Hash,
}

impl StoredTransfer {
    pub fn addressed(&self) -> Addressed {
        Addressed {
            id: self.view.id,
            account: self.account,
            peer: self.view.peer,
            key_no: self.key_no,
            manifest_hash: self.manifest_hash,
        }
    }

    pub fn ended(&self) -> Ended {
        Ended {
            id: self.view.id,
            direction: self.view.direction,
            account: self.account,
            peer: self.view.peer,
            key_no: self.key_no,
            manifest_hash: self.manifest_hash,
            state: self.view.state,
            reason: self.view.reason.clone(),
            root: self.root.clone(),
            settled: self.settled,
        }
    }
}

/// A transfer to be sent, sealed once so that asking the server again repeats the same bytes.
pub(crate) struct Outgoing {
    pub key: ContentKey,
    pub sealed_key: Vec<u8>,
    pub sealed_manifest: Vec<u8>,
    pub signature: Signature,
}

pub(crate) struct NewTransfer<'a> {
    pub id: Id,
    pub account: Id,
    pub peer: Id,
    pub peer_name: &'a str,
    pub key_no: u64,
    pub manifest: &'a Manifest,
    pub manifest_hash: Hash,
    /// For an outgoing transfer: what was sealed, and the files' paths.
    pub outgoing: Option<(&'a Outgoing, &'a [PathBuf])>,
}

/// A received transfer whose manifest couldn't be read.
pub(crate) struct Unreadable<'a> {
    pub id: Id,
    pub account: Id,
    pub peer: Id,
    pub peer_name: &'a str,
    pub key_no: u64,
    pub manifest_hash: Hash,
}

/// Removes every copy of a database that was made before an upgrade.
pub(crate) fn remove_copies(database: &Path) -> Result<()> {
    copies::remove_all(database)
}

pub(crate) fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

impl Store {
    /// Opens the database, refusing one made by a newer version without touching it. One made by an
    /// older version is copied before it's brought up to this one.
    pub fn open(file: &Path, free_space: fn(&Path) -> io::Result<u64>) -> Result<Self> {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(Error::disk(folder))?;
        }
        let before = Copied::look_at(file);
        let mut db = Connection::open(file)?;
        let version = Self::check(&db)?;
        let mut is_copied = false;
        if version > 0 && version < MIGRATIONS.len() as i64 {
            is_copied = before.is_some_and(|before| before.is_known(version));
            if !is_copied {
                // The upgrade is one transaction, so it's safe without a copy too.
                match copies::make(&db, file, version, free_space) {
                    Ok(()) => is_copied = true,
                    Err(error) => {
                        tracing::warn!(err = %error.for_log(), "upgrading the database without a copy");
                    }
                }
            }
        }
        if let Err(error) = Self::upgrade(&mut db, version) {
            drop(db);
            if is_copied && let Some(copied) = Copied::look_at(file) {
                copied.remember();
            }
            return Err(error);
        }
        let last = "SELECT max(forgotten_at) FROM forgotten";
        let last: Option<i64> = db.query_row(last, [], |row| row.get(0))?;
        let newest = copies::newest(file).unwrap_or_default();
        // Plop was closed before it could remove them.
        let must_go = last.is_some_and(|last| newest.is_some_and(|n| last > n.cast_signed()));
        let reader = Connection::open(file)?;
        reader.execute_batch("PRAGMA query_only = ON;")?;
        reader.busy_timeout(PATIENCE)?;
        Ok(Self {
            reader: Some(Mutex::new(reader)),
            db: Mutex::new(db),
            file: Some(file.to_owned()),
            copies_must_go: must_go.into(),
        })
    }

    #[cfg(test)]
    fn prepare(mut db: Connection) -> Result<Self> {
        let version = Self::check(&db)?;
        Self::upgrade(&mut db, version)?;
        Ok(Self {
            reader: None,
            db: Mutex::new(db),
            file: None,
            copies_must_go: false.into(),
        })
    }

    /// Sets a database up for use, and returns its version.
    fn check(db: &Connection) -> Result<i64> {
        let found: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let known = MIGRATIONS.len() as i64;
        if found > known {
            return Err(Error::NewerDatabase { found, known });
        }
        // Every commit reaches the disk: a receipt follows only what survives a power cut.
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;",
        )?;
        db.busy_timeout(PATIENCE)?;
        Ok(found)
    }

    fn upgrade(db: &mut Connection, found: i64) -> Result<()> {
        let change = db.transaction()?;
        for (at, (sql, rest)) in MIGRATIONS.iter().enumerate().skip(found as usize) {
            change.execute_batch(sql)?;
            rest(&change)?;
            change.pragma_update(None, "user_version", at as i64 + 1)?;
        }
        Ok(change.commit()?)
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock can't leave a transaction half done: it's rolled back.
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn reader(&self) -> Result<Reading<'_>> {
        let reader = self.reader.as_ref().unwrap_or(&self.db);
        let reader = reader.lock().unwrap_or_else(|e| e.into_inner());
        reader.execute_batch("BEGIN")?;
        Ok(Reading(reader))
    }

    pub fn setting<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let query = "SELECT value FROM meta WHERE key = ?1";
        let value: Option<String> = self
            .db()
            .query_row(query, [key], |row| row.get(0))
            .optional()?;
        // One that can't be read counts as never set.
        Ok(value.and_then(|v| serde_json::from_str(&v).ok()))
    }

    pub fn set<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let value = to_json(value);
        let sql = "INSERT INTO meta VALUES (?1, ?2) ON CONFLICT DO UPDATE SET value = ?2";
        self.db().execute(sql, [key, &value])?;
        Ok(())
    }

    pub fn unset(&self, key: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM meta WHERE key = ?1", [key])?;
        Ok(())
    }

    // Devices and statements

    /// Records what the server lists, except keys that contradict earlier ones: those stay as
    /// they were, and the device is marked.
    pub fn save_devices(&self, records: &[DeviceRecord]) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        change.execute("UPDATE devices SET listed = 0", [])?;
        for record in records {
            let known: Option<KeyStatement> = change
                .query_row(
                    "SELECT keys FROM devices WHERE id = ?1",
                    [blob(&record.id)],
                    |row| json(row, 0),
                )
                .optional()?;
            let refused = known.as_ref().is_some_and(|known| {
                record.keys.key_no < known.key_no
                    || record.keys.key_no == known.key_no && record.keys.enc_pub != known.enc_pub
            });
            let keys = known.filter(|_| refused).unwrap_or(record.keys.clone());
            change.execute(
                "INSERT INTO devices (id, name, kind, platform, state, keys, keys_refused,
                    capabilities, first_seen_at, last_seen_at, default_destination, push)
                 VALUES (:id, :name, :kind, :platform, :state, :keys, :refused, :capabilities, :now,
                    :seen, :default, :push)
                 ON CONFLICT DO UPDATE SET name = :name, kind = :kind, platform = :platform,
                    state = :state, keys = :keys, keys_refused = :refused,
                    capabilities = :capabilities, listed = 1, last_seen_at = :seen,
                    default_destination = :default, push = :push",
                named_params! {
                    ":id": blob(&record.id),
                    ":name": record.name,
                    ":kind": record.kind,
                    ":platform": record.platform,
                    ":state": to_text(&record.state),
                    ":keys": to_json(&keys),
                    ":refused": refused,
                    ":capabilities": to_json(&record.capabilities),
                    ":now": now(),
                    ":seen": record.last_seen_at.map(|at| at.as_second()),
                    ":default": record.default_destination.as_ref().map(blob),
                    ":push": record.push,
                },
            )?;
        }
        change.commit()?;
        Ok(())
    }

    pub fn devices(&self) -> Result<Vec<KnownDevice>> {
        let db = self.db();
        let mut query = db.prepare_cached(
            "SELECT id, name, kind, platform, state, keys, keys_refused, capabilities, listed,
                trusted, last_seen_at, default_destination, push
             FROM devices ORDER BY first_seen_at, id",
        )?;
        let read = |row: &Row<'_>| {
            Ok(KnownDevice {
                id: fixed(row, 0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                platform: row.get(3)?,
                state: text(row, 4)?,
                keys: json(row, 5)?,
                keys_refused: row.get(6)?,
                capabilities: json(row, 7)?,
                listed: row.get(8)?,
                trusted: row.get(9)?,
                last_seen_at: row.get(10)?,
                default_destination: optional(row, 11)?,
                push: row.get(12)?,
            })
        };
        let devices = query.query_map([], read)?.collect::<Result<_, _>>()?;
        Ok(devices)
    }

    pub fn set_trusted(&self, trusted: &[Id]) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        change.execute("UPDATE devices SET trusted = 0", [])?;
        for id in trusted {
            change.execute("UPDATE devices SET trusted = 1 WHERE id = ?1", [blob(id)])?;
        }
        change.commit()?;
        Ok(())
    }

    /// Keeps statements the caller has verified. Nothing removes them but losing the account.
    pub fn add_statements(&self, statements: &[Statement]) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        for s in statements {
            change.execute(
                "INSERT INTO statements VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
                params![
                    to_text(&s.kind),
                    blob(&s.by),
                    blob(&s.subject),
                    blob(&s.by_sign_pub),
                    s.issued_at.cast_signed(),
                    blob(&s.sig)
                ],
            )?;
        }
        change.commit()?;
        Ok(())
    }

    pub fn statements(&self) -> Result<Vec<Statement>> {
        let db = self.db();
        let mut query = db.prepare_cached(
            "SELECT kind, by_id, by_sign_pub, subject, issued_at, sig FROM statements",
        )?;
        let read = |row: &Row<'_>| {
            Ok(Statement {
                kind: text(row, 0)?,
                by: fixed(row, 1)?,
                by_sign_pub: fixed(row, 2)?,
                subject: fixed(row, 3)?,
                issued_at: row.get::<_, i64>(4)?.cast_unsigned(),
                sig: fixed(row, 5)?,
            })
        };
        let statements = query.query_map([], read)?.collect::<Result<_, _>>()?;
        Ok(statements)
    }

    /// Forgets whom to trust, when this device's place in the account is gone. Transfers that
    /// weren't finished can't be any more; the history and its tags stay.
    pub fn forget_account(&self) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        tags::forget_list(&change)?;
        change.execute(
            "UPDATE forgotten SET settled = 1, root = NULL WHERE settled = 0",
            [],
        )?;
        change.execute_batch("DELETE FROM statements; DELETE FROM devices; DELETE FROM pieces;")?;
        change.execute(
            "UPDATE transfers SET settled = 1, trouble = NULL, content_key = NULL, sealed_key = NULL,
                sealed_manifest = NULL, signature = NULL
             WHERE settled = 0",
            [],
        )?;
        let unfinished = "state IN ('receiving', 'saving', 'sending', 'sent')";
        change.execute(
            &format!(
                "INSERT INTO history SELECT id, ?1, 'failed', 'signed_out' FROM transfers WHERE {unfinished}"
            ),
            [now()],
        )?;
        change.execute_batch(
            "UPDATE moves SET paused = 0, redirect_to = NULL; DELETE FROM taken_back;",
        )?;
        change.execute(
            &format!(
                "UPDATE transfers SET state = 'failed', reason = 'signed_out', finished_at = ?1 WHERE {unfinished}"
            ),
            [now()],
        )?;
        change.commit()?;
        self.copies_must_go.store(true, Ordering::Relaxed);
        Ok(())
    }

    // Copies from before an upgrade

    pub fn has_copies(&self) -> bool {
        let newest = self.file.as_deref().map(copies::newest);
        newest.is_some_and(|newest| newest.is_ok_and(|newest| newest.is_some()))
    }

    /// Removes the copies nobody needs any more. The clock has to be right.
    pub fn remove_old_copies(&self) -> Result<()> {
        let file = self.file.as_deref();
        file.map_or(Ok(()), |file| copies::remove_old(file, now()))
    }

    // Transfers

    pub fn add_transfer(&self, new: &NewTransfer<'_>) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        let at = now();
        insert_transfer(&change, new, at, None)?;
        let mut naming = tags::Naming::new(&change)?;
        naming.put(&new.id, &new.manifest.tags, at)?;
        naming.finish()?;
        change.commit()?;
        Ok(())
    }

    /// Records a transfer that ended before its manifest could be read.
    pub fn add_unreadable(&self, new: &Unreadable<'_>, reason: &str) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        change.execute(
            "INSERT INTO transfers (id, direction, account, peer, peer_name, state, reason, tags,
                total_bytes, created_at, added_at, finished_at, chunk_size, key_no, manifest_hash)
             VALUES (?1, 'incoming', ?2, ?3, ?4, 'failed', ?5, '[]', 0, ?6, ?6, ?6, 0, ?7, ?8)",
            params![
                blob(&new.id),
                blob(&new.account),
                blob(&new.peer),
                new.peer_name,
                reason,
                now(),
                new.key_no.cast_signed(),
                blob(&new.manifest_hash)
            ],
        )?;
        add_history(&change, &new.id, TransferState::Failed, Some(reason))?;
        change.commit()?;
        Ok(())
    }

    pub fn transfer(&self, id: &Id) -> Result<Option<StoredTransfer>> {
        let db = self.db();
        let found = db
            .prepare_cached(&format!("{SELECT_TRANSFER} WHERE id = ?1"))?
            .query_row([blob(id)], read_transfer)
            .optional()?;
        let Some(mut found) = found else {
            return Ok(None);
        };
        complete(&db, &mut found)?;
        Ok(Some(found))
    }

    /// Transfers to show at the start: the unfinished and the most recent, newest first.
    pub fn recent_transfers(&self) -> Result<Vec<Transfer>> {
        let db = self.db();
        let mut query = db.prepare(&format!(
            "{SELECT_TRANSFER} WHERE finished_at IS NULL AND NOT damaged OR id IN
                (SELECT id FROM transfers WHERE finished_at IS NOT NULL AND direction = 'incoming'
                 AND NOT damaged ORDER BY added_at DESC, rowid DESC LIMIT ?1) OR id IN
                (SELECT id FROM transfers WHERE finished_at IS NOT NULL AND direction = 'outgoing'
                 AND NOT damaged ORDER BY added_at DESC, rowid DESC LIMIT ?1)
             ORDER BY added_at DESC, rowid DESC"
        ))?;
        let found: Vec<_> = query
            .query_map([RECENT_TRANSFERS as i64], read_transfer)?
            .collect::<Result<_, _>>()?;
        let mut transfers = Vec::with_capacity(found.len());
        for mut found in found {
            complete(&db, &mut found)?;
            transfers.push(found.view);
        }
        Ok(transfers)
    }

    /// Transfers with something left to do, oldest first, then the forgotten ones among them.
    pub fn unsettled_transfers(&self) -> Result<Vec<(Id, Direction)>> {
        let db = self.db();
        let mut query = db.prepare(
            "SELECT * FROM (SELECT id, direction FROM transfers
                WHERE settled = 0 AND NOT damaged ORDER BY added_at, rowid)
             UNION ALL SELECT id, direction FROM forgotten WHERE settled = 0",
        )?;
        let found = query
            .query_map([], |row| Ok((fixed(row, 0)?, text(row, 1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    pub fn outgoing(&self, id: &Id) -> Result<Option<Outgoing>> {
        let found = self
            .db()
            .query_row(
                "SELECT content_key, sealed_key, sealed_manifest, signature FROM transfers
                 WHERE id = ?1 AND content_key IS NOT NULL",
                [blob(id)],
                |row| {
                    Ok(Outgoing {
                        key: ContentKey(fixed::<32>(row, 0)?.0),
                        sealed_key: row.get(1)?,
                        sealed_manifest: row.get(2)?,
                        signature: fixed(row, 3)?,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    /// Replaces what was sealed, after the destination changed its key before the transfer existed.
    pub fn reseal(&self, id: &Id, key_no: u64, manifest_hash: &Hash, new: &Outgoing) -> Result<()> {
        self.db().execute(
            "UPDATE transfers SET key_no = ?2, manifest_hash = ?3, content_key = ?4,
                sealed_key = ?5, sealed_manifest = ?6, signature = ?7
             WHERE id = ?1",
            params![
                blob(id),
                key_no.cast_signed(),
                blob(manifest_hash),
                new.key.0.as_slice(),
                new.sealed_key,
                new.sealed_manifest,
                blob(&new.signature)
            ],
        )?;
        Ok(())
    }

    /// Moves an unfinished transfer to another state. False if it had already finished, or the
    /// person changed its course meanwhile.
    pub fn advance(&self, id: &Id, from: TransferState, to: TransferState) -> Result<bool> {
        self.change_state(id, Some(from), to, None)
    }

    /// Ends a transfer. False if it had ended before.
    pub fn finish(&self, id: &Id, state: TransferState, reason: Option<&str>) -> Result<bool> {
        self.change_state(id, None, state, reason)
    }

    fn change_state(
        &self,
        id: &Id,
        from: Option<TransferState>,
        to: TransferState,
        reason: Option<&str>,
    ) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        let finished_at = to.is_finished().then(now);
        let changed = change.execute(
            "UPDATE transfers SET state = ?2, reason = ?3, finished_at = ?4, trouble = NULL,
                unread = direction = 'incoming' AND ?2 = 'delivered'
             WHERE id = ?1 AND finished_at IS NULL AND (?5 IS NULL OR state = ?5)",
            params![
                blob(id),
                to_text(&to),
                reason,
                finished_at,
                from.map(|state| to_text(&state))
            ],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        change.execute(
            "UPDATE moves SET paused = 0, redirect_to = CASE WHEN ?2 THEN NULL ELSE redirect_to END
             WHERE transfer = ?1",
            params![blob(id), to.is_finished()],
        )?;
        add_history(&change, id, to, reason)?;
        change.commit()?;
        Ok(true)
    }

    /// A canceled, expired or failed transfer that was delivered after all. Nothing happens to one
    /// that was forgotten.
    pub fn deliver_late(&self, id: &Id) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        let changed = change.execute(
            "UPDATE transfers SET state = 'delivered', reason = NULL, trouble = NULL,
                done_bytes = total_bytes, finished_at = ?2
             WHERE id = ?1",
            params![blob(id), now()],
        )?;
        if changed == 0 {
            return Ok(());
        }
        add_history(&change, id, TransferState::Delivered, None)?;
        change.commit()?;
        Ok(())
    }

    /// Whether something of a transfer from an earlier version can't be read. Nothing can be done
    /// with it.
    pub fn is_damaged(&self, id: &Id) -> Result<bool> {
        let db = self.db();
        let mut query = db.prepare_cached("SELECT 1 FROM transfers WHERE id = ?1 AND damaged")?;
        Ok(query.exists([blob(id)])?)
    }

    /// Every folder transfers were received in.
    pub fn roots(&self) -> Result<Vec<PathBuf>> {
        let db = self.db();
        let mut query = db.prepare(
            "SELECT root FROM transfers WHERE root IS NOT NULL AND NOT damaged
             UNION SELECT root FROM forgotten WHERE root IS NOT NULL",
        )?;
        let found = query
            .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    /// Marks a transfer as over for the server too, and drops what only sending it needed.
    pub fn settle(&self, id: &Id) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        change.execute(
            "UPDATE transfers SET settled = 1, trouble = NULL, content_key = NULL, sealed_key = NULL,
                sealed_manifest = NULL, signature = NULL
             WHERE id = ?1",
            [blob(id)],
        )?;
        change.execute(
            "UPDATE forgotten SET settled = 1, root = NULL WHERE id = ?1",
            [blob(id)],
        )?;
        change.execute("DELETE FROM pieces WHERE transfer = ?1", [blob(id)])?;
        change.commit()?;
        Ok(())
    }

    /// False if nothing changed. A finished transfer has none, and neither has a paused one.
    pub fn set_trouble(&self, id: &Id, trouble: Option<&Trouble>) -> Result<bool> {
        let changed = self.db().execute(
            "UPDATE transfers SET trouble = ?2
             WHERE id = ?1 AND finished_at IS NULL AND trouble IS NOT ?2
                AND NOT EXISTS (SELECT 1 FROM moves WHERE transfer = ?1 AND paused)",
            params![blob(id), trouble.map(to_json)],
        )?;
        Ok(changed > 0)
    }

    pub fn set_done(&self, id: &Id, done_bytes: u64) -> Result<()> {
        self.db().execute(
            "UPDATE transfers SET done_bytes = ?2 WHERE id = ?1",
            params![blob(id), done_bytes.cast_signed()],
        )?;
        Ok(())
    }

    /// Records until when the server keeps a transfer. False if that was known.
    pub fn set_expiry(&self, id: &Id, expires_at: Option<i64>) -> Result<bool> {
        let changed = self.db().execute(
            "UPDATE transfers SET expires_at = ?2 WHERE id = ?1 AND expires_at IS NOT ?2",
            params![blob(id), expires_at],
        )?;
        Ok(changed > 0)
    }

    pub fn set_root(&self, id: &Id, root: &Path) -> Result<()> {
        self.db().execute(
            "UPDATE transfers SET root = ?2 WHERE id = ?1",
            params![blob(id), to_path(root)],
        )?;
        Ok(())
    }

    /// Records what a received transfer's files are called on disk.
    pub fn set_names(&self, id: &Id, names: &[String]) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        for (position, name) in names.iter().enumerate() {
            change.execute(
                "UPDATE files SET name = ?3, format = ?4 WHERE transfer = ?1 AND position = ?2",
                params![blob(id), position as i64, name, kinds::format(name)],
            )?;
        }
        library::work_out_kinds(&change, id)?;
        change.commit()?;
        Ok(())
    }

    /// Notes where a transfer is about to be moved, so a restart in between can tell whether it
    /// was. False if the person declined or paused it meanwhile.
    pub fn begin_saving(&self, id: &Id, folder: &Path, files: &[String]) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        let changed = change.execute(
            "UPDATE transfers SET state = 'saving', folder = ?2, trouble = NULL
             WHERE id = ?1 AND state IN ('receiving', 'saving')
                AND NOT EXISTS (SELECT 1 FROM moves WHERE transfer = ?1 AND paused)",
            params![blob(id), to_path(folder)],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        for (position, name) in files.iter().enumerate() {
            change.execute(
                "UPDATE files SET path = ?3 WHERE transfer = ?1 AND position = ?2",
                params![blob(id), position as i64, to_path(&folder.join(name))],
            )?;
        }
        change.commit()?;
        Ok(true)
    }

    /// Where `begin_saving` said a transfer goes.
    pub fn saving_to(&self, id: &Id) -> Result<Option<PathBuf>> {
        let folder: Option<String> = self.db().query_row(
            "SELECT folder FROM transfers WHERE id = ?1",
            [blob(id)],
            |row| row.get(0),
        )?;
        Ok(folder.map(PathBuf::from))
    }

    // Pieces

    /// Nothing happens to a transfer that's gone: a piece of it may have been on its way.
    pub fn add_pieces(&self, id: &Id, pieces: &[(u64, Hash)]) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        {
            let mut insert = change.prepare_cached(
                "INSERT OR REPLACE INTO pieces
                        SELECT id, ?2, ?3 FROM transfers WHERE id = ?1 AND settled = 0",
            )?;
            for (chunk, hash) in pieces {
                insert.execute(params![blob(id), chunk.cast_signed(), blob(hash)])?;
            }
        }
        change.commit()?;
        Ok(())
    }

    pub fn piece(&self, id: &Id, chunk: u64) -> Result<Option<Hash>> {
        let db = self.db();
        let found = db
            .prepare_cached("SELECT hash FROM pieces WHERE transfer = ?1 AND chunk = ?2")?
            .query_row(params![blob(id), chunk.cast_signed()], |row| fixed(row, 0))
            .optional()?;
        Ok(found)
    }

    /// The pieces of a transfer, in order.
    pub fn pieces(&self, id: &Id) -> Result<Vec<(u64, Hash)>> {
        let db = self.db();
        let mut query =
            db.prepare_cached("SELECT chunk, hash FROM pieces WHERE transfer = ?1 ORDER BY chunk")?;
        let found = query
            .query_map([blob(id)], |row| {
                Ok((row.get::<_, i64>(0)?.cast_unsigned(), fixed(row, 1)?))
            })?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    pub fn remove_pieces(&self, id: &Id, chunks: &[u64]) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        for chunk in chunks {
            change.execute(
                "DELETE FROM pieces WHERE transfer = ?1 AND chunk = ?2",
                params![blob(id), chunk.cast_signed()],
            )?;
        }
        change.commit()?;
        Ok(())
    }
}

const SELECT_TRANSFER: &str = "SELECT id, direction, account, peer, peer_name, state, reason,
    trouble, settled, text, total_bytes, done_bytes, added_at, finished_at, root, folder, key_no,
    manifest_hash, expires_at FROM transfers";

fn read_transfer(row: &Row<'_>) -> rusqlite::Result<StoredTransfer> {
    let path = |at| {
        row.get::<_, Option<String>>(at)
            .map(|p| p.map(PathBuf::from))
    };
    let trouble: Option<String> = row.get(7)?;
    let state = text(row, 5)?;
    let stage = stage_of(state, trouble.is_some());
    Ok(StoredTransfer {
        view: Transfer {
            id: fixed(row, 0)?,
            direction: text(row, 1)?,
            peer: fixed(row, 3)?,
            peer_name: row.get(4)?,
            state,
            reason: row.get(6)?,
            trouble: trouble.and_then(|t| serde_json::from_str(&t).ok()),
            text: row.get(9)?,
            tags: vec![],
            files: vec![],
            total_bytes: row.get::<_, i64>(10)?.cast_unsigned(),
            done_bytes: row.get::<_, i64>(11)?.cast_unsigned(),
            stage,
            bytes_per_second: None,
            seconds_left: None,
            saved_bytes: 0,
            retries: 0,
            route: None,
            redirect_to: None,
            also_received_by: vec![],
            // Chosen before the files are there, so only a saved transfer shows it.
            folder: path(15)?.filter(|_| state == TransferState::Delivered),
            added_at: row.get(12)?,
            finished_at: row.get(13)?,
            expires_at: row.get(18)?,
        },
        account: fixed(row, 2)?,
        settled: row.get(8)?,
        paused: false,
        redirect_to: None,
        tally: Tally::default(),
        root: path(14)?,
        key_no: row.get::<_, i64>(16)?.cast_unsigned(),
        manifest_hash: fixed(row, 17)?,
    })
}

/// Adds what's in the other tables.
fn complete(db: &Connection, found: &mut StoredTransfer) -> Result<()> {
    let view = &mut found.view;
    let moves = moves::read(db, &view.id)?;
    view.files = files_of(db, &view.id)?;
    view.tags = tags::names_of(db, &view.id)?;
    // Pieces go in order, so this is where each file is, but for the last few.
    let mut left = view.done_bytes;
    for file in &mut view.files {
        file.done_bytes = file.size.min(left);
        left -= file.done_bytes;
    }
    view.saved_bytes = moves.tally.saved_bytes;
    view.retries = moves.tally.retries;
    view.route = moves.tally.route();
    if moves.paused {
        view.stage = Some(Stage::Paused);
    }
    // Going back to the first device is no other device.
    view.redirect_to = moves.redirect_to.filter(|to| *to != view.peer);
    view.also_received_by = moves::also_received_by(db, &view.id)?;
    found.paused = moves.paused;
    found.redirect_to = moves.redirect_to;
    found.tally = moves.tally;
    Ok(())
}

/// What a transfer is doing, as far as its record tells.
fn stage_of(state: TransferState, has_trouble: bool) -> Option<Stage> {
    match state {
        TransferState::Receiving | TransferState::Sending | TransferState::Saving
            if has_trouble =>
        {
            Some(Stage::Waiting)
        }
        TransferState::Receiving | TransferState::Sending => Some(Stage::Preparing),
        TransferState::Saving => Some(Stage::Finishing),
        TransferState::Sent => Some(Stage::WaitingForDevice),
        _ => None,
    }
}

fn files_of(db: &Connection, id: &Id) -> Result<Vec<TransferFile>> {
    let mut query = db.prepare_cached(
        "SELECT f.name, f.size, CASE WHEN t.direction = 'outgoing' OR t.state = 'delivered' THEN f.path END
         FROM files f JOIN transfers t ON t.id = f.transfer
         WHERE f.transfer = ?1 ORDER BY f.position",
    )?;
    let read = |row: &Row<'_>| {
        Ok(TransferFile {
            name: row.get(0)?,
            size: row.get::<_, i64>(1)?.cast_unsigned(),
            done_bytes: 0,
            path: row.get::<_, Option<String>>(2)?.map(PathBuf::from),
        })
    };
    let files = query
        .query_map([blob(id)], read)?
        .collect::<Result<_, _>>()?;
    Ok(files)
}

/// Its row gets the next number, unless it takes the place of another one.
fn insert_transfer(
    db: &Connection,
    new: &NewTransfer<'_>,
    added_at: i64,
    number: Option<i64>,
) -> Result<()> {
    let (direction, state) = match new.outgoing {
        Some(_) => (Direction::Outgoing, TransferState::Sending),
        None => (Direction::Incoming, TransferState::Receiving),
    };
    let sealed = new.outgoing.map(|(sealed, _)| sealed);
    db.execute(
        "INSERT INTO transfers (rowid, id, direction, account, peer, peer_name, state, text, tags,
            total_bytes, created_at, added_at, chunk_size, key_no, manifest_hash, content_key,
            sealed_key, sealed_manifest, signature)
         VALUES (:number, :id, :direction, :account, :peer, :peer_name, :state, :text, :tags,
            :total_bytes, :created_at, :now, :chunk_size, :key_no, :manifest_hash,
            :content_key, :sealed_key, :sealed_manifest, :signature)",
        named_params! {
            ":number": number,
            ":id": blob(&new.id),
            ":direction": to_text(&direction),
            ":account": blob(&new.account),
            ":peer": blob(&new.peer),
            ":peer_name": new.peer_name,
            ":state": to_text(&state),
            ":text": new.manifest.text,
            ":tags": to_json(&new.manifest.tags),
            ":total_bytes": new.manifest.total_size().cast_signed(),
            ":created_at": new.manifest.created_at,
            ":now": added_at,
            ":chunk_size": new.manifest.chunk_size.cast_signed(),
            ":key_no": new.key_no.cast_signed(),
            ":manifest_hash": blob(&new.manifest_hash),
            ":content_key": sealed.map(|s| s.key.0.as_slice()),
            ":sealed_key": sealed.map(|s| s.sealed_key.as_slice()),
            ":sealed_manifest": sealed.map(|s| s.sealed_manifest.as_slice()),
            ":signature": sealed.map(|s| s.signature.0.as_slice()),
        },
    )?;
    for (position, file) in new.manifest.files.iter().enumerate() {
        let path = new.outgoing.map(|(_, paths)| to_path(&paths[position]));
        db.execute(
            "INSERT INTO files (transfer, position, name, size, media_type, modified_at, path, format)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                blob(&new.id),
                position as i64,
                file.name,
                file.size.cast_signed(),
                file.media_type,
                file.modified_at,
                path,
                kinds::format(&file.name)
            ],
        )?;
    }
    library::work_out_kinds(db, &new.id)?;
    add_history(db, &new.id, state, None)
}

fn add_history(db: &Connection, id: &Id, state: TransferState, detail: Option<&str>) -> Result<()> {
    db.execute(
        "INSERT INTO history VALUES (?1, ?2, ?3, ?4)",
        params![blob(id), now(), to_text(&state), detail],
    )?;
    Ok(())
}

fn blob<const N: usize>(value: &Fixed<N>) -> &[u8] {
    &value.0
}

fn fixed<const N: usize>(row: &Row<'_>, at: usize) -> rusqlite::Result<Fixed<N>> {
    let bytes = row.get_ref(at)?.as_blob()?;
    Fixed::from_slice(bytes).map_err(|e| unreadable(at, Type::Blob, e))
}

fn optional<const N: usize>(row: &Row<'_>, at: usize) -> rusqlite::Result<Option<Fixed<N>>> {
    match row.get_ref(at)?.data_type() {
        Type::Null => Ok(None),
        _ => fixed(row, at).map(Some),
    }
}

fn to_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("the engine's own types are valid JSON")
}

fn json<T: DeserializeOwned>(row: &Row<'_>, at: usize) -> rusqlite::Result<T> {
    serde_json::from_str(row.get_ref(at)?.as_str()?).map_err(|e| unreadable(at, Type::Text, e))
}

/// An enum's name, without JSON's quotes.
fn to_text(value: &impl Serialize) -> String {
    to_json(value).trim_matches('"').to_owned()
}

fn text<T: DeserializeOwned>(row: &Row<'_>, at: usize) -> rusqlite::Result<T> {
    let name = row.get_ref(at)?.as_str()?;
    serde_json::from_value(name.into()).map_err(|e| unreadable(at, Type::Text, e))
}

fn unreadable(
    at: usize,
    kind: Type,
    error: impl std::error::Error + Send + Sync + 'static,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(at, kind, Box::new(error))
}

/// Windows paths as text. Names Unicode can't write are refused before they get here.
fn to_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_database_is_refused_untouched() {
        let file = std::env::temp_dir().join(format!("plop-test-newer-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let db = Connection::open(&file).unwrap();
        db.pragma_update(None, "user_version", 99).unwrap();
        drop(db);
        let before = std::fs::read(&file).unwrap();
        assert!(matches!(
            Store::open(&file, |_| Ok(u64::MAX)),
            Err(Error::NewerDatabase {
                found: 99,
                known: 5
            })
        ));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_database_from_the_first_version_keeps_what_it_has() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(MIGRATIONS[0].0).unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        db.execute(
            "INSERT INTO transfers (id, direction, account, peer, peer_name, state, tags,
                total_bytes, created_at, added_at, finished_at, chunk_size, key_no, manifest_hash)
             VALUES (?1, 'incoming', ?1, ?1, 'Phone', 'delivered', '[]', 0, 1, 1, 1, 0, 1, ?2)",
            params![[1u8; 16], [2u8; 32]],
        )
        .unwrap();
        let store = Store::prepare(db).unwrap();
        let kept = store.recent_transfers().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!((kept[0].added_at, kept[0].expires_at), (1, None));
    }

    #[test]
    fn settings_are_kept() {
        let store = Store::prepare(Connection::open_in_memory().unwrap()).unwrap();
        assert_eq!(store.setting::<u8>("a").unwrap(), None);
        store.set("a", &1).unwrap();
        store.set("a", &2).unwrap();
        assert_eq!(store.setting::<u8>("a").unwrap(), Some(2));
        store.unset("a").unwrap();
        assert_eq!(store.setting::<u8>("a").unwrap(), None);
    }

    #[test]
    fn a_devices_keys_never_go_back() {
        use plop_protocol::Identity;
        let store = Store::prepare(Connection::open_in_memory().unwrap()).unwrap();
        let account = Id::random();
        let (signing, first, second) = ([1; 32], [2; 32], [3; 32]);
        let keys = |secret: &[u8; 32], key_no| {
            Identity::from_secrets(&signing, secret, key_no)
                .unwrap()
                .statement(&account)
        };
        let id = plop_protocol::device_id(&keys(&first, 1).sign_pub);
        let save = |keys: KeyStatement| {
            store
                .save_devices(&[DeviceRecord {
                    id,
                    kind: "web".into(),
                    platform: String::new(),
                    name: "Phone".into(),
                    state: DeviceState::Trusted,
                    keys,
                    capabilities: Capabilities::default(),
                    online: false,
                    last_seen_at: None,
                    default_destination: None,
                    push: false,
                }])
                .unwrap();
            let device = store.devices().unwrap().remove(0);
            (device.keys.key_no, device.keys.enc_pub, device.keys_refused)
        };
        let (one, two) = (keys(&first, 1), keys(&second, 2));
        assert_eq!(save(two.clone()), (2, two.enc_pub, false));
        assert_eq!(save(one), (2, two.enc_pub, true), "a lower number");
        assert_eq!(save(keys(&first, 2)), (2, two.enc_pub, true), "a swap");
        assert_eq!(save(two.clone()), (2, two.enc_pub, false));
        store.save_devices(&[]).unwrap();
        assert!(!store.devices().unwrap()[0].listed, "still known");
    }
}
