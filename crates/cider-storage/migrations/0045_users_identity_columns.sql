-- Users identity columns — additive prep for folding request_users
-- into the unified `users` table (0046).
--
-- These columns let a `users` row carry the Plex-account profile data that
-- today lives on `request_users`. Every column is additive: existing rows take
-- NULL / 0 defaults, and `plex_user_id` uniqueness is a PARTIAL index (NULLs
-- exempt) because a password-only operator has no Plex id. ALTER ... ADD COLUMN
-- preserves the table's STRICT typing. `request_users` is untouched here — it
-- still exists at this version; 0046 reads it, 0048 drops it.

ALTER TABLE users ADD COLUMN email TEXT;
ALTER TABLE users ADD COLUMN thumb_url TEXT;
ALTER TABLE users ADD COLUMN auto_approve INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN plex_user_id INTEGER;

CREATE UNIQUE INDEX IF NOT EXISTS idx_users_plex_user_id
    ON users (plex_user_id)
    WHERE plex_user_id IS NOT NULL;
