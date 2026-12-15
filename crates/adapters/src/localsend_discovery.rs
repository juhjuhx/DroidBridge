//! Active LocalSend LAN discovery using the pinned upstream multicast provider.
//! Only the known group/port/service is used; no address or port range scanning.

use crate::localsend::{peer_endpoint, record_peer, LocalIdentity, LocalSendSender};
use bridge_core::{BridgeError, EndpointKey, Registry};
use localsend::http::server::PeerIp;
use localsend::model::discovery::{DeviceType, ProtocolType, PROTOCOL_VERSION_V2};
pub use localsend::multicast::DEFAULT_MULTICAST_GROUP_V6;
use localsend::multicast::{
    start, MulticastConfig, MulticastDevice, MulticastEvent, MulticastHandle,
    DEFAULT_MULTICAST_GROUP, DEFAULT_PORT,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const MAX_REGISTER_REPLIES: usize = 4;
const REGISTER_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub struct DiscoveryConfig {
    pub receiver_port: u16,
    pub alias: String,
    pub identity: LocalIdentity,
    pub registry: Arc<Registry>,
    pub epoch: u64,
    /// Optional interface scoping; `None` uses all eligible LAN interfaces.
    pub interface_filter: Option<localsend::util::interface::InterfaceFilter>,
    /// Optional IPv6 multicast group. `None` disables the IPv6 socket.
    pub group_v6: Option<std::net::Ipv6Addr>,
}

pub struct LocalSendDiscovery {
    handle: MulticastHandle,
    announcing: tokio::sync::Mutex<()>,
    stop_tx: std::sync::Mutex<Option<oneshot::Sender<()>>>,
    projecting: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    stopping: CancellationToken,
}

impl LocalSendDiscovery {
    pub async fn start(config: DiscoveryConfig) -> Result<Self, bridge_core::BridgeError> {
        Self::start_with_updates(config, || {}).await
    }

    pub async fn start_with_updates(
        config: DiscoveryConfig,
        peers_changed: impl Fn() + Send + 'static,
    ) -> Result<Self, bridge_core::BridgeError> {
        Self::start_on_port(config, DEFAULT_PORT, peers_changed).await
    }

    async fn start_on_port(
        config: DiscoveryConfig,
        port: u16,
        peers_changed: impl Fn() + Send + 'static,
    ) -> Result<Self, bridge_core::BridgeError> {
        let (event_tx, mut event_rx) = mpsc::channel::<MulticastEvent>(64);
        let sender = LocalSendSender::new(
            config.identity.clone(),
            config.alias.clone(),
            config.receiver_port,
        );
        let device = MulticastDevice {
            alias: config.alias,
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: None,
            device_type: Some(DeviceType::Desktop),
            fingerprint: config.identity.fingerprint,
            port: config.receiver_port,
            protocol: ProtocolType::Https,
            download: false,
        };
        let reply_alias = device.alias.clone();
        let multicast_config = MulticastConfig {
            group: DEFAULT_MULTICAST_GROUP,
            group_v6: config.group_v6,
            port,
            interface_filter: config.interface_filter.unwrap_or_default(),
            device,
            event_tx,
        };
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let handle = start(multicast_config, stop_rx)
            .await
            .map_err(|e| bridge_core::BridgeError::Protocol(format!("multicast start: {e}")))?;
        let registry = config.registry;
        let epoch = config.epoch;
        let stopping = CancellationToken::new();
        let stop_events = stopping.clone();
        let projection = tokio::spawn(async move {
            let mut replies = JoinSet::<(EndpointKey, String, Result<String, BridgeError>)>::new();
            loop {
                let event = tokio::select! {
                    biased;
                    _ = stop_events.cancelled() => break,
                    Some(result) = replies.join_next() => {
                        match result {
                            Ok((key, alias, Ok(_))) => {
                                if record_peer(&registry, key, &alias, true) {
                                    peers_changed();
                                }
                            }
                            Ok((_, _, Err(error))) => tracing::debug!(%error, "LocalSend register failed"),
                            Err(error) => tracing::warn!(%error, "LocalSend register task failed"),
                        }
                        continue;
                    }
                    event = event_rx.recv() => match event {
                        Some(event) => event,
                        None => break,
                    },
                };
                match event {
                    MulticastEvent::Discovered {
                        ip,
                        scope_id,
                        message,
                        announce,
                    } => {
                        let Some(key) = peer_endpoint(
                            PeerIp { ip, scope_id },
                            message.fingerprint,
                            message.port,
                            message.protocol,
                            epoch,
                        ) else {
                            continue;
                        };
                        if record_peer(&registry, key.clone(), &message.alias, false) {
                            peers_changed();
                        }
                        if announce && replies.len() < MAX_REGISTER_REPLIES {
                            let sender = sender.clone();
                            let alias = reply_alias.clone();
                            replies.spawn(async move {
                                let result = sender.probe(
                                    &key.address, key.port, &alias,
                                    Some(key.service_instance.clone()), REGISTER_TIMEOUT
                                ).await;
                                (key, message.alias, result)
                            });
                        }
                    }
                    MulticastEvent::SocketsFailed => {
                        tracing::error!("LocalSend multicast sockets failed; restart required");
                    }
                }
            }
            replies.shutdown().await;
        });
        Ok(Self {
            handle,
            announcing: tokio::sync::Mutex::new(()),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            projecting: tokio::sync::Mutex::new(Some(projection)),
            stopping,
        })
    }

    /// Announce this device. Returns after the bounded announcement burst.
    pub async fn announce(&self) -> bool {
        let Ok(_burst) = self.announcing.try_lock() else {
            return false;
        };
        tokio::select! {
            biased;
            _ = self.stopping.cancelled() => false,
            _ = self.handle.announce() => true,
        }
    }

    pub fn identity() -> Result<LocalIdentity, bridge_core::BridgeError> {
        LocalIdentity::generate()
    }

    pub async fn stop(&self) {
        let start = std::time::Instant::now();
        let mark = |stage: &str| tracing::info!(stage, elapsed_us = start.elapsed().as_micros() as u64, "shutdown_phase");
        self.stopping.cancel();
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }

        let mut projection = self.projecting.lock().await;
        // Release any outstanding announce socket clones before measuring
        // completion of the receiver loops and the final socket close.
        let _burst = self.announcing.lock().await;
        mark("announce_quiesced");
        self.handle.wait_stopped().await;
        mark("multicast_closed");
        if let Some(task) = projection.as_mut() {
            if let Err(error) = task.await {
                tracing::warn!(%error, "LocalSend discovery event task failed");
            }
            projection.take();
        }
        mark("projection_joined");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::Protocol;
    use localsend::util::interface::InterfaceFilter;
    use std::time::Duration;

    /// Scope multicast to the active LAN address. Upstream binds every eligible
    /// interface by default, which can pick an IPv6/VPN interface and make the
    /// two-instance loopback test flaky on multi-homed hosts.
    fn active_lan_only() -> Option<InterfaceFilter> {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect("8.8.8.8:80").ok()?;
        let ip = socket.local_addr().ok()?.ip().to_string();
        if ip == "127.0.0.1" {
            return None;
        }
        Some(InterfaceFilter {
            whitelist: Some(vec![ip]),
            blacklist: None,
        })
    }

    #[tokio::test]
    async fn announcement_registers_over_tls_once_requested() {
        use crate::localsend::{LocalSendReceiver, LocalSendReceiverConfig};

        let port_reservation = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let discovery_port = port_reservation.local_addr().unwrap().port();
        drop(port_reservation);

        let dir = tempfile::tempdir().unwrap();
        let remote_identity = LocalIdentity::generate().unwrap();
        let local_identity = LocalIdentity::generate().unwrap();
        let remote_registry = Arc::new(Registry::new());
        let local_registry = Arc::new(Registry::new());
        let (updates, mut peer_updates) = mpsc::channel(4);
        let (consent_tx, _consents) = mpsc::channel(4);
        let mut receiver = LocalSendReceiver::start(LocalSendReceiverConfig {
            bind_port: 0,
            alias: "announcing-fixture".into(),
            spool_root: dir.path().into(),
            registry: remote_registry.clone(),
            consent_tx,
            epoch: 1,
            identity: Some(remote_identity.clone()),
            storage: None,
        })
        .await
        .unwrap();
        let discovery = LocalSendDiscovery::start_on_port(
            DiscoveryConfig {
                receiver_port: 43210,
                alias: "replying-fixture".into(),
                identity: local_identity.clone(),
                registry: local_registry.clone(),
                epoch: 1,
                interface_filter: active_lan_only(),
                group_v6: None,
            },
            discovery_port,
            move || updates.try_send(()).expect("one discovery notification"),
        )
        .await
        .unwrap();
        let source = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut packet = serde_json::json!({
            "alias": "announcing-fixture",
            "version": "2.2",
            "fingerprint": remote_identity.fingerprint,
            "port": receiver.port(),
            "protocol": "https",
            "announce": false
        });
        let destination = ("127.0.0.1", discovery_port);
        source
            .send_to(packet.to_string().as_bytes(), destination)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while local_registry.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the real listener must parse a response datagram");
        tokio::time::timeout(Duration::from_secs(1), peer_updates.recv())
            .await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            remote_registry.is_empty(),
            "announce:false must not create a register"
        );

        assert!(!local_registry.peers()[0].capability.is_ready());
        packet["announce"] = true.into();
        packet["fingerprint"] = "AB".repeat(32).into();
        source.send_to(packet.to_string().as_bytes(), destination).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), peer_updates.recv()).await.unwrap().unwrap();
        tokio::time::sleep(REGISTER_TIMEOUT).await;
        assert!(local_registry.peers().iter().all(|p| !p.capability.is_ready()));
        assert!(remote_registry.is_empty(), "mismatched TLS must not register");
        packet["fingerprint"] = remote_identity.fingerprint.to_ascii_lowercase().into();
        source
            .send_to(packet.to_string().as_bytes(), destination)
            .await
            .unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(peer) = remote_registry.peers().pop() {
                    return peer;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        tokio::time::timeout(Duration::from_secs(2), peer_updates.recv()).await.unwrap().unwrap();
        let ready: Vec<_> = local_registry.peers().into_iter().filter(|p| p.capability.is_ready()).collect();
        assert_eq!(ready.len(), 1);
        assert!(ready[0].observation.key.service_instance.eq_ignore_ascii_case(&remote_identity.fingerprint));
        discovery.stop().await;
        receiver.stop().await;
        let peer = outcome.expect("announcement must trigger a real TLS /register response");
        assert!(peer_updates.try_recv().is_err(), "the same endpoint only refreshed TTL");
        assert_eq!(
            peer.observation.key.service_instance,
            local_identity.fingerprint
        );
        assert_eq!(peer.display_name.as_deref(), Some("replying-fixture"));
        assert_eq!(peer.observation.key.port, 43210);
        let rebound = std::net::UdpSocket::bind(("0.0.0.0", discovery_port));
        assert!(
            rebound.is_ok(),
            "discovery must release the isolated UDP listener"
        );
    }

    #[tokio::test]
    async fn two_instances_discover_each_other_over_multicast() {
        let identity_a = LocalIdentity::generate().unwrap();
        let identity_b = LocalIdentity::generate().unwrap();
        let registry_a = Arc::new(Registry::new());
        let registry_b = Arc::new(Registry::new());
        let a = LocalSendDiscovery::start(DiscoveryConfig {
            receiver_port: DEFAULT_PORT,
            alias: "a".into(),
            identity: identity_a,
            registry: registry_a,
            epoch: 1,
            interface_filter: active_lan_only(),
            group_v6: None,
        })
        .await
        .unwrap();
        let b = LocalSendDiscovery::start(DiscoveryConfig {
            receiver_port: DEFAULT_PORT,
            alias: "b".into(),
            identity: identity_b,
            registry: registry_b.clone(),
            epoch: 1,
            interface_filter: active_lan_only(),
            group_v6: None,
        })
        .await
        .unwrap();
        for _ in 0..40 {
            if !registry_b.is_empty() {
                break;
            }
            a.announce().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            !registry_b.is_empty(),
            "instance B must discover instance A"
        );
        let peer = registry_b.peers()[0].clone();
        assert_eq!(peer.observation.key.protocol, Protocol::LocalSend);
        assert!(!peer.capability.is_ready(), "no HTTPS receiver was started");
        b.stop().await;
        a.stop().await;
    }
}
