//! What the person asked of a transfer on its way, and how its bytes fared.

use plop_protocol::{Hash, Id};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{NewTransfer, Store, blob, fixed, insert_transfer, now, optional};
use crate::error::Result;
use crate::view::{Recipient, TransferRoute};

/// What the destination's receipt for a transfer is checked against.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Addressed {
    pub id: Id,
    pub account: Id,
    pub peer: Id,
    pub key_no: u64,
    pub manifest_hash: Hash,
}

/// How a transfer's bytes fared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    /// How much less went over the network because it was compressed.
    pub saved_bytes: u64,
    /// How often a piece had to be moved again.
    pub retries: u32,
    /// What moved which way, counted before compression.
    pub direct_bytes: u64,
    pub server_bytes: u64,
}

impl Tally {
    pub fn route(&self) -> Option<TransferRoute> {
        match (self.direct_bytes, self.server_bytes) {
            (0, 0) => None,
            (_, 0) => Some(TransferRoute::Direct),
            (0, _) => Some(TransferRoute::Server),
            (direct_bytes, server_bytes) => Some(TransferRoute::Both {
                direct_bytes,
                server_bytes,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Moves {
    pub paused: bool,
    /// The device it goes to instead, once the server gave it back. Its own one if the person
    /// changed their mind, until it's known that the server still has it.
    pub redirect_to: Option<Id>,
    pub tally: Tally,
}

/// Why a new transfer takes the place of another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Replacing {
    /// The server stopped waiting for the rest of it.
    Expired,
    /// The person sent it to another device.
    Redirected,
}

pub(super) fn read(db: &Connection, id: &Id) -> Result<Moves> {
    let read = |row: &Row<'_>| {
        let count = |at| row.get::<_, i64>(at).map(i64::cast_unsigned);
        Ok(Moves {
            paused: row.get(0)?,
            redirect_to: optional(row, 1)?,
            tally: Tally {
                saved_bytes: count(2)?,
                retries: row.get(3)?,
                direct_bytes: count(4)?,
                server_bytes: count(5)?,
            },
        })
    };
    let found = db
        .prepare_cached(
            "SELECT paused, redirect_to, saved_bytes, retries, direct_bytes, server_bytes
             FROM moves WHERE transfer = ?1",
        )?
        .query_row([blob(id)], read)
        .optional()?;
    Ok(found.unwrap_or_default())
}

/// The devices that received an item besides the one it went to last.
pub(super) fn also_received_by(db: &Connection, item: &Id) -> Result<Vec<Recipient>> {
    let mut query = db.prepare_cached(
        "SELECT a.peer, ifnull(d.name, a.peer_name) FROM also_received a
         JOIN transfers t ON t.id = a.item LEFT JOIN devices d ON d.id = a.peer
         WHERE a.item = ?1 AND a.peer <> t.peer ORDER BY 2, 1",
    )?;
    let read = |row: &Row<'_>| {
        Ok(Recipient {
            id: fixed(row, 0)?,
            name: row.get(1)?,
        })
    };
    let found = query
        .query_map([blob(item)], read)?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

/// Keeps what the receipt of the device it's taken back from is checked against.
fn remember_taken_back(db: &Connection, old: &Id, item: &Id) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO taken_back
            SELECT id, ?2, account, peer, peer_name, key_no, manifest_hash FROM transfers
            WHERE id = ?1",
        params![blob(old), blob(item)],
    )?;
    Ok(())
}

impl Store {
    /// False if it's too late: everything is on the server already, or it's being saved.
    pub fn pause(&self, id: &Id) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        let changed = change.execute(
            "INSERT INTO moves (transfer, paused)
                SELECT id, 1 FROM transfers WHERE id = ?1 AND state IN ('sending', 'receiving')
             ON CONFLICT DO UPDATE SET paused = 1",
            [blob(id)],
        )?;
        // Nothing is in its way any more, since it isn't going anywhere.
        change.execute(
            "UPDATE transfers SET trouble = NULL WHERE id = ?1 AND ?2",
            params![blob(id), changed > 0],
        )?;
        change.commit()?;
        Ok(changed > 0)
    }

    /// Lets a transfer go on. However long it was paused, that doesn't count as a failed start.
    pub fn resume(&self, id: &Id) -> Result<()> {
        self.db().execute(
            "UPDATE moves SET paused = 0, forgiven =
                (SELECT count(*) FROM history WHERE transfer = ?1 AND state = 'sending')
             WHERE transfer = ?1 AND paused",
            [blob(id)],
        )?;
        Ok(())
    }

    /// Whether the person asked for something else than to go on with it: a pause, or another
    /// device.
    pub fn is_asked(&self, id: &Id) -> Result<bool> {
        let moves = read(&self.db(), id)?;
        Ok(moves.paused || moves.redirect_to.is_some())
    }

    /// Notes which device an unfinished send goes to instead. False if it's over.
    pub fn redirect(&self, id: &Id, to: &Id) -> Result<bool> {
        let changed = self.db().execute(
            "INSERT INTO moves (transfer, redirect_to)
                SELECT id, ?2 FROM transfers WHERE id = ?1 AND state IN ('sending', 'sent')
             ON CONFLICT DO UPDATE SET redirect_to = ?2",
            params![blob(id), blob(to)],
        )?;
        Ok(changed > 0)
    }

    /// Nothing happens if the person chose yet another device meanwhile.
    pub fn forget_redirect(&self, id: &Id, to: &Id) -> Result<()> {
        let sql = "UPDATE moves SET redirect_to = NULL WHERE transfer = ?1 AND redirect_to = ?2";
        self.db().execute(sql, params![blob(id), blob(to)])?;
        Ok(())
    }

    /// Records how far a transfer is, and how its bytes fared. Nothing happens to one that's gone.
    pub fn set_progress(&self, id: &Id, done_bytes: u64, tally: &Tally) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        let changed = change.execute(
            "UPDATE transfers SET done_bytes = ?2 WHERE id = ?1",
            params![blob(id), done_bytes.cast_signed()],
        )?;
        if changed > 0 {
            change.execute(
                "INSERT INTO moves (transfer, saved_bytes, retries, direct_bytes, server_bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET saved_bytes = ?2, retries = ?3, direct_bytes = ?4,
                    server_bytes = ?5",
                params![
                    blob(id),
                    tally.saved_bytes.cast_signed(),
                    tally.retries,
                    tally.direct_bytes.cast_signed(),
                    tally.server_bytes.cast_signed()
                ],
            )?;
        }
        change.commit()?;
        Ok(())
    }

    /// How often an outgoing transfer was started, counting the ones it replaced but not those a
    /// pause cost.
    pub fn starts(&self, id: &Id) -> Result<u64> {
        let count = "SELECT count(*) - ifnull((SELECT forgiven FROM moves WHERE transfer = ?1), 0)
             FROM history WHERE transfer = ?1 AND state = 'sending'";
        let starts: i64 = self.db().query_row(count, [blob(id)], |row| row.get(0))?;
        Ok(starts.max(0).cast_unsigned())
    }

    /// When an outgoing transfer was started for the first time, counting the ones it replaced.
    pub fn begun_at(&self, id: &Id) -> Result<i64> {
        let first = "SELECT ifnull(min(at), ?2) FROM history WHERE transfer = ?1";
        let at = self
            .db()
            .query_row(first, params![blob(id), now()], |row| row.get(0))?;
        Ok(at)
    }

    /// Puts a new transfer in the place of an unfinished one, with what the person did to that one.
    /// False if they canceled it meanwhile, or chose another device than the new one goes to.
    pub fn replace_transfer(
        &self,
        old: &Id,
        new: &NewTransfer<'_>,
        why: Replacing,
    ) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        let place = change
            .query_row(
                "SELECT rowid, added_at, favorite FROM transfers
                 WHERE id = ?1 AND state IN ('sending', 'sent') AND finished_at IS NULL",
                [blob(old)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, bool>(2)?)),
            )
            .optional()?;
        let Some((number, added_at, favorite)) = place else {
            return Ok(false);
        };
        if why == Replacing::Redirected && read(&change, old)?.redirect_to != Some(new.peer) {
            return Ok(false);
        }
        let both = params![blob(old), blob(&new.id)];
        for table in ["item_tags", "taken_back", "also_received"] {
            let sql = format!("UPDATE {table} SET item = ?2 WHERE item = ?1");
            change.execute(&sql, both)?;
        }
        match why {
            Replacing::Expired => {
                change.execute("UPDATE history SET transfer = ?2 WHERE transfer = ?1", both)?;
                change.execute(
                    "INSERT INTO moves (transfer, paused, redirect_to, forgiven)
                        SELECT ?2, paused, redirect_to, forgiven FROM moves WHERE transfer = ?1",
                    both,
                )?;
            }
            // To its new device it was never sent before.
            Replacing::Redirected => {
                remember_taken_back(&change, old, &new.id)?;
                change.execute(
                    "INSERT INTO moves (transfer, paused)
                        SELECT ?2, paused FROM moves WHERE transfer = ?1",
                    both,
                )?;
            }
        }
        for table in ["pieces", "files", "history", "moves"] {
            let sql = format!("DELETE FROM {table} WHERE transfer = ?1");
            change.execute(&sql, [blob(old)])?;
        }
        change.execute("DELETE FROM transfers WHERE id = ?1", [blob(old)])?;
        // With the same number it's also listed in the same place.
        insert_transfer(&change, new, added_at, Some(number))?;
        change.execute(
            "UPDATE transfers SET favorite = ?2 WHERE id = ?1",
            params![blob(&new.id), favorite],
        )?;
        change.commit()?;
        Ok(true)
    }

    /// Names the device that a taken back transfer was meant for next, before it ends without being
    /// sent there. False if the person chose yet another one meanwhile.
    pub fn address_anew(&self, id: &Id, to: &Id, name: &str) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        if read(&change, id)?.redirect_to != Some(*to) {
            return Ok(false);
        }
        remember_taken_back(&change, id, id)?;
        change.execute(
            "UPDATE transfers SET peer = ?2, peer_name = ?3 WHERE id = ?1 AND peer <> ?2",
            params![blob(id), blob(to), name],
        )?;
        change.commit()?;
        Ok(true)
    }

    // Transfers that were taken back

    pub fn all_taken_back(&self) -> Result<Vec<Id>> {
        let db = self.db();
        let mut query = db.prepare_cached("SELECT id FROM taken_back")?;
        let found = query
            .query_map([], |row| fixed(row, 0))?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    pub fn taken_back(&self, id: &Id) -> Result<Option<Addressed>> {
        let read = |row: &Row<'_>| {
            Ok(Addressed {
                id: *id,
                account: fixed(row, 0)?,
                peer: fixed(row, 1)?,
                key_no: row.get::<_, i64>(2)?.cast_unsigned(),
                manifest_hash: fixed(row, 3)?,
            })
        };
        let db = self.db();
        let found = db
            .prepare_cached(
                "SELECT account, peer, key_no, manifest_hash FROM taken_back WHERE id = ?1",
            )?
            .query_row([blob(id)], read)
            .optional()?;
        Ok(found)
    }

    /// Nothing more is to be heard of a transfer that was taken back: the device had received it
    /// before, or never did. Returns the item in its place, if there still is one.
    pub fn end_taken_back(&self, id: &Id, had_received: bool) -> Result<Option<Id>> {
        let mut db = self.db();
        let change = db.transaction()?;
        let item = change
            .query_row(
                "SELECT item FROM taken_back WHERE id = ?1",
                [blob(id)],
                |row| fixed(row, 0),
            )
            .optional()?;
        if had_received {
            change.execute(
                "INSERT OR IGNORE INTO also_received
                    SELECT item, peer, peer_name FROM taken_back WHERE id = ?1",
                [blob(id)],
            )?;
        }
        change.execute("DELETE FROM taken_back WHERE id = ?1", [blob(id)])?;
        change.commit()?;
        Ok(item)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use plop_protocol::{ContentKey, FileEntry, Fixed, Manifest};

    use super::super::Outgoing;
    use super::*;
    use crate::view::{Stage, TransferState, Trouble};

    fn store() -> Store {
        Store::prepare(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn with_new<T>(id: Id, is_sent: bool, then: impl FnOnce(&NewTransfer<'_>) -> T) -> T {
        let file = |size| FileEntry {
            name: format!("{size}.bin"),
            size,
            media_type: None,
            modified_at: None,
        };
        let manifest = Manifest {
            v: 1,
            created_at: 1,
            text: None,
            tags: vec!["Work".into()],
            chunk_size: 4 << 20,
            files: vec![file(10), file(20)],
        };
        let sealed = Outgoing {
            key: ContentKey::random(),
            sealed_key: vec![1],
            sealed_manifest: vec![2],
            signature: Fixed([3; 64]),
        };
        let paths = [PathBuf::from("C:\\a"), PathBuf::from("C:\\b")];
        then(&NewTransfer {
            id,
            account: Fixed([1; 16]),
            peer: Fixed([2; 16]),
            peer_name: "Phone",
            key_no: 1,
            manifest: &manifest,
            manifest_hash: Fixed([4; 32]),
            outgoing: is_sent.then_some((&sealed, &paths[..])),
        })
    }

    fn add(store: &Store, is_sent: bool) -> Id {
        let id = Id::random();
        with_new(id, is_sent, |new| store.add_transfer(new)).unwrap();
        id
    }

    fn replace(store: &Store, old: &Id, why: Replacing) -> Option<Id> {
        let id = Id::random();
        let replaced = with_new(id, true, |new| store.replace_transfer(old, new, why));
        replaced.unwrap().then_some(id)
    }

    /// Lets a new transfer to another device take its place.
    fn redirect(store: &Store, old: &Id, to: Id) -> Id {
        let id = Id::random();
        with_new(id, true, |new| {
            let new = NewTransfer {
                peer: to,
                manifest_hash: Fixed([5; 32]),
                ..*new
            };
            assert!(
                store
                    .replace_transfer(old, &new, Replacing::Redirected)
                    .unwrap()
            );
        });
        id
    }

    #[test]
    fn only_what_still_moves_can_be_paused() {
        let store = store();
        let receiving = add(&store, false);
        store
            .set_trouble(&receiving, Some(&Trouble::Offline))
            .unwrap();
        assert!(store.pause(&receiving).unwrap());
        let found = store.transfer(&receiving).unwrap().unwrap();
        assert!(found.paused);
        assert_eq!(found.view.stage, Some(Stage::Paused));
        assert_eq!(found.view.trouble, None);
        // A paused one waits for nothing, and doesn't appear in the receive folder.
        assert!(
            !store
                .set_trouble(&receiving, Some(&Trouble::Offline))
                .unwrap()
        );
        let folder = PathBuf::from("C:\\Plop");
        assert!(!store.begin_saving(&receiving, &folder, &[]).unwrap());
        store.resume(&receiving).unwrap();
        assert!(store.begin_saving(&receiving, &folder, &[]).unwrap());
        assert!(!store.pause(&receiving).unwrap(), "it's being saved");

        let sent = add(&store, true);
        let (sending, done) = (TransferState::Sending, TransferState::Sent);
        assert!(store.pause(&sent).unwrap());
        // Everything arrived just before it was paused.
        assert!(store.advance(&sent, sending, done).unwrap());
        assert!(!store.is_asked(&sent).unwrap());
        assert!(!store.pause(&sent).unwrap());
        assert!(!store.pause(&Id::random()).unwrap());
    }

    #[test]
    fn a_pause_is_no_failed_start() {
        let store = store();
        let mut id = add(&store, true);
        for starts in 2..=3 {
            id = replace(&store, &id, Replacing::Expired).unwrap();
            assert_eq!(store.starts(&id).unwrap(), starts);
        }
        store.pause(&id).unwrap();
        store.resume(&id).unwrap();
        id = replace(&store, &id, Replacing::Expired).unwrap();
        assert_eq!(store.starts(&id).unwrap(), 1);
        // Resuming what isn't paused forgives nothing.
        id = replace(&store, &id, Replacing::Expired).unwrap();
        store.resume(&id).unwrap();
        assert_eq!(store.starts(&id).unwrap(), 2);
    }

    #[test]
    fn a_redirected_one_starts_afresh_and_a_canceled_one_not_at_all() {
        let store = store();
        let old = add(&store, true);
        let tally = Tally {
            saved_bytes: 5,
            retries: 2,
            direct_bytes: 0,
            server_bytes: 15,
        };
        store.set_progress(&old, 15, &tally).unwrap();
        store.pause(&old).unwrap();
        let (peer, other) = (Fixed([2; 16]), Fixed([9; 16]));
        assert!(store.redirect(&old, &other).unwrap());
        let found = store.transfer(&old).unwrap().unwrap();
        assert_eq!(found.redirect_to, Some(other));
        assert_eq!(found.view.redirect_to, Some(other));
        // It was about to go to one device when the person chose another.
        assert_eq!(replace(&store, &old, Replacing::Redirected), None);
        store.forget_redirect(&old, &peer).unwrap();
        assert!(store.is_asked(&old).unwrap());
        store.redirect(&old, &peer).unwrap();
        let found = store.transfer(&old).unwrap().unwrap();
        assert_eq!(
            (found.redirect_to, found.view.redirect_to),
            (Some(peer), None)
        );
        assert_eq!((found.tally, found.view.saved_bytes), (tally, 5));
        assert_eq!(found.view.route, Some(TransferRoute::Server));
        let done: Vec<_> = found.view.files.iter().map(|f| f.done_bytes).collect();
        assert_eq!(done, [10, 5]);

        let new = replace(&store, &old, Replacing::Redirected).unwrap();
        assert!(store.transfer(&old).unwrap().is_none());
        let found = store.transfer(&new).unwrap().unwrap();
        assert!(found.paused);
        assert_eq!((found.redirect_to, found.tally), (None, Tally::default()));
        assert_eq!(store.starts(&new).unwrap(), 1);
        assert_eq!(found.view.tags, ["Work"]);

        store.redirect(&new, &other).unwrap();
        store.finish(&new, TransferState::Canceled, None).unwrap();
        let found = store.transfer(&new).unwrap().unwrap();
        assert_eq!((found.paused, found.redirect_to), (false, None));
        assert!(!store.redirect(&new, &other).unwrap());
        assert_eq!(replace(&store, &new, Replacing::Redirected), None);
        store.forget(&[new]).unwrap();
        for table in ["moves", "taken_back", "also_received"] {
            let left = format!("SELECT count(*) FROM {table}");
            let left: i64 = store.db().query_row(&left, [], |row| row.get(0)).unwrap();
            assert_eq!(left, 0, "{table}");
        }
    }

    #[test]
    fn whoever_received_it_before_is_known_until_the_item_is_forgotten() {
        let store = store();
        let first = add(&store, true);
        let other = Fixed([9; 16]);
        store.redirect(&first, &other).unwrap();
        let sent = store.transfer(&first).unwrap().unwrap().addressed();
        // It goes to another one, and there it has to start over.
        let second = redirect(&store, &first, other);
        let third = replace(&store, &second, Replacing::Expired).unwrap();
        assert_eq!(store.all_taken_back().unwrap(), [first]);
        let kept = store.taken_back(&first).unwrap().unwrap();
        assert_eq!(
            (kept.id, kept.peer, kept.manifest_hash),
            (first, sent.peer, sent.manifest_hash)
        );
        assert_eq!(store.end_taken_back(&first, true).unwrap(), Some(third));
        assert_eq!(store.end_taken_back(&first, true).unwrap(), None);
        // The one it went to last is no other device.
        let received = |id| {
            let known = store.transfer(&id).unwrap().unwrap().view;
            let received = known.also_received_by.into_iter().map(|d| d.id);
            received.collect::<Vec<_>>()
        };
        assert!(received(third).is_empty());
        store.redirect(&third, &other).unwrap();
        let last = redirect(&store, &third, other);
        assert_eq!(received(last), [sent.peer]);
        store.finish(&last, TransferState::Canceled, None).unwrap();
        store.forget(&[last]).unwrap();
        assert!(store.all_taken_back().unwrap().is_empty());
    }

    #[test]
    fn a_replaced_one_keeps_its_place_and_is_found_by_its_words() {
        let store = store();
        let ids: Vec<Id> = (0..3).map(|_| add(&store, true)).collect();
        let new = replace(&store, &ids[0], Replacing::Expired).unwrap();
        let listed = store.recent_transfers().unwrap();
        let listed: Vec<_> = listed.iter().map(|t| t.id).collect();
        assert_eq!(listed, [ids[2], ids[1], new]);
        store.finish(&new, TransferState::Canceled, None).unwrap();
        let query = crate::Query {
            text: "phone 10.bin".into(),
            ..Default::default()
        };
        let (found, _) = store.find_items(&query, None, 10).unwrap();
        assert_eq!(found.iter().map(|i| i.id).collect::<Vec<_>>(), [new]);
        store.forget(&[new]).unwrap();
        let indexed = "SELECT count(*) FROM search WHERE search MATCH '10'";
        let indexed: i64 = store.db().query_row(indexed, [], |row| row.get(0)).unwrap();
        assert_eq!(indexed, 2, "the words of the other two");
    }
}
