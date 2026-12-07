use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One line on the local socket. Requests/responses are correlated by `id`;
/// events are pushed by the daemon while a turn is running.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireMsg {
    Request {
        id: u64,
        method: String,
        #[serde(default)]
        params: Value,
    },
    Response {
        id: u64,
        #[serde(default)]
        result: Value,
    },
    Error {
        id: u64,
        code: String,
        message: String,
    },
    Event {
        event: String,
        #[serde(default)]
        data: Value,
    },
}
