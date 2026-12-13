//! Loopback-only management API. Every write requires a token; browser requests
//! additionally require a same-origin Origin header (CSRF defence).

use crate::app::App;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use bridge_adapters::discovery::ServiceType;
use bridge_core::CancelOutcome;
use futures::stream::unfold;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const STYLE_CSS: &str = include_str!("../../../web/style.css");
const APP_JS: &str = include_str!("../../../web/app.js");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HotspotBody {
    interface: String,
    #[serde(default)]
    allow_disruptive: bool,
}

#[derive(Debug, Deserialize)]
struct ConsentBody {
    accept: bool,
}

#[derive(Debug, Deserialize)]
struct ShareBody {
    path: String,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    source_ids: Vec<String>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct ObexSendBody {
    source_id: String,
    address: String,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct QuickShareSendBody {
    endpoint: String,
    expected_key: bridge_core::EndpointKey,
    source_ids: Vec<String>,
}

#[test]
fn quickshare_send_requires_selected_endpoint() {
    for body in [
        serde_json::json!({"endpoint":"peer","source_ids":["file"]}),
        serde_json::json!({"endpoint":"peer","source_ids":["file"],"expected_key":null}),
    ] {
        assert!(serde_json::from_value::<QuickShareSendBody>(body).is_err());
    }
}

#[derive(Debug, Deserialize)]
struct ManualPeerBody {
    protocol: String,
    address: String,
    port: u16,
    /// Optional peer fingerprint used by LocalSend TLS pinning.
    fingerprint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StageQuery {
    name: String,
}

#[derive(Debug, Deserialize)]
struct SendBody {
    /// Filename relative to the controlled shared folder, or a staged source ID.
    file: String,
    #[serde(default)]
    source_id: Option<String>,
    endpoint: bridge_core::EndpointKey,
}

#[derive(Debug, Deserialize)]
struct BatchSendBody {
    items: Vec<SendItem>,
    endpoint: bridge_core::EndpointKey,
}

#[derive(Debug, Deserialize)]
struct SendItem {
    file: String,
    #[serde(default)]
    source_id: Option<String>,
}

pub fn router(app: App) -> Router {
    let api = Router::new()
        .route("/api/ready", get(|| async { StatusCode::OK }))
        .route("/api/status", get(status))
        .route("/api/link/capabilities", get(link_capabilities))
        .route("/api/peers", get(peers))
        .route("/api/peers/manual", post(manual_peer))
        .route("/api/stage", post(stage_file))
        .route("/api/sources", get(list_sources))
        .route("/api/sources/{id}", delete(remove_source))
        .route("/api/send/batch", post(send_batch))
        .route("/api/jobs", get(jobs))
        .route("/api/transfers", get(all_transfers))
        .route("/api/transfer/{id}", get(transfer_status))
        .route("/api/transfer/{id}/cancel", post(transfer_cancel))
        .route("/api/consents", get(pending_consents))
        .route("/api/settings", get(get_settings).post(set_settings))
        .route("/api/events", get(events))
        .route("/api/scan", get(scan))
        .route("/api/consent/{id}", post(consent))
        .route("/api/cancel/{id}", post(cancel))
        .route("/api/share", post(share))
        .route("/api/system-share", post(system_share))
        .route("/api/obex/send", post(obex_send))
        .route("/api/quickshare/status", get(quickshare_status))
        .route("/api/quickshare/start", post(quickshare_start))
        .route("/api/quickshare/stop", post(quickshare_stop))
        .route("/api/quickshare/send", post(quickshare_send))
        .route("/api/send", post(send_file))
        .route("/api/guest/invite", post(guest_invite))
        .route("/api/guest/hotspot", get(guest_hotspot_status).post(guest_hotspot_start))
        .route("/api/guest/hotspot/interfaces", get(guest_hotspot_interfaces))
        .route("/api/guest/stop", post(guest_stop))
        .route("/api/sources/pick", post(pick_sources))
        .route("/api/shutdown", post(shutdown))
        .layer(from_fn_with_state(app.clone(), security));

    Router::new()
        .route("/", get(|| async { html(INDEX_HTML) }))
        .route("/style.css", get(|| async { css(STYLE_CSS) }))
        .route("/app.js", get(|| async { js(APP_JS) }))
        .merge(api)
        .with_state(app)
}

fn html(body: &'static str) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response()
}

fn css(body: &'static str) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        body,
    )
        .into_response()
}

fn js(body: &'static str) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

fn token_of<'a>(headers: &'a HeaderMap, query_token: Option<&'a str>) -> Option<&'a str> {
    query_token.or_else(|| {
        headers
            .get("x-dropbridge-token")
            .and_then(|v| v.to_str().ok())
    })
}

async fn security(
    State(app): State<App>,
    headers: HeaderMap,
    request: Request<Body>,
    next: Next,
) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host_name = host.split(':').next().unwrap_or(host);
    if !matches!(host_name, "127.0.0.1" | "localhost" | "::1") {
        return (StatusCode::FORBIDDEN, "host not allowed").into_response();
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let allowed = [
            format!("http://{host}"),
            "http://localhost".to_string(),
            "http://127.0.0.1".to_string(),
        ];
        if !allowed
            .iter()
            .any(|a| origin == a || origin.starts_with(&format!("{a}:")))
        {
            return (StatusCode::FORBIDDEN, "cross-origin rejected").into_response();
        }
    }
    // SSE cannot set custom headers from a browser, so only that route accepts ?token=.
    let query_token = if request.uri().path() == "/api/events" {
        request
            .uri()
            .query()
            .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("token=")))
    } else {
        None
    };
    match token_of(&headers, query_token) {
        Some(token) if token == app.config.token => next.run(request).await,
        _ => (StatusCode::UNAUTHORIZED, "token required").into_response(),
    }
}

async fn status(State(app): State<App>) -> Json<Value> {
    Json(app.status_with_link_capabilities(bridge_platform::link::summary()))
}

async fn link_capabilities() -> Json<Value> {
    Json(json!(bridge_platform::link::probe()))
}

async fn peers(State(app): State<App>) -> Json<Value> {
    app.expire_discovery_peers();
    let peers: Vec<Value> = app
        .registry
        .peers()
        .into_iter()
        .map(|p| {
            json!({
                "key": p.observation.key,
                "displayName": p.display_name,
                "status": p.capability.status,
                "source": p.observation.source,
                "expiresAt": p.observation.expires_at,
                "evidence": p.observation.evidence,
                "direction": p.capability.direction,
                "auth": p.capability.auth,
                "transport": p.capability.transport,
                "contentKinds": p.capability.content_kinds,
                "rssiHint": p.observation.rssi_hint,
            })
        })
        .collect();
    Json(json!({ "peers": peers }))
}

async fn pending_consents(State(app): State<App>) -> Json<Value> {
    Json(app.consents())
}

async fn get_settings(State(app): State<App>) -> Json<Value> {
    Json(json!(app.settings()))
}

async fn set_settings(State(app): State<App>, axum::Json(value): axum::Json<Value>) -> Response {
    match serde_json::from_value::<crate::app::Settings>(value) {
        Ok(settings) => match app.update_settings(settings) {
            Ok(saved) => Json(json!(saved)).into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn jobs(State(app): State<App>) -> Json<Value> {
    Json(json!({ "jobs": app.sessions.all() }))
}

async fn events(
    State(app): State<App>,
) -> Sse<impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>>
{
    // The token in ?token= is validated by the security middleware.
    let receiver = app.events.subscribe();
    let stream = unfold(receiver, |mut rx| async move {
        let event = match rx.recv().await {
            Ok(value) => axum::response::sse::Event::default().data(value.to_string()),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) =>
                axum::response::sse::Event::default().data(r#"{"kind":"resync"}"#),
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
        };
        Some((Ok(event), rx))
    });
    use futures::StreamExt;
    Sse::new(stream.take_until(app.shutdown.cancelled_owned())).keep_alive(axum::response::sse::KeepAlive::default())
}

async fn shutdown(State(app): State<App>) -> Response {
    if cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")) {
        match app.shutdown_after_guest().await {
            Ok(()) => Json(json!({ "stopping": true })).into_response(),
            Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
        }
    } else {
        StatusCode::NOT_IMPLEMENTED.into_response()
    }
}

async fn scan(State(app): State<App>) -> Json<Value> {
    let services: Vec<ServiceType> = ServiceType::known_types();
    app.emit("scan_started", json!({ "services": services.len() }));

    // Re-announce through the running LocalSend multicast provider. This is a
    // real, bounded network action; it never scans arbitrary addresses.
    let discovery = app.discovery.lock().unwrap().clone();
    let announced = if let Some(discovery) = &discovery {
        discovery.announce().await
    } else {
        false
    };

    let before = app.registry.len();
    app.emit(
        "scan_finished",
        json!({ "announced": announced, "peersBefore": before }),
    );
    Json(json!({
        "knownServices": services,
        "announced": announced,
        "peers": before,
        "note": "SEEN is not READY; mDNS/multicast providers run continuously. Only known services are used."
    }))
}

async fn consent(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(body): Json<ConsentBody>,
) -> Response {
    let requested = if body.accept { "accepted" } else { "rejected" };
    match app.resolve_consent(&id, requested).await {
        Ok(Some(row)) if row.decision == requested => Json(json!({ "ok": true })).into_response(),
        Ok(Some(row)) => (StatusCode::CONFLICT, row.decision).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "unknown or already decided session").into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("同意紀錄寫入失敗：{error}")).into_response(),
    }
}

async fn all_transfers(State(app): State<App>) -> Json<Value> {
    Json(app.all_transfer_status())
}

async fn transfer_status(State(app): State<App>, Path(id): Path<String>) -> Response {
    match uuid::Uuid::parse_str(&id) {
        Ok(uuid) => app
            .transfer_status(uuid)
            .map(Json)
            .map(IntoResponse::into_response)
            .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response()),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn transfer_cancel(State(app): State<App>, Path(id): Path<String>) -> Response {
    match uuid::Uuid::parse_str(&id) {
        Ok(uuid) => Json(json!({ "cancelled": app.cancel_transfer(uuid) })).into_response(),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn cancel(State(app): State<App>, Path(id): Path<String>) -> Response {
    let Ok(uuid) = uuid::Uuid::parse_str(&id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if app.transfer_status(uuid).is_some() {
        return Json(json!({ "id": id, "cancelled": app.cancel_transfer(uuid) })).into_response();
    }
    match app.sessions.cancel(uuid) {
        CancelOutcome::Cancelled | CancelOutcome::AlreadyCancelled => {
            Json(json!({ "id": id, "cancelled": true })).into_response()
        }
        CancelOutcome::NotFound => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn share(State(app): State<App>, Json(body): Json<ShareBody>) -> Response {
    let result = if let Some(id) = body.source_id {
        app.share_source(&id).await
    } else {
        app.share_file(&PathBuf::from(body.path)).await
    };
    match result {
        Ok(value) => Json(with_qr(value)).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            error.to_string(),
        )
            .into_response(),
    }
}

async fn manual_peer(
    State(app): State<App>,
    axum::Json(body): axum::Json<ManualPeerBody>,
) -> Response {
    let protocol = match body.protocol.as_str() {
        "LocalSend" => bridge_core::Protocol::LocalSend,
        other => {
            return (
                StatusCode::NOT_IMPLEMENTED,
                format!("{other}: no connected native adapter"),
            )
                .into_response()
        }
    };
    match app
        .register_manual_peer(
            protocol,
            body.address.clone(),
            body.port,
            body.fingerprint.clone(),
        )
        .await
    {
        Ok(key) => Json(json!({ "key": key })).into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
    }
}

async fn stage_file(
    Query(query): Query<StageQuery>,
    State(app): State<App>,
    request: axum::extract::Request,
) -> Response {
    let declared_size = request
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let (parts, body) = request.into_parts();
    let _ = parts;
    match app.stage_file(&query.name, declared_size, body).await {
        Ok(source) => Json(source).into_response(),
        Err(bridge_core::BridgeError::InvalidFilename) => StatusCode::BAD_REQUEST.into_response(),
        Err(bridge_core::BridgeError::QuotaExceeded) => {
            StatusCode::PAYLOAD_TOO_LARGE.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn list_sources(State(app): State<App>) -> Json<Value> {
    Json(json!({ "sources": app.sources.all() }))
}

async fn remove_source(State(app): State<App>, Path(id): Path<String>) -> Json<Value> {
    Json(json!({ "removed": app.sources.release(&id) }))
}

async fn send_batch(
    State(app): State<App>,
    axum::Json(body): axum::Json<BatchSendBody>,
) -> Response {
    if body.items.is_empty() || body.items.len() > 64 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut out = Vec::new();
    for item in body.items {
        if item.file.contains('/') || item.file.contains('\\') || item.file.contains("..") {
            return StatusCode::BAD_REQUEST.into_response();
        }
        match app.prepare_send(&item.file, &body.endpoint, item.source_id.clone()) {
            Ok(value) => out.push(value),
            Err(error) => return (StatusCode::CONFLICT, error.to_string()).into_response(),
        }
    }
    Json(json!({ "jobs": out })).into_response()
}

#[derive(Deserialize)]
struct PickQuery { #[serde(default)] folder: bool }

async fn pick_sources(State(_app): State<App>, Query(_query): Query<PickQuery>) -> Response {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    match _app.pick_sources(_query.folder).await {
        Ok(ids) => Json(json!({ "ids": ids })).into_response(),
        Err(error) => return (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    StatusCode::NOT_IMPLEMENTED.into_response()
}

async fn system_share(State(app): State<App>, axum::Json(body): axum::Json<ShareBody>) -> Response {
    let mut ids = body.source_ids;
    if ids.is_empty() { ids.extend(body.source_id); }
    let paths = if ids.is_empty() { vec![std::path::PathBuf::from(body.path)] } else { vec![] };
    match app.system_share(&paths, &ids).await {
        Ok(result) => Json(result).into_response(),
        Err(bridge_core::BridgeError::InvalidFilename) => StatusCode::BAD_REQUEST.into_response(),
        Err(bridge_core::BridgeError::NoRoute) => (StatusCode::SERVICE_UNAVAILABLE, "此裝置目前無法分享這些檔案").into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
    }
}

async fn obex_send(State(app): State<App>, axum::Json(body): axum::Json<ObexSendBody>) -> Response {
    #[cfg(feature = "obex-bluez")]
    {
        match app.obex_push(&body.source_id, &body.address).await {
            Ok(state) => Json(json!({ "result": state })).into_response(),
            Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
        }
    }
    #[cfg(not(feature = "obex-bluez"))]
    {
        let _ = (app, body);
        (
            StatusCode::NOT_IMPLEMENTED,
            "obex-bluez feature not enabled",
        )
            .into_response()
    }
}

async fn quickshare_status(State(app): State<App>) -> Response {
    #[cfg(feature = "quickshare")]
    {
        Json(app.quickshare_status()).into_response()
    }
    #[cfg(not(feature = "quickshare"))]
    {
        let _ = app;
        (
            StatusCode::NOT_IMPLEMENTED,
            "quickshare feature not enabled",
        )
            .into_response()
    }
}

async fn quickshare_start(State(app): State<App>) -> Response {
    #[cfg(feature = "quickshare")]
    {
        match app.start_quickshare().await {
            Ok(()) => Json(json!({ "started": true })).into_response(),
            Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
        }
    }
    #[cfg(not(feature = "quickshare"))]
    {
        let _ = app;
        (
            StatusCode::NOT_IMPLEMENTED,
            "quickshare feature not enabled",
        )
            .into_response()
    }
}

async fn quickshare_stop(State(app): State<App>) -> Response {
    #[cfg(feature = "quickshare")]
    {
        match app.stop_quickshare().await {
            Ok(()) => Json(json!({ "stopped": true })).into_response(),
            Err(error) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "stopped": false, "error": error.to_string() })),
            )
                .into_response(),
        }
    }
    #[cfg(not(feature = "quickshare"))]
    {
        let _ = app;
        (
            StatusCode::NOT_IMPLEMENTED,
            "quickshare feature not enabled",
        )
            .into_response()
    }
}

async fn quickshare_send(
    State(app): State<App>,
    axum::Json(body): axum::Json<QuickShareSendBody>,
) -> Response {
    #[cfg(feature = "quickshare")]
    {
        match app.quickshare_send(&body.endpoint, &body.expected_key, body.source_ids).await {
            Ok(value) => Json(value).into_response(),
            Err(bridge_core::BridgeError::NoRoute) => StatusCode::CONFLICT.into_response(),
            Err(bridge_core::BridgeError::InvalidFilename) => {
                StatusCode::BAD_REQUEST.into_response()
            }
            Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
        }
    }
    #[cfg(not(feature = "quickshare"))]
    {
        let _ = (app, body);
        (
            StatusCode::NOT_IMPLEMENTED,
            "quickshare feature not enabled",
        )
            .into_response()
    }
}

async fn send_file(State(app): State<App>, axum::Json(body): axum::Json<SendBody>) -> Response {
    if body.file.contains('/') || body.file.contains('\\') || body.file.contains("..") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let file = match &body.source_id {
        Some(id) => match app.sources.get(id) {
            Ok(source) => source.name,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        },
        None => body.file.clone(),
    };
    match app.prepare_send(&file, &body.endpoint, body.source_id.clone()) {
        Ok(value) => axum::Json(value).into_response(),
        Err(bridge_core::BridgeError::InvalidFilename) => StatusCode::BAD_REQUEST.into_response(),
        Err(bridge_core::BridgeError::NoRoute) => StatusCode::CONFLICT.into_response(),
        Err(bridge_core::BridgeError::Protocol(reason)) => {
            (StatusCode::NOT_IMPLEMENTED, reason).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn with_qr(mut value: Value) -> Value {
    if let Some(url) = value.get("url").and_then(|v| v.as_str()) {
        if let Ok(code) = qrcode::QrCode::new(url) {
            let svg = code
                .render::<qrcode::render::svg::Color>()
                .min_dimensions(240, 240)
                .build();
            value["qrSvg"] = Value::String(svg);
        }
    }
    value
}

async fn guest_invite(State(app): State<App>) -> Response {
    match app.guest_invite().await {
        Ok(value) => Json(with_qr(value)).into_response(),
        Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    }
}

fn hotspot_reply(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(with_qr(value))).into_response()
}

async fn guest_hotspot_status(State(app): State<App>) -> Response {
    hotspot_reply(app.hotspot_status())
}

async fn guest_hotspot_interfaces() -> Response {
    if !cfg!(target_os = "linux") {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    }
    let result = tokio::task::spawn_blocking(bridge_platform::hotspot::wifi_interfaces).await;
    match result {
        Ok(Ok(interfaces)) => Json(json!({ "interfaces": interfaces })).into_response(),
        Ok(Err(error)) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

async fn guest_hotspot_start(State(app): State<App>, Json(body): Json<HotspotBody>) -> Response {
    if !body.allow_disruptive {
        return (StatusCode::BAD_REQUEST, "請先確認允許熱點暫時切換網路").into_response();
    }
    if !cfg!(target_os = "linux") {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    }
    match app.start_guest_hotspot(body.interface, body.allow_disruptive).await {
        Ok(value) => hotspot_reply(value),
        Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    }
}

async fn guest_stop(State(app): State<App>) -> Response {
    match app.stop_guest().await {
        Ok(stopped) => Json(json!({ "stopped": stopped })).into_response(),
        Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppConfig;
    use tower::ServiceExt;

    async fn request(app: &App, method: &str, uri: &str, token: bool) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        builder = builder.header(header::HOST, "127.0.0.1");
        if token {
            builder = builder.header("x-dropbridge-token", app.config.token.as_str());
        }
        router(app.clone())
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn hotspot_management_requires_token_and_explicit_consent() {
        let app = app();
        assert_eq!(
            request(&app, "GET", "/api/guest/hotspot", false).await.status(),
            StatusCode::UNAUTHORIZED,
        );
        let status = request(&app, "GET", "/api/guest/hotspot", true).await;
        assert_eq!(status.status(), StatusCode::OK);
        assert_eq!(status.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = axum::body::to_bytes(status.into_body(), 4096).await.unwrap();
        let status: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status["state"], "idle");
        assert!(status["password"].is_null());
        let req = Request::post("/api/guest/hotspot")
            .header(header::HOST, "127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-dropbridge-token", &app.config.token)
            .body(Body::from(r#"{"interface":"wlan0","allowDisruptive":false}"#))
            .unwrap();
        let response = router(app.clone()).oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    fn app() -> App {
        App::new(AppConfig::default())
    }

    #[tokio::test]
    async fn quickshare_status_reports_compile_time_readiness() {
        let app = app();
        let response = request(&app, "GET", "/api/quickshare/status", true).await;
        #[cfg(feature = "quickshare")]
        {
            assert_eq!(response.status(), StatusCode::OK);
        }
        #[cfg(not(feature = "quickshare"))]
        {
            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        }
    }

    #[tokio::test]
    async fn missing_token_is_rejected() {
        let app = app();
        let response = request(&app, "GET", "/api/status", false).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn cross_origin_is_rejected() {
        let app = app();
        let response = router(app.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header(header::HOST, "127.0.0.1")
                    .header("x-dropbridge-token", app.config.token.as_str())
                    .header(header::ORIGIN, "https://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn valid_token_returns_status() {
        let app = app();
        let summary = json!(bridge_platform::link::summary());
        for _ in 0..3 {
            let response = request(&app, "GET", "/api/status", true).await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["product"], "DropBridge");
            assert_eq!(value["linkCapabilities"], summary);
        }
        let response = request(&app, "GET", "/api/link/capabilities", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let mut diagnostics: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(diagnostics["evidence"].is_array());
        diagnostics["evidence"] = summary["evidence"].clone();
        assert_eq!(diagnostics, summary);
    }

    #[tokio::test]
    async fn mdns_changes_reach_open_sse_and_peers_api() {
        use bridge_core::{Capability, DiscoverySource, EvidenceLevel, Observation, PeerState, Protocol};
        use futures::StreamExt;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        let app = app();
        let response = request(&app, "GET", "/api/events", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let notify = app.peer_updates("mdns_peers_changed");
        let key = bridge_core::EndpointKey {
            protocol: Protocol::AirDrop,
            service_instance: "Studio._airdrop._tcp.local.".into(),
            interface_id: "loopback".into(),
            address: "127.0.0.1".into(),
            port: 8777,
            epoch: 1,
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let mut capability = Capability::hint(DiscoverySource::Mdns);
        capability.status = PeerState::Resolved;
        app.registry.upsert(
            Observation {
                key: key.clone(),
                source: DiscoverySource::Mdns,
                observed_at: now,
                expires_at: now + 30,
                evidence: EvidenceLevel::Resolved,
                rssi_hint: None,
            },
            capability,
        );

        for expected in [1, 0] {
            if expected == 0 {
                assert!(app.registry.remove_mdns_instance(key.protocol, &key.service_instance, key.epoch));
            }
            notify();
            let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await.unwrap().unwrap().unwrap();
            let data = std::str::from_utf8(&frame).unwrap().trim();
            let event: Value = serde_json::from_str(data.strip_prefix("data: ").unwrap()).unwrap();
            assert_eq!(event["kind"], "mdns_peers_changed");
            let response = request(&app, "GET", "/api/peers", true).await;
            let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
            let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
            let peers = snapshot["peers"].as_array().unwrap();
            assert_eq!(peers.len(), expected);
            if let Some(peer) = peers.first() {
                assert_eq!(peer["status"], "Resolved");
            }
        }
        app.shutdown.cancel();
        assert!(tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn localsend_registration_notifies_open_sse_only_for_changed_peers() {
        check_localsend_registration_sse("127.0.0.1", "lan").await;
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires an explicit macOS loopback IPv6 scope ID"]
    async fn macos_link_local_registration_preserves_scope_in_sse() {
        let scope: u32 = std::env::var("DROPBRIDGE_QA_LO0_SCOPE")
            .expect("set DROPBRIDGE_QA_LO0_SCOPE to the loopback interface index")
            .parse()
            .unwrap();
        assert_ne!(scope, 0);
        check_localsend_registration_sse(&format!("fe80::1%{scope}"), &format!("if{scope}")).await;
    }

    async fn check_localsend_registration_sse(address: &str, interface: &str) {
        use bridge_adapters::localsend::{LocalIdentity, LocalSendReceiverConfig, LocalSendSender};
        use futures::StreamExt;
        use std::time::Duration;

        let directory = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: directory.path().join("received"),
            share_dir: directory.path().join("shared"),
            ..Default::default()
        });
        let response = request(&app, "GET", "/api/events", true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let (consent_tx, _consents) = tokio::sync::mpsc::channel(1);
        let mut receiver = app
            .start_inbound_receiver(LocalSendReceiverConfig {
                bind_port: 0,
                alias: "fixture-receiver".into(),
                spool_root: app.config.spool_dir.clone(),
                registry: app.registry.clone(),
                consent_tx,
                epoch: 1,
                identity: None,
                storage: None,
            })
            .await
            .unwrap();
        let peer = LocalIdentity::generate().unwrap();
        let listen = receiver.endpoint();
        for port in [43210, 43210, 43211] {
            LocalSendSender::new(peer.clone(), "fixture-sender".into(), port)
                .probe(
                    address,
                    listen.port,
                    "fixture-sender",
                    Some(listen.service_instance.clone()),
                    Duration::from_secs(3),
                )
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while app.registry.len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("TLS registrations must appear in the registry");
        receiver.stop().await;

        for _ in 0..2 {
            let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .expect("registered peer must notify the management stream")
                .unwrap()
                .unwrap();
            let data = std::str::from_utf8(&frame).unwrap().trim();
            let event: Value = serde_json::from_str(data.strip_prefix("data: ").unwrap()).unwrap();
            assert_eq!(event["kind"], "localsend_peers_changed");
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(150), stream.next())
                .await
                .is_err(),
            "duplicate register must refresh expiry without another event"
        );
        let response = request(&app, "GET", "/api/peers", true).await;
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        let mut ports = snapshot["peers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                assert_eq!(entry["displayName"], "fixture-sender");
                assert_eq!(entry["key"]["service_instance"], peer.fingerprint);
                assert_eq!(entry["key"]["address"], address);
                assert_eq!(entry["key"]["interface_id"], interface);
                assert_eq!(entry["status"], "Seen");
                entry["key"]["port"].as_u64().unwrap()
            })
            .collect::<Vec<_>>();
        ports.sort_unstable();
        assert_eq!(ports, [43210, 43211]);
    }

    #[tokio::test]
    async fn peers_api_omits_expired_observations_before_background_tick() {
        use bridge_core::{Capability, DiscoverySource, EndpointKey, EvidenceLevel, Observation, Protocol};

        let app = app();
        app.registry.upsert(
            Observation {
                key: EndpointKey {
                    protocol: Protocol::LocalSend,
                    service_instance: "expired-fixture".into(),
                    interface_id: "loopback".into(),
                    address: "127.0.0.1".into(),
                    port: 43210,
                    epoch: 1,
                },
                source: DiscoverySource::Multicast,
                observed_at: 0,
                expires_at: 1,
                evidence: EvidenceLevel::Resolved,
                rssi_hint: None,
            },
            Capability::hint(DiscoverySource::Multicast),
        );
        let response = request(&app, "GET", "/api/peers", true).await;
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(snapshot["peers"], json!([]), "expired endpoint was exposed by API");
        assert!(app.registry.is_empty());
    }

    #[tokio::test]
    async fn transfer_status_endpoints_are_available() {
        let app = app();
        let all = request(&app, "GET", "/api/transfers", true).await;
        assert_eq!(all.status(), StatusCode::OK);
        let unknown = request(
            &app,
            "GET",
            "/api/transfer/00000000-0000-0000-0000-000000000000",
            true,
        )
        .await;
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn consent_journal_error_reaches_http_and_events_without_authorizing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = AppConfig { share_dir: dir.path().join("share"),
            spool_dir: dir.path().join("receive"), ..Default::default() };
        let app = App::new(cfg.clone());
        std::fs::create_dir(cfg.spool_dir.join("consent-history.jsonl")).unwrap();
        let mut events = app.events.subscribe();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        app.spawn_consent_listener(rx);
        let (decision, result) = tokio::sync::oneshot::channel();
        tx.send(bridge_adapters::localsend::ConsentRequest { expires_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()+30, session_id: "io".into(),
            sender: "test".into(), files: vec!["cue".into()], total_bytes: 3, decision }).await.unwrap();
        assert_eq!(events.recv().await.unwrap()["kind"], "consent_requested");
        let reply = router(app.clone()).oneshot(Request::builder().method("POST")
            .uri("/api/consent/io").header(header::HOST, "127.0.0.1")
            .header("x-dropbridge-token", &app.config.token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"accept":true}"#)).unwrap()).await.unwrap();
        assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!result.await.unwrap());
        let event = events.recv().await.unwrap();
        assert_eq!(event["payload"]["decision"], "cancelled");
        assert!(event["payload"]["historyError"].is_string());
    }

    #[tokio::test]
    async fn unknown_consent_is_not_accepted() {
        let app = app();
        let response = router(app.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/consent/nope")
                    .header(header::HOST, "127.0.0.1")
                    .header("x-dropbridge-token", app.config.token.as_str())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"accept":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn share_outside_directory_is_rejected() {
        let app = app();
        let response = router(app.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/share")
                    .header(header::HOST, "127.0.0.1")
                    .header("x-dropbridge-token", app.config.token.as_str())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"path":"/etc/passwd"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn static_ui_is_served() {
        let app = app();
        let response = request(&app, "GET", "/", false).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
}
