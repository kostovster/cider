-- cider can make subtitles for the movies and episodes that lack them.
--
-- `subtitle_settings` is the one row of the settings: whether subtitles are
-- made, off on every install until it is turned on, the languages (a JSON array
-- of `en`, `es`, `de`, `bg`), and the address, key and names of the models. It is
-- on only with an address, a translating model and a language.
-- `api_key_enc` is encrypted like every other stored credential.
--
-- `subtitle_work` holds one row for each video file cider looked at. `seen` is
-- the size and the time of change the file had then; after a look that failed it
-- and everything a look finds are NULL. `in_file` are the languages the file
-- itself carries, `english` where cider can take its English from: a text track,
-- captions in the picture or the sound, NULL for nowhere.
-- `beside` are the languages of other people's subtitle files beside it,
-- `english_beside` whether one of them is English text, `own` the languages of
-- cider's own files there. `failures` and `next_at` say when a video that could
-- not be done is tried again. `script` is the English text with its times and
-- notes while languages are still to be made from it, `draft` the translation at
-- hand into `draft_language`; both are NULL once the work is done. `told` is 0
-- from a written subtitle until the media servers were asked to look again.
--
-- No row changes, and the work table starts empty.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0143 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop both
-- tables and delete this version. The subtitle files stay on the disk;
-- CHANGELOG.md names the command that removes them, and the version that runs
-- this migration.

CREATE TABLE subtitle_settings (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    make_subtitles    INTEGER NOT NULL DEFAULT 0 CHECK (make_subtitles IN (0, 1)),
    languages         TEXT    NOT NULL DEFAULT '[]',
    url               TEXT,
    api_key_enc       BLOB,
    translating_model TEXT,
    listening_model   TEXT,
    updated_at        INTEGER,
    CHECK (make_subtitles = 0
           OR (url IS NOT NULL AND translating_model IS NOT NULL AND json_array_length(languages) > 0))
) STRICT;

INSERT INTO subtitle_settings (id) VALUES (1);

CREATE TABLE subtitle_work (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    movie_file_id   INTEGER UNIQUE REFERENCES movie_files(id) ON DELETE CASCADE,
    episode_file_id INTEGER UNIQUE REFERENCES episode_files(id) ON DELETE CASCADE,
    seen            TEXT,
    in_file         TEXT,
    english         TEXT    CHECK (english IN ('track', 'captions', 'sound')),
    beside          TEXT,
    english_beside  INTEGER CHECK (english_beside IN (0, 1)),
    own             TEXT,
    failures        INTEGER NOT NULL DEFAULT 0,
    next_at         INTEGER NOT NULL DEFAULT 0,
    script          TEXT,
    draft_language  TEXT    CHECK (draft_language IN ('en', 'es', 'de', 'bg')),
    draft           TEXT,
    told            INTEGER NOT NULL DEFAULT 1 CHECK (told IN (0, 1)),
    CHECK ((movie_file_id IS NULL) <> (episode_file_id IS NULL)),
    CHECK ((draft_language IS NULL) = (draft IS NULL)),
    CHECK ((seen IS NOT NULL AND in_file IS NOT NULL AND beside IS NOT NULL AND english_beside IS NOT NULL
            AND own IS NOT NULL)
           OR (seen IS NULL AND in_file IS NULL AND english IS NULL AND beside IS NULL AND english_beside IS NULL
               AND own IS NULL AND script IS NULL AND draft IS NULL))
) STRICT;
