use super::*;

/// The daemon's control socket: lifecycle and status only. Chat, sessions,
/// memory and cron are driven in-process by the Telegram surface, so their
/// wire methods were removed with the CLI chat clients.
pub(crate) async fn dispatch(
    state: &Arc<AppState>,
    id: u64,
    method: &str,
    _params: Value,
    tx: UnboundedSender<WireMsg>,
) -> Result<()> {
    match method {
        "runtime.describe" => {
            let report = crate::report::RuntimeReport::collect(state).await?;
            send_result(&tx, id, serde_json::to_value(report)?);
        }
        "runtime.busy" => {
            let sessions = state.sessions.busy_sessions();
            send_result(&tx, id, json!({ "sessions": sessions }));
        }
        "runtime.shutdown" => {
            send_result(&tx, id, json!({"ok": true}));
            state.shutdown.cancel();
        }
        _ => bail!("未知方法: {method}"),
    }
    Ok(())
}

pub(crate) fn send_result(tx: &UnboundedSender<WireMsg>, id: u64, result: Value) {
    let _ = tx.send(WireMsg::Response { id, result });
}
