-- Music downloads the import loop refused, held on their download client for
-- seven days instead of deleted.
--
-- The music import loop retires a completed download that imports nothing new
-- for three ticks. It used to remove that download from its client with its
-- files at once, about 45 seconds after it completed, so the operator could not
-- import the refused files by hand. Now it records the download here and leaves
-- it on the client; the loop skips a held download, removes it with its files
-- once `held_at` is seven days old, and then drops its row. The grab itself is
-- retired and its release blocklisted exactly as before.
--
-- One row per download, keyed like the client's queue: `(download_client,
-- external_id)`, the pair `grab_history` resolves a completed download by.
-- `grab_id` is the grab the download came from, which the manual import names
-- the download by; deleting that grab drops the hold. `held_at` is Unix
-- seconds.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 84 from `_sqlx_migrations` and drop the table, in one transaction.
-- The held downloads stay on their clients; the older loop removes them with
-- their files on its next zero-progress retirement of each. RUNBOOK.md
-- "Soft rollback to v0.39.0 (0082, 0083, 0084)".

CREATE TABLE download_hold (
    download_client INTEGER NOT NULL,
    external_id     TEXT    NOT NULL,
    grab_id         INTEGER NOT NULL REFERENCES grab_history (id) ON DELETE CASCADE,
    held_at         INTEGER NOT NULL,
    PRIMARY KEY (download_client, external_id)
) STRICT;

CREATE INDEX idx_download_hold_grab ON download_hold (grab_id);
