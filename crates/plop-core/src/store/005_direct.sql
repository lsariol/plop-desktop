-- The direct connections this device answered. The server could offer an old one again to learn its
-- addresses, so each counts once, also after a restart.
CREATE TABLE direct_sessions (
    transfer BLOB NOT NULL,
    session  BLOB NOT NULL,
    PRIMARY KEY (transfer, session)
) WITHOUT ROWID;

-- Whether the server was told that a transfer to send may go directly. It has to hear the same every
-- time. None until it was told anything.
ALTER TABLE transfers ADD COLUMN direct INTEGER;
UPDATE transfers SET direct = 0;
