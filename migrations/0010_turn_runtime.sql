ALTER TABLE sessions ADD COLUMN cached_tokens INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN reasoning_tokens INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN estimated_cost_usd REAL NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN last_exit_reason TEXT;
ALTER TABLE sessions ADD COLUMN last_error TEXT;
ALTER TABLE sessions ADD COLUMN queue_paused INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN compression_failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN compression_cooldown_until TEXT;

ALTER TABLE messages ADD COLUMN finish_reason TEXT;
ALTER TABLE messages ADD COLUMN tool_status TEXT;
ALTER TABLE messages ADD COLUMN tool_duration_ms INTEGER;

CREATE TABLE turn_admissions (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    submission_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    status TEXT NOT NULL CHECK(status IN
        ('queued','started','completed','failed','interrupted','cancelled','unknown')),
    text TEXT NOT NULL,
    origin TEXT,
    images_json TEXT NOT NULL DEFAULT '[]',
    turn_id TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    error TEXT,
    exit_reason TEXT,
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    cached_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
    estimated_cost_usd REAL NOT NULL DEFAULT 0,
    UNIQUE(session_id, submission_id),
    FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
);
CREATE INDEX idx_turn_admissions_session_status_seq
    ON turn_admissions(session_id, status, seq);

CREATE TABLE session_turn_leases (
    session_id TEXT PRIMARY KEY,
    holder TEXT NOT NULL,
    generation INTEGER NOT NULL,
    expires_at TEXT NOT NULL,
    acquired_at TEXT NOT NULL,
    FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
);
