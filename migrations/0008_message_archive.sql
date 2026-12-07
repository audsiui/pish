-- Compression keeps the original transcript searchable; only active rows feed
-- the API prompt. The active seq space stays unique, while archived rows may
-- share the summary row's seq (the summary replaces them in the active view).
ALTER TABLE messages ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;

DROP INDEX IF EXISTS idx_messages_session_seq;
CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_session_seq_active
    ON messages(session_id, seq) WHERE archived = 0;
CREATE INDEX IF NOT EXISTS idx_messages_session_archived
    ON messages(session_id, archived, seq);
