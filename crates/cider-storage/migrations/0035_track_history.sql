-- Track history — the per-track audit trail (Phase 6) — and the default music
-- quality profile seed.
--
-- `kind` is the `TrackHistoryKind::as_str()` storage-contract string
-- (`grabbed`/`imported`/`upgraded`/`failed`/`deleted`); the repo parses it
-- back, surfacing a typed error on an unrecognised string rather than
-- panicking. `release_title` is the optional release name involved.
-- `created_at` is an i64 Unix-second timestamp.
--
-- `track_id` → tracks ON DELETE CASCADE: a track's history is removed with the
-- track (itself cascaded from its album / artist). The (track_id, created_at)
-- index backs the "recent history for this track, newest first" read without a
-- full-table scan.

CREATE TABLE IF NOT EXISTS track_history (
    id            INTEGER PRIMARY KEY,
    track_id      INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    kind          TEXT    NOT NULL,
    release_title TEXT,
    created_at    INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_track_history_track_created
    ON track_history (track_id, created_at);

-- Seed a default music quality profile so the operator can add an artist on a
-- fresh install without first authoring a profile (mirrors the movies seed in
-- 0011 and the TV seed in 0024). The tier strings are the `QualityTier` serde
-- discriminants for the lossless / high-bitrate audio ladder: FLAC > MP3 320 >
-- Vorbis high, best → worst in `preferred_order`. `id` is omitted so SQLite
-- allocates the next free rowid. The literals byte-match the `QualityTier`
-- serde forms, which the round-trip tests pin.
INSERT INTO quality_profiles
    (name, media_type, allowed, preferred_order, upgrade_allowed, cutoff, created_at)
VALUES (
    'High Quality',
    'music',
    '["Flac","Mp3_320","Vorbis_High"]',
    '["Flac","Mp3_320","Vorbis_High"]',
    1,
    '"Flac"',
    0
);
