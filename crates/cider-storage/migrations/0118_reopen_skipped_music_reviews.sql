-- Every music review row resolved `skipped` goes back to the review queue,
-- pending and unjudged.
--
-- The library scan now places on its own the folders the system can place and
-- settles duplicate copies (the best copy kept, the rest deleted). The review
-- pass at the next start and every 15 minutes judges each pending music row no
-- judgement has stamped, so each re-opened row is adopted when its files prove
-- a candidate, settles back to `skipped` when its folder is gone, holds no
-- importable file or is recorded whole, and otherwise waits on Scan review.
-- Three columns change: `state` to 'pending', `resolved_at` and
-- `auto_judged_at` to NULL. A kept refusal stays on its row.
--
-- ROLLBACK: restore the pre-upgrade snapshot; nothing records which rows were
-- skipped, so no statement can resolve them again. With ciderd stopped,
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0118)" takes back only this
-- version: the rows stay pending, and an older image lists them on Scan review.

UPDATE scan_review_item
   SET state = 'pending', resolved_at = NULL, auto_judged_at = NULL
 WHERE media_type = 'music' AND state = 'skipped';
