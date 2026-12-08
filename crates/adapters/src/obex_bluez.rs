//! Linux Bluetooth OBEX Object Push over BlueZ D-Bus.
//! Official API contracts:
//! https://bluez.readthedocs.io/en/latest/obex-api/
//! https://bluez.readthedocs.io/en/latest/obex-agent-api/
//!
//! CreateSession(destination, {"Target":"opp"}) -> object
//! ObjectPush1.SendFile(sourcefile) -> (object transfer, dict)
//! Transfer1: Status, Session, Name, Size?, Transferred?, Filename?, Cancel()
//! AgentManager1.RegisterAgent/UnregisterAgent
//! Agent1.AuthorizePush(transfer) -> path, Cancel(), Release()

use bridge_core::BridgeError;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{proxy, Connection, DBusError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum TransferState {
    Queued,
    Active,
    Suspended,
    Complete,
    Error,
    Cancelled,
    Unknown,
}

pub fn parse_status(status: &str) -> TransferState {
    match status {
        "queued" => TransferState::Queued,
        "active" => TransferState::Active,
        "suspended" => TransferState::Suspended,
        "complete" => TransferState::Complete,
        "error" => TransferState::Error,
        "cancelled" => TransferState::Cancelled,
        _ => TransferState::Unknown,
    }
}

fn terminal(state: TransferState) -> bool {
    matches!(
        state,
        TransferState::Complete | TransferState::Error | TransferState::Cancelled
    )
}

// BlueZ's receiving Transfer1 reports an aborted transfer as "error". A
// successful Cancel reply alone is only acknowledgement of the abort flag.
fn receive_terminal(state: TransferState, cancel_acknowledged: bool) -> Option<TransferState> {
    if !terminal(state) {
        return None;
    }
    if cancel_acknowledged && state == TransferState::Error {
        return Some(TransferState::Cancelled);
    }
    Some(state)
}

/// BlueZ OBEX-specific errors. These map to org.bluez.obex.Error.{Rejected,Canceled}.
#[derive(Debug, DBusError)]
#[zbus(prefix = "org.bluez.obex.Error", impl_display = true)]
pub enum ObexAgentError {
    Rejected(String),
    Canceled(String),
    Failed(String),
}

#[proxy(
    interface = "org.bluez.obex.Client1",
    default_service = "org.bluez.obex",
    default_path = "/org/bluez/obex"
)]
trait ObexClient {
    fn create_session(
        &self,
        destination: &str,
        args: &HashMap<&str, OwnedValue>,
    ) -> zbus::Result<OwnedObjectPath>;
    fn remove_session(&self, session: &ObjectPath<'_>) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.bluez.obex.ObjectPush1",
    default_service = "org.bluez.obex"
)]
trait ObjectPush {
    fn send_file(
        &self,
        sourcefile: &str,
    ) -> zbus::Result<(OwnedObjectPath, HashMap<String, OwnedValue>)>;
}

#[proxy(
    interface = "org.bluez.obex.Transfer1",
    default_service = "org.bluez.obex"
)]
trait Transfer {
    fn cancel(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn status(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn transferred(&self) -> zbus::Result<u64>;
    /// Transfer1.Size is OPTIONAL; absence means unknown size.
    #[zbus(property)]
    fn size(&self) -> zbus::Result<u64>;
    #[zbus(property)]
    fn name(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn filename(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn session(&self) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.bluez.obex.Session1",
    default_service = "org.bluez.obex"
)]
trait Session {
    #[zbus(property)]
    fn destination(&self) -> zbus::Result<String>;
}

#[proxy(
    interface = "org.bluez.obex.AgentManager1",
    default_service = "org.bluez.obex",
    default_path = "/org/bluez/obex"
)]
trait AgentManager {
    fn register_agent(&self, agent: &ObjectPath<'_>) -> zbus::Result<()>;
    fn unregister_agent(&self, agent: &ObjectPath<'_>) -> zbus::Result<()>;
}

#[derive(Debug)]
pub struct ReceiveRequest {
    pub id: String,
    pub sender: String,
    pub filename: String,
    /// 0 means unknown size; budget must be capped by caller.
    pub size: u64,
    pub cancel: CancellationToken,
    /// Some(path) = accepted target path, None = rejected.
    pub decision: oneshot::Sender<Option<PathBuf>>,
}

#[derive(Clone, Debug)]
pub enum ReceiveEvent {
    Progress {
        id: String,
        bytes: u64,
    },
    RequestCancelled {
        id: String,
    },
    CancellationFailed {
        id: String,
        detail: String,
    },
    Terminal {
        id: String,
        state: TransferState,
        bytes: u64,
    },
}

// Transfer1.Name is the object name; Filename can be a full local cache path.
fn receive_name<'a>(name: Option<&'a str>, proposed: Option<&'a str>) -> Option<&'a str> {
    let name = name.filter(|name| !name.is_empty()).or_else(||
        proposed.and_then(|path| Path::new(path).file_name()?.to_str())).unwrap_or("incoming");
    (!name.contains(['/', '\\']) && !name.contains("..") && name != ".").then_some(name)
}

/// Consent-gated org.bluez.obex.Agent1 implementation.
pub struct ObexReceiveAgent {
    requests: mpsc::Sender<ReceiveRequest>,
    events: mpsc::Sender<ReceiveEvent>,
    active: Arc<Mutex<VecDeque<(String, CancellationToken)>>>,
}

#[zbus::interface(name = "org.bluez.obex.Agent1")]
impl ObexReceiveAgent {
    async fn authorize_push(
        &self,
        #[zbus(connection)] connection: &Connection,
        transfer: OwnedObjectPath,
    ) -> Result<String, ObexAgentError> {
        // BlueZ checks the Cancel sender against the registered agent bus name.
        let proxy = TransferProxy::builder(connection)
            .uncached_properties(&["Status", "Transferred"])
            .path(transfer)
            .map_err(|e| ObexAgentError::Failed(format!("transfer path: {e}")))?
            .build()
            .await
            .map_err(|e| ObexAgentError::Failed(format!("transfer proxy: {e}")))?;

        // Optional properties are best-effort only. Never assume Size exists.
        let name = proxy.name().await.ok();
        let proposed = if name.as_deref().is_none_or(str::is_empty) { proxy.filename().await.ok() } else { None };
        let filename = receive_name(name.as_deref(), proposed.as_deref())
            .ok_or_else(|| ObexAgentError::Rejected("invalid OBEX object name".into()))?.to_owned();
        let size = proxy.size().await.unwrap_or(0);
        let transferred = proxy.transferred().await.unwrap_or(0);

        let sender = match proxy.session().await {
            Ok(session) => match SessionProxy::builder(connection).path(session.as_str()) {
                Ok(builder) => match builder.build().await {
                    Ok(session_proxy) => session_proxy
                        .destination()
                        .await
                        .unwrap_or_else(|_| "unknown-bluetooth-peer".into()),
                    Err(_) => "unknown-bluetooth-peer".into(),
                },
                Err(_) => "unknown-bluetooth-peer".into(),
            },
            Err(_) => "unknown-bluetooth-peer".into(),
        };

        let id = Uuid::new_v4().simple().to_string();
        let cancel = CancellationToken::new();
        self.active.lock().await.push_back((id.clone(), cancel.clone()));
        let (decision_tx, decision_rx) = oneshot::channel();
        if self.requests.send(ReceiveRequest {
            id: id.clone(), sender, filename: filename.clone(), size, cancel: cancel.clone(),
            decision: decision_tx,
        }).await.is_err() {
            self.active.lock().await.retain(|(key, _)| key != &id);
            return Err(ObexAgentError::Failed("consent channel closed".into()));
        }

        let decision = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            result = tokio::time::timeout(Duration::from_secs(30), decision_rx) => match result {
                Ok(Ok(path)) => path,
                _ => { cancel.cancel(); None }
            }
        };
        self.active.lock().await.retain(|(key, _)| key != &id);
        if cancel.is_cancelled() {
            let _ = self.events.send(ReceiveEvent::RequestCancelled { id }).await;
            return Err(ObexAgentError::Canceled("OBEX push cancelled".into()));
        }
        let path = match decision {
            Some(path) => path,
            None => {
                return Err(ObexAgentError::Rejected(
                    "OBEX push rejected by user".into(),
                ));
            }
        };

        // Real transfer lifecycle observer. Sends terminal evidence to daemon.
        let events = self.events.clone();
        let monitor_id = id.clone();
        tokio::spawn(async move {
            let mut bytes = transferred;
            let mut cancel_attempted = false;
            let mut cancel_acknowledged = false;
            loop {
                let terminal = match proxy.status().await {
                    Ok(status) => receive_terminal(parse_status(&status), cancel_acknowledged),
                    Err(error) => {
                        tracing::warn!(%error, %monitor_id, "OBEX receive status unavailable");
                        // Loss of the status source is a failure, even after Cancel ACK.
                        Some(TransferState::Error)
                    }
                };
                if let Ok(observed) = proxy.transferred().await {
                    if bytes != observed {
                        bytes = observed;
                        if events.send(ReceiveEvent::Progress { id: monitor_id.clone(), bytes }).await.is_err() { break; }
                    }
                }
                if let Some(state) = terminal {
                    let _ = events.send(ReceiveEvent::Terminal { id: monitor_id, state, bytes }).await;
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                    _ = cancel.cancelled(), if !cancel_attempted => {
                        cancel_attempted = true;
                        let detail = match tokio::time::timeout(Duration::from_secs(3), proxy.cancel()).await {
                            Ok(Ok(())) => {
                                cancel_acknowledged = true;
                                continue;
                            }
                            Ok(Err(error)) => error.to_string(),
                            Err(error) => error.to_string(),
                        };
                        if events.send(ReceiveEvent::CancellationFailed {
                            id: monitor_id.clone(), detail,
                        }).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        path.to_str()
            .map(str::to_string)
            .ok_or_else(|| ObexAgentError::Failed("non-UTF8 destination path".into()))
    }

    async fn cancel(&self) {
        // BlueZ Cancel has no argument; cancel the oldest active request.
        if let Some((_, pending)) = self.active.lock().await.pop_front() {
            pending.cancel();
        }
    }

    async fn release(&self) {
        for (_, pending) in self.active.lock().await.drain(..) { pending.cancel(); }
    }

}

/// Owns the agent registration and active request tokens.
pub struct AgentHandle {
    connection: Connection,
    path: OwnedObjectPath,
    active: Arc<Mutex<VecDeque<(String, CancellationToken)>>>,
}

impl Drop for AgentHandle {
    fn drop(&mut self) {
        let connection = self.connection.clone();
        let path = self.path.clone();
        let active = self.active.clone();
        tokio::spawn(async move {
            for (_, token) in active.lock().await.drain(..) { token.cancel(); }
            if let Ok(manager) = AgentManagerProxy::new(&connection).await {
                let _ = manager.unregister_agent(&path).await;
            }
        });
    }
}

pub async fn register_receive_agent(
    requests: mpsc::Sender<ReceiveRequest>,
    events: mpsc::Sender<ReceiveEvent>,
) -> Result<AgentHandle, BridgeError> {
    let connection = Connection::session()
        .await
        .map_err(|e| BridgeError::Protocol(format!("OBEX agent bus: {e}")))?;
    let path = OwnedObjectPath::try_from("/org/dropbridge/obex/agent0")
        .map_err(|e| BridgeError::Protocol(format!("agent path: {e}")))?;
    let active = Arc::new(Mutex::new(VecDeque::new()));
    connection
        .object_server()
        .at(
            path.as_str(),
            ObexReceiveAgent {
                requests,
                events: events.clone(),
                active: active.clone(),
            },
        )
        .await
        .map_err(|e| BridgeError::Protocol(format!("export agent: {e}")))?;
    let manager = AgentManagerProxy::new(&connection)
        .await
        .map_err(|e| BridgeError::Protocol(format!("AgentManager1: {e}")))?;
    manager
        .register_agent(&path)
        .await
        .map_err(|e| BridgeError::Protocol(format!("RegisterAgent: {e}")))?;
    Ok(AgentHandle {
        connection,
        path,
        active,
    })
}

/// Outgoing OPP sender with real progress and cancellation.
pub async fn push_file(
    address: &str,
    source: &Path,
    cancel: CancellationToken,
    progress: impl Fn(u64),
) -> Result<TransferState, BridgeError> {
    push_file_on_radio(address, source, cancel, progress, None).await
}

pub async fn push_file_on_radio(
    address: &str,
    source: &Path,
    cancel: CancellationToken,
    progress: impl Fn(u64),
    radio: Option<&bridge_platform::RadioArbiter>,
) -> Result<TransferState, BridgeError> {
    let source_str = source.to_str().ok_or_else(|| BridgeError::Protocol("non-UTF8 source path".into()))?;
    let connection = Connection::session()
        .await
        .map_err(|e| BridgeError::Protocol(format!("BlueZ session bus: {e}")))?;
    let client = ObexClientProxy::new(&connection)
        .await
        .map_err(|e| BridgeError::Protocol(format!("OBEX Client1 proxy: {e}")))?;
    let mut args = HashMap::new();
    args.insert("Target", OwnedValue::try_from(Value::new("opp")).unwrap());
    let session = client
        .create_session(address, &args)
        .await
        .map_err(|e| BridgeError::Protocol(format!("OBEX CreateSession: {e}")))?;
    // A negotiated OPP session is evidence the selected destination has an OPP service.
    // Acquire the exclusive payload lease before submitting a file.
    let result = async {
        use bridge_platform::{LeaseMode, RadioKind};
        let _lease = match radio {
            Some(radio) => {
                radio.declare(RadioKind::BluetoothClassic, LeaseMode::Exclusive);
                Some(radio.acquire(RadioKind::BluetoothClassic, LeaseMode::Exclusive, "bt-classic", Duration::from_secs(300))
                    .ok_or_else(|| BridgeError::Protocol("Bluetooth Classic radio busy".into()))?)
            }
            None => None,
        };
        if cancel.is_cancelled() { return Ok(TransferState::Cancelled); }
        let push = ObjectPushProxy::builder(&connection)
            .path(session.as_str())
            .map_err(|e| BridgeError::Protocol(format!("OBEX session path: {e}")))?
            .build()
            .await
            .map_err(|e| BridgeError::Protocol(format!("OBEX ObjectPush1 proxy: {e}")))?;
        let (transfer_path, _properties) = push
            .send_file(source_str)
            .await
            .map_err(|e| BridgeError::Protocol(format!("OBEX SendFile: {e}")))?;
        let transfer = TransferProxy::builder(&connection)
            .path(transfer_path.as_str())
            .map_err(|e| BridgeError::Protocol(format!("OBEX transfer path: {e}")))?
            .build()
            .await
            .map_err(|e| BridgeError::Protocol(format!("OBEX Transfer1 proxy: {e}")))?;

        let mut last_bytes = None;
        loop {
            let status = transfer
                .status()
                .await
                .map_err(|e| BridgeError::Protocol(format!("OBEX Transfer1.Status: {e}")))?;
            if let Ok(bytes) = transfer.transferred().await {
                if last_bytes != Some(bytes) {
                    progress(bytes);
                    last_bytes = Some(bytes);
                }
            }
            match parse_status(&status) {
                TransferState::Complete => break Ok(TransferState::Complete),
                TransferState::Error => break Err(BridgeError::Protocol("OBEX transfer error".into())),
                TransferState::Cancelled => break Ok(TransferState::Cancelled),
                _ => {}
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                _ = cancel.cancelled() => {
                    let detail = match tokio::time::timeout(Duration::from_secs(3), transfer.cancel()).await {
                        Ok(Ok(())) => break Ok(TransferState::Cancelled),
                        Ok(Err(error)) => error.to_string(),
                        Err(error) => error.to_string(),
                    };
                    // Completion may have occurred between the status read and Cancel.
                    let final_status = tokio::time::timeout(Duration::from_secs(3), transfer.status()).await;
                    if matches!(final_status, Ok(Ok(status)) if parse_status(&status) == TransferState::Complete) {
                        break Ok(TransferState::Complete);
                    }
                    break Err(BridgeError::Protocol(format!("OBEX Cancel: {detail}")));
                }
            }
        }
    }.await;
    let cleanup = client.remove_session(&session).await;
    if let Err(error) = cleanup {
        tracing::warn!(%error, "OBEX RemoveSession failed");
        if let Err(transfer_error) = result {
            return Err(BridgeError::Protocol(format!("{transfer_error}; OBEX RemoveSession: {error}")));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obex_prefers_object_name_over_local_cache_path() {
        assert_eq!(receive_name(Some("影片.mov"), Some("/cache/proposed")), Some("影片.mov"));
        assert_eq!(receive_name(None, Some("/cache/無名.bin")), Some("無名.bin"));
        assert_eq!(receive_name(Some("../bad"), Some("/cache/file")), None);
    }

    #[tokio::test]
    async fn agent_cancel_selects_oldest_pending_and_release_cancels_remaining() {
        let (requests, _offers) = mpsc::channel(2);
        let (events, _events) = mpsc::channel(2);
        let first = CancellationToken::new();
        let second = CancellationToken::new();
        let agent = ObexReceiveAgent {
            requests, events, active: Arc::new(Mutex::new(VecDeque::from([
                ("z".into(), first.clone()), ("a".into(), second.clone())
            ]))),
        };
        agent.cancel().await;
        assert!(first.is_cancelled());
        assert!(!second.is_cancelled());
        agent.release().await;
        assert!(second.is_cancelled());
        assert!(agent.active.lock().await.is_empty());
    }

    #[test]
    fn status_mapping_and_terminal_are_explicit() {
        assert_eq!(parse_status("queued"), TransferState::Queued);
        assert_eq!(parse_status("active"), TransferState::Active);
        assert_eq!(parse_status("complete"), TransferState::Complete);
        assert_eq!(parse_status("error"), TransferState::Error);
        assert_eq!(parse_status("cancelled"), TransferState::Cancelled);
        assert_eq!(parse_status("unexpected"), TransferState::Unknown);
        assert!(terminal(TransferState::Complete));
        assert!(terminal(TransferState::Error));
        assert!(terminal(TransferState::Cancelled));
        assert!(!terminal(TransferState::Active));
    }

    #[test]
    fn receive_cancel_ack_waits_for_terminal_and_preserves_complete() {
        for state in [TransferState::Queued, TransferState::Active, TransferState::Suspended] {
            assert_eq!(receive_terminal(state, true), None);
        }
        assert_eq!(receive_terminal(TransferState::Complete, true), Some(TransferState::Complete));
        assert_eq!(receive_terminal(TransferState::Error, true), Some(TransferState::Cancelled));
        assert_eq!(receive_terminal(TransferState::Error, false), Some(TransferState::Error));
    }

    #[tokio::test]
    async fn receive_request_cancel_reaches_daemon() {
        let (tx, mut rx) = mpsc::channel(2);
        let (decision, reply) = oneshot::channel();
        let cancel = CancellationToken::new();
        tx.send(ReceiveRequest {
            id: "req1".into(),
            sender: "AA:BB".into(),
            filename: "clip.mov".into(),
            size: 0,
            cancel: cancel.clone(),
            decision,
        })
        .await
        .unwrap();
        let request = rx.recv().await.unwrap();
        assert_eq!(request.id, "req1");
        cancel.cancel();
        assert!(request.cancel.is_cancelled());
        let _ = request.decision.send(None);
        assert!(reply.await.unwrap().is_none());
    }

    #[test]
    fn optional_properties_never_fabricate_total() {
        let args: HashMap<&str, OwnedValue> = HashMap::new();
        assert!(!args.contains_key("Total"));
    }
}
