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
