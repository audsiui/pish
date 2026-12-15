ALTER TABLE sessions ADD COLUMN channel TEXT NOT NULL DEFAULT '';

UPDATE sessions SET channel = 'telegram' WHERE kind = 'user';

CREATE INDEX IF NOT EXISTS idx_sessions_channel_updated
    ON sessions(channel, updated_at DESC);
