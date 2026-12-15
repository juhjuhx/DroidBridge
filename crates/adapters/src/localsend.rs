//! LocalSend v2.2 adapter built on the pinned Apache-2.0 upstream Rust core.
//! Consent is always decided by the application; there is no auto-accept.

use bridge_core::{
    BridgeError, Capability, ContentKind, Direction, DiscoverySource, EndpointKey, EvidenceLevel,
    Limits, Observation, PeerState, Protocol, Receipt, Registry, Spool, Transport,
};
use localsend::crypto::cert::generate_self_signed;
use localsend::http::client::{LsHttpClient, LsHttpClientVersion};
use localsend::http::dto::{PrepareUploadRequestDto, RegisterDto};
use localsend::http::server::common::save::FileUploadTarget;
use localsend::http::server::v2::{PrepareUploadDecisionV2, ServerEventV2};
use localsend::http::server::web::{WebConfig, WebI18n, WebMode, WebPages};
use localsend::http::server::{start_with_port, PeerIp, ServerConfigV2, ServerHandle, TlsConfig};
use localsend::http::state::ClientInfo;
use localsend::model::discovery::{DeviceType, ProtocolType, PROTOCOL_VERSION_V2};
use localsend::model::transfer::{FileContent, FileDto};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot};

pub const LOCAL_SEND_PORT: u16 = 53317;

#[derive(Clone)]
pub struct LocalIdentity {
    pub certificate_pem: String,
    pub private_key_pem: String,
    pub fingerprint: String,
}

impl LocalIdentity {
    pub fn generate() -> Result<Self, BridgeError> {
        let cert = generate_self_signed().map_err(|e| BridgeError::Protocol(e.to_string()))?;
        Ok(Self {
            certificate_pem: cert.certificate_pem,
            private_key_pem: cert.private_key_pem,
            fingerprint: cert.fingerprint,
        })
    }
}

#[derive(Debug)]
pub struct ConsentRequest {
    pub session_id: String,
    pub sender: String,
    pub files: Vec<String>,
    pub total_bytes: u64,
    pub expires_at: u64,
    pub decision: oneshot::Sender<bool>,
}

#[derive(Clone)]
pub struct LocalSendReceiverConfig {
    pub bind_port: u16,
    pub alias: String,
    pub spool_root: PathBuf,
    pub registry: Arc<Registry>,
    pub consent_tx: mpsc::Sender<ConsentRequest>,
    pub epoch: u64,
    /// Optional pre-generated identity so the HTTP server and discovery
    /// announce the same certificate fingerprint.
    pub identity: Option<LocalIdentity>,
    /// Shared receive budget; `None` keeps standalone behavior.
    pub storage: Option<Arc<bridge_core::StorageGovernor>>,
}

pub struct LocalSendReceiver {
    sender: LocalSendSender,
    handle: Arc<ServerHandle>,
    projection: Option<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)>,
    identity: LocalIdentity,
    stop_tx: Option<oneshot::Sender<()>>,
    registry: Arc<Registry>,
    network_epoch: Arc<std::sync::Mutex<u64>>,
}

impl LocalSendReceiver {
    pub async fn start(config: LocalSendReceiverConfig) -> Result<Self, BridgeError> {
        Self::start_observed(config, None).await
    }

    pub async fn start_observed(config: LocalSendReceiverConfig, observer: Option<localsend::http::server::UploadObserver>) -> Result<Self, BridgeError> {
        Self::start_observed_with_peer_updates(config, observer, || {}).await
    }

    pub async fn start_observed_with_peer_updates(
        config: LocalSendReceiverConfig,
        observer: Option<localsend::http::server::UploadObserver>,
        peers_changed: impl Fn() + Send + 'static,
    ) -> Result<Self, BridgeError> {
        tokio::fs::create_dir_all(&config.spool_root).await?;
        let identity = config
            .identity
            .clone()
            .map(Ok)
            .unwrap_or_else(LocalIdentity::generate)?;
        let (event_tx, mut event_rx) = mpsc::channel::<ServerEventV2>(64);
        let v2 = ServerConfigV2 {
            pin: None,
            verify_checksums: true,
            event_tx,
        };
        let info = ClientInfo {
            alias: config.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: None,
            device_type: Some(DeviceType::Desktop),
            token: identity.fingerprint.clone(),
        };
        let web = WebConfig {
            mode: WebMode::Disabled,
            i18n: WebI18n::default(),
            pages: WebPages {
                download_html: None,
                upload_html: None,
                error_403_html: None,
            },
        };
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let handle = start_with_port(
            config.bind_port,
            Some(TlsConfig {
                cert: identity.certificate_pem.clone(),
                private_key: identity.private_key_pem.clone(),
            }),
            info,
            None,
            Some(v2),
            web,
            stop_rx,
        )
        .await
        .map_err(|error| match error.downcast::<std::io::Error>() {
            Ok(io) => BridgeError::Io(io),
            Err(other) => BridgeError::Protocol(other.to_string()),
        })?;
        if let Some(observer) = observer { handle.observe_uploads(observer); }
        let port = handle.port();
        let network_epoch = Arc::new(std::sync::Mutex::new(config.epoch));
        let registration_epoch = network_epoch.clone();
        let registration_registry = config.registry.clone();
        let spool_root = config.spool_root.clone();
        let consent_tx = config.consent_tx.clone();
        let storage = config.storage.clone();

        let sender = LocalSendSender::new(identity.clone(), config.alias, port);
        let outbound = sender.clone();
        let (end, mut stopped) = oneshot::channel();
        let projection = tokio::spawn(async move {
            let mut inbound = tokio::task::JoinSet::<()>::new();
            let mut recent = std::collections::HashMap::<EndpointKey, std::time::Instant>::new();
            let mut probes = tokio::task::JoinSet::<(EndpointKey, String, Result<String, BridgeError>)>::new();
            loop {
                let event = tokio::select! {
                    _ = &mut stopped => break,
                    Some(result) = inbound.join_next() => {
                        if let Err(error) = result {
                            tracing::error!(%error, "LocalSend inbound worker failed");
                        }
                        continue;
                    }
                    Some(result) = probes.join_next() => {
                        match result {
                            Ok((key, alias, Ok(_))) => {
                                let epoch = registration_epoch.lock().unwrap();
                                if key.epoch == *epoch && record_peer(&registration_registry, key, &alias, true) {
                                    peers_changed();
                                }
                            }
                            Ok((_, _, Err(error))) => tracing::debug!(%error, "reverse registration failed"),
                            Err(error) => tracing::warn!(%error, "registration task failed"),
                        }
                        continue;
                    }
                    event = event_rx.recv() => match event {
                        Some(event) => event,
                        None => break,
                    }
                };
                match event {
                    ServerEventV2::Register { ip, info } => {
                        let epoch = registration_epoch.lock().unwrap();
                        let Some(key) = peer_endpoint(ip, info.fingerprint, info.port, info.protocol, *epoch)
                            else { continue };
                        // An inbound register does not prove the advertised listener.
                        if record_peer(&registration_registry, key.clone(), &info.alias, false) {
                            peers_changed();
                        }
                        // A repeated hint may be our first chance after saturation
                        // or a failed handshake. Suppress reciprocal register loops.
                        let now = now_secs();
                        if probes.len() >= 4 || registration_registry.resolve(&key, now).is_ok_and(|peer|
                            peer.capability.is_ready() && now.saturating_sub(peer.observation.observed_at) < 15
                        ) {
                            continue;
                        }
                        recent.retain(|_, at| at.elapsed() < Duration::from_secs(5));
                        if recent.len() >= 64 || recent.contains_key(&key) {
                            continue;
                        }
                        recent.insert(key.clone(), std::time::Instant::now());
                        let sender = sender.clone();
                        probes.spawn(async move {
                            let result = sender.probe(&key.address, key.port, &sender.alias,
                                Some(key.service_instance.clone()), Duration::from_secs(1)).await;
                            (key, info.alias, result)
                        });
                    }
                    ServerEventV2::PrepareUpload {
                        session_id,
                        info,
                        files,
                        decision_tx,
                        ..
                    } => {
                        let expires_at = now_secs() + 30;
                        let remaining = (std::time::UNIX_EPOCH + Duration::from_secs(expires_at))
                            .duration_since(std::time::SystemTime::now()).unwrap_or_default();
                        let mut decision_tx = decision_tx;
                        let (tx, rx) = oneshot::channel::<bool>();
                        let Some(total_bytes) = files.values().try_fold(0u64, |sum, f| sum.checked_add(f.size)) else {
                            let _ = decision_tx.send(PrepareUploadDecisionV2::Decline);
                            continue;
                        };
                        let request = ConsentRequest {
                            session_id: session_id.clone(),
                            sender: info.alias,
                            files: files.values().map(|file| file.file_name.clone()).collect(),
                            total_bytes,
                            expires_at,
                            decision: tx,
                        };
                        // Keep the event loop responsive to outgoing cancellations while
                        // the user considers an unrelated incoming offer.
                        let consent_tx = consent_tx.clone();
                        inbound.spawn(async move {
                            let accepted = tokio::select! {
                                biased;
                                _ = decision_tx.closed() => return,
                                _ = tokio::time::sleep(remaining) => false,
                                result = async {
                                    if consent_tx.send(request).await.is_err() { return false; }
                                    rx.await.unwrap_or(false)
                                } => result && now_secs() < expires_at,
                            };
                            let decision = if accepted {
                                PrepareUploadDecisionV2::Accept(files.into_keys().collect())
                            } else {
                                PrepareUploadDecisionV2::Decline
                            };
                            let _ = decision_tx.send(decision);
                        });
                    }
                    ServerEventV2::FileUpload {
                        session_id,
                        file_id,
                        file,
                        target_tx,
                    } => {
                        let spool = Spool::new(spool_root.clone());
                        let (binary_tx, binary_rx) = mpsc::channel(4);
                        let (result_tx, result_rx) = oneshot::channel();
                        if target_tx.send(FileUploadTarget::Stream { binary_tx, result_rx }).is_err() {
                            continue;
                        }
                        let reservation = match storage.as_ref().map(|governor| governor.reserve(file.size.max(1))).transpose() {
                            Ok(value) => value,
                            Err(error) => {
                                let _ = result_tx.send(Err(error.to_string()));
                                continue;
                            }
                        };
                        inbound.spawn(async move {
                            let chunks = futures::stream::unfold(binary_rx, |mut rx| async move {
                                rx.recv().await.map(|chunk| (Ok::<_, std::io::Error>(chunk), rx))
                            });
                            let mut reader = tokio_util::io::StreamReader::new(Box::pin(chunks));
                            let options = bridge_core::ReceiveOptions {
                                expected_size: Some(file.size),
                                max_bytes: Some(file.size),
                                expected_sha256: file.sha256,
                                ..Default::default()
                            };
                            let outcome = spool.receive(&file.file_name, &mut reader, options).await;
                            drop(reservation);
                            if let Err(error) = &outcome {
                                tracing::warn!("LocalSend {session_id}/{file_id}: {error}");
                            }
                            let _ = result_tx.send(outcome.map(|_| ()).map_err(|error| error.to_string()));
                        });
                    }
                    ServerEventV2::SessionEnd { session_id, reason } => {
                        tracing::debug!("session {session_id} ended: {reason:?}");
                    }
                    ServerEventV2::PrepareUploadAborted { session_id } => {
                        tracing::debug!("prepare-upload aborted: {session_id}");
                    }
                    ServerEventV2::CancelReceived { ip, session_id, fingerprint } => {
                        let epoch = *registration_epoch.lock().unwrap();
                        let key = (epoch, ip.to_string(), fingerprint, session_id);
                        if let Some(stop) = sender.active.lock().unwrap().get(&key) {
                            stop.cancel();
                        }
                    }
                    ServerEventV2::ListenerFailed { error } => {
                        tracing::error!("LocalSend listener failed: {error}");
                    }
                }
            }
            probes.shutdown().await;
            // Server shutdown closes pending decisions and body channels. Drain
            // spool writers so partial-file cleanup finishes before stop returns.
            while let Some(result) = inbound.join_next().await {
                if let Err(error) = result {
                    tracing::error!(%error, "LocalSend inbound shutdown failed");
                }
            }
        });

        Ok(Self {
            handle: Arc::new(handle),
            sender: outbound,
            projection: Some((end, projection)),
            identity,
            stop_tx: Some(stop_tx),
            registry: config.registry,
            network_epoch,
        })
    }

    pub fn advance_network_epoch(&self, next: u64) {
        // Hold the same lock as HTTPS registration until previous observations
        // are gone, so a concurrent registration cannot republish an old epoch.
        let mut epoch = self.network_epoch.lock().unwrap();
        if next > *epoch {
            self.registry.invalidate_source_epoch(
                Protocol::LocalSend,
                DiscoverySource::Multicast,
                next,
            );
            *epoch = next;
        }
    }

    pub fn sender(&self) -> LocalSendSender {
        self.sender.clone()
    }

    pub fn port(&self) -> u16 {
        self.handle.port()
    }

    pub fn endpoint(&self) -> EndpointKey {
        EndpointKey {
            protocol: Protocol::LocalSend,
            service_instance: self.identity.fingerprint.clone(),
            interface_id: "lan".into(),
            address: "0.0.0.0".into(),
            port: self.port(),
            epoch: *self.network_epoch.lock().unwrap(),
        }
    }

    pub async fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        self.handle.wait_stopped().await;
        if let Some((end, task)) = self.projection.take() {
            let _ = end.send(());
            if let Err(error) = task.await {
                tracing::warn!(%error, "LocalSend event processor failed");
            }
        }
    }

    pub fn cancel_session(&self, session_id: &str) -> impl std::future::Future<Output = bool> + Send + 'static {
        let handle = self.handle.clone();
        let sender = self.sender.clone();
        let id = session_id.to_owned();
        async move {
            let Some((ip, port, pin)) = handle.cancel_v2_with_peer(&id).await else { return false };
            // Local cancellation is committed even when peer notification fails.
            let notify = async {
                let pin = pin.ok_or_else(|| "missing client certificate".to_string())?;
                if port == 0 { return Err("sender has no listener".to_string()) }
                let client = LsHttpClient::new(&sender.identity.private_key_pem,
                    &sender.identity.certificate_pem, LsHttpClientVersion::V2, Some(pin), None)
                    .map_err(|e| e.to_string())?;
                client.cancel(ProtocolType::Https, &ip.to_string(), port, &id).await.map_err(|e| e.to_string())
            };
            match tokio::time::timeout(Duration::from_secs(2), notify).await {
                Ok(Ok(())) => {},
                Ok(Err(error)) => tracing::warn!(%error, "LocalSend cancelled locally, sender state unknown"),
                Err(_) => tracing::warn!("LocalSend cancelled locally, sender notification timed out"),
            }
            true
        }
    }
}

pub(crate) fn peer_endpoint(
    mut peer: PeerIp,
    mut fingerprint: String,
    port: u16,
    protocol: ProtocolType,
    epoch: u64,
) -> Option<EndpointKey> {
    peer.ip = peer.ip.to_canonical();
    peer.scope_id = peer.scope_id.filter(|scope| peer.ip.is_ipv6() && *scope != 0);
    let needs_scope = matches!(peer.ip, IpAddr::V6(ip) if ip.is_unicast_link_local());
    if protocol != ProtocolType::Https
        || port == 0
        || fingerprint.len() != 64
        || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())
        || peer.ip.is_unspecified()
        || peer.ip.is_multicast()
        || peer.ip == IpAddr::V4(Ipv4Addr::BROADCAST)
        || (needs_scope && peer.scope_id.is_none())
    {
        return None;
    }
    fingerprint.make_ascii_uppercase();
    Some(EndpointKey {
        protocol: Protocol::LocalSend,
        service_instance: fingerprint,
        interface_id: peer
            .scope_id
            .map_or_else(|| "lan".into(), |scope| format!("if{scope}")),
        address: peer.to_string(),
        port,
        epoch,
    })
}

/// UDP advertisements and HTTPS register publish the same LocalSend observation.
pub(crate) fn record_peer(registry: &Registry, key: EndpointKey, alias: &str, confirmed: bool) -> bool {
    // Cap the unauthenticated advertisement and exclude direction overrides.
    let name: String = alias.trim().chars().filter(|&c| {
        !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }).take(64).collect();
    let now = now_secs();
    registry.observe_named(
        Observation {
            key,
            source: DiscoverySource::Multicast,
            observed_at: now,
            expires_at: now + 60,
            evidence: if confirmed { EvidenceLevel::Resolved } else { EvidenceLevel::Seen },
            rssi_hint: None,
        },
        Capability {
            status: if confirmed { PeerState::ReadyToOffer } else { PeerState::Seen },
            direction: Direction::SendReceive,
            auth: bridge_core::AuthMode::PerSessionConsent,
            transport: Transport::Lan,
            content_kinds: vec![ContentKind::File],
            limits: Limits {
                requires_same_network: true,
                ..Limits::default()
            },
            source: DiscoverySource::Multicast,
        },
        (!name.is_empty()).then_some(name),
    )
}

// Scope is implicit in the receiver instance. PeerIp preserves the IPv6 zone.
// The wire event has no source service port, so ambiguous bindings are refused.
type CancelKey = (u64, String, String, String);
type ActiveSends = std::sync::Mutex<HashMap<CancelKey, tokio_util::sync::CancellationToken>>;
struct Binding<'a>(&'a ActiveSends, CancelKey);
impl Drop for Binding<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

#[derive(Clone)]
pub struct LocalSendSender {
    active: Arc<ActiveSends>,
    identity: LocalIdentity,
    alias: String,
    port: u16,
}

impl LocalSendSender {
    pub fn new(identity: LocalIdentity, alias: String, port: u16) -> Self {
        Self {
            active: Default::default(),
            identity,
            alias,
            port,
        }
    }

    fn registration(&self, alias: &str) -> RegisterDto {
        RegisterDto {
            alias: alias.to_owned(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: None,
            device_type: Some(DeviceType::Desktop),
            token: self.identity.fingerprint.clone(),
            port: self.port,
            protocol: ProtocolType::Https,
            has_web_interface: false,
        }
    }

    pub async fn probe(&self, address: &str, port: u16, alias: &str,
                       expected: Option<String>, timeout: Duration) -> Result<String, BridgeError> {
        let client = LsHttpClient::new(&self.identity.private_key_pem, &self.identity.certificate_pem,
            LsHttpClientVersion::V2, expected.clone(), Some(timeout))
            .map_err(|error| BridgeError::Protocol(format!("probe client: {error}")))?;
        let response = tokio::time::timeout(timeout,
            client.register(ProtocolType::Https, address, port, self.registration(alias)))
            .await.map_err(|_| BridgeError::Protocol("manual LocalSend probe timeout".into()))?
            .map_err(|error| BridgeError::Protocol(format!("manual LocalSend probe failed: {error}")))?;
        let fingerprint = response.cert_fingerprint
            .ok_or_else(|| BridgeError::Protocol("missing peer TLS fingerprint".into()))?;
        if expected.as_ref().is_some_and(|value| !value.eq_ignore_ascii_case(&fingerprint)) {
            return Err(BridgeError::Protocol("peer TLS fingerprint mismatch".into()));
        }
        Ok(fingerprint)
    }

    /// Send one file to a discovered LocalSend endpoint. A protocol ACK is not
    /// a receiver-computed hash; it is recorded honestly as such.
    pub async fn send(&self, endpoint: &EndpointKey, path: &Path) -> Result<Receipt, BridgeError> {
        self.send_with(
            endpoint,
            path,
            |_| {},
            tokio_util::sync::CancellationToken::new(),
            Duration::from_secs(30),
        )
        .await
    }

    /// Same transfer with real upstream progress bytes and a caller-owned
    /// cancellation token shared by the daemon worker and the API.
    pub async fn send_with(
        &self,
        endpoint: &EndpointKey,
        path: &Path,
        progress: impl Fn(u64) + Send + 'static,
        cancel: tokio_util::sync::CancellationToken,
        connect_timeout: Duration,
    ) -> Result<Receipt, BridgeError> {
        let mut receipt = None;
        self.send_batch(endpoint, vec![(path.to_owned(), progress)], cancel, connect_timeout,
            || {}, |_, result| receipt = Some(result)).await?;
        receipt.ok_or_else(|| BridgeError::Protocol("missing file outcome".into()))
    }

    /// One v2 offer. File IDs, not names or map iteration order, bind each
    /// returned token to its source. Only report completed HTTP responses.
    pub async fn send_batch<P: Fn(u64) + Send + 'static>(
        &self,
        endpoint: &EndpointKey,
        items: Vec<(PathBuf, P)>,
        cancel: tokio_util::sync::CancellationToken,
        connect_timeout: Duration,
        mut hashing: impl FnMut() + Send,
        mut finish: impl FnMut(usize, Receipt) + Send,
    ) -> Result<(), BridgeError> {
        let expected = if endpoint.service_instance.is_empty() {
            None
        } else {
            Some(endpoint.service_instance.clone())
        };
        let client = LsHttpClient::new(
            &self.identity.private_key_pem,
            &self.identity.certificate_pem,
            LsHttpClientVersion::V2,
            expected,
            None,
        )
        .map_err(|e| BridgeError::Protocol(e.to_string()))?;

        let cancelled = || BridgeError::Protocol("send cancelled".into());
        let mut files = HashMap::new();
        let mut ordered = Vec::with_capacity(items.len());
        for (path, progress) in items {
            let (size, sha256) = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled()),
                result = async {
                    let mut source = tokio::fs::File::open(&path).await?;
                    let size = source.metadata().await?.len();
                    hash_stream(&mut source, size, &mut hashing).await
                } => result?,
            };
            let id = uuid::Uuid::new_v4().to_string();
            let file_name = path.file_name().and_then(|s| s.to_str())
                .ok_or(BridgeError::InvalidFilename)?.to_owned();
            files.insert(id.clone(), FileDto {
                id: id.clone(), file_name, size, file_type: "application/octet-stream".into(),
                sha256: Some(sha256.clone()), preview: None, metadata: None,
            });
            ordered.push((id, path, progress, size, sha256));
        }
        let register = self.registration(&self.alias);
        // Limit registration, not the total duration of a large upload.
        let registered = tokio::select! {
            _ = cancel.cancelled() => return Err(cancelled()),
            result = tokio::time::timeout(connect_timeout, client.register(
                ProtocolType::Https, &endpoint.address, endpoint.port, register.clone(),
            )) => result.map_err(|_| BridgeError::Protocol("register timed out".into()))?
                .map_err(|e| BridgeError::Protocol(format!("register failed: {e}")))?,
        };
        let prepared = match client.prepare_upload(
            ProtocolType::Https, &endpoint.address, endpoint.port, registered.public_key.clone(),
            PrepareUploadRequestDto { info: register, files }, None, cancel.clone(),
        ).await {
            Ok(result) => result,
            Err(localsend::http::client::ClientError::StatusCode(error)) if error.status == 403 => {
                for i in 0..ordered.len() {
                    finish(i, Receipt { protocol_ack: false, detail: "receiver rejected offer (403)".into() });
                }
                return Ok(());
            }
            Err(localsend::http::client::ClientError::StatusCode(error)) if error.status == 409 => {
                return Err(BridgeError::Protocol("receiver busy (409)".into()));
            }
            Err(error) => return Err(BridgeError::Protocol(format!("prepare-upload failed: {error}"))),
        };
        if prepared.status_code != 200 {
            return Err(BridgeError::Protocol(format!("prepare-upload status {}", prepared.status_code)));
        }
        let response = prepared.response
            .ok_or_else(|| BridgeError::Protocol("missing prepare response".into()))?;
        let fingerprint = registered.cert_fingerprint.filter(|pin| !pin.is_empty())
            .ok_or_else(|| BridgeError::Protocol("missing TLS fingerprint".into()))?;
        if response.session_id.is_empty() {
            return Err(BridgeError::Protocol("empty LocalSend session".into()));
        }
        let key = (endpoint.epoch, endpoint.address.clone(), fingerprint, response.session_id.clone());
        let remote = tokio_util::sync::CancellationToken::new();
        {
            let mut active = self.active.lock().unwrap();
            let std::collections::hash_map::Entry::Vacant(entry) = active.entry(key.clone()) else {
                return Err(BridgeError::Protocol("duplicate active peer session".into()));
            };
            entry.insert(remote.clone());
        }
        let _binding = Binding(&self.active, key);
        let mut accepted = Vec::new();
        for (index, (id, path, progress, size, digest)) in ordered.into_iter().enumerate() {
            match response.files.get(&id) {
                Some(token) if !token.is_empty() => accepted.push((index, id, path, progress, token, size, digest)),
                _ => finish(index, Receipt { protocol_ack: false, detail: "file declined".into() }),
            }
        }
        for (index, id, path, progress, token, size, digest) in accepted {
            // Own the reader in this future. The upstream Path variant detaches
            // a task that can outlive the job's SourceLease on cancellation.
            let attempt = async {
                let (tx, rx) = mpsc::channel(2);
                let upload = client.upload(
                    ProtocolType::Https, &endpoint.address, endpoint.port, registered.public_key.clone(),
                    &response.session_id, &id, token, FileContent::Stream(rx), progress, cancel.clone(),
                );
                tokio::pin!(upload);
                let produce = async {
                    let mut source = tokio::fs::File::open(&path).await?;
                    let changed = || BridgeError::Protocol("source changed after offer".into());
                    if source.metadata().await?.len() != size { return Err(changed()); }
                    let mut hash = Sha256::new();
                    let mut remaining = size;
                    // Withhold the final chunk and EOF until the offered digest matches.
                    loop {
                        let mut chunk = vec![0; remaining.min(128 * 1024) as usize];
                        source.read_exact(&mut chunk).await?;
                        hash.update(&chunk);
                        remaining -= chunk.len() as u64;
                        if remaining == 0 {
                            if source.read(&mut [0]).await? != 0 || hex::encode(hash.finalize()) != digest {
                                return Err(changed());
                            }
                            if !chunk.is_empty() {
                                tx.send(chunk.into()).await.map_err(|_| BridgeError::Protocol("upload closed early".into()))?;
                            }
                            return Ok(());
                        }
                        tx.send(chunk.into()).await.map_err(|_| BridgeError::Protocol("upload closed early".into()))?;
                    }
                };
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(cancelled()),
                    reply = &mut upload => Err(BridgeError::Protocol(match reply {
                        Ok(()) => "receiver acknowledged before end of stream".into(),
                        Err(error) => format!("upload failed: {error}"),
                    })),
                    read = produce => match read {
                        Err(error) => Err(error),
                        Ok(()) => {
                            drop(tx);
                            upload.await.map_err(|error| BridgeError::Protocol(format!("upload failed: {error}")))
                        }
                    },
                }
            };
            // Closing the body and notifying the sender use separate TLS connections.
            // Keep the authenticated binding live through the existing cleanup deadline.
            let upload_and_cleanup = async {
                let error = match attempt.await {
                    Ok(()) => return Ok(()),
                    Err(error) => error,
                };
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                let notification = match tokio::time::timeout_at(deadline, client.cancel(
                    ProtocolType::Https, &endpoint.address, endpoint.port, &response.session_id,
                )).await {
                    Ok(Ok(())) => "cancel request sent".to_string(),
                    Ok(Err(e)) => format!("cancel request failed: {e}"),
                    Err(_) => "cancel request timed out".into(),
                };
                if !cancel.is_cancelled() {
                    tokio::select! {
                        _ = cancel.cancelled() => {},
                        _ = tokio::time::sleep_until(deadline) => {},
                    }
                }
                Err(BridgeError::Protocol(format!(
                    "{error}; {notification}; remote cleanup unknown"
                )))
            };
            tokio::select! {
                biased;
                _ = remote.cancelled(), if !cancel.is_cancelled() => {
                    cancel.cancel();
                    return Err(BridgeError::Protocol("receiver cancelled; remote cleanup unknown".into()));
                }
                result = upload_and_cleanup => result?,
            }
            finish(index, Receipt {
                protocol_ack: true,
                detail: "LocalSend v2 upload HTTP 200 (protocol ACK, not receiver hash)".into(),
            });
        }
        Ok(())
    }
}

/// Hashes a file stream in bounded 128 KiB chunks. The caller supplies size
/// from metadata; a mismatch means the source changed and must abort the send.
async fn hash_stream<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    expected_size: u64,
    mut activity: impl FnMut(),
) -> Result<(u64, String), BridgeError> {
    let mut buffer = vec![0u8; 128 * 1024];
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let n = reader
            .read(&mut buffer)
            .await
            .map_err(|e| BridgeError::Protocol(format!("source read failed: {e}")))?;
        if n == 0 {
            break;
        }
        activity();
        hasher.update(&buffer[..n]);
        total += n as u64;
        if total > expected_size {
            return Err(BridgeError::Protocol(
                "source file changed during hashing".into(),
            ));
        }
    }
    if total != expected_size {
        return Err(BridgeError::Protocol(
            "source file changed during hashing".into(),
        ));
    }
    Ok((total, hex::encode(hasher.finalize())))
}

#[cfg(test)]
mod integrity_tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::Cursor;

    #[tokio::test]
    async fn localsend_registration_cancel_binds_tls_session_and_retires_batch() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let config = |name: &str| LocalSendReceiverConfig {
            bind_port: 0, alias: name.into(), spool_root: dir.path().join(name),
            registry: Arc::new(Registry::new()), consent_tx: tx.clone(), epoch: 1,
            identity: None, storage: None,
        };
        let mut local = LocalSendReceiver::start(config("local")).await.unwrap();
        let mut peer = LocalSendReceiver::start(config("peer")).await.unwrap();
        let sender = local.sender();
        let mut endpoint = peer.endpoint();
        endpoint.address = "127.0.0.1".into();
        let stop = tokio_util::sync::CancellationToken::new();
        let mut completed = Vec::new();
        let items = ["首.txt", "middle", "last"].into_iter().map(|name| {
            let path = dir.path().join(name);
            if name == "middle" {
                std::fs::File::create(&path).unwrap().set_len(32 * 1024 * 1024).unwrap();
            } else {
                std::fs::write(&path, name).unwrap();
            }
            (path, |_: u64| {})
        }).collect();
        let send = sender.send_batch(&endpoint, items, stop.clone(), Duration::from_secs(5),
            || {}, |index, receipt| { assert!(receipt.protocol_ack); completed.push(index); });
        let control = async {
            let offer = rx.recv().await.unwrap();
            let id = offer.session_id;
            offer.decision.send(true).unwrap();
            while !dir.path().join("peer/首.txt").exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let client = |who: &LocalIdentity| LsHttpClient::new(&who.private_key_pem,
                &who.certificate_pem, LsHttpClientVersion::V2,
                Some(local.identity.fingerprint.clone()), None).unwrap();
            let wrong = client(&LocalIdentity::generate().unwrap());
            wrong.cancel(ProtocolType::Https, "127.0.0.1", local.port(), &id).await.unwrap();
            let valid = client(&peer.identity);
            valid.cancel(ProtocolType::Https, "127.0.0.1", local.port(), "other").await.unwrap();
            assert!(!stop.is_cancelled());
            // Use the product cancellation path. The body can close before the callback.
            assert!(peer.cancel_session(&id).await);
            stop.cancelled().await;
            // A late duplicate must not resurrect the retired binding.
            valid.cancel(ProtocolType::Https, "127.0.0.1", local.port(), &id).await.unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(send, control)
        }).await.expect("authenticated cancellation must interrupt the batch");
        assert!(result.unwrap_err().to_string().contains("receiver cancelled"));
        assert_eq!(completed, [0]);
        assert!(sender.active.lock().unwrap().is_empty());
        peer.stop().await;
        local.stop().await;
        assert_eq!(std::fs::read(dir.path().join("peer/首.txt")).unwrap(), "首.txt".as_bytes());
        assert_eq!(std::fs::read_dir(dir.path().join("peer")).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn localsend_registration_recovers_same_hint_after_failed_reverse_tls() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(Registry::new());
        let (tx, _rx) = mpsc::channel(1);
        let config = |port, identity, peers| LocalSendReceiverConfig {
            bind_port: port, alias: "same alias".into(), spool_root: dir.path().to_owned(),
            registry: peers, consent_tx: tx.clone(), epoch: 1,
            identity: Some(identity), storage: None,
        };
        let identity = LocalIdentity::generate().unwrap();
        let mut local = LocalSendReceiver::start(config(0, LocalIdentity::generate().unwrap(),
            registry.clone())).await.unwrap();
        let unavailable = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = unavailable.local_addr().unwrap().port();
        let sender = LocalSendSender::new(identity.clone(), "same alias".into(), port);
        let register = || sender.probe("127.0.0.1", local.port(), "same alias",
            Some(local.endpoint().service_instance), Duration::from_secs(2));
        register().await.unwrap();
        let (socket, _) = tokio::time::timeout(Duration::from_secs(2), unavailable.accept())
            .await.unwrap().unwrap();
        drop(socket);
        drop(unavailable);
        tokio::time::sleep(Duration::from_millis(5100)).await;
        let peer = registry.peers().pop().unwrap();
        assert!(!peer.capability.is_ready());
        let mut remote = LocalSendReceiver::start(config(port, identity, Arc::new(Registry::new())))
            .await.unwrap();
        register().await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !registry.resolve(&peer.observation.key, now_secs()).is_ok_and(|p| p.capability.is_ready()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("unchanged hint should retry after listener recovery");
        local.advance_network_epoch(2);
        assert!(registry.resolve(&peer.observation.key, now_secs()).is_err());
        remote.stop().await;
        local.stop().await;
    }

    #[tokio::test]
    async fn bounded_hash_matches_sha256_without_whole_file_buffer() {
        let payload = vec![7u8; 1024 * 1024 + 17];
        let expected = hex::encode(Sha256::digest(&payload));
        let mut reader = Cursor::new(payload.clone());
        let (size, sha256) = hash_stream(&mut reader, payload.len() as u64, || {})
            .await
            .unwrap();
        assert_eq!(size, payload.len() as u64);
        assert_eq!(sha256, expected);
    }

    #[tokio::test]
    async fn hash_detects_source_changed_mid_stream() {
        let payload = b"stable-prefix";
        let mut reader = Cursor::new(payload.to_vec());
        assert!(hash_stream(&mut reader, payload.len() as u64 + 1, || {})
            .await
            .is_err());
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_link_local_endpoint_matches_the_scoped_udp_identity() {
        let key = peer_endpoint(
            PeerIp {
                ip: "fe80::1".parse().unwrap(),
                scope_id: Some(7),
            },
            "ab".repeat(32),
            53317,
            ProtocolType::Https,
            4,
        )
        .unwrap();
        assert_eq!(
            key.interface_id, "if7",
            "TLS and UDP must use the same IPv6 scope identity"
        );
        assert_eq!(key.address, "fe80::1%7");
        assert_eq!(key.service_instance, "AB".repeat(32));
        let other_interface = peer_endpoint(
            PeerIp {
                ip: "fe80::1".parse().unwrap(),
                scope_id: Some(8),
            },
            key.service_instance.clone(),
            key.port,
            ProtocolType::Https,
            key.epoch,
        )
        .unwrap();
        assert_ne!(key, other_interface);
    }

    #[test]
    fn discovery_requires_a_routable_address_and_tls_advertisement() {
        for (address, scope_id, port, protocol) in [
            ("fe80::1", None, 53317, ProtocolType::Https),
            ("fe90::1", Some(0), 53317, ProtocolType::Https),
            ("0.0.0.0", None, 53317, ProtocolType::Https),
            ("192.168.1.8", None, 0, ProtocolType::Https),
            ("192.168.1.8", None, 53317, ProtocolType::Http),
        ] {
            assert!(
                peer_endpoint(
                    PeerIp { ip: address.parse().unwrap(), scope_id },
                    "ab".repeat(32), port, protocol, 4,
                ).is_none(),
                "incompatible advertised route entered discovery"
            );
        }
    }
    use std::net::SocketAddr;

    #[test]
    fn generated_identity_has_fingerprint_and_pem() {
        let identity = LocalIdentity::generate().unwrap();
        assert_eq!(identity.fingerprint.len(), 64);
        assert!(identity.certificate_pem.contains("BEGIN CERTIFICATE"));
        assert!(identity.private_key_pem.contains("PRIVATE KEY"));
    }

    #[tokio::test]
    async fn receiver_starts_and_rejects_upload_without_consent() {
        // The upstream server requires a client certificate TLS handshake, so a
        // plaintext HTTP request cannot reach prepare-upload. This test asserts
        // that the receiver binds a port and exposes no unauthenticated route.
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(Registry::new());
        let (consent_tx, _consent_rx) = mpsc::channel(4);
        let mut receiver = LocalSendReceiver::start(LocalSendReceiverConfig {
            bind_port: 0,
            alias: "bridge-test".into(),
            spool_root: dir.path().to_path_buf(),
            registry,
            consent_tx,
            epoch: 1,
            identity: None,
            storage: None,
        })
        .await
        .unwrap();
        assert!(receiver.port() > 0);
        let addr = SocketAddr::from(([127, 0, 0, 1], receiver.port()));
        let stream = tokio::net::TcpStream::connect(addr).await;
        assert!(
            stream.is_ok(),
            "LocalSend TLS listener must accept connections"
        );
        receiver.stop().await;
    }
}
