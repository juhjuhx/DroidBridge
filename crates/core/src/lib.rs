//! DropBridge core: protocol-neutral session, peer, routing and spool contracts.
//!
//! All contracts here are implementation-owned, not upstream APIs.

pub mod error;
pub mod registry;
pub mod route;
pub mod session;
pub mod source;
pub mod spool;
pub mod storage;
pub mod types;

pub use error::{BridgeError, CancelOutcome};
pub use registry::Registry;
pub use route::{select_route, Candidate, Route, RoutePolicy};
pub use session::{Consent, SessionManager, SessionView};
pub use source::{path_name, SourceKind, SourceRegistry, TransferSource};
pub use spool::{ReceiveOptions, ReceivedFile, Spool};
pub use storage::{free_disk_bytes, Reservation, StorageGovernor, StorageLimits};
pub use types::*;
