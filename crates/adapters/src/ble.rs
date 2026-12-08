//! BLE hint-only discovery boundary (T22). Native scanners on each platform
//! feed advertisements here; a radio sighting is always SEEN and can never be
//! promoted to READY without a real protocol probe and explicit consent.

use bridge_core::{
    Capability, DiscoverySource, EndpointKey, EvidenceLevel, Observation, Protocol, Registry,
};
use std::collections::HashSet;

/// One synthetic or platform-decoded BLE advertisement. No MAC address is
/// persisted beyond the current scan epoch: `address` is a per-scan identifier.
#[derive(Clone, Debug)]
pub struct BleAdvertisement {
    pub protocol: Protocol,
    pub service_uuid: String,
    pub rssi_hint: i8,
    pub instance: String,
    pub interface_id: String,
    pub address: String,
    pub epoch: u64,
}

/// Accepts only caller-supplied, verified service UUIDs. The UUID allowlist is
/// injected by the native platform layer because no UUID is guessed here.
pub struct BleHintSink {
    allowed_uuids: HashSet<String>,
}

impl BleHintSink {
    pub fn new(allowed_uuids: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed_uuids: allowed_uuids
                .into_iter()
                .map(|uuid| uuid.to_ascii_lowercase())
                .collect(),
        }
    }

    /// Returns true when the advertisement produced a SEEN hint.
    pub fn observe(&self, registry: &Registry, ad: BleAdvertisement) -> bool {
        let ble_protocol = matches!(
            ad.protocol,
            Protocol::AirDrop | Protocol::QuickShare | Protocol::NearShare
        );
        if !ble_protocol
            || !self
                .allowed_uuids
                .contains(&ad.service_uuid.to_ascii_lowercase())
            || ad.instance.is_empty()
            || ad.address.is_empty()
        {
            return false;
        }
        let now = now_secs();
        registry.upsert(
            Observation {
                key: EndpointKey {
                    protocol: ad.protocol,
                    service_instance: ad.instance,
                    interface_id: ad.interface_id,
                    address: ad.address,
                    port: 0, // no service endpoint; never a LAN route
                    epoch: ad.epoch,
                },
                source: DiscoverySource::Ble,
                observed_at: now,
                expires_at: now + 30,
                evidence: EvidenceLevel::Seen,
                rssi_hint: Some(ad.rssi_hint),
            },
            Capability::hint(DiscoverySource::Ble),
        );
        true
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
    use bridge_core::{DiscoverySource, EvidenceLevel, PeerState, Protocol, Registry};

    fn advertisement(protocol: Protocol, uuid: &str) -> BleAdvertisement {
        BleAdvertisement {
            protocol,
            service_uuid: uuid.into(),
            rssi_hint: -42,
            instance: "Nearby-Phone".into(),
            interface_id: "ble0".into(),
            address: "AA:BB:CC:DD:EE:FF".into(),
            epoch: 3,
        }
    }

    #[test]
    fn known_advertisement_is_a_seen_hint_never_ready() {
        let sink = BleHintSink::new(["0000FEAA".to_string()]);
        let registry = Registry::new();
        assert!(sink.observe(&registry, advertisement(Protocol::AirDrop, "0000feaa")));

        let peers = registry.peers();
        assert_eq!(peers.len(), 1);
        let peer = &peers[0];
        assert_eq!(peer.observation.key.protocol, Protocol::AirDrop);
        assert_eq!(peer.observation.key.epoch, 3);
        assert_eq!(peer.observation.key.port, 0, "BLE is not a LAN endpoint");
        assert_eq!(peer.observation.source, DiscoverySource::Ble);
        assert_eq!(peer.observation.evidence, EvidenceLevel::Seen);
        assert_eq!(peer.observation.rssi_hint, Some(-42));
        assert_eq!(peer.capability.status, PeerState::Seen);
        assert!(!peer.capability.is_ready());
    }

    #[test]
    fn unknown_service_uuid_is_ignored() {
        let sink = BleHintSink::new(["0000FEAA".to_string()]);
        let registry = Registry::new();
        assert!(!sink.observe(&registry, advertisement(Protocol::QuickShare, "0000FFFF")));
        assert!(registry.is_empty());
    }

    #[test]
    fn protocols_without_a_ble_bootstrap_are_ignored() {
        let sink = BleHintSink::new(["0000FEAA".to_string()]);
        let registry = Registry::new();
        assert!(!sink.observe(&registry, advertisement(Protocol::LocalSend, "0000FEAA")));
        assert!(!sink.observe(&registry, advertisement(Protocol::Guest, "0000FEAA")));
        assert!(registry.is_empty());
    }

    #[test]
    fn malformed_advertisement_is_ignored() {
        let sink = BleHintSink::new(["0000FEAA".to_string()]);
        let registry = Registry::new();
        let mut ad = advertisement(Protocol::NearShare, "0000FEAA");
        ad.instance.clear();
        assert!(!sink.observe(&registry, ad));
        let mut ad = advertisement(Protocol::NearShare, "0000FEAA");
        ad.address.clear();
        assert!(!sink.observe(&registry, ad));
        assert!(registry.is_empty());
    }
}
