//! Quick Share engine integration using the pinned GPL-3.0 rqs_lib upstream.
//!
//! This module is feature-gated and NOT part of the default product release.
//! It uses the same RQS service, discovery and SendInfo channel as upstream
//! `app_send` / `rx_service`, but replaces auto-accept with DropBridge consent.

use bridge_core::{
    AuthMode, BridgeError, Capability, ContentKind, Direction, DiscoverySource, EndpointKey,
    Limits, PeerState, Protocol, Transport,
};
use rqs_lib::channel::{ChannelMessage, Message, TransferAction, TransferKind};
use rqs_lib::manager::SendInfo;
pub use rqs_lib::EndpointInfo;
use rqs_lib::{OutboundPayload, TransferState, Visibility, RQS};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QsOutcome {
    Finished,
    Cancelled,
    Rejected,
    Disconnected,
    Failed(String),
}

pub fn map_state(state: &TransferState) -> Option<QsOutcome> {
    match state {
        TransferState::Finished => Some(QsOutcome::Finished),
        TransferState::Cancelled => Some(QsOutcome::Cancelled),
        TransferState::Rejected => Some(QsOutcome::Rejected),
        TransferState::Disconnected => Some(QsOutcome::Disconnected),
        _ => None,
    }
}

/// Protocol-driven progress label from a real engine message.
pub fn progress_state(message: &ChannelMessage) -> Option<String> {
    if let Message::Client(client) = &message.msg {
        client.state.as_ref().map(|state| format!("{state:?}"))
    } else {
        None
    }
}

/// Terminal outcome correlated to a real engine message id.
pub fn inbound_terminal_outcome(message: &ChannelMessage) -> Option<QsOutcome> {
    if let Message::Client(client) = &message.msg {
        if client.kind != TransferKind::Inbound { return None; }
        client.state.as_ref().and_then(map_state)
    } else {
        None
    }
}

pub fn inbound_ack_bytes(message: &ChannelMessage) -> Option<u64> {
    let client = message.msg.as_client()?;
    if client.kind != TransferKind::Inbound { return None; }
    Some(client.metadata.as_ref()?.ack_bytes)
}

/// Maps a real discovered RQS endpoint into DropBridge's endpoint identity.
/// Only `id`/`fullname` from upstream discovery are used; nothing is invented.
pub fn endpoint_key(endpoint: &EndpointInfo, epoch: u64) -> EndpointKey {
    let service_instance = if endpoint.id.is_empty() {
        endpoint.fullname.clone()
    } else {
        endpoint.id.clone()
    };
    EndpointKey {
        protocol: Protocol::QuickShare,
        service_instance,
        interface_id: "lan".into(),
        address: endpoint.ip.clone().unwrap_or_default(),
        port: endpoint
            .port
            .as_ref()
            .and_then(|port| port.parse::<u16>().ok())
            .unwrap_or(0),
        epoch,
    }
}

/// Honest capability of a Quick Share peer discovered by a running engine.
/// A BLE/mDNS sighting alone is never promoted to READY by the caller.
pub fn capability() -> Capability {
    Capability {
        status: PeerState::ReadyToOffer,
        direction: Direction::SendReceive,
        auth: AuthMode::PerSessionConsent,
        transport: Transport::Lan,
        content_kinds: vec![ContentKind::File],
        limits: Limits {
            requires_same_network: true,
            ..Default::default()
        },
        source: DiscoverySource::Mdns,
    }
}

/// Integrity record for a file actually written by the upstream receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QsReceivedFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// Verifies files the real RQS receiver wrote into `dir`. Names are validated
/// before joining, and hashing streams in bounded chunks.
pub fn finalize_received_files(
    dir: &Path,
    expected: &[String],
) -> Result<Vec<QsReceivedFile>, BridgeError> {
    let mut out = Vec::with_capacity(expected.len());
    for name in expected {
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
        {
            return Err(BridgeError::InvalidFilename);
        }
        let path = dir.join(name);
        let mut file = std::fs::File::open(&path)?;
        let metadata = file.metadata()?;
        let mut buffer = vec![0u8; 128 * 1024];
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        loop {
            let read = std::io::Read::read(&mut file, &mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            total = total.saturating_add(read as u64);
        }
        if total != metadata.len() {
            return Err(BridgeError::Protocol(format!(
                "Quick Share received file changed during hashing: {name}"
            )));
        }
        out.push(QsReceivedFile {
            name: name.clone(),
            size: total,
            sha256: hex::encode(hasher.finalize()),
        });
    }
    Ok(out)
}

/// Incoming offer delivered to the daemon consent layer.
#[derive(Debug)]
pub struct QsReceiveRequest {
    pub id: String,
    pub files: Vec<(String, PathBuf)>,
    pub size: u64,
    pub decision: oneshot::Sender<bool>,
    pub accept_dispatched: oneshot::Receiver<()>,
}

/// Owns the real RQS service. No separate fake session state is maintained.
pub struct QuickShareEngine {
    unstarted: Option<RQS>,
    owner: Option<QuickShareOwner>,
    channels: Option<QuickShareChannels>,
}

struct QuickShareOwner {
    stop: Option<oneshot::Sender<()>>,
    stopped: oneshot::Receiver<()>,
}

struct QuickShareChannels {
    sender: mpsc::Sender<SendInfo>,
    endpoint_rx: broadcast::Receiver<EndpointInfo>,
    events: broadcast::Sender<ChannelMessage>,
}

impl QuickShareEngine {
    pub fn new(download_dir: PathBuf, device_name: String) -> Result<Self, BridgeError> {
        std::fs::create_dir_all(&download_dir)?;
        Ok(Self {
            unstarted: Some(RQS::new(Visibility::Visible, None, Some(download_dir), Some(device_name))),
            owner: None,
            channels: None,
        })
    }

    /// The caller owns this engine before initialization and must stop it after an error.
    /// RQS may already own sockets and tasks even when run() does not complete.
    pub async fn initialize(
        &mut self,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<(), BridgeError> {
        self.initialize_with_discovery(cancel, deadline, |rqs, tx| {
            rqs.discovery(tx)
                .map_err(|error| BridgeError::Protocol(format!("Quick Share discovery: {error}")))
        }).await
    }

    async fn initialize_with_discovery(
        &mut self,
        cancel: &CancellationToken,
        deadline: Instant,
        discover: impl FnOnce(&mut RQS, broadcast::Sender<EndpointInfo>) -> Result<(), BridgeError>
            + Send + 'static,
    ) -> Result<(), BridgeError> {
        let mut rqs = self.unstarted.take().ok_or_else(|| {
            BridgeError::Protocol("Quick Share engine initialization already attempted".into())
        })?;
        let cancel = cancel.clone();
        let (ready_tx, ready) = oneshot::channel();
        let (stop, stop_requested) = oneshot::channel();
        let (done, stopped) = oneshot::channel();
        // The pinned engine spawns some TCP and BLE tasks outside its tracker.
        // Keep those tasks in an executor owned only by this engine generation.
        std::thread::Builder::new().name("dropbridge-quickshare".into()).spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready_tx.send(Err(BridgeError::Io(error)));
                    let _ = done.send(());
                    return;
                }
            };
            runtime.block_on(async move {
                let result = Self::start_channels(&mut rqs, &cancel, deadline, discover).await;
                let _ = ready_tx.send(result);
                let _ = stop_requested.await;
                if tokio::time::timeout(Duration::from_secs(8), rqs.stop()).await.is_err() {
                    tracing::warn!("RQS graceful stop timed out; shutting down its dedicated executor");
                }
            });
            // Runtime drop cancels detached async work and waits for blocking
            // jobs. The caller never reports a stop before this has returned.
            drop(runtime);
            let _ = done.send(());
        })?;
        self.owner = Some(QuickShareOwner { stop: Some(stop), stopped });
        self.channels = Some(
            tokio::time::timeout_at(deadline, ready)
                .await
                .map_err(|_| BridgeError::Protocol("Quick Share run timed out".into()))?
                .map_err(|_| BridgeError::Protocol("Quick Share startup worker ended without a result".into()))??,
        );
        Ok(())
    }

    async fn start_channels(
        rqs: &mut RQS,
        cancel: &CancellationToken,
        deadline: Instant,
        discover: impl FnOnce(&mut RQS, broadcast::Sender<EndpointInfo>) -> Result<(), BridgeError>,
    ) -> Result<QuickShareChannels, BridgeError> {
        let (sender, _ble_rx) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(BridgeError::Protocol("Quick Share start cancelled".into())),
            result = tokio::time::timeout_at(deadline, rqs.run()) => {
                result.map_err(|_| BridgeError::Protocol("Quick Share run timed out".into()))?
                    .map_err(|error| BridgeError::Protocol(format!("Quick Share run: {error}")))?
            }
        };
        let (etx, endpoint_rx) = broadcast::channel(32);
        discover(rqs, etx)?;
        Ok(QuickShareChannels { sender, endpoint_rx, events: rqs.message_sender.clone() })
    }

    /// Real discovered peers from the upstream mDNS/BLE discovery engine.
    pub async fn next_endpoint(&mut self, timeout: Duration) -> Option<EndpointInfo> {
        let channels = self.channels.as_mut()?;
        let deadline = Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, channels.endpoint_rx.recv()).await {
                Ok(Ok(endpoint)) if endpoint.present != Some(false) => return Some(endpoint),
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return None,
            }
        }
    }

    /// Sends one source through the real RQS channel. Retained for callers that
    /// hold a single staged source; delegates to the multi-file path.
    pub async fn send_file(
        &self,
        endpoint: EndpointInfo,
        source: &Path,
        cancel: CancellationToken,
    ) -> Result<QsOutcome, BridgeError> {
        self.send_files(endpoint, &[source.to_path_buf()], cancel, |_, _| {})
            .await
    }

    /// Sends multiple staged sources through the actual RQS SendInfo channel.
    /// Progress is driven by upstream transfer states, never by a timer. Cancel
    /// is checked on every wake and the 300 s deadline bounds an unresponsive engine.
    pub async fn send_files<F>(
        &self,
        endpoint: EndpointInfo,
        sources: &[PathBuf],
        cancel: CancellationToken,
        progress: F,
    ) -> Result<QsOutcome, BridgeError>
    where
        F: FnMut(&TransferState, Option<u64>) + Send,
    {
        if sources.is_empty() {
            return Err(BridgeError::InvalidFilename);
        }
        let channels = self.channels.as_ref().ok_or(BridgeError::NoRoute)?;
        let mut paths = Vec::with_capacity(sources.len());
        for source in sources {
            paths.push(
                source
                    .to_str()
                    .ok_or_else(|| BridgeError::Protocol("non-UTF8 Quick Share source".into()))?
                    .to_string(),
            );
        }
        let is_ble = endpoint.ble_addr.is_some();
        let addr = if is_ble {
            String::new()
        } else {
            format!(
                "{}:{}",
                endpoint.ip.clone().unwrap_or_default(),
                endpoint.port.clone().unwrap_or_default()
            )
        };
        let info = SendInfo {
            id: endpoint.id.clone(),
            name: endpoint.name.unwrap_or_default(),
            addr,
            ob: OutboundPayload::Files(paths),
            ble: is_ble,
        };
        let sid = info.id.clone();
        let mut rx = channels.events.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(QsOutcome::Cancelled),
            result = tokio::time::timeout_at(deadline, channels.sender.send(info)) => {
                result.map_err(|_| BridgeError::Protocol("Quick Share submission timed out".into()))?
                    .map_err(|error| BridgeError::Protocol(format!("Quick Share send: {error}")))?;
            }
        }
        await_outbound(&sid, &channels.events, &mut rx, cancel, deadline, progress).await
    }

    /// Subscribes to the engine's real message stream so the daemon can observe
    /// state transitions and terminal outcomes without polling.
    pub fn subscribe(&self) -> broadcast::Receiver<ChannelMessage> {
        self.channels.as_ref().expect("engine must be initialized before subscribing").events.subscribe()
    }

    /// Replaces upstream auto-accept with a real consent gate.
    pub fn spawn_consent_gate(&self, tasks: &TaskTracker, requests: mpsc::Sender<QsReceiveRequest>, cancel: CancellationToken) {
        let events = &self.channels.as_ref().expect("engine must be initialized before accepting").events;
        tasks.spawn(run_consent_gate(events.clone(), events.subscribe(), requests, cancel));
    }

    pub async fn stop(&mut self, deadline: Instant) -> Result<(), BridgeError> {
        self.channels = None;
        let Some(owner) = self.owner.as_mut() else { return Ok(()) };
        if let Some(stop) = owner.stop.take() {
            let _ = stop.send(());
        }
        tokio::time::timeout_at(deadline, &mut owner.stopped)
            .await
            .map_err(|_| BridgeError::Protocol("Quick Share stop timed out waiting for upstream tasks".into()))?
            .map_err(|_| BridgeError::Protocol("Quick Share worker ended without confirming shutdown".into()))?;
        self.owner = None;
        Ok(())
    }
}

async fn run_consent_gate(
    sender: broadcast::Sender<ChannelMessage>,
    mut rx: broadcast::Receiver<ChannelMessage>,
    requests: mpsc::Sender<QsReceiveRequest>,
    cancel: CancellationToken,
) {
    use futures::{future::{abortable, AbortHandle}, stream::FuturesUnordered, StreamExt};
    let mut pending = std::collections::HashMap::<String, AbortHandle>::new();
    let mut decisions = FuturesUnordered::new();
    let reply = |id, action| { let _ = sender.send(ChannelMessage { id, msg: Message::Lib { action } }); };
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            event = rx.recv() => {
                let message = match event {
                    Ok(message) => message,
                    Err(broadcast::error::RecvError::Closed) => break,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for (id, handle) in pending.drain() {
                            handle.abort();
                            reply(id, TransferAction::ConsentDecline);
                        }
                        continue;
                    }
                };
                if inbound_terminal_outcome(&message).is_some() {
                    if let Some(handle) = pending.remove(&message.id) { handle.abort(); }
                    continue;
                }
                let ChannelMessage { id, msg } = message;
                let Message::Client(client) = msg else { continue };
                if client.kind != TransferKind::Inbound || client.state != Some(TransferState::WaitingForUserConsent)
                    || pending.contains_key(&id) { continue; }
                let offer = client.metadata.as_ref().and_then(|metadata| {
                    let Some(rqs_lib::hdl::info::TransferPayload::Files(names)) = &metadata.payload else { return None };
                    let paths = metadata.saved_paths.as_ref()?;
                    if names.is_empty() || names.len() != paths.len() { return None; }
                    let files = names.iter().cloned().zip(paths.iter().map(PathBuf::from)).collect();
                    Some((files, metadata.total_bytes))
                });
                let Some((files, size)) = offer else {
                    let _ = sender.send(ChannelMessage { id, msg: Message::Lib { action: TransferAction::ConsentDecline } });
                    continue;
                };
                let (tx, decision) = oneshot::channel();
                let (confirm, accept_dispatched) = oneshot::channel();
                if requests.try_send(QsReceiveRequest { id: id.clone(), files, size, decision: tx, accept_dispatched }).is_err() {
                    reply(id, TransferAction::ConsentDecline);
                    continue;
                }
                let key = id.clone();
                let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                let (wait, handle) = abortable(async move {
                    let accepted = matches!(tokio::time::timeout_at(deadline, decision).await, Ok(Ok(true)));
                    (key, accepted, confirm)
                });
                pending.insert(id, handle);
                decisions.push(wait);
            }
            result = decisions.next(), if !decisions.is_empty() => {
                let Some(Ok((id, accepted, confirm))) = result else { continue };
                pending.remove(&id);
                if accepted {
                    if sender.send(ChannelMessage { id, msg: Message::Lib { action: TransferAction::ConsentAccept } }).is_ok() {
                        let _ = confirm.send(());
                    }
                } else {
                    reply(id, TransferAction::ConsentDecline);
                }
            }
        }
    }
}

/// Only an outbound event for the submitted ID can complete this worker.
async fn await_outbound<F>(
    id: &str,
    commands: &broadcast::Sender<ChannelMessage>,
    rx: &mut broadcast::Receiver<ChannelMessage>,
    cancel: CancellationToken,
    mut deadline: tokio::time::Instant,
    mut progress: F,
) -> Result<QsOutcome, BridgeError>
where F: FnMut(&TransferState, Option<u64>) {
    let mut cancel_sent = false;
    loop {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => {
                if !cancel_sent {
                    let _ = commands.send(ChannelMessage {
                        id: id.into(), msg: Message::Lib { action: TransferAction::TransferCancel }
                    });
                }
                return Err(BridgeError::Protocol("Quick Share terminal result unconfirmed".into()));
            }
            _ = cancel.cancelled(), if !cancel_sent => {
                commands.send(ChannelMessage {
                    id: id.into(), msg: Message::Lib { action: TransferAction::TransferCancel }
                }).map_err(|_| BridgeError::Protocol("Quick Share command channel closed".into()))?;
                cancel_sent = true;
                deadline = deadline.min(tokio::time::Instant::now() + Duration::from_secs(5));
            }
            result = rx.recv() => {
                let message = match result {
                    Ok(message) => message,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) =>
                        return Err(BridgeError::Protocol("Quick Share event channel closed".into())),
                };
                if message.id != id { continue; }
                if let Message::Client(client) = message.msg {
                    if client.kind == TransferKind::Outbound {
                        if let Some(state) = client.state {
                            progress(&state, client.metadata.as_ref().map(|metadata| metadata.ack_bytes));
                            if let Some(outcome) = map_state(&state) { return Ok(outcome); }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unused_tcp_port() -> u16 {
        std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap().local_addr().unwrap().port()
    }

    fn invisible_engine(port: u16, download: Option<PathBuf>) -> QuickShareEngine {
        QuickShareEngine {
            unstarted: Some(RQS::new(Visibility::Invisible, Some(port.into()), download, None)),
            owner: None,
            channels: None,
        }
    }

    #[tokio::test]
    async fn quickshare_partial_start_releases_listener() {
        let directory = tempfile::tempdir().unwrap();
        let port = unused_tcp_port();
        for _ in 0..2 {
            let mut engine = invisible_engine(port, Some(directory.path().into()));
            let cancel = CancellationToken::new();
            let error = engine.initialize_with_discovery(
                &cancel,
                Instant::now() + Duration::from_secs(3),
                |rqs, sender| {
                    rqs.discovery(sender).map_err(|error| BridgeError::Protocol(error.to_string()))?;
                    Err(BridgeError::Protocol("injected discovery failure".into()))
                },
            ).await.unwrap_err();
            assert!(engine.channels.is_none());
            assert_eq!(
                std::net::TcpListener::bind(("0.0.0.0", port)).unwrap_err().kind(),
                std::io::ErrorKind::AddrInUse
            );
            eprintln!("{error}; rolling back bound TCP port {port}");
            engine.stop(Instant::now() + Duration::from_secs(3)).await.unwrap();
            assert!(std::net::TcpListener::bind(("0.0.0.0", port)).is_ok(), "startup left TCP listener {port} bound");
        }
    }

    #[tokio::test]
    async fn quickshare_bind_failure_preserves_original_listener() {
        let listener = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut engine = invisible_engine(port, None);
        let error = engine.initialize(&CancellationToken::new(), Instant::now() + Duration::from_secs(2))
            .await.unwrap_err();
        assert!(error.to_string().contains("Quick Share run:"));
        engine.stop(Instant::now() + Duration::from_secs(1)).await.unwrap();
        assert!(engine.channels.is_none());
        assert_eq!(listener.local_addr().unwrap().port(), port);
    }

    #[tokio::test]
    #[ignore = "requires local TCP, mDNS and access to the pinned RQS runtime"]
    async fn quickshare_complete_stop_rebinds_real_listener() {
        use tokio::io::AsyncReadExt;
        let port = unused_tcp_port();
        for _ in 0..2 {
            let mut engine = invisible_engine(port, None);
            engine.initialize(&CancellationToken::new(), Instant::now() + Duration::from_secs(8))
                .await.unwrap();
            assert_eq!(
                std::net::TcpListener::bind(("0.0.0.0", port)).unwrap_err().kind(),
                std::io::ErrorKind::AddrInUse
            );
            let mut peer = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            // Give the real accept loop a turn; leave this connection idle.
            tokio::time::sleep(Duration::from_millis(60)).await;
            engine.stop(Instant::now() + Duration::from_secs(5)).await.unwrap();
            let mut byte = [0u8; 1];
            assert_eq!(
                tokio::time::timeout(Duration::from_millis(500), peer.read(&mut byte))
                    .await.expect("accepted TCP connection is still open").unwrap(),
                0
            );
            drop(peer);
            assert!(tokio::net::TcpListener::bind(("0.0.0.0", port)).await.is_ok());
            eprintln!("complete stop: TCP port {port} reusable and accepted socket closed");
        }
    }

    #[tokio::test]
    #[ignore = "requires local TCP, mDNS and access to the pinned RQS runtime"]
    async fn quickshare_stop_timeout_preserves_executor_owner() {
        let (unblock, blocked) = std::sync::mpsc::channel();
        let (entered, started) = oneshot::channel();
        let mut engine = invisible_engine(unused_tcp_port(), None);
        engine.initialize_with_discovery(
            &CancellationToken::new(), Instant::now() + Duration::from_secs(8),
            move |_rqs, _sender| {
                tokio::task::spawn_blocking(move || {
                    let _ = entered.send(());
                    let _ = blocked.recv();
                });
                Ok(())
            },
        ).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), started).await.unwrap().unwrap();
        let error = engine.stop(Instant::now() + Duration::from_millis(45)).await.unwrap_err();
        assert!(error.to_string().contains("upstream tasks"));
        assert!(engine.owner.is_some());
        assert!(engine.channels.is_none());
        unblock.send(()).unwrap();
        engine.stop(Instant::now() + Duration::from_secs(3)).await.unwrap();
        assert!(engine.owner.is_none());
    }

    #[tokio::test]
    async fn sender_withdrawal_disarms_only_its_pending_decision() {
        use rqs_lib::{channel::MessageClient, hdl::info::{TransferMetadata, TransferPayload, TransferPayloadKind}};
        let (engine, mut receipts) = broadcast::channel(32);
        let (requests, mut offers) = mpsc::channel(8);
        let stop = CancellationToken::new();
        let gate = tokio::spawn(run_consent_gate(engine.clone(), engine.subscribe(), requests, stop.clone()));
        for id in ["withdrawn", "racing", "remaining"] {
            let metadata = TransferMetadata {
                id: id.into(), source: None, pin_code: None, payload_kind: TransferPayloadKind::Files,
                payload_preview: None, payload: Some(TransferPayload::Files(vec!["test.bin".into()])),
                destination: None, saved_paths: Some(vec!["test.bin".into()]), total_bytes: 7, ack_bytes: 0,
            };
            engine.send(ChannelMessage { id: id.into(), msg: Message::Client(MessageClient {
                kind: TransferKind::Inbound, state: Some(TransferState::WaitingForUserConsent),
                metadata: Some(metadata),
            }) }).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut first = offers.recv().await.unwrap();
            let racing = offers.recv().await.unwrap();
            let second = offers.recv().await.unwrap();
            assert_eq!(first.id, "withdrawn");
            assert_eq!(second.id, "remaining");
            engine.send(ChannelMessage { id: first.id.clone(), msg: Message::Client(MessageClient {
                kind: TransferKind::Inbound, state: Some(TransferState::Cancelled), metadata: None,
            }) }).unwrap();
            first.decision.closed().await;
            assert!(first.decision.send(true).is_err());
            assert!(first.accept_dispatched.await.is_err());
            // Current-thread Tokio: queue withdrawal and accept without yielding.
            // A successful oneshot send alone must never certify engine dispatch.
            engine.send(ChannelMessage { id: racing.id.clone(), msg: Message::Client(MessageClient {
                kind: TransferKind::Inbound, state: Some(TransferState::Disconnected), metadata: None,
            }) }).unwrap();
            racing.decision.send(true).unwrap();
            assert!(racing.accept_dispatched.await.is_err());
            second.decision.send(true).unwrap();
            second.accept_dispatched.await.unwrap();
            loop {
                let message = receipts.recv().await.unwrap();
                if let Message::Lib { action } = message.msg {
                    assert_eq!(message.id, "remaining");
                    assert_eq!(action, TransferAction::ConsentAccept);
                    break;
                }
            }
            stop.cancel();
            gate.await.unwrap();
        }).await.expect("consent gate stalled after sender withdrawal");
    }

    #[tokio::test]
    async fn cancellation_waits_for_matching_engine_receipt() {
        use rqs_lib::channel::MessageClient;
        let (tx, mut engine) = broadcast::channel(16);
        let mut worker = tx.subscribe();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let run = await_outbound("peer", &tx, &mut worker, cancel,
            tokio::time::Instant::now() + Duration::from_secs(2), |_, _| {});
        let simulation = async {
            let command = engine.recv().await.unwrap();
            assert_eq!(command.id, "peer");
            assert!(matches!(command.msg, Message::Lib { action: TransferAction::TransferCancel }));
            for (id, kind, state) in [
                ("peer", TransferKind::Inbound, TransferState::Finished),
                ("other", TransferKind::Outbound, TransferState::Finished),
                ("peer", TransferKind::Outbound, TransferState::Cancelled),
            ] {
                tx.send(ChannelMessage { id: id.into(), msg: Message::Client(MessageClient {
                    kind, state: Some(state), metadata: None
                }) }).unwrap();
            }
        };
        let (outcome, _) = tokio::join!(run, simulation);
        assert_eq!(outcome.unwrap(), QsOutcome::Cancelled);
    }

    #[tokio::test]
    async fn progress_uses_only_matching_outbound_metadata() {
        use rqs_lib::{channel::MessageClient, hdl::info::{TransferMetadata, TransferPayloadKind}};
        let (commands, mut worker) = broadcast::channel(8);
        for (id, kind, bytes) in [
            ("other", TransferKind::Outbound, 80),
            ("peer", TransferKind::Inbound, 70),
            ("peer", TransferKind::Outbound, 40),
        ] {
            let metadata = TransferMetadata {
                id: id.into(), source: None, pin_code: None, payload_kind: TransferPayloadKind::Files,
                payload_preview: None, payload: None, destination: None, saved_paths: None,
                total_bytes: 100, ack_bytes: bytes,
            };
            commands.send(ChannelMessage { id: id.into(), msg: Message::Client(MessageClient {
                kind, state: Some(TransferState::SendingFiles), metadata: Some(metadata),
            }) }).unwrap();
        }
        commands.send(ChannelMessage { id: "peer".into(), msg: Message::Client(MessageClient {
            kind: TransferKind::Outbound, state: Some(TransferState::Finished), metadata: None,
        }) }).unwrap();
        let mut progress = Vec::new();
        let outcome = await_outbound("peer", &commands, &mut worker, CancellationToken::new(),
            tokio::time::Instant::now() + Duration::from_secs(2),
            |_, bytes| progress.push(bytes)).await.unwrap();
        assert_eq!(progress, vec![Some(40), None]);
        assert_eq!(outcome, QsOutcome::Finished);
    }

    #[test]
    fn only_inbound_receipts_finish_incoming_files() {
        for kind in [TransferKind::Outbound, TransferKind::Inbound] {
            let expected = (kind == TransferKind::Inbound).then_some(QsOutcome::Finished);
            let message = ChannelMessage { id: "same-peer".into(), msg: Message::Client(
                rqs_lib::channel::MessageClient { kind, state: Some(TransferState::Finished), metadata: None }
            ) };
            assert_eq!(inbound_terminal_outcome(&message), expected);
        }
    }

    #[test]
    fn terminal_state_mapping_is_explicit() {
        assert_eq!(
            map_state(&TransferState::Finished),
            Some(QsOutcome::Finished)
        );
        assert_eq!(
            map_state(&TransferState::Rejected),
            Some(QsOutcome::Rejected)
        );
        assert_eq!(
            map_state(&TransferState::Cancelled),
            Some(QsOutcome::Cancelled)
        );
        assert_eq!(map_state(&TransferState::SendingFiles), None);
    }

    #[test]
    fn endpoint_identity_uses_upstream_fields_only() {
        let endpoint = EndpointInfo {
            fullname: "_qs._tcp.local".into(),
            id: "peer-42".into(),
            name: Some("Pixel".into()),
            ip: Some("192.168.1.9".into()),
            port: Some("1234".into()),
            rtype: None,
            present: Some(true),
            ble_addr: None,
            ble_psm: None,
        };
        let key = endpoint_key(&endpoint, 7);
        assert_eq!(key.protocol, Protocol::QuickShare);
        assert_eq!(key.service_instance, "peer-42");
        assert_eq!(key.address, "192.168.1.9");
        assert_eq!(key.port, 1234);
        assert_eq!(key.epoch, 7);
    }

    #[test]
    fn capability_never_claims_verified() {
        let capability = capability();
        assert_eq!(capability.status, PeerState::ReadyToOffer);
        assert_eq!(capability.auth, AuthMode::PerSessionConsent);
        assert_eq!(capability.transport, Transport::Lan);
        assert!(!matches!(capability.status, PeerState::Completed));
    }

    #[test]
    fn finalize_rejects_unsafe_names_and_hashes_real_bytes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("movie.bin"), b"dropbridge").unwrap();
        let record = finalize_received_files(dir.path(), &["movie.bin".into()]).unwrap();
        assert_eq!(record.len(), 1);
        assert_eq!(record[0].size, 10);
        assert_eq!(record[0].sha256.len(), 64);
        assert!(finalize_received_files(dir.path(), &["../escape".into()]).is_err());
        assert!(finalize_received_files(dir.path(), &["missing.bin".into()]).is_err());
    }
}
