-- Download-handling policy moves from the `[reconcile].remove_imported_from_client`
-- TOML key into the database so the operator toggles it in the UI and the change
-- applies without an SSH + restart (#460 shipped it as TOML; this makes it
-- runtime-editable, mirroring how #343 moved the cleanup policy off TOML).
--
-- `download_settings` is a singleton row (`CHECK (id = 1)`) seeded with the same
-- default the TOML key carried: `remove_imported_from_client` is `false`, so a
-- fully-imported grab's torrent is kept (seeding preserves private-tracker
-- ratio) until the operator opts in. The import loops re-read the row each tick,
-- so a toggle takes effect on the next import without a restart. All timestamps
-- are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS download_settings (
    id                          INTEGER PRIMARY KEY CHECK (id = 1),
    remove_imported_from_client INTEGER NOT NULL DEFAULT 0,
    updated_at                  INTEGER
) STRICT;

INSERT INTO download_settings (id) VALUES (1);
