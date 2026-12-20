-- Every blocklist entry gets a kind: `permanent` (until the operator removes
-- it), `temporary` (lifted 14 days after the release last failed) or `matcher`
-- (lifted once a newer music matcher runs, the entries 0079 gave a matcher
-- version). A temporary entry is a copy that failed in a way that may pass:
-- a stall, an error its download client reported, a Soulseek batch whose peer
-- did not deliver every file, a download that vanished (v0.14.0 blocklisted
-- those), or a copy refused at its grab twice. Every other reason, among them
-- an operator's delete, a download that matched no wanted episode and any
-- reason no writer is known to write, stays permanent: nothing is lifted by a
-- guess.
--
-- A CHECK across `kind` and `matcher_version` cannot be added to a table that
-- already holds rows, so the pair is checked when an entry is read.
--
-- `grab_refusal` remembers each refusal of one copy at its grab, with the
-- library title it was grabbed for (both target columns set, or neither); the
-- second refusal within 14 days blocklists the copy as temporary.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.48.2 (0088)", which deletes this version,
-- drops `grab_refusal` and drops the `kind` column; every entry is kept.

ALTER TABLE download_blocklist ADD COLUMN kind TEXT NOT NULL DEFAULT 'permanent'
    CHECK (kind IN ('permanent', 'temporary', 'matcher'));

UPDATE download_blocklist SET kind = 'matcher' WHERE matcher_version IS NOT NULL;

UPDATE download_blocklist SET kind = 'temporary'
 WHERE matcher_version IS NULL
   AND (reason LIKE 'stalled:%'
        OR reason LIKE 'download client reported an error:%'
        OR reason = 'a file in the album batch failed to transfer'
        OR reason LIKE '% did not transfer:%'
        OR reason LIKE 'no file transferred:%'
        OR reason = 'download vanished from the client before completing'
        OR reason LIKE 'grab refused twice:%');

CREATE TABLE grab_refusal (
    id INTEGER PRIMARY KEY,
    release_id TEXT NOT NULL,
    target_kind TEXT,
    target_id INTEGER,
    reason TEXT NOT NULL,
    refused_at INTEGER NOT NULL
) STRICT;
