use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::Config;
use crate::paths::PishPaths;

pub const SESSION_COOKIE: &str = "pish_webui_session";
pub const SESSION_TTL_SECONDS: i64 = 30 * 24 * 3600;
pub const TICKET_TTL_SECONDS: i64 = 30;

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn random_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub fn resolve_token(paths: &PishPaths, config: &Config) -> Result<String> {
    let configured = config.webui.token.trim();
    if !configured.is_empty() {
        return Ok(configured.to_string());
    }
    if let Ok(value) = std::env::var("PISH_WEBUI_TOKEN") {
        let value = value.trim();
        if !value.is_empty() {
            return Ok(value.to_string());
        }
    }
    let path = paths.webui_token();
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let value = existing.trim();
        if !value.is_empty() {
            return Ok(value.to_string());
        }
    }
    let token = random_secret();
    crate::paths::write_private(&path, token.as_bytes())
        .with_context(|| format!("写入 WebUI token 失败: {}", path.display()))?;
    log::info!("已生成 WebUI token 文件：{}", path.display());
    Ok(token)
}

#[derive(Serialize, Deserialize)]
struct PersistedSessions {
    token_id: String,
    sessions: HashMap<String, i64>,
}

struct SessionStore {
    path: PathBuf,
    token_id: String,
}

pub struct AuthState {
    token: String,
    sessions: Mutex<HashMap<String, i64>>,
    tickets: Mutex<HashMap<String, i64>>,
    store: Option<SessionStore>,
}

impl AuthState {
    #[cfg(test)]
    pub fn new(token: String) -> Self {
        Self {
            token,
            sessions: Mutex::new(HashMap::new()),
            tickets: Mutex::new(HashMap::new()),
            store: None,
        }
    }

    /// Auth state whose cookie sessions survive a daemon restart. The file is
    /// bound to a fingerprint of `token`: rotating the login token invalidates
    /// every previously issued session.
    pub fn persistent(token: String, path: PathBuf) -> Self {
        let token_id = token_fingerprint(&token);
        let now = now_secs();
        let mut sessions = HashMap::new();
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(saved) = serde_json::from_str::<PersistedSessions>(&raw)
            && saved.token_id == token_id
        {
            sessions = saved
                .sessions
                .into_iter()
                .filter(|(_, expiry)| *expiry > now)
                .collect();
        }
        Self {
            token,
            sessions: Mutex::new(sessions),
            tickets: Mutex::new(HashMap::new()),
            store: Some(SessionStore { path, token_id }),
        }
    }

    fn persist_sessions(&self, sessions: &HashMap<String, i64>) {
        let Some(store) = &self.store else {
            return;
        };
        let payload = PersistedSessions {
            token_id: store.token_id.clone(),
            sessions: sessions.clone(),
        };
        let result = serde_json::to_vec_pretty(&payload)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| crate::paths::write_private(&store.path, &bytes));
        if let Err(err) = result {
            log::warn!("写入 WebUI 会话文件失败: {err:#}");
        }
    }

    pub fn token_matches(&self, candidate: &str) -> bool {
        constant_time_eq(candidate.trim().as_bytes(), self.token.as_bytes())
    }

    pub fn create_session(&self) -> String {
        let id = random_secret();
        let expires_at = now_secs() + SESSION_TTL_SECONDS;
        let mut sessions = self.sessions.lock().expect("lock poisoned");
        let now = now_secs();
        sessions.retain(|_, expiry| *expiry > now);
        sessions.insert(id.clone(), expires_at);
        self.persist_sessions(&sessions);
        id
    }

    pub fn verify_session(&self, id: &str) -> bool {
        if id.is_empty() {
            return false;
        }
        let mut sessions = self.sessions.lock().expect("lock poisoned");
        match sessions.get(id).copied() {
            Some(expiry) if expiry > now_secs() => true,
            Some(_) => {
                sessions.remove(id);
                self.persist_sessions(&sessions);
                false
            }
            None => false,
        }
    }

    pub fn remove_session(&self, id: &str) {
        let mut sessions = self.sessions.lock().expect("lock poisoned");
        if sessions.remove(id).is_some() {
            self.persist_sessions(&sessions);
        }
    }

    pub fn mint_ticket(&self) -> (String, i64) {
        let ticket = random_secret();
        let now = now_secs();
        let mut tickets = self.tickets.lock().expect("lock poisoned");
        tickets.retain(|_, expiry| *expiry > now);
        tickets.insert(ticket.clone(), now + TICKET_TTL_SECONDS);
        (ticket, TICKET_TTL_SECONDS)
    }

    pub fn consume_ticket(&self, ticket: &str) -> bool {
        if ticket.is_empty() {
            return false;
        }
        let mut tickets = self.tickets.lock().expect("lock poisoned");
        match tickets.remove(ticket) {
            Some(expiry) => expiry > now_secs(),
            None => false,
        }
    }
}

fn token_fingerprint(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub fn is_loopback_host(host_header: &str) -> bool {
    let authority = host_header.trim();
    let hostname = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(
        hostname.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

pub fn host_and_origin_allowed(
    host_header: Option<&str>,
    origin: Option<&str>,
    loopback_bind: bool,
) -> bool {
    let Some(host) = host_header.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    if loopback_bind && !is_loopback_host(host) {
        return false;
    }
    let Some(origin) = origin.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let origin_authority = authority.split('/').next().unwrap_or("");
    if loopback_bind {
        is_loopback_host(origin_authority)
            && is_loopback_host(host)
            && origin_authority.eq_ignore_ascii_case(host)
    } else {
        origin_authority.eq_ignore_ascii_case(host)
    }
}
