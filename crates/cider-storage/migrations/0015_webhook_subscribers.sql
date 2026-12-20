-- Webhook subscribers — outbound CloudEvents delivery targets (issue #25).
--
-- One row per configured subscriber. `url` is the delivery endpoint. The
-- optional bearer token is held in `bearer_enc` — an XChaCha20-Poly1305 blob
-- (ADR 0018) the repo encrypts on write and decrypts on read, exactly like
-- the indexer / download-client `_enc` columns; a subscriber with no bearer
-- stores NULL. `event_filter` is the per-subscriber event-type GLOB
-- (`cider.media.*`); only the `*` wildcard is honoured by the minimal glob
-- matcher in cider-events. `enabled` gates whether the event bus delivers to
-- this subscriber. `created_at` is an i64 Unix-second timestamp.
--
-- No foreign keys: subscribers are standalone config. Delivery health
-- (last_success / last_failure) is runtime state owned by the in-memory
-- EventBus in cider-events (issue #25 §4), not persisted here.

CREATE TABLE IF NOT EXISTS webhook_subscribers (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL,
    url          TEXT    NOT NULL,
    event_filter TEXT    NOT NULL,
    bearer_enc   BLOB,
    enabled      INTEGER NOT NULL,
    created_at   INTEGER NOT NULL
) STRICT;
