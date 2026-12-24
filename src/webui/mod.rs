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
use sha2::{Digest, Sha256};
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, Predicate};

use crate::daemon::AppState;
use crate::webui::auth::{AuthState, SESSION_COOKIE, SESSION_TTL_SECONDS};

pub(crate) use gateway::{publish_upsert, spawn_turn_bridge};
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
        .layer(compression_layer())
        .with_state(state)
}

/// Predicate selecting text-like responses that benefit from compression while
/// leaving binary attachments, range responses, SSE and protocol upgrades alone.
#[derive(Clone, Copy, Default)]
struct CompressibleResponses;

fn is_compressible_content_type(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    (essence.starts_with("text/") && essence != "text/event-stream")
        || matches!(
            essence.as_str(),
            "application/json"
                | "application/javascript"
                | "application/manifest+json"
                | "application/xml"
                | "image/svg+xml"
        )
        || essence.ends_with("+json")
        || essence.ends_with("+xml")
}

impl Predicate for CompressibleResponses {
    fn should_compress<B>(&self, response: &Response<B>) -> bool
    where
        B: axum::body::HttpBody,
    {
        if !DefaultPredicate::new().should_compress(response) {
            return false;
        }
        let status = response.status();
        if matches!(
            status,
            StatusCode::SWITCHING_PROTOCOLS
                | StatusCode::NO_CONTENT
                | StatusCode::NOT_MODIFIED
                | StatusCode::PARTIAL_CONTENT
        ) {
            return false;
        }
        let headers = response.headers();
        // Attachment downloads are binary payloads with byte-range and private
        // cache semantics; never wrap them, and never compress upgrades.
        if headers.contains_key(header::CONTENT_DISPOSITION)
            || headers.contains_key(header::CONTENT_RANGE)
            || headers.contains_key(header::UPGRADE)
            || headers
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("private"))
        {
            return false;
        }
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        is_compressible_content_type(content_type)
    }
}

fn compression_layer() -> CompressionLayer<CompressibleResponses> {
    CompressionLayer::new()
        .br(true)
        .gzip(true)
        .no_deflate()
        .no_zstd()
        .compress_when(CompressibleResponses)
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
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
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

fn json_error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": code, "message": message }))).into_response()
}

async fn auth_me(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    match session_cookie(&headers, &state.auth) {
        Some(_) => Json(json!({ "authenticated": true, "authRequired": true })).into_response(),
        None => (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "authenticated": false,
                "error": "unauthorized",
                "message": "未登录或登录已过期"
            })),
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
        return json_error(StatusCode::UNAUTHORIZED, "invalid_token", "token 不正确");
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
        return json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未登录或登录已过期",
        );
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
        return json_error(
            StatusCode::UNAUTHORIZED,
            "missing_ticket",
            "缺少 WebSocket ticket",
        );
    };
    if !state.auth.consume_ticket(ticket) {
        log::warn!("WebUI WebSocket 升级被拒绝: ticket 无效或已过期");
        return json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_ticket",
            "WebSocket ticket 无效或已过期",
        );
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
        Ok(Some((channel, kind))) if crate::channel::is_webui_conversation(&channel, &kind)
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
        return json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未登录或登录已过期",
        );
    }
    if !session_is_webui_conversation(&state, &id).await {
        return json_error(StatusCode::NOT_FOUND, "not_found", "会话不存在");
    }
    let bytes = match to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(err) => {
            log::warn!("读取上传附件失败: {err}");
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_attachment",
                "读取上传内容失败",
            );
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
            json_error(
                StatusCode::BAD_REQUEST,
                "invalid_attachment",
                "附件无效或保存失败",
            )
        }
        Err(err) => {
            log::warn!("上传附件任务失败: {err}");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "upload_failed",
                "上传失败",
            )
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
        return json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未登录或登录已过期",
        );
    }
    if !session_is_webui_surface(&state, &id).await {
        return json_error(StatusCode::NOT_FOUND, "not_found", "会话不存在");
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
                    let mut response = json_error(
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        "range_not_satisfiable",
                        "请求的范围无法满足",
                    );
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
            json_error(StatusCode::NOT_FOUND, "not_found", "附件不存在")
        }
        Err(err) => {
            log::warn!("下载附件任务失败: {err}");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "download_failed",
                "下载失败",
            )
        }
    }
}

async fn download_image(
    State(state): State<ServerState>,
    Path((id, sha)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if session_cookie(&headers, &state.auth).is_none() {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未登录或登录已过期",
        );
    }
    if !session_is_webui_surface(&state, &id).await {
        return json_error(StatusCode::NOT_FOUND, "not_found", "会话不存在");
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
            json_error(StatusCode::NOT_FOUND, "not_found", "图片不存在")
        }
        Err(err) => {
            log::warn!("下载图片附件任务失败: {err}");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "download_failed",
                "下载失败",
            )
        }
    }
}

async fn serve_static(headers: HeaderMap, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return json_error(StatusCode::NOT_FOUND, "not_found", "接口不存在");
    }
    let requested = if path.is_empty() { "index.html" } else { path };
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if let Some(file) = Assets::get(requested) {
        return asset_response(requested, file.data.into_owned(), if_none_match);
    }
    if requested.starts_with("assets/") || requested.contains('.') {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    match Assets::get("index.html") {
        Some(file) => asset_response("index.html", file.data.into_owned(), if_none_match),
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

fn content_etag(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("\"{hex}\"")
}

fn if_none_match_matches(header: &str, etag: &str) -> bool {
    header.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || candidate == etag || candidate.strip_prefix("W/") == Some(etag)
    })
}

fn asset_cache_control(path: &str) -> &'static str {
    if path.starts_with("assets/") || path.starts_with("pdfjs/") {
        // Vite content-hashes `assets/*`, and the pdfjs plugin embeds a
        // content-version prefix (`pdfjs/<build-hash>/...`), so both URLs are
        // immutable for the lifetime of that build.
        "public, max-age=31536000, immutable"
    } else {
        // index.html and root metadata must revalidate so a new build is
        // picked up immediately; ETag keeps that revalidation cheap.
        "no-cache"
    }
}

fn asset_response(path: &str, bytes: Vec<u8>, if_none_match: Option<&str>) -> Response {
    let etag = content_etag(&bytes);
    let not_modified = if_none_match.is_some_and(|value| if_none_match_matches(value, &etag));
    let mut response = if not_modified {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        response
    } else {
        let len = bytes.len();
        let mut response = Response::new(Body::from(bytes));
        if let Ok(value) = HeaderValue::from_str(content_type(path)) {
            response.headers_mut().insert(header::CONTENT_TYPE, value);
        }
        if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
            response.headers_mut().insert(header::CONTENT_LENGTH, value);
        }
        response
    };
    if let Ok(value) = HeaderValue::from_str(asset_cache_control(path)) {
        response.headers_mut().insert(header::CACHE_CONTROL, value);
    }
    if let Ok(value) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}

#[cfg(test)]
mod static_asset_tests {
    use std::io::Read;

    use axum::http::{Method, Request};
    use axum::routing::get;
    use flate2::read::GzDecoder;
    use tower::ServiceExt;

    use super::*;

    async fn body_text(response: Response) -> String {
        String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body")
                .to_vec(),
        )
        .expect("utf8")
    }

    fn compressible_router() -> Router {
        Router::new()
            .route(
                "/js",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                        "console.log('compress me');".repeat(32),
                    )
                }),
            )
            .route(
                "/json",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        serde_json::json!({ "items": ["x".repeat(256)] }).to_string(),
                    )
                }),
            )
            .route(
                "/png",
                get(|| async { ([(header::CONTENT_TYPE, "image/png")], vec![0u8; 4096]) }),
            )
            .route(
                "/attachment",
                get(|| async {
                    (
                        [
                            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                            (
                                header::CONTENT_DISPOSITION,
                                "attachment; filename=\"a.txt\"",
                            ),
                        ],
                        "attachment text ".repeat(64),
                    )
                }),
            )
            .route(
                "/sse",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: hello\n\n".repeat(32),
                    )
                }),
            )
            .route(
                "/precompressed",
                get(|| async {
                    (
                        [
                            (header::CONTENT_TYPE, "text/plain"),
                            (header::CONTENT_ENCODING, "gzip"),
                        ],
                        "already encoded ".repeat(32),
                    )
                }),
            )
            .route("/small", get(|| async { "ok" }))
            .layer(compression_layer())
    }

    #[tokio::test]
    async fn compression_negotiates_br_and_gzip_for_text_and_json() {
        let app = compressible_router();
        let gzip = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/js")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(gzip.status(), StatusCode::OK);
        assert_eq!(
            gzip.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("gzip")
        );
        let vary = gzip
            .headers()
            .get(header::VARY)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert!(
            vary.to_ascii_lowercase().contains("accept-encoding"),
            "compression must vary on accept-encoding, got {vary:?}"
        );
        let compressed = to_bytes(gzip.into_body(), usize::MAX).await.unwrap();
        let mut decoded = String::new();
        GzDecoder::new(&compressed[..])
            .read_to_string(&mut decoded)
            .unwrap();
        assert!(decoded.contains("compress me"));

        let br = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/json")
                    .header(header::ACCEPT_ENCODING, "br")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            br.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("br")
        );

        let identity = app
            .oneshot(
                Request::builder()
                    .uri("/js")
                    .header(header::ACCEPT_ENCODING, "identity")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            identity.headers().get(header::CONTENT_ENCODING).is_none(),
            "identity requests must not be compressed"
        );
    }

    #[tokio::test]
    async fn compression_skips_binary_attachments_sse_precompressed_and_small_bodies() {
        let app = compressible_router();
        for uri in ["/png", "/attachment", "/sse", "/small"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri(uri)
                        .header(header::ACCEPT_ENCODING, "gzip, br")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            assert!(
                response.headers().get(header::CONTENT_ENCODING).is_none(),
                "{uri} must not be compressed"
            );
        }
        let precompressed = app
            .oneshot(
                Request::builder()
                    .uri("/precompressed")
                    .header(header::ACCEPT_ENCODING, "gzip, br")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            precompressed
                .headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("gzip")
        );
        assert_eq!(
            body_text(precompressed).await,
            "already encoded ".repeat(32),
            "already-encoded bodies must be passed through untouched"
        );
    }

    #[tokio::test]
    async fn static_assets_are_etag_validated_and_immutable_only_when_versioned() {
        let js = asset_response("assets/index-abc.js", b"console.log(1);".to_vec(), None);
        assert_eq!(
            js.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(
            js.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(
            js.headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok()),
            Some("15")
        );
        let etag = js
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .unwrap()
            .to_string();
        assert!(etag.starts_with('"') && etag.ends_with('"') && etag.len() > 10);

        let pdf = asset_response(
            "pdfjs/build123/cmaps/UniJIS-UCS2-H.json",
            b"{}".to_vec(),
            None,
        );
        assert_eq!(
            pdf.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("public, max-age=31536000, immutable")
        );

        let index = asset_response("index.html", b"<html></html>".to_vec(), None);
        assert_eq!(
            index
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-cache")
        );
        assert_eq!(
            index
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/html; charset=utf-8")
        );

        let index_etag = index
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .unwrap()
            .to_string();
        for candidate in [
            index_etag.clone(),
            format!("W/{index_etag}"),
            "*".to_string(),
        ] {
            let revalidated =
                asset_response("index.html", b"<html></html>".to_vec(), Some(&candidate));
            assert_eq!(
                revalidated.status(),
                StatusCode::NOT_MODIFIED,
                "{candidate}"
            );
            assert_eq!(
                revalidated
                    .headers()
                    .get(header::ETAG)
                    .and_then(|value| value.to_str().ok()),
                Some(index_etag.as_str())
            );
            assert_eq!(
                revalidated
                    .headers()
                    .get(header::CACHE_CONTROL)
                    .and_then(|value| value.to_str().ok()),
                Some("no-cache")
            );
            assert_eq!(body_text(revalidated).await, "");
        }

        let changed = asset_response("index.html", b"<html>v2</html>".to_vec(), Some(&index_etag));
        assert_eq!(changed.status(), StatusCode::OK);
        assert_ne!(
            changed
                .headers()
                .get(header::ETAG)
                .and_then(|value| value.to_str().ok()),
            Some(index_etag.as_str())
        );
        let mismatch = asset_response("index.html", b"<html></html>".to_vec(), Some("\"other\""));
        assert_eq!(mismatch.status(), StatusCode::OK);
    }

    #[test]
    fn content_types_and_ranges_are_classified() {
        assert!(is_compressible_content_type("text/html; charset=utf-8"));
        assert!(is_compressible_content_type("application/json"));
        assert!(is_compressible_content_type("image/svg+xml"));
        assert!(is_compressible_content_type("application/manifest+json"));
        assert!(!is_compressible_content_type("image/png"));
        assert!(!is_compressible_content_type("application/wasm"));
        assert!(!is_compressible_content_type("font/woff2"));
        assert!(!is_compressible_content_type("text/event-stream"));
        assert!(matches!(
            parse_byte_range("bytes=0-3", 10),
            ByteRange::Partial { start: 0, end: 3 }
        ));
        assert!(matches!(
            parse_byte_range("bytes=-4", 10),
            ByteRange::Partial { start: 6, end: 9 }
        ));
        assert!(matches!(
            parse_byte_range("bytes=10-", 10),
            ByteRange::Unsatisfiable
        ));
        assert!(matches!(parse_byte_range("nonsense", 10), ByteRange::Full));
    }
}
