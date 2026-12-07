-- Token budgeting no longer re-encodes the whole history with BPE on every
-- turn. A request anchors the provider's reported prompt size at a known
-- history position, and each message carries its own rough token count so the
-- delta is a plain sum.
ALTER TABLE sessions ADD COLUMN usage_anchor_json TEXT;
ALTER TABLE messages ADD COLUMN rough_text_tokens INTEGER;
ALTER TABLE messages ADD COLUMN image_count INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_messages_unbackfilled
    ON messages (id) WHERE rough_text_tokens IS NULL;
