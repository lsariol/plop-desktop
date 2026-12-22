-- Settings and small facts, as JSON.
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

-- Every device ever seen, so a removed one still has a name and its keys can't be swapped.
CREATE TABLE devices (
    id            BLOB PRIMARY KEY,
    name          TEXT NOT NULL,
    kind          TEXT NOT NULL,
    platform      TEXT NOT NULL,
    state         TEXT NOT NULL, -- what the server says; never a reason to trust it
    keys          TEXT NOT NULL, -- the key statement with the highest number seen
    keys_refused  INTEGER NOT NULL DEFAULT 0,
    capabilities  TEXT NOT NULL,
    listed        INTEGER NOT NULL DEFAULT 1,
    trusted       INTEGER NOT NULL DEFAULT 0, -- as last worked out from the statements
    first_seen_at INTEGER NOT NULL,
    last_seen_at  INTEGER
) WITHOUT ROWID;

-- Every valid statement ever seen: the server can't make this device forget one.
CREATE TABLE statements (
    kind        TEXT NOT NULL,
    by_id       BLOB NOT NULL,
    subject     BLOB NOT NULL,
    by_sign_pub BLOB NOT NULL,
    issued_at   INTEGER NOT NULL,
    sig         BLOB NOT NULL,
    PRIMARY KEY (kind, by_id, subject)
) WITHOUT ROWID;

CREATE TABLE transfers (
    id              BLOB PRIMARY KEY,
    direction       TEXT NOT NULL,
    account         BLOB NOT NULL,
    peer            BLOB NOT NULL,
    peer_name       TEXT NOT NULL,
    state           TEXT NOT NULL,
    reason          TEXT,
    trouble         TEXT,
    settled         INTEGER NOT NULL DEFAULT 0, -- the server knows how it ended
    text            TEXT,
    tags            TEXT NOT NULL,
    total_bytes     INTEGER NOT NULL,
    done_bytes      INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL, -- by the sender's clock
    added_at        INTEGER NOT NULL, -- by this device's
    finished_at     INTEGER,
    root            TEXT, -- the receive folder it's going to
    folder          TEXT, -- its own folder, once chosen
    chunk_size      INTEGER NOT NULL,
    key_no          INTEGER NOT NULL,
    manifest_hash   BLOB NOT NULL,
    content_key     BLOB, -- these four only while sending
    sealed_key      BLOB,
    sealed_manifest BLOB,
    signature       BLOB
);
CREATE INDEX transfers_by_time ON transfers (added_at);
CREATE INDEX transfers_unsettled ON transfers (id) WHERE settled = 0;

CREATE TABLE files (
    transfer    BLOB NOT NULL REFERENCES transfers (id),
    position    INTEGER NOT NULL,
    name        TEXT NOT NULL, -- as the sender named it
    size        INTEGER NOT NULL,
    media_type  TEXT,
    modified_at INTEGER,
    path        TEXT, -- the original when sending, the saved file after receiving
    PRIMARY KEY (transfer, position)
) WITHOUT ROWID;

-- Pieces safely on disk while receiving, or read while sending. Gone once the transfer ends.
CREATE TABLE pieces (
    transfer BLOB NOT NULL,
    chunk    INTEGER NOT NULL,
    hash     BLOB NOT NULL,
    PRIMARY KEY (transfer, chunk)
) WITHOUT ROWID;

CREATE TABLE history (
    transfer BLOB NOT NULL,
    at       INTEGER NOT NULL,
    state    TEXT NOT NULL,
    detail   TEXT
);
CREATE INDEX history_by_transfer ON history (transfer);
