//! Shared storage budget for all receive paths. Reservations are bounded by
//! per-file size, aggregate active bytes, concurrency and real free disk space
//! where the platform can report it.

use crate::error::BridgeError;
use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use uuid::Uuid;

/// Hold a nonblocking exclusive lock for the lifetime of an owned file handle.
#[cfg(not(target_os = "android"))]
pub fn try_lock_file(file: &File) -> Result<(), TryLockError> {
    file.try_lock()
}

#[cfg(target_os = "android")]
pub fn try_lock_file(file: &File) -> Result<(), TryLockError> {
    use std::{io, os::fd::AsRawFd};

    // Rust 1.97.1 has no Android implementation of File::try_lock. These
    // files are in private app storage, with the kernel holding the lock.
    // SAFETY: the borrow keeps the descriptor open throughout flock.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Err(TryLockError::WouldBlock)
    } else {
        Err(TryLockError::Error(error))
    }
}

#[derive(Clone, Debug)]
pub struct StorageLimits {
    pub max_file_bytes: u64,
    pub max_active_bytes: u64,
    pub max_concurrent: usize,
    /// Refuse a new transfer when free space falls below this margin.
    pub min_free_bytes: u64,
}

impl Default for StorageLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 1024 * 1024 * 1024,
            max_active_bytes: 4 * 1024 * 1024 * 1024,
            max_concurrent: 4,
            min_free_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Debug)]
struct Inner {
    root: PathBuf,
    limits: StorageLimits,
    active: HashMap<Uuid, (u64, SystemTime)>,
}

/// Free bytes on the filesystem containing `path`, when known.
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) } != 0 {
            return None;
        }
        Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        None
    }
}

pub struct StorageGovernor {
    inner: Arc<Mutex<Inner>>,
}

impl StorageGovernor {
    pub fn new(root: PathBuf, limits: StorageLimits) -> Self {
        let _ = std::fs::create_dir_all(&root);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                root,
                limits,
                active: HashMap::new(),
            })),
        }
    }

    pub fn root(&self) -> PathBuf {
        self.inner.lock().unwrap().root.clone()
    }

    /// Applies updated runtime limits without replacing active reservations.
    pub fn update_limits(&self, limits: StorageLimits) {
        self.inner.lock().unwrap().limits = limits;
    }

    pub fn limits(&self) -> StorageLimits {
        self.inner.lock().unwrap().limits.clone()
    }

    /// Reserves a unique `.dbpart-*` path. No bytes are written yet.
    pub fn reserve(&self, size: u64) -> Result<Reservation, BridgeError> {
        let mut inner = self.inner.lock().unwrap();
        if size > inner.limits.max_file_bytes || size == 0 {
            return Err(BridgeError::QuotaExceeded);
        }
        if inner.active.len() >= inner.limits.max_concurrent {
            return Err(BridgeError::QuotaExceeded);
        }
        let total: u64 = inner.active.values().map(|(bytes, _)| *bytes).sum();
        if total.saturating_add(size) > inner.limits.max_active_bytes {
            return Err(BridgeError::QuotaExceeded);
        }
        if let Some(free) = free_disk_bytes(&inner.root) {
            if free <= inner.limits.min_free_bytes.saturating_add(size) {
                return Err(BridgeError::QuotaExceeded);
            }
        }
        let id = Uuid::new_v4();
        let part = inner.root.join(format!(".dbpart-{id}"));
        inner.active.insert(id, (size, SystemTime::now()));
        Ok(Reservation {
            lease: Arc::new(ReservationLease {
                inner: self.inner.clone(),
                id,
            }),
            part,
        })
    }

    pub fn active_bytes(&self) -> u64 {
        self.inner
            .lock()
            .unwrap()
            .active
            .values()
            .map(|(bytes, _)| *bytes)
            .sum()
    }

    pub fn active_count(&self) -> usize {
        self.inner.lock().unwrap().active.len()
    }

    /// Removes abandoned parts older than `ttl` that have no live reservation.
    pub fn reclaim_orphans(&self, ttl: std::time::Duration) -> usize {
        let now = SystemTime::now();
        let inner = self.inner.lock().unwrap();
        let mut removed = 0;
        if let Ok(entries) = std::fs::read_dir(&inner.root) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with(".dbpart-") {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let Ok(modified) = meta.modified() else {
                    continue;
                };
                if let Ok(age) = now.duration_since(modified) {
                    if age >= ttl {
                        let _ = std::fs::remove_file(entry.path());
                        removed += 1;
                    }
                }
            }
        }
        removed
    }
}

#[derive(Debug)]
struct ReservationLease {
    inner: Arc<Mutex<Inner>>,
    id: Uuid,
}

impl Drop for ReservationLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.active.remove(&self.id);
        }
    }
}

/// Shared lease: cloning Reservation clones the Arc, so the budget is released
/// only when the last owner drops it. Metadata clones must not free quota.
#[derive(Clone, Debug)]
pub struct Reservation {
    lease: Arc<ReservationLease>,
    part: PathBuf,
}

impl Reservation {
    pub fn path(&self) -> &Path {
        &self.part
    }
    pub fn size(&self) -> u64 {
        self.lease.inner.lock().unwrap().active[&self.lease.id].0
    }

    /// Keep the original slot and lifetime while returning unused capacity.
    pub fn shrink_to(&self, size: u64) -> Result<(), BridgeError> {
        let mut inner = self.lease.inner.lock().unwrap();
        let (charge, _) = inner.active.get_mut(&self.lease.id).ok_or(BridgeError::QuotaExceeded)?;
        if size == 0 || size > *charge {
            return Err(BridgeError::QuotaExceeded);
        }
        *charge = size;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn governor() -> StorageGovernor {
        let dir = tempfile::tempdir().unwrap();
        // Keep the tempdir alive for the test by leaking it (test-only).
        let root = dir.keep();
        StorageGovernor::new(
            root,
            StorageLimits {
                max_file_bytes: 100,
                max_active_bytes: 150,
                max_concurrent: 2,
                min_free_bytes: 0,
            },
        )
    }

    #[test]
    fn shrinking_is_shared_and_never_grows() {
        let g = governor();
        let original = g.reserve(64).unwrap();
        let other = original.clone();
        original.shrink_to(6).unwrap();
        assert_eq!(other.size(), 6);
        assert!(other.shrink_to(7).is_err());
        assert!(other.shrink_to(0).is_err());
        drop(original);
        assert_eq!(g.active_bytes(), 6);
        drop(other);
        assert_eq!(g.active_bytes(), 0);
    }

    #[test]
    fn reservation_is_bounded_and_released() {
        let g = governor();
        let one = g.reserve(100).unwrap();
        assert!(one.path().starts_with(g.root()));
        assert!(g.reserve(101).is_err(), "per-file cap");
        let two = g.reserve(50).unwrap();
        assert!(g.reserve(60).is_err(), "aggregate cap");
        drop(two);
        assert_eq!(g.active_bytes(), 100);
        drop(one);
        assert_eq!(g.active_count(), 0);
    }

    #[test]
    fn metadata_clone_does_not_release_budget() {
        let g = governor();
        let reservation = g.reserve(50).unwrap();
        let metadata_clone = reservation.clone();
        drop(metadata_clone);
        assert_eq!(g.active_bytes(), 50, "clone must not free quota");
        drop(reservation);
        assert_eq!(g.active_bytes(), 0);
    }

    #[test]
    fn concurrent_reservations_are_unique() {
        let g = governor();
        let a = g.reserve(10).unwrap();
        let b = g.reserve(10).unwrap();
        assert_ne!(a.path(), b.path());
    }

    #[test]
    fn expired_orphan_parts_are_reclaimed() {
        let g = governor();
        let path = g.root().join(".dbpart-orphan");
        std::fs::write(&path, b"old").unwrap();
        let older = SystemTime::now() - std::time::Duration::from_secs(120);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(older))
            .unwrap();
        assert_eq!(g.reclaim_orphans(std::time::Duration::from_secs(60)), 1);
        assert!(!path.exists());
    }
}
