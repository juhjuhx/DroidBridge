//! mDNS/DNS-SD provider for known service types only. A resolved DNS-SD
//! instance is `RESOLVED`, never `READY`; protocol probing and consent are
//! required before an offer can be made.

use crate::discovery::ServiceType;
use bridge_core::{
    BridgeError, Capability, Direction, DiscoverySource, EndpointKey, EvidenceLevel, Limits,
    Observation, PeerState, Protocol, Registry, Transport,
};
use mdns_sd::{DaemonStatus, ScopedIp, ServiceDaemon, ServiceEvent};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

pub struct MdnsProvider {
    epoch: u64,
    daemon: ServiceDaemon,
    services: Vec<String>,
    consumers: JoinSet<()>,
    shutdown_requested: bool,
}

impl MdnsProvider {
    /// Browses only the service types supplied by the bounded scheduler.
    pub fn start(
        services: Vec<ServiceType>,
        registry: Arc<Registry>,
        epoch: u64,
    ) -> Result<Self, BridgeError> {
        Self::start_with_updates(services, registry, epoch, || {})
    }

    pub fn start_with_updates(
        services: Vec<ServiceType>,
        registry: Arc<Registry>,
        epoch: u64,
        peers_changed: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, BridgeError> {
        let mut provider = Self {
            epoch,
            daemon: ServiceDaemon::new()
                .map_err(|e| BridgeError::Protocol(format!("mdns daemon: {e}")))?,
            services: Vec::new(),
            consumers: JoinSet::new(),
            shutdown_requested: false,
        };
        let mut watched = Vec::new();
        let mut receivers = Vec::new();
        for service in &services {
            // mdns-sd expects a fully qualified DNS-SD type.
            let full = if service.service.ends_with('.') {
                service.service.clone()
            } else {
                format!("{}.", service.service)
            };
            let receiver = provider
                .daemon
                .browse(&full)
                .map_err(|e| BridgeError::Protocol(format!("mdns browse {full}: {e}")))?;
            receivers.push(receiver);
            watched.push((full, service.protocol));
        }

        // Each browse has its own event channel; consuming only the first one
        // would silently drop every other service type.
        let watched = Arc::new(watched);
        let peers_changed = Arc::new(peers_changed);
        for receiver in receivers {
            let peers_changed = peers_changed.clone();
            provider.consumers.spawn(consume_events(
                receiver,
                watched.clone(),
                registry.clone(),
                epoch,
                move || peers_changed(),
            ));
        }
        provider.services = watched.iter().map(|(name, _)| name.clone()).collect();
        Ok(provider)
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn watched_services(&self) -> &[String] {
        &self.services
    }

    pub async fn stop(mut self) -> Result<(), BridgeError> {
        let acknowledgment = match self.daemon.shutdown() {
            Ok(channel) => Some(channel),
            Err(mdns_sd::Error::DaemonShutdown) => None,
            Err(error) => return Err(BridgeError::Protocol(format!("mDNS shutdown: {error}"))),
        };
        self.shutdown_requested = true;
        tokio::time::timeout(Duration::from_millis(500), async {
            if let Some(channel) = acknowledgment {
                let status = channel.recv_async().await.map_err(|error| {
                    BridgeError::Protocol(format!("mDNS shutdown acknowledgment: {error}"))
                })?;
                if status != DaemonStatus::Shutdown {
                    return Err(BridgeError::Protocol(
                        "mDNS daemon did not report shutdown".into(),
                    ));
                }
            }
            while let Some(result) = self.consumers.join_next().await {
                result
                    .map_err(|error| BridgeError::Protocol(format!("mDNS browse task: {error}")))?;
            }
            Ok(())
        })
        .await
        .map_err(|_| BridgeError::Protocol("mDNS shutdown timed out".into()))?
    }
}

impl Drop for MdnsProvider {
    fn drop(&mut self) {
        if !self.shutdown_requested {
            match self.daemon.shutdown() {
                Ok(_) | Err(mdns_sd::Error::DaemonShutdown) => {}
                Err(error) => tracing::warn!(%error, "mDNS cleanup request failed"),
            }
        }
    }
}

/// Abstraction over an mDNS event channel so event handling is testable
/// without multicast hardware.
trait EventStream: Send {
    async fn recv(&mut self) -> Option<ServiceEvent>;
}

impl EventStream for mdns_sd::Receiver<ServiceEvent> {
    async fn recv(&mut self) -> Option<ServiceEvent> {
        self.recv_async().await.ok()
    }
}

/// A resolved DNS-SD instance is a hint only: it never becomes READY and is
/// never authorized without a protocol probe and explicit consent.
async fn consume_events(
    mut events: impl EventStream,
    watched: Arc<Vec<(String, Protocol)>>,
    registry: Arc<Registry>,
    epoch: u64,
    peers_changed: impl Fn() + Send,
) {
    while let Some(event) = events.recv().await {
        let info = match event {
            ServiceEvent::ServiceRemoved(service, fullname) => {
                if watched
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(&service))
                    .is_some_and(|(_, protocol)| {
                        registry.remove_mdns_instance(*protocol, &fullname, epoch)
                    })
                {
                    peers_changed();
                }
                continue;
            }
            ServiceEvent::ServiceResolved(info) => info,
            _ => continue,
        };
        let fullname = info.get_fullname().to_ascii_lowercase();
        let Some(protocol) = watched
            .iter()
            .find(|(name, _)| fullname.ends_with(&name.to_ascii_lowercase()))
            .map(|(_, proto)| *proto)
        else {
            continue;
        };
        let now = now_secs();
        let mut changed = false;
        for address in info.get_addresses() {
            let interface_id = match address {
                ScopedIp::V6(v6)
                    if protocol == Protocol::AirDrop && v6.addr().is_unicast_link_local() =>
                {
                    // Network changes invalidate endpoints by interface name. A
                    // link-local address without a zone has no usable route.
                    let scope = v6.scope_id();
                    if scope.index == 0 || scope.name.is_empty() {
                        continue;
                    }
                    scope.name.clone()
                }
                _ if address.is_ipv6() => "ipv6".into(),
                _ => "lan".into(),
            };
            let key = EndpointKey {
                protocol,
                service_instance: info.get_fullname().to_string(),
                interface_id,
                address: address.to_string(),
                port: info.get_port(),
                epoch,
            };
            changed |= registry.upsert_with_presence_change(
                Observation {
                    key,
                    source: DiscoverySource::Mdns,
                    observed_at: now,
                    expires_at: now + 30,
                    evidence: EvidenceLevel::Resolved,
                    rssi_hint: None,
                },
                Capability {
                    status: PeerState::Resolved,
                    direction: Direction::SendReceive,
                    auth: bridge_core::AuthMode::PerSessionConsent,
                    transport: Transport::Lan,
                    content_kinds: Vec::new(),
                    limits: Limits::default(),
                    source: DiscoverySource::Mdns,
                },
            );
        }
        if changed {
            peers_changed();
        }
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
    use bridge_core::{DiscoverySource, EvidenceLevel, PeerState, Protocol};
    use mdns_sd::ServiceInfo;
    use std::collections::HashMap;
    use tokio::sync::mpsc;

    impl EventStream for mpsc::UnboundedReceiver<ServiceEvent> {
        async fn recv(&mut self) -> Option<ServiceEvent> {
            mpsc::UnboundedReceiver::recv(self).await
        }
    }

    fn resolved(ty: &str, name: &str, ip: &str, port: u16) -> ServiceEvent {
        ServiceEvent::ServiceResolved(Box::new(
            ServiceInfo::new(
                ty,
                name,
                "host.local.",
                ip,
                port,
                None::<HashMap<String, String>>,
            )
            .unwrap()
            .as_resolved_service(),
        ))
    }

    #[tokio::test]
    async fn every_browsed_type_yields_a_resolved_hint_from_its_own_receiver() {
        let registry = Arc::new(Registry::new());
        let watched = Arc::new(vec![
            ("_airdrop._tcp.local.".to_string(), Protocol::AirDrop),
            (
                "_FC9F5ED42C8A._tcp.local.".to_string(),
                Protocol::QuickShare,
            ),
        ]);
        let (airdrop_tx, airdrop_rx) = mpsc::unbounded_channel();
        let (quick_tx, quick_rx) = mpsc::unbounded_channel();
        let airdrop_task = tokio::spawn(consume_events(
            airdrop_rx,
            watched.clone(),
            registry.clone(),
            7,
            || {},
        ));
        let quick_task = tokio::spawn(consume_events(quick_rx, watched, registry.clone(), 7, || {}));

        airdrop_tx
            .send(resolved(
                "_airdrop._tcp.local.",
                "Studio",
                "192.168.1.20",
                8777,
            ))
            .unwrap();
        quick_tx
            .send(resolved(
                "_FC9F5ED42C8A._tcp.local.",
                "Pixel",
                "192.168.1.21",
                8888,
            ))
            .unwrap();
        drop((airdrop_tx, quick_tx));
        airdrop_task.await.unwrap();
        quick_task.await.unwrap();

        let peers = registry.peers();
        assert_eq!(peers.len(), 2, "both receivers must be consumed");
        let protocols: Vec<_> = peers.iter().map(|p| p.observation.key.protocol).collect();
        assert!(protocols.contains(&Protocol::AirDrop));
        assert!(protocols.contains(&Protocol::QuickShare));
        for peer in peers {
            assert_eq!(peer.observation.source, DiscoverySource::Mdns);
            assert_eq!(peer.observation.evidence, EvidenceLevel::Resolved);
            assert_eq!(peer.capability.status, PeerState::Resolved);
            assert!(!peer.capability.status.is_ready());
            assert_eq!(peer.observation.key.epoch, 7);
        }
    }

    #[tokio::test]
    async fn airdrop_link_local_hints_keep_the_resolving_interface() {
        use if_addrs::{IfAddr, IfOperStatus, Ifv6Addr, Interface};

        let ip = "fe80::42".parse().unwrap();
        let scoped = |name: &str, index| {
            ScopedIp::from(&Interface {
                name: name.into(),
                addr: IfAddr::V6(Ifv6Addr {
                    ip,
                    netmask: "ffff:ffff:ffff:ffff::".parse().unwrap(),
                    prefixlen: 64,
                    broadcast: None,
                }),
                index: Some(index),
                oper_status: IfOperStatus::Up,
                is_p2p: false,
                #[cfg(windows)]
                adapter_name: name.into(),
            })
        };
        let ty = "_airdrop._tcp.local.";
        let mut info = ServiceInfo::new(
            ty,
            "Studio",
            "studio.local.",
            "fe80::42",
            8777,
            None::<HashMap<String, String>>,
        )
        .unwrap()
        .as_resolved_service();
        info.addresses
            .extend([scoped("awdl0", 7), scoped("wlan0", 8)]);
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(ServiceEvent::ServiceResolved(Box::new(info)))
            .unwrap();
        drop(tx);

        let registry = Arc::new(Registry::new());
        consume_events(
            rx,
            Arc::new(vec![(ty.into(), Protocol::AirDrop)]),
            registry.clone(),
            7,
            || {},
        )
        .await;

        let peers = registry.peers();
        assert_eq!(peers.len(), 2, "bare link-local addresses are not usable");
        for (name, index) in [("awdl0", 7), ("wlan0", 8)] {
            let peer = peers
                .iter()
                .find(|p| p.observation.key.interface_id == name)
                .unwrap();
            assert_eq!(
                peer.observation.key.address,
                scoped(name, index).to_string()
            );
            assert_eq!(peer.capability.status, PeerState::Resolved);
            assert_eq!(peer.capability.transport, Transport::Lan);
        }
        assert_eq!(registry.invalidate_interface("awdl0", 8), 1);
        assert_eq!(registry.peers()[0].observation.key.interface_id, "wlan0");
    }

    #[tokio::test]
    async fn goodbye_retires_only_matching_observations_and_allows_rediscovery() {
        let registry = Arc::new(Registry::new());
        let ty = "_airdrop._tcp.local.";
        let quick = "_FC9F5ED42C8A._tcp.local.";
        let full = "Studio._airdrop._tcp.local.";
        let watched = Arc::new(vec![
            (ty.into(), Protocol::AirDrop),
            (quick.into(), Protocol::QuickShare),
        ]);
        let consume = |events, epoch| {
            let (tx, rx) = mpsc::unbounded_channel();
            for event in events {
                tx.send(event).unwrap();
            }
            drop(tx);
            consume_events(rx, watched.clone(), registry.clone(), epoch, || {})
        };
        consume(vec![resolved(ty, "Studio", "192.168.1.23", 8777)], 8).await;
        let mut manual = registry.peers().pop().unwrap();
        manual.observation.source = DiscoverySource::Manual;
        manual.observation.key.epoch = 7;
        manual.capability.source = DiscoverySource::Manual;
        registry.upsert(manual.observation, manual.capability);
        consume(
            vec![
                resolved(ty, "Studio", "192.168.1.20", 8777),
                resolved(ty, "Studio", "192.168.1.21", 8777),
                resolved(quick, "Studio", "192.168.1.22", 8888),
            ],
            7,
        )
        .await;
        assert_eq!(registry.len(), 5);

        consume(
            vec![ServiceEvent::ServiceRemoved(quick.into(), full.into())],
            7,
        )
        .await;
        assert_eq!(
            registry.len(),
            5,
            "wrong service type must not evict observations"
        );
        consume(
            vec![ServiceEvent::ServiceRemoved(
                ty.to_ascii_uppercase(),
                full.to_ascii_uppercase(),
            )],
            7,
        )
        .await;
        let remaining = registry.peers();
        assert_eq!(
            remaining.len(),
            3,
            "goodbye must remove both old addresses immediately"
        );
        assert!(remaining
            .iter()
            .any(|peer| peer.observation.source == DiscoverySource::Manual));
        assert!(remaining.iter().any(|peer| peer.observation.key.epoch == 8));
        assert!(remaining
            .iter()
            .any(|peer| peer.observation.key.protocol == Protocol::QuickShare));

        consume(vec![resolved(ty, "Studio", "192.168.1.24", 8777)], 7).await;
        let peers = registry.peers();
        assert_eq!(peers.len(), 4);
        assert!(peers.iter().any(|peer| {
            peer.observation.key.address == "192.168.1.24" && peer.capability.status == PeerState::Resolved
        }));
    }

    #[tokio::test]
    async fn publishes_once_per_changed_snapshot_and_skips_refreshes() {
        let ty = "_airdrop._tcp.local.";
        let fullname = "Studio._airdrop._tcp.local.";
        let advertisement = || {
            ServiceEvent::ServiceResolved(Box::new(
                ServiceInfo::new(
                    ty,
                    "Studio",
                    "host.local.",
                    "192.168.1.20,192.168.1.21",
                    8777,
                    None::<HashMap<String, String>>,
                )
                .unwrap()
                .as_resolved_service(),
            ))
        };
        let (tx, rx) = mpsc::unbounded_channel();
        for event in [
            advertisement(),
            advertisement(),
            ServiceEvent::ServiceRemoved(ty.into(), "Unknown._airdrop._tcp.local.".into()),
            ServiceEvent::ServiceRemoved(ty.into(), fullname.into()),
            ServiceEvent::ServiceRemoved(ty.into(), fullname.into()),
            advertisement(),
        ] {
            tx.send(event).unwrap();
        }
        drop(tx);

        let registry = Arc::new(Registry::new());
        let snapshots = std::sync::Mutex::new(Vec::new());
        consume_events(
            rx,
            Arc::new(vec![(ty.into(), Protocol::AirDrop)]),
            registry.clone(),
            7,
            || snapshots.lock().unwrap().push(registry.len()),
        )
        .await;
        assert_eq!(snapshots.into_inner().unwrap(), [2, 0, 2]);
    }

    #[tokio::test]
    async fn provider_browses_only_known_service_types() {
        let registry = Arc::new(Registry::new());
        let provider = MdnsProvider::start(
            vec![ServiceType {
                protocol: Protocol::AirDrop,
                service: "_airdrop._tcp.local".into(),
            }],
            registry.clone(),
            1,
        )
        .unwrap();
        assert_eq!(
            provider.watched_services(),
            &["_airdrop._tcp.local.".to_string()]
        );
        assert!(registry.is_empty(), "browsing must not fabricate peers");
        provider.stop().await.unwrap();
    }

    #[tokio::test]
    async fn empty_service_list_does_not_start_a_browser() {
        let provider = MdnsProvider::start(Vec::new(), Arc::new(Registry::new()), 1).unwrap();
        assert!(provider.watched_services().is_empty());
        tokio::time::sleep(Duration::from_millis(10)).await;
        provider.stop().await.unwrap();
    }
}
