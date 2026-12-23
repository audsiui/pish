use std::sync::Arc;

use anyhow::Result;

use crate::daemon::AppState;
use crate::prompt::build_system_prompt;
use crate::session::Session;

pub(crate) fn is_telegram_conversation(session: &Session) -> bool {
    let info = session.info();
    info.channel == "telegram" && !matches!(info.kind.as_str(), "cron" | "subagent")
}

pub(crate) async fn current_route_session(
    state: &AppState,
    route: &str,
) -> Result<Option<Arc<Session>>> {
    let Some(session_id) = state.sessions.store().get_route(route).await? else {
        return Ok(None);
    };
    let Ok(session) = state.sessions.get(&session_id).await else {
        return Ok(None);
    };
    Ok(is_telegram_conversation(&session).then_some(session))
}

pub(crate) async fn ensure_route_session(state: &AppState, route: &str) -> Result<Arc<Session>> {
    if let Some(session) = current_route_session(state, route).await? {
        return Ok(session);
    }
    let model = state.config.model.clone();
    let preset = crate::preset::load_active(&state.paths, &state.config);
    let prompt = build_system_prompt(
        &state.paths,
        &state.config,
        &state.config.workspace,
        &model,
        None,
        None,
    );
    state
        .sessions
        .get_or_create_route_filtered(route, &model, prompt, preset.as_ref(), |session| {
            is_telegram_conversation(session)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn_loop::test_support::{harness, spawn};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn route_replaces_cron_session_with_telegram_user_session() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let state = &harness.state;
        let cron = state
            .sessions
            .create_cron(
                "m",
                "system".to_string(),
                state.config.workspace.clone(),
                None,
                "cron: test",
                "telegram",
                "job-1",
                "run-1",
            )
            .await
            .unwrap();
        state
            .sessions
            .set_route("telegram:42", &cron.id)
            .await
            .unwrap();

        assert!(
            current_route_session(state, "telegram:42")
                .await
                .unwrap()
                .is_none(),
            "a cron session must not be treated as a Telegram conversation"
        );
        let session = ensure_route_session(state, "telegram:42").await.unwrap();
        assert_ne!(session.id, cron.id);
        let info = session.info();
        assert_eq!(info.channel, "telegram");
        assert_eq!(info.kind, "user");
        assert_eq!(
            state
                .sessions
                .store()
                .get_route("telegram:42")
                .await
                .unwrap()
                .as_deref(),
            Some(session.id.as_str())
        );
        let _ = std::fs::remove_dir_all(&harness.dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subagent_session_is_not_a_telegram_conversation() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let state = &harness.state;
        let child = state
            .sessions
            .create_with_kind_channel(
                "m",
                "system".to_string(),
                state.config.workspace.clone(),
                None,
                "subagent: child",
                "subagent",
                "telegram",
            )
            .await
            .unwrap();
        assert!(
            !is_telegram_conversation(&child),
            "a subagent inherits the telegram channel but is not resumable"
        );
        let route_session = ensure_route_session(state, "telegram:42").await.unwrap();
        assert_eq!(route_session.info().kind, "user");
        let _ = std::fs::remove_dir_all(&harness.dir);
    }
}
