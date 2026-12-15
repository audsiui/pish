CREATE TABLE IF NOT EXISTS notifications (
  id TEXT PRIMARY KEY,
  channel TEXT NOT NULL,
  target TEXT NOT NULL,
  kind TEXT NOT NULL,
  title TEXT NOT NULL,
  body TEXT NOT NULL,
  source_session_id TEXT,
  source_job_id TEXT,
  source_run_id TEXT,
  files_json TEXT,
  read_at TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_notifications_channel_created
  ON notifications(channel, created_at DESC);
ALTER TABLE sessions ADD COLUMN cron_job_id TEXT;
ALTER TABLE sessions ADD COLUMN cron_run_id TEXT;
