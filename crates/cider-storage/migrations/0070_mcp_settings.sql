-- MCP server enablement + invocation-log retention move from the `[mcp]` TOML
-- block into the database (ADR 0031, epic #563) so the operator toggles the
-- server in the Settings UI and the change applies without an SSH + restart,
-- mirroring `download_settings` (migration 0059) / `webhooks_settings`
-- (migration 0064).
--
-- `mcp_settings` is a singleton row (`CHECK (id = 1)`) seeded fail-closed: the
-- server is disabled by default (`enabled = 0`, matching
-- `McpEnabled::default = Disabled`) and keeps 30 days of invocation-log history
-- (the issue #45 default). `enabled` is a true-runtime toggle read per request;
-- `invocation_retention_days` is boot-sourced and applies on restart. All
-- timestamps are i64 Unix seconds.

CREATE TABLE IF NOT EXISTS mcp_settings (
    id                        INTEGER PRIMARY KEY CHECK (id = 1),
    enabled                   INTEGER NOT NULL DEFAULT 0,
    invocation_retention_days INTEGER NOT NULL DEFAULT 30,
    updated_at                INTEGER
) STRICT;

INSERT INTO mcp_settings (id) VALUES (1);
