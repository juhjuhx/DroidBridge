//! Unified, opaque file source contract shared by desktop, mobile and browser
//! transfers. Web callers only ever hold a source ID, never a local path.

use crate::error::BridgeError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum SourceKind {
    /// Existing user file, referenced by path (desktop shells / staging).
    FilePath,
    /// Browser chunked upload staged into a controlled folder.
    BrowserStaged,
    /// Android ContentResolver / ParcelFileDescriptor handle.
    ContentUri,
    /// iOS security-scoped file URL.
    SecurityScoped,
    /// Raw platform descriptor; the shell owns the lifetime.
    Descriptor,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct TransferSource {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub kind: SourceKind,
    pub created_at: u64,
    pub expires_at: u64,
    /// Provider URI/handle for native sources (ContentResolver / security
    /// scoped URL). The shell owns the reader; core only keeps the reference.
    pub uri: Option<String>,
    /// Present only when the product owns bytes on disk.
    pub local_path: Option<PathBuf>,
    /// Whether cleanup() may delete local_path.
    pub owned: bool,
    /// Storage budget held by this source; released when the source is dropped.
    #[serde(skip)]
    pub reservation: Option<crate::Reservation>,
}

impl TransferSource {
    pub fn new(
        name: String,
        size: u64,
        kind: SourceKind,
        local_path: Option<PathBuf>,
        owned: bool,
        ttl_secs: u64,
        uri: Option<String>,
    ) -> Self {
        let now = now_secs();
        Self {
            id: Uuid::new_v4().simple().to_string(),
            name,
            size,
            kind,
            uri,
            created_at: now,
            expires_at: now + ttl_secs,
            local_path,
            owned,
            reservation: None,
        }
    }

    pub fn is_expired(&self, now: u64) -> bool {
        now >= self.expires_at
    }

    /// Deletes only bytes this product staged; never user originals.
    pub fn cleanup(&self) {
        if self.owned {
            if let Some(path) = &self.local_path {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Owns exactly one reference to a source during a protocol operation.
pub struct SourceLease {
    registry: Arc<SourceRegistry>,
    id: String,
}

impl SourceLease {
    pub fn acquire(registry: Arc<SourceRegistry>, id: &str) -> Result<Self, BridgeError> {
        if !registry.lease(id) {
            return Err(BridgeError::InvalidFilename);
        }
        Ok(Self { registry, id: id.to_owned() })
    }
}

impl Drop for SourceLease {
    fn drop(&mut self) {
        self.registry.unlease(&self.id);
    }
}

#[derive(Default)]
pub struct SourceRegistry {
    sources: Mutex<HashMap<String, TransferSource>>,
    leases: Mutex<HashMap<String, usize>>,
}

impl SourceRegistry {
    pub fn new() -> Self {
        Self {
            sources: Mutex::new(HashMap::new()),
            leases: Mutex::new(HashMap::new()),
        }
    }

    /// Holds an active source stable across TTL expiry while a transfer runs.
    fn lease(&self, id: &str) -> bool {
        let sources = self.sources.lock().unwrap();
        if !sources.contains_key(id) || sources[id].is_expired(now_secs()) {
            return false;
        }
        *self
            .leases
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_insert(0) += 1;
        true
    }

    fn unlease(&self, id: &str) {
        let mut leases = self.leases.lock().unwrap();
        if let Some(count) = leases.get_mut(id) {
            if *count <= 1 {
                leases.remove(id);
            } else {
                *count -= 1;
            }
        }
    }

    pub fn register(&self, source: TransferSource) -> String {
        let id = source.id.clone();
        self.sources.lock().unwrap().insert(id.clone(), source);
        id
    }

    pub fn get(&self, id: &str) -> Result<TransferSource, BridgeError> {
        let sources = self.sources.lock().unwrap();
        let source = sources
            .get(id)
            .cloned()
            .ok_or(BridgeError::InvalidFilename)?;
        if source.is_expired(now_secs()) {
            return Err(BridgeError::PeerNotReady(crate::PeerState::Expired));
        }
        Ok(source)
    }

    pub fn path(&self, id: &str) -> Result<PathBuf, BridgeError> {
        let source = self.get(id)?;
        let path = source.local_path.ok_or(BridgeError::InvalidFilename)?;
        if source.kind == SourceKind::FilePath && (path.canonicalize()? != path || !path.is_file()) {
            return Err(BridgeError::InvalidFilename);
        }
        Ok(path)
    }

    /// Removes and cleans up an owned staging copy.
    pub fn release(&self, id: &str) -> bool {
        let mut sources = self.sources.lock().unwrap();
        if self.leases.lock().unwrap().contains_key(id) { return false; }
        let source = sources.remove(id);
        if let Some(source) = source {
            source.cleanup();
            true
        } else {
            false
        }
    }

    pub fn prune(&self) -> usize {
        let now = now_secs();
        let mut sources = self.sources.lock().unwrap();
        let leases = self.leases.lock().unwrap();
        let expired: Vec<_> = sources
            .iter()
            .filter(|(id, source)| source.is_expired(now) && !leases.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        drop(leases);
        for id in &expired {
            if let Some(source) = sources.remove(id) {
                source.cleanup();
            }
        }
        expired.len()
    }

    pub fn all(&self) -> Vec<TransferSource> {
        self.sources.lock().unwrap().values().cloned().collect()
    }
}

pub fn path_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_source_is_released_and_original_is_never_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("staged.bin");
        std::fs::write(&staged, b"bytes").unwrap();
        let original = dir.path().join("original.bin");
        std::fs::write(&original, b"keep").unwrap();
        let registry = SourceRegistry::new();
        let id = registry.register(TransferSource::new(
            "staged.bin".into(),
            5,
            SourceKind::BrowserStaged,
            Some(staged.clone()),
            true,
            60,
            None,
        ));
        assert_eq!(registry.path(&id).unwrap(), staged);
        assert!(registry.release(&id));
        assert!(!staged.exists(), "owned staging copy must be cleaned");
        assert!(original.exists(), "user files must survive");
    }

    #[test]
    fn active_source_cannot_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("leased.bin");
        std::fs::write(&staged, b"data").unwrap();
        let registry = SourceRegistry::new();
        let id = registry.register(TransferSource::new("leased.bin".into(), 4, SourceKind::BrowserStaged, Some(staged.clone()), true, 60, None));
        assert!(registry.lease(&id));
        assert!(!registry.release(&id));
        assert!(staged.exists());
        registry.unlease(&id);
        assert!(registry.release(&id));
        assert!(!staged.exists());
    }

    #[test]
    fn incomplete_batch_keeps_an_independent_transfer_alive() {
        let registry = Arc::new(SourceRegistry::new());
        let id = registry.register(TransferSource::new("cue".into(), 1, SourceKind::FilePath,
            None, false, 60, None));
        let active = SourceLease::acquire(registry.clone(), &id).unwrap();
        let batch = [id.as_str(), "missing"].into_iter()
            .map(|id| SourceLease::acquire(registry.clone(), id))
            .collect::<Result<Vec<_>, _>>();
        assert!(batch.is_err());
        assert!(!registry.release(&id));
        drop(active);
        assert!(registry.release(&id));
    }

    #[test]
    fn expired_source_is_not_usable() {
        let registry = SourceRegistry::new();
        let id = registry.register(TransferSource::new(
            "x".into(),
            0,
            SourceKind::ContentUri,
            None,
            false,
            0,
            Some("content://expired".into()),
        ));
        assert!(registry.get(&id).is_err());
        assert_eq!(registry.prune(), 1);
    }
}
