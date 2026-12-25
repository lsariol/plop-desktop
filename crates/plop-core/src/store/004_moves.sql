-- What the person asked of a transfer on its way, and how its bytes fared. One without a row here
-- has nothing of either.
CREATE TABLE moves (
    transfer     BLOB PRIMARY KEY,
    paused       INTEGER NOT NULL DEFAULT 0,
    redirect_to  BLOB, -- the device it goes to instead, once the server gave it back
    forgiven     INTEGER NOT NULL DEFAULT 0, -- how many of its starts were lost to a pause
    saved_bytes  INTEGER NOT NULL DEFAULT 0,
    retries      INTEGER NOT NULL DEFAULT 0,
    -- What moved which way, counted before compression.
    direct_bytes INTEGER NOT NULL DEFAULT 0,
    server_bytes INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

-- Sends that were taken back from a device and went to another one. A device that was offline may
-- have received its one before, and says so once it's connected again: this is what its receipt is
-- checked against, for as long as the server has it.
CREATE TABLE taken_back (
    id            BLOB PRIMARY KEY, -- what the server knows it by
    item          BLOB NOT NULL, -- the transfer in its place
    account       BLOB NOT NULL,
    peer          BLOB NOT NULL,
    peer_name     TEXT NOT NULL,
    key_no        INTEGER NOT NULL,
    manifest_hash BLOB NOT NULL
) WITHOUT ROWID;
CREATE INDEX taken_back_by_item ON taken_back (item);

-- The devices that received an item although it was taken back from them.
CREATE TABLE also_received (
    item      BLOB NOT NULL,
    peer      BLOB NOT NULL,
    peer_name TEXT NOT NULL,
    PRIMARY KEY (item, peer)
) WITHOUT ROWID;
