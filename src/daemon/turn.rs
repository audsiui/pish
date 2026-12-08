use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_turn_once(
    state: Arc<AppState>,
    session: Arc<Session>,
    input: TurnInput,
    cancel: CancellationToken,
    events: TurnEvents,
    turn_id: String,
    admission_id: Option<String>,
) -> turn_loop::TurnOutcome {
    let scheduling = state.config.cron.allow_agent_scheduling;
    let excluded_tools: Vec<&'static str> = if scheduling {
        Vec::new()
    } else {
        vec!["cronjob_manage"]
    };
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
        options: TurnOptions {
            max_iterations: state.config.max_turn_iterations,
            excluded_tools,
        },
    };
    let result = AssertUnwindSafe(turn_loop::run_turn(ctx))
        .catch_unwind()
        .await;
    match result {
        Ok(outcome) => {
            log::debug!(
                "turn {turn_id} finished: status={:?} exit={:?} message={:?}",
                outcome.status,
                outcome.exit_reason,
                outcome.message_id
            );
            outcome
        }
        Err(_) => {
            log::error!("turn {turn_id} panicked");
            finish_turn_panic(&state, &session, &turn_id, admission_id.as_deref(), &events).await
        }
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
    }
}
