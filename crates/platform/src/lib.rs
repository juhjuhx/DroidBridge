//! Thin OS boundaries: interface events and radio leases. No privileged
//! operations, no root main daemon, no silent network changes.

pub mod handoff;
pub mod hotspot;
pub mod link;
pub mod net;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub mod picker;
pub mod radio;

pub use net::{InterfaceState, InterfaceWatcher, NetworkChange};
pub use radio::{Lease, LeaseMode, RadioArbiter, RadioKind};
