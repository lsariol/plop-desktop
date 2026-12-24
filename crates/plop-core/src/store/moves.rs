//! What the person asked of a transfer on its way, and how its bytes fared.

use plop_protocol::Id;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{NewTransfer, Store, blob, insert_transfer, optional};
use crate::error::Result;
use crate::view::TransferRoute;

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
        let added_at = change
            .query_row(
                "SELECT added_at FROM transfers
                 WHERE id = ?1 AND state IN ('sending', 'sent') AND finished_at IS NULL",
                [blob(old)],
                |row| row.get(0),
            )
            .optional()?;
        let Some(added_at) = added_at else {
            return Ok(false);
        };
        if why == Replacing::Redirected && read(&change, old)?.redirect_to != Some(new.peer) {
            return Ok(false);
        }
        insert_transfer(&change, new, added_at)?;
        let both = params![blob(old), blob(&new.id)];
        change.execute("UPDATE item_tags SET item = ?2 WHERE item = ?1", both)?;
        change.execute(
            "UPDATE transfers SET favorite = (SELECT favorite FROM transfers WHERE id = ?1)
             WHERE id = ?2",
            both,
        )?;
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
        change.commit()?;
        Ok(true)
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
        let left = "SELECT count(*) FROM moves";
        let left: i64 = store.db().query_row(left, [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}
