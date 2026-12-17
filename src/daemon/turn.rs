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
    if let Some(admission_id) = admission_id {
        let _ = store
            .finish_admission(
                admission_id,
                AdmissionStatus::Failed,
                "turn_panic",
                Some(&error),
            )
            .await;
    }
    let _ = store.clear_turn_lease(&session.id).await;
    let _ = store
        .set_session_exit(&session.id, "turn_panic", Some(&error))
        .await;
    let _ = store.set_active_turn(&session.id, None).await;
    session.finish_turn_state(turn_id);
    let _ = session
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
        .await;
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
