-- Where a device's new sends go; none means the account's default.
ALTER TABLE devices ADD COLUMN default_destination BLOB;
-- Whether it can be woken while it's offline.
ALTER TABLE devices ADD COLUMN push INTEGER NOT NULL DEFAULT 0;
-- Until when the server keeps a sent transfer; none when it's kept until it's delivered.
ALTER TABLE transfers ADD COLUMN expires_at INTEGER;
