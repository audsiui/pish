use std::sync::Arc;

use anyhow::Result;

use crate::daemon::AppState;
use crate::prompt::build_system_prompt;
use crate::session::Session;

pub(crate) async fn current_route_session(
    state: &AppState,
    route: &str,
) -> Result<Option<Arc<Session>>> {
    let Some(session_id) = state.sessions.store().get_route(route).await? else {
        return Ok(None);
    };
    Ok(state.sessions.get(&session_id).await.ok())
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
        .get_or_create_route(route, &model, prompt, preset.as_ref())
        .await
}
