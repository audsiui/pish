-- Hermes 风格的 CJK 子串索引：基础 messages_fts 继续服务普通词查询，
-- trigram 索引服务 >=3 字符的 CJK 子串；tool 行不进入 trigram，避免大输出把索引撑爆。
CREATE VIEW IF NOT EXISTS messages_fts_trigram_src AS
SELECT rowid, content
FROM messages
WHERE role <> 'tool';

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts_trigram USING fts5(
    content,
    content='messages_fts_trigram_src',
    content_rowid='rowid',
    tokenize='trigram'
);

INSERT INTO messages_fts_trigram(messages_fts_trigram) VALUES('rebuild');

CREATE TRIGGER IF NOT EXISTS messages_fts_trigram_ai
AFTER INSERT ON messages
WHEN new.role <> 'tool'
BEGIN
    INSERT INTO messages_fts_trigram(rowid, content)
    VALUES (new.rowid, new.content);
END;

CREATE TRIGGER IF NOT EXISTS messages_fts_trigram_ad
AFTER DELETE ON messages
WHEN old.role <> 'tool'
BEGIN
    INSERT INTO messages_fts_trigram(messages_fts_trigram, rowid, content)
    VALUES ('delete', old.rowid, old.content);
END;

CREATE TRIGGER IF NOT EXISTS messages_fts_trigram_au_delete
AFTER UPDATE OF content ON messages
WHEN old.role <> 'tool'
BEGIN
    INSERT INTO messages_fts_trigram(messages_fts_trigram, rowid, content)
    VALUES ('delete', old.rowid, old.content);
END;

CREATE TRIGGER IF NOT EXISTS messages_fts_trigram_au_insert
AFTER UPDATE OF content ON messages
WHEN new.role <> 'tool'
BEGIN
    INSERT INTO messages_fts_trigram(rowid, content)
    VALUES (new.rowid, new.content);
END;
