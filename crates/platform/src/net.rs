//! Interface generation tracking. A network generation change invalidates only
//! the affected interface; duplicate events never cause a rescan storm.

use bridge_core::{InterfaceChange, InterfaceEvent};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkChange {
    None,
    EpochAdvanced,
    InterfaceRemoved,
}

pub struct InterfaceState {
    epochs: HashMap<String, u64>,
}

impl Default for InterfaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl InterfaceState {
    pub fn new() -> Self {
        Self {
            epochs: HashMap::new(),
        }
    }

    pub fn seed(&mut self, interface_id: &str, epoch: u64) {
        self.epochs
            .entry(interface_id.to_string())
            .and_modify(|e| *e = (*e).max(epoch))
            .or_insert(epoch);
    }

    pub fn epoch(&self, interface_id: &str) -> u64 {
        self.epochs.get(interface_id).copied().unwrap_or(0)
    }

    /// Returns true only for a genuinely new generation on that interface.
    pub fn apply(&mut self, event: &InterfaceEvent) -> NetworkChange {
        let current = self.epoch(event.interface_id.as_str());
        if event.epoch <= current {
            return NetworkChange::None;
        }
        self.seed(&event.interface_id, event.epoch);
        match event.change {
            bridge_core::InterfaceChange::Removed => NetworkChange::InterfaceRemoved,
            _ => NetworkChange::EpochAdvanced,
        }
    }

    /// Compare the full IPv4/IPv6 set, emitting at most one event per interface.
    pub fn changes_since(
        &mut self,
        previous: &[(String, String)],
        current: &[(String, String)],
    ) -> Vec<InterfaceEvent> {
        let old = addresses_by_interface(previous);
        let new = addresses_by_interface(current);
        let names = old
            .keys()
            .chain(new.keys())
            .copied()
            .collect::<BTreeSet<_>>();
        let mut changed = Vec::new();
        for name in names {
            let change = match (old.get(name), new.get(name)) {
                (None, Some(_)) => InterfaceChange::Added,
                (Some(_), None) => InterfaceChange::Removed,
                (Some(before), Some(after)) if before != after => InterfaceChange::AddressChanged,
                _ => continue,
            };
            let event = InterfaceEvent {
                interface_id: name.into(),
                // Existing listeners and observations start at generation 1.
                epoch: self.epoch(name).max(1) + 1,
                change,
            };
            self.apply(&event);
            changed.push(event);
        }
        changed
    }

    /// Snapshot of physical interfaces. Used for diagnostics only; discovery
    /// still waits for native events and never scans arbitrary address ranges.
    pub fn snapshot() -> Vec<(String, String)> {
        let Ok(interfaces) = if_addrs::get_if_addrs() else {
            return Vec::new();
        };
        let mut out: Vec<(String, String)> = interfaces
            .into_iter()
            .map(|i| {
                let address = i.ip().to_string();
                (i.name, address)
            })
            .collect();
        out.sort();
        out
    }
}

fn addresses_by_interface(snapshot: &[(String, String)]) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut interfaces: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for (name, address) in snapshot {
        interfaces
            .entry(name.as_str())
            .or_default()
            .insert(address.as_str());
    }
    interfaces
}

/// Implemented by native OS adapters (netlink, NetworkManager D-Bus, Windows
/// WinRT, Apple network notifications, Android ConnectivityManager).
pub trait InterfaceWatcher {
    fn next_event(&mut self) -> impl std::future::Future<Output = Option<InterfaceEvent>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(iface: &str, epoch: u64, change: InterfaceChange) -> InterfaceEvent {
        InterfaceEvent {
            interface_id: iface.into(),
            epoch,
            change,
        }
    }

    #[test]
    fn duplicate_event_does_not_advance_epoch() {
        let mut state = InterfaceState::new();
        assert_eq!(
            state.apply(&event("en0", 1, InterfaceChange::AddressChanged)),
            NetworkChange::EpochAdvanced
        );
        assert_eq!(
            state.apply(&event("en0", 1, InterfaceChange::AddressChanged)),
            NetworkChange::None
        );
        assert_eq!(
            state.apply(&event("en0", 0, InterfaceChange::Added)),
            NetworkChange::None
        );
    }

    #[test]
    fn events_are_scoped_to_one_interface() {
        let mut state = InterfaceState::new();
        state.apply(&event("en0", 1, InterfaceChange::Added));
        state.apply(&event("en1", 1, InterfaceChange::Added));
        state.apply(&event("en0", 2, InterfaceChange::Removed));
        assert_eq!(state.epoch("en0"), 2);
        assert_eq!(state.epoch("en1"), 1);
    }

    #[test]
    fn stable_dual_stack_and_reordered_records_are_not_address_changes() {
        let mut state = InterfaceState::new();
        let before = vec![
            ("en0".into(), "192.0.2.5".into()),
            ("en0".into(), "fe80::1".into()),
            ("en0".into(), "fe80::2".into()),
        ];
        let mut reordered = before.clone();
        reordered.reverse();
        assert!(state.changes_since(&before, &before).is_empty());
        assert!(state.changes_since(&before, &reordered).is_empty());
    }

    #[test]
    fn only_changed_interface_advances_on_repeated_switches() {
        let mut state = InterfaceState::new();
        let first = vec![
            ("en0".into(), "192.0.2.5".into()),
            ("en0".into(), "fe80::1".into()),
            ("en1".into(), "198.51.100.4".into()),
        ];
        let mut second = first.clone();
        second[1].1 = "fe80::2".into();
        second.push(("en0".into(), "fe80::3".into()));
        let events = state.changes_since(&first, &second);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].interface_id, "en0");
        assert_eq!(events[0].epoch, 2);
        assert!(matches!(events[0].change, InterfaceChange::AddressChanged));
        let events = state.changes_since(&second, &first);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].epoch, 3);
        assert_eq!(state.epoch("en1"), 0);
        assert!(state.changes_since(&first, &first).is_empty());

        let without_en0 = first[2..].to_vec();
        let removed = state.changes_since(&first, &without_en0);
        assert_eq!(removed.len(), 1);
        assert!(matches!(removed[0].change, InterfaceChange::Removed));
        let added = state.changes_since(&without_en0, &first);
        assert_eq!(added.len(), 1);
        assert!(matches!(added[0].change, InterfaceChange::Added));
        assert_eq!(added[0].epoch, 5);
    }

    #[test]
    fn snapshot_is_diagnostic_and_bounded() {
        let snapshot = InterfaceState::snapshot();
        assert!(snapshot.len() < 64, "unexpected interface explosion");
    }
}
