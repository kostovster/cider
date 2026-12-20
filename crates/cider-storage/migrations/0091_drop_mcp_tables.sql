-- Drop the tables of the retired MCP server.
--
-- The MCP server is gone, and nothing reads `mcp_tokens`, `mcp_invocations` or
-- `mcp_settings` any more. The tokens are stored as SHA-256 hashes only, the
-- invocation log holds keys-only argument summaries, and the settings row holds
-- the enable flag and the log retention, so dropping them loses nothing another
-- surface uses. The migrations that created them stay as they are (applied
-- migrations are frozen); this one removes what they created. Dropping
-- `mcp_invocations` drops its index with it.
--
-- ROLLBACK: restore the pre-upgrade snapshot. Or, with ciderd stopped, delete
-- this version from `_sqlx_migrations` and recreate the three tables empty, in
-- one transaction (RUNBOOK.md "Soft rollback to v0.48.2 (0088)"); the old
-- release then boots with the MCP server off and no tokens.

DROP TABLE IF EXISTS mcp_invocations;
DROP TABLE IF EXISTS mcp_tokens;
DROP TABLE IF EXISTS mcp_settings;
