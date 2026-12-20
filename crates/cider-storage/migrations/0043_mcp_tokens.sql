-- MCP bearer tokens — operator-level credentials authorising the `/mcp`
-- Model Context Protocol surface (ADR 0016 §9). Replaces the former static
-- `[mcp].tokens` config list: tokens are now issued, listed, and revoked at
-- runtime through `/api/mcp-tokens` and backed by this table.
--
-- Only the token's hash is stored — the lowercase-hex SHA-256 of the plaintext,
-- the same digest the bearer middleware recomputes to authenticate a presented
-- token (`cider_mcp::hash_token`). The plaintext (`mcp_` + 43 base64url chars)
-- is shown once at issue time and never persisted. `hash` is UNIQUE so a
-- presented bearer is matched by a single indexed lookup rather than an O(n)
-- scan. `scope` is `read` or `read+write` (CHECK-constrained so a read-back is
-- always a valid scope). `expires_at` is NULL for no expiry; `revoked_at` is a
-- soft-delete stamp so a killed token keeps its audit row. `call_count` and
-- `last_used_at` are bumped on every authenticated request so the Settings UI
-- can show real usage. All timestamps are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS mcp_tokens (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL,
    hash         TEXT    NOT NULL UNIQUE,
    scope        TEXT    NOT NULL CHECK (scope IN ('read', 'read+write')),
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER,
    revoked_at   INTEGER,
    call_count   INTEGER NOT NULL DEFAULT 0,
    last_used_at INTEGER
) STRICT;
