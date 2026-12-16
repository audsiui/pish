-- Every session-message lookup already uses either the active partial index
-- or `idx_messages_session_archived`; the original created_at index only adds
-- B-tree maintenance to every INSERT.
DROP INDEX IF EXISTS idx_messages_session;

-- `list_sessions` orders across session kinds by updated_at.
CREATE INDEX IF NOT EXISTS idx_sessions_updated
    ON sessions(updated_at DESC);

-- Quoting a bot-delivered message looked up the outbox by chat + message id.
CREATE INDEX IF NOT EXISTS idx_telegram_outbox_message
    ON telegram_outbox(chat_id, telegram_message_id, delivered_at DESC);

-- Include created_at so the due-queue scan needs no temporary sort.
DROP INDEX IF EXISTS idx_telegram_outbox_due;
CREATE INDEX IF NOT EXISTS idx_telegram_outbox_due
    ON telegram_outbox(status, next_attempt_at, created_at);
