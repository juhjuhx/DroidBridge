//! Protocol-neutral contracts. These are DropBridge's own types, not upstream APIs.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Protocol {
    AirDrop,
    QuickShare,
    LocalSend,
    NearShare,
    Guest,
}

/// Identity of a discovered receiver. Epoch changes on network generation change.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EndpointKey {
    pub protocol: Protocol,
    pub service_instance: String,
    pub interface_id: String,
    /// Kept verbatim so IPv6 scopes (fe80::1%en0) survive.
    pub address: String,
    pub port: u16,
    pub epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscoverySource {
    Mdns,
    Ble,
    Multicast,
    Awdl,
    Mscdp,
    Manual,
    SystemHandoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceLevel {
    Seen,
    Resolved,
    Negotiated,
    Verified,
}

#[derive(Clone, Debug)]
pub struct Observation {
    pub key: EndpointKey,
    pub source: DiscoverySource,
    pub observed_at: u64,
    pub expires_at: u64,
    pub evidence: EvidenceLevel,
    /// Ranking hint only. Never an identity or authorization signal.
    pub rssi_hint: Option<i8>,
}

impl Observation {
    pub fn is_stale(&self, now: u64) -> bool {
        now >= self.expires_at
    }
}

/// Confidence state. Names of operating systems are never used to infer this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeerState {
    Seen,
    Resolved,
    Negotiated,
    ReadyToOffer,
    Authorized,
    Rejected,
    Transferring,
    Verifying,
    Completed,
    HandedOff,
    Failed,
    Cancelled,
    UnknownOutcome,
    Expired,
    Unsupported,
    BlockedPermission,
    BlockedHardware,
}

impl PeerState {
    /// Only a locally validated capability (not a radio sighting) can be offered.
    pub fn is_ready(&self) -> bool {
        matches!(self, PeerState::ReadyToOffer | PeerState::Authorized)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            PeerState::Completed
                | PeerState::HandedOff
                | PeerState::Failed
                | PeerState::Rejected
                | PeerState::Cancelled
                | PeerState::UnknownOutcome
                | PeerState::Expired
                | PeerState::Unsupported
                | PeerState::BlockedPermission
                | PeerState::BlockedHardware
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    SendOnly,
    ReceiveOnly,
    SendReceive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMode {
    None,
    PerSessionConsent,
    SystemPicker,
    Pairing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    Lan,
    Ble,
    Awdl,
    WifiDirect,
    WifiAware,
    GuestHttp,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContentKind {
    File,
    Directory,
    Text,
    Link,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: Option<u64>,
    pub supports_directory: bool,
    pub supports_resume: bool,
    pub requires_same_network: bool,
}

#[derive(Clone, Debug)]
pub struct Capability {
    pub status: PeerState,
    pub direction: Direction,
    pub auth: AuthMode,
    pub transport: Transport,
    pub content_kinds: Vec<ContentKind>,
    pub limits: Limits,
    pub source: DiscoverySource,
}

impl Capability {
    /// A radio sighting is only a hint; it never grants readiness.
    pub fn hint(source: DiscoverySource) -> Self {
        Self {
            status: PeerState::Seen,
            direction: Direction::SendReceive,
            auth: AuthMode::PerSessionConsent,
            transport: match source {
                DiscoverySource::Ble => Transport::Ble,
                DiscoverySource::Awdl => Transport::Awdl,
                DiscoverySource::Mscdp => Transport::Unknown,
                _ => Transport::Lan,
            },
            content_kinds: Vec::new(),
            limits: Limits::default(),
            source,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.status.is_ready()
    }

    /// True when the observation can legitimately mature into READY_TO_OFFER
    /// after a protocol probe and consent policy check.
    pub fn is_ready_after_negotiation(&self) -> bool {
        matches!(
            self.status,
            PeerState::Seen | PeerState::Resolved | PeerState::Negotiated
        )
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Offer {
    pub file_name: String,
    pub size: u64,
    pub kind: ContentKind,
    pub origin: String,
    pub intended_destination: String,
}

/// A protocol-level ACK. This is not a receiver-computed SHA256.
#[derive(Clone, Debug, Serialize)]
pub struct Receipt {
    pub protocol_ack: bool,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct TransferJob {
    pub id: uuid::Uuid,
    /// Deliberately separate from the protocol session id.
    pub protocol_session_id: Option<String>,
    pub offer: Offer,
    pub state: PeerState,
}

#[derive(Clone, Debug)]
pub struct InterfaceEvent {
    pub interface_id: String,
    pub epoch: u64,
    pub change: InterfaceChange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterfaceChange {
    Added,
    Removed,
    AddressChanged,
    Suspended,
    Resumed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_key_distinguishes_epoch_interface_and_protocol() {
        let base = EndpointKey {
            protocol: Protocol::LocalSend,
            service_instance: "bedroom".into(),
            interface_id: "en0".into(),
            address: "192.168.1.5".into(),
            port: 53317,
            epoch: 7,
        };
        let mut different_epoch = base.clone();
        different_epoch.epoch = 8;
        let mut different_iface = base.clone();
        different_iface.interface_id = "en1".into();
        let mut different_proto = base.clone();
        different_proto.protocol = Protocol::QuickShare;

        assert_ne!(base, different_epoch);
        assert_ne!(base, different_iface);
        assert_ne!(base, different_proto);
    }

    #[test]
    fn observation_expires_exactly_at_deadline() {
        let key = EndpointKey {
            protocol: Protocol::Guest,
            service_instance: "s".into(),
            interface_id: "lo0".into(),
            address: "127.0.0.1".into(),
            port: 1234,
            epoch: 1,
        };
        let obs = Observation {
            key,
            source: DiscoverySource::Mdns,
            observed_at: 10,
            expires_at: 30,
            evidence: EvidenceLevel::Resolved,
            rssi_hint: None,
        };
        assert!(!obs.is_stale(29));
        assert!(obs.is_stale(30));
        assert!(obs.is_stale(31));
    }

    #[test]
    fn seen_observation_is_not_a_ready_peer() {
        let cap = Capability::hint(DiscoverySource::Ble);
        assert_eq!(cap.status, PeerState::Seen);
        assert!(!cap.is_ready());
        assert!(cap.is_ready_after_negotiation());
    }
}
