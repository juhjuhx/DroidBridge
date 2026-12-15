//! Route selection: hard gates first, then ranking. Explicit user choice overrides
//! ranking but never a hard gate.

use crate::types::{AuthMode, Capability, Direction, EndpointKey, PeerState, Protocol};

#[derive(Clone, Debug)]
pub struct Candidate {
    pub endpoint: EndpointKey,
    pub capability: Capability,
    /// Zero extra receiver app required (native OS receiver).
    pub native_receiver_without_extra_app: bool,
    pub throughput_hint: u64,
    /// Combined reachability and link-stability signal from a current probe.
    pub stable_link: bool,
    pub disruption_risk: f32,
    pub last_success_same_environment: bool,
    /// Current reachability against the peer's `requires_same_network` limit.
    pub same_network: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RoutePolicy {
    pub explicit_protocol: Option<Protocol>,
    pub disabled_protocols: Vec<Protocol>,
}

#[derive(Clone, Debug)]
pub struct Route {
    pub endpoint: EndpointKey,
    pub capability: Capability,
    pub score: f64,
}

impl Candidate {
    fn passes_hard_gates(&self, policy: &RoutePolicy) -> bool {
        if !self.capability.is_ready() {
            return false;
        }
        if self.capability.status == PeerState::Expired
            || self.capability.status == PeerState::BlockedPermission
            || self.capability.status == PeerState::BlockedHardware
            || self.capability.status == PeerState::Unsupported
        {
            return false;
        }
        if !self.stable_link || self.capability.content_kinds.is_empty() {
            return false;
        }
        if !matches!(
            self.capability.direction,
            Direction::SendOnly | Direction::SendReceive
        ) {
            return false;
        }
        if self.capability.auth == AuthMode::None {
            return false;
        }
        if self.capability.limits.requires_same_network && !self.same_network {
            return false;
        }
        if policy.disabled_protocols.contains(&self.endpoint.protocol) {
            return false;
        }
        if let Some(wanted) = policy.explicit_protocol {
            if wanted != self.endpoint.protocol {
                return false;
            }
        }
        true
    }

    fn score(&self) -> f64 {
        let mut score = 0.0;
        if self.native_receiver_without_extra_app {
            score += 1000.0;
        }
        score += (self.throughput_hint as f64).min(1000.0) / 10.0;
        if self.stable_link {
            score += 10.0;
        }
        if self.last_success_same_environment {
            score += 5.0;
        }
        let risk = (self.disruption_risk as f64).clamp(0.0, 1.0);
        score - risk * 20.0
    }

    /// Deterministic preference: higher score wins; equal scores prefer the
    /// lexicographically smaller endpoint so scan order cannot change a route.
    fn better(&self, other: &Self) -> std::cmp::Ordering {
        self.score()
            .partial_cmp(&other.score())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| format!("{:?}", other.endpoint).cmp(&format!("{:?}", self.endpoint)))
    }
}

/// Filter before ranking so an unsuitable native receiver cannot mask a valid route.
pub fn select_file_route(
    mut candidates: Vec<Candidate>,
    policy: &RoutePolicy,
    bytes: u64,
) -> Option<Route> {
    candidates.retain(|c| {
        c.capability.content_kinds.contains(&crate::types::ContentKind::File)
            && c.capability.limits.max_bytes.is_none_or(|limit| bytes <= limit)
    });
    select_route(candidates, policy)
}

pub fn select_route(candidates: Vec<Candidate>, policy: &RoutePolicy) -> Option<Route> {
    candidates
        .into_iter()
        .filter(|c| c.passes_hard_gates(policy))
        .max_by(|a, b| a.better(b))
        .map(|c| {
            let score = c.score();
            Route {
                endpoint: c.endpoint,
                capability: c.capability,
                score,
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;

    fn key(proto: Protocol) -> EndpointKey {
        EndpointKey {
            protocol: proto,
            service_instance: "dev".into(),
            interface_id: "en0".into(),
            address: "192.168.1.9".into(),
            port: 53317,
            epoch: 1,
        }
    }

    fn candidate(proto: Protocol, status: PeerState, native: bool) -> Candidate {
        Candidate {
            endpoint: key(proto),
            capability: Capability {
                status,
                direction: Direction::SendReceive,
                auth: AuthMode::PerSessionConsent,
                transport: Transport::Lan,
                content_kinds: vec![ContentKind::File],
                limits: Limits::default(),
                source: DiscoverySource::Mdns,
            },
            native_receiver_without_extra_app: native,
            throughput_hint: 100,
            stable_link: true,
            disruption_risk: 0.0,
            last_success_same_environment: false,
            same_network: true,
        }
    }

    #[test]
    fn file_limits_apply_before_route_ranking() {
        let mut native = candidate(Protocol::QuickShare, PeerState::ReadyToOffer, true);
        native.capability.limits.max_bytes = Some(0);
        let local = candidate(Protocol::LocalSend, PeerState::ReadyToOffer, false);
        let policy = RoutePolicy::default();
        let choices = vec![native.clone(), local.clone()];
        assert_eq!(select_file_route(choices.clone(), &policy, 0).unwrap().endpoint, native.endpoint);
        assert_eq!(select_file_route(choices, &policy, 1).unwrap().endpoint, local.endpoint);
        native.capability.content_kinds = vec![ContentKind::Text];
        assert!(select_file_route(vec![native], &policy, 0).is_none());
    }

    #[test]
    fn seen_peer_never_becomes_a_route() {
        let c = candidate(Protocol::AirDrop, PeerState::Seen, true);
        assert!(select_route(vec![c], &RoutePolicy::default()).is_none());
    }

    #[test]
    fn native_route_ranks_above_localsend_when_both_ready() {
        let routes = select_route(
            vec![
                candidate(Protocol::LocalSend, PeerState::ReadyToOffer, false),
                candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true),
            ],
            &RoutePolicy::default(),
        )
        .unwrap();
        assert_eq!(routes.endpoint.protocol, Protocol::AirDrop);
    }

    #[test]
    fn explicit_choice_overrides_rank_but_not_hard_gate() {
        let policy = RoutePolicy {
            explicit_protocol: Some(Protocol::LocalSend),
            ..RoutePolicy::default()
        };
        let routes = select_route(
            vec![
                candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true),
                candidate(Protocol::LocalSend, PeerState::ReadyToOffer, false),
            ],
            &policy,
        )
        .unwrap();
        assert_eq!(routes.endpoint.protocol, Protocol::LocalSend);

        let blocked_policy = RoutePolicy {
            explicit_protocol: Some(Protocol::AirDrop),
            ..RoutePolicy::default()
        };
        let only_localsend = vec![candidate(
            Protocol::LocalSend,
            PeerState::ReadyToOffer,
            false,
        )];
        assert!(select_route(only_localsend, &blocked_policy).is_none());
    }

    #[test]
    fn permission_or_hardware_blocked_candidates_are_filtered() {
        let blocked = vec![
            candidate(Protocol::AirDrop, PeerState::BlockedPermission, true),
            candidate(Protocol::QuickShare, PeerState::BlockedHardware, true),
        ];
        assert!(select_route(blocked, &RoutePolicy::default()).is_none());
    }

    #[test]
    fn same_network_requirement_is_a_hard_gate() {
        let mut c = candidate(Protocol::LocalSend, PeerState::ReadyToOffer, false);
        c.capability.limits.requires_same_network = true;
        c.same_network = false;
        assert!(select_route(vec![c], &RoutePolicy::default()).is_none());
    }

    #[test]
    fn receive_only_or_consent_free_capability_never_routes() {
        let mut receive_only = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        receive_only.capability.direction = Direction::ReceiveOnly;
        assert!(select_route(vec![receive_only], &RoutePolicy::default()).is_none());

        let mut no_consent = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        no_consent.capability.auth = AuthMode::None;
        assert!(select_route(vec![no_consent], &RoutePolicy::default()).is_none());
    }

    #[test]
    fn equal_scores_are_broken_by_endpoint_key_not_input_order() {
        let mut first = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        first.endpoint.service_instance = "z-phone".into();
        let mut second = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        second.endpoint.service_instance = "a-phone".into();
        let forward = select_route(vec![first.clone(), second.clone()], &RoutePolicy::default())
            .unwrap()
            .endpoint
            .service_instance;
        let reversed = select_route(vec![second, first], &RoutePolicy::default())
            .unwrap()
            .endpoint
            .service_instance;
        assert_eq!(
            forward, reversed,
            "route choice must not depend on scan order"
        );
        assert_eq!(forward, "a-phone");
    }

    #[test]
    fn disruption_risk_is_clamped() {
        let mut negative = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        negative.disruption_risk = -10.0;
        let mut zero = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        zero.disruption_risk = 0.0;
        assert_eq!(negative.score(), zero.score());

        let mut high = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        high.disruption_risk = 2.0;
        let mut max = candidate(Protocol::AirDrop, PeerState::ReadyToOffer, true);
        max.disruption_risk = 1.0;
        assert_eq!(high.score(), max.score());
    }
}
