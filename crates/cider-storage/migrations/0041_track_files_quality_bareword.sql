-- track_files.quality now stores the bareword QualityTier::as_str form (matching
-- release_type / track_history.kind), not the JSON-quoted serde form the earlier
-- insert path wrote. Strip the surrounding quotes from any legacy JSON-quoted
-- value so it decodes under the new parse. Bareword and NULL rows are untouched.
UPDATE track_files
   SET quality = substr(quality, 2, length(quality) - 2)
 WHERE quality LIKE '"%"';
