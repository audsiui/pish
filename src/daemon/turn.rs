use super::*;

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
pub(crate) async fn run_turn_once(
    state: Arc<AppState>,
    session: Arc<Session>,
    input: TurnInput,
    cancel: CancellationToken,
    events: TurnEvents,
    turn_id: String,
    admission_id: Option<String>,
    options: turn_loop::TurnOptions,
    notice: bool,
) -> turn_loop::TurnOutcome {
    // Snapshot before the move: both the runtime and the input need it.
    let clarify = input.clarify && session.clarify_available();
    let ctx = TurnContext {
        state: state.clone(),
        session: session.clone(),
        turn_id: turn_id.clone(),
        input,
        admission_id: admission_id.clone(),
        cancel,
        cancel_reason: Arc::new(std::sync::Mutex::new(None)),
        events: events.clone(),
        clarify_available: clarify,
        options,
        notice,
    };
    let result = AssertUnwindSafe(turn_loop::run_turn(ctx))
        .catch_unwind()
        .await;
    match result {
        Ok(outcome) => outcome,
        Err(payload) => {
            let message = panic_message(payload.as_ref());
            log::error!(
                "回合 {turn_id} panic: 会话={} admission={} panic={message}",
                session.id,
                admission_id.as_deref().unwrap_or("-"),
            );
            finish_turn_panic(&state, &session, &turn_id, admission_id.as_deref(), &events).await
        }
    }
}

/// Render a caught panic payload as text for logs without requiring `'static`.
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// Terminal cleanup for a panicked turn: no lease, no started admission, a
/// visible assistant notice and a failed event.
pub(crate) async fn finish_turn_panic(
    state: &Arc<AppState>,
    session: &Arc<Session>,
    turn_id: &str,
    admission_id: Option<&str>,
    events: &TurnEvents,
) -> turn_loop::TurnOutcome {
    let store = state.sessions.store();
    let error = "回合发生 panic".to_string();
    // Write the assistant boundary first, but only when the transcript really
    // ends on this turn's dangling user/tool row: a panic before the turn wrote
    // anything (or after it already completed) must not append a second
    // assistant row to someone else's tail.
    let needs_boundary = session
        .messages_snapshot()
        .last()
        .is_some_and(|message| message.role == "user" || message.role == "tool");
    if needs_boundary
        && let Err(err) = session
            .push_message_meta(
                store,
                "assistant",
                "[pish] 回合发生 panic",
                None,
                None,
                None,
                crate::store::MessageMeta {
                    finish_reason: Some("failed".to_string()),
                    ..Default::default()
                },
            )
            .await
    {
        log::warn!(
            "panic 清理保存助手边界失败: 会话={} 回合={turn_id} error={err:#}",
            session.id
        );
    }
    if let Err(err) = store
        .finalize_turn_tx(
            &session.id,
            turn_id,
            admission_id,
            admission_id.map(|_| AdmissionStatus::Failed),
            "turn_panic",
            Some(&error),
        )
        .await
    {
        log::warn!(
            "panic 清理提交回合终态失败: 会话={} 回合={turn_id} error={err:#}",
            session.id
        );
    }
    if admission_id.is_some()
        && let Err(err) = store.clear_turn_lease_for_turn(&session.id, turn_id).await
    {
        log::warn!(
            "panic 清理删除租约失败: 会话={} 回合={turn_id} error={err:#}",
            session.id
        );
    }
    session.finish_turn_state(turn_id);
    let _ = events.send(TurnEvent::Failed {
        turn_id: turn_id.to_string(),
        error: error.clone(),
        exit_reason: "failed".to_string(),
    });
    turn_loop::TurnOutcome {
        status: turn_loop::TurnStatus::Failed,
        exit_reason: turn_loop::TurnExitReason::Failed,
        final_response: None,
        message_id: None,
        usage: Default::default(),
        estimated_cost_usd: 0.0,
        iterations: 0,
    }
}
