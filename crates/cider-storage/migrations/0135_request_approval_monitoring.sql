-- The id of a request is never given to another one, and each request stores what
-- its approval changed in the library, so that taking it back undoes that and
-- nothing else.
--
-- SQLite gave the id of the newest request, once it was cancelled, to the next
-- one, so an approval still running, or a page a minute old, could decide a
-- request nobody had looked at. `requests` is therefore rebuilt with
-- AUTOINCREMENT, every row under its id. Dropping the old table deletes nothing
-- else: no table references it until `request_monitoring` below does.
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
-- New seasons is the approval's when it added the series, for chosen seasons only
-- while no season is monitored but those it switched on: 0134 then switched it on
-- because of them alone, so taking the request back leaves no series behind that
-- fetches its later seasons for nobody. With another season monitored, by whomever,
-- the switch stays as it is when the request goes. No season, episode or movie
-- changes its monitoring.
--
-- ROLLBACK: an older image does not read the table or the columns. Restore the
-- pre-upgrade snapshot, or, with ciderd stopped, run only this version's steps of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which drop them, put the table back
-- as 0134 left it and delete this version; every request keeps its id. The rest
-- of that file goes on down to v0.50.0. CHANGELOG.md names the version that runs
-- it.

CREATE TABLE requests_new (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    request_user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    target_kind           TEXT    NOT NULL,
    target_tmdb_id        INTEGER,
    target_tvdb_id        INTEGER,
    status                TEXT    NOT NULL,
    season_partial        TEXT,
    created_at            INTEGER NOT NULL,
    decided_at            INTEGER,
    decided_by            INTEGER REFERENCES users(id) ON DELETE SET NULL,
    decline_reason        TEXT,
    target_title          TEXT    NOT NULL DEFAULT '',
    target_year           INTEGER,
    target_poster_url     TEXT,
    turned_on_new_seasons INTEGER NOT NULL DEFAULT 0
        CHECK (turned_on_new_seasons IN (0, 1)),
    added_movie_id        INTEGER REFERENCES movies(id) ON DELETE SET NULL,
    added_series_id       INTEGER REFERENCES series(id) ON DELETE SET NULL
) STRICT;

INSERT INTO requests_new (
    id, request_user_id, target_kind, target_tmdb_id, target_tvdb_id, status,
    season_partial, created_at, decided_at, decided_by, decline_reason,
    target_title, target_year, target_poster_url, turned_on_new_seasons
)
SELECT
    id, request_user_id, target_kind, target_tmdb_id, target_tvdb_id, status,
    season_partial, created_at, decided_at, decided_by, decline_reason,
    target_title, target_year, target_poster_url, turned_on_new_seasons
  FROM requests;

DROP TABLE requests;

ALTER TABLE requests_new RENAME TO requests;

CREATE INDEX idx_requests_user_created ON requests (request_user_id, created_at);
CREATE INDEX idx_requests_status_created ON requests (status, created_at);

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

UPDATE requests
   SET turned_on_new_seasons = 1
 WHERE added_series_id IN (SELECT id FROM series WHERE monitors_new_seasons = 1)
   AND (season_partial IS NULL
        OR NOT EXISTS (
            SELECT 1 FROM seasons
             WHERE seasons.series_id = requests.added_series_id AND seasons.monitored = 1
               AND NOT EXISTS (
                   SELECT 1 FROM request_monitoring own
                    WHERE own.request_id = requests.id AND own.season_id = seasons.id
                      AND own.switched_on_event_id = (
                          SELECT max(event.id) FROM activity_event event
                           WHERE event.subject_kind = 'season' AND event.subject_id = seasons.id
                             AND event.kind = 'remonitored'))));

DROP TABLE approval;
