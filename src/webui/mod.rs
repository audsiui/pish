mod auth;
mod gateway;
pub(crate) mod hub;
mod manage;
pub(crate) mod ops;
pub(crate) mod protocol;
mod skills;
#[cfg(test)]
mod tests;
pub(crate) mod view;

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::body::{Body, to_bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::json;

use crate::daemon::AppState;
use crate::webui::auth::{AuthState, SESSION_COOKIE, SESSION_TTL_SECONDS};

pub(crate) use gateway::spawn_turn_bridge;
pub use hub::WebuiHub;

#[derive(RustEmbed)]
#[folder = "webui/dist/"]
#[allow_missing = true]
struct Assets;

#[derive(Clone)]
struct ServerState {
    app: Arc<AppState>,
    auth: Arc<AuthState>,
}

#[derive(Deserialize)]
struct WsQuery {
    ticket: Option<String>,
}

#[derive(Deserialize)]
struct LoginRequest {
    token: String,
}

pub async fn serve(state: Arc<AppState>) -> Result<()> {
    let webui = &state.config.webui;
    let token = auth::resolve_token(&state.paths, &state.config)?;
    let auth = Arc::new(AuthState::persistent(token, state.paths.webui_sessions()));
    let host = webui.bind_host().to_string();
    let port = webui.port;
    let loopback_bind = webui.is_loopback_bind();
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .with_context(|| format!("绑定 WebUI 监听地址失败: {host}:{port}"))?;
    let addr = listener.local_addr()?;
    log::info!("WebUI 监听 http://{addr}");
    if !loopback_bind {
        log::warn!("WebUI 正在监听非回环地址 {addr}，请确认网络可信并保护好登录 token");
    }
    println!("pish webui listening on http://{addr}");
    let server = ServerState {
        app: state.clone(),
        auth,
    };
    let app = build_router(server);
    let shutdown = state.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown.shutdown.cancelled().await;
        })
        .await
        .context("WebUI 服务器异常退出")?;
    Ok(())
}

fn build_router(state: ServerState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/me", get(auth_me))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/ws-ticket", post(auth_ws_ticket))
        .route("/api/ws", any(ws_upgrade))
        .route(
            "/api/conversations/{id}/attachments",
            post(upload_attachment).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/conversations/{id}/attachments/{attachment_id}",
            get(download_attachment),
        )
        .route("/api/conversations/{id}/images/{sha}", get(download_image))
        .fallback(get(serve_static))
        .layer(middleware::from_fn(guard))
        .with_state(state)
}

async fn guard(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn health() -> Json<serde_json::Value> {
    Json(json!({ "ok": true }))
}

fn session_cookie(headers: &HeaderMap, auth: &AuthState) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookies.split(';') {
        let mut kv = part.trim().splitn(2, '=');
        if kv.next() == Some(SESSION_COOKIE) {
            let value = kv.next().unwrap_or("");
            if auth.verify_session(value) {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn request_is_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("https"))
}

fn set_cookie_header(session: &str, secure: bool) -> String {
    let mut cookie = format!(
        "{SESSION_COOKIE}={session}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_TTL_SECONDS}"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn clear_cookie_header(secure: bool) -> String {
    let mut cookie = format!("{SESSION_COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn with_set_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

async fn auth_me(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    match session_cookie(&headers, &state.auth) {
        Some(_) => Json(json!({ "authenticated": true, "authRequired": true })).into_response(),
        None => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "authenticated": false, "error": "unauthorized" })),
        )
            .into_response(),
    }
}

async fn auth_login(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> Response {
    if !state.auth.token_matches(&body.token) {
        log::warn!("WebUI 登录被拒绝: token 无效");
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_token", "message": "token 不正确" })),
        )
            .into_response();
    }
    let session = state.auth.create_session();
    log::info!(
        "WebUI 登录成功: 会话前缀={}",
        &session[..session.len().min(8)]
    );
    let cookie = set_cookie_header(&session, request_is_https(&headers));
    with_set_cookie(Json(json!({ "ok": true })).into_response(), &cookie)
}

async fn auth_logout(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if let Some(session) = session_cookie(&headers, &state.auth) {
        state.auth.remove_session(&session);
        log::info!("WebUI 已登出");
    }
    let cookie = clear_cookie_header(request_is_https(&headers));
    with_set_cookie(Json(json!({ "ok": true })).into_response(), &cookie)
}

async fn auth_ws_ticket(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    let Some(_session) = session_cookie(&headers, &state.auth) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    };
    let (ticket, ttl_seconds) = state.auth.mint_ticket();
    log::debug!("WebUI 已签发 WebSocket ticket: 有效期秒数={ttl_seconds}");
    Json(json!({ "ticket": ticket, "ttlSeconds": ttl_seconds })).into_response()
}

async fn ws_upgrade(
    State(state): State<ServerState>,
    Query(query): Query<WsQuery>,
    ws: axum::extract::WebSocketUpgrade,
) -> Response {
    let Some(ticket) = query.ticket.as_deref() else {
        log::warn!("WebUI WebSocket 升级被拒绝: 缺少 ticket");
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing_ticket" })),
        )
            .into_response();
    };
    if !state.auth.consume_ticket(ticket) {
        log::warn!("WebUI WebSocket 升级被拒绝: ticket 无效或已过期");
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_ticket" })),
        )
            .into_response();
    }
    log::debug!("WebUI WebSocket 升级已接受");
    let app = state.app.clone();
    ws.max_message_size(gateway::MAX_PAYLOAD_BYTES as usize)
        .max_frame_size(gateway::MAX_PAYLOAD_BYTES as usize)
        .on_upgrade(move |socket| gateway::handle_socket(socket, app))
        .into_response()
}

#[derive(Deserialize)]
struct UploadQuery {
    name: Option<String>,
}

async fn session_is_webui_surface(state: &ServerState, id: &str) -> bool {
    let store = state.app.sessions.store();
    if let Ok(Some((channel, _))) = store.session_surface(id).await
        && channel == "webui"
    {
        return true;
    }
    // WebUI-created subagent transcripts borrow their parent's surface for
    // downloads; Telegram children never pass this gate.
    store
        .subagent_parent_channel(id)
        .await
        .ok()
        .flatten()
        .as_deref()
        == Some("webui")
}

async fn session_is_webui_conversation(state: &ServerState, id: &str) -> bool {
    let store = state.app.sessions.store();
    matches!(
        store.session_surface(id).await,
        Ok(Some((channel, kind))) if channel == "webui" && kind != "cron"
    )
}

async fn upload_attachment(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if session_cookie(&headers, &state.auth).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    if !session_is_webui_conversation(&state, &id).await {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response();
    }
    let bytes = match to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(err) => {
            log::warn!("读取上传附件失败: {err}");
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_attachment",
                    "message": "读取上传内容失败"
                })),
            )
                .into_response();
        }
    };
    let name = query.name.unwrap_or_else(|| "attachment".to_string());
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let paths = state.app.paths.clone();
    let session_id = id.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::attachments::store_upload(&paths, &session_id, &name, mime.as_deref(), &bytes)
    })
    .await;
    match result {
        Ok(Ok(file)) => Json(view::attachment_info_from_file(&id, &file)).into_response(),
        Ok(Err(err)) => {
            log::warn!("上传附件失败: {err:#}");
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_attachment", "message": "附件无效或保存失败" })),
            )
                .into_response()
        }
        Err(err) => {
            log::warn!("上传附件任务失败: {err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "upload_failed", "message": "上传失败" })),
            )
                .into_response()
        }
    }
}

fn percent_encode_filename(name: &str) -> String {
    let mut out = String::new();
    for byte in name.as_bytes() {
        let ch = *byte;
        if ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'.' | b'_' | b'~') {
            out.push(ch as char);
        } else {
            out.push_str(&format!("%{ch:02X}"));
        }
    }
    out
}

fn content_disposition(disposition: &str, name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let ascii = if ascii.trim_matches('_').is_empty() {
        "file".to_string()
    } else {
        ascii
    };
    format!(
        "{disposition}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        percent_encode_filename(name)
    )
}

fn file_response(
    name: &str,
    mime: &str,
    data: Vec<u8>,
    kind: Option<crate::attachments::PreviewKind>,
) -> Response {
    let mut response = Response::new(Body::from(data));
    let content_type = match kind {
        // Text-like files are always served as plain text so the browser
        // displays them (including Markdown/JSON/code/HTML sources) instead of
        // downloading or executing them.
        Some(crate::attachments::PreviewKind::Text) => "text/plain; charset=utf-8".to_string(),
        _ if mime.is_empty() => "application/octet-stream".to_string(),
        _ => mime.to_string(),
    };
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    let disposition = if kind.is_some() {
        "inline"
    } else {
        "attachment"
    };
    if let Ok(value) = HeaderValue::from_str(&content_disposition(disposition, name)) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

enum ByteRange {
    Full,
    Partial { start: usize, end: usize },
    Unsatisfiable,
}

fn parse_byte_range(header: &str, len: usize) -> ByteRange {
    let spec = header.trim();
    let Some(rest) = spec.strip_prefix("bytes=") else {
        return ByteRange::Full;
    };
    if rest.contains(',') {
        return ByteRange::Full;
    }
    let Some((start, end)) = rest.split_once('-') else {
        return ByteRange::Full;
    };
    let start = start.trim();
    let end = end.trim();
    if start.is_empty() {
        let Ok(suffix) = end.parse::<usize>() else {
            return ByteRange::Full;
        };
        if suffix == 0 || len == 0 {
            return ByteRange::Unsatisfiable;
        }
        return ByteRange::Partial {
            start: len.saturating_sub(suffix),
            end: len - 1,
        };
    }
    let Ok(start) = start.parse::<usize>() else {
        return ByteRange::Full;
    };
    if start >= len {
        return ByteRange::Unsatisfiable;
    }
    let end = if end.is_empty() {
        len - 1
    } else {
        match end.parse::<usize>() {
            Ok(end) => end.min(len - 1),
            Err(_) => return ByteRange::Full,
        }
    };
    if end < start {
        return ByteRange::Unsatisfiable;
    }
    ByteRange::Partial { start, end }
}

async fn download_attachment(
    State(state): State<ServerState>,
    Path((id, attachment_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if session_cookie(&headers, &state.auth).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    if !session_is_webui_surface(&state, &id).await {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response();
    }
    let paths = state.app.paths.clone();
    let session_id = id.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::attachments::load_upload(&paths, &session_id, &attachment_id)
    })
    .await;
    match result {
        Ok(Ok((stored, data))) => {
            let kind = crate::attachments::preview_kind(&stored.name, &stored.mime);
            let mime = crate::attachments::resolved_mime(&stored.name, &stored.mime);
            let total = data.len();
            let byte_range = headers
                .get(header::RANGE)
                .and_then(|value| value.to_str().ok())
                .map(|value| parse_byte_range(value, total))
                .unwrap_or(ByteRange::Full);
            let mut response = match byte_range {
                ByteRange::Unsatisfiable => {
                    let mut response = Response::new(Body::empty());
                    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                    if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
                        response.headers_mut().insert(header::CONTENT_RANGE, value);
                    }
                    return response;
                }
                ByteRange::Partial { start, end } => {
                    let mut response =
                        file_response(&stored.name, &mime, data[start..=end].to_vec(), kind);
                    *response.status_mut() = StatusCode::PARTIAL_CONTENT;
                    if let Ok(value) =
                        HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
                    {
                        response.headers_mut().insert(header::CONTENT_RANGE, value);
                    }
                    if let Ok(value) = HeaderValue::from_str(&(end - start + 1).to_string()) {
                        response.headers_mut().insert(header::CONTENT_LENGTH, value);
                    }
                    response
                }
                ByteRange::Full => file_response(&stored.name, &mime, data, kind),
            };
            // Upload ids are generated once and never rewritten, so a URL
            // always addresses the same bytes; cache privately in the browser.
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            );
            response
        }
        Ok(Err(err)) => {
            log::warn!("下载附件失败: {err:#}");
            (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response()
        }
        Err(err) => {
            log::warn!("下载附件任务失败: {err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "download_failed", "message": "下载失败" })),
            )
                .into_response()
        }
    }
}

async fn download_image(
    State(state): State<ServerState>,
    Path((id, sha)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if session_cookie(&headers, &state.auth).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    if !session_is_webui_surface(&state, &id).await {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response();
    }
    let attachments = state.app.paths.attachments.clone();
    let session_id = id.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::attachments::load_image_by_id(&attachments, &session_id, &sha)
    })
    .await;
    match result {
        Ok(Ok(image)) => {
            let name = match image.mime.as_str() {
                "image/jpeg" => "image.jpg",
                "image/webp" => "image.webp",
                "image/gif" => "image.gif",
                _ => "image.png",
            };
            let mut response = file_response(
                name,
                &image.mime,
                image.data,
                Some(crate::attachments::PreviewKind::Image),
            );
            // Images are addressed by content hash, so a given URL never
            // changes bytes; browsers can reuse them across sessions.
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            );
            response
        }
        Ok(Err(err)) => {
            log::warn!("下载图片附件失败: {err:#}");
            (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response()
        }
        Err(err) => {
            log::warn!("下载图片附件任务失败: {err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "download_failed", "message": "下载失败" })),
            )
                .into_response()
        }
    }
}

async fn serve_static(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response();
    }
    let requested = if path.is_empty() { "index.html" } else { path };
    if let Some(file) = Assets::get(requested) {
        return asset_response(requested, file.data.into_owned());
    }
    if requested.starts_with("assets/") || requested.contains('.') {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    match Assets::get("index.html") {
        Some(file) => asset_response("index.html", file.data.into_owned()),
        None => (
            StatusCode::NOT_FOUND,
            "WebUI 前端尚未构建，请先运行 `cd webui && pnpm build`",
        )
            .into_response(),
    }
}

fn content_type(path: &str) -> &'static str {
    let extension = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "webmanifest" => "application/manifest+json",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn asset_response(path: &str, bytes: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(bytes));
    if let Ok(value) = HeaderValue::from_str(content_type(path)) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    if let Ok(value) = HeaderValue::from_str(cache) {
        response.headers_mut().insert(header::CACHE_CONTROL, value);
    }
    response
}
