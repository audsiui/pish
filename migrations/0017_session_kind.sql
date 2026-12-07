-- Session provenance, so a cron run's throwaway session can be told apart
-- from a user's conversation.
ALTER TABLE sessions ADD COLUMN kind TEXT NOT NULL DEFAULT 'user';

CREATE INDEX IF NOT EXISTS idx_sessions_kind_updated
    ON sessions(kind, updated_at DESC);

-- Sessions created by the in-daemon cron engine before this column existed are
-- recognizable by the title `create_cron` always writes. The LIKE cannot catch
-- headless one-shots (indistinguishable from a user session), which is fine:
-- only cron owns a retention policy.
UPDATE sessions SET kind = 'cron' WHERE kind = 'user' AND title LIKE 'cron: %';
