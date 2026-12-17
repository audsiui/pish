-- `load_search_neighbors` probes prev/next by session + seq across both
-- archived states; the partial active index and (session_id, archived, seq)
-- cannot serve it.
CREATE INDEX IF NOT EXISTS idx_messages_session_seq_all
    ON messages(session_id, seq, archived);
