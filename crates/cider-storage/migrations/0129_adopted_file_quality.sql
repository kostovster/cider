-- A movie or episode file recorded with no known quality takes the quality
-- its file name states in the naming scheme's own tag.
--
-- The library scan recorded the files it found where they lay with no
-- quality (`Unknown` in `movie_files`, NULL in `episode_files`), even when
-- the name ends in the tag cider names its own files with (` Bluray-1080p`,
-- ` WEBDL-720p`, ` 2160p`, ` SDTV`). Such a row takes the bare `QualityTier`
-- word that tag names. The tag must end the file name before its one
-- extension, after a space and in its own case, as the scheme writes it; a
-- tag inside a folder's name, before a second extension or in another case
-- fills nothing. A file in a Plex extras folder (`Extras`, `Featurettes`,
-- `Trailers`, ...) keeps no quality, as the scan records one. A row that
-- records a quality, and a name in any other style (`1080p.BluRay`), stay as
-- they are. No file is read.
--
-- ROLLBACK: an older image reads every word this writes. Restore the
-- pre-upgrade snapshot, or, with ciderd stopped, run only the 0129 step of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which deletes this version and
-- nothing else; the qualities it filled stay, and running this migration
-- again fills nothing more. The rest of that file goes on down to v0.50.0.
-- CHANGELOG.md names the version that runs it.

CREATE TEMP TABLE adopted_quality_tag (
    tag  TEXT NOT NULL PRIMARY KEY,
    word TEXT NOT NULL
) STRICT;

INSERT INTO temp.adopted_quality_tag (tag, word) VALUES
    ('SDTV', 'Sdtv'),
    ('WEBDL-480p', 'WebDl480p'),
    ('Bluray-480p', 'BluRay480p'),
    ('720p', 'UnknownSource720p'),
    ('WEBDL-720p', 'WebDl720p'),
    ('Bluray-720p', 'BluRay720p'),
    ('1080p', 'UnknownSource1080p'),
    ('WEBDL-1080p', 'WebDl1080p'),
    ('Bluray-1080p', 'BluRay1080p'),
    ('2160p', 'UnknownSource2160p'),
    ('WEBDL-2160p', 'WebDl2160p'),
    ('Bluray-2160p', 'BluRay2160p');

CREATE TEMP TABLE adopted_quality_extras (
    folder TEXT NOT NULL PRIMARY KEY
) STRICT;

INSERT INTO temp.adopted_quality_extras (folder) VALUES
    ('extras'),
    ('featurettes'),
    ('behind the scenes'),
    ('deleted scenes'),
    ('interviews'),
    ('scenes'),
    ('shorts'),
    ('trailers'),
    ('other');

-- `rtrim(path, replace(path, '/', ''))` is the path up to its last `/`, so
-- the extras test reads the folder holding the file and no other.
UPDATE movie_files SET quality = named.word
FROM temp.adopted_quality_tag AS named
WHERE movie_files.quality = 'Unknown'
  AND movie_files.path GLOB '* ' || named.tag || '.*'
  AND NOT movie_files.path GLOB '* ' || named.tag || '.*[./]*'
  AND NOT EXISTS (
      SELECT 1 FROM temp.adopted_quality_extras AS extras
      WHERE lower(rtrim(movie_files.path, replace(movie_files.path, '/', '')))
            GLOB '*/' || extras.folder || '/'
  );

UPDATE episode_files SET quality = named.word
FROM temp.adopted_quality_tag AS named
WHERE episode_files.quality IS NULL
  AND episode_files.path GLOB '* ' || named.tag || '.*'
  AND NOT episode_files.path GLOB '* ' || named.tag || '.*[./]*'
  AND NOT EXISTS (
      SELECT 1 FROM temp.adopted_quality_extras AS extras
      WHERE lower(rtrim(episode_files.path, replace(episode_files.path, '/', '')))
            GLOB '*/' || extras.folder || '/'
  );

DROP TABLE temp.adopted_quality_tag;
DROP TABLE temp.adopted_quality_extras;
