-- Fold request_users into the unified `users` table.
--
-- Each request_users row becomes one role=`user` users row carrying its Plex
-- profile (email / thumb_url / auto_approve / plex_user_id). A migrated user
-- gets a non-argon2 sentinel password_hash (starts with `!`, can never verify)
-- until an admin sets a real one — the migration seeds no secret. The transient
-- `migrated_from_request_user_id` provenance column records the source row so
-- 0047 can repoint `requests` by it; 0048 drops the column once the repoint is
-- done.
--
-- Username disambiguation: `plex_username` is not unique, but `users.username`
-- is. A name that collides with an existing operator OR with another migrating
-- request user (two distinct Plex accounts sharing a username) is suffixed with
-- its globally-unique `plex_user_id`; a non-colliding name is carried verbatim.

ALTER TABLE users ADD COLUMN migrated_from_request_user_id INTEGER;

INSERT INTO users (
    username,
    password_hash,
    role,
    created_at,
    email,
    thumb_url,
    auto_approve,
    plex_user_id,
    migrated_from_request_user_id
)
SELECT
    CASE
        WHEN EXISTS (SELECT 1 FROM users u WHERE u.username = ru.plex_username)
             OR (SELECT count(*) FROM request_users r2
                 WHERE r2.plex_username = ru.plex_username) > 1
        THEN ru.plex_username || '-' || ru.plex_user_id
        ELSE ru.plex_username
    END,
    '!plex-migrated-no-login',
    'user',
    ru.first_seen_at,
    ru.email,
    ru.thumb_url,
    ru.auto_approve,
    ru.plex_user_id,
    ru.id
FROM request_users ru;
