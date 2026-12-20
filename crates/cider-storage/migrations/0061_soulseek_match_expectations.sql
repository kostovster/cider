-- Server-owned match-time Soulseek audio-file-count expectations (#505,
-- ADR 0029 §2.1).
--
-- A Soulseek album candidate is only safe to batch-grab against the audio-file
-- count the matcher counted when it verified the folder. That expectation used
-- to be echoed to the operator's picker and read back off the wire at grab time
-- — but a grab is an authenticated caller supplying both the release's
-- `download_url` and that wire payload, so the drift gate was satisfiable by the
-- caller. This table is the server-owned record of the match-time count, keyed by
-- the release's stable content-derived `release_id` (the same value
-- `grab_history.release_id` carries): the grab path looks the expectation up here
-- instead of trusting the wire, and a missing row fails the count gate closed.
--
-- `matched_at` is an i64 Unix-second timestamp; the repo prunes rows past a
-- retention window on each write, so the table only ever holds live expectations
-- and needs no background sweep. A torrent release records nothing here.
CREATE TABLE IF NOT EXISTS soulseek_match_expectations (
    release_id           TEXT    PRIMARY KEY,
    expected_audio_count INTEGER NOT NULL,
    matched_at           INTEGER NOT NULL
) STRICT;
