//! Application assembly: core state, consent routing, LocalSend receiver and
//! the loopback management server.

use bridge_adapters::discovery::ServiceType;
use bridge_adapters::guest::GuestConfig;
use bridge_adapters::localsend::LocalSendSender;
use bridge_adapters::localsend::{
    ConsentRequest, LocalIdentity, LocalSendReceiver, LocalSendReceiverConfig,
};
use bridge_adapters::localsend_discovery::{
    DiscoveryConfig, LocalSendDiscovery, DEFAULT_MULTICAST_GROUP_V6,
};
use bridge_adapters::mdns::MdnsProvider;
use bridge_core::source::SourceLease;
use bridge_core::{
    BridgeError, Consent, EndpointKey, Protocol, Registry, SessionManager, StorageGovernor,
    StorageLimits,
};
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;
#[cfg(feature = "obex-bluez")]
use sha2::Sha256;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[path = "guest_access.rs"]
mod guest_access;
#[cfg(feature = "airdrop")]
#[path = "airdrop.rs"]
mod airdrop;
#[cfg(feature = "airdrop")]
#[path = "airdrop_tls.rs"]
pub mod airdrop_tls;
use std::time::{Duration, Instant};
#[cfg(feature = "obex-bluez")]
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
#[cfg(feature = "quickshare")]
use tokio_util::task::TaskTracker;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub api_port: u16,
    pub token: String,
    pub share_dir: PathBuf,
    pub spool_dir: PathBuf,
    pub alias: String,
    pub guest_ttl: Duration,
    /// Transport-level connect timeout (handshake/register/prepare).
    pub connect_timeout: Duration,
    /// No-progress watchdog; big files may run for hours if bytes keep moving.
    pub idle_timeout: Duration,
}

impl AppConfig {
    pub fn management_url(&self) -> String {
        format!("http://127.0.0.1:{}/#token={}", self.api_port, self.token)
    }

    pub async fn bind_management(&mut self) -> std::io::Result<tokio::net::TcpListener> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, self.api_port)).await?;
        self.api_port = listener.local_addr()?.port();
        Ok(listener)
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_port: 8787,
            token: uuid::Uuid::new_v4().simple().to_string(),
            share_dir: PathBuf::from("shared"),
            spool_dir: PathBuf::from("received"),
            alias: "DropBridge".into(),
            guest_ttl: Duration::from_secs(600),
            connect_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(120),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub device_name: String,
    pub receive_dir: String,
    pub theme: String,
    pub language: String,
    pub visible_seconds: u64,
    #[serde(default = "default_max_file_mb")]
    pub max_file_mb: u64,
    #[serde(default = "default_max_total_mb")]
    pub max_total_mb: u64,
    #[serde(default = "default_min_free_mb")]
    pub min_free_mb: u64,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    /// Network interface name selected by the user; empty means auto.
    #[serde(default)]
    pub network_interface: String,
}

#[derive(Serialize)]
pub struct ProtocolCapability {
    pub protocol: &'static str,
    pub adapter_implemented: bool,
    pub runtime_verified: Value,
    pub blocker_reason: &'static str,
}

pub fn protocol_capabilities() -> [ProtocolCapability; 6] {
    let obex = cfg!(all(target_os = "linux", feature = "obex-bluez"));
    let quickshare = cfg!(feature = "quickshare");
    [
        ProtocolCapability {
            protocol: "LocalSend",
            adapter_implemented: true,
            runtime_verified: json!("local-loopback"),
            blocker_reason: "official app real-device interop NOT_RUN",
        },
        ProtocolCapability {
            protocol: "Guest",
            adapter_implemented: true,
            runtime_verified: json!("local-loopback"),
            blocker_reason: "LAN plaintext HTTP; trusted networks only",
        },
        ProtocolCapability {
            protocol: "OBEX-OPP",
            adapter_implemented: obex,
            runtime_verified: json!(false),
            blocker_reason: if obex {
                "requires BlueZ obexd and an authorized peer; physical interop NOT_RUN"
            } else {
                "requires a Linux build with the obex-bluez feature"
            },
        },
        ProtocolCapability {
            protocol: "AirDrop",
            adapter_implemented: false,
            runtime_verified: json!(false),
            blocker_reason: "AirDrop Direct route unavailable; physical AWDL interop NOT_RUN",
        },
        ProtocolCapability {
            protocol: "QuickShare",
            adapter_implemented: quickshare,
            runtime_verified: if quickshare {
                json!("engine-caller")
            } else {
                json!(false)
            },
            blocker_reason: "GPL-3.0 distribution decision pending; real-device interop NOT_RUN",
        },
        ProtocolCapability {
            protocol: "NearShare",
            adapter_implemented: false,
            runtime_verified: json!(false),
            blocker_reason: "UDP presence diagnostic via scan --cdp-peer; authenticated file transfer unavailable",
        },
    ]
}

fn default_max_file_mb() -> u64 {
    1024
}
fn default_max_total_mb() -> u64 {
    4096
}
fn default_min_free_mb() -> u64 {
    512
}
fn default_max_concurrent() -> usize {
    4
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_name: "DropBridge".into(),
            receive_dir: "received".into(),
            theme: "system".into(),
            language: "zh-TW".into(),
            visible_seconds: 600,
            max_file_mb: default_max_file_mb(),
            max_total_mb: default_max_total_mb(),
            min_free_mb: default_min_free_mb(),
            max_concurrent: default_max_concurrent(),
            network_interface: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingConsent {
    pub session_id: String,
    pub sender: String,
    pub files: Vec<String>,
    pub total_bytes: u64,
    pub expires_at: u64,
    pub decision: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TransferStatus {
    pub id: Uuid,
    pub state: String,
    pub bytes: u64,
    pub size: u64,
    pub detail: String,
}

#[cfg(feature = "obex-bluez")]
pub(crate) struct ObexReceiveState {
    job_id: Uuid,
    reservation: bridge_core::Reservation,
    temp: tempfile::TempPath,
    cancel: CancellationToken,
    size: u64,
    filename: String,
    sender: String,
}

#[cfg(feature = "quickshare")]
pub(crate) struct QsReceiveState {
    job_id: Uuid,
    reservation: bridge_core::Reservation,
    files: Vec<(String, tempfile::TempPath)>,
    size: u64,
    sender: String,
}

#[cfg(feature = "quickshare")]
pub(crate) struct QsEndpointState {
    info: bridge_adapters::quickshare::EndpointInfo,
    key: EndpointKey,
}

#[cfg(feature = "quickshare")]
#[derive(Clone)]
struct QuickShareRun {
    id: Uuid,
    cancel: CancellationToken,
    upstream_stopped: CancellationToken,
    tasks: TaskTracker,
    ready: bool,
}

#[cfg(feature = "quickshare")]
impl QuickShareRun {
    fn new(shutdown: &CancellationToken) -> Self {
        Self {
            id: Uuid::new_v4(),
            cancel: shutdown.child_token(),
            upstream_stopped: CancellationToken::new(),
            tasks: TaskTracker::new(),
            ready: false,
        }
    }

    fn state(&self) -> &'static str {
        if self.cancel.is_cancelled() {
            "stopping"
        } else if self.ready {
            "running"
        } else {
            "starting"
        }
    }
}

struct NativeStage {
    name: String,
    /// 0 means unknown-size stream; bounded by max_file_bytes.
    size: u64,
    written: u64,
    part: PathBuf,
    hasher: sha2::Sha256,
    reservation: bridge_core::Reservation,
}

impl Drop for NativeStage {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.part);
    }
}

struct LocalSendWork {
    path: PathBuf,
    endpoint: EndpointKey,
    _lease: Option<SourceLease>,
}

pub(crate) struct TransferRuntime {
    status: Arc<Mutex<TransferStatus>>,
    cancel: CancellationToken,
    protocol: Protocol,
    local_send: Option<LocalSendWork>,
    started_at: Option<Instant>,
}

#[derive(Default)]
struct TransferJobs {
    outbound: tokio::task::JoinSet<()>,
    incoming: HashMap<Uuid, Value>,
    active: HashMap<Uuid, TransferRuntime>,
    history: VecDeque<(Uuid, Value)>,
}

impl TransferRuntime {
    fn snapshot(&self) -> Value {
        let status = self.status.lock().unwrap();
        let mut view = json!(&*status);
        view["protocol"] = json!(self.protocol);
        #[cfg(feature = "airdrop")]
        if self.protocol == Protocol::AirDrop {
            view["direction"] = json!("incoming");
            view["canCancel"] = json!(status.state == "receiving");
        }
        let elapsed = self.started_at.map_or(0.0, |t| t.elapsed().as_secs_f64());
        view["speedBytesPerSecond"] = json!(if elapsed > 0.0 { status.bytes as f64 / elapsed } else { 0.0 });
        view["remainingBytes"] = json!(status.size.saturating_sub(status.bytes));
        view
    }
}

#[derive(Clone)]
pub struct App {
    pub(crate) shutdown: CancellationToken,
    pub registry: Arc<Registry>,
    pub sessions: Arc<SessionManager>,
    pub events: broadcast::Sender<Value>,
    pub config: Arc<AppConfig>,
    consent: Arc<Mutex<crate::consent::ConsentState>>,
    journal_writer: Arc<Mutex<()>>,
    pub settings: Arc<Mutex<Settings>>,
    guest: Arc<guest_access::GuestAccess>,
    system_sharing: Arc<AsyncMutex<()>>,
    pub receiver: Arc<Mutex<Option<LocalSendReceiver>>>,
    pub discovery: Arc<Mutex<Option<Arc<LocalSendDiscovery>>>>,
    network_watch: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    #[cfg(feature = "airdrop")]
    air_connections: Arc<Mutex<tokio_util::task::TaskTracker>>,
    pub mdns: Arc<Mutex<Option<MdnsProvider>>>,
    pub storage: Arc<StorageGovernor>,
    pub sources: Arc<bridge_core::SourceRegistry>,
    native_stages: Arc<Mutex<HashMap<String, NativeStage>>>,
    transfers: Arc<Mutex<TransferJobs>>,
    pub(crate) radio: Arc<bridge_platform::RadioArbiter>,
    #[cfg(feature = "obex-bluez")]
    pub(crate) obex_agent: Arc<Mutex<Option<bridge_adapters::obex_bluez::AgentHandle>>>,
    #[cfg(feature = "obex-bluez")]
    pub(crate) obex_receives: Arc<Mutex<HashMap<String, ObexReceiveState>>>,
    #[cfg(feature = "quickshare")]
    pub(crate) qs_engine: Arc<AsyncMutex<Option<bridge_adapters::quickshare::QuickShareEngine>>>,
    #[cfg(feature = "quickshare")]
    pub(crate) qs_endpoints: Arc<Mutex<HashMap<String, QsEndpointState>>>,
    #[cfg(feature = "quickshare")]
    pub(crate) qs_receives: Arc<Mutex<HashMap<String, QsReceiveState>>>,
    #[cfg(feature = "quickshare")]
    qs_run: Arc<Mutex<Option<QuickShareRun>>>,
    pub sender: Arc<Mutex<Option<LocalSendSender>>>,
    pub started_at: Instant,
}

impl App {
    pub fn new(mut config: AppConfig) -> Self {
        let (events, _) = broadcast::channel(128);
        std::fs::create_dir_all(&config.share_dir).ok();
        std::fs::create_dir_all(&config.spool_dir).ok();
        let mut settings: Settings = std::fs::read_to_string(config.spool_dir.join("dropbridge-settings.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| Settings {
                device_name: config.alias.clone(),
                ..Settings::default()
            });
        if settings.device_name.trim().is_empty() {
            settings.device_name.clone_from(&config.alias);
        }
        config.alias.clone_from(&settings.device_name);
        let history_path = config.spool_dir.join("consent-history.jsonl");
        let storage = Arc::new(StorageGovernor::new(
            config.spool_dir.clone(),
            settings_to_limits(&settings),
        ));
        let shutdown = CancellationToken::new();
        Self {
            shutdown,
            registry: Arc::new(Registry::new()),
            sessions: Arc::new(SessionManager::new()),
            events,
            config: Arc::new(config),
            journal_writer: Arc::new(Mutex::new(())),
            consent: Arc::new(Mutex::new(crate::consent::ConsentState::open(history_path))),
            settings: Arc::new(Mutex::new(settings)),
            guest: Arc::new(guest_access::GuestAccess::default()),
            system_sharing: Arc::new(AsyncMutex::new(())),
            receiver: Arc::new(Mutex::new(None)),
            discovery: Arc::new(Mutex::new(None)),
            network_watch: Arc::new(Mutex::new(None)),
            #[cfg(feature = "airdrop")]
            air_connections: Arc::new(Mutex::new(tokio_util::task::TaskTracker::new())),
            mdns: Arc::new(Mutex::new(None)),
            storage,
            sources: Arc::new(bridge_core::SourceRegistry::new()),
            native_stages: Arc::new(Mutex::new(HashMap::new())),
            transfers: Arc::new(Mutex::new(TransferJobs::default())),
            radio: Arc::new(bridge_platform::RadioArbiter::new()),
            #[cfg(feature = "obex-bluez")]
            obex_agent: Arc::new(Mutex::new(None)),
            #[cfg(feature = "obex-bluez")]
            obex_receives: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(feature = "quickshare")]
            qs_engine: Arc::new(AsyncMutex::new(None)),
            #[cfg(feature = "quickshare")]
            qs_endpoints: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(feature = "quickshare")]
            qs_receives: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(feature = "quickshare")]
            qs_run: Arc::new(Mutex::new(None)),
            sender: Arc::new(Mutex::new(None)),
            started_at: Instant::now(),
        }
    }

    fn start_mdns(&self, epoch: u64) {
        // Only known DNS-SD types are browsed. mDNS results are RESOLVED hints,
        // never READY; a protocol probe and consent are still required.
        let dns_sd_types: Vec<ServiceType> = ServiceType::known_types()
            .into_iter()
            .filter(|s| s.service.contains("._tcp.local") || s.service.contains("._udp.local"))
            .collect();
        match MdnsProvider::start_with_updates(
            dns_sd_types,
            self.registry.clone(),
            epoch,
            self.peer_updates("mdns_peers_changed"),
        ) {
            Ok(mdns) => {
                *self.mdns.lock().unwrap() = Some(mdns);
                self.emit(
                    "mdns_started",
                    json!({ "epoch": epoch, "note": "RESOLVED hints only; no auto-accept" }),
                );
            }
            Err(error) => self.emit(
                "mdns_failed",
                json!({
                    "reason": error.to_string(),
                    "fallback": "Guest and manual LocalSend remain available"
                }),
            ),
        }
    }

    async fn rebind_mdns(&self) {
        let previous = self.mdns.lock().unwrap().take();
        let Some(previous) = previous else { return };
        let epoch = previous.epoch();
        // Drain every browse consumer before retiring its hints. A queued
        // resolution must never resurrect a route from the old network.
        let stopped = previous.stop().await;
        let removed = self.registry.retire_mdns_hints(epoch);
        if removed != 0 {
            self.emit("mdns_peers_changed", json!({ "removed": removed }));
        }
        match stopped {
            Err(error) => self.emit("mdns_failed", json!({ "reason": error.to_string() })),
            Ok(()) if !self.shutdown.is_cancelled() => self.start_mdns(epoch + 1),
            Ok(()) => {}
        }
    }

    /// Cross-platform fallback for interface events: bounded snapshot diff.
    /// Native watchers can replace this when available; Guest/manual paths
    /// remain usable even if discovery never recovers.
    fn spawn_network_watch(&self, mut local_send: Option<DiscoveryConfig>) {
        let app = self.clone();
        let watch = tokio::spawn(async move {
            let mut previous = bridge_platform::InterfaceState::snapshot();
            let mut interfaces = bridge_platform::InterfaceState::new();
            let mut previous_wall = now_secs();
            loop {
                tokio::select! {
                    _ = app.shutdown.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
                let current = bridge_platform::InterfaceState::snapshot();
                let wall = now_secs();
                let resumed = wall.saturating_sub(previous_wall) > 12;
                previous_wall = wall;
                let events = interfaces.changes_since(&previous, &current);
                let mut changed = Vec::with_capacity(events.len());
                for event in events {
                    app.registry.invalidate_interface(&event.interface_id, event.epoch);
                    changed.push(event.interface_id);
                }
                app.expire_discovery_peers();
                if resumed || !changed.is_empty() {
                    #[cfg(feature = "quickshare")]
                    for (_, peer) in app.qs_endpoints.lock().unwrap().drain() {
                        app.registry.remove(&peer.key);
                    }
                    app.rebind_mdns().await;
                    if let Some(config) = &mut local_send {
                        config.epoch += 1;
                        app.rebind_local_discovery(config.clone()).await;
                    }
                }
                // Publish after the previous LocalSend epoch has been withdrawn,
                // so a refresh triggered by either event cannot restore it.
                if resumed {
                    app.emit("network_resumed", json!({ "interfaces": current.len() }));
                }
                if !changed.is_empty() {
                    app.emit(
                        "network_changed",
                        json!({ "interfaces": changed, "resumed": resumed }),
                    );
                }
                previous = current;
            }
        });
        *self.network_watch.lock().unwrap() = Some(watch);
    }

    async fn rebind_local_discovery(&self, config: DiscoveryConfig) {
        let previous = self.discovery.lock().unwrap().take();
        if let Some(previous) = previous {
            previous.stop().await;
        }
        if self.shutdown.is_cancelled() {
            return;
        }
        if let Some(receiver) = self.receiver.lock().unwrap().as_ref() {
            receiver.advance_network_epoch(config.epoch);
        }
        match LocalSendDiscovery::start_with_updates(
            config,
            self.peer_updates("localsend_peers_changed"),
        ).await {
            Ok(discovery) => {
                let discovery = Arc::new(discovery);
                let published = {
                    let mut active = self.discovery.lock().unwrap();
                    if self.shutdown.is_cancelled() {
                        false
                    } else {
                        *active = Some(discovery.clone());
                        true
                    }
                };
                if !published {
                    discovery.stop().await;
                    return;
                }
                let shutdown = self.shutdown.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = shutdown.cancelled() => {}
                        _ = discovery.announce() => {}
                    }
                });
                self.emit(
                    "discovery_started",
                    json!({ "protocol": "LocalSend", "service": "224.0.0.167:53317" }),
                );
            }
            Err(error) => self.emit(
                "discovery_failed",
                json!({
                    "reason": error.to_string(),
                    "fallback": "manual LocalSend target and Guest remain available"
                }),
            ),
        }
    }

    pub fn emit(&self, kind: &str, payload: Value) {
        Self::publish_event(&self.events, kind, payload);
    }

    fn publish_event(events: &broadcast::Sender<Value>, kind: &str, payload: Value) {
        let message = json!({ "kind": kind, "payload": payload, "at": now_secs() });
        let _ = events.send(message);
    }

    pub(crate) fn peer_updates(&self, kind: &'static str) -> impl Fn() + Send + Sync + 'static {
        let events = self.events.clone();
        move || Self::publish_event(&events, kind, json!({}))
    }

    pub(crate) fn expire_discovery_peers(&self) {
        let expired = self.registry.prune(now_secs());
        #[cfg(feature = "quickshare")]
        self.qs_endpoints.lock().unwrap().retain(|_, peer|
            self.registry.resolve(&peer.key, now_secs()).is_ok());
        if expired != 0 {
            self.emit("peers_expired", json!({ "count": expired }));
        }
    }

    /// Consent requests are surfaced to the UI; nothing is accepted implicitly.
    pub fn spawn_consent_listener(&self, mut rx: mpsc::Receiver<ConsentRequest>) {
        let app = self.clone();
        tokio::spawn(async move {
            while let Some(request) = rx.recv().await {
                let ConsentRequest {
                    session_id,
                    sender,
                    files,
                    total_bytes,
                    expires_at,
                    decision,
                } = request;
                let offer = PendingConsent {
                    session_id: session_id.clone(),
                    sender: sender.clone(),
                    files: files.clone(),
                    total_bytes,
                    expires_at,
                    decision: "pending".into(),
                };
                let (reply, result) = oneshot::channel();
                if !app.request_consent(offer, reply) { let _ = decision.send(false); continue; }
                let app = app.clone();
                tokio::spawn(async move {
                    let mut decision = decision;
                    tokio::select! {
                        biased;
                        _ = decision.closed() => { app.finish_consent(&session_id, "cancelled").await; }
                        accepted = result => { let _ = decision.send(accepted.unwrap_or(false)); }
                    }
                });
            }
        });
    }

    fn request_consent(&self, offer: PendingConsent, decision: oneshot::Sender<bool>) -> bool {
        let Some(completed) = self.consent.lock().unwrap().insert(offer.clone(), decision) else { return false };
        self.emit("consent_requested", json!(offer));
        let app = self.clone();
        tokio::spawn(async move {
            let deadline = std::time::UNIX_EPOCH + Duration::from_secs(offer.expires_at);
            let remaining = deadline.duration_since(std::time::SystemTime::now()).unwrap_or_default();
            tokio::select! {
                biased;
                _ = completed.cancelled() => {}
                _ = tokio::time::sleep(remaining) => { app.finish_consent(&offer.session_id, "timeout").await; }
                _ = app.shutdown.cancelled() => { app.finish_consent(&offer.session_id, "cancelled").await; }
            }
        });
        true
    }

    async fn finish_consent(&self, id: &str, requested: &str) -> bool {
        matches!(self.resolve_consent(id, requested).await, Ok(Some(row)) if row.decision == requested)
    }

    pub(crate) async fn resolve_consent(&self, id: &str, requested: &str) -> Result<Option<PendingConsent>, String> {
        let app = self.clone();
        let id = id.to_owned();
        let requested = requested.to_owned();
        tokio::task::spawn_blocking(move || app.commit_consent(&id, &requested))
            .await.map_err(|error| error.to_string())?
    }

    fn commit_consent(&self, id: &str, requested: &str) -> Result<Option<PendingConsent>, String> {
        let claimed = self.consent.lock().unwrap().claim(id, requested, now_secs());
        let Some((mut row, tx, path)) = claimed else { return Ok(None) };
        let _writer = self.journal_writer.lock().unwrap();
        if row.decision == "accepted" {
            if now_secs() >= row.expires_at { row.decision = "timeout".into(); }
            else if tx.is_closed() { row.decision = "cancelled".into(); }
        }
        let write = crate::consent::append(&path, &row);
        let (row, failure) = self.consent.lock().unwrap().record(row, write);
        let _ = tx.send(row.decision == "accepted");
        let mut payload = json!(row);
        if let Some(message) = failure {
            payload["historyError"] = json!(message);
            self.emit("consent_decided", payload);
            return Err(message);
        }
        self.emit("consent_decided", payload);
        Ok(Some(row))
    }

    pub fn decide(&self, id: &str, accept: bool) -> bool {
        let decision = if accept { "accepted" } else { "rejected" };
        matches!(self.commit_consent(id, decision), Ok(Some(row)) if row.decision == decision)
    }

    pub fn consents(&self) -> Value { self.consent.lock().unwrap().snapshot() }

    /// Registers a manually entered compatible peer after a real TCP probe.
    /// Only known service types and a bounded TTL are accepted.
    pub async fn register_manual_peer(
        &self,
        protocol: Protocol,
        address: String,
        port: u16,
        fingerprint: Option<String>,
    ) -> Result<EndpointKey, BridgeError> {
        if protocol != Protocol::LocalSend {
            return Err(BridgeError::Protocol(format!(
                "{protocol:?} has no connected native adapter"
            )));
        }
        let sender = self.sender.lock().unwrap().clone().ok_or(BridgeError::NoRoute)?;
        let peer_fingerprint = sender.probe(&address, port, &self.config.alias,
            fingerprint, self.config.connect_timeout).await?;
        let epoch = bridge_platform::InterfaceState::snapshot()
            .first()
            .map(|_| 1)
            .unwrap_or(0);
        let key = EndpointKey {
            protocol,
            service_instance: peer_fingerprint,
            interface_id: "lan".into(),
            address,
            port,
            epoch,
        };
        let now = now_secs();
        self.registry.upsert(
            bridge_core::Observation {
                key: key.clone(),
                source: bridge_core::DiscoverySource::Manual,
                observed_at: now,
                expires_at: now + 60,
                evidence: bridge_core::EvidenceLevel::Resolved,
                rssi_hint: None,
            },
            bridge_core::Capability {
                status: bridge_core::PeerState::ReadyToOffer,
                direction: bridge_core::Direction::SendReceive,
                auth: bridge_core::AuthMode::PerSessionConsent,
                transport: bridge_core::Transport::Lan,
                content_kinds: vec![bridge_core::ContentKind::File],
                limits: bridge_core::Limits {
                    requires_same_network: true,
                    ..Default::default()
                },
                source: bridge_core::DiscoverySource::Manual,
            },
        );
        Ok(key)
    }

    /// Streams a browser-selected file into the controlled shared folder.
    pub async fn stage_file(
        &self,
        name: &str,
        declared_size: Option<u64>,
        body: axum::body::Body,
    ) -> Result<Value, BridgeError> {
        if name.contains('/') || name.contains('\\') || name.contains("..") || name.is_empty() {
            return Err(BridgeError::InvalidFilename);
        }
        let body_limit = declared_size.unwrap_or_else(|| self.storage.limits().max_file_bytes);
        let reservation = self.storage.reserve(body_limit.max(1))?;
        let spool = bridge_core::Spool::new(self.config.share_dir.clone());
        let mapped = body
            .into_data_stream()
            .map_err(|e| std::io::Error::other(e.to_string()));
        let mut reader = tokio_util::io::StreamReader::new(mapped);
        let received = spool
            .receive(
                name,
                &mut reader,
                bridge_core::ReceiveOptions {
                    max_bytes: Some(body_limit),
                    expected_size: declared_size,
                    ..Default::default()
                },
            )
            .await?;
        let mut source = bridge_core::TransferSource::new(
            received
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(name)
                .to_string(),
            received.size,
            bridge_core::SourceKind::BrowserStaged,
            Some(received.path.clone()),
            true,
            self.settings().visible_seconds.max(300),
            None,
        );
        source.reservation = Some(reservation);
        let id = self.sources.register(source);
        self.prune_sources();
        Ok(json!({
            "id": id,
            "name": received.path.file_name().and_then(|s| s.to_str()),
            "size": received.size,
            "sha256": received.sha256,
        }))
    }

    pub fn prune_sources(&self) -> usize {
        self.sources.prune()
    }

    /// Begins a bounded native staging transfer (Android SAF / iOS scoped URL
    /// shells feed chunks). Returns an opaque staging ID.
    pub fn begin_native_stage(&self, name: &str, size: u64) -> Result<String, BridgeError> {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(BridgeError::InvalidFilename);
        }
        let limits = self.storage.limits();
        if size > limits.max_file_bytes {
            return Err(BridgeError::QuotaExceeded);
        }
        // size == 0 means unknown-size provider; reserve the per-file ceiling.
        let reservation = self.storage.reserve(if size == 0 {
            limits.max_file_bytes
        } else {
            size
        })?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let part = self.config.spool_dir.join(format!(".native-stage-{id}"));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)?;
        self.native_stages.lock().unwrap().insert(
            id.clone(),
            NativeStage {
                name: name.to_string(),
                size,
                written: 0,
                part,
                hasher: sha2::Sha256::new(),
                reservation,
            },
        );
        Ok(id)
    }

    /// Appends one bounded chunk; rejects overflowing data.
    pub fn append_native_stage(&self, id: &str, chunk: &[u8]) -> Result<(), BridgeError> {
        use std::io::Write;
        let mut stages = self.native_stages.lock().unwrap();
        let stage = stages.get_mut(id).ok_or(BridgeError::InvalidFilename)?;
        let ceiling = if stage.size == 0 {
            self.storage.limits().max_file_bytes.min(stage.reservation.size())
        } else {
            stage.size
        };
        let written = stage.written.saturating_add(chunk.len() as u64);
        if written > ceiling {
            return Err(BridgeError::Protocol(format!(
                "quota exceeded after {} bytes written",
                stage.written
            )));
        }
        let mut file = std::fs::OpenOptions::new().append(true).open(&stage.part)?;
        file.write_all(chunk)?;
        stage.hasher.update(chunk);
        stage.written += chunk.len() as u64;
        Ok(())
    }

    /// Finalizes a staged native source and returns its opaque source ID.
    pub fn finish_native_stage(&self, id: &str) -> Result<String, BridgeError> {
        let stage = self
            .native_stages
            .lock()
            .unwrap()
            .remove(id)
            .ok_or(BridgeError::InvalidFilename)?;
        if stage.size > 0 && stage.written != stage.size {
            return Err(BridgeError::Protocol(format!(
                "native staging size mismatch: expected {}, wrote {}",
                stage.size, stage.written
            )));
        }
        stage.reservation.shrink_to(stage.written.max(1))?;
        let target =
            bridge_core::Spool::new(self.config.share_dir.clone()).publish(&stage.part, &stage.name)?;
        // Use the actual disambiguated filename: duplicate names must resolve
        // to this job's bytes, never to the first file's path.
        let actual_name = target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&stage.name)
            .to_string();
        let mut source = bridge_core::TransferSource::new(
            actual_name,
            stage.written,
            bridge_core::SourceKind::ContentUri,
            Some(target),
            true,
            self.settings().visible_seconds.max(300),
            Some(format!("native-stage:{id}")),
        );
        // Reservation is an Arc-backed shared lease; cloning keeps the budget
        // held by the source after the staging record (and its Drop) is gone.
        source.reservation = Some(stage.reservation.clone());
        let id = self.sources.register(source);
        self.emit("source_staged", json!({ "id": id }));
        Ok(id)
    }

    /// Aborts an in-flight native stage, releasing quota and partial bytes.
    pub fn abort_native_stage(&self, id: &str) -> bool {
        let removed = self.native_stages.lock().unwrap().remove(id);
        removed.is_some()
    }

    /// Handles only paths returned directly by a native picker.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub async fn pick_sources(&self, folder: bool) -> Result<Vec<String>, BridgeError> {
        let mut files = Vec::new();
        let paths = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Ok(Vec::new()),
            selection = bridge_platform::picker::choose_files(folder) => selection?,
        };
        for path in paths {
            if folder {
                let app = self.clone();
                let id = tokio::task::spawn_blocking(move || crate::archive::register_folder(&app, &path))
                    .await.map_err(|err| BridgeError::Protocol(err.to_string()))??;
                return Ok(vec![id]);
            }
            let path = path.canonicalize()?;
            let meta = path.metadata()?;
            if !meta.is_file() { return Err(BridgeError::InvalidFilename); }
            files.push(bridge_core::TransferSource::new(
                bridge_core::source::path_name(&path), meta.len(), bridge_core::SourceKind::FilePath,
                Some(path), false, self.settings().visible_seconds.max(300), None,
            ));
        }
        Ok(files.into_iter().map(|source| self.sources.register(source)).collect())
    }

    /// Hands selected files to the OS share sheet. This is a system handoff,
    /// never a claim that DropBridge performed an AirDrop protocol transfer.
    pub async fn system_share(&self, requested: &[PathBuf], source_ids: &[String]) -> Result<Value, BridgeError> {
        self.system_share_with(requested, source_ids, |files, shutdown| {
            bridge_platform::handoff::share(files, shutdown.cancelled_owned())
        }).await
    }

    async fn system_share_with<F, Fut>(
        &self,
        requested: &[PathBuf],
        source_ids: &[String],
        handoff: F,
    ) -> Result<Value, BridgeError>
    where
        F: FnOnce(Vec<PathBuf>, CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<bridge_platform::handoff::ShareOutcome, BridgeError>>
            + Send + 'static,
    {
        if requested.is_empty() && source_ids.is_empty() {
            return Err(BridgeError::InvalidFilename);
        }
        let active = self.system_sharing.clone().try_lock_owned()
            .map_err(|_| BridgeError::Protocol("已有系統分享正在進行".into()))?;
        if self.shutdown.is_cancelled() {
            return Err(BridgeError::NoRoute);
        }
        let root = self
            .config
            .share_dir
            .canonicalize()
            .map_err(|_| BridgeError::InvalidFilename)?;
        let leases = source_ids.iter()
            .map(|id| SourceLease::acquire(self.sources.clone(), id))
            .collect::<Result<Vec<_>, _>>()?;
        let mut files = source_ids.iter().map(|id| self.sources.path(id)).collect::<Result<Vec<_>, _>>()?;
        for requested in requested {
            let canonical = requested
                .canonicalize()
                .map_err(|_| BridgeError::InvalidFilename)?;
            if !canonical.starts_with(&root) || !canonical.is_file() {
                return Err(BridgeError::InvalidFilename);
            }
            files.push(canonical);
        }

        let names = files.iter().filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let app = self.clone();
        tokio::spawn(async move {
            let result = handoff(files, app.shutdown.clone()).await;
            drop(leases);
            use bridge_platform::handoff::ShareOutcome;
            let view = match result? {
                ShareOutcome::HandedOff => json!({"result":"SYSTEM_HANDOFF","outcome":"UNKNOWN_OUTCOME"}),
                ShareOutcome::Cancelled => json!({"result":"CANCELLED","outcome":"CANCELLED"}),
            };
            let mut event = view.clone();
            event["files"] = json!(names);
            app.emit("system_handoff", event);
            drop(active);
            Ok(view)
        }).await.map_err(|error| BridgeError::Protocol(error.to_string()))?
    }
    #[cfg(feature = "obex-bluez")]
    pub fn spawn_obex_receive(&self) {
        let app = self.clone();
        tokio::spawn(async move {
            let (requests, mut rx) = tokio::sync::mpsc::channel(8);
            let (events, mut event_rx) = tokio::sync::mpsc::channel(32);
            match bridge_adapters::obex_bluez::register_receive_agent(requests, events).await {
                Ok(handle) => {
                    *app.obex_agent.lock().unwrap() = Some(handle);
                    app.emit("obex_agent_registered", json!({}));
                }
                Err(error) => {
                    app.emit("obex_agent_failed", json!({ "reason": error.to_string() }));
                    return;
                }
            }

            // Terminal/progress events from the real BlueZ transfer observer.
            let event_app = app.clone();
            tokio::spawn(async move {
                use bridge_adapters::obex_bluez::ReceiveEvent;
                while let Some(event) = event_rx.recv().await {
                    match event {
                        ReceiveEvent::Progress { id, bytes } => {
                            let job_id = event_app.obex_receives.lock().unwrap().get(&id).map(|job| job.job_id);
                            if let Some(job_id) = job_id {
                                if let Some(view) = event_app.transfers.lock().unwrap().incoming.get_mut(&job_id) {
                                    view["bytes"] = json!(bytes);
                                }
                                event_app.emit("transfer_progress", json!({"id":job_id,"bytes":bytes}));
                            }
                        }
                        ReceiveEvent::CancellationFailed { id, detail } => {
                            let job_id = event_app.obex_receives.lock().unwrap().get(&id).map(|job| job.job_id);
                            if let Some(job_id) = job_id {
                                if let Some(view) = event_app.transfers.lock().unwrap().incoming.get_mut(&job_id) {
                                    view["state"] = json!("receiving");
                                    view["detail"] = json!(format!("無法取消 OBEX：{detail}"));
                                }
                                event_app.emit("transfer_progress", json!({"id":job_id,"detail":detail}));
                            }
                        }
                        ReceiveEvent::RequestCancelled { id } => {
                            event_app.finish_consent(&id, "cancelled").await;
                            event_app.finish_obex_receive(&id, bridge_adapters::obex_bluez::TransferState::Cancelled, 0).await;
                        }
                        ReceiveEvent::Terminal { id, state, bytes } => {
                            event_app.finish_obex_receive(&id, state, bytes).await;
                        }
                    }
                }
            });

            while let Some(request) = rx.recv().await {
                let app = app.clone();
                tokio::spawn(async move {
                    let id = request.id.clone();
                    let (decision_tx, decision_rx) = oneshot::channel::<bool>();
                    let offer = PendingConsent {
                        session_id: id.clone(),
                        sender: request.sender.clone(),
                        files: vec![request.filename.clone()],
                        total_bytes: request.size,
                        expires_at: now_secs() + 30,
                        decision: "pending".into(),
                    };
                    if !app.request_consent(offer, decision_tx) { let _ = request.decision.send(None); return; }

                    let accepted = tokio::select! {
                        biased;
                        _ = request.cancel.cancelled() => false,
                        result = decision_rx => result.unwrap_or(false),
                    };
                    if !accepted {
                        app.finish_consent(&id, "cancelled").await;
                        let _ = request.decision.send(None);
                        return;
                    }

                    let limits = app.storage.limits();
                    let reserve_size = if request.size == 0 {
                        limits.max_file_bytes
                    } else {
                        request.size
                    };
                    let reservation = match app.storage.reserve(reserve_size) {
                        Ok(reservation) => reservation,
                        Err(error) => {
                            app.emit("obex_receive_failed", json!({"sessionId":id,"detail":error.to_string()}));
                            let _ = request.decision.send(None);
                            return;
                        }
                    };
                    let temp = match tempfile::Builder::new().prefix(".obex-").suffix(".part").tempfile_in(&app.config.spool_dir) {
                        Ok(file) => file.into_temp_path(),
                        Err(error) => {
                            app.emit("obex_receive_failed", json!({"sessionId":id,"detail":error.to_string()}));
                            let _ = request.decision.send(None);
                            return;
                        }
                    };
                    let path = temp.to_path_buf();
                    let job_id = Uuid::new_v4();
                    let state = ObexReceiveState {
                        job_id, reservation, temp, cancel: request.cancel.clone(),
                        size: request.size, filename: request.filename.clone(), sender: request.sender.clone(),
                    };
                    let view = json!({"id":job_id,"sessionId":id,"protocol":"obex","direction":"incoming",
                        "state":"receiving","canCancel":true,"detail":request.filename,
                        "size":request.size,"bytes":0,"files":[]});
                    {
                        let mut receives = app.obex_receives.lock().unwrap();
                        receives.insert(id.clone(), state);
                        app.transfers.lock().unwrap().incoming.insert(job_id, view.clone());
                        app.emit("transfer_started", view);
                    }
                    if request.decision.send(Some(path)).is_err() {
                        app.finish_obex_receive(&id, bridge_adapters::obex_bluez::TransferState::Cancelled, 0).await;
                    }
                });
            }
        });
    }

    /// Finalizes a real OBEX receive using only terminal protocol evidence.
    #[cfg(feature = "obex-bluez")]
    async fn finish_obex_receive(
        &self,
        id: &str,
        state: bridge_adapters::obex_bluez::TransferState,
        bytes: u64,
    ) {
        use bridge_adapters::obex_bluez::TransferState;
        let job = self.obex_receives.lock().unwrap().remove(id);
        let Some(mut job) = job else { return };
        job.cancel.cancel();
        let mut view = match state {
            TransferState::Complete => match self.publish_obex_file(&job).await {
                Ok(file) => {
                    job.temp.disable_cleanup(true);
                    json!({"state":"completed","bytes":file["bytes"],"files":[file]})
                }
                Err(error) => json!({"state":"failed","detail":error.to_string(),"bytes":bytes}),
            },
            TransferState::Cancelled => json!({"state":"cancelled","bytes":bytes}),
            _ => json!({"state":"failed","detail":format!("BlueZ: {state:?}"),"bytes":bytes}),
        };
        view["id"] = json!(job.job_id);
        view["sessionId"] = json!(id);
        view["protocol"] = json!("obex");
        view["direction"] = json!("incoming");
        view["sender"] = json!(job.sender);
        view["size"] = if job.size == 0 && view["state"] == "completed" { view["bytes"].clone() } else { json!(job.size) };
        if view.get("files").is_none() { view["files"] = json!([]); }
        {
            let mut jobs = self.transfers.lock().unwrap();
            jobs.incoming.remove(&job.job_id);
            if jobs.history.len() == 200 { jobs.history.pop_front(); }
            jobs.history.push_back((job.job_id, view.clone()));
        }
        drop(job);
        self.emit("transfer_finished", view);
    }

    #[cfg(feature = "obex-bluez")]
    async fn publish_obex_file(&self, job: &ObexReceiveState) -> Result<Value, BridgeError> {
        let actual = tokio::fs::metadata(&job.temp).await?.len();
        if job.size > 0 && actual != job.size {
            return Err(BridgeError::Protocol(format!("OBEX size mismatch: expected {}, got {}", job.size, actual)));
        }
        if actual > job.reservation.size() {
            return Err(BridgeError::QuotaExceeded);
        }
        let mut file = tokio::fs::File::open(&job.temp).await?;
        let mut buffer = vec![0u8; 128 * 1024];
        let mut hasher = Sha256::new();
        loop {
            let n = file.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
        }
        drop(file);
        let target =
            bridge_core::Spool::new(self.config.spool_dir.clone()).publish(&job.temp, &job.filename)?;
        let sha256 = hex::encode(hasher.finalize());
        Ok(json!({"name":target.file_name().and_then(|s| s.to_str()),"state":"completed","bytes":actual,"sha256":sha256}))
    }

    /// Sends an already-authorized source via Linux BlueZ OBEX OPP.
    #[cfg(feature = "obex-bluez")]
    pub async fn obex_push(
        &self,
        source_id: &str,
        address: &str,
    ) -> Result<bridge_adapters::obex_bluez::TransferState, BridgeError> {
        let source = SourceLease::acquire(self.sources.clone(), source_id)?;
        let path = self.sources.path(source_id)?;
        let cancel = self.shutdown.child_token();
        let _cancel_on_disconnect = cancel.clone().drop_guard();
        let app = self.clone();
        let sid = source_id.to_string();
        let address = address.to_owned();
        // A disconnected management request signals cancellation. The worker
        // still owns the source until BlueZ finishes or removes the session.
        tokio::spawn(async move {
            let progress = |bytes| {
                app.emit("obex_progress", json!({"sourceId":sid,"bytes":bytes}));
            };
            let outcome = bridge_adapters::obex_bluez::push_file_on_radio(
                &address, &path, cancel, progress, Some(&app.radio),
            ).await;
            drop(source);
            app.prune_sources();
            outcome
        }).await.map_err(|error| BridgeError::Protocol(format!("OBEX worker: {error}")))?
    }

    /// Starts the optional Quick Share engine. Never called by the default
    /// release; GPL-3.0 distribution authorisation is still pending.
    #[cfg(feature = "quickshare")]
    pub async fn start_quickshare(&self) -> Result<(), BridgeError> {
        let app = self.clone();
        // An HTTP disconnect must not drop a partially initialized engine.
        tokio::spawn(async move { app.start_quickshare_owned().await })
            .await
            .map_err(|error| BridgeError::Protocol(format!("Quick Share start task: {error}")))?
    }

    #[cfg(feature = "quickshare")]
    async fn start_quickshare_owned(&self) -> Result<(), BridgeError> {
        use bridge_adapters::quickshare::{QsReceiveRequest, QuickShareEngine};
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let mut slot = tokio::time::timeout_at(deadline, self.qs_engine.lock())
            .await
            .map_err(|_| BridgeError::Protocol("Quick Share start timed out waiting for the engine".into()))?;
        if self.shutdown.is_cancelled() {
            return Err(BridgeError::Protocol("runtime is stopping".into()));
        }
        if let Some(run) = self.qs_run.lock().unwrap().as_ref() {
            return if run.state() == "running" {
                Ok(())
            } else {
                Err(BridgeError::Protocol("Quick Share cleanup is pending; retry Stop before starting".into()))
            };
        }
        let engine = QuickShareEngine::new(
            self.config.spool_dir.join(".quickshare-incoming"),
            self.settings().device_name,
        )?;
        let run = QuickShareRun::new(&self.shutdown);
        let cancel = run.cancel.clone();
        *self.qs_run.lock().unwrap() = Some(run.clone());
        let engine = slot.insert(engine);
        self.emit("quickshare_state_changed", json!({ "state": "starting" }));

        let initialization = engine.initialize(&cancel, deadline).await;
        if initialization.is_err() || cancel.is_cancelled() {
            let error = initialization.err().unwrap_or_else(|| {
                BridgeError::Protocol("Quick Share start cancelled".into())
            });
            cancel.cancel();
            self.emit("quickshare_state_changed", json!({ "state": "stopping" }));
            let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
            return match self.finish_quickshare_stop(&mut slot, &run, deadline).await {
                Ok(()) => Err(error),
                Err(rollback) => Err(BridgeError::Protocol(format!("{error}; rollback pending: {rollback}"))),
            };
        }

        // Upstream auto-accept is replaced by the shared consent map.
        let (requests, mut request_rx) = mpsc::channel::<QsReceiveRequest>(8);
        engine.spawn_consent_gate(&run.tasks, requests, cancel.clone());
        let state_rx = engine.subscribe();

        // Progress and terminal events come from the real engine stream.
        let watch_app = self.clone();
        let upstream_stopped = run.upstream_stopped.clone();
        run.tasks.spawn(async move {
            use bridge_adapters::quickshare::{progress_state, inbound_terminal_outcome};
            let mut rx = state_rx;
            loop {
                let message = tokio::select! {
                    biased;
                    message = rx.recv() => match message {
                        Ok(message) => message,
                        Err(broadcast::error::RecvError::Closed) => break,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    },
                    _ = upstream_stopped.cancelled() => break,
                };
                if let Some(label) = progress_state(&message) {
                    watch_app.emit(
                        "quickshare_progress",
                        json!({ "id": message.id, "state": label }),
                    );
                }
                if let Some(bytes) = bridge_adapters::quickshare::inbound_ack_bytes(&message) {
                    let id = watch_app.qs_receives.lock().unwrap().get(&message.id).map(|job| job.job_id);
                    if let Some(id) = id {
                        let mut jobs = watch_app.transfers.lock().unwrap();
                        if let Some(view) = jobs.incoming.get_mut(&id) {
                            view["bytes"] = json!(bytes);
                            watch_app.emit("transfer_progress", json!({"id":id,"bytes":bytes}));
                        }
                    }
                }
                if let Some(outcome) = inbound_terminal_outcome(&message) {
                    watch_app.finish_consent(&message.id, "cancelled").await;
                    watch_app.finish_qs_receive(&message.id, outcome).await;
                }
            }
        });

        // Consent correlation: one shared pending map, nothing accepted implicitly.
        let consent_app = self.clone();
        let consent_cancel = cancel.clone();
        run.tasks.spawn(async move {
            loop {
                let request = tokio::select! {
                    biased;
                    _ = consent_cancel.cancelled() => break,
                    request = request_rx.recv() => request,
                };
                let Some(mut request) = request else { break; };
                if request.decision.is_closed() { continue; }
                let id = request.id.clone();
                let (decision_tx, decision_rx) = oneshot::channel::<bool>();
                let incoming = consent_app.config.spool_dir.join(".quickshare-incoming");
                let mut paths = std::collections::HashSet::new();
                if request.files.iter().any(|(name, path)| {
                    path.parent() != Some(incoming.as_path()) || !paths.insert(path) ||
                        bridge_core::Spool::new(consent_app.config.spool_dir.clone()).safe_target(name).is_err()
                }) {
                    let _ = request.decision.send(false);
                    continue;
                }
                let offer = PendingConsent {
                    session_id: id.clone(),
                    sender: "Quick Share".into(),
                    files: request.files.iter().map(|(name, _)| name.clone()).collect(),
                    total_bytes: request.size,
                    expires_at: now_secs() + 30,
                    decision: "pending".into(),
                };
                if !consent_app.request_consent(offer, decision_tx) { let _ = request.decision.send(false); continue; }
                let accepted = tokio::select! {
                    biased;
                    _ = consent_cancel.cancelled() => {
                        consent_app.finish_consent(&id, "cancelled").await;
                        false
                    }
                    _ = request.decision.closed() => {
                        consent_app.finish_consent(&id, "cancelled").await;
                        false
                    }
                    result = decision_rx => result.unwrap_or(false),
                };
                if accepted {
                    let limits = consent_app.storage.limits();
                    let reserve = if request.size == 0 {
                        limits.max_file_bytes
                    } else {
                        request.size
                    };
                    let job_id = Uuid::new_v4();
                    match consent_app.storage.reserve(reserve) {
                        Ok(reservation) => {
                            let mut active = consent_app.qs_receives.lock().unwrap();
                            if active.contains_key(&id) {
                                let _ = request.decision.send(false);
                                continue;
                            }
                            let files: Vec<_> = request.files.iter().map(|(name, _)|
                                json!({"name":name,"state":"approved"})).collect();
                            // RQS later opens these exact paths with File::create. Claim them
                            // before granting consent so colliding offers cannot truncate them.
                            let claimed = request.files.into_iter().map(|(name, path)| {
                                std::fs::File::create_new(&path)?;
                                Ok((name, tempfile::TempPath::try_from_path(path)?))
                            }).collect::<std::io::Result<Vec<_>>>();
                            let claimed = match claimed {
                                Ok(files) => files,
                                Err(error) => {
                                    consent_app.emit("quickshare_receive_error", json!({"id":id,"detail":error.to_string()}));
                                    let _ = request.decision.send(false);
                                    continue;
                                }
                            };
                            active.insert(
                                id.clone(),
                                QsReceiveState {
                                    job_id,
                                    reservation,
                                    files: claimed,
                                    size: request.size,
                                    sender: "Quick Share".into(),
                                },
                            );
                            if request.decision.send(true).is_err() {
                                active.remove(&id);
                                continue;
                            } else {
                                let view = json!({"id":job_id,"sessionId":id,"direction":"incoming",
                                    "protocol":"quickshare","state":"receiving","files":files,"size":request.size,
                                    "bytes":0,"detail":"Quick Share"});
                                consent_app.transfers.lock().unwrap().incoming.insert(job_id, view);
                                consent_app.emit("transfer_started", json!({"id":job_id,"direction":"incoming"}));
                            }
                        }
                        Err(_) => {
                            let _ = request.decision.send(false);
                            continue;
                        }
                    }
                    if request.accept_dispatched.await.is_err() {
                        let abandoned = {
                            let mut active = consent_app.qs_receives.lock().unwrap();
                            if active.get(&id).is_some_and(|job| job.job_id == job_id) {
                                active.remove(&id)
                            } else { None }
                        };
                        if let Some(job) = abandoned {
                            consent_app.record_qs_result(&id, job, bridge_adapters::quickshare::QsOutcome::Cancelled).await;
                        }
                    }
                } else {
                    consent_app.finish_consent(&id, "cancelled").await;
                    let _ = request.decision.send(false);
                }
            }
        });

        // Discovery: real engine endpoints become bounded-TTL registry entries.
        let discover_app = self.clone();
        let discover_cancel = cancel.clone();
        run.tasks.spawn(async move {
            loop {
                let endpoint = tokio::select! {
                    biased;
                    _ = discover_cancel.cancelled() => break,
                    endpoint = async {
                        let mut guard = discover_app.qs_engine.lock().await;
                        match guard.as_mut() {
                            Some(engine) => engine.next_endpoint(Duration::from_secs(1)).await,
                            None => None,
                        }
                    } => endpoint,
                };
                if let Some(endpoint) = endpoint {
                    discover_app.observe_quickshare(endpoint);
                }
            }
        });
        {
            let mut current = self.qs_run.lock().unwrap();
            if !cancel.is_cancelled() {
                current.as_mut().expect("engine slot owns the active run").ready = true;
                self.emit("quickshare_started", json!({}));
                return Ok(());
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        self.finish_quickshare_stop(&mut slot, &run, deadline).await?;
        Err(BridgeError::Protocol("Quick Share start cancelled".into()))
    }

    #[cfg(feature = "quickshare")]
    fn observe_quickshare(&self, endpoint: bridge_adapters::quickshare::EndpointInfo) {
        use bridge_core::{DiscoverySource, EvidenceLevel, Observation};
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

        let mut key = bridge_adapters::quickshare::endpoint_key(&endpoint, 0);
        let id = key.service_instance.clone();
        let mut peers = self.qs_endpoints.lock().unwrap();
        // Pinned RQS removes a service with just its ID. Its BLE ID is
        // derived from a display name and cannot identify a LAN recipient.
        if endpoint.present != Some(true) || endpoint.ble_addr.is_some()
            || endpoint.id.is_empty() || endpoint.fullname.is_empty() || key.port == 0
            || !key.address.parse::<std::net::IpAddr>().is_ok_and(|ip| !ip.is_unspecified() && !ip.is_multicast())
        {
            if let Some(old) = peers.remove(&id) {
                self.registry.remove(&old.key);
                drop(peers);
                self.emit("quickshare_endpoint", json!({"id": id}));
            }
            return;
        }

        let now = now_secs();
        let mut changed = true;
        if let Some(old) = peers.get(&id) {
            key.epoch = old.key.epoch;
            if key == old.key && endpoint.fullname == old.info.fullname
                && self.registry.resolve(&key, now).is_ok() {
                changed = old.info.name != endpoint.name;
            } else {
                self.registry.remove(&old.key);
                key.epoch = 0;
            }
        }
        if key.epoch == 0 {
            key.epoch = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
        }
        self.registry.upsert(Observation {
            key: key.clone(), source: DiscoverySource::Mdns, observed_at: now,
            expires_at: now + 30, evidence: EvidenceLevel::Resolved, rssi_hint: None,
        }, bridge_adapters::quickshare::capability());
        peers.insert(id.clone(), QsEndpointState { info: endpoint, key });
        drop(peers);
        if changed {
            self.emit("quickshare_endpoint", json!({"id": id}));
        }
    }

    #[cfg(feature = "quickshare")]
    async fn finish_qs_receive(&self, id: &str, outcome: bridge_adapters::quickshare::QsOutcome) {
        let job = self.qs_receives.lock().unwrap().remove(id);
        if let Some(job) = job { self.record_qs_result(id, job, outcome).await; }
    }

    #[cfg(feature = "quickshare")]
    async fn record_qs_result(&self, id: &str, job: QsReceiveState, outcome: bridge_adapters::quickshare::QsOutcome) {
        use bridge_adapters::quickshare::{finalize_received_files, QsOutcome};
        let mut view = match outcome {
            QsOutcome::Finished => {
                let incoming = self.config.spool_dir.join(".quickshare-incoming");
                let spool = bridge_core::Spool::new(self.config.spool_dir.clone());
                let expected = job.size;
                let result = tokio::task::spawn_blocking(move || -> Result<Value, BridgeError> {
                    let mut names = Vec::with_capacity(job.files.len());
                    for (_, path) in &job.files {
                        if !std::fs::symlink_metadata(path)?.is_file() { return Err(BridgeError::InvalidFilename); }
                        names.push(path.file_name().and_then(|name| name.to_str())
                            .ok_or(BridgeError::InvalidFilename)?.to_owned());
                    }
                    let records = finalize_received_files(&incoming, &names)?;
                    let total: u64 = records.iter().map(|file| file.size).sum();
                    if expected != total {
                        return Err(BridgeError::Protocol(format!("Quick Share size mismatch: expected {expected}, got {total}")));
                    }
                    let mut files = Vec::new();
                    let mut completed = 0;
                    let mut bytes = 0;
                    for ((name, mut path), record) in job.files.into_iter().zip(records) {
                        match spool.publish(&path, &name) {
                            Ok(target) => {
                                path.disable_cleanup(true);
                                completed += 1;
                                bytes += record.size;
                                files.push(json!({"name":target.file_name().and_then(|part| part.to_str()), "bytes":record.size,
                                    "sha256":record.sha256,"state":"completed"}));
                            }
                            Err(error) => files.push(json!({"name":name,"state":"failed","detail":error.to_string()})),
                        }
                    }
                    let state = if completed == files.len() { "completed" } else if completed == 0 { "failed" } else { "partial" };
                    Ok(json!({"state":state,"files":files,"bytes":bytes,"sender":job.sender}))
                }).await;
                match result {
                    Ok(Ok(view)) => view,
                    Ok(Err(error)) => json!({"state":"failed","detail":error.to_string()}),
                    Err(error) => json!({"state":"failed","detail":error.to_string()}),
                }
            }
            QsOutcome::Cancelled => json!({"state":"cancelled"}),
            QsOutcome::Rejected => json!({"state":"rejected"}),
            QsOutcome::Disconnected => json!({"state":"failed","detail":"Quick Share disconnected"}),
            QsOutcome::Failed(detail) => json!({"state":"failed","detail":detail}),
        };
        view["id"] = json!(job.job_id);
        view["sessionId"] = json!(id);
        view["direction"] = json!("incoming");
        view["protocol"] = json!("quickshare");
        view["size"] = json!(job.size);
        if view.get("bytes").is_none() { view["bytes"] = json!(0); }
        if view.get("files").is_none() { view["files"] = json!([]); }
        if view.get("detail").is_none() { view["detail"] = json!("Quick Share"); }
        {
            let mut jobs = self.transfers.lock().unwrap();
            if jobs.history.len() == 200 { jobs.history.pop_front(); }
            jobs.incoming.remove(&job.job_id);
            jobs.history.push_back((job.job_id, view.clone()));
        }
        self.emit("transfer_finished", view);
        drop(job.reservation);
    }

    #[cfg(feature = "quickshare")]
    pub async fn stop_quickshare(&self) -> Result<(), BridgeError> {
        let app = self.clone();
        tokio::spawn(async move { app.stop_quickshare_owned(Duration::from_secs(15)).await })
            .await
            .map_err(|error| BridgeError::Protocol(format!("Quick Share stop task: {error}")))?
    }

    #[cfg(feature = "quickshare")]
    async fn stop_quickshare_owned(&self, budget: Duration) -> Result<(), BridgeError> {
        let deadline = tokio::time::Instant::now() + budget;
        let target = {
            let current = self.qs_run.lock().unwrap();
            let Some(run) = current.as_ref() else { return Ok(()) };
            run.cancel.cancel();
            self.emit("quickshare_state_changed", json!({ "state": "stopping" }));
            run.id
        };
        let mut slot = tokio::time::timeout_at(deadline, self.qs_engine.lock())
            .await
            .map_err(|_| BridgeError::Protocol("Quick Share stop timed out waiting for the engine".into()))?;
        let run = self.qs_run.lock().unwrap().clone();
        let Some(run) = run else { return Ok(()) };
        // A stop already waiting for an older generation must not stop its replacement.
        if target != run.id {
            return Ok(());
        }
        run.cancel.cancel();
        self.finish_quickshare_stop(&mut slot, &run, deadline).await
    }

    #[cfg(feature = "quickshare")]
    async fn finish_quickshare_stop(
        &self,
        slot: &mut Option<bridge_adapters::quickshare::QuickShareEngine>,
        run: &QuickShareRun,
        deadline: tokio::time::Instant,
    ) -> Result<(), BridgeError> {
        run.tasks.close();
        if let Some(engine) = slot.as_mut() {
            engine.stop(deadline).await?;
        }
        run.upstream_stopped.cancel();
        tokio::time::timeout_at(deadline, run.tasks.wait())
            .await
            .map_err(|_| BridgeError::Protocol("Quick Share stop timed out draining application work".into()))?;
        {
            for (_, peer) in self.qs_endpoints.lock().unwrap().drain() {
                self.registry.remove(&peer.key);
            }
        }
        let ids: Vec<_> = self.qs_receives.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.finish_qs_receive(&id, bridge_adapters::quickshare::QsOutcome::Cancelled).await;
        }
        *slot = None;
        *self.qs_run.lock().unwrap() = None;
        self.emit("quickshare_stopped", json!({}));
        Ok(())
    }

    #[cfg(feature = "quickshare")]
    pub fn quickshare_status(&self) -> Value {
        let state = self.qs_run.lock().unwrap().as_ref().map_or("stopped", QuickShareRun::state);
        let running = state == "running";
        let peers: Vec<Value> = self
            .qs_endpoints
            .lock()
            .unwrap()
            .values()
            .filter(|peer| running && self.registry.resolve(&peer.key, now_secs()).is_ok())
            .map(|state| {
                json!({
                    "id": state.key.service_instance,
                    "name": state.info.name,
                    "address": state.key.address,
                    "port": state.key.port,
                    "epoch": state.key.epoch,
                })
            })
            .collect();
        json!({
            "running": running,
            "state": state,
            "peers": peers,
            "activeReceives": self.qs_receives.lock().unwrap().len(),
        })
    }

    #[cfg(feature = "quickshare")]
    pub async fn quickshare_send(
        &self,
        endpoint_id: &str,
        expected: &EndpointKey,
        source_ids: Vec<String>,
    ) -> Result<Value, BridgeError> {
        use bridge_adapters::quickshare::QsOutcome;
        if source_ids.is_empty() || source_ids.len() > 64 {
            return Err(BridgeError::InvalidFilename);
        }
        let (cancel, run_cancel, upstream_stopped, tracked) = {
            let current = self.qs_run.lock().unwrap();
            let run = current.as_ref().filter(|run| run.state() == "running").ok_or(BridgeError::NoRoute)?;
            (run.cancel.child_token(), run.cancel.clone(), run.upstream_stopped.clone(), run.tasks.token())
        };
        let (info, key) = {
            let map = self.qs_endpoints.lock().unwrap();
            let state = map.get(endpoint_id).ok_or(BridgeError::NoRoute)?;
            (state.info.clone(), state.key.clone())
        };
        if expected != &key {
            return Err(BridgeError::NoRoute);
        }
        let mut paths = Vec::with_capacity(source_ids.len());
        let mut size = 0u64;
        for id in &source_ids {
            let path = self.sources.path(id)?;
            let metadata = path.metadata()?;
            if !metadata.is_file() {
                return Err(BridgeError::InvalidFilename);
            }
            size = size.checked_add(metadata.len()).ok_or(BridgeError::QuotaExceeded)?;
            paths.push(path);
        }
        self.file_route(&key, size)?;
        let leases = source_ids.iter()
            .map(|id| SourceLease::acquire(self.sources.clone(), id))
            .collect::<Result<Vec<_>, _>>()?;
        let id = Uuid::new_v4();
        let status = Arc::new(Mutex::new(TransferStatus {
            id, state: "local_authorized".into(), bytes: 0, size, detail: "Quick Share".into(),
        }));
        self.transfers.lock().unwrap().active.insert(id, TransferRuntime {
            status: status.clone(), cancel: cancel.clone(), protocol: Protocol::QuickShare,
            local_send: None, started_at: None,
        });
        self.emit("transfer_prepared", json!({ "id": id, "protocol": "QuickShare" }));
        let app = self.clone();
        let engine = self.qs_engine.clone();
        tokio::spawn(async move {
            let _tracked = tracked;
            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => Ok(QsOutcome::Cancelled),
                guard = engine.lock() => match guard.as_ref() {
                    Some(engine) if app.file_route(&key, size).is_ok() => {
                        app.mark_transfer_started(id);
                        let mut last_emitted = 0;
                        engine.send_files(info, &paths, cancel.clone(), |state, sent_bytes| {
                            let mut view = status.lock().unwrap();
                            let detail = format!("Quick Share · {state:?}");
                            let state_changed = view.detail != detail;
                            if state_changed { view.detail = detail; }
                            if let Some(bytes) = sent_bytes {
                                view.bytes = view.bytes.max(bytes.min(view.size));
                            }
                            let bytes = view.bytes;
                            drop(view);
                            if state_changed || bytes.saturating_sub(last_emitted) >= 1024 * 1024
                                || (bytes == size && bytes != last_emitted)
                            {
                                last_emitted = bytes;
                                app.emit("transfer_progress", json!({ "id": id, "bytes": bytes, "protocol": "QuickShare" }));
                            }
                        }).await
                    }
                    Some(_) => Err(BridgeError::NoRoute),
                    None => Err(BridgeError::Protocol("Quick Share engine stopped".into())),
                },
            };
            // An unconfirmed result during teardown does not prove RQS has
            // stopped reading. The stop owner can now acquire the engine lock.
            if outcome.is_err() && run_cancel.is_cancelled() {
                upstream_stopped.cancelled().await;
            }
            drop(leases);
            let (state, detail) = match outcome {
                Ok(QsOutcome::Finished) => {
                    status.lock().unwrap().bytes = size;
                    ("completed", "Quick Share finished".into())
                }
                Ok(QsOutcome::Cancelled) => ("cancelled", "Quick Share cancelled".into()),
                Ok(QsOutcome::Rejected) => ("rejected", "Quick Share rejected".into()),
                Ok(QsOutcome::Disconnected) => ("failed", "Quick Share disconnected".into()),
                Ok(QsOutcome::Failed(reason)) => ("failed", reason),
                Err(error) => ("failed", error.to_string()),
            };
            app.finish_transfer(id, state, &detail);
        });
        Ok(json!({
            "id": id,
            "accepted": true,
            "endpoint": endpoint_id,
            "sources": source_ids,
        }))
    }

    /// Declares real Bluetooth Classic capability after a successful probe.
    pub fn declare_bluetooth_classic(&self) {
        self.radio.declare(
            bridge_platform::RadioKind::BluetoothClassic,
            bridge_platform::LeaseMode::Exclusive,
        );
    }

    /// Registers platform-granted content URIs (Android SAF / iOS security
    /// scoped URLs) as opaque transfer sources without copying file bytes.
    pub fn enqueue_content_uris(&self, uris: Vec<String>) -> Vec<String> {
        uris.into_iter()
            .map(|uri| {
                let name = uri.rsplit('/').next().unwrap_or("shared-file").to_string();
                let source = bridge_core::TransferSource::new(
                    name,
                    0,
                    bridge_core::SourceKind::ContentUri,
                    None,
                    false,
                    self.settings().visible_seconds.max(300),
                    Some(uri),
                );
                self.sources.register(source)
            })
            .collect()
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn update_settings(&self, next: Settings) -> Result<Settings, BridgeError> {
        let path = self.config.spool_dir.join("dropbridge-settings.json");
        let text = serde_json::to_string_pretty(&next)
            .map_err(|e| BridgeError::Protocol(e.to_string()))?;
        std::fs::write(&path, text)?;
        self.storage.update_limits(settings_to_limits(&next));
        self.emit(
            "settings_applied",
            json!({
                "deviceName": next.device_name,
                "receiveDir": next.receive_dir,
                "networkInterface": next.network_interface,
                "maxFileMb": next.max_file_mb,
            }),
        );
        *self.settings.lock().unwrap() = next.clone();
        Ok(next)
    }

    fn base_guest_config(&self) -> GuestConfig {
        GuestConfig {
            upload_dir: self.config.spool_dir.clone(),
            ttl: self.config.guest_ttl,
            storage: Some(self.storage.clone()),
            ..GuestConfig::default()
        }
    }

    fn guest_config(&self) -> Result<GuestConfig, BridgeError> {
        let mut config = self.base_guest_config();
        let name = self.settings().network_interface;
        if !name.is_empty() {
            let eligible = bridge_adapters::guest::lan_addresses();
            let address = bridge_platform::InterfaceState::snapshot().into_iter()
                .filter(|(interface, _)| interface == &name)
                .filter_map(|(_, address)| address.parse::<std::net::IpAddr>().ok())
                .find(|ip| eligible.contains(ip))
                .ok_or_else(|| BridgeError::Protocol(format!("網路介面 {name} 沒有可用的區域網路 IPv4 位址")))?;
            config.bind = SocketAddr::new(address, 0);
        }
        Ok(config)
    }

    /// Creates a short-lived, token-scoped upload invitation.
    pub async fn guest_invite(&self) -> Result<Value, BridgeError> {
        self.publish_guest(None, None).await
    }

    /// Creates a short-lived guest link for one selected file inside share_dir.
    pub async fn share_file(&self, requested: &Path) -> Result<Value, BridgeError> {
        self.share_file_with_lease(requested, None).await
    }

    pub async fn share_source(&self, id: &str) -> Result<Value, BridgeError> {
        let lease = bridge_adapters::guest::GuestSourceLease::acquire(self.sources.clone(), id)?;
        let path = self.sources.path(id)?;
        self.share_file_with_lease(&path, Some(lease)).await
    }

    async fn share_file_with_lease(
        &self,
        requested: &Path,
        lease: Option<bridge_adapters::guest::GuestSourceLease>,
    ) -> Result<Value, BridgeError> {
        let root = self
            .config
            .share_dir
            .canonicalize()
            .map_err(|_| BridgeError::InvalidFilename)?;
        let requested = if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            root.join(requested)
        };
        let canonical = requested
            .canonicalize()
            .map_err(|_| BridgeError::InvalidFilename)?;
        if (lease.is_none() && !canonical.starts_with(&root)) || !canonical.is_file() {
            return Err(BridgeError::InvalidFilename);
        }
        self.publish_guest(Some(canonical), lease).await
    }

    // Registry resolution checks the exact network generation and TTL. A live
    // LAN observation permits an offer, never proof of delivery or consent.
    fn file_route(&self, endpoint: &EndpointKey, bytes: u64) -> Result<bridge_core::Route, BridgeError> {
        let peer = self.registry.resolve(endpoint, now_secs()).map_err(|_| BridgeError::NoRoute)?;
        let resolved = !matches!(peer.observation.evidence, bridge_core::EvidenceLevel::Seen);
        bridge_core::route::select_file_route(
            vec![bridge_core::Candidate {
                endpoint: endpoint.clone(),
                capability: peer.capability,
                native_receiver_without_extra_app: endpoint.protocol == Protocol::QuickShare,
                throughput_hint: 0,
                stable_link: resolved,
                disruption_risk: 0.0,
                last_success_same_environment: false,
                same_network: resolved,
            }],
            &bridge_core::RoutePolicy::default(),
            bytes,
        ).ok_or(BridgeError::NoRoute)
    }

    /// Transfer orchestrator: endpoint revalidation -> capability gate -> route
    /// -> consent. Managers never receive arbitrary local paths from the API;
    /// callers pass a file reference that must resolve inside share_dir.
    pub fn prepare_send(
        &self,
        file: &str,
        endpoint: &EndpointKey,
        source_id: Option<String>,
    ) -> Result<Value, BridgeError> {
        self.prepare_batch(endpoint, std::iter::once((file.to_owned(), source_id)))?
            .pop().ok_or(BridgeError::InvalidFilename)
    }

    pub(crate) fn prepare_batch(
        &self,
        endpoint: &EndpointKey,
        items: impl Iterator<Item = (String, Option<String>)>,
    ) -> Result<Vec<Value>, BridgeError> {
        let mut ids = Vec::new();
        let mut jobs = Vec::new();
        for (file, source) in items {
            match self.queue_send(&file, endpoint, source) {
                Ok((id, job)) => {
                    ids.push(id);
                    jobs.push(job);
                }
                Err(error) => {
                    for id in ids {
                        self.cancel_transfer(id);
                    }
                    return Err(error);
                }
            }
        }
        let mut transfers = self.transfers.lock().unwrap();
        if ids.is_empty() || self.shutdown.is_cancelled() || ids.iter().any(|id|
            transfers.active.get(id).is_none_or(|job| job.cancel.is_cancelled())) {
            drop(transfers);
            for id in ids { self.cancel_transfer(id); }
            return Err(BridgeError::NoRoute);
        }
        let cancel = self.shutdown.child_token();
        let mut work = Vec::new();
        for id in ids {
            let job = transfers.active.get_mut(&id).unwrap();
            job.cancel = cancel.clone();
            work.push((id, job.local_send.take().unwrap(), job.status.clone()));
        }
        while let Some(result) = transfers.outbound.try_join_next() {
            if let Err(error) = result { tracing::error!(%error, "LocalSend worker failed"); }
        }
        let app = self.clone();
        transfers.outbound.spawn(async move {
            let result = app.run_batch(&work, cancel.clone()).await;
            let ids: Vec<_> = work.iter().map(|(id, _, _)| *id).collect();
            drop(work);
            if let Err(error) = result {
                let state = if cancel.is_cancelled() { "cancelled" } else { "failed" };
                for id in ids { app.finish_transfer(id, state, &error.to_string()); }
            }
            app.prune_sources();
        });
        Ok(jobs)
    }

    fn queue_send(
        &self, file: &str, endpoint: &EndpointKey, source_id: Option<String>,
    ) -> Result<(Uuid, Value), BridgeError> {
        let lease = source_id.as_deref()
            .map(|id| SourceLease::acquire(self.sources.clone(), id)).transpose()?;
        let root = self
            .config
            .share_dir
            .canonicalize()
            .map_err(|_| BridgeError::InvalidFilename)?;
        // Resolve the exact staged/native source path. Never rebuild a path
        // from the display filename (duplicates would resolve to the wrong
        // file). Plain file references remain limited to the shared folder.
        let canonical = match &source_id {
            Some(id) => self.sources.path(id)?,
            None => root.join(file),
        };
        let canonical = canonical
            .canonicalize()
            .map_err(|_| BridgeError::InvalidFilename)?;
        if (source_id.is_none() && !canonical.starts_with(&root)) || !canonical.is_file() {
            return Err(BridgeError::InvalidFilename);
        }
        if endpoint.protocol != Protocol::LocalSend {
            return Err(BridgeError::NoRoute);
        }
        let metadata = std::fs::metadata(&canonical)?;
        let route = self.file_route(endpoint, metadata.len())?;
        let offer = bridge_core::Offer {
            file_name: canonical
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string(),
            size: metadata.len(),
            kind: bridge_core::ContentKind::File,
            origin: "local".into(),
            intended_destination: endpoint.service_instance.clone(),
        };
        let id = self
            .sessions
            .offer(offer.clone(), route.capability.clone(), route.capability)?;
        self.transfers.lock().unwrap().active.insert(
            id,
            TransferRuntime {
                status: Arc::new(Mutex::new(TransferStatus {
                    id,
                    state: "local_authorized".into(),
                    bytes: 0,
                    size: metadata.len(),
                    detail: String::new(),
                })),
                cancel: self.shutdown.child_token(),
                protocol: Protocol::LocalSend,
                local_send: Some(LocalSendWork { path: canonical.clone(), endpoint: endpoint.clone(), _lease: lease }),
                started_at: None,
            },
        );
        // Pressing Send is the explicit local authorization. The remote
        // receiver still decides separately via the LocalSend protocol.
        self.sessions.authorize(id, Consent::LocalUser)?;
        self.emit(
            "transfer_prepared",
            json!({ "id": id, "file": offer.file_name, "protocol": endpoint.protocol }),
        );
        Ok((id, json!({
            "id": id,
            "status": "local_authorized",
            "offer": offer,
            "path": canonical.to_string_lossy(),
        })))
    }

    async fn run_batch(
        &self,
        work: &[(Uuid, LocalSendWork, Arc<Mutex<TransferStatus>>)],
        cancel: CancellationToken,
    ) -> Result<(), BridgeError> {
        for (id, _, _) in work {
            if !self.sessions.begin_transfer(*id) {
                return Err(BridgeError::ConsentRequired);
            }
        }
        let endpoint = &work[0].1.endpoint;
        if !self.registry.resolve(endpoint, now_secs())?.capability.is_ready() {
            return Err(BridgeError::NoRoute);
        }
        let sender = self.sender.lock().unwrap().clone().ok_or(BridgeError::NoRoute)?;
        let started = Instant::now();
        let clock = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let items = work.iter().map(|(id, file, status)| {
            let id = *id;
            self.mark_transfer_started(id);
            let status = status.clone();
            let clock = clock.clone();
            let app = self.clone();
            let last = std::sync::atomic::AtomicU64::new(0);
            (file.path.clone(), move |bytes: u64| {
                use std::sync::atomic::Ordering::Relaxed;
                status.lock().unwrap().bytes = bytes;
                clock.store(started.elapsed().as_secs(), Relaxed);
                if bytes.saturating_sub(last.load(Relaxed)) >= 1024 * 1024 {
                    last.store(bytes, Relaxed);
                    app.emit("transfer_progress", json!({ "id": id, "bytes": bytes }));
                }
            })
        }).collect();
        // Timeout stops the I/O without marking the caller's token as user-cancelled.
        let io = cancel.child_token();
        let mut expired = false;
        let transfer = sender.send_batch(endpoint, items, io.clone(), self.config.connect_timeout,
            || clock.store(started.elapsed().as_secs(), std::sync::atomic::Ordering::Relaxed),
            |i, receipt| {
                self.finish_transfer(work[i].0, if receipt.protocol_ack { "completed" } else { "rejected" },
                    &receipt.detail);
            });
        tokio::pin!(transfer);
        loop {
            tokio::select! {
                biased;
                result = &mut transfer => return if expired {
                    result.map_err(|error| BridgeError::Protocol(format!("LocalSend idle timeout: {error}")))
                } else {
                    if io.is_cancelled() { cancel.cancel(); }
                    result
                },
                _ = tokio::time::sleep(Duration::from_secs(5)), if !io.is_cancelled() => {
                    if started.elapsed().as_secs().saturating_sub(clock.load(std::sync::atomic::Ordering::Relaxed))
                        >= self.config.idle_timeout.as_secs() {
                        tracing::warn!("LocalSend session idle timeout");
                        expired = true;
                        io.cancel();
                    }
                }
            }
        }
    }

    fn mark_transfer_started(&self, id: Uuid) {
        let mut jobs = self.transfers.lock().unwrap();
        let Some(job) = jobs.active.get_mut(&id) else { return };
        let mut status = job.status.lock().unwrap();
        if job.cancel.is_cancelled() { return }
        status.state = "sending".into();
        job.started_at = Some(Instant::now());
        self.emit("transfer_started", json!({ "id": id, "protocol": job.protocol }));
    }

    fn finish_transfer(&self, id: Uuid, state: &str, detail: &str) {
        self.prune_sources();
        use bridge_core::PeerState;
        let outcome = match state {
            "completed" => PeerState::Completed,
            "rejected" => PeerState::Rejected,
            "failed" => PeerState::Failed,
            "cancelled" => PeerState::Cancelled,
            _ => unreachable!("invalid worker terminal state"),
        };
        let mut jobs = self.transfers.lock().unwrap();
        let Some(job) = jobs.active.remove(&id) else { return };
        if job.local_send.is_some() {
            self.sessions.cancel(id);
        } else if job.protocol == Protocol::LocalSend {
            self.sessions.finish_transfer(id, outcome);
        }
        {
            let mut status = job.status.lock().unwrap();
            status.state = state.into();
            status.detail = detail.into();
        }
        if jobs.history.len() == 200 { jobs.history.pop_front(); }
        jobs.history.push_back((id, job.snapshot()));
        drop(jobs);
        self.emit(
            "transfer_finished",
            json!({ "id": id, "state": state, "detail": detail, "protocol": job.protocol }),
        );
    }

    pub async fn start_inbound_receiver(&self, config: LocalSendReceiverConfig) -> Result<LocalSendReceiver, BridgeError> {
        let transfers = self.transfers.clone();
        let events = self.events.clone();
        let observe = Arc::new(move |view: Value| {
            let id = Uuid::parse_str(view["id"].as_str().expect("LocalSend session ID")).expect("LocalSend UUID");
            let terminal = view["state"] != "receiving";
            let event = json!({"kind": if terminal { "transfer_finished" } else { "transfer_progress" },
                "at":now_secs(),"payload":{"id":id,"state":view["state"],"direction":"incoming"}});
            let mut jobs = transfers.lock().unwrap();
            if terminal {
                jobs.incoming.remove(&id);
                if jobs.history.len() == 200 { jobs.history.pop_front(); }
                jobs.history.push_back((id, view));
            } else {
                jobs.incoming.insert(id, view);
            }
            drop(jobs);
            let _ = events.send(event);
        });
        LocalSendReceiver::start_observed_with_peer_updates(
            config,
            Some(observe),
            self.peer_updates("localsend_peers_changed"),
        ).await
    }

    pub fn transfer_status(&self, id: Uuid) -> Option<Value> {
        let jobs = self.transfers.lock().unwrap();
        jobs.active.get(&id).map(TransferRuntime::snapshot).or_else(|| jobs.incoming.get(&id).cloned()).or_else(||
            jobs.history.iter().find(|(key, _)| *key == id).map(|(_, view)| view.clone()))
    }

    pub fn all_transfer_status(&self) -> Value {
        let jobs = self.transfers.lock().unwrap();
        let views: Vec<_> = jobs.active.values().map(TransferRuntime::snapshot)
            .chain(jobs.incoming.values().cloned().chain(jobs.history.iter().map(|(_, view)| view.clone()))).collect();
        json!({ "transfers": views })
    }

    #[cfg(feature = "obex-bluez")]
    fn cancel_obex_receive(&self, id: Uuid) -> bool {
        let receives = self.obex_receives.lock().unwrap();
        let Some(job) = receives.values().find(|job| job.job_id == id) else {
            return false;
        };
        let mut jobs = self.transfers.lock().unwrap();
        let Some(view) = jobs.incoming.get_mut(&id) else { return false };
        if view["state"] == "cancelling" { return true }
        if view["canCancel"] != true { return false }
        view["state"] = json!("cancelling");
        view["canCancel"] = json!(false);
        job.cancel.cancel();
        self.emit("transfer_cancel_requested", json!({"id":id}));
        true
    }

    pub async fn request_transfer_cancel(&self, id: Uuid) -> bool {
        let inbound = self.transfers.lock().unwrap().incoming.get(&id)
            .is_some_and(|view| view["protocol"] == "LocalSend");
        if !inbound { return self.cancel_transfer(id) }
        let operation = self.receiver.lock().unwrap().as_ref()
            .map(|receiver| receiver.cancel_session(&id.to_string()));
        match operation {
            Some(cancel) => cancel.await,
            None => false,
        }
    }

    pub fn cancel_transfer(&self, id: Uuid) -> bool {
        let jobs = self.transfers.lock().unwrap();
        let Some(job) = jobs.active.get(&id) else {
            if jobs.history.iter().any(|(key, view)| *key == id && view["state"] == "cancelled") {
                return true;
            }
            drop(jobs);
            #[cfg(feature = "obex-bluez")]
            return self.cancel_obex_receive(id);
            #[cfg(not(feature = "obex-bluez"))]
            return false;
        };
        let mut status = job.status.lock().unwrap();
        match status.state.as_str() {
            "cancelled" | "cancelling" => return true,
            #[cfg(feature = "airdrop")]
            "receiving" if job.protocol == Protocol::AirDrop => {},
            "local_authorized" | "sending" => {},
            _ => return false,
        }
        let queued = job.local_send.is_some();
        status.state = "cancelling".into();
        job.cancel.cancel();
        drop(status);
        drop(jobs);
        self.emit("transfer_cancel_requested", json!({ "id": id }));
        if queued {
            self.finish_transfer(id, "cancelled", "cancelled before opening source");
        }
        true
    }

    pub fn status(&self) -> Value {
        self.status_with_link_capabilities(bridge_platform::link::probe())
    }

    pub(crate) fn status_with_link_capabilities(
        &self,
        link_capabilities: bridge_platform::link::LinkCapabilities,
    ) -> Value {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        let native_picker = bridge_platform::picker::available();
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        let native_picker = false;
        json!({
            "product": "DropBridge",
            "localSendPort": self.receiver.lock().unwrap().as_ref().map(LocalSendReceiver::port),
            "nativeFilePicker": native_picker,
            "nativeSystemShare": bridge_platform::handoff::available(),
            "canShutdown": cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")),
            "revision": env!("CARGO_PKG_VERSION"),
            "uptimeSeconds": self.started_at.elapsed().as_secs(),
            "peers": self.registry.len(),
            "jobs": self.sessions.all().len(),
            "guestActive": self.guest.listener_active(),
            "guestHotspotSupported": cfg!(target_os = "linux"),
            "guestHotspotState": self.guest.hotspot_phase(),
            "interfaces": bridge_platform::InterfaceState::snapshot(),
            "linkCapabilities": link_capabilities,
            "capabilities": protocol_capabilities(),
        })
    }

    /// Stops accepting work before the mobile shell releases its executor.
    pub async fn stop_embedded(&self) {
        let start = Instant::now();
        let mark = |stage: &str| tracing::info!(stage, elapsed_us = start.elapsed().as_micros() as u64, "shutdown_phase");
        self.shutdown.cancel();
        let mut outbound = std::mem::take(&mut self.transfers.lock().unwrap().outbound);
        while let Some(result) = outbound.join_next().await {
            if let Err(error) = result { tracing::error!(%error, "LocalSend shutdown worker failed"); }
        }
        mark("outbound");
        #[cfg(feature = "airdrop")]
        {
            let tasks = self.air_connections.lock().unwrap().clone();
            tasks.close();
            tasks.wait().await;
        }
        drop(self.system_sharing.lock().await);
        let watch = self.network_watch.lock().unwrap().take();
        if let Some(watch) = watch {
            if let Err(error) = watch.await {
                tracing::warn!(%error, "Network interface watcher failed");
            }
        }
        mark("watcher");
        let discovery = self.discovery.lock().unwrap().take();
        if let Some(discovery) = discovery {
            discovery.stop().await;
        }
        mark("discovery");
        let mdns = self.mdns.lock().unwrap().take();
        if let Some(mdns) = mdns {
            if let Err(error) = mdns.stop().await {
                tracing::warn!(%error, "mDNS shutdown did not confirm complete cleanup");
            }
        }
        if let Err(error) = self.stop_guest().await {
            tracing::warn!(%error, "Guest hotspot could not be restored during runtime shutdown");
        }
        mark("guest");
        let receiver = self.receiver.lock().unwrap().take();
        if let Some(mut receiver) = receiver {
            receiver.stop().await;
        }
        mark("receiver");
        #[cfg(feature = "quickshare")]
        if let Err(error) = self.stop_quickshare().await {
            tracing::warn!(%error, "Quick Share shutdown did not confirm complete cleanup");
        }
    }

    pub async fn serve(self) -> Result<(), BridgeError> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.config.api_port));
        let listener = tokio::net::TcpListener::bind(addr).await?;
        self.serve_with_listener(listener).await
    }

    /// Serves on an already-bound loopback listener. Embedders bind first so
    /// port conflicts can be reported before returning a management URL.
    pub async fn serve_with_listener(
        self,
        listener: tokio::net::TcpListener,
    ) -> Result<(), BridgeError> {
        let router = crate::api::router(self.clone());
        axum::serve(listener, router)
            .with_graceful_shutdown(self.shutdown.cancelled_owned())
            .await?;
        Ok(())
    }
}

/// Starts a daemon with a real LocalSend receiver and no auto-accept.
pub async fn start(config: AppConfig) -> Result<App, BridgeError> {
    let started = Instant::now();
    let app = App::new(config);
    crate::trace_startup("app_init", started);
    #[cfg(feature = "obex-bluez")]
    app.spawn_obex_receive();
    let (consent_tx, consent_rx) = mpsc::channel(16);
    app.spawn_consent_listener(consent_rx);
    let started = Instant::now();
    let identity = LocalIdentity::generate()?;
    crate::trace_startup("local_identity", started);
    let mut receiver_config = LocalSendReceiverConfig {
        bind_port: bridge_adapters::localsend::LOCAL_SEND_PORT,
        alias: app.config.alias.clone(),
        spool_root: app.config.spool_dir.clone(),
        registry: app.registry.clone(),
        consent_tx,
        epoch: 1,
        identity: Some(identity.clone()),
        storage: Some(app.storage.clone()),
    };
    let started = Instant::now();
    let mut result = app.start_inbound_receiver(receiver_config.clone()).await;
    if matches!(&result, Err(BridgeError::Io(error)) if error.kind() == std::io::ErrorKind::AddrInUse) {
        receiver_config.bind_port = 0;
        result = app.start_inbound_receiver(receiver_config).await;
    }
    crate::trace_startup("receiver", started);
    let receiver_port = result.as_ref().ok().map(LocalSendReceiver::port);
    *app.sender.lock().unwrap() = Some(match &result {
        Ok(receiver) => receiver.sender(),
        Err(_) => LocalSendSender::new(identity.clone(), app.config.alias.clone(), 0),
    });
    match result {
        Ok(receiver) => {
            app.emit(
                "receiver_started",
                json!({ "protocol": "LocalSend", "port": receiver.port() }),
            );
            *app.receiver.lock().unwrap() = Some(receiver);
        }
        Err(error) => app.emit(
            "receiver_failed",
            json!({
                "reason": error.to_string(),
                "fallback": "Guest share and manual send remain available"
            }),
        ),
    }

    let started = Instant::now();
    let discovery_config = receiver_port.map(|receiver_port| DiscoveryConfig {
        receiver_port,
        alias: app.config.alias.clone(),
        identity,
        registry: app.registry.clone(),
        epoch: 1,
        interface_filter: None,
        group_v6: Some(DEFAULT_MULTICAST_GROUP_V6),
    });
    if let Some(config) = &discovery_config {
        app.rebind_local_discovery(config.clone()).await;
    }

    app.start_mdns(1);
    crate::trace_startup("discovery", started);
    app.spawn_network_watch(discovery_config);
    Ok(app)
}

fn settings_to_limits(settings: &Settings) -> StorageLimits {
    StorageLimits {
        max_file_bytes: settings.max_file_mb.saturating_mul(1024 * 1024),
        max_active_bytes: settings.max_total_mb.saturating_mul(1024 * 1024),
        max_concurrent: settings.max_concurrent.max(1),
        min_free_bytes: settings.min_free_mb.saturating_mul(1024 * 1024),
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
#[test]
fn capability_report_matches_features() {
    let root = tempfile::tempdir().unwrap();
    let app = App::new(AppConfig {
        share_dir: root.path().join("shared"),
        spool_dir: root.path().join("received"),
        ..Default::default()
    });
    let status = app.status();
    let capabilities = status["capabilities"].as_array().unwrap();
    let capability = |name: &str| {
        capabilities
            .iter()
            .find(|row| row["protocol"] == name)
            .unwrap()
    };
    let obex = capability("OBEX-OPP");
    assert_eq!(
        obex["adapter_implemented"],
        cfg!(all(target_os = "linux", feature = "obex-bluez"))
    );
    assert_eq!(obex["runtime_verified"], false);
    let quickshare = capability("QuickShare");
    assert_eq!(quickshare["adapter_implemented"], cfg!(feature = "quickshare"));
    let expected = if cfg!(feature = "quickshare") {
        json!("engine-caller")
    } else {
        json!(false)
    };
    assert_eq!(quickshare["runtime_verified"], expected);
    assert_eq!(capability("AirDrop")["adapter_implemented"], false);
}

#[cfg(test)]
mod system_share_tests {
    use super::*;
    use bridge_platform::handoff::ShareOutcome;

    #[tokio::test]
    async fn system_share_disconnect_keeps_leases_until_shutdown_drain() {
        let directory = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            share_dir: directory.path().join("shared"),
            spool_dir: directory.path().join("received"),
            ..Default::default()
        });
        let mut ids = Vec::new();
        for (name, bytes) in [("一.bin", "abc"), ("二.bin", "")] {
            let staged = app.stage_file(name, Some(bytes.len() as u64), axum::body::Body::from(bytes))
                .await.unwrap();
            ids.push(staged["id"].as_str().unwrap().to_owned());
        }
        let (opened, waiting) = oneshot::channel();
        let (closing, close_observed) = oneshot::channel();
        let (reap, release) = oneshot::channel();
        let mut events = app.events.subscribe();
        let request = tokio::spawn({
            let app = app.clone();
            let ids = ids.clone();
            async move {
                app.system_share_with(&[], &ids, |paths, shutdown| async move {
                    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"abc");
                    assert!(std::fs::read(&paths[1]).unwrap().is_empty());
                    opened.send(()).unwrap();
                    shutdown.cancelled().await;
                    closing.send(()).unwrap();
                    release.await.unwrap();
                    Ok(ShareOutcome::Cancelled)
                }).await
            }
        });
        tokio::time::timeout(Duration::from_secs(2), waiting).await.unwrap().unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(ids.iter().all(|id| !app.sources.release(id)));
        assert!(matches!(
            app.system_share_with(&[], &ids, |_, _| async { panic!("parallel share opened") }).await,
            Err(BridgeError::Protocol(_))
        ));
        let stopping = tokio::spawn({
            let app = app.clone();
            async move { app.stop_embedded().await }
        });
        tokio::time::timeout(Duration::from_secs(2), close_observed).await.unwrap().unwrap();
        assert!(!stopping.is_finished());
        assert!(ids.iter().all(|id| !app.sources.release(id)));
        reap.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), stopping).await.unwrap().unwrap();
        assert!(ids.iter().all(|id| app.sources.release(id)));
        assert_eq!(events.try_recv().unwrap()["payload"]["result"], "CANCELLED");
    }
}

#[cfg(test)]
mod discovery_lifecycle_tests {
    use super::*;

    #[tokio::test]
    async fn queued_localsend_cancellation_and_invalid_batch_release_sources() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().join("received"),
            share_dir: dir.path().join("shared"),
            ..Default::default()
        });
        let key = EndpointKey {
            protocol: Protocol::LocalSend, service_instance: "A".repeat(64),
            interface_id: "lan".into(), address: "127.0.0.1".into(), port: 53317, epoch: 1,
        };
        let now = now_secs();
        let source = bridge_core::DiscoverySource::Multicast;
        let mut cap = bridge_core::Capability::hint(source);
        cap.status = bridge_core::PeerState::ReadyToOffer;
        cap.auth = bridge_core::AuthMode::PerSessionConsent;
        cap.direction = bridge_core::Direction::SendReceive;
        cap.transport = bridge_core::Transport::Lan;
        cap.content_kinds = vec![bridge_core::ContentKind::File];
        app.registry.upsert(bridge_core::Observation {
            key: key.clone(), source, observed_at: now, expires_at: now + 60,
            evidence: bridge_core::EvidenceLevel::Resolved, rssi_hint: None,
        }, cap);
        let staged = app.stage_file("test.bin", Some(3), axum::body::Body::from("abc")).await.unwrap();
        let id = staged["id"].as_str().unwrap().to_owned();
        let (queued, _) = app.queue_send("test.bin", &key, Some(id.clone())).unwrap();
        assert!(!app.sources.release(&id));
        assert!(app.cancel_transfer(queued));
        assert_eq!(app.transfer_status(queued).unwrap()["state"], "cancelled");
        assert!(!app.sessions.can_send(queued));
        let files = [("test.bin".into(), Some(id.clone())), ("missing".into(), None)];
        assert!(app.prepare_batch(&key, files.into_iter()).is_err());
        assert!(app.transfers.lock().unwrap().active.is_empty());
        assert!(app.sources.release(&id));
    }

    #[tokio::test]
    async fn discovery_tick_expires_endpoints_without_a_network_change() {
        use bridge_core::{Capability, DiscoverySource, EvidenceLevel, Observation};

        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().join("received"),
            share_dir: dir.path().join("shared"),
            ..Default::default()
        });
        let source = DiscoverySource::Multicast;
        let now = now_secs();
        for (port, expires_at) in [(43210, now), (43211, now), (43212, now + 60)] {
            app.registry.upsert(
                Observation {
                    key: EndpointKey {
                        protocol: Protocol::LocalSend,
                        service_instance: "expiry-fixture".into(),
                        interface_id: "fixture".into(),
                        address: "127.0.0.1".into(),
                        port,
                        epoch: 1,
                    },
                    source,
                    observed_at: now - 1,
                    expires_at,
                    evidence: EvidenceLevel::Resolved,
                    rssi_hint: None,
                },
                Capability::hint(source),
            );
        }
        let mut events = app.events.subscribe();
        app.spawn_network_watch(None);
        let result = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let event = events.recv().await.unwrap();
                if event["kind"] == "peers_expired" {
                    return event;
                }
            }
        }).await;
        app.stop_embedded().await;
        let notice = result.expect("stationary discovery tick must publish the expired batch");
        assert_eq!(notice["payload"]["count"], 2);
        let peers = app.registry.peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].observation.key.port, 43212);
    }

    #[tokio::test]
    async fn discovery_shutdown_releases_retained_handle() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().join("received"),
            share_dir: dir.path().join("shared"),
            ..Default::default()
        });
        let idle_registry_references = Arc::strong_count(&app.registry);
        let discovery = Arc::new(LocalSendDiscovery::start(DiscoveryConfig {
            receiver_port: 43210,
            alias: "discovery-shutdown-fixture".into(),
            identity: LocalIdentity::generate().unwrap(),
            registry: app.registry.clone(),
            epoch: 1,
            interface_filter: None,
            group_v6: None,
        }).await.unwrap());
        *app.discovery.lock().unwrap() = Some(discovery.clone());

        let (announced, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(discovery.announce(), async {
                tokio::task::yield_now().await;
                app.stop_embedded().await;
            })
        })
        .await
        .expect("shutdown must join an in-flight announcement without waiting for the burst");

        assert!(!announced, "shutdown did not interrupt the announcement");
        assert!(app.discovery.lock().unwrap().is_none(), "runtime retained discovery after stop");
        assert_eq!(Arc::strong_count(&app.registry), idle_registry_references);
        assert!(!discovery.announce().await, "a retained UI request can still announce");
        discovery.stop().await;
    }

    #[tokio::test]
    async fn local_discovery_rebind_stops_the_previous_generation() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().join("received"),
            share_dir: dir.path().join("shared"),
            ..Default::default()
        });
        let mut config = DiscoveryConfig {
            receiver_port: 43210,
            alias: "discovery-rebind-fixture".into(),
            identity: LocalIdentity::generate().unwrap(),
            registry: app.registry.clone(),
            epoch: 1,
            interface_filter: None,
            group_v6: None,
        };
        app.rebind_local_discovery(config.clone()).await;
        let first = app.discovery.lock().unwrap().clone().unwrap();
        config.epoch += 1;
        let mut unavailable = config.clone();
        unavailable
            .interface_filter
            .get_or_insert_with(Default::default)
            .whitelist = Some(vec!["192.0.2.254".into()]);
        app.rebind_local_discovery(unavailable).await;
        assert!(app.discovery.lock().unwrap().is_none());
        assert!(!first.announce().await);

        config.epoch += 1;
        app.rebind_local_discovery(config.clone()).await;
        let second = app.discovery.lock().unwrap().clone().unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        app.spawn_network_watch(Some(config.clone()));
        app.stop_embedded().await;
        app.rebind_local_discovery(config).await;
        assert!(!second.announce().await);
        assert!(app.discovery.lock().unwrap().is_none());
        assert!(app.network_watch.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn mdns_rebind_withdraws_only_old_browse_hints() {
        use bridge_core::{Capability, DiscoverySource, EvidenceLevel, Observation, PeerState};
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().join("received"),
            share_dir: dir.path().join("shared"),
            ..Default::default()
        });
        let baseline = Arc::strong_count(&app.registry);
        app.start_mdns(1);
        let now = now_secs();
        let mut keys = Vec::new();
        for (protocol, source, status) in [
            (Protocol::AirDrop, DiscoverySource::Mdns, PeerState::Resolved),
            (Protocol::AirDrop, DiscoverySource::Manual, PeerState::Resolved),
            (Protocol::QuickShare, DiscoverySource::Mdns, PeerState::ReadyToOffer),
        ] {
            let key = EndpointKey {
                protocol,
                service_instance: "Studio._airdrop._tcp.local.".into(),
                interface_id: "awdl0".into(),
                address: "fe80::42%7".into(),
                port: 8777 + keys.len() as u16,
                epoch: 1,
            };
            let mut capability = Capability::hint(source);
            capability.status = status;
            app.registry.upsert(
                Observation {
                    key: key.clone(),
                    source,
                    observed_at: now,
                    expires_at: now + 30,
                    evidence: EvidenceLevel::Resolved,
                    rssi_hint: None,
                },
                capability,
            );
            keys.push(key);
        }
        for epoch in [2, 3] {
            app.rebind_mdns().await;
            assert_eq!(app.mdns.lock().unwrap().as_ref().unwrap().epoch(), epoch);
            let peers = app.registry.peers();
            for (index, key) in keys.iter().enumerate() {
                assert_eq!(peers.iter().any(|p| p.observation.key == *key), index != 0);
            }
        }
        app.shutdown.cancel();
        app.rebind_mdns().await;
        assert!(app.mdns.lock().unwrap().is_none());
        assert_eq!(Arc::strong_count(&app.registry), baseline);
    }

    #[tokio::test]
    async fn discovery_shutdown_stops_mdns_subscriptions() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().join("received"),
            share_dir: dir.path().join("shared"),
            ..Default::default()
        });
        let idle_refs = Arc::strong_count(&app.registry);
        let provider = MdnsProvider::start(
            vec![ServiceType {
                protocol: Protocol::AirDrop,
                service: "_airdrop._tcp.local.".into(),
            }],
            app.registry.clone(),
            1,
        )
        .unwrap();
        *app.mdns.lock().unwrap() = Some(provider);
        assert!(Arc::strong_count(&app.registry) > idle_refs);

        tokio::time::timeout(Duration::from_secs(1), app.stop_embedded())
            .await
            .expect("mDNS shutdown must complete within the embedded runtime budget");

        assert!(app.mdns.lock().unwrap().is_none(), "Runtime retained the mDNS daemon");
        assert_eq!(Arc::strong_count(&app.registry), idle_refs);
    }
}

#[cfg(test)]
mod consent_regression {
    use super::*;

    fn offer(id: &str, expires_at: u64) -> PendingConsent {
        PendingConsent { session_id: id.into(), sender: "test".into(), files: vec![],
            total_bytes: 0, expires_at, decision: "pending".into() }
    }

    fn config(root: &Path) -> AppConfig {
        AppConfig { spool_dir: root.join("received"), share_dir: root.join("shared"), ..Default::default() }
    }

    #[tokio::test]
    async fn accept_at_deadline_is_expired() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(config(dir.path()));
        let (tx, rx) = oneshot::channel();
        app.request_consent(offer("s", now_secs()), tx);
        assert!(!app.decide("s", true));
        assert!(!rx.await.unwrap());
        assert_eq!(app.consents()["history"][0]["decision"], "timeout");
    }

    #[test]
    fn restart_deduplicates_legacy_terminal_records() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        std::fs::create_dir_all(&cfg.spool_dir).unwrap();
        let mut record = offer("s", 1);
        record.decision = "accepted".into();
        let line = serde_json::to_string(&record).unwrap();
        std::fs::write(cfg.spool_dir.join("consent-history.jsonl"), format!("{line}\n{line}\n")).unwrap();
        let app = App::new(cfg);
        assert_eq!(app.consents()["history"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn first_terminal_decision_wins_and_is_persisted_once() {
        let dir = tempfile::tempdir().unwrap();
        for first in ["accepted", "rejected", "cancelled"] {
            let app = App::new(config(dir.path()));
            let (tx, rx) = oneshot::channel();
            app.request_consent(offer(first, now_secs() + 30), tx);
            assert!(app.finish_consent(first, first).await);
            assert_eq!(rx.await.unwrap(), first == "accepted");
            for later in ["accepted", "rejected", "cancelled"] {
                assert!(!app.finish_consent(first, later).await);
            }
            let restarted = App::new(config(dir.path()));
            let snapshot = restarted.consents();
            assert_eq!(snapshot["history"].as_array().unwrap().iter()
                .filter(|row| row["session_id"] == first).count(), 1);
        }
    }

    #[test]
    fn journal_reads_only_tail_and_limits_history() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        std::fs::create_dir_all(&cfg.spool_dir).unwrap();
        let mut file = std::fs::File::create(cfg.spool_dir.join("consent-history.jsonl")).unwrap();
        file.write_all(&vec![0xff; 5 * 1024 * 1024]).unwrap();
        writeln!(file).unwrap();
        for n in 0..300 {
            let mut row = offer(&n.to_string(), 1);
            row.decision = "accepted".into();
            writeln!(file, "{}", serde_json::to_string(&row).unwrap()).unwrap();
        }
        let snapshot = App::new(cfg).consents();
        assert!(snapshot["historyError"].is_null());
        assert_eq!(snapshot["history"].as_array().unwrap().len(), 200);
        assert_eq!(snapshot["history"][0]["session_id"], "100");
    }

    #[tokio::test]
    async fn contended_journal_does_not_block_queries_or_authorize() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let app = App::new(cfg.clone());
        let lock = std::fs::File::create(cfg.spool_dir.join("consent-history.lock")).unwrap();
        lock.lock().unwrap();
        let (tx, rx) = oneshot::channel();
        app.request_consent(offer("contended", now_secs()+30), tx);
        let writer = app.clone();
        let start = Instant::now();
        let decision = std::thread::spawn(move || writer.decide("contended", true));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(lock);
        });
        std::thread::sleep(Duration::from_millis(50));
        let _ = app.consents();
        let elapsed = start.elapsed();
        let accepted = decision.join().unwrap();
        release.join().unwrap();
        eprintln!("contended snapshot at {elapsed:?}");
        assert!(elapsed < Duration::from_millis(250));
        assert!(!accepted && !rx.await.unwrap());
    }

    #[tokio::test]
    async fn journal_failure_denies_consent_and_is_visible() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let app = App::new(cfg.clone());
        std::fs::create_dir(cfg.spool_dir.join("consent-history.jsonl")).unwrap();
        let (tx, rx) = oneshot::channel();
        app.request_consent(offer("s", now_secs()+30), tx);
        assert!(!app.decide("s", true));
        assert!(!rx.await.unwrap());
        let snapshot = app.consents();
        assert!(snapshot["historyError"].is_string());
        assert_eq!(snapshot["history"][0]["decision"], "cancelled");
    }
    #[tokio::test]
    async fn actual_deadline_rejects_without_polling_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let app = App::new(config(directory.path()));
        let (tx, rx) = oneshot::channel();
        app.request_consent(offer("timer", now_secs() + 1), tx);
        assert!(!tokio::time::timeout(Duration::from_secs(2), rx).await.unwrap().unwrap());
        assert!(!app.decide("timer", true));
        assert_eq!(app.consents()["history"][0]["decision"], "timeout");
    }

    #[tokio::test]
    async fn oversized_journal_is_compacted_before_next_terminal_record() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let app = App::new(cfg.clone());
        let journal = cfg.spool_dir.join("consent-history.jsonl");
        let mut file = std::fs::File::create(&journal).unwrap();
        file.set_len(9 * 1024 * 1024).unwrap();
        use std::io::Seek;
        file.seek(std::io::SeekFrom::End(0)).unwrap();
        writeln!(file).unwrap();
        drop(file);
        let (tx, rx) = oneshot::channel();
        app.request_consent(offer("compact", now_secs() + 30), tx);
        assert!(app.decide("compact", true));
        assert!(rx.await.unwrap());
        assert!(std::fs::metadata(&journal).unwrap().len() < 1024);
        assert_eq!(App::new(cfg).consents()["history"][0]["session_id"], "compact");
    }

    #[tokio::test]
    async fn localsend_withdrawal_removes_pending_and_persists_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(config(dir.path()));
        let mut events = app.events.subscribe();
        let (tx, rx) = mpsc::channel(1);
        app.spawn_consent_listener(rx);
        let (decision, reply) = oneshot::channel();
        tx.send(ConsentRequest { expires_at: now_secs()+30, session_id: "withdraw".into(), sender: "peer".into(),
            files: vec![], total_bytes: 0, decision }).await.unwrap();
        assert_eq!(events.recv().await.unwrap()["kind"], "consent_requested");
        drop(reply);
        let event = tokio::time::timeout(Duration::from_secs(2), events.recv()).await.unwrap().unwrap();
        assert_eq!(event["payload"]["decision"], "cancelled");
        assert_eq!(app.consents()["pending"].as_array().unwrap().len(), 0);
    }

}

#[cfg(all(test, feature = "quickshare"))]
mod quickshare_send_tests {
    use super::*;
    use bridge_adapters::quickshare::{EndpointInfo, capability, endpoint_key};
    use bridge_core::{DiscoverySource, EvidenceLevel, Observation};

    #[tokio::test]
    async fn withdrawal_and_reappearance_require_new_selection() {
        let dir = tempfile::tempdir().unwrap();
        let app = quickshare_app(dir.path());
        let peer = EndpointInfo {
            id: "192.0.2.1:9876".into(), fullname: "phone._tcp.local.".into(),
            present: Some(true), ip: Some("192.0.2.1".into()), port: Some("9876".into()),
            ..Default::default()
        };
        let mut events = app.events.subscribe();
        app.observe_quickshare(peer.clone());
        let original = app.qs_endpoints.lock().unwrap()[&peer.id].key.clone();
        assert!(app.file_route(&original, 1).is_ok());
        events.try_recv().unwrap();
        app.observe_quickshare(peer.clone());
        assert!(events.try_recv().is_err());
        app.observe_quickshare(EndpointInfo { id: peer.id.clone(), ..Default::default() });
        assert!(app.file_route(&original, 1).is_err());
        assert!(app.qs_endpoints.lock().unwrap().is_empty());
        events.try_recv().unwrap();
        app.observe_quickshare(EndpointInfo { port: Some("0".into()), ..peer.clone() });
        app.observe_quickshare(EndpointInfo { ble_addr: Some("test".into()), ..peer.clone() });
        assert!(app.qs_endpoints.lock().unwrap().is_empty());
        app.observe_quickshare(peer.clone());
        let current = app.qs_endpoints.lock().unwrap()[&peer.id].key.clone();
        assert_ne!(original, current);
        assert!(app.file_route(&original, 1).is_err());
        assert!(app.file_route(&current, 1).is_ok());
    }

    #[tokio::test]
    async fn queued_quickshare_job_can_cancel_and_releases_source() {
        assert_queued_quickshare_job_cancels(false).await;
    }

    #[tokio::test]
    async fn quickshare_queued_job_cancels_during_runtime_shutdown() {
        assert_queued_quickshare_job_cancels(true).await;
    }

    fn quickshare_app(root: &Path) -> App {
        App::new(AppConfig {
            spool_dir: root.to_owned(), share_dir: root.join("shared"),
            api_port: 0, token: "test".into(), alias: "test".into(),
            guest_ttl: Duration::from_secs(60), connect_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_secs(10),
        })
    }

    #[tokio::test]
    async fn quickshare_stop_timeout_retains_run_and_blocks_restart() {
        let directory = tempfile::tempdir().unwrap();
        let app = quickshare_app(directory.path());
        let mut run = QuickShareRun::new(&app.shutdown);
        run.ready = true;
        let outstanding = run.tasks.token();
        *app.qs_run.lock().unwrap() = Some(run.clone());
        let job_id = Uuid::new_v4();
        let partial = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        let path = partial.path().to_owned();
        app.qs_receives.lock().unwrap().insert("partial".into(), QsReceiveState {
            job_id, reservation: app.storage.reserve(3).unwrap(),
            files: vec![("partial.bin".into(), partial.into_temp_path())],
            size: 3, sender: "fixture".into(),
        });
        let mut events = app.events.subscribe();
        let error = app.stop_quickshare_owned(Duration::from_millis(20)).await.unwrap_err();
        assert!(error.to_string().contains("application work"));
        assert_eq!(app.quickshare_status()["state"], "stopping");
        assert_eq!(app.quickshare_status()["running"], false);
        assert_eq!(app.qs_run.lock().unwrap().as_ref().unwrap().id, run.id);
        assert_eq!(app.quickshare_status()["activeReceives"], 1);
        assert_eq!(app.storage.active_bytes(), 3);
        assert!(path.is_file());
        assert_eq!(events.try_recv().unwrap()["kind"], "quickshare_state_changed");
        assert!(events.try_recv().is_err());
        let error = app.start_quickshare().await.unwrap_err();
        assert!(error.to_string().contains("cleanup is pending"));
        drop(outstanding);
        app.stop_quickshare_owned(Duration::from_secs(1)).await.unwrap();
        assert_eq!(app.quickshare_status()["state"], "stopped");
        assert_eq!(app.quickshare_status()["activeReceives"], 0);
        assert_eq!(app.storage.active_bytes(), 0);
        assert!(!path.exists());
        assert_eq!(app.transfer_status(job_id).unwrap()["state"], "cancelled");
        assert_eq!(events.try_recv().unwrap()["kind"], "quickshare_state_changed");
        assert_eq!(events.try_recv().unwrap()["kind"], "transfer_finished");
        assert_eq!(events.try_recv().unwrap()["kind"], "quickshare_stopped");
    }

    #[tokio::test]
    async fn quickshare_stop_signals_startup_before_waiting_on_engine_lock() {
        let directory = tempfile::tempdir().unwrap();
        let app = quickshare_app(directory.path());
        let startup = app.qs_engine.lock().await;
        let run = QuickShareRun::new(&app.shutdown);
        *app.qs_run.lock().unwrap() = Some(run.clone());
        assert_eq!(app.quickshare_status()["state"], "starting");
        let owner = app.clone();
        let stop = tokio::spawn(async move {
            owner.stop_quickshare_owned(Duration::from_secs(1)).await
        });
        tokio::time::timeout(Duration::from_secs(1), run.cancel.cancelled()).await.unwrap();
        assert_eq!(app.quickshare_status()["state"], "stopping");
        drop(startup);
        stop.await.unwrap().unwrap();
        assert_eq!(app.quickshare_status()["state"], "stopped");
    }

    fn quickshare_peer(app: &App, port: u16) -> EndpointKey {
        let info = EndpointInfo {
            fullname: "fixture".into(), id: "peer".into(), name: None,
            ip: Some("127.0.0.1".into()), port: Some(port.to_string()), rtype: None,
            present: Some(true), ble_addr: None, ble_psm: None,
        };
        let key = endpoint_key(&info, 1);
        let now = now_secs();
        app.registry.upsert(Observation {
            key: key.clone(), source: DiscoverySource::Mdns, observed_at: now,
            expires_at: now + 30, evidence: EvidenceLevel::Resolved, rssi_hint: None,
        }, capability());
        app.qs_endpoints.lock().unwrap().insert("peer".into(), QsEndpointState {
            info, key: key.clone(),
        });
        key
    }

    #[tokio::test]
    #[ignore = "requires local TCP, mDNS and access to the pinned RQS runtime"]
    async fn quickshare_concurrent_start_stop_with_active_loopback_job() {
        let directory = tempfile::tempdir().unwrap();
        let app = quickshare_app(directory.path());
        let mut events = app.events.subscribe();
        let (first, second) = tokio::join!(app.start_quickshare(), app.start_quickshare());
        first.unwrap();
        second.unwrap();
        let first_run = app.qs_run.lock().unwrap().as_ref().unwrap().id;
        let mut starts = 0;
        while let Ok(event) = events.try_recv() {
            if event["kind"] == "quickshare_started" { starts += 1; }
        }
        assert_eq!(starts, 1);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = quickshare_peer(&app, listener.local_addr().unwrap().port());
        let staged = app.stage_file("active.bin", Some(3), axum::body::Body::from("abc")).await.unwrap();
        let source = staged["id"].as_str().unwrap().to_owned();
        let response = app.quickshare_send("peer", &key, vec![source.clone()]).await.unwrap();
        let id = Uuid::parse_str(response["id"].as_str().unwrap()).unwrap();
        let (_peer, _) = tokio::time::timeout(Duration::from_secs(4), listener.accept()).await.unwrap().unwrap();
        assert_eq!(app.transfer_status(id).unwrap()["state"], "sending");
        assert!(!app.sources.release(&source));
        app.stop_quickshare().await.unwrap();
        let status = app.transfer_status(id).unwrap();
        assert!(status["state"] == "cancelled" || status["state"] == "failed", "{status}");
        eprintln!("real engine active outbound after stop: {status}");
        assert!(app.sources.release(&source));
        assert!(app.registry.resolve(&key, now_secs()).is_err());
        assert_eq!(app.quickshare_status()["state"], "stopped");

        app.start_quickshare().await.unwrap();
        assert_ne!(app.qs_run.lock().unwrap().as_ref().unwrap().id, first_run);
        app.stop_embedded().await;
        assert_eq!(app.quickshare_status()["state"], "stopped");
    }

    async fn assert_queued_quickshare_job_cancels(shutdown: bool) {
        let dir = tempfile::tempdir().unwrap();
        let app = quickshare_app(dir.path());
        let key = quickshare_peer(&app, 1234);
        let staged = app.stage_file("test.bin", Some(3), axum::body::Body::from("abc")).await.unwrap();
        let source = staged["id"].as_str().unwrap().to_owned();
        let engine = app.qs_engine.lock().await;
        let mut events = app.events.subscribe();

        assert_eq!(app.quickshare_status()["running"], false);
        assert!(matches!(app.quickshare_send("peer", &key, vec![source.clone()]).await, Err(BridgeError::NoRoute)));
        let mut run = QuickShareRun::new(&app.shutdown);
        run.ready = true;
        *app.qs_run.lock().unwrap() = Some(run);
        let mut previous = key.clone();
        previous.epoch += 1;
        assert!(matches!(app.quickshare_send("peer", &previous, vec![source.clone()]).await,
            Err(BridgeError::NoRoute)));
        let result = app.quickshare_send("peer", &key, vec![source.clone()]).await.unwrap();
        let id = Uuid::parse_str(result["id"].as_str().expect("accepted Quick Share job ID")).unwrap();
        assert_eq!(app.transfer_status(id).unwrap()["state"], "local_authorized");
        assert!(!app.sources.release(&source));
        let stopping = if shutdown {
            let app = app.clone();
            Some(tokio::spawn(async move { app.stop_embedded().await }))
        } else {
            assert!(app.cancel_transfer(id));
            None
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let event = events.recv().await.unwrap();
                if event["kind"] == "transfer_finished" && event["payload"]["id"] == json!(id) {
                    assert_eq!(event["payload"]["state"], "cancelled");
                    break;
                }
            }
        }).await.unwrap();
        assert_eq!(app.transfer_status(id).unwrap()["state"], "cancelled");
        assert!(app.sources.release(&source));
        drop(engine);
        if let Some(stopping) = stopping {
            tokio::time::timeout(Duration::from_secs(2), stopping).await.unwrap().unwrap();
            assert!(app.qs_endpoints.lock().unwrap().is_empty());
            assert_eq!(app.quickshare_status()["running"], false);
            assert!(app.registry.resolve(&key, now_secs()).is_err());
        }
    }
}

#[cfg(all(test, feature = "quickshare"))]
mod quickshare_receive_tests {
    use super::*;

    #[tokio::test]
    async fn publishes_both_saved_paths_and_preserves_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().to_owned(), share_dir: dir.path().join("shared"),
            api_port: 0, token: "test".into(), alias: "test".into(),
            guest_ttl: Duration::from_secs(60), connect_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_secs(10),
        });
        let incoming = dir.path().join(".quickshare-incoming");
        std::fs::create_dir(&incoming).unwrap();
        let name = "收件.bin";
        std::fs::write(dir.path().join(name), b"original").unwrap();
        let mut files = Vec::new();
        for (saved, data) in [("一.bin", b"abc".as_slice()), ("二.bin", b"".as_slice())] {
            let path = incoming.join(saved);
            std::fs::write(&path, data).unwrap();
            files.push((name.to_owned(), tempfile::TempPath::try_from_path(path).unwrap()));
        }
        let job_id = Uuid::new_v4();
        let mut events = app.events.subscribe();
        app.qs_receives.lock().unwrap().insert("peer".into(), QsReceiveState {
            job_id, files, size: 3, sender: "Quick Share".into(), reservation: app.storage.reserve(3).unwrap(),
        });
        app.finish_qs_receive("peer", bridge_adapters::quickshare::QsOutcome::Finished).await;
        let view = app.transfer_status(job_id).unwrap();
        assert_eq!(events.recv().await.unwrap()["payload"], view);
        assert_eq!(view["state"], "completed");
        assert_eq!(view["bytes"], 3);
        for (index, data) in [b"abc".as_slice(), b"".as_slice()].into_iter().enumerate() {
            let row = &view["files"][index];
            assert_eq!(std::fs::read(dir.path().join(row["name"].as_str().unwrap())).unwrap(), data);
            assert_eq!(row["sha256"], hex::encode(sha2::Sha256::digest(data)));
        }
        assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"original");
        // Simulate a destination becoming unusable between consent and final publish.
        #[cfg(unix)]
        {
            let batch = Uuid::new_v4();
            let mut files = Vec::new();
            for name in ["valid.bin", "blocked.bin"] {
                let path = incoming.join(name);
                std::fs::write(&path, b"x").unwrap();
                files.push((name.to_owned(), tempfile::TempPath::try_from_path(path).unwrap()));
            }
            std::os::unix::fs::symlink(dir.path().join(name), dir.path().join("blocked.bin")).unwrap();
            app.qs_receives.lock().unwrap().insert("partial".into(), QsReceiveState {
                job_id: batch, files, size: 2, sender: "Quick Share".into(),
                reservation: app.storage.reserve(2).unwrap(),
            });
            app.finish_qs_receive("partial", bridge_adapters::quickshare::QsOutcome::Finished).await;
            let result = app.transfer_status(batch).unwrap();
            assert_eq!(result["state"], "partial");
            assert_eq!(result["bytes"], 1);
            assert_eq!(result["files"][1]["state"], "failed");
            assert_eq!(std::fs::read(dir.path().join("valid.bin")).unwrap(), b"x");
            assert!(!incoming.join("blocked.bin").exists());
            assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"original");
        }
        // A sender can withdraw after the engine has already written partial bytes.
        let partial = incoming.join("cancel.bin");
        std::fs::write(&partial, b"unfinished").unwrap();
        let cancelled = Uuid::new_v4();
        app.qs_receives.lock().unwrap().insert("cancel".into(), QsReceiveState {
            job_id: cancelled, files: vec![("cancel.bin".into(), tempfile::TempPath::try_from_path(&partial).unwrap())],
            size: 99, sender: "Quick Share".into(), reservation: app.storage.reserve(99).unwrap(),
        });
        app.finish_qs_receive("cancel", bridge_adapters::quickshare::QsOutcome::Cancelled).await;
        assert_eq!(app.transfer_status(cancelled).unwrap()["state"], "cancelled");
        assert!(!partial.exists());
        assert!(!dir.path().join("cancel.bin").exists());
        assert_eq!(app.storage.active_bytes(), 0);
    }
}

#[cfg(all(test, feature = "obex-bluez"))]
mod obex_receive_tests {
    use super::*;
    use bridge_adapters::obex_bluez::TransferState;

    #[tokio::test]
    async fn obex_terminal_result_preserves_bytes_and_discards_partial_files() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(AppConfig {
            spool_dir: dir.path().to_owned(), share_dir: dir.path().join("shared"),
            api_port: 0, token: "test".into(), alias: "test".into(),
            guest_ttl: Duration::from_secs(60), connect_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_secs(10),
        });
        let mut events = app.events.subscribe();
        for (terminal, size, reserved, request_cancel, expected) in [
            (TransferState::Complete, 3, 3, false, "completed"),
            (TransferState::Complete, 3, 3, true, "completed"),
            (TransferState::Complete, 0, 3, false, "completed"),
            (TransferState::Complete, 0, 2, false, "failed"),
            (TransferState::Complete, 7, 7, false, "failed"),
            (TransferState::Cancelled, 3, 3, true, "cancelled"),
        ] {
            let id = Uuid::new_v4();
            let session = id.simple().to_string();
            let temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap().into_temp_path();
            std::fs::write(&temp, b"abc").unwrap();
            let partial = temp.to_path_buf();
            app.obex_receives.lock().unwrap().insert(session.clone(), ObexReceiveState {
                job_id: id, temp, reservation: app.storage.reserve(reserved).unwrap(),
                cancel: CancellationToken::new(), size, filename: "收件.bin".into(), sender: "peer".into(),
            });
            app.transfers.lock().unwrap().incoming.insert(id, json!({"state":"receiving","canCancel":true}));
            if request_cancel {
                assert!(app.cancel_transfer(id));
                assert!(app.cancel_transfer(id));
                assert_eq!(app.transfer_status(id).unwrap()["state"], "cancelling");
                assert!(app.obex_receives.lock().unwrap()[&session].cancel.is_cancelled());
                assert_eq!(events.recv().await.unwrap()["kind"], "transfer_cancel_requested");
                assert!(events.try_recv().is_err());
            }
            app.finish_obex_receive(&session, terminal, 3).await;
            app.finish_obex_receive(&session, TransferState::Cancelled, 0).await;
            let view = app.transfer_status(id).unwrap();
            assert_eq!(events.recv().await.unwrap()["payload"], view);
            assert!(events.try_recv().is_err());
            assert_eq!(view["state"], expected);
            assert!(!partial.exists());
            assert_eq!(app.storage.active_count(), 0);
            if expected == "completed" {
                assert_eq!(view["files"][0]["sha256"], hex::encode(Sha256::digest(b"abc")));
                let name = view["files"][0]["name"].as_str().unwrap();
                assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"abc");
                assert_eq!(view["size"], 3);
            }
        }
    }
}
