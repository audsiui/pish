use super::cache::ImageCache;
use super::model::SessionActivity;
use super::model::SessionState;
use super::*;
use crate::shell::ShellSession;
use crate::store::MessageRow;
use crate::store::SessionRow;
use chrono::DateTime;
use chrono::Utc;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

impl Session {
    pub(super) fn from_row(
        row: SessionRow,
        messages: Vec<MessageRow>,
        workspace: PathBuf,
        shell_dir: PathBuf,
    ) -> Self {
        Self::from_row_with(row, messages, workspace, shell_dir, None)
    }

    pub(super) fn from_row_with(
        row: SessionRow,
        messages: Vec<MessageRow>,
        workspace: PathBuf,
        shell_dir: PathBuf,
        toolsets: Option<Vec<String>>,
    ) -> Self {
        let paused = row.queue_paused != 0;
        let compression_failures = row.compression_failures.max(0) as u32;
        let compression_cooldown_until = row
            .compression_cooldown_until
            .as_deref()
            .and_then(|value| value.parse::<DateTime<Utc>>().ok());
        let compression_ineffective = row.compression_ineffective.max(0) as u32;
        let compression_verdict_pending = row.compression_verdict_pending != 0;
        let compression_last_error = row.compression_last_error.clone();
        let usage_anchor = row
            .usage_anchor_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let tool_calls = messages
            .iter()
            .filter_map(|message| {
                message.tool_calls.as_ref().map(|_| {
                    (
                        message.id.clone(),
                        Arc::new(crate::transcript::parse_tool_calls(
                            message.tool_calls.as_deref(),
                        )),
                    )
                })
            })
            .collect::<crate::transcript::ToolCallCache>();
        Self {
            id: row.id.clone(),
            system_prompt: Mutex::new(Arc::<str>::from(row.system_prompt.as_str())),
            shell: tokio::sync::Mutex::new(ShellSession::new(workspace.clone(), shell_dir)),
            info: Mutex::new(SessionInfo::from(&row)),
            messages: Mutex::new(messages.into_iter().map(Arc::new).collect()),
            tool_calls: Mutex::new(tool_calls),
            state: Mutex::new(SessionState {
                activity: SessionActivity::Idle,
                queue: VecDeque::new(),
                paused,
            }),
            notices: Mutex::new(Vec::new()),
            steering: Mutex::new(Vec::new()),
            current_turn: Mutex::new(None),
            notice_events: crate::turn::turn_events().0,
            pending_clarify: Mutex::new(None),
            clarify_available: std::sync::atomic::AtomicBool::new(false),
            review: Mutex::new(None),
            last_review_summary: Mutex::new(None),
            read_files: Mutex::new(HashMap::new()),
            compression_failures: Mutex::new(compression_failures),
            compression_cooldown_until: Mutex::new(compression_cooldown_until),
            compression_ineffective: Mutex::new(compression_ineffective),
            compression_verdict_pending: Mutex::new(compression_verdict_pending),
            compression_last_error: Mutex::new(compression_last_error),
            usage_anchor: Mutex::new(usage_anchor),
            image_cache: Mutex::new(ImageCache::default()),
            workspace,
            toolsets,
            kind: row.kind.clone(),
            skills_baseline: Mutex::new(None),
            memory_refs_baseline: Mutex::new(None),
            turns_since_memory_review: std::sync::atomic::AtomicU32::new(0),
            iters_since_skill_review: std::sync::atomic::AtomicU32::new(0),
            review_counters_seeded: std::sync::atomic::AtomicBool::new(false),
        }
    }
}
