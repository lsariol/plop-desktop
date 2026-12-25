//! What has to outlast a restart about direct connections.

use plop_protocol::Id;
use rusqlite::params;

use super::{Store, blob};
use crate::error::Result;

impl Store {
    /// Records that an offer was answered. False if it was before, or nothing is received any more.
    pub fn use_session(&self, transfer: &Id, session: &Id) -> Result<bool> {
        let mut db = self.db();
        let change = db.transaction()?;
        // Those of a transfer that's over aren't needed: it's never answered again.
        change.execute(
            "DELETE FROM direct_sessions WHERE transfer NOT IN
                (SELECT id FROM transfers WHERE state = 'receiving')",
            [],
        )?;
        let added = change.execute(
            "INSERT OR IGNORE INTO direct_sessions
                SELECT id, ?2 FROM transfers WHERE id = ?1 AND state = 'receiving'",
            params![blob(transfer), blob(session)],
        )?;
        change.commit()?;
        Ok(added > 0)
    }

    #[allow(dead_code)]
    /// Whether the server is told that a transfer may go directly: what it was told first, or
    /// `now` if it wasn't yet.
    pub fn tell_direct(&self, transfer: &Id, now: bool) -> Result<bool> {
        let direct = self.db().query_row(
            "UPDATE transfers SET direct = ifnull(direct, ?2) WHERE id = ?1 RETURNING direct",
            params![blob(transfer), now],
            |row| row.get(0),
        )?;
        Ok(direct)
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;

    fn store(transfers: &[(&Id, &str)]) -> Store {
        let store = Store::prepare(Connection::open_in_memory().unwrap()).unwrap();
        for (id, state) in transfers {
            let sql = "INSERT INTO transfers (id, direction, account, peer, peer_name, state, tags,
                    total_bytes, created_at, added_at, chunk_size, key_no, manifest_hash)
                 VALUES (?1, 'incoming', ?1, ?1, 'Phone', ?2, '[]', 0, 1, 1, 0, 1, ?1)";
            store.db().execute(sql, params![blob(id), state]).unwrap();
        }
        store
    }

    #[test]
    fn a_session_is_used_once_while_its_transfer_lasts() {
        let [one, other, over, session] = std::array::from_fn(|_| Id::random());
        let store = store(&[
            (&one, "receiving"),
            (&other, "receiving"),
            (&over, "declined"),
        ]);
        let uses = |transfer: &Id| store.use_session(transfer, &session).unwrap();
        assert!(uses(&one));
        assert!(!uses(&one));
        assert!(uses(&other), "another transfer has its own");
        assert!(!uses(&one));
        assert!(!uses(&over));
        assert!(!uses(&Id::random()));

        store
            .finish(&one, crate::view::TransferState::Declined, None)
            .unwrap();
        assert!(store.use_session(&other, &Id::random()).unwrap());
        let kept = "SELECT count(*) FROM direct_sessions WHERE transfer = ?1";
        let kept = |id| store.db().query_row(kept, [blob(id)], |row| row.get(0));
        assert_eq!((kept(&one), kept(&other)), (Ok(0), Ok(2)));
        assert!(!uses(&one), "nothing is received any more");
    }

    #[test]
    fn the_server_is_told_the_same_every_time() {
        let [yes, no] = std::array::from_fn(|_| Id::random());
        let store = store(&[(&yes, "sending"), (&no, "sending")]);
        for (id, first) in [(&yes, true), (&no, false)] {
            for now in [first, true, false] {
                assert_eq!(store.tell_direct(id, now).unwrap(), first);
            }
        }
    }
}
