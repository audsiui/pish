ALTER TABLE subagent_runs ADD COLUMN delivered_at TEXT;

-- Delegations delivered under the old batch-level ledger already reached the
-- parent; carry that state onto their runs so recovery does not resend them.
UPDATE subagent_runs
SET delivered_at = (
    SELECT d.delivered_at
    FROM subagent_delegations d
    WHERE d.delegation_id = subagent_runs.delegation_id
)
WHERE EXISTS (
    SELECT 1
    FROM subagent_delegations d
    WHERE d.delegation_id = subagent_runs.delegation_id
      AND d.delivered_at IS NOT NULL
);
