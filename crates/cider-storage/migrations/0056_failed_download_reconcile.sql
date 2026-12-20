-- Failed-download reconciliation seam.
--
-- Two structural changes plus a one-time backfill support the reconciler that
-- retires a grab whose download never lands: a blocklist so a failed release is
-- never re-grabbed, and a typed link from an episode's `grabbed` history row to
-- the `grab_history` row it came from so "is this episode still waiting on a
-- live grab?" is answered by the grab's own status rather than by the mere
-- existence of a `grabbed` history row.

-- The blocklist — one row per release that must not be grabbed again.
--
-- `release_id` is the stable content-derived identifier (the same value
-- `grab_history.release_id` carries) and is UNIQUE: the reconciler inserts with
-- INSERT OR IGNORE, so a second failure of the same release is a quiet no-op.
-- `title` / `target_kind` / `target_id` are informational metadata about what
-- was blocked (`target_kind` is the `GrabTargetKind` discriminator, mirroring
-- `grab_history`), all nullable because a raw-search grab carries no library
-- target. `reason` records why the release was blocklisted; `blocklisted_at` is
-- an i64 Unix-second timestamp. The UNIQUE index on `release_id` also backs the
-- `contains` lookup the search paths consult before grabbing.
CREATE TABLE IF NOT EXISTS download_blocklist (
    id             INTEGER PRIMARY KEY,
    release_id     TEXT    NOT NULL UNIQUE,
    title          TEXT,
    target_kind    TEXT,
    target_id      INTEGER,
    reason         TEXT    NOT NULL,
    blocklisted_at INTEGER NOT NULL
) STRICT;

-- Link an episode's `grabbed` history row to the grab it originated from.
--
-- Nullable and un-indexed: a legacy `grabbed` row the backfill below cannot
-- resolve keeps a NULL link, and every non-`grabbed` history row is NULL.
-- The REFERENCES clause is enforced only on new writes (SQLite ADD COLUMN with
-- a NULL default is STRICT-safe and cannot violate the FK for existing rows).
ALTER TABLE episode_history ADD COLUMN grab_id INTEGER REFERENCES grab_history(id);

-- One-time backfill: attach each existing `grabbed` episode-history row to the
-- newest matching grab. A TV grab records `target_kind = 'series'` with
-- `target_id = series.id` and copies the release title verbatim into both the
-- grab's `title` and the episode-history row's `release_title`, so a row is
-- matched to the newest grab for its series that shares the release title.
--
-- Each grabbed episode-history row is thereby linked to the grab it came from;
-- the grandfather flip below then makes every one of those legacy grabs terminal,
-- so the derived "still waiting" read (which requires `grab_history.status =
-- 'grabbed'`) excludes them and the episode re-opens for a fresh,
-- properly-reconciled grab. A dead legacy grab that predates grab-history
-- correlation, or whose title no longer matches, resolves to no row and keeps a
-- NULL link — it re-opens for search the same way.
UPDATE episode_history
SET grab_id = (
    SELECT gh.id
    FROM grab_history gh
    JOIN episodes e ON e.id = episode_history.episode_id
    WHERE gh.target_kind = 'series'
      AND gh.target_id = e.series_id
      AND gh.title = episode_history.release_title
    ORDER BY gh.grabbed_at DESC, gh.id DESC
    LIMIT 1
)
WHERE kind = 'grabbed'
  AND grab_id IS NULL
  AND release_title IS NOT NULL;

-- Grandfather every pre-lifecycle grab as terminal. Before this migration the
-- old code never flipped a grab's status, so every historical grab is still
-- `grabbed` — an in-flight state the new reconciler manages. Without this flip
-- the first reconcile tick would sweep the entire pre-existing library, writing
-- spurious `Failed` history on already-imported titles and blocklisting good
-- releases. These grabs predate the lifecycle and are grandfathered terminal
-- (`imported`): the import-success flip handles new grabs going forward, and a
-- still-missing legacy title re-opens via the freeze gate — its episodes'
-- `grab_id` now points at a non-`grabbed` grab, so `open_grabbed_episode_ids`
-- excludes them — and gets a fresh, properly-reconciled grab.
UPDATE grab_history SET status = 'imported' WHERE status = 'grabbed';
