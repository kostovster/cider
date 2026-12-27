-- The old names of an album's files that are still to be taken off the disk.
--
-- A move of an album's files links each under its new name, records it there and
-- only then removes the old name. `left_names` holds each old name from that
-- record on until it is gone, so what a stopped move left is read here and
-- never guessed: `name` is the old name, `stands` the one that keeps the file.
-- `equal_copy` is 0 where the file moved, so the two must be names of one file,
-- and 1 where a file of the same bytes had the new name already, so the two may
-- be two files or, where that one was a link of it, names of one. Both names
-- are the bytes of a path, since a file name need not be text.
--
-- No row changes, and the table starts empty: a move an earlier version was
-- stopped in left old names nothing tells from files put there since, and they
-- stay for the library scan to settle.
--
-- ROLLBACK: an older image does not start on a database that records this
-- version. Restore the pre-upgrade snapshot, or, with ciderd stopped, run only
-- the 0139 steps of examples/sql/soft-rollback-to-v0.50.0.sql, which drop the
-- table and delete this version; an old name still to go then stays on the disk
-- beside the new one. The rest of that file goes on down to v0.50.0.
-- CHANGELOG.md names the version that runs it.

CREATE TABLE left_names (
    id         INTEGER PRIMARY KEY,
    album_id   INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    name       BLOB    NOT NULL UNIQUE,
    stands     BLOB    NOT NULL CHECK (stands <> name),
    equal_copy INTEGER NOT NULL CHECK (equal_copy IN (0, 1))
) STRICT;
