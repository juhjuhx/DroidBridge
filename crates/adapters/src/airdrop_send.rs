//! Stage a bounded gzip body for Owly, which needs Content-Length before /Upload.
use super::write_reply;
use bridge_core::{source::SourceLease, BridgeError, SourceRegistry, Spool, StorageGovernor};
use owly_airdrop::proto::{
    archive::{
        compress::{Compressor, Encoder},
        cpio::{self, Entry},
    },
    messages::{AskFile, Offer},
    sender::{self, Action, Outcome},
};
use std::{
    io::{Read, Seek, Write},
    sync::Arc,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, PartialEq)]
pub enum Reply {
    Declined,
    Acknowledged,
}

/// The runtime supplies a consented source and an authenticated peer stream.
/// An acknowledgement is not evidence of the destination's digest.
pub async fn send_file<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    local_name: &str,
    sources: Arc<SourceRegistry>,
    id: &str,
    storage: &StorageGovernor,
    cancel: &CancellationToken,
) -> Result<Reply, BridgeError> {
    let lease = SourceLease::acquire(sources.clone(), id)?;
    let source = sources.get(id)?;
    let path = sources.path(id)?;
    let name = source.name;
    let size = source.size;
    let root = storage.root();
    Spool::new(root.clone()).safe_target(&name)?;
    if size > cpio::ODC_MAX_SIZE || name.contains('\0') {
        return Err(BridgeError::InvalidFilename);
    }
    let entry = Entry {
        name: format!("./{name}"),
        mode: 0o100644,
        size,
        nlink: 1,
        ino: 1,
        uid: 0,
        gid: 0,
        mtime: 0,
    };
    let offer = Offer::Files(vec![AskFile {
        name: name.clone(),
        file_type: sender::uti(&name, false).into(),
        size: Some(size),
        bom_path: entry.name.clone(),
        is_directory: false,
    }]);
    let limit = size + size / 64 + 4096;
    let reservation = storage.reserve(limit)?;
    let stopped = cancel.clone();
    let cancelled = || BridgeError::Protocol("AirDrop send cancelled".into());
    let (archive, len, _reservation) = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let mut input = std::fs::File::open(path)?;
        let mut archive = tempfile::tempfile_in(root)?;
        let mut encoder = Encoder::new(Compressor::Gzip, Default::default());
        let mut len = 0;
        let mut append = |data: Vec<u8>| -> Result<(), BridgeError> {
            len += data.len() as u64;
            if len > limit {
                return Err(BridgeError::QuotaExceeded);
            }
            archive.write_all(&data)?;
            Ok(())
        };
        append(encoder.write(&cpio::odc_header(&entry)))?;
        let mut buf = [0; 65536];
        let mut count = 0;
        loop {
            if stopped.is_cancelled() {
                return Err(cancelled());
            }
            let n = input.read(&mut buf)?;
            count += n as u64;
            if count > size || (n == 0 && count != size) {
                return Err(BridgeError::Protocol("AirDrop source size changed".into()));
            }
            if n == 0 {
                break;
            }
            append(encoder.write(&buf[..n]))?;
        }
        append(encoder.write(&cpio::odc_trailer()))?;
        append(encoder.finish())?;
        archive.rewind()?;
        Ok((archive, len, reservation))
    })
    .await
    .map_err(|e| BridgeError::Protocol(e.to_string()))??;
    let mut file = tokio::fs::File::from_std(archive);
    let id = uuid::Uuid::new_v4().to_string();
    let mut codec = sender::Transfer::new(
        &sender::Config::new(local_name, &id),
        &id,
        &offer,
        Some((Compressor::Gzip, len)),
    );
    let send = async {
        let mut deadline = None;
        let mut buf = [0; 16384];
        loop {
            match codec.poll() {
                Some(Action::Transmit(bytes)) => write_reply(&mut stream, &bytes).await?,
                Some(Action::SetTimer(t)) => deadline = t.map(|d| Instant::now() + d),
                Some(Action::Accepted) => {}
                Some(Action::SendUpload(head)) => {
                    write_reply(&mut stream, &head).await?;
                    let mut sent = 0;
                    while sent < len {
                        let n = file.read(&mut buf).await?;
                        if n == 0 {
                            return Err(BridgeError::Protocol("short AirDrop archive".into()));
                        }
                        write_reply(&mut stream, &buf[..n]).await?;
                        sent += n as u64;
                    }
                    codec.upload_sent();
                }
                Some(Action::Done(result)) => {
                    return match result {
                        Outcome::Declined => Ok(Reply::Declined),
                        Outcome::Delivered => Ok(Reply::Acknowledged),
                        Outcome::Failed(e) => Err(BridgeError::Protocol(e)),
                    }
                }
                None => {
                    let until = deadline.ok_or_else(|| {
                        BridgeError::Protocol("missing AirDrop reply timer".into())
                    })?;
                    match tokio::time::timeout_at(until, stream.read(&mut buf)).await {
                        Err(_) => {
                            return Err(BridgeError::Protocol("AirDrop peer timed out".into()))
                        }
                        Ok(Ok(0)) => {
                            return Err(BridgeError::Protocol("AirDrop peer disconnected".into()))
                        }
                        Ok(n) => codec.receive(&buf[..n?]),
                    }
                }
            }
        }
    };
    tokio::select! {biased; _=cancel.cancelled()=>Err(cancelled()), result=send=>result}
}
