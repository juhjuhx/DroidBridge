//! LAN Guest adapter: an isolated, short-lived, token-scoped HTTP surface.
//! It never exposes management endpoints or arbitrary filesystem paths.

use axum::body::{Body, HttpBody};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, head, post};
use axum::Json;
use axum::Router;
use base64::Engine;
use bridge_core::storage::try_lock_file;
use bridge_core::{BridgeError, ReceiveOptions, Spool};
use futures::TryStreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{OpenOptions, TryLockError};
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{oneshot, Notify};
use tokio::time::Instant;
use tokio_util::io::{ReaderStream, StreamReader};

#[derive(Debug, Deserialize)]
struct UploadQuery {
    name: String,
}

struct GuestState {
    token: String,
    file: Option<PathBuf>,
    upload_dir: PathBuf,
    max_bytes: u64,
    expires_at: Instant,
    partial_ttl: Duration,
    uploads: std::sync::Mutex<HashMap<String, TusEntry>>,
    uploads_changed: Notify,
    allowed_hosts: Vec<String>,
    storage: Option<Arc<bridge_core::StorageGovernor>>,
    _source_lease: Option<GuestSourceLease>,
}

/// LAN IPv4 addresses that are safe to advertise. Loopback, link-local,
/// multicast, unspecified and APIPA addresses are excluded.
pub fn lan_addresses() -> Vec<std::net::IpAddr> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut out: Vec<_> = interfaces
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() => {
                let octets = ip.octets();
                if octets[0] == 0 || octets[0] >= 224 || (octets[0] == 169 && octets[1] == 254) {
                    None
                } else {
                    Some(std::net::IpAddr::V4(ip))
                }
            }
            _ => None,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// State for one tus upload. The hasher is bounded (SHA-256 state), never a
/// whole-file buffer; the bytes live only in the `.part` file.
struct TusUpload {
    cancel: tokio_util::sync::CancellationToken,
    name: String,
    length: u64,
    offset: u64,
    file: Option<tokio::fs::File>,
    hasher: Sha256,
}

/// Index entry kept outside the async mutex so expiry can be checked without
/// awaiting an in-flight PATCH.
struct TusEntry {
    _cancel_on_remove: tokio_util::sync::DropGuard,
    upload: Arc<tokio::sync::Mutex<TusUpload>>,
    part: PathBuf,
    expires_at: Instant,
    /// Shared storage budget reservation; released on completion/delete/expiry.
    _reservation: Option<bridge_core::Reservation>,
}

impl Drop for TusEntry {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.part) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, "could not remove Guest partial upload");
            }
        }
    }
}

const TUS_PART_DIR: &str = ".dropbridge-tus";

/// Remove only protocol-owned parts whose uploading process no longer owns the lock.
fn reclaim_tus_parts(root: &FsPath) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str()
            .and_then(|name| name.strip_suffix(".part")) else { continue };
        if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        let result = (|| -> std::io::Result<()> {
            if !entry.file_type()?.is_file() { return Ok(()) }
            let owner = OpenOptions::new().read(true).write(true).open(entry.path())?;
            match try_lock_file(&owner) {
                Ok(()) => std::fs::remove_file(entry.path()),
                Err(TryLockError::WouldBlock) => Ok(()),
                Err(TryLockError::Error(error)) => Err(error),
            }
        })();
        // A running server may have just completed and published the file.
        if let Err(error) = result {
            if error.kind() != std::io::ErrorKind::NotFound { return Err(error) }
        }
    }
    Ok(())
}

pub use bridge_core::source::SourceLease as GuestSourceLease;

pub struct GuestConfig {
    pub bind: SocketAddr,
    pub file: Option<PathBuf>,
    pub upload_dir: PathBuf,
    pub ttl: Duration,
    pub max_bytes: u64,
    /// Maximum lifetime of an unfinished tus upload.
    pub partial_ttl: Duration,
    /// LAN address used in the share URL and in Host/Origin checks. `None`
    /// auto-detects the first eligible LAN interface; loopback is used when
    /// no LAN interface exists.
    pub advertised_ip: Option<std::net::IpAddr>,
    /// Shared receive budget. `None` keeps legacy standalone behavior.
    pub storage: Option<Arc<bridge_core::StorageGovernor>>,
    pub source_lease: Option<GuestSourceLease>,
}

impl Default for GuestConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([0, 0, 0, 0], 0)),
            file: None,
            upload_dir: PathBuf::from("guest-uploads"),
            ttl: Duration::from_secs(600),
            max_bytes: 50 * 1024 * 1024 * 1024,
            partial_ttl: Duration::from_secs(300),
            advertised_ip: None,
            storage: None,
            source_lease: None,
        }
    }
}

pub struct GuestServer {
    pub token: String,
    pub port: u16,
    pub advertised_ip: std::net::IpAddr,
    stop_tx: Option<oneshot::Sender<()>>,
    worker: Option<tokio::task::JoinHandle<()>>,
    #[cfg(test)]
    test_state: std::sync::Weak<GuestState>,
}

impl GuestServer {
    /// Creates a >=128-bit random token and starts an ephemeral listener.
    pub async fn start(config: GuestConfig) -> Result<Self, BridgeError> {
        let bytes: [u8; 16] = rand::random();
        let token = hex::encode(bytes);
        let advertised_ip = config
            .advertised_ip
            .or_else(|| (!config.bind.ip().is_unspecified()).then_some(config.bind.ip()))
            .or_else(|| lan_addresses().into_iter().next())
            .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        let mut allowed_hosts = vec![
            advertised_ip.to_string(),
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        if config.bind.ip().is_unspecified() || config.bind.ip() == advertised_ip {
            allowed_hosts.extend(lan_addresses().into_iter().map(|ip| ip.to_string()));
        }
        allowed_hosts.sort();
        allowed_hosts.dedup();
        std::fs::create_dir_all(&config.upload_dir)?;
        if config.file.is_none() {
            let parts = config.upload_dir.join(TUS_PART_DIR);
            tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(&parts)?;
                if !std::fs::symlink_metadata(&parts)?.is_dir() {
                    return Err(std::io::Error::other("Guest staging path must be a directory"));
                }
                reclaim_tus_parts(&parts)
            }).await
                .map_err(|error| BridgeError::Protocol(error.to_string()))??;
        }
        let auto_shutdown = config.source_lease.is_some();
        let state = Arc::new(GuestState {
            token: token.clone(),
            file: config.file,
            upload_dir: config.upload_dir,
            max_bytes: config.max_bytes,
            expires_at: Instant::now() + config.ttl,
            partial_ttl: config.partial_ttl,
            uploads: std::sync::Mutex::new(HashMap::new()),
            uploads_changed: Notify::new(),
            allowed_hosts,
            storage: config.storage.clone(),
            _source_lease: config.source_lease,
        });

        let app = Router::new()
            .route("/guest/{token}", get(guest_page))
            .route("/guest/{token}/file", get(download));
        let app = if state.file.is_some() { app } else {
            app.route("/guest/{token}/upload", post(upload))
            .route(
                "/guest/{token}/uploads",
                post(tus_create).options(tus_options),
            )
            .route("/guest/{token}/uploads/batch", post(tus_batch_create))
            .route(
                "/guest/{token}/uploads/{id}",
                head(tus_head).patch(tus_patch).delete(tus_delete),
            )
        }.fallback(|| async { StatusCode::NOT_FOUND })
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind(config.bind).await?;
        let port = listener.local_addr()?.port();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let ttl = config.ttl;
        #[cfg(test)]
        let test_state = Arc::downgrade(&state);
        let worker = tokio::spawn(async move {
            use axum::serve::Listener;
            use hyper_util::{rt::{TokioExecutor, TokioIo}, server::conn::auto::Builder,
                service::TowerToHyperService};

            let mut listener = listener;
            let mut peers = tokio::task::JoinSet::new();
            if state.file.is_none() {
                peers.spawn(reclaim_expired_uploads(state.clone()));
            }
            let shutdown = async {
                if auto_shutdown {
                    tokio::select! { _ = stop_rx => {}, _ = tokio::time::sleep(ttl) => {} }
                } else { let _ = stop_rx.await; }
            };
            tokio::pin!(shutdown);
            loop {
                tokio::select! {
                    biased;
                    _ = &mut shutdown => break,
                    Some(result) = peers.join_next(), if !peers.is_empty() => {
                        if let Err(error) = result { tracing::warn!(%error, "Guest connection task failed"); }
                    }
                    (peer, _) = Listener::accept(&mut listener) => {
                        let service = TowerToHyperService::new(app.clone());
                        peers.spawn(async move {
                            if let Err(error) = Builder::new(TokioExecutor::new())
                                .serve_connection(TokioIo::new(peer), service).await {
                                tracing::debug!(%error, "Guest connection ended");
                            }
                        });
                    }
                }
            }
            drop(listener);
            peers.shutdown().await;
            state.uploads.lock().unwrap().clear();
        });

        Ok(Self {
            token,
            port,
            advertised_ip,
            stop_tx: Some(stop_tx),
            worker: Some(worker),
            #[cfg(test)]
            test_state,
        })
    }

    pub fn url(&self) -> String {
        self.url_for("file")
    }

    /// Guest landing page URL (GET): operational upload/download UI.
    pub fn landing_url(&self) -> String {
        let host = match self.advertised_ip {
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
            std::net::IpAddr::V4(ip) => ip.to_string(),
        };
        format!("http://{host}:{}/guest/{}", self.port, self.token)
    }

    /// URL for `file`, `upload` or `uploads` on the advertised LAN address.
    pub fn url_for(&self, kind: &str) -> String {
        let host = match self.advertised_ip {
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
            std::net::IpAddr::V4(ip) => ip.to_string(),
        };
        format!("http://{host}:{}/guest/{}/{}", self.port, self.token, kind)
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
    }

    pub async fn stop_and_wait(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            if let Err(error) = worker.await { tracing::error!(%error, "Guest host task failed"); }
        }
    }

    /// Invalidates the token immediately and stops the listener.
    pub fn invalidate(&mut self) {
        self.stop();
    }
}

impl Drop for GuestServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn host_of(headers: &HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn authorized(
    state: &GuestState,
    token: &str,
    host: &str,
    headers: &HeaderMap,
) -> Result<(), Box<Response>> {
    let host_only = host
        .trim_start_matches('[')
        .split([']', ':'])
        .next()
        .unwrap_or(host);
    if !state
        .allowed_hosts
        .iter()
        .any(|h| h == host_only || h == host)
    {
        return Err(Box::new(
            (StatusCode::FORBIDDEN, "host not allowed").into_response(),
        ));
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        // A browser Origin includes the dynamically assigned TCP port.
        // The Host has already been restricted to a local/advertised interface.
        if origin != format!("http://{host}") {
            return Err(Box::new(
                (StatusCode::FORBIDDEN, "origin not allowed").into_response(),
            ));
        }
    }
    if Instant::now() >= state.expires_at {
        return Err(Box::new(
            (StatusCode::GONE, "session expired").into_response(),
        ));
    }
    if token != state.token {
        return Err(Box::new(
            (StatusCode::NOT_FOUND, "not found").into_response(),
        ));
    }
    Ok(())
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn guest_page(
    Path(token): Path<String>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    let remaining = state
        .expires_at
        .saturating_duration_since(Instant::now())
        .as_secs();
    let (mode, name, size) = match &state.file {
        Some(path) => {
            let meta = tokio::fs::metadata(path).await.ok();
            (
                "download",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
                meta.map(|m| m.len()).unwrap_or(0),
            )
        }
        None => ("upload", "Upload invitation", 0),
    };
    let download = if state.file.is_some() {
        format!(r#"<a href="/guest/{token}/file">下載檔案</a>"#)
    } else { String::new() };
    let page = format!(
        r#"<!DOCTYPE html><html lang="zh-Hant"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>DropBridge Guest</title><style>
:root{{color-scheme:light dark;--bg:#f5f6f8;--panel:#fff;--text:#1b1b1f;--muted:#666;--line:#d6d9de;--accent:#1667d4}}
@media(prefers-color-scheme:dark){{:root{{--bg:#121317;--panel:#1e2026;--text:#e8eaed;--muted:#a8abb3;--line:#373a42;--accent:#8ab4f8}}}}
*{{box-sizing:border-box}}
body{{font:15px/1.5 system-ui,-apple-system,"Noto Sans TC",sans-serif;margin:0 auto;padding:1rem;max-width:42rem;background:var(--bg);color:var(--text)}}
.card{{background:var(--panel);border:1px solid var(--line);border-radius:14px;padding:1rem;margin:1rem 0}}
button,input{{font:inherit;padding:.55rem .8rem;border-radius:8px;border:1px solid var(--line);background:var(--panel);color:var(--text)}}
button{{background:var(--accent);color:#fff;border-color:transparent;cursor:pointer}}
.row{{display:flex;flex-wrap:wrap;gap:.5rem;align-items:center}}
.hint{{color:var(--muted);font-size:.9rem;word-break:break-word}}
progress{{width:100%}} a{{color:var(--accent);word-break:break-all}}
@media(max-width:420px){{body{{padding:.7rem}}.card{{padding:.8rem}}button,input{{width:100%}}}}
</style></head><body><h1>DropBridge Guest</h1>
<div class="card"><strong>{mode}</strong><div id="name">{name}</div>
<div class="hint">{size} bytes · 剩餘 {remaining} 秒 · 明文 LAN HTTP，僅供可信網路；不宣稱端到端加密</div>
<div class="row"><button id="copy">複製連結 / Copy link</button></div></div>
<div class="card" id="panel" data-mode="{mode}">{download}</div><pre id="result" class="hint"></pre>
<script>{guest_js}</script></body></html>"#,
        mode = html_escape(mode),
        name = html_escape(name),
        size = size,
        remaining = remaining,
        guest_js = include_str!("../../../web/guest.js"),
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        page,
    )
        .into_response()
}

async fn download(
    Path(token): Path<String>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    let Some(path) = &state.file else {
        return (StatusCode::NOT_FOUND, "no file").into_response();
    };
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return (StatusCode::NOT_FOUND, "file missing").into_response();
    };
    let total = meta.len();
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let etag = format!("\"{total:x}-{modified_secs:x}\"");
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        == Some(etag.as_str())
    {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    let modified_date =
        httpdate::fmt_http_date(SystemTime::UNIX_EPOCH + Duration::from_secs(modified_secs));
    let if_range_ok = headers
        .get(header::IF_RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|value| value == etag || value == modified_date)
        .unwrap_or(true);
    let range = if if_range_ok {
        headers.get(header::RANGE).and_then(|v| v.to_str().ok())
    } else {
        None // stale validator: ignore Range and send the current representation
    };
    let (start, end) = match parse_range(range, total) {
        Ok(range) => range,
        Err(()) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
            )
                .into_response();
        }
    };
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    use tokio::io::AsyncSeekExt;
    if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let length = if range.is_some() { end - start + 1 } else { total };
    let stream = ReaderStream::new(file.take(length));
    let mut response = Response::new(Body::from_stream(stream));
    response
        .headers_mut()
        .insert(header::ETAG, header::HeaderValue::from_str(&etag).unwrap());
    let display_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ascii_name: String = display_name
        .chars()
        .map(|c| {
            if c.is_ascii() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded_name: String = display_name
        .as_bytes()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect();
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        header::HeaderValue::from_str(&format!(
            "attachment; filename=\"{ascii_name}\"; filename*=UTF-8''{encoded_name}"
        ))
        .unwrap_or_else(|_| header::HeaderValue::from_static("attachment")),
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        header::ACCEPT_RANGES,
        header::HeaderValue::from_static("bytes"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        header::HeaderValue::from_str(&length.to_string()).unwrap(),
    );
    if range.is_some() {
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            header::HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")).unwrap(),
        );
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    response
}

fn parse_range(value: Option<&str>, total: u64) -> Result<(u64, u64), ()> {
    let Some(value) = value else {
        return Ok((0, total.saturating_sub(1)));
    };
    let spec = value.strip_prefix("bytes=").ok_or(())?;
    if spec.contains(',') {
        return Err(());
    }
    let mut parts = spec.splitn(2, '-');
    let from = parts.next().ok_or(())?;
    let to = parts.next().ok_or(())?;
    if from.is_empty() {
        let suffix: u64 = to.parse().map_err(|_| ())?;
        if suffix == 0 || total == 0 {
            return Err(());
        }
        return Ok((total.saturating_sub(suffix), total - 1));
    }
    let start: u64 = from.parse().map_err(|_| ())?;
    let end = if to.is_empty() {
        total.saturating_sub(1)
    } else {
        to.parse::<u64>().map_err(|_| ())?
    };
    if start > end || start >= total {
        return Err(());
    }
    Ok((start, end.min(total - 1)))
}

async fn upload(
    Path(token): Path<String>,
    Query(query): Query<UploadQuery>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    let spool = Spool::new(state.upload_dir.clone());
    // safe_target enforces basename-only, no traversal and no symlink.
    if spool.safe_target(&query.name).is_err() {
        return (StatusCode::BAD_REQUEST, "unsafe filename").into_response();
    }
    let limit = state.storage.as_ref().map_or(state.max_bytes, |storage| {
        state.max_bytes.min(storage.limits().max_file_bytes)
    });
    let length = body.size_hint().exact();
    if length.is_some_and(|size| size > limit) {
        return (StatusCode::PAYLOAD_TOO_LARGE, "quota exceeded").into_response();
    }
    // Unknown-length requests must reserve their entire allowed size before
    // streaming. Known-length requests charge their actual size.
    let _reservation = match &state.storage {
        Some(storage) if length != Some(0) => match storage.reserve(length.unwrap_or(limit)) {
            Ok(reservation) => Some(reservation),
            Err(error) => return (StatusCode::PAYLOAD_TOO_LARGE, error.to_string()).into_response(),
        },
        _ => None,
    };
    let mapped = body
        .into_data_stream()
        .map_err(|e| std::io::Error::other(e.to_string()));
    let mut reader = StreamReader::new(mapped);
    let options = ReceiveOptions {
        max_bytes: Some(length.unwrap_or(limit)),
        expected_size: length,
        ..Default::default()
    };
    match spool.receive(&query.name, &mut reader, options).await {
        Ok(received) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "size": received.size,
                "sha256": received.sha256,
                "name": received.path.file_name().and_then(|s| s.to_str()),
            })),
        )
            .into_response(),
        Err(BridgeError::QuotaExceeded) => {
            (StatusCode::PAYLOAD_TOO_LARGE, "quota exceeded").into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// --- tus resumable upload -------------------------------------------------
// Core protocol + creation/expiration/termination. No whole-file buffering:
// bytes are appended to a `.part` file and SHA-256 is updated incrementally.

const TUS_VERSION: &str = "1.0.0";

fn tus_headers(response: &mut Response) {
    response.headers_mut().insert(
        "tus-resumable",
        header::HeaderValue::from_static(TUS_VERSION),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
}

fn tus_response(status: StatusCode, body: impl IntoResponse) -> Response {
    let mut response = if status == StatusCode::NO_CONTENT {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (status, body).into_response()
    };
    tus_headers(&mut response);
    response
}

fn tus_version_ok(headers: &HeaderMap) -> bool {
    headers.get("tus-resumable").and_then(|v| v.to_str().ok()) == Some(TUS_VERSION)
}

fn tus_number(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
}

fn tus_expiry(state: &GuestState) -> Instant {
    std::cmp::min(state.expires_at, Instant::now() + state.partial_ttl)
}

fn tus_expires_date(expires: Instant) -> String {
    let secs = expires.saturating_duration_since(Instant::now()).as_secs();
    httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(secs))
}

async fn reclaim_expired_uploads(state: Arc<GuestState>) {
    loop {
        let (expired, next_deadline) = {
            let now = Instant::now();
            let mut uploads = state.uploads.lock().unwrap();
            let expired = uploads
                .extract_if(|_, entry| now >= entry.expires_at)
                .map(|(_, entry)| entry)
                .collect::<Vec<_>>();
            let next_deadline = uploads.values().map(|entry| entry.expires_at).min();
            (expired, next_deadline)
        };
        // Drop reservations and remove partial files outside the index lock.
        drop(expired);
        match next_deadline {
            Some(deadline) => tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {},
                _ = state.uploads_changed.notified() => {},
            },
            None => state.uploads_changed.notified().await,
        }
    }
}

fn tus_lookup(state: &GuestState, id: &str) -> Option<Arc<tokio::sync::Mutex<TusUpload>>> {
    let mut uploads = state.uploads.lock().unwrap();
    let expired = uploads
        .get(id)
        .map(|entry| Instant::now() >= entry.expires_at)
        .unwrap_or(false);
    if !expired {
        return uploads.get(id).map(|entry| entry.upload.clone());
    }
    let entry = uploads.remove(id);
    drop(uploads);
    drop(entry);
    None
}

async fn tus_options(
    Path(token): Path<String>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    tus_headers(&mut response);
    let h = response.headers_mut();
    h.insert("Tus-Version", header::HeaderValue::from_static("1.0.0"));
    h.insert(
        "Tus-Extension",
        header::HeaderValue::from_static("creation,expiration,termination"),
    );
    h.insert(
        "Tus-Max-Size",
        header::HeaderValue::from_str(&state.max_bytes.to_string()).unwrap(),
    );
    response
}

/// Creates one bounded tus upload entry. Returns its relative Location and expiry.
fn tus_new_upload(
    state: &GuestState,
    token: &str,
    length: u64,
    name: &str,
) -> Result<(String, Instant), StatusCode> {
    if length > state.max_bytes {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if Spool::new(state.upload_dir.clone())
        .safe_target(name)
        .is_err()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let reservation = match (&state.storage, length) {
        (Some(governor), n) if n > 0 => Some(
            governor
                .reserve(n)
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?,
        ),
        _ => None,
    };
    let parts = state.upload_dir.join(TUS_PART_DIR);
    let part = parts.join(format!("{id}.part"));
    // Take the lock before publishing the name that the orphan scanner visits.
    let temp = tempfile::NamedTempFile::new_in(&parts)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    try_lock_file(temp.as_file()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let part_owner = temp.persist_noclobber(&part)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let expires_at = tus_expiry(state);
    let location = format!("/guest/{token}/uploads/{id}");
    if length == 0 {
        if Spool::new(state.upload_dir.clone()).publish(&part, name).is_err() {
            let _ = std::fs::remove_file(&part);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        return Ok((location, expires_at));
    }
    let cancel = tokio_util::sync::CancellationToken::new();
    state.uploads.lock().unwrap().insert(
        id.clone(),
        TusEntry {
            _cancel_on_remove: cancel.clone().drop_guard(),
            upload: Arc::new(tokio::sync::Mutex::new(TusUpload {
                cancel,
                name: name.to_string(),
                length,
                offset: 0,
                file: Some(tokio::fs::File::from_std(part_owner)),
                hasher: Sha256::new(),
            })),
            part,
            expires_at,
            _reservation: reservation,
        },
    );
    state.uploads_changed.notify_one();
    Ok((location, expires_at))
}

#[derive(Debug, Deserialize)]
struct BatchItem {
    name: String,
    length: u64,
}

async fn tus_batch_create(
    Path(token): Path<String>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
    axum::Json(items): axum::Json<Vec<BatchItem>>,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    if !tus_version_ok(&headers) {
        let mut response = tus_response(StatusCode::PRECONDITION_FAILED, "unsupported tus version");
        response
            .headers_mut()
            .insert("Tus-Version", header::HeaderValue::from_static(TUS_VERSION));
        return response;
    }
    if items.is_empty() || items.len() > 64 {
        return tus_response(StatusCode::BAD_REQUEST, "batch must contain 1-64 files");
    }
    let mut created = Vec::with_capacity(items.len());
    for item in items {
        match tus_new_upload(&state, &token, item.length, &item.name) {
            Ok((location, expires_at)) => created.push(serde_json::json!({
                "location": location,
                "length": item.length,
                "expiresAt": tus_expires_date(expires_at),
            })),
            Err(status) => return tus_response(status, "batch item rejected"),
        }
    }
    let mut response = (StatusCode::CREATED, axum::Json(created)).into_response();
    tus_headers(&mut response);
    response
}

async fn tus_create(
    Path(token): Path<String>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    if !tus_version_ok(&headers) {
        let mut response = tus_response(StatusCode::PRECONDITION_FAILED, "unsupported tus version");
        response
            .headers_mut()
            .insert("Tus-Version", header::HeaderValue::from_static(TUS_VERSION));
        return response;
    }
    let Some(length) = tus_number(&headers, "Upload-Length") else {
        return tus_response(StatusCode::BAD_REQUEST, "Upload-Length required");
    };
    if length > state.max_bytes {
        return tus_response(StatusCode::PAYLOAD_TOO_LARGE, "quota exceeded");
    }
    let name = headers
        .get("Upload-Metadata")
        .and_then(|v| v.to_str().ok())
        .and_then(|value| {
            value.split(',').find_map(|pair| {
                let mut parts = pair.splitn(2, ' ');
                if parts.next() == Some("filename") {
                    parts.next()
                } else {
                    None
                }
            })
        })
        .and_then(|encoded| {
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()
        })
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|name| {
            Spool::new(state.upload_dir.clone())
                .safe_target(name)
                .is_ok()
        });
    let Some(name) = name else {
        return tus_response(StatusCode::BAD_REQUEST, "invalid Upload-Metadata filename");
    };

    let (location, expires_at) = match tus_new_upload(&state, &token, length, &name) {
        Ok(created) => created,
        Err(status) => return tus_response(status, "upload rejected"),
    };

    let mut response = (StatusCode::CREATED, [(header::LOCATION, location)]).into_response();
    tus_headers(&mut response);
    let h = response.headers_mut();
    h.insert("Upload-Offset", header::HeaderValue::from_static("0"));
    h.insert(
        "Upload-Length",
        header::HeaderValue::from_str(&length.to_string()).unwrap(),
    );
    h.insert(
        "Upload-Expires",
        header::HeaderValue::from_str(&tus_expires_date(expires_at)).unwrap(),
    );
    response
}

async fn tus_head(
    Path((token, id)): Path<(String, String)>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    if !tus_version_ok(&headers) {
        let mut response = tus_response(StatusCode::PRECONDITION_FAILED, "unsupported tus version");
        response
            .headers_mut()
            .insert("Tus-Version", header::HeaderValue::from_static(TUS_VERSION));
        return response;
    }
    let Some(upload) = tus_lookup(&state, &id) else {
        return tus_response(StatusCode::GONE, "upload expired or terminated");
    };
    let upload = upload.lock().await;
    let mut response = StatusCode::OK.into_response();
    tus_headers(&mut response);
    let h = response.headers_mut();
    h.insert(
        "Upload-Offset",
        header::HeaderValue::from_str(&upload.offset.to_string()).unwrap(),
    );
    h.insert(
        "Upload-Length",
        header::HeaderValue::from_str(&upload.length.to_string()).unwrap(),
    );
    let Some(expires) = state.uploads.lock().unwrap().get(&id).map(|entry| entry.expires_at) else {
        return tus_response(StatusCode::GONE, "upload expired or terminated");
    };
    h.insert(
        "Upload-Expires",
        header::HeaderValue::from_str(&tus_expires_date(expires)).unwrap(),
    );
    response
}

async fn tus_patch(
    Path((token, id)): Path<(String, String)>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    if !tus_version_ok(&headers) {
        let mut response = tus_response(StatusCode::PRECONDITION_FAILED, "unsupported tus version");
        response
            .headers_mut()
            .insert("Tus-Version", header::HeaderValue::from_static(TUS_VERSION));
        return response;
    }
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/offset+octet-stream")
    {
        return tus_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "wrong content type");
    }
    let Some(requested) = tus_number(&headers, "Upload-Offset") else {
        return tus_response(StatusCode::BAD_REQUEST, "Upload-Offset required");
    };
    let Some(shared) = tus_lookup(&state, &id) else {
        return tus_response(StatusCode::GONE, "upload expired or terminated");
    };
    let mut upload = shared.lock().await;
    if tus_lookup(&state, &id).is_none() {
        return tus_response(StatusCode::GONE, "upload expired or terminated");
    }
    if upload.offset != requested {
        return tus_response(StatusCode::CONFLICT, "offset mismatch");
    }

    let offset = upload.offset;
    let remaining = upload.length - offset;
    let cancel = upload.cancel.clone();
    // Stage the hash until the PATCH commits, and use the locked handle for I/O
    // because Windows disallows writes through a separate handle.
    let mut staged_hasher = upload.hasher.clone();
    let file = upload.file.as_mut().expect("indexed upload owns its staging file");
    let actual = match file.metadata().await {
        Ok(metadata) => metadata.len(),
        Err(error) => return tus_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    if actual < offset {
        return tus_response(StatusCode::INTERNAL_SERVER_ERROR, "part file shorter than committed offset");
    }
    if actual > offset {
        if let Err(error) = file.set_len(offset).await {
            return tus_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    }
    if let Err(error) = file.seek(SeekFrom::Start(offset)).await {
        return tus_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    let mapped = body
        .into_data_stream()
        .map_err(|e| std::io::Error::other(e.to_string()));
    let mut reader = StreamReader::new(mapped);
    let mut buffer = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    let failure = loop {
        let read = tokio::select! {
            biased;
            _ = cancel.cancelled() => return tus_response(StatusCode::GONE, "upload terminated"),
            result = reader.read(&mut buffer) => result,
        };
        let n = match read {
            Ok(n) => n,
            Err(e) => break Some((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
        };
        if n == 0 {
            break None;
        }
        if received + n as u64 > remaining {
            break Some((
                StatusCode::PAYLOAD_TOO_LARGE,
                "chunk exceeds upload length".into(),
            ));
        }
        staged_hasher.update(&buffer[..n]);
        if let Err(e) = file.write_all(&buffer[..n]).await {
            break Some((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
        }
        received += n as u64;
    };
    if let Some((status, message)) = failure {
        let _ = file.set_len(offset).await;
        let _ = file.flush().await;
        return (status, message).into_response();
    }
    if file.flush().await.is_err() {
        let _ = file.set_len(offset).await;
        return tus_response(StatusCode::INTERNAL_SERVER_ERROR, "cannot flush part file");
    }
    let new_offset = offset + received;
    let completed = new_offset == upload.length;

    let mut response = StatusCode::NO_CONTENT.into_response();
    tus_headers(&mut response);
    let offset_value = header::HeaderValue::from_str(&new_offset.to_string()).unwrap();
    response.headers_mut().insert("Upload-Offset", offset_value);
    // Serialize the commit with DELETE and expiry. A queued PATCH must never
    // recreate a removed upload or publish bytes after cancellation won.
    let mut entries = state.uploads.lock().unwrap();
    let Some(entry) = entries.get_mut(&id) else {
        return tus_response(StatusCode::GONE, "upload expired or terminated");
    };
    if Instant::now() >= entry.expires_at {
        let expired = entries.remove(&id);
        drop(entries);
        drop(expired);
        return tus_response(StatusCode::GONE, "upload expired or terminated");
    }
    if completed {
        if let Err(error) = Spool::new(state.upload_dir.clone()).publish(&entry.part, &upload.name) {
            return tus_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
        drop(upload.file.take());
        let sha256 = hex::encode(staged_hasher.finalize());
        entries.remove(&id);
        response.headers_mut().insert(
            "Upload-Sha256",
            header::HeaderValue::from_str(&sha256).unwrap(),
        );
    } else {
        upload.hasher = staged_hasher;
        upload.offset = new_offset;
        let expires_at = tus_expiry(&state);
        entry.expires_at = expires_at;
        response.headers_mut().insert(
            "Upload-Expires",
            header::HeaderValue::from_str(&tus_expires_date(expires_at)).unwrap(),
        );
    }
    response
}

async fn tus_delete(
    Path((token, id)): Path<(String, String)>,
    State(state): State<Arc<GuestState>>,
    headers: HeaderMap,
) -> Response {
    let host = host_of(&headers);
    if let Err(response) = authorized(&state, &token, &host, &headers) {
        return *response;
    }
    if !tus_version_ok(&headers) {
        let mut response = tus_response(StatusCode::PRECONDITION_FAILED, "unsupported tus version");
        response
            .headers_mut()
            .insert("Tus-Version", header::HeaderValue::from_static(TUS_VERSION));
        return response;
    }
    let entry = state.uploads.lock().unwrap().remove(&id);
    match entry {
        Some(_) => tus_response(StatusCode::NO_CONTENT, ""),
        None => tus_response(StatusCode::GONE, "upload expired or terminated"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(server: &GuestServer) -> String {
        match server.advertised_ip {
            std::net::IpAddr::V6(ip) => format!("http://[{ip}]:{}", server.port),
            std::net::IpAddr::V4(ip) => format!("http://{ip}:{}", server.port),
        }
    }

    fn bind() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 0))
    }

    async fn get(url: &str, host: &str) -> reqwest::Response {
        reqwest::Client::builder()
            .build()
            .unwrap()
            .get(url)
            .header("Host", host)
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn wrong_token_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            file: None,
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        let url = format!("{}/guest/{}/file", base(&server), "0".repeat(32));
        let response = get(&url, "127.0.0.1").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        server.stop();
    }

    #[tokio::test]
    async fn stop_interrupts_single_post_and_releases_shared_budget() {
        let root = tempfile::tempdir().unwrap();
        let storage = Arc::new(bridge_core::StorageGovernor::new(
            root.path().to_path_buf(),
            bridge_core::StorageLimits {
                max_file_bytes: 1_048_576,
                max_active_bytes: 1_048_576,
                max_concurrent: 1,
                min_free_bytes: 0,
            },
        ));
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(), upload_dir: root.path().into(),
            storage: Some(storage.clone()), ..Default::default()
        }).await.unwrap();
        let mut peer = tokio::net::TcpStream::connect((bind().ip(), server.port)).await.unwrap();
        let headers = format!("POST /guest/{}/upload?name=test.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 1048576\r\n\r\n", server.token);
        peer.write_all(headers.as_bytes()).await.unwrap();
        peer.write_all(&[1; 65536]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !root.path().read_dir().unwrap().any(|entry| entry.unwrap().path().is_file()) {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!(storage.active_bytes(), 1_048_576);
        let blocked = reqwest::Client::builder().no_proxy().build().unwrap()
            .post(server.url_for("upload?name=other.bin"))
            .body(vec![1]).send().await.unwrap();
        assert_eq!(blocked.status(), StatusCode::PAYLOAD_TOO_LARGE);
        server.stop_and_wait().await;
        assert_eq!(storage.active_count(), 0);
        assert!(!root.path().join("other.bin").exists());
        assert!(!root.path().read_dir().unwrap().any(|entry| entry.unwrap().path().is_file()));
    }

    #[tokio::test]
    async fn stop_releases_lease_while_downloader_stalls() {
        use bridge_core::{SourceKind, SourceRegistry, TransferSource};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("large.bin");
        let size = 128 * 1024 * 1024;
        std::fs::File::create(&path).unwrap().set_len(size).unwrap();
        let registry = Arc::new(SourceRegistry::new());
        let id = registry.register(TransferSource::new("large.bin".into(), size, SourceKind::BrowserStaged, Some(path.clone()), true, 60, None));
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(), upload_dir: root.path().into(), file: Some(path.clone()),
            source_lease: Some(GuestSourceLease::acquire(registry.clone(), &id).unwrap()),
            ..Default::default()
        }).await.unwrap();
        let mut peer = tokio::net::TcpStream::connect((bind().ip(), server.port)).await.unwrap();
        peer.write_all(format!("GET /guest/{}/file HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", server.token).as_bytes()).await.unwrap();
        let mut prefix = [0u8; 15];
        peer.read_exact(&mut prefix).await.unwrap();
        assert_eq!(&prefix, b"HTTP/1.1 200 OK");
        assert!(!registry.release(&id));
        server.stop();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !registry.release(&id) { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("stalled peer retained the source lease");
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn expired_token_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: dir.path().to_path_buf(),
            ttl: Duration::from_millis(1),
            ..Default::default()
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let response = get(&server.url(), "127.0.0.1").await;
        assert_eq!(response.status(), StatusCode::GONE);
        server.stop();
    }

    #[tokio::test]
    async fn foreign_host_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        let response = get(&server.url(), "evil.example").await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        server.stop();
    }

    #[tokio::test]
    async fn guest_cannot_reach_admin_routes() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        let url = format!("{}/api/status", base(&server));
        let response = get(&url, "127.0.0.1").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        server.stop();
    }

    #[tokio::test]
    async fn download_empty_file_and_ranges_covering_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zero.bin");
        std::fs::write(&path, b"").unwrap();
        let mut server = GuestServer::start(GuestConfig { bind: bind(), file: Some(path.clone()),
            upload_dir: dir.path().into(), ..Default::default() }).await.unwrap();
        let client = reqwest::Client::new();
        let empty = client.get(server.url()).send().await.unwrap();
        assert_eq!(empty.status(), StatusCode::OK);
        assert_eq!(empty.headers()["Content-Length"], "0");
        assert!(empty.bytes().await.unwrap().is_empty());
        let range = client.get(server.url()).header("Range", "bytes=0-").send().await.unwrap();
        assert_eq!(range.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(range.headers()["Content-Range"], "bytes */0");
        std::fs::write(path, b"abc").unwrap();
        for spec in ["bytes=0-", "bytes=-100"] {
            let response = client.get(server.url()).header("Range", spec).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()["Content-Range"], "bytes 0-2/3");
            assert_eq!(response.bytes().await.unwrap().as_ref(), b"abc");
        }
        server.stop_and_wait().await;
    }

    #[tokio::test]
    async fn download_supports_exact_bytes_and_range() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.bin");
        std::fs::write(&file, b"0123456789").unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            file: Some(file),
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let all = client
            .get(server.url())
            .header("Host", "127.0.0.1")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(&all[..], b"0123456789");
        let part = client
            .get(server.url())
            .header("Host", "127.0.0.1")
            .header("Range", "bytes=2-4")
            .send()
            .await
            .unwrap();
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(&part.bytes().await.unwrap()[..], b"234");
        server.stop();
    }

    #[tokio::test]
    async fn upload_rejects_traversal_and_stores_valid_file() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("incoming");
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: uploads.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let base = format!("{}/guest/{}/upload", base(&server), server.token);
        let bad = client
            .post(format!("{base}?name=../escape.txt"))
            .header("Host", "127.0.0.1")
            .body("x")
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        let good = client
            .post(format!("{base}?name=hello.txt"))
            .header("Host", "127.0.0.1")
            .body("hello world")
            .send()
            .await
            .unwrap();
        assert_eq!(good.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read(uploads.join("hello.txt")).unwrap(),
            b"hello world"
        );
        server.stop();
    }

    fn tus_base(server: &GuestServer) -> String {
        format!("{}/guest/{}/uploads", base(server), server.token)
    }

    async fn tus_create(
        client: &reqwest::Client,
        server: &GuestServer,
        length: u64,
        name: &str,
    ) -> reqwest::Response {
        use base64::Engine;
        client
            .post(tus_base(server))
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Upload-Length", length.to_string())
            .header(
                "Upload-Metadata",
                format!(
                    "filename {}",
                    base64::engine::general_purpose::STANDARD.encode(name)
                ),
            )
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn same_origin_browser_tus_create_accepts_ephemeral_port() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            advertised_ip: Some("127.0.0.1".parse().unwrap()),
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        }).await.unwrap();
        let client = reqwest::Client::new();
        let origin = format!("http://127.0.0.1:{}", server.port);
        for (value, expected) in [(origin.as_str(), StatusCode::CREATED), ("http://evil.example", StatusCode::FORBIDDEN)] {
            let response = client.post(tus_base(&server))
                .header("Origin", value)
                .header("Tus-Resumable", "1.0.0")
                .header("Upload-Length", "0")
                .header("Upload-Metadata", "filename ZmlsZS5iaW4=")
                .send().await.unwrap();
            assert_eq!(response.status(), expected);
        }
        server.stop();
    }

    #[tokio::test]
    async fn download_exposes_etag_and_supports_conditional_get() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.bin");
        std::fs::write(&file, b"0123456789").unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            file: Some(file),
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let response = client
            .get(server.url())
            .header("Host", "127.0.0.1")
            .send()
            .await
            .unwrap();
        let etag = response
            .headers()
            .get(header::ETAG)
            .expect("ETag required")
            .to_str()
            .unwrap()
            .to_string();
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        let conditional = client
            .get(server.url())
            .header("Host", "127.0.0.1")
            .header(header::IF_NONE_MATCH, &etag)
            .send()
            .await
            .unwrap();
        assert_eq!(conditional.status(), StatusCode::NOT_MODIFIED);
        server.stop();
    }

    #[tokio::test]
    async fn if_range_validator_and_unicode_disposition_are_correct() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("測試 檔案.bin");
        std::fs::write(&file, b"0123456789").unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            file: Some(file),
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let stale = client
            .get(server.url())
            .header("Host", server.advertised_ip.to_string())
            .header("If-Range", "\"stale\"")
            .header("Range", "bytes=2-4")
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::OK);
        assert_eq!(&stale.bytes().await.unwrap()[..], b"0123456789");
        let full = client
            .get(server.url())
            .header("Host", server.advertised_ip.to_string())
            .send()
            .await
            .unwrap();
        let disposition = full.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap();
        assert!(disposition.contains("filename*=UTF-8''"));
        assert!(disposition.contains("%E6%B8%AC%E8%A9%A6"));
        let etag = full.headers()[header::ETAG].to_str().unwrap().to_string();
        let fresh = client
            .get(server.url())
            .header("Host", server.advertised_ip.to_string())
            .header("If-Range", &etag)
            .header("Range", "bytes=2-4")
            .send()
            .await
            .unwrap();
        assert_eq!(fresh.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(&fresh.bytes().await.unwrap()[..], b"234");
        server.stop();
    }

    #[tokio::test]
    async fn guest_landing_page_is_operational_and_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.bin");
        std::fs::write(&file, b"landing").unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            file: Some(file),
            upload_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let url = format!("{}/guest/{}", base(&server), server.token);
        let page = client
            .get(&url)
            .header("Host", format!("{}", server.advertised_ip))
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        let body = page.text().await.unwrap();
        assert!(body.contains("DropBridge Guest"));
        assert!(body.contains("sample.bin"));
        let link = body.split_once("<a href=\"").unwrap().1.split_once('"').unwrap().0;
        assert_eq!(link, format!("/guest/{}/file", server.token));
        let download = client.get(format!("{}{link}", base(&server)))
            .header("Host", server.advertised_ip.to_string()).send().await.unwrap();
        assert_eq!(download.status(), StatusCode::OK);
        assert_eq!(&download.bytes().await.unwrap()[..], b"landing");
        for endpoint in ["upload", "uploads", "uploads/batch"] {
            let response = client.post(server.url_for(endpoint))
                .header("Host", server.advertised_ip.to_string()).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
        let admin = client
            .get(format!("{}/api/status", base(&server)))
            .header("Host", server.advertised_ip.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(admin.status(), StatusCode::NOT_FOUND);
        server.stop();
    }

    #[tokio::test]
    async fn guest_url_and_host_checks_use_advertised_lan_ip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.bin");
        std::fs::write(&file, b"lan").unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            file: Some(file),
            upload_dir: dir.path().to_path_buf(),
            advertised_ip: Some("192.0.2.42".parse().unwrap()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(
            server.url().starts_with("http://192.0.2.42:"),
            "URL must advertise the configured address: {}",
            server.url()
        );
        let mut endpoint = reqwest::Url::parse(&server.url()).unwrap();
        endpoint.set_ip_host(std::net::Ipv4Addr::LOCALHOST.into()).unwrap();
        let client = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(5)).build().unwrap();
        let allowed = client
            .get(endpoint.clone())
            .header("Host", format!("192.0.2.42:{}", server.port))
            .header("Origin", format!("http://192.0.2.42:{}", server.port))
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        let foreign = client
            .get(endpoint.clone())
            .header("Host", "evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
        let foreign_origin = client
            .get(endpoint.clone())
            .header("Host", format!("192.0.2.42:{}", server.port))
            .header("Origin", "http://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(foreign_origin.status(), StatusCode::FORBIDDEN);
        let admin = client
            .get(endpoint.join("/api/status").unwrap())
            .header("Host", "127.0.0.1")
            .send()
            .await
            .unwrap();
        assert_eq!(admin.status(), StatusCode::NOT_FOUND);
        server.stop();
    }

    #[tokio::test]
    async fn tus_options_advertises_core_and_selected_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: dir.path().to_path_buf(),
            max_bytes: 1024,
            ..Default::default()
        })
        .await
        .unwrap();
        let response = reqwest::Client::new()
            .request(reqwest::Method::OPTIONS, tus_base(&server))
            .header("Host", "127.0.0.1")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(response.headers()["Tus-Resumable"], "1.0.0");
        assert!(response.headers()["Tus-Extension"]
            .to_str()
            .unwrap()
            .contains("creation"));
        assert_eq!(response.headers()["Tus-Max-Size"], "1024");
        server.stop();
    }

    #[tokio::test]
    async fn tus_upload_resumes_after_wrong_offset_and_finalizes_file() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("incoming");
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: uploads.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let created = tus_create(&client, &server, 11, "resume.txt").await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let location = created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(location.starts_with(&format!("/guest/{}/uploads/", server.token)));
        let url = format!("{}{}", base(&server), location);

        let head = client
            .head(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(head.headers()["Upload-Offset"], "0");
        assert_eq!(head.headers()["Upload-Length"], "11");

        let first = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "0")
            .body("hello ")
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::NO_CONTENT);
        assert_eq!(first.headers()["Upload-Offset"], "6");

        let wrong = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "0")
            .body("bad")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::CONFLICT);

        // A PATCH worker can be dropped after a disk write but before committing
        // its offset. Replay exactly that on-disk state before retrying.
        let id = location.rsplit('/').next().unwrap();
        let state = server.test_state.upgrade().unwrap();
        let upload = tus_lookup(&state, id).unwrap();
        let mut upload = upload.lock().await;
        let part = upload.file.as_mut().unwrap();
        part.seek(SeekFrom::End(0)).await.unwrap();
        part.write_all(b"interrupted").await.unwrap();
        part.flush().await.unwrap();
        drop(upload);

        let last = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "6")
            .body("world")
            .send()
            .await
            .unwrap();
        assert_eq!(last.status(), StatusCode::NO_CONTENT);
        assert_eq!(last.headers()["Upload-Offset"], "11");
        assert_eq!(last.headers()["Upload-Sha256"], hex::encode(Sha256::digest(b"hello world")));
        assert_eq!(
            std::fs::read(uploads.join("resume.txt")).unwrap(),
            b"hello world"
        );
        server.stop();
    }

    #[test]
    fn reclaim_releases_orphaned_parts_and_preserves_live_uploads() {
        let root = tempfile::tempdir().unwrap();
        let live = root.path().join(format!("{}.part", uuid::Uuid::new_v4().simple()));
        let abandoned = root.path().join(format!("{}.part", uuid::Uuid::new_v4().simple()));
        let user_file = root.path().join("notes.part");
        std::fs::write(&abandoned, b"abandoned").unwrap();
        std::fs::write(&live, b"live").unwrap();
        std::fs::write(&user_file, b"notes").unwrap();
        let mut owner = OpenOptions::new().read(true).write(true).open(&live).unwrap();
        try_lock_file(&owner).unwrap();

        reclaim_tus_parts(root.path()).unwrap();
        assert!(!abandoned.exists());
        let mut live_bytes = Vec::new();
        std::io::Read::read_to_end(&mut owner, &mut live_bytes).unwrap();
        assert_eq!(live_bytes, b"live");
        assert_eq!(std::fs::read(&user_file).unwrap(), b"notes");
        drop(owner);
        reclaim_tus_parts(root.path()).unwrap();
        assert!(!live.exists());
    }

    #[tokio::test]
    async fn tus_delete_during_patch_prevents_publication() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(), upload_dir: dir.path().into(), ..Default::default()
        }).await.unwrap();
        let client = reqwest::Client::new();
        let size = 128 * 1024;
        let created = tus_create(&client, &server, size + 1, "cancel.bin").await;
        let location = created.headers()[header::LOCATION].to_str().unwrap();
        let url = format!("{}{location}", base(&server));
        let part = dir.path().join(TUS_PART_DIR).join(format!("{}.part", location.rsplit('/').next().unwrap()));
        let (send, chunks) = futures::channel::mpsc::unbounded::<Result<Vec<u8>, std::io::Error>>();
        let patch = client.patch(&url).header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0").header("Upload-Offset", "0")
            .header("Content-Type", "application/offset+octet-stream")
            .body(reqwest::Body::wrap_stream(chunks));
        let task = tokio::spawn(async move { patch.send().await.unwrap() });
        send.unbounded_send(Ok(vec![1; size as usize])).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while std::fs::metadata(&part).unwrap().len() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        let deleted = client.delete(&url).header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0").send().await.unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        let response = tokio::time::timeout(Duration::from_secs(3), task).await
            .expect("DELETE must interrupt a stalled PATCH").unwrap();
        assert_eq!(response.status(), StatusCode::GONE);
        drop(send);
        assert!(!dir.path().join("cancel.bin").exists());
        assert!(!part.exists());
        server.stop();
    }

    #[tokio::test]
    async fn tus_rejects_bad_version_media_type_and_oversize_length() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: dir.path().to_path_buf(),
            max_bytes: 5,
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        assert_eq!(
            tus_create(&client, &server, 11, "big.txt").await.status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let created = tus_create(&client, &server, 5, "small.txt").await;
        let location = created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let url = format!("{}{}", base(&server), location);
        let bad_version = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "0.2.2")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "0")
            .body("abc")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_version.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(bad_version.headers()["Tus-Version"], "1.0.0");
        let bad_type = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "text/plain")
            .header("Upload-Offset", "0")
            .body("abc")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_type.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        server.stop();
    }

    #[tokio::test]
    async fn failed_patch_rolls_back_offset_and_hash_state() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("incoming");
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: uploads.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let created = tus_create(&client, &server, 4, "rollback.txt").await;
        let location = created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let url = format!("{}{}", base(&server), location);
        let good = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "0")
            .body("ab")
            .send()
            .await
            .unwrap();
        assert_eq!(good.status(), StatusCode::NO_CONTENT);
        let overflow = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "2")
            .body("toolong")
            .send()
            .await
            .unwrap();
        assert_eq!(overflow.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let head = client
            .head(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .send()
            .await
            .unwrap();
        assert_eq!(head.headers()["Upload-Offset"], "2");
        let resume = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "2")
            .body("cd")
            .send()
            .await
            .unwrap();
        assert_eq!(resume.status(), StatusCode::NO_CONTENT);
        let hash = resume.headers()["Upload-Sha256"].to_str().unwrap();
        let expected = hex::encode(sha2::Sha256::digest(b"abcd"));
        assert_eq!(hash, expected, "hash state must not include rejected bytes");
        assert_eq!(
            std::fs::read(uploads.join("rollback.txt")).unwrap(),
            b"abcd"
        );
        server.stop();
    }

    #[tokio::test]
    async fn zero_length_tus_upload_completes_at_creation_and_retry_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("incoming");
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: uploads.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let created = tus_create(&client, &server, 0, "empty.txt").await;
        assert_eq!(created.status(), StatusCode::CREATED);
        assert_eq!(created.headers()["Upload-Offset"], "0");
        assert_eq!(std::fs::read(uploads.join("empty.txt")).unwrap(), b"");
        let location = created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let url = format!("{}{}", base(&server), location);
        let retry = client
            .patch(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .header("Content-Type", "application/offset+octet-stream")
            .header("Upload-Offset", "0")
            .body("")
            .send()
            .await
            .unwrap();
        assert!(matches!(
            retry.status(),
            StatusCode::GONE | StatusCode::NOT_FOUND
        ));
        assert_eq!(
            std::fs::read_dir(&uploads)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().path().is_file())
                .count(),
            1,
            "retry must not create a second file"
        );
        server.stop();
    }

    #[tokio::test]
    async fn tus_batch_create_returns_independent_uploads() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("incoming");
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: uploads.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let response = client
            .post(format!("{}/batch", tus_base(&server)))
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .json(&serde_json::json!([
                { "name": "first.txt", "length": 3 },
                { "name": "second.txt", "length": 4 }
            ]))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let created: Vec<serde_json::Value> = response.json().await.unwrap();
        assert_eq!(created.len(), 2);
        for (item, (name, body)) in created
            .iter()
            .zip([("first.txt", "one"), ("second.txt", "four")])
        {
            let location = item["location"].as_str().unwrap();
            let url = format!("{}{}", base(&server), location);
            let patched = client
                .patch(&url)
                .header("Host", "127.0.0.1")
                .header("Tus-Resumable", "1.0.0")
                .header("Content-Type", "application/offset+octet-stream")
                .header("Upload-Offset", "0")
                .body(body)
                .send()
                .await
                .unwrap();
            assert_eq!(patched.status(), StatusCode::NO_CONTENT);
            assert_eq!(std::fs::read(uploads.join(name)).unwrap(), body.as_bytes());
        }
        server.stop();
    }

    #[tokio::test]
    async fn tus_delete_and_expiration_remove_partial_state() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = dir.path().join("incoming");
        let storage = Arc::new(bridge_core::StorageGovernor::new(
            uploads.clone(),
            bridge_core::StorageLimits {
                max_file_bytes: 3,
                max_active_bytes: 3,
                max_concurrent: 1,
                min_free_bytes: 0,
            },
        ));
        let mut server = GuestServer::start(GuestConfig {
            bind: bind(),
            upload_dir: uploads.clone(),
            partial_ttl: Duration::from_millis(200),
            storage: Some(storage.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let created = tus_create(&client, &server, 3, "terminated.txt").await;
        let location = created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let url = format!("{}{}", base(&server), location);
        let deleted = client
            .delete(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        let after_delete = client
            .head(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .send()
            .await
            .unwrap();
        assert!(matches!(
            after_delete.status(),
            StatusCode::NOT_FOUND | StatusCode::GONE
        ));

        let created = tus_create(&client, &server, 3, "expired.txt").await;
        let location = created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let url = format!("{}{}", base(&server), location);
        assert_eq!(created.status(), StatusCode::CREATED);
        assert_eq!(storage.active_bytes(), 3);
        tokio::time::timeout(Duration::from_secs(1), async {
            while storage.active_count() != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("expired partial upload must release quota without a client request");
        assert_eq!(std::fs::read_dir(uploads.join(TUS_PART_DIR)).unwrap().count(), 0);
        let expired = client
            .head(&url)
            .header("Host", "127.0.0.1")
            .header("Tus-Resumable", "1.0.0")
            .send()
            .await
            .unwrap();
        assert_eq!(expired.status(), StatusCode::GONE);
        assert_eq!(
            std::fs::read_dir(uploads.join(TUS_PART_DIR))
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .and_then(|s| s.to_str())
                    == Some("part"))
                .count(),
            0,
            "expired partial uploads must be reclaimed"
        );
        server.stop();
    }
}
