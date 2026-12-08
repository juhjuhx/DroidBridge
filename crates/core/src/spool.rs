//! Bounded receive spool: fixed-size buffer, `.part` staging, atomic rename,
//! safe basenames and quota enforcement. No whole-file buffering.

use crate::error::BridgeError;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug)]
pub struct ReceiveOptions {
    pub max_bytes: Option<u64>,
    pub overwrite: bool,
    pub expected_size: Option<u64>,
    pub expected_sha256: Option<String>,
    pub chunk_size: usize,
}

impl Default for ReceiveOptions {
    fn default() -> Self {
        Self {
            max_bytes: None,
            overwrite: false,
            expected_size: None,
            expected_sha256: None,
            chunk_size: 64 * 1024,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ReceivedFile {
    pub path: PathBuf,
    pub size: u64,
    /// SHA256 computed locally by the receiver. Never presented as a native peer's receipt.
    pub sha256: String,
}

pub struct Spool {
    root: PathBuf,
}

impl Spool {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Resolve a basename to a unique target inside the spool root.
    /// Rejects traversal, absolute paths, nested paths and symlinks.
    pub fn safe_target(&self, name: &str) -> Result<PathBuf, BridgeError> {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(BridgeError::InvalidFilename);
        }
        let path = Path::new(name);
        if path.is_absolute() || path.file_name().and_then(|s| s.to_str()) != Some(name) {
            return Err(BridgeError::InvalidFilename);
        }
        let mut candidate = self.root.join(name);
        if is_symlink(&candidate) {
            return Err(BridgeError::InvalidFilename);
        }
        let mut counter = 2;
        while candidate.exists() {
            candidate = self.root.join(disambiguate(name, counter));
            if is_symlink(&candidate) {
                return Err(BridgeError::InvalidFilename);
            }
            counter += 1;
        }
        Ok(candidate)
    }

    /// Publish completed bytes without replacing a concurrent sender's file.
    pub fn publish(&self, part: &Path, name: &str) -> Result<PathBuf, BridgeError> {
        let mut staged = tempfile::TempPath::try_from_path(part)?;
        // The staging owner decides when to discard a failed or resumable transfer.
        staged.disable_cleanup(true);
        loop {
            let target = self.safe_target(name)?;
            match staged.persist_noclobber(&target) {
                Ok(()) => return Ok(target),
                Err(failure) if failure.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    staged = failure.path;
                }
                Err(failure) => return Err(failure.error.into()),
            }
        }
    }

    /// Stream `reader` into a `.part` file and atomically rename on success.
    pub async fn receive<R>(
        &self,
        name: &str,
        reader: &mut R,
        opts: ReceiveOptions,
    ) -> Result<ReceivedFile, BridgeError>
    where
        R: AsyncRead + Unpin,
    {
        self.safe_target(name)?;
        // The path guard also removes partial bytes when Android stops the runtime
        // while the reader is pending and this future is dropped.
        let (handle, part) = tempfile::Builder::new()
            .prefix(".dropbridge-")
            .suffix(".part")
            .tempfile_in(&self.root)?
            .into_parts();
        let mut file = tokio::fs::File::from_std(handle);

        let chunk_size = opts.chunk_size.max(4096);
        let mut buffer = vec![0u8; chunk_size];
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        let result: Result<(PathBuf, String), BridgeError> = async {
            loop {
                let n = reader.read(&mut buffer).await?;
                if n == 0 {
                    break;
                }
                if let Some(max) = opts.max_bytes {
                    if total.saturating_add(n as u64) > max {
                        return Err(BridgeError::QuotaExceeded);
                    }
                }
                hasher.update(&buffer[..n]);
                file.write_all(&buffer[..n]).await?;
                total += n as u64;
            }
            file.flush().await?;
            drop(file);
            let digest = hex::encode(hasher.finalize());
            if opts.expected_size.is_some_and(|size| total != size)
                || opts.expected_sha256.as_ref().is_some_and(|value| !value.eq_ignore_ascii_case(&digest))
            {
                return Err(BridgeError::Protocol("received file differs from offer".into()));
            }
            Ok((self.publish(&part, name)?, digest))
        }
        .await;

        let (target, sha256) = result?;

        Ok(ReceivedFile {
            path: target,
            size: total,
            sha256,
        })
    }
}

fn disambiguate(name: &str, counter: u32) -> String {
    match Path::new(name).file_stem().and_then(|s| s.to_str()) {
        Some(stem) if stem.len() == name.len() => format!("{} ({})", stem, counter),
        Some(stem) => {
            let ext = &name[stem.len()..];
            format!("{} ({}){}", stem, counter, ext)
        }
        None => format!("{} ({})", name, counter),
    }
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropped_receive_cleans_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let spool = Spool::new(dir.path().into());
        let (_sender, mut blocking_reader) = tokio::io::duplex(64);
        let mut receive = Box::pin(spool.receive("clip.bin", &mut blocking_reader, Default::default()));
        assert!(futures::poll!(receive.as_mut()).is_pending());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        drop(receive);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn traversal_filename_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let spool = Spool::new(dir.path().to_path_buf());
        assert!(spool.safe_target("../escape.txt").is_err());
        assert!(spool.safe_target("a/b.txt").is_err());
        assert!(spool.safe_target("/etc/passwd").is_err());
    }

    #[test]
    fn duplicate_name_gets_unique_suffix_without_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), b"original").unwrap();
        let spool = Spool::new(dir.path().to_path_buf());
        let target = spool.safe_target("note.txt").unwrap();
        assert_eq!(target.file_name().unwrap(), "note (2).txt");
    }

    #[test]
    fn simultaneous_same_name_preserves_each_payload() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let root = dir.path();
                let barrier = &barrier;
                scope.spawn(move || {
                    let part = root.join(format!("{i}.part"));
                    std::fs::write(&part, [i]).unwrap();
                    barrier.wait();
                    let saved = Spool::new(root.into()).publish(&part, "同名.bin").unwrap();
                    assert_eq!(std::fs::read(saved).unwrap(), vec![i]);
                });
            }
        });
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 8);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_target_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("link.txt"),
        )
        .unwrap();
        let spool = Spool::new(dir.path().to_path_buf());
        assert!(spool.safe_target("link.txt").is_err());
    }

    #[tokio::test]
    async fn receive_streams_in_bounded_chunks_and_writes_atomic_part() {
        let dir = tempfile::tempdir().unwrap();
        let spool = Spool::new(dir.path().to_path_buf());
        let payload = vec![7u8; 256 * 1024];
        let cursor = std::io::Cursor::new(payload.clone());
        let mut reader = tokio::io::BufReader::new(cursor);
        let received = spool
            .receive("big.bin", &mut reader, ReceiveOptions::default())
            .await
            .unwrap();
        assert_eq!(received.size, payload.len() as u64);
        assert_eq!(std::fs::read(&received.path).unwrap(), payload);
        assert!(!dir.path().join("big.bin.part").exists());
        assert_eq!(received.sha256.len(), 64);
    }

    #[tokio::test]
    async fn quota_exceeded_leaves_no_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let spool = Spool::new(dir.path().to_path_buf());
        let opts = ReceiveOptions {
            max_bytes: Some(4),
            ..Default::default()
        };
        let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(vec![1u8; 16]));
        assert!(spool
            .receive("too-big.bin", &mut reader, opts)
            .await
            .is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
