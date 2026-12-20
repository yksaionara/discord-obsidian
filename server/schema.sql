-- One row per RustCord user. `k` is a SHA-256 of the Discord user ID (never
-- the ID itself); `joined` and `seen` are Unix seconds; `hidden` is the
-- "Show that I use RustCord" setting turned off; `owner` is a SHA-256 of the
-- secret of the RustCord that claimed the row (NULL: not claimed yet); `away`
-- is its owner saying it quit or went Invisible, until its next hello.
CREATE TABLE IF NOT EXISTS users (
  k      TEXT PRIMARY KEY,
  joined INTEGER NOT NULL,
  seen   INTEGER NOT NULL,
  hidden INTEGER NOT NULL DEFAULT 0,
  owner  TEXT,
  away   INTEGER NOT NULL DEFAULT 0
);

-- A database made before `owner` existed gets it with (once):
--   ALTER TABLE users ADD COLUMN owner TEXT;
-- and one made before `away` with:
--   ALTER TABLE users ADD COLUMN away INTEGER NOT NULL DEFAULT 0;
