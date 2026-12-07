ALTER TABLE sessions ADD COLUMN compression_ineffective INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN compression_verdict_pending INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN compression_last_error TEXT;

ALTER TABLE turn_admissions ADD COLUMN kind TEXT NOT NULL DEFAULT 'user';
