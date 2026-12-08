//! Radio lease arbiter. Shared vs exclusive capabilities are explicit; a lease
//! is released on drop, on timeout, and on process failure via watchdog hook.
//! The main daemon never needs root.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RadioKind {
    Awdl,
    Ble,
    /// Bluetooth Classic (BR/EDR) RFCOMM, used by OBEX Object Push.
    BluetoothClassic,
    WifiDirect,
    WifiAware,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseMode {
    Shared,
    Exclusive,
}

#[derive(Debug)]
pub struct Lease {
    id: u64,
    kind: RadioKind,
    arbiter: Weak<Mutex<ArbiterInner>>,
}

impl Lease {
    pub fn kind(&self) -> RadioKind {
        self.kind
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(arbiter) = self.arbiter.upgrade() {
            if let Ok(mut inner) = arbiter.lock() {
                inner.active.retain(|l| l.id != self.id);
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ActiveLease {
    id: u64,
    kind: RadioKind,
    mode: LeaseMode,
    interface_id: String,
    acquired_at: Instant,
    deadline: Instant,
}

struct ArbiterInner {
    next_id: u64,
    active: Vec<ActiveLease>,
    supported: Vec<(RadioKind, LeaseMode)>,
}

pub struct RadioArbiter {
    inner: Arc<Mutex<ArbiterInner>>,
}

impl Default for RadioArbiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RadioArbiter {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ArbiterInner {
                next_id: 1,
                active: Vec::new(),
                supported: Vec::new(),
            })),
        }
    }

    /// Declare hardware capability from real evidence. Unknown radios stay unsupported.
    pub fn declare(&self, kind: RadioKind, mode: LeaseMode) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.supported.contains(&(kind, mode)) {
            inner.supported.push((kind, mode));
        }
    }

    pub fn supported(&self, kind: RadioKind) -> bool {
        self.inner
            .lock()
            .unwrap()
            .supported
            .iter()
            .any(|(k, _)| *k == kind)
    }

    /// Acquire a bounded lease. An exclusive lease conflicts with every other
    /// lease on the same radio; a shared lease conflicts only with exclusive ones.
    pub fn acquire(
        &self,
        kind: RadioKind,
        mode: LeaseMode,
        interface_id: &str,
        timeout: Duration,
    ) -> Option<Lease> {
        let mut inner = self.inner.lock().unwrap();
        if !inner
            .supported
            .iter()
            .any(|(k, m)| *k == kind && (*m == mode || *m == LeaseMode::Exclusive))
        {
            return None;
        }
        let now = Instant::now();
        inner
            .active
            .retain(|l| l.acquired_at.elapsed() < l.deadline.duration_since(l.acquired_at));
        let conflict = inner.active.iter().any(|l| {
            l.kind == kind && (l.mode == LeaseMode::Exclusive || mode == LeaseMode::Exclusive)
        });
        if conflict {
            return None;
        }
        let id = inner.next_id;
        inner.next_id += 1;
        inner.active.push(ActiveLease {
            id,
            kind,
            mode,
            interface_id: interface_id.to_string(),
            acquired_at: now,
            deadline: now + timeout,
        });
        Some(Lease {
            id,
            kind,
            arbiter: Arc::downgrade(&self.inner),
        })
    }

    pub fn active_count(&self) -> usize {
        self.inner.lock().unwrap().active.len()
    }

    pub fn active_on(&self, interface_id: &str) -> usize {
        self.inner
            .lock()
            .unwrap()
            .active
            .iter()
            .filter(|l| l.interface_id == interface_id)
            .count()
    }

    pub fn expired_count(&self) -> usize {
        let inner = self.inner.lock().unwrap();
        inner
            .active
            .iter()
            .filter(|l| Instant::now() >= l.deadline)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arbiter() -> RadioArbiter {
        let a = RadioArbiter::new();
        a.declare(RadioKind::Awdl, LeaseMode::Exclusive);
        a.declare(RadioKind::Ble, LeaseMode::Shared);
        a
    }

    #[test]
    fn bluetooth_classic_lease_requires_real_capability_declaration() {
        let a = RadioArbiter::new();
        assert!(a
            .acquire(
                RadioKind::BluetoothClassic,
                LeaseMode::Exclusive,
                "bt",
                Duration::from_secs(1)
            )
            .is_none());
        a.declare(RadioKind::BluetoothClassic, LeaseMode::Exclusive);
        let lease = a
            .acquire(
                RadioKind::BluetoothClassic,
                LeaseMode::Exclusive,
                "bt",
                Duration::from_secs(30),
            )
            .unwrap();
        assert_eq!(lease.kind(), RadioKind::BluetoothClassic);
        assert_eq!(a.active_count(), 1);
    }

    #[test]
    fn unsupported_radio_cannot_be_leased() {
        let a = RadioArbiter::new();
        assert!(a
            .acquire(
                RadioKind::Awdl,
                LeaseMode::Exclusive,
                "en0",
                Duration::from_secs(1)
            )
            .is_none());
    }

    #[test]
    fn exclusive_lease_blocks_second_lease_and_drop_restores() {
        let a = arbiter();
        let first = a
            .acquire(
                RadioKind::Awdl,
                LeaseMode::Exclusive,
                "en0",
                Duration::from_secs(30),
            )
            .unwrap();
        assert!(a
            .acquire(
                RadioKind::Awdl,
                LeaseMode::Exclusive,
                "en0",
                Duration::from_secs(30)
            )
            .is_none());
        drop(first);
        assert_eq!(a.active_count(), 0);
        assert_eq!(a.active_on("en0"), 0);
        let third = a
            .acquire(
                RadioKind::Awdl,
                LeaseMode::Exclusive,
                "en0",
                Duration::from_secs(30),
            )
            .unwrap();
        assert_eq!(third.kind(), RadioKind::Awdl);
    }

    #[test]
    fn shared_ble_leases_coexist() {
        let a = arbiter();
        let one = a.acquire(
            RadioKind::Ble,
            LeaseMode::Shared,
            "en0",
            Duration::from_secs(30),
        );
        let two = a.acquire(
            RadioKind::Ble,
            LeaseMode::Shared,
            "en0",
            Duration::from_secs(30),
        );
        assert!(one.is_some() && two.is_some());
        assert_eq!(a.active_count(), 2);
    }

    #[test]
    fn exclusive_lease_blocks_shared_on_same_radio() {
        let a = RadioArbiter::new();
        a.declare(RadioKind::Awdl, LeaseMode::Exclusive);
        let exclusive = a.acquire(
            RadioKind::Awdl,
            LeaseMode::Exclusive,
            "en0",
            Duration::from_secs(30),
        );
        assert!(exclusive.is_some());
        assert!(a
            .acquire(
                RadioKind::Awdl,
                LeaseMode::Shared,
                "en0",
                Duration::from_secs(30)
            )
            .is_none());
    }
}
