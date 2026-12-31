-- Takes a cider database back to v0.50.0 and keeps its data, so that the v0.50.0
-- image starts on it. What only newer releases recorded is dropped, and library
-- files they moved or deleted stay as they are.
--
-- Below, data/cider.db stands for your database file.
--
-- 1. Stop cider.
-- 2. Copy the database:
--      sqlite3 data/cider.db ".backup 'data/cider.db.pre-rollback'"
-- 3. Read the newest migration it holds:
--      sqlite3 data/cider.db "SELECT max(version) FROM _sqlx_migrations"
--    Each -- NNNN line below heads the steps that undo migration NNNN. When the
--    newest one is below 144, delete every step above its line and keep BEGIN.
--    When it is above 144, this file does not cover it.
--    To stop at a newer release than v0.50.0, delete as well every step from the
--    line of the newest migration that release knows down to COMMIT, which stays,
--    and start that release below: v0.70.0 knows 0131, so for it
--      sed '/^-- 0131$/,/^COMMIT;$/{/^COMMIT;$/!d;}'
--    leaves the steps of 0144 to 0132.
-- 4. Run it, all or nothing:
--      sqlite3 -bail data/cider.db < examples/sql/soft-rollback-to-v0.50.0.sql
-- 5. Start the v0.50.0 image, or the release you stopped at.
PRAGMA foreign_keys=OFF;
BEGIN;
-- 0144
DELETE FROM _sqlx_migrations WHERE version = 144;
-- 0143
DROP TABLE subtitle_work;
DROP TABLE subtitle_settings;
DELETE FROM _sqlx_migrations WHERE version = 143;
-- 0142
DROP TABLE plex_looks;
ALTER TABLE plex_settings DROP COLUMN genres_and_covers;
DELETE FROM _sqlx_migrations WHERE version = 142;
-- 0141
ALTER TABLE albums DROP COLUMN genre_votes;
ALTER TABLE albums DROP COLUMN genres;
ALTER TABLE albums DROP COLUMN genres_source;
ALTER TABLE albums DROP COLUMN genres_picked_over;
DELETE FROM _sqlx_migrations WHERE version = 141;
-- 0140
ALTER TABLE scan_run DROP COLUMN named_songs;
ALTER TABLE track_files DROP COLUMN names_mark;
ALTER TABLE library_settings DROP COLUMN tag_music_files;
DELETE FROM _sqlx_migrations WHERE version = 140;
-- 0139
DROP TABLE left_names;
DELETE FROM _sqlx_migrations WHERE version = 139;
-- 0138
DROP TABLE library_settings;
ALTER TABLE scan_run DROP COLUMN tidied_albums;
DELETE FROM _sqlx_migrations WHERE version = 138;
-- 0137
ALTER TABLE tracks DROP COLUMN artist_credit;
DELETE FROM _sqlx_migrations WHERE version = 137;
-- 0136
DROP INDEX idx_indexer_search_outcome_newest;
DELETE FROM _sqlx_migrations WHERE version = 136;
-- 0135
DROP TABLE request_monitoring;
CREATE TABLE requests_reusing_ids (id INTEGER PRIMARY KEY, request_user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE, target_kind TEXT NOT NULL, target_tmdb_id INTEGER, target_tvdb_id INTEGER, status TEXT NOT NULL, season_partial TEXT, created_at INTEGER NOT NULL, decided_at INTEGER, decided_by INTEGER REFERENCES users(id) ON DELETE SET NULL, decline_reason TEXT, target_title TEXT NOT NULL DEFAULT '', target_year INTEGER, target_poster_url TEXT, turned_on_new_seasons INTEGER NOT NULL DEFAULT 0 CHECK (turned_on_new_seasons IN (0, 1))) STRICT;
INSERT INTO requests_reusing_ids SELECT id, request_user_id, target_kind, target_tmdb_id, target_tvdb_id, status, season_partial, created_at, decided_at, decided_by, decline_reason, target_title, target_year, target_poster_url, turned_on_new_seasons FROM requests;
DROP TABLE requests;
ALTER TABLE requests_reusing_ids RENAME TO requests;
CREATE INDEX idx_requests_user_created ON requests (request_user_id, created_at);
CREATE INDEX idx_requests_status_created ON requests (status, created_at);
DELETE FROM _sqlx_migrations WHERE version = 135;
-- 0134
ALTER TABLE requests DROP COLUMN turned_on_new_seasons;
ALTER TABLE series DROP COLUMN monitors_new_seasons;
DELETE FROM _sqlx_migrations WHERE version = 134;
-- 0133
UPDATE download_clients SET health = NULL, last_error = NULL WHERE unread_since IS NOT NULL;
ALTER TABLE download_clients DROP COLUMN unread_since;
DELETE FROM _sqlx_migrations WHERE version = 133;
-- 0132
DROP INDEX idx_grab_history_picked_episode;
ALTER TABLE grab_history DROP COLUMN picked_episode_id;
ALTER TABLE grab_history DROP COLUMN picked_by_hand;
DELETE FROM _sqlx_migrations WHERE version = 132;
-- 0131
ALTER TABLE cleanup_settings DROP COLUMN watch_quorum_rule;
DELETE FROM _sqlx_migrations WHERE version = 131;
-- 0130
DELETE FROM _sqlx_migrations WHERE version = 130;
DROP TABLE soulseek_match_folders;
-- 0129
DELETE FROM _sqlx_migrations WHERE version = 129;
-- 0128
ALTER TABLE albums DROP COLUMN left_out_of_discography;
DELETE FROM _sqlx_migrations WHERE version = 128;
-- 0127
ALTER TABLE grab_history DROP COLUMN retry_at_once;
DELETE FROM _sqlx_migrations WHERE version = 127;
-- 0126
UPDATE movie_files SET quality = json_quote(quality) WHERE NOT json_valid(quality);
DELETE FROM _sqlx_migrations WHERE version = 126;
-- 0125
UPDATE metadata_profiles SET kind = 'Standard' WHERE kind = 'AlbumsOnly';
DROP INDEX idx_metadata_profiles_one_default;
ALTER TABLE metadata_profiles DROP COLUMN is_default;
DELETE FROM _sqlx_migrations WHERE version = 125;
-- 0124
DELETE FROM _sqlx_migrations WHERE version = 124;
DROP TABLE series_aliases;
-- 0123
DELETE FROM _sqlx_migrations WHERE version = 123;
DELETE FROM activity_event WHERE kind = 'search_outcome' AND reason = 'sources_unavailable';
ALTER TABLE albums DROP COLUMN missed_source_searches;
ALTER TABLE seasons DROP COLUMN missed_source_searches;
-- 0122
DELETE FROM _sqlx_migrations WHERE version = 122;
CREATE TABLE indexers_rebuilt (id INTEGER PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, url TEXT NOT NULL, auth_kind TEXT NOT NULL DEFAULT 'none', auth_secret_enc BLOB, categories TEXT NOT NULL, enabled INTEGER NOT NULL, priority INTEGER NOT NULL, created_at INTEGER NOT NULL, last_health_check_at INTEGER, health TEXT, last_error TEXT, timeout_secs INTEGER, throttled_since INTEGER, throttled_until INTEGER CHECK ((throttled_until IS NULL) = (throttled_since IS NULL)), last_passed_test_at INTEGER) STRICT;
INSERT INTO indexers_rebuilt (id, name, kind, url, auth_kind, auth_secret_enc, categories, enabled, priority, created_at, last_health_check_at, health, last_error, timeout_secs, throttled_since, throttled_until, last_passed_test_at) SELECT id, name, kind, url, auth_kind, auth_secret_enc, categories, enabled, priority, created_at, last_health_check_at, CASE WHEN sit_out_cause IS NOT NULL AND sit_out_cause <> 'rate_limited' THEN 'unhealthy' WHEN sit_out_cause IS NULL AND last_health_check_at IS NOT NULL THEN 'healthy' END, CASE WHEN sit_out_cause IS NULL OR sit_out_cause = 'rate_limited' THEN NULL WHEN sit_out_cause IN ('challenged', 'auth_refused') AND auth_kind = 'form_login' AND sit_out_detail NOT LIKE 'indexer auth failed:%' THEN 'indexer auth failed: ' || sit_out_detail ELSE sit_out_detail END, timeout_secs, CASE WHEN sit_out_cause = 'rate_limited' THEN sit_out_since END, CASE WHEN sit_out_cause = 'rate_limited' THEN sit_out_until END, NULL FROM indexers;
DROP TABLE indexers;
ALTER TABLE indexers_rebuilt RENAME TO indexers;
CREATE INDEX idx_indexers_enabled ON indexers (enabled);
-- 0121
DELETE FROM _sqlx_migrations WHERE version = 121;
DELETE FROM indexer_search_outcome WHERE via = 'probe';
DELETE FROM indexer_search_outcome WHERE outcome = 'cut';
UPDATE indexer_search_outcome SET outcome = 'failed' WHERE outcome IN ('challenged', 'auth_refused', 'unreachable', 'malformed');
CREATE TABLE indexer_search_outcome_rebuilt (id INTEGER PRIMARY KEY, indexer_id INTEGER NOT NULL REFERENCES indexers(id) ON DELETE CASCADE, searched_at INTEGER NOT NULL, outcome TEXT NOT NULL CHECK (outcome IN ('answered', 'timed_out', 'rate_limited', 'failed')), duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0)) STRICT;
INSERT INTO indexer_search_outcome_rebuilt (id, indexer_id, searched_at, outcome, duration_ms) SELECT id, indexer_id, searched_at, outcome, duration_ms FROM indexer_search_outcome;
DROP TABLE indexer_search_outcome;
ALTER TABLE indexer_search_outcome_rebuilt RENAME TO indexer_search_outcome;
CREATE INDEX idx_indexer_search_outcome_indexer ON indexer_search_outcome (indexer_id, searched_at);
-- 0120
DELETE FROM _sqlx_migrations WHERE version = 120;
ALTER TABLE deleted_release_groups DROP COLUMN by_operator;
DROP TABLE deleted_artists;
-- 0119
DELETE FROM _sqlx_migrations WHERE version = 119;
UPDATE grab_history SET status = 'failed', failure_reason = 'rolled back before item fill', finished_at = unixepoch() WHERE status = 'grabbed' AND id IN (SELECT grab_id FROM grab_tracks);
DROP TABLE grab_tracks;
ALTER TABLE grab_refusal DROP COLUMN track_id;
ALTER TABLE tracks DROP COLUMN last_search_at;
ALTER TABLE albums DROP COLUMN empty_search_cycles;
-- 0118
DELETE FROM _sqlx_migrations WHERE version = 118;
-- 0117
DELETE FROM _sqlx_migrations WHERE version = 117;
ALTER TABLE deleted_release_groups DROP COLUMN merged_into;
-- 0116
DELETE FROM _sqlx_migrations WHERE version = 116;
DELETE FROM activity_event WHERE kind = 'copy_settled';
DROP TRIGGER activity_event_movie_remonitored;
DROP TRIGGER activity_event_season_remonitored;
DROP TRIGGER activity_event_episode_remonitored;
DROP TRIGGER activity_event_album_remonitored;
DROP TRIGGER activity_event_movie_deleted;
DROP TRIGGER activity_event_season_deleted;
DROP TRIGGER activity_event_episode_deleted;
DROP TRIGGER activity_event_album_deleted;
CREATE TABLE activity_event_rebuilt (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, subject_kind TEXT NOT NULL CHECK (subject_kind IN ('movie', 'episode', 'season', 'album')), subject_id INTEGER NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('auto_unmonitored', 'remonitored', 'search_outcome')), reason TEXT NOT NULL, detail TEXT CHECK (detail IS NULL OR (json_valid(detail) AND length(detail) <= 2048))) STRICT;
INSERT INTO activity_event_rebuilt (id, at, subject_kind, subject_id, kind, reason, detail) SELECT id, at, subject_kind, subject_id, kind, reason, detail FROM activity_event;
DROP TABLE activity_event;
ALTER TABLE activity_event_rebuilt RENAME TO activity_event;
CREATE INDEX idx_activity_event_subject ON activity_event (subject_kind, subject_id, at);
CREATE INDEX idx_activity_event_at ON activity_event (at);
CREATE TRIGGER activity_event_movie_remonitored AFTER UPDATE OF monitored ON movies WHEN OLD.monitored = 0 AND NEW.monitored = 1 BEGIN INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason) VALUES (unixepoch(), 'movie', NEW.id, 'remonitored', 'flag_set'); END;
CREATE TRIGGER activity_event_season_remonitored AFTER UPDATE OF monitored ON seasons WHEN OLD.monitored = 0 AND NEW.monitored = 1 BEGIN INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason) VALUES (unixepoch(), 'season', NEW.id, 'remonitored', 'flag_set'); END;
CREATE TRIGGER activity_event_episode_remonitored AFTER UPDATE OF monitored ON episodes WHEN OLD.monitored = 0 AND NEW.monitored = 1 BEGIN INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason) VALUES (unixepoch(), 'episode', NEW.id, 'remonitored', 'flag_set'); END;
CREATE TRIGGER activity_event_album_remonitored AFTER UPDATE OF monitored ON albums WHEN OLD.monitored = 0 AND NEW.monitored = 1 BEGIN INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason) VALUES (unixepoch(), 'album', NEW.id, 'remonitored', 'flag_set'); END;
CREATE TRIGGER activity_event_movie_deleted AFTER DELETE ON movies BEGIN DELETE FROM activity_event WHERE subject_kind = 'movie' AND subject_id = OLD.id; END;
CREATE TRIGGER activity_event_season_deleted AFTER DELETE ON seasons BEGIN DELETE FROM activity_event WHERE subject_kind = 'season' AND subject_id = OLD.id; END;
CREATE TRIGGER activity_event_episode_deleted AFTER DELETE ON episodes BEGIN DELETE FROM activity_event WHERE subject_kind = 'episode' AND subject_id = OLD.id; END;
CREATE TRIGGER activity_event_album_deleted AFTER DELETE ON albums BEGIN DELETE FROM activity_event WHERE subject_kind = 'album' AND subject_id = OLD.id; END;
-- 0115
DELETE FROM _sqlx_migrations WHERE version = 115;
ALTER TABLE indexers DROP COLUMN last_passed_test_at;
ALTER TABLE indexers DROP COLUMN throttled_until;
ALTER TABLE indexers DROP COLUMN throttled_since;
-- 0114
DELETE FROM _sqlx_migrations WHERE version = 114;
CREATE TABLE movies_availability (id INTEGER PRIMARY KEY, tmdb_id INTEGER NOT NULL UNIQUE, imdb_id TEXT, title TEXT NOT NULL, original_title TEXT, year INTEGER, runtime_minutes INTEGER, overview TEXT, genres TEXT NOT NULL, poster_url TEXT, backdrop_url TEXT, monitored INTEGER NOT NULL, root_folder_id INTEGER NOT NULL REFERENCES root_folders(id), quality_profile_id INTEGER NOT NULL REFERENCES quality_profiles(id), availability_min TEXT NOT NULL, in_cinemas_at INTEGER, digital_release_at INTEGER, physical_release_at INTEGER, added_at INTEGER NOT NULL, last_search_at INTEGER, metadata_refreshed_at INTEGER, original_language TEXT) STRICT;
INSERT INTO movies_availability SELECT id, tmdb_id, imdb_id, title, original_title, year, runtime_minutes, overview, genres, poster_url, backdrop_url, monitored, root_folder_id, quality_profile_id, 'in_cinemas', in_cinemas_at, digital_release_at, physical_release_at, added_at, last_search_at, metadata_refreshed_at, original_language FROM movies;
DROP TABLE movies;
ALTER TABLE movies_availability RENAME TO movies;
CREATE INDEX idx_movies_imdb_id ON movies (imdb_id);
CREATE INDEX idx_movies_monitored ON movies (monitored);
CREATE INDEX idx_movies_last_search_at ON movies (last_search_at);
CREATE TRIGGER activity_event_movie_remonitored AFTER UPDATE OF monitored ON movies WHEN OLD.monitored = 0 AND NEW.monitored = 1 BEGIN INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason) VALUES (unixepoch(), 'movie', NEW.id, 'remonitored', 'flag_set'); END;
CREATE TRIGGER activity_event_movie_deleted AFTER DELETE ON movies BEGIN DELETE FROM activity_event WHERE subject_kind = 'movie' AND subject_id = OLD.id; END;
-- 0113
DELETE FROM _sqlx_migrations WHERE version = 113;
ALTER TABLE track_history ADD COLUMN setup_failure INTEGER NOT NULL DEFAULT 0 CHECK (setup_failure IN (0, 1));
CREATE TABLE album_last_search (id INTEGER PRIMARY KEY, last_search_at INTEGER) STRICT;
INSERT INTO album_last_search SELECT id, last_search_at FROM albums;
ALTER TABLE albums DROP COLUMN last_search_at;
ALTER TABLE albums ADD COLUMN search_resumed_at INTEGER;
ALTER TABLE albums ADD COLUMN last_search_at INTEGER;
UPDATE albums SET last_search_at = (SELECT s.last_search_at FROM album_last_search s WHERE s.id = albums.id);
DROP TABLE album_last_search;
-- 0112
DELETE FROM _sqlx_migrations WHERE version = 112;
ALTER TABLE scan_review_item DROP COLUMN auto_judged_at;
-- 0111
DELETE FROM _sqlx_migrations WHERE version = 111;
ALTER TABLE scan_review_item DROP COLUMN last_refusal_retryable;
-- 0110
DELETE FROM _sqlx_migrations WHERE version = 110;
CREATE TABLE grab_history_pairs (id INTEGER PRIMARY KEY, release_id TEXT NOT NULL, title TEXT NOT NULL, indexer TEXT, download_client INTEGER NOT NULL, external_id TEXT, target TEXT, status TEXT NOT NULL, grabbed_at INTEGER NOT NULL, target_kind TEXT, target_id INTEGER, last_progress_at INTEGER, failure_reason TEXT, matcher_version INTEGER, last_waiting_at INTEGER, timeout_retry_at INTEGER, finished_at INTEGER, indexer_id INTEGER REFERENCES indexers(id) ON DELETE SET NULL) STRICT;
INSERT INTO grab_history_pairs SELECT id, release_id, title, indexer, download_client, external_id, target, status, grabbed_at, CASE WHEN movie_id IS NOT NULL THEN 'movie' WHEN series_id IS NOT NULL THEN 'series' WHEN album_id IS NOT NULL THEN 'album' END, COALESCE(movie_id, series_id, album_id), last_progress_at, failure_reason, matcher_version, last_waiting_at, timeout_retry_at, finished_at, indexer_id FROM grab_history;
DROP TABLE grab_history;
ALTER TABLE grab_history_pairs RENAME TO grab_history;
CREATE INDEX idx_grab_history_target ON grab_history (target_kind, target_id);
CREATE TABLE download_blocklist_pairs (id INTEGER PRIMARY KEY, release_id TEXT NOT NULL UNIQUE, title TEXT, target_kind TEXT, target_id INTEGER, reason TEXT NOT NULL, blocklisted_at INTEGER NOT NULL, indexer TEXT, matcher_version INTEGER, kind TEXT NOT NULL DEFAULT 'permanent' CHECK (kind IN ('permanent', 'temporary', 'matcher'))) STRICT;
INSERT INTO download_blocklist_pairs SELECT id, release_id, title, CASE WHEN movie_id IS NOT NULL THEN 'movie' WHEN series_id IS NOT NULL THEN 'series' WHEN album_id IS NOT NULL THEN 'album' END, COALESCE(movie_id, series_id, album_id), reason, blocklisted_at, indexer, matcher_version, kind FROM download_blocklist;
DROP TABLE download_blocklist;
ALTER TABLE download_blocklist_pairs RENAME TO download_blocklist;
CREATE TABLE grab_refusal_pairs (id INTEGER PRIMARY KEY, release_id TEXT NOT NULL, target_kind TEXT, target_id INTEGER, reason TEXT NOT NULL, refused_at INTEGER NOT NULL) STRICT;
INSERT INTO grab_refusal_pairs SELECT id, release_id, CASE WHEN movie_id IS NOT NULL THEN 'movie' WHEN series_id IS NOT NULL THEN 'series' WHEN album_id IS NOT NULL THEN 'album' END, COALESCE(movie_id, series_id, album_id), reason, refused_at FROM grab_refusal;
DROP TABLE grab_refusal;
ALTER TABLE grab_refusal_pairs RENAME TO grab_refusal;
-- 0109
DELETE FROM _sqlx_migrations WHERE version = 109;
CREATE TABLE quality_backfill (id INTEGER PRIMARY KEY CHECK (id = 1), state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'running', 'completed')), cursor INTEGER NOT NULL DEFAULT 0, probed INTEGER NOT NULL DEFAULT 0, filled INTEGER NOT NULL DEFAULT 0, unreadable INTEGER NOT NULL DEFAULT 0, started_at INTEGER, finished_at INTEGER, updated_at INTEGER) STRICT;
INSERT INTO quality_backfill (id, state) VALUES (1, 'completed');
-- 0108
DELETE FROM _sqlx_migrations WHERE version = 108;
ALTER TABLE root_folders DROP COLUMN copies_accepted_at;
-- 0107
DELETE FROM _sqlx_migrations WHERE version = 107;
ALTER TABLE grab_history DROP COLUMN indexer_id;
-- 0106
DELETE FROM _sqlx_migrations WHERE version = 106;
-- 0105
DELETE FROM _sqlx_migrations WHERE version = 105;
-- 0104
DELETE FROM _sqlx_migrations WHERE version = 104;
DROP TABLE deleted_release_groups;
ALTER TABLE artists DROP COLUMN discography_checked_at;
ALTER TABLE seasons DROP COLUMN empty_search_cycles;
-- 0103
DELETE FROM _sqlx_migrations WHERE version = 103;
CREATE TABLE calendar_settings (id INTEGER PRIMARY KEY CHECK (id = 1), default_token_expiry_secs INTEGER, updated_at INTEGER) STRICT;
INSERT INTO calendar_settings (id) VALUES (1);
-- 0102
DELETE FROM _sqlx_migrations WHERE version = 102;
ALTER TABLE albums DROP COLUMN last_search_at;
ALTER TABLE episodes DROP COLUMN last_search_at;
-- 0101
DELETE FROM _sqlx_migrations WHERE version = 101;
ALTER TABLE scan_review_item DROP COLUMN last_refusal_files;
ALTER TABLE scan_review_item DROP COLUMN last_refusal_candidate;
-- 0100
DELETE FROM _sqlx_migrations WHERE version = 100;
COMMIT;
