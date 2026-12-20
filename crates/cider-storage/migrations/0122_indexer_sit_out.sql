-- One record of why an indexer sits out the default searches replaces its
-- stored health, its throttle and its last passing Test.
--
-- `sit_out_*` is the indexer's open run of failures: its cause (one of
-- `rate_limited`, `timed_out`, `challenged`, `auth_refused`, `unreachable`,
-- `malformed`, `failed`, `blocked`), when it began, until when it waits, how
-- many failures it counted, the newest failure's reason (1 to 500
-- characters) and what readmits it (`search`: a test search; `probe`: the
-- health probe). The six are all set or all NULL. `failures_counted_after` is
-- the newest outcome id when a probe or a Test last ended a run: a search
-- failure counts toward a new run only after it.
--
-- `indexers` is never rebuilt: its foreign-key children (`tracker_sessions`,
-- `indexer_search_outcome`, `grab_history.indexer_id`) would be emptied or
-- detached. The columns are added, the group's CHECK on the last of them, and
-- the old columns dropped, `throttled_until` before `throttled_since`, whose
-- CHECK names both.
--
-- Backfill: a row stored unhealthy becomes a run; it wins over a throttle. Its
-- cause is `timed_out` when its three newest searches, cut ones not counted,
-- timed out (a bench, readmitted by searches), else read from its stored
-- error: a bot challenge before a refused login, whose text the challenge
-- shares, then a parse error, an unreachable host or a probe timeout, the
-- egress guard's refusal, and `failed` for any other. A refused form login or
-- challenged one waits six hours, a bench two minutes, a blocked row nothing,
-- any other the probe cadence. A row still holding a throttle, and no run,
-- becomes a `rate_limited` run with its times and one strike per rate limit
-- recorded since it began, at least one.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0122)" through its 0122 steps,
-- which delete this version and, with foreign keys off, rebuild `indexers` as
-- 0121 left it: a rate limit back as a throttle, any other run as stored
-- unhealthy with its reason; every indexer and every child of one is kept.

ALTER TABLE indexers ADD COLUMN sit_out_cause TEXT;
ALTER TABLE indexers ADD COLUMN sit_out_since INTEGER;
ALTER TABLE indexers ADD COLUMN sit_out_until INTEGER;
ALTER TABLE indexers ADD COLUMN sit_out_strikes INTEGER;
ALTER TABLE indexers ADD COLUMN sit_out_detail TEXT;
ALTER TABLE indexers ADD COLUMN sit_out_judge TEXT CHECK (
    (sit_out_cause IS NULL AND sit_out_since IS NULL AND sit_out_until IS NULL
     AND sit_out_strikes IS NULL AND sit_out_detail IS NULL AND sit_out_judge IS NULL)
    OR (sit_out_cause IS NOT NULL AND sit_out_since IS NOT NULL
        AND sit_out_until IS NOT NULL AND sit_out_strikes IS NOT NULL
        AND sit_out_detail IS NOT NULL AND sit_out_judge IS NOT NULL
        AND sit_out_cause IN ('rate_limited', 'timed_out', 'challenged', 'auth_refused',
                              'unreachable', 'malformed', 'failed', 'blocked')
        AND sit_out_until >= sit_out_since
        AND sit_out_strikes >= 1
        AND length(sit_out_detail) BETWEEN 1 AND 500
        AND sit_out_judge IN ('search', 'probe')));
ALTER TABLE indexers ADD COLUMN failures_counted_after INTEGER;

UPDATE indexers
   SET sit_out_cause = judged.cause,
       sit_out_since = judged.since,
       sit_out_until = judged.since + CASE
           WHEN judged.cause = 'timed_out' THEN 120
           WHEN judged.cause = 'blocked' THEN 0
           WHEN judged.cause IN ('auth_refused', 'challenged')
                AND indexers.auth_kind = 'form_login' THEN 21600
           ELSE COALESCE((SELECT health_reprobe_secs FROM indexer_health_settings), 900)
       END,
       sit_out_strikes = 1,
       sit_out_detail = substr(COALESCE(NULLIF(indexers.last_error, ''), 'no reason recorded'), 1, 500),
       sit_out_judge = CASE WHEN judged.cause = 'timed_out' THEN 'search' ELSE 'probe' END
  FROM (SELECT i.id AS id,
               COALESCE(i.last_health_check_at, unixepoch()) AS since,
               CASE
                   WHEN (SELECT COUNT(*) FROM (
                             SELECT o.outcome FROM indexer_search_outcome o
                              WHERE o.indexer_id = i.id AND o.via = 'search'
                                AND o.outcome <> 'cut'
                              ORDER BY o.id DESC LIMIT 3)
                          WHERE outcome = 'timed_out') = 3 THEN 'timed_out'
                   WHEN i.last_error LIKE '%bot challenge%' THEN 'challenged'
                   WHEN i.last_error LIKE 'indexer auth failed:%' THEN 'auth_refused'
                   WHEN i.last_error LIKE 'indexer parse error%' THEN 'malformed'
                   WHEN i.last_error LIKE 'indexer unreachable%'
                        OR i.last_error LIKE 'health probe timed out%' THEN 'unreachable'
                   WHEN i.last_error LIKE 'indexer url %' THEN 'blocked'
                   ELSE 'failed'
               END AS cause
          FROM indexers i
         WHERE i.health = 'unhealthy') AS judged
 WHERE indexers.id = judged.id;

UPDATE indexers
   SET sit_out_cause = 'rate_limited',
       sit_out_since = throttled_since,
       sit_out_until = throttled_until,
       sit_out_strikes = MAX(1, (SELECT COUNT(*) FROM indexer_search_outcome o
                                  WHERE o.indexer_id = indexers.id AND o.via = 'search'
                                    AND o.outcome = 'rate_limited'
                                    AND o.searched_at >= indexers.throttled_since)),
       sit_out_detail = 'indexer rate limited',
       sit_out_judge = 'search'
 WHERE throttled_since IS NOT NULL AND sit_out_cause IS NULL;

ALTER TABLE indexers DROP COLUMN throttled_until;
ALTER TABLE indexers DROP COLUMN throttled_since;
ALTER TABLE indexers DROP COLUMN last_passed_test_at;
ALTER TABLE indexers DROP COLUMN health;
ALTER TABLE indexers DROP COLUMN last_error;
