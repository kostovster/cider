-- MCP tool-invocation log (issue #45) — one row per `/mcp` tool call, the
-- observability foundation the #46 per-token drawer and #44 usage summaries
-- read back. Written by the invocation hook wrapping `RegistryRoot::call_tool`
-- (the single point where the tool name, the ok / error outcome, the measured
-- duration, and the authenticated token id are all in scope) and pruned by the
-- daily retention sweep.
--
-- `token_id` references the calling `mcp_tokens` row but carries no FK: tokens
-- are soft-revoked (`revoked_at`), never hard-deleted, so an `ON DELETE CASCADE`
-- would be inert, and this audit trail should outlive a token regardless —
-- `grab_history.download_client` / `target_id` are the established no-FK
-- precedent. `outcome` is CHECK-constrained to the two values the hook writes so
-- a read-back is always valid. `arguments_redacted` is a KEYS-ONLY JSON array of
-- the call's top-level argument names (e.g. `["query"]`) — never an argument
-- value, sensitive or not — or NULL for a call with no arguments. `duration_ms`
-- is the wall-clock span of the wrapped tool call. All timestamps are i64 Unix
-- seconds. The `(token_id, created_at)` index serves both the per-token drawer's
-- newest-first page and the sweep's per-token floor.

CREATE TABLE IF NOT EXISTS mcp_invocations (
    id                 INTEGER PRIMARY KEY,
    token_id           INTEGER NOT NULL,
    tool               TEXT    NOT NULL,
    outcome            TEXT    NOT NULL CHECK (outcome IN ('ok', 'error')),
    duration_ms        INTEGER NOT NULL,
    arguments_redacted TEXT,
    created_at         INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_mcp_invocations_token_created
    ON mcp_invocations (token_id, created_at);
