//! Session state machine. Consent is per session and never inferred from a peer sighting.

use crate::error::{BridgeError, CancelOutcome};
use crate::types::{Capability, Offer, PeerState};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Consent {
    LocalUser,
    RemoteUser,
    SystemHandoff,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionView {
    pub id: Uuid,
    pub offer: Offer,
    pub status: PeerState,
    pub consent: Option<Consent>,
}

#[derive(Default)]
struct Sessions {
    active: HashMap<Uuid, SessionView>,
    history: VecDeque<SessionView>,
}

impl Sessions {
    fn archive(&mut self, id: Uuid, status: PeerState) -> bool {
        let Some(mut session) = self.active.remove(&id) else {
            return false;
        };
        session.status = status;
        session.consent = None;
        if self.history.len() == 200 {
            self.history.pop_front();
        }
        self.history.push_back(session);
        true
    }
}

pub struct SessionManager {
    sessions: Mutex<Sessions>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(Sessions::default()),
        }
    }

    /// Create a session only when both ends have a validated, current capability.
    pub fn offer(
        &self,
        offer: Offer,
        local: Capability,
        remote: Capability,
    ) -> Result<Uuid, BridgeError> {
        if !local.is_ready() {
            return Err(BridgeError::PeerNotReady(local.status));
        }
        if !remote.is_ready() {
            return Err(BridgeError::PeerNotReady(remote.status));
        }
        let id = Uuid::new_v4();
        self.sessions.lock().unwrap().active.insert(
            id,
            SessionView {
                id,
                offer,
                status: PeerState::ReadyToOffer,
                consent: None,
            },
        );
        Ok(id)
    }

    pub fn authorize(&self, id: Uuid, consent: Consent) -> Result<(), BridgeError> {
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions
            .active
            .get_mut(&id)
            .ok_or(BridgeError::SessionNotFound(id))?;
        if session.status != PeerState::ReadyToOffer {
            return Err(BridgeError::PeerNotReady(session.status));
        }
        session.consent = Some(consent);
        session.status = PeerState::Authorized;
        Ok(())
    }

    /// Atomically consume the grant before a worker is spawned.
    pub fn begin_transfer(&self, id: Uuid) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions.active.get_mut(&id) else {
            return false;
        };
        if session.status != PeerState::Authorized || session.consent.take().is_none() {
            return false;
        }
        session.status = PeerState::Transferring;
        true
    }

    pub fn finish_transfer(&self, id: Uuid, outcome: PeerState) -> bool {
        if !matches!(
            outcome,
            PeerState::Completed | PeerState::Failed | PeerState::Cancelled | PeerState::Rejected
        ) {
            return false;
        }
        let mut sessions = self.sessions.lock().unwrap();
        if !sessions
            .active
            .get(&id)
            .is_some_and(|s| s.status == PeerState::Transferring)
        {
            return false;
        }
        sessions.archive(id, outcome)
    }

    pub fn reject(&self, id: Uuid) -> Result<(), BridgeError> {
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions
            .active
            .get(&id)
            .ok_or(BridgeError::SessionNotFound(id))?;
        if session.status == PeerState::Transferring {
            return Err(BridgeError::PeerNotReady(session.status));
        }
        sessions.archive(id, PeerState::Rejected);
        Ok(())
    }

    pub fn cancel(&self, id: Uuid) -> CancelOutcome {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions
            .history
            .iter()
            .any(|s| s.id == id && s.status == PeerState::Cancelled)
        {
            return CancelOutcome::AlreadyCancelled;
        }
        if sessions
            .active
            .get(&id)
            .is_some_and(|s| s.status != PeerState::Transferring)
            && sessions.archive(id, PeerState::Cancelled)
        {
            return CancelOutcome::Cancelled;
        }
        CancelOutcome::NotFound
    }

    pub fn can_send(&self, id: Uuid) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .active
            .get(&id)
            .is_some_and(|s| s.status == PeerState::Authorized && s.consent.is_some())
    }

    pub fn all(&self) -> Vec<SessionView> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .active
            .values()
            .chain(sessions.history.iter())
            .cloned()
            .collect()
    }

    pub fn snapshot(&self, id: Uuid) -> Option<SessionView> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .active
            .get(&id)
            .or_else(|| sessions.history.iter().find(|s| s.id == id))
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;

    fn offer() -> Offer {
        Offer {
            file_name: "report.txt".into(),
            size: 12,
            kind: ContentKind::File,
            origin: "user".into(),
            intended_destination: "bedroom".into(),
        }
    }

    fn ready_capability() -> Capability {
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
    fn concurrent_claims_consume_one_grant_and_only_worker_can_finish() {
        let mgr = SessionManager::new();
        for outcome in [
            PeerState::Completed,
            PeerState::Failed,
            PeerState::Cancelled,
            PeerState::Rejected,
        ] {
            let id = mgr
                .offer(offer(), ready_capability(), ready_capability())
                .unwrap();
            mgr.authorize(id, Consent::LocalUser).unwrap();
            let claims = std::thread::scope(|scope| {
                let threads: Vec<_> = (0..4)
                    .map(|_| scope.spawn(|| mgr.begin_transfer(id)))
                    .collect();
                threads
                    .into_iter()
                    .map(|t| usize::from(t.join().unwrap()))
                    .sum::<usize>()
            });
            assert_eq!(claims, 1);
            assert!(!mgr.can_send(id));
            assert!(mgr.reject(id).is_err());
            assert!(mgr.finish_transfer(id, outcome));
            assert!(!mgr.finish_transfer(id, PeerState::Failed));
            assert!(mgr.authorize(id, Consent::LocalUser).is_err());
            mgr.cancel(id);
            assert_eq!(mgr.snapshot(id).unwrap().status, outcome);
        }
    }

    #[test]
    fn history_eviction_preserves_active_offers() {
        let mgr = SessionManager::new();
        let offer_file = || {
            mgr.offer(offer(), ready_capability(), ready_capability())
                .unwrap()
        };
        let active = offer_file();
        for _ in 0..201 {
            mgr.reject(offer_file()).unwrap();
        }
        assert_eq!(mgr.all().len(), 201);
        mgr.authorize(active, Consent::LocalUser).unwrap();
        assert!(mgr.begin_transfer(active));
    }

    #[test]
    fn unverified_capability_cannot_create_a_session() {
        let mgr = SessionManager::new();
        let cap = Capability::hint(DiscoverySource::Ble);
        let result = mgr.offer(offer(), ready_capability(), cap);
        assert!(result.is_err(), "SEEN peer must not be offered");
    }

    #[test]
    fn rejected_session_cannot_send() {
        let mgr = SessionManager::new();
        let id = mgr
            .offer(offer(), ready_capability(), ready_capability())
            .unwrap();
        mgr.reject(id).unwrap();
        assert!(!mgr.can_send(id));
        assert_eq!(mgr.snapshot(id).unwrap().status, PeerState::Rejected);
    }

    #[test]
    fn cancel_is_idempotent() {
        let mgr = SessionManager::new();
        let id = mgr
            .offer(offer(), ready_capability(), ready_capability())
            .unwrap();
        assert_eq!(mgr.cancel(id), CancelOutcome::Cancelled);
        assert_eq!(mgr.cancel(id), CancelOutcome::AlreadyCancelled);
        assert!(!mgr.can_send(id));
    }

    #[test]
    fn authorized_session_can_send_until_cancelled() {
        let mgr = SessionManager::new();
        let id = mgr
            .offer(offer(), ready_capability(), ready_capability())
            .unwrap();
        assert!(!mgr.can_send(id), "consent required");
        mgr.authorize(id, Consent::LocalUser).unwrap();
        assert!(mgr.can_send(id));
        mgr.cancel(id);
        assert!(!mgr.can_send(id));
    }
}
