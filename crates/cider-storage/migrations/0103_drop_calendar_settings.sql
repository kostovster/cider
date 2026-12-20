-- Calendar-feed links take no default lifetime: a link expires only when its
-- token was minted with one, or when it is revoked. The singleton
-- `calendar_settings` row (0068) held that default, read only at boot, set by
-- no screen and never written on production, so the table goes. It holds no
-- data any other table reads.
--
-- Soft rollback: RUNBOOK.md "Soft rollback to v0.50.0 (0100 to 0103)"
-- recreates the table with its seed row.

DROP TABLE calendar_settings;
