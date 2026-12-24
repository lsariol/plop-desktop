-- `store::upgrade` works out the rest for what's there already: kinds, formats and tag IDs.

ALTER TABLE transfers ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;
-- Set when something is received. What came before this version counts as read.
ALTER TABLE transfers ADD COLUMN unread INTEGER NOT NULL DEFAULT 0;
ALTER TABLE transfers ADD COLUMN kinds INTEGER NOT NULL DEFAULT 0; -- a bit for each `Kind`
ALTER TABLE files ADD COLUMN format TEXT; -- the extension, in lower case

-- Has every column the library filters by, so it's searched without reading the messages.
CREATE INDEX transfers_library ON transfers
    (added_at, id, direction, finished_at, peer, kinds, favorite, unread);
CREATE INDEX transfers_by_peer ON transfers (peer, peer_name);
CREATE INDEX files_by_format ON files (format, transfer) WHERE format IS NOT NULL;

-- The words of each message with its device's name, and of each file's name. A row's number is its
-- transfer's, times 2^20, plus one more than the file's position. So VACUUM, which may give
-- transfers other numbers, must never run on this database.
CREATE VIRTUAL TABLE search USING fts5
    (words, content = '', tokenize = 'unicode61 remove_diacritics 2', prefix = '1 2 3');
-- Words of what's forgotten leave the file at once.
INSERT INTO search (search, rank) VALUES ('secure-delete', 1);

INSERT INTO search (rowid, words)
    SELECT rowid << 20, ifnull(text, '') || char(10) || peer_name FROM transfers;
INSERT INTO search (rowid, words)
    SELECT (t.rowid << 20) + f.position + 1, f.name FROM files f JOIN transfers t ON t.id = f.transfer;

CREATE TRIGGER search_transfer_added AFTER INSERT ON transfers BEGIN
    INSERT INTO search (rowid, words)
        VALUES (new.rowid << 20, ifnull(new.text, '') || char(10) || new.peer_name);
END;
CREATE TRIGGER search_transfer_changed AFTER UPDATE OF text, peer_name ON transfers BEGIN
    INSERT INTO search (search, rowid, words)
        VALUES ('delete', old.rowid << 20, ifnull(old.text, '') || char(10) || old.peer_name);
    INSERT INTO search (rowid, words)
        VALUES (new.rowid << 20, ifnull(new.text, '') || char(10) || new.peer_name);
END;
CREATE TRIGGER search_transfer_gone AFTER DELETE ON transfers BEGIN
    INSERT INTO search (search, rowid, words)
        VALUES ('delete', old.rowid << 20, ifnull(old.text, '') || char(10) || old.peer_name);
END;
CREATE TRIGGER search_file_added AFTER INSERT ON files BEGIN
    INSERT INTO search (rowid, words)
        SELECT (rowid << 20) + new.position + 1, new.name FROM transfers WHERE id = new.transfer;
END;
CREATE TRIGGER search_file_changed AFTER UPDATE OF name ON files BEGIN
    INSERT INTO search (search, rowid, words)
        SELECT 'delete', (rowid << 20) + old.position + 1, old.name FROM transfers WHERE id = old.transfer;
    INSERT INTO search (rowid, words)
        SELECT (rowid << 20) + new.position + 1, new.name FROM transfers WHERE id = new.transfer;
END;
-- A transfer's files go before it does, so its number is still there.
CREATE TRIGGER search_file_gone AFTER DELETE ON files BEGIN
    INSERT INTO search (search, rowid, words)
        SELECT 'delete', (rowid << 20) + old.position + 1, old.name FROM transfers WHERE id = old.transfer;
END;

-- The account's live tags as the server last gave them.
CREATE TABLE server_tags (
    id       BLOB PRIMARY KEY,
    name     TEXT NOT NULL,
    color    TEXT,
    pinned   INTEGER NOT NULL,
    revision INTEGER NOT NULL
) WITHOUT ROWID;

-- What the server hasn't heard yet, in order, as the protocol writes a change.
CREATE TABLE tag_changes (
    number INTEGER PRIMARY KEY AUTOINCREMENT,
    change TEXT NOT NULL
);

-- What's shown: the server's tags with the changes above laid over them. It's worked out anew
-- whenever either changes.
CREATE TABLE tags (
    id         BLOB PRIMARY KEY,
    name       TEXT NOT NULL,
    color      TEXT,
    pinned     INTEGER NOT NULL,
    stands_for BLOB -- itself while it's live, the tag it was merged into, or none when it's deleted
) WITHOUT ROWID;
CREATE INDEX tags_by_meaning ON tags (stands_for);

-- The tags of each item. `transfers.tags` only has the names it was sent with.
CREATE TABLE item_tags (
    item    BLOB NOT NULL,
    tag     BLOB NOT NULL,
    used_at INTEGER NOT NULL,
    PRIMARY KEY (item, tag)
) WITHOUT ROWID;
CREATE INDEX item_tags_by_tag ON item_tags (tag, item, used_at);

-- What was removed from the library: enough to never receive it again, and to answer for it.
CREATE TABLE forgotten (
    id            BLOB PRIMARY KEY,
    direction     TEXT NOT NULL,
    account       BLOB NOT NULL,
    peer          BLOB NOT NULL,
    key_no        INTEGER NOT NULL,
    manifest_hash BLOB NOT NULL,
    state         TEXT NOT NULL,
    reason        TEXT,
    root          TEXT,
    settled       INTEGER NOT NULL,
    forgotten_at  INTEGER NOT NULL
) WITHOUT ROWID;
