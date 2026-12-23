-- Append-only usage ledger. Each row snapshots the session kind and billing
-- model at the time usage was booked, plus whether pricing for that model was
-- configured then. Keeping ledger rows independent of `sessions` preserves
-- historical totals after a session is deleted or pruned by cron retention,
-- and prevents later model switches or pricing edits from rewriting history.
CREATE TABLE usage_ledger (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    total_tokens INTEGER NOT NULL DEFAULT 0,
    cached_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
    estimated_cost_usd REAL NOT NULL DEFAULT 0,
    priced INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_usage_ledger_kind ON usage_ledger(kind);
CREATE INDEX idx_usage_ledger_model ON usage_ledger(model);

-- Backfill existing aggregate usage once. Historical per-model attribution is
-- unknown for pre-ledger data, so attribute it to the session's current model
-- and kind. Positive stored cost proves pricing existed at booking time; zero
-- cost with recorded tokens is treated conservatively as unpriced usage.
INSERT INTO usage_ledger (
    session_id, kind, model,
    prompt_tokens, completion_tokens, total_tokens, cached_tokens, reasoning_tokens,
    estimated_cost_usd, priced, created_at
)
SELECT id, kind, model,
       prompt_tokens, completion_tokens, total_tokens, cached_tokens, reasoning_tokens,
       estimated_cost_usd,
       CASE WHEN estimated_cost_usd > 0 THEN 1 ELSE 0 END,
       updated_at
FROM sessions
WHERE prompt_tokens <> 0
   OR completion_tokens <> 0
   OR total_tokens <> 0
   OR cached_tokens <> 0
   OR reasoning_tokens <> 0
   OR estimated_cost_usd <> 0;
