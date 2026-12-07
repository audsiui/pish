ALTER TABLE todos ADD COLUMN parent TEXT;
ALTER TABLE todos ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
UPDATE todos SET status = 'completed' WHERE status = 'done';
