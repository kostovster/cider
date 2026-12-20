-- Grab-history media-target link — correlate a grab to the library entity it
-- was grabbed for, so the import loop can resolve a completed download back to
-- its target by the client-side `external_id` (the qBittorrent info-hash)
-- instead of re-parsing the torrent name.
--
-- The pre-existing free-form `target` text column stays for the raw
-- `/api/search` + `/api/grab` surface, which has no library entity. These two
-- columns are the TYPED link the library grab paths (movie / series / album)
-- record: `target_kind` is the discriminator (`movie` / `series` / `album`),
-- `target_id` the library row id. Both are nullable — a grab from the raw
-- search surface, and every pre-existing row, carries no typed target.

ALTER TABLE grab_history ADD COLUMN target_kind TEXT;
ALTER TABLE grab_history ADD COLUMN target_id INTEGER;
