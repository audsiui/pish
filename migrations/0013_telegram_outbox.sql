CREATE TABLE IF NOT EXISTS telegram_outbox (
    id TEXT PRIMARY KEY,
    chat_id INTEGER NOT NULL,
    text TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'final',
    status TEXT NOT NULL CHECK(status IN ('pending','sending','delivered','abandoned')),
    attempts INTEGER NOT NULL DEFAULT 0,
    recovered INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT NOT NULL,
    last_error TEXT,
    telegram_message_id INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    delivered_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_telegram_outbox_due
    ON telegram_outbox(status, next_attempt_at);
