//! Shared error and outcome types.

use crate::types::PeerState;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("peer is not ready: {0:?}")]
    PeerNotReady(PeerState),
    #[error("session {0} was rejected")]
    SessionRejected(Uuid),
    #[error("session {0} was cancelled")]
    SessionCancelled(Uuid),
    #[error("session not found: {0}")]
    SessionNotFound(Uuid),
    #[error("per-session consent is required before sending")]
    ConsentRequired,
    #[error("unsafe or invalid file name")]
    InvalidFilename,
    #[error("transfer exceeds configured quota")]
    QuotaExceeded,
    #[error("no usable route to receiver")]
    NoRoute,
    #[error("protocol failure: {0}")]
    Protocol(String),
    #[error("I/O failure: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    AlreadyCancelled,
    NotFound,
}
