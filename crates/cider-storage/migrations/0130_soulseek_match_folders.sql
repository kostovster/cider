-- A Soulseek match records the peer folders holding the audio files it
-- counted, beside the count `soulseek_match_expectations` keeps.
--
-- A copy kept in disc folders (`CD1`, `Disc 2`) is grabbed by listing each
-- folder by itself, since a peer running slskd answers a folder with every
-- file beneath it as bare names; only the folders the search saw tell the grab
-- where the files lie. Each row is one folder of one match, the peer path as
-- the search wrote it: the album folder, one of its disc folders, or the folder
-- of the one file an item search matched. A match's folders are written with
-- its count and go when it is pruned or written again. No row is filled: an
-- expectation recorded before this migration has no folder, reads as none, and
-- its copy is grabbed only after the next search records it again.
--
-- ROLLBACK: an older image does not read this table. Restore the pre-upgrade
-- snapshot, or, with ciderd stopped, run only the 0130 steps of
-- examples/sql/soft-rollback-to-v0.50.0.sql, which delete this version and
-- drop the table; every match's count is kept. The rest of that file goes on
-- down to v0.50.0. CHANGELOG.md names the version that runs it.

CREATE TABLE soulseek_match_folders (
    release_id TEXT NOT NULL
        REFERENCES soulseek_match_expectations (release_id) ON DELETE CASCADE,
    folder     TEXT NOT NULL CHECK (length(folder) > 0),
    PRIMARY KEY (release_id, folder)
) STRICT;
