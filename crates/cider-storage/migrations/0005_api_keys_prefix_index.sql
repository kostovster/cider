-- Index the non-secret `prefix` column so api-key verification fetches a
-- small indexed candidate set keyed on the stored prefix, then HMAC-compares
-- each candidate — never an O(n) full-table scan (issue #11, ADR 0017).

CREATE INDEX IF NOT EXISTS idx_api_keys_prefix ON api_keys (prefix);
