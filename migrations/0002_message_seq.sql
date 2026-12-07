ALTER TABLE messages ADD COLUMN seq INTEGER NOT NULL DEFAULT 0;
UPDATE messages SET seq = rowid;
CREATE INDEX IF NOT EXISTS idx_messages_seq ON messages(session_id, seq);
