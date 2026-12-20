-- A release group removed from the library because its album was merged into
-- another album of its artist names the album kept in its place.
--
-- Two albums of one artist whose tracks carry the same recordings are one work
-- the provider lists twice. The track-population walk keeps one of them, moves
-- or settles the other's files onto it and removes the other, recording its
-- release group in `deleted_release_groups` as an operator's delete does, so the
-- weekly discography re-check never adds it back. `merged_into` is the album it
-- was merged into, which the library scan and the album add take for the group;
-- NULL is an operator's delete. Deleting the kept album turns the row into a
-- plain delete. Every row starts NULL.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, follow
-- RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0118)" through its 0117 steps,
-- which drop the column; every recorded release group is kept.

ALTER TABLE deleted_release_groups
    ADD COLUMN merged_into INTEGER REFERENCES albums(id) ON DELETE SET NULL;
