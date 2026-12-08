CREATE TABLE IF NOT EXISTS subagent_delegations (
    delegation_id TEXT PRIMARY KEY,
    parent_session_id TEXT NOT NULL,
    origin TEXT,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    delivered_at TEXT,
    FOREIGN KEY (parent_session_id) REFERENCES sessions(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS subagent_runs (
    subagent_id TEXT PRIMARY KEY,
    delegation_id TEXT NOT NULL,
    child_session_id TEXT NOT NULL,
    task_index INTEGER NOT NULL,
    goal TEXT NOT NULL,
    status TEXT NOT NULL,
    result_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(delegation_id, task_index),
    FOREIGN KEY (delegation_id) REFERENCES subagent_delegations(delegation_id) ON DELETE CASCADE,
    FOREIGN KEY (child_session_id) REFERENCES sessions(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_subagent_delegations_parent
    ON subagent_delegations(parent_session_id, created_at);
CREATE INDEX IF NOT EXISTS idx_subagent_runs_delegation
    ON subagent_runs(delegation_id, task_index);
