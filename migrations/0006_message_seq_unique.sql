-- 修复历史数据中可能存在的重复 seq，再把它变成硬约束。
-- 按 (seq, created_at, rowid) 保持原有相对顺序重编号。
UPDATE messages
SET seq = ranked.new_seq
FROM (
    SELECT rowid AS rid,
           ROW_NUMBER() OVER (
               PARTITION BY session_id
               ORDER BY seq ASC, created_at ASC, rowid ASC
           ) AS new_seq
    FROM messages
) AS ranked
WHERE messages.rowid = ranked.rid;

DROP INDEX IF EXISTS idx_messages_seq;

CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_session_seq
    ON messages(session_id, seq);
