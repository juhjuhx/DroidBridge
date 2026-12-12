//! One file per accepted session. The caller supplies the authenticated stream,
//! local consent and shutdown token. No listener or radio is created here.
#[path = "airdrop_send.rs"]
mod outbound;
use bridge_core::{BridgeError, Consent, ReceivedFile, Spool, StorageGovernor};
pub use outbound::{send_file, Reply};
use owly_airdrop::proto::{
    messages::Offer,
    receiver::{Config, Connection, Event},
};
use sha2::{Digest, Sha256};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

pub async fn receive_file<S, F, A>(
    mut stream: S,
    local_name: &str,
    storage: &StorageGovernor,
    cancel: &CancellationToken,
    consent: F,
    mut progress: impl FnMut(u64),
) -> Result<ReceivedFile, BridgeError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnOnce(String, String, u64) -> A,
    A: Future<Output = Option<Consent>>,
{
    let mut config = Config::new(local_name);
    config.limits.extract.max_entries = 1;
    config.limits.extract.max_total = storage.limits().max_file_bytes;
    let ask_timeout = config.ask_timeout;
    let mut codec = Connection::new(Arc::new(config));
    let spool = Spool::new(storage.root());
    let mut prompt = Some(consent);
    let mut accepted = None;
    let mut staged = None;
    let mut total = 0u64;
    let mut digest = Sha256::new();
    let mut ended = false;
    let mut buf = [0; 8192];
    let invalid = || BridgeError::Protocol("unexpected AirDrop upload sequence".into());
    let cancelled = || BridgeError::Protocol("AirDrop receive cancelled".into());
    let receive = async {
        loop {
            let Some(event) = codec.poll() else {
                let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut buf))
                    .await
                    .map_err(|_| BridgeError::Protocol("AirDrop read timeout".into()))??;
                if n == 0 {
                    return Err(BridgeError::Protocol("AirDrop peer disconnected".into()));
                }
                codec.receive(&buf[..n]);
                continue;
            };
            match event {
                Event::Transmit(bytes) => write_reply(&mut stream, &bytes).await?,
                Event::Discovered(_) | Event::SetTimer(_) => {}
                Event::Ask(ask) => {
                    let Offer::Files(files) = ask.offer else {
                        return Err(invalid());
                    };
                    let [file] = files.as_slice() else {
                        return Err(invalid());
                    };
                    if file.is_directory || file.bom_path != format!("./{}", file.name) {
                        return Err(BridgeError::InvalidFilename);
                    }
                    spool.safe_target(&file.name)?;
                    let size = file.size.ok_or_else(invalid)?;
                    let decide = prompt.take().ok_or_else(invalid)?;
                    let decision = tokio::time::timeout(
                        ask_timeout,
                        decide(ask.sender_computer_name, file.name.clone(), size),
                    )
                    .await;
                    if !matches!(decision, Ok(Some(Consent::LocalUser))) {
                        codec.decline();
                        flush(&mut codec, &mut stream).await?;
                        return Err(BridgeError::ConsentRequired);
                    }
                    // Empty files still occupy a concurrency slot.
                    let reservation = storage.reserve(size.max(1))?;
                    accepted = Some((file.name.clone(), size, reservation));
                    codec.accept();
                }
                Event::UploadStarted if accepted.is_some() => {}
                Event::CreateFile(path) if staged.is_none() => {
                    let (name, _, _) = accepted.as_ref().ok_or_else(invalid)?;
                    if path.to_string() != *name {
                        return Err(BridgeError::InvalidFilename);
                    }
                    let (file, part) = tempfile::Builder::new()
                        .prefix(".dropbridge-")
                        .suffix(".part")
                        .tempfile_in(storage.root())?
                        .into_parts();
                    staged = Some((tokio::fs::File::from_std(file), part));
                }
                Event::Data(bytes) if !ended => {
                    let (_, size, _) = accepted.as_ref().ok_or_else(invalid)?;
                    if bytes.len() as u64 > *size - total {
                        return Err(BridgeError::QuotaExceeded);
                    }
                    staged
                        .as_mut()
                        .ok_or_else(invalid)?
                        .0
                        .write_all(&bytes)
                        .await?;
                    total += bytes.len() as u64;
                    digest.update(bytes);
                    progress(total);
                }
                Event::EndFile if staged.is_some() && !ended => ended = true,
                Event::UploadComplete if ended => {
                    let (name, size, _reservation) = accepted.take().ok_or_else(invalid)?;
                    if total != size {
                        return Err(invalid());
                    }
                    let (mut file, part) = staged.take().ok_or_else(invalid)?;
                    file.flush().await?;
                    file.sync_all().await?;
                    drop(file);
                    if cancel.is_cancelled() {
                        return Err(cancelled());
                    }
                    let path = spool.publish(&part, &name)?;
                    return Ok(ReceivedFile {
                        path,
                        size,
                        sha256: hex::encode(digest.finalize()),
                    });
                }
                Event::UploadFailed(reason) => return Err(BridgeError::Protocol(reason)),
                _ => return Err(invalid()),
            }
        }
    };
    let receipt = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(cancelled()),
        result = receive => result?,
    };
    // Publication is the commit point. A lost reply cannot undo local receipt.
    codec.finish_upload(Ok(()));
    if let Err(error) = flush(&mut codec, &mut stream).await {
        tracing::warn!(%error, "AirDrop file committed but receipt transmission failed");
    }
    Ok(receipt)
}

async fn write_reply<S: AsyncWrite + Unpin>(
    stream: &mut S,
    bytes: &[u8],
) -> Result<(), BridgeError> {
    tokio::time::timeout(Duration::from_secs(5), async {
        stream.write_all(bytes).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| BridgeError::Protocol("AirDrop response timeout".into()))??;
    Ok(())
}

async fn flush<S: AsyncWrite + Unpin>(
    codec: &mut Connection,
    stream: &mut S,
) -> Result<(), BridgeError> {
    while let Some(event) = codec.poll() {
        if let Event::Transmit(bytes) = event {
            write_reply(stream, &bytes).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::StorageLimits;
    use owly_airdrop::proto::{
        archive::{
            compress::{Compressor, Encoder},
            cpio::{self, Entry},
        },
        messages::AskFile,
        sender,
    };
    const ID: &str = "00000000-0000-4000-8000-000000000001";
    const NAME: &str = "實測 擷取.bin";

    async fn exchange(
        data: &[u8],
        name: &str,
        declared: u64,
        allow: bool,
        cancel: bool,
    ) -> Result<ReceivedFile, BridgeError> {
        let dest = tempfile::tempdir().unwrap();
        let original = dest.path().join(NAME);
        std::fs::write(&original, b"preserve").unwrap();
        let storage = StorageGovernor::new(
            dest.path().into(),
            StorageLimits {
                max_file_bytes: 128,
                min_free_bytes: 0,
                ..Default::default()
            },
        );
        let token = CancellationToken::new();
        let (server, mut peer) = tokio::io::duplex(16384);
        let receiver = receive_file(
            server,
            "receiver",
            &storage,
            &token,
            |_, file, size| async move {
                assert_eq!(file, NAME);
                assert_eq!(size, declared);
                allow.then_some(Consent::LocalUser)
            },
            |_| {},
        );
        let sender = async {
            let offer = Offer::Files(vec![AskFile {
                name: NAME.into(),
                file_type: "public.data".into(),
                size: Some(declared),
                bom_path: format!("./{NAME}"),
                is_directory: false,
            }]);
            peer.write_all(&sender::ask_request(
                &sender::Config::new("sender", "test"),
                ID,
                &offer,
            ))
            .await
            .unwrap();
            let mut buf = [0; 4096];
            let n = peer.read(&mut buf).await.unwrap();
            if !allow || declared > 128 {
                assert!(!buf[..n].starts_with(b"HTTP/1.1 200 "));
                return false;
            }
            assert!(buf[..n].starts_with(b"HTTP/1.1 200 "));
            assert_eq!(storage.active_count(), 1);
            if cancel {
                token.cancel();
                return false;
            }
            let entry = Entry {
                name: format!("./{name}"),
                mode: 0o100644,
                size: data.len() as u64,
                nlink: 1,
                ino: 1,
                uid: 0,
                gid: 0,
                mtime: 0,
            };
            let mut encoder = Encoder::new(Compressor::Gzip, Default::default());
            let mut body = encoder.write(&cpio::odc_header(&entry));
            body.extend(encoder.write(data));
            body.extend(encoder.write(&cpio::odc_trailer()));
            body.extend(encoder.finish());
            peer.write_all(&sender::upload_head(
                ID,
                Compressor::Gzip,
                body.len() as u64,
            ))
            .await
            .unwrap();
            peer.write_all(&body).await.unwrap();
            let mut reply = Vec::new();
            peer.read_to_end(&mut reply).await.unwrap();
            reply.starts_with(b"HTTP/1.1 200 ")
        };
        let (result, ack) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(receiver, sender)
        })
        .await
        .unwrap();
        assert_eq!(ack, result.is_ok());
        assert_eq!(storage.active_count(), 0);
        assert_eq!(std::fs::read(original).unwrap(), b"preserve");
        assert_eq!(
            std::fs::read_dir(dest.path()).unwrap().count(),
            1 + usize::from(result.is_ok())
        );
        if let Ok(receipt) = &result {
            assert_eq!(std::fs::read(&receipt.path).unwrap(), data);
            assert_eq!(receipt.sha256, hex::encode(Sha256::digest(data)));
        }
        result
    }

    #[tokio::test]
    async fn persists_before_ack_and_preserves_collisions() {
        for data in [b"".as_slice(), b"dropbridge"] {
            exchange(data, NAME, data.len() as u64, true, false)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn rejection_quota_cancellation_and_invalid_archives_leave_no_files() {
        assert!(matches!(
            exchange(b"a", NAME, 1, false, false).await,
            Err(BridgeError::ConsentRequired)
        ));
        assert!(matches!(
            exchange(b"a", NAME, 129, true, false).await,
            Err(BridgeError::QuotaExceeded)
        ));
        assert!(exchange(b"a", NAME, 1, true, true).await.is_err());
        assert!(exchange(b"a", NAME, 2, true, false).await.is_err());
        assert!(exchange(b"a", "../other", 1, true, false).await.is_err());
    }
}
