//! Peer registry with TTL, per-interface epochs and conservative identity rules.

use crate::error::BridgeError;
use crate::types::{Capability, DiscoverySource, EndpointKey, Observation, PeerState, Protocol};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Clone, Debug)]
pub struct Peer {
    /// Untrusted discovery label. Never part of route selection or peer identity.
    pub display_name: Option<String>,
    pub observation: Observation,
    pub capability: Capability,
}

pub struct Registry {
    peers: Mutex<HashMap<EndpointKey, Peer>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self {
            peers: Mutex::new(HashMap::new()),
        }
    }

    /// Keyed by the full endpoint identity. Same alias/IP never merges two keys.
    pub fn upsert(&self, observation: Observation, capability: Capability) {
        self.upsert_with_presence_change(observation, capability);
    }

    /// Reports a newly visible endpoint or changed source/status. Refreshing an
    /// existing endpoint's TTL does not change its presence.
    pub fn upsert_with_presence_change(
        &self,
        observation: Observation,
        capability: Capability,
    ) -> bool {
        self.observe_named(observation, capability, None)
    }

    pub fn observe_named(
        &self,
        observation: Observation,
        capability: Capability,
        display_name: Option<String>,
    ) -> bool {
        if observation.expires_at <= observation.observed_at {
            return false;
        }
        let now = observation.observed_at;
        let source = observation.source;
        let status = capability.status;
        let mut peers = self.peers.lock().unwrap();
        // Hints cannot replace or prolong a live, proven transport.
        if status == PeerState::Seen && peers.get(&observation.key).is_some_and(|old|
            old.capability.is_ready() && !old.observation.is_stale(now)) {
            return false;
        }
        let old = peers.insert(
            observation.key.clone(),
            Peer {
                display_name: display_name.clone(),
                observation,
                capability,
            },
        );
        old.is_none_or(|peer| {
            peer.observation.is_stale(now)
                || peer.display_name != display_name
                || peer.observation.source != source
                || peer.capability.status != status
        })
    }

    pub fn len(&self) -> usize {
        self.peers.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn peers(&self) -> Vec<Peer> {
        self.peers.lock().unwrap().values().cloned().collect()
    }

    pub fn remove(&self, key: &EndpointKey) {
        self.peers.lock().unwrap().remove(key);
    }

    /// The Quick Share engine also reports Mdns, but owns its ready endpoints.
    pub fn retire_mdns_hints(&self, epoch: u64) -> usize {
        let mut peers = self.peers.lock().unwrap();
        let before = peers.len();
        peers.retain(|key, peer| {
            key.epoch != epoch
                || peer.observation.source != DiscoverySource::Mdns
                || peer.capability.status != PeerState::Resolved
        });
        before - peers.len()
    }

    /// Withdraws the observations owned by one mDNS browse generation.
    pub fn remove_mdns_instance(&self, protocol: Protocol, fullname: &str, epoch: u64) -> bool {
        let mut peers = self.peers.lock().unwrap();
        let before = peers.len();
        peers.retain(|key, peer| {
            peer.observation.source != DiscoverySource::Mdns
                || key.protocol != protocol
                || key.epoch != epoch
                || !key.service_instance.eq_ignore_ascii_case(fullname)
        });
        peers.len() != before
    }

    pub fn prune(&self, now: u64) -> usize {
        let mut peers = self.peers.lock().unwrap();
        let before = peers.len();
        peers.retain(|_, p| !p.observation.is_stale(now));
        before - peers.len()
    }

    /// A new network generation on one interface invalidates only that interface.
    pub fn invalidate_interface(&self, interface_id: &str, epoch: u64) -> usize {
        let mut peers = self.peers.lock().unwrap();
        let before = peers.len();
        peers.retain(|_, p| {
            p.observation.key.interface_id != interface_id || p.observation.key.epoch >= epoch
        });
        before - peers.len()
    }

    /// Rebinding a discovery provider retires its observations from earlier epochs.
    pub fn invalidate_source_epoch(&self, protocol: Protocol, source: DiscoverySource, epoch: u64) {
        self.peers.lock().unwrap().retain(|key, peer| {
            key.protocol != protocol || peer.observation.source != source || key.epoch >= epoch
        });
    }

    /// Revalidation on use: stale entries are dropped, never silently reused.
    pub fn resolve(&self, key: &EndpointKey, now: u64) -> Result<Peer, BridgeError> {
        let mut peers = self.peers.lock().unwrap();
        let stale = peers
            .get(key)
            .map(|p| p.observation.is_stale(now))
            .unwrap_or(true);
        if stale {
            peers.remove(key);
            return Err(BridgeError::PeerNotReady(PeerState::Expired));
        }
        let peer = peers
            .get(key)
            .cloned()
            .ok_or(BridgeError::PeerNotReady(PeerState::Expired))?;
        if Self::unusable(peer.capability.status) {
            return Err(BridgeError::PeerNotReady(peer.capability.status));
        }
        Ok(peer)
    }

    fn unusable(status: PeerState) -> bool {
        matches!(
            status,
            PeerState::BlockedPermission
                | PeerState::BlockedHardware
                | PeerState::Unsupported
                | PeerState::Rejected
                | PeerState::Failed
                | PeerState::Cancelled
                | PeerState::Expired
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;

    fn key(proto: Protocol, iface: &str, epoch: u64) -> EndpointKey {
        EndpointKey {
            protocol: proto,
            service_instance: "dev".into(),
            interface_id: iface.into(),
            address: "192.168.1.9".into(),
            port: 53317,
            epoch,
        }
    }

    fn observation(k: EndpointKey, now: u64, ttl: u64) -> Observation {
        Observation {
            key: k,
            source: DiscoverySource::Mdns,
            observed_at: now,
            expires_at: now + ttl,
            evidence: EvidenceLevel::Resolved,
            rssi_hint: None,
        }
    }

    fn ready() -> Capability {
        Capability {
            status: PeerState::ReadyToOffer,
            direction: Direction::SendReceive,
            auth: AuthMode::PerSessionConsent,
            transport: Transport::Lan,
            content_kinds: vec![ContentKind::File],
            limits: Limits::default(),
            source: DiscoverySource::Mdns,
        }
    }

    #[test]
    fn rename_changes_presence_but_ttl_refresh_does_not() {
        let registry = Registry::new();
        let endpoint = key(Protocol::LocalSend, "lan", 1);
        let observe = |at, name: &str| {
            registry.observe_named(observation(endpoint.clone(), at, 30), ready(), Some(name.into()))
        };
        assert!(observe(1, "Studio"));
        assert!(!observe(2, "Studio"));
        assert!(observe(3, "客廳"));
        assert_eq!(registry.len(), 1);
        let peer = registry.resolve(&endpoint, 32).unwrap();
        assert_eq!(peer.display_name.as_deref(), Some("客廳"));
        assert!(registry.resolve(&endpoint, 33).is_err());
    }

    #[test]
    fn hints_neither_downgrade_nor_extend_confirmed_endpoints() {
        let registry = Registry::new();
        let endpoint = key(Protocol::LocalSend, "lan", 1);
        let mut hint = ready();
        hint.status = PeerState::Seen;
        assert!(registry.observe_named(observation(endpoint.clone(), 1, 10), ready(), None));
        assert!(!registry.observe_named(observation(endpoint.clone(), 9, 60), hint.clone(), None));
        assert!(registry.resolve(&endpoint, 10).unwrap().capability.is_ready());
        assert!(registry.observe_named(observation(endpoint.clone(), 11, 60), hint, None));
        assert!(!registry.resolve(&endpoint, 12).unwrap().capability.is_ready());
    }

    #[test]
    fn stale_peer_is_removed_on_prune() {
        let reg = Registry::new();
        reg.upsert(
            observation(key(Protocol::LocalSend, "en0", 1), 10, 5),
            ready(),
        );
        assert_eq!(reg.len(), 1);
        assert_eq!(reg.prune(16), 1);
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn same_alias_different_identity_is_not_merged() {
        let reg = Registry::new();
        let mut a = key(Protocol::LocalSend, "en0", 1);
        a.service_instance = "living-room".into();
        a.address = "192.168.1.10".into();
        let mut b = a.clone();
        b.address = "192.168.1.11".into();
        reg.upsert(observation(a.clone(), 1, 30), ready());
        reg.upsert(observation(b.clone(), 1, 30), ready());
        assert_eq!(reg.len(), 2);
    }

    #[test]
    fn interface_epoch_change_invalidates_only_that_interface() {
        let reg = Registry::new();
        reg.upsert(
            observation(key(Protocol::LocalSend, "en0", 1), 1, 30),
            ready(),
        );
        reg.upsert(
            observation(key(Protocol::LocalSend, "en1", 1), 1, 30),
            ready(),
        );
        let removed = reg.invalidate_interface("en0", 2);
        assert_eq!(removed, 1);
        assert_eq!(reg.len(), 1);
        assert_eq!(reg.peers()[0].observation.key.interface_id, "en1");
    }

    #[test]
    fn rebinding_localsend_only_removes_prior_multicast_observations() {
        let registry = Registry::new();
        let old = key(Protocol::LocalSend, "lan", 1);
        let fresh = key(Protocol::LocalSend, "lan", 2);
        let manual = key(Protocol::LocalSend, "manual", 1);
        let other = key(Protocol::QuickShare, "lan", 1);
        for (endpoint, source) in [
            (&old, DiscoverySource::Multicast),
            (&fresh, DiscoverySource::Multicast),
            (&manual, DiscoverySource::Manual),
            (&other, DiscoverySource::Multicast),
        ] {
            let mut obs = observation(endpoint.clone(), 1, 30);
            obs.source = source;
            registry.upsert(
                obs,
                Capability {
                    source,
                    ..ready()
                },
            );
        }
        registry.invalidate_source_epoch(Protocol::LocalSend, DiscoverySource::Multicast, 2);
        assert!(registry.resolve(&old, 2).is_err());
        for endpoint in [fresh, manual, other] {
            assert!(registry.resolve(&endpoint, 2).is_ok());
        }
    }

    #[test]
    fn resolve_revalidates_and_rejects_stale_peer() {
        let reg = Registry::new();
        let k = key(Protocol::AirDrop, "en0", 1);
        reg.upsert(observation(k.clone(), 1, 5), ready());
        assert!(reg.resolve(&k, 10).is_err());
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn newer_observation_of_same_key_updates_expiry() {
        let reg = Registry::new();
        let k = key(Protocol::Guest, "lo0", 1);
        reg.upsert(observation(k.clone(), 1, 5), ready());
        reg.upsert(observation(k.clone(), 8, 5), ready());
        assert_eq!(reg.prune(10), 0);
        assert_eq!(reg.peers()[0].observation.expires_at, 13);
    }

    #[test]
    fn already_expired_observation_is_not_stored() {
        let reg = Registry::new();
        let obs = Observation {
            observed_at: 100,
            expires_at: 50,
            ..observation(key(Protocol::AirDrop, "en0", 1), 100, 0)
        };
        reg.upsert(obs, ready());
        assert!(
            reg.is_empty(),
            "expired observations must never enter the registry"
        );
    }

    #[test]
    fn resolve_rejects_blocked_and_unsupported_capabilities() {
        let reg = Registry::new();
        let k = key(Protocol::AirDrop, "en0", 1);
        let mut blocked = ready();
        blocked.status = PeerState::BlockedPermission;
        reg.upsert(observation(k.clone(), 1, 30), blocked);
        assert!(matches!(
            reg.resolve(&k, 2),
            Err(BridgeError::PeerNotReady(PeerState::BlockedPermission))
        ));

        let k2 = key(Protocol::NearShare, "en0", 1);
        let mut unsupported = ready();
        unsupported.status = PeerState::Unsupported;
        reg.upsert(observation(k2.clone(), 1, 30), unsupported);
        assert!(matches!(
            reg.resolve(&k2, 2),
            Err(BridgeError::PeerNotReady(PeerState::Unsupported))
        ));
    }
}
