-- Each request stores what its approval changed in the library, so that taking
-- the request back undoes that and nothing else.
--
-- `requests.added_movie_id` or `requests.added_series_id` names the title the
-- approval added, and is empty when the title was there before and once the title
-- is gone. `request_monitoring` holds one row for the movie, or for each season
-- and episode, the approved request asked for: `switched_on_event_id` is the
-- `remonitored` event the approval's own switch wrote, empty for one that was
-- monitored before. A season or episode listed only later has no row. The event is
-- no foreign key: it goes only with its movie, season or episode, whose row here
-- goes with it.
--
-- A request approved by then and still on its way starts with what the times
-- tell: it added its title when the title is no older than the decision, and of
-- such a title it switched on what was first switched on since. One whose title
-- was there before keeps no row, so taking it back leaves the library as it is.
-- No season, episode or movie changes its monitoring.
--
-- ROLLBACK: an older image does not read the table or the columns. Restore the
-- pre-upgrade snapshot, or, with ciderd stopped, run only this version's steps of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which drop them and delete this
-- version; every request is kept. The rest of that file goes on down to v0.50.0.
-- CHANGELOG.md names the version that runs it.

ALTER TABLE requests
    ADD COLUMN added_movie_id INTEGER REFERENCES movies(id) ON DELETE SET NULL;

ALTER TABLE requests
    ADD COLUMN added_series_id INTEGER REFERENCES series(id) ON DELETE SET NULL;

CREATE TABLE request_monitoring (
    request_id           INTEGER NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
    movie_id             INTEGER REFERENCES movies(id) ON DELETE CASCADE,
    season_id            INTEGER REFERENCES seasons(id) ON DELETE CASCADE,
    episode_id           INTEGER REFERENCES episodes(id) ON DELETE CASCADE,
    switched_on_event_id INTEGER,
    CHECK ((movie_id IS NOT NULL) + (season_id IS NOT NULL) + (episode_id IS NOT NULL) = 1)
) STRICT;

CREATE INDEX idx_request_monitoring_request ON request_monitoring (request_id);
CREATE UNIQUE INDEX idx_request_monitoring_movie
    ON request_monitoring (movie_id, request_id) WHERE movie_id IS NOT NULL;
CREATE UNIQUE INDEX idx_request_monitoring_season
    ON request_monitoring (season_id, request_id) WHERE season_id IS NOT NULL;
CREATE UNIQUE INDEX idx_request_monitoring_episode
    ON request_monitoring (episode_id, request_id) WHERE episode_id IS NOT NULL;

UPDATE requests
   SET added_movie_id = (SELECT movies.id FROM movies
                          WHERE movies.tmdb_id = requests.target_tmdb_id
                            AND movies.added_at >= requests.decided_at)
 WHERE status = 'approved' AND target_kind = 'movie';

UPDATE requests
   SET added_series_id = (SELECT series.id FROM series
                           WHERE series.tvdb_id = requests.target_tvdb_id
                             AND series.added_at >= requests.decided_at)
 WHERE status = 'approved' AND target_kind = 'series';

-- The series followed its new seasons from the approval on.
UPDATE requests
   SET turned_on_new_seasons = 1
 WHERE added_series_id IN (SELECT id FROM series WHERE monitors_new_seasons = 1);

-- A movie was added monitored, which writes no event, so it gets the one its
-- approval would have written.
INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason)
SELECT requests.decided_at, 'movie', movies.id, 'remonitored', 'flag_set'
  FROM requests
  JOIN movies ON movies.id = requests.added_movie_id
 WHERE movies.monitored = 1
   AND NOT EXISTS (SELECT 1 FROM activity_event event
                    WHERE event.subject_kind = 'movie' AND event.subject_id = movies.id
                      AND event.kind IN ('auto_unmonitored', 'remonitored'));

INSERT INTO request_monitoring (request_id, movie_id, switched_on_event_id)
SELECT requests.id, requests.added_movie_id, min(event.id)
  FROM requests
  JOIN activity_event event
    ON event.subject_kind = 'movie' AND event.subject_id = requests.added_movie_id
   AND event.kind = 'remonitored' AND event.at >= requests.decided_at
 GROUP BY requests.id;

INSERT INTO request_monitoring (request_id, season_id, switched_on_event_id)
SELECT requests.id, seasons.id, min(event.id)
  FROM requests
  JOIN seasons ON seasons.series_id = requests.added_series_id
  JOIN activity_event event
    ON event.subject_kind = 'season' AND event.subject_id = seasons.id
   AND event.kind = 'remonitored' AND event.at >= requests.decided_at
 WHERE CASE WHEN requests.season_partial IS NULL THEN seasons.number <> 0
            ELSE seasons.number IN (SELECT value FROM json_each(requests.season_partial)) END
 GROUP BY requests.id, seasons.id;

INSERT INTO request_monitoring (request_id, episode_id, switched_on_event_id)
SELECT requests.id, episodes.id, min(event.id)
  FROM requests
  JOIN seasons ON seasons.series_id = requests.added_series_id
  JOIN episodes ON episodes.season_id = seasons.id
  JOIN activity_event event
    ON event.subject_kind = 'episode' AND event.subject_id = episodes.id
   AND event.kind = 'remonitored' AND event.at >= requests.decided_at
 WHERE CASE WHEN requests.season_partial IS NULL THEN seasons.number <> 0
            ELSE seasons.number IN (SELECT value FROM json_each(requests.season_partial)) END
 GROUP BY requests.id, episodes.id;
