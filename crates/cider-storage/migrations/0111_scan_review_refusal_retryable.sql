-- A library-scan review row's kept refusal says whether a retry can clear it.
--
-- A refused Adopt answering a 5xx (the provider did not answer, cider failed,
-- or the library is not configured yet) refuses nothing about the candidate it
-- named, so the review screen leaves Adopt on for that candidate; a 4xx refusal
-- would be met again and keeps Adopt off.
--
-- `last_refusal_retryable` is 1 for a refusal kept from a 5xx and 0 otherwise,
-- 0 on a row with no refusal; its CHECK allows 1 only beside a kept refusal.
-- The refusals kept before this migration are typed by the sentence they keep:
-- the five sentences a 5xx refusal answers.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- version 111 from `_sqlx_migrations` and drop the column in one transaction
-- (RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0111)"); every review row and
-- its refusal are kept.

ALTER TABLE scan_review_item ADD COLUMN last_refusal_retryable INTEGER NOT NULL DEFAULT 0
    CHECK (last_refusal_retryable IN (0, 1)
           AND (last_refusal_retryable = 0 OR last_refusal IS NOT NULL));

UPDATE scan_review_item SET last_refusal_retryable = 1
WHERE last_refusal IN (
    'an upstream service failed',
    'internal server error',
    'movie library disabled: set a TMDB API key in Settings → Media servers',
    'tv library disabled: set a TMDB API key in Settings → Media servers',
    'music library disabled: set a MusicBrainz contact email in Settings → Media servers'
);
