-- Each request stores what its approval changed in the library, so that taking
-- the request back undoes that and nothing else.
--
-- `requests.added_movie_id` or `requests.added_series_id` names the title the
-- approval added, and is empty when the title was there before and once the title
-- is gone. `request_monitoring` holds one row for the movie, and for each season
-- and episode, the request put on: by its approval, or later, when the series
-- gained one through what the approval had switched on. `switched_on_event_id` is
-- the newest `remonitored` event it had then, empty for one that arrived
-- monitored; a newer one is somebody else's switch. The event is no foreign key:
-- it goes only with its movie, season or episode, whose row here goes with it.
--
-- A request approved by then and still on its way starts with what is certain. An
-- approval added its title and wrote its switches while its request ran, 30
-- seconds at most, so only what falls into that time is the approval's: the title
-- added in it, and of such a title what was switched on in it. A movie added then
-- was added monitored, with no event, so it is the approval's while none speaks of
-- it. Anything else has no row, and taking the request back leaves it as it is.
-- Only a request for a whole series turned New seasons on.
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

CREATE TEMP TABLE approval AS
SELECT id AS request_id, target_kind, target_tmdb_id, target_tvdb_id, season_partial,
       decided_at AS began_at, decided_at + 30 AS over_at
  FROM requests
 WHERE status = 'approved';

UPDATE requests
   SET added_movie_id = movies.id
  FROM approval
  JOIN movies ON movies.tmdb_id = approval.target_tmdb_id
             AND movies.added_at BETWEEN approval.began_at AND approval.over_at
 WHERE requests.id = approval.request_id AND approval.target_kind = 'movie';

UPDATE requests
   SET added_series_id = series.id
  FROM approval
  JOIN series ON series.tvdb_id = approval.target_tvdb_id
             AND series.added_at BETWEEN approval.began_at AND approval.over_at
 WHERE requests.id = approval.request_id AND approval.target_kind = 'series';

UPDATE requests
   SET turned_on_new_seasons = 1
 WHERE season_partial IS NULL
   AND added_series_id IN (SELECT id FROM series WHERE monitors_new_seasons = 1);

INSERT INTO request_monitoring (request_id, movie_id, switched_on_event_id)
SELECT requests.id, movies.id, NULL
  FROM requests
  JOIN movies ON movies.id = requests.added_movie_id
 WHERE movies.monitored = 1
   AND NOT EXISTS (SELECT 1 FROM activity_event event
                    WHERE event.subject_kind = 'movie' AND event.subject_id = movies.id
                      AND event.kind IN ('auto_unmonitored', 'remonitored'));

INSERT INTO request_monitoring (request_id, season_id, switched_on_event_id)
SELECT requests.id, seasons.id, max(event.id)
  FROM requests
  JOIN approval ON approval.request_id = requests.id
  JOIN seasons ON seasons.series_id = requests.added_series_id
  JOIN activity_event event
    ON event.subject_kind = 'season' AND event.subject_id = seasons.id
   AND event.kind = 'remonitored' AND event.at BETWEEN approval.began_at AND approval.over_at
 WHERE CASE WHEN requests.season_partial IS NULL THEN seasons.number <> 0
            ELSE seasons.number IN (SELECT value FROM json_each(requests.season_partial)) END
 GROUP BY requests.id, seasons.id;

INSERT INTO request_monitoring (request_id, episode_id, switched_on_event_id)
SELECT requests.id, episodes.id, max(event.id)
  FROM requests
  JOIN approval ON approval.request_id = requests.id
  JOIN seasons ON seasons.series_id = requests.added_series_id
  JOIN episodes ON episodes.season_id = seasons.id
  JOIN activity_event event
    ON event.subject_kind = 'episode' AND event.subject_id = episodes.id
   AND event.kind = 'remonitored' AND event.at BETWEEN approval.began_at AND approval.over_at
 WHERE CASE WHEN requests.season_partial IS NULL THEN seasons.number <> 0
            ELSE seasons.number IN (SELECT value FROM json_each(requests.season_partial)) END
 GROUP BY requests.id, episodes.id;

DROP TABLE approval;
