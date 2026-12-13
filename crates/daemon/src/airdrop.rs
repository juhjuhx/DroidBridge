use super::*;
use bridge_adapters::airdrop::receive_file;
use tokio::io::{AsyncRead, AsyncWrite};

impl App {
    /// The transport supplies an authenticated connection. Never start a listener
    /// or acquire a radio in response to a discovery hint.
    pub fn accept_airdrop_stream<S>(
        &self,
        stream: S,
    ) -> Result<tokio::task::JoinHandle<Result<bridge_core::ReceivedFile, BridgeError>>, BridgeError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        self.receive_after_handshake(async move { Ok(stream) })
    }

    pub fn accept_airdrop_tls(
        &self,
        socket: tokio::net::TcpStream,
        identity: Arc<airdrop_tls::Identity>,
        trusted_peer: Vec<u8>,
    ) -> Result<tokio::task::JoinHandle<Result<bridge_core::ReceivedFile, BridgeError>>, BridgeError>
    {
        self.receive_after_handshake(async move { identity.accept(socket, trusted_peer).await })
    }

    fn receive_after_handshake<S>(
        &self,
        handshake: impl std::future::Future<Output = Result<S, BridgeError>> + Send + 'static,
    ) -> Result<tokio::task::JoinHandle<Result<bridge_core::ReceivedFile, BridgeError>>, BridgeError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let tasks = self.air_connections.lock().unwrap();
        if self.shutdown.is_cancelled() || tasks.is_closed() {
            return Err(BridgeError::NoRoute);
        }
        if tasks.len() >= self.storage.limits().max_concurrent {
            return Err(BridgeError::QuotaExceeded);
        }
        let app = self.clone();
        Ok(tasks.spawn(async move {
            let stream = tokio::select! {
                biased;
                _ = app.shutdown.cancelled() => return Err(BridgeError::NoRoute),
                stream = handshake => stream?,
            };
            let id = Uuid::new_v4();
            let session_id = id.to_string();
            let cancel = app.shutdown.child_token();
            let local = app.settings().device_name;
            let status = Arc::new(Mutex::new(TransferStatus {
                id,
                state: "receiving".into(),
                bytes: 0,
                size: 0,
                detail: String::new(),
            }));
            let mut last = Instant::now();
            let result = receive_file(
                stream,
                &local,
                &app.storage,
                &cancel,
                |sender, name, size| {
                    let (app, status, cancel, session_id) = (&app, &status, &cancel, &session_id);
                    async move {
                        let (tx, rx) = oneshot::channel();
                        let offer = PendingConsent {
                            session_id: session_id.clone(),
                            sender,
                            files: vec![name],
                            total_bytes: size,
                            expires_at: now_secs() + 15,
                            decision: "pending".into(),
                        };
                        if !app.request_consent(offer, tx) || rx.await != Ok(true) {
                            return None;
                        }
                        status.lock().unwrap().size = size;
                        app.transfers.lock().unwrap().active.insert(
                            id,
                            TransferRuntime {
                                status: status.clone(),
                                cancel: cancel.clone(),
                                protocol: Protocol::AirDrop,
                                local_send: None,
                                started_at: Some(Instant::now()),
                            },
                        );
                        app.emit(
                            "transfer_started",
                            json!({"id":id,"direction":"incoming","protocol":Protocol::AirDrop}),
                        );
                        Some(Consent::LocalUser)
                    }
                },
                |bytes| {
                    status.lock().unwrap().bytes = bytes;
                    if last.elapsed() >= Duration::from_millis(200) {
                        last = Instant::now();
                        app.emit(
                            "transfer_progress",
                            json!({"id":id,"bytes":bytes,"direction":"incoming"}),
                        );
                    }
                },
            )
            .await;
            if result.is_err() {
                app.finish_consent(&session_id, "cancelled").await;
            }
            match &result {
                Ok(file) => app.finish_transfer(id, "completed", &file.sha256),
                Err(_) if cancel.is_cancelled() => app.finish_transfer(id, "cancelled", ""),
                Err(error) => app.finish_transfer(id, "failed", &error.to_string()),
            }
            result
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_adapters::airdrop::{send_file, Reply};
    use bridge_core::{SourceKind, TransferSource};

    async fn sockets() -> (tokio::net::TcpStream, tokio::net::TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        (listener.accept().await.unwrap().0, client)
    }

    #[tokio::test]
    async fn tls_rejects_wrong_peer_before_consent_and_drains_pending_handshakes() {
        use tokio::io::AsyncReadExt;
        tokio::time::timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let app = App::new(AppConfig {
                spool_dir: dir.path().join("received"),
                share_dir: dir.path().join("share"),
                ..Default::default()
            });
            let server = Arc::new(airdrop_tls::Identity::generate().unwrap());
            let client = airdrop_tls::Identity::generate().unwrap();
            let other = airdrop_tls::Identity::generate().unwrap();
            let mut events = app.events.subscribe();
            for wrong_client in [false, true] {
                let (a, b) = sockets().await;
                let expected = if wrong_client { &other } else { &client };
                let receive = app
                    .accept_airdrop_tls(a, server.clone(), expected.certificate().to_vec())
                    .unwrap();
                let expected = if wrong_client {
                    server.as_ref()
                } else {
                    &other
                };
                let result = client.connect(b, expected.certificate()).await;
                if !wrong_client {
                    assert!(result.is_err());
                }
                assert!(receive.await.unwrap().is_err());
                assert!(matches!(
                    events.try_recv(),
                    Err(broadcast::error::TryRecvError::Empty)
                ));
                assert_eq!(app.storage.active_count(), 0);
            }
            let (a, mut idle) = sockets().await;
            let receive = app
                .accept_airdrop_tls(a, server, client.certificate().to_vec())
                .unwrap();
            tokio::task::yield_now().await;
            assert_eq!(app.air_connections.lock().unwrap().len(), 1);
            app.stop_embedded().await;
            assert!(receive.await.unwrap().is_err());
            assert_eq!(idle.read(&mut [0]).await.unwrap(), 0);
            assert!(app.air_connections.lock().unwrap().is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tls_consent_and_persistence() {
        consent_and_shutdown(true).await;
    }

    #[tokio::test]
    async fn airdrop_runtime_consent_and_shutdown() {
        consent_and_shutdown(false).await;
    }

    async fn consent_and_shutdown(tls: bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            let dir = tempfile::tempdir().unwrap();
            let app = App::new(AppConfig {
                spool_dir: dir.path().join("received"),
                share_dir: dir.path().join("share"),
                ..Default::default()
            });
            let bytes = b"AirDrop test payload";
            let path = dir.path().join("source");
            std::fs::write(&path, bytes).unwrap();
            let source = app.sources.register(TransferSource::new(
                "檔案.txt".into(),
                bytes.len() as u64,
                SourceKind::BrowserStaged,
                Some(path),
                true,
                60,
                None,
            ));
            let server = Arc::new(airdrop_tls::Identity::generate().unwrap());
            let client = airdrop_tls::Identity::generate().unwrap();
            for accept in [false, true] {
                let mut events = app.events.subscribe();
                trait Duplex: AsyncRead + AsyncWrite + Unpin {}
                impl<T: AsyncRead + AsyncWrite + Unpin> Duplex for T {}
                let (receive, b): (_, Box<dyn Duplex>) = if tls {
                    let (a, b) = sockets().await;
                    let receive = app
                        .accept_airdrop_tls(a, server.clone(), client.certificate().to_vec())
                        .unwrap();
                    (
                        receive,
                        Box::new(client.connect(b, server.certificate()).await.unwrap()),
                    )
                } else {
                    let (a, b) = tokio::io::duplex(16384);
                    (app.accept_airdrop_stream(a).unwrap(), Box::new(b))
                };
                let cancel = CancellationToken::new();
                let send = send_file(
                    b,
                    "test sender",
                    app.sources.clone(),
                    &source,
                    &app.storage,
                    &cancel,
                );
                let answer = async {
                    let event = events.recv().await.unwrap();
                    assert_eq!(event["kind"], "consent_requested");
                    let id = event["payload"]["session_id"].as_str().unwrap();
                    assert!(app.decide(id, accept));
                    Uuid::parse_str(id).unwrap()
                };
                let (reply, id, receipt) = tokio::join!(send, answer, receive);
                let receipt = receipt.unwrap();
                if accept {
                    assert_eq!(reply.unwrap(), Reply::Acknowledged);
                    let file = receipt.unwrap();
                    assert_eq!(std::fs::read(file.path).unwrap(), bytes);
                    assert_eq!(file.sha256, hex::encode(sha2::Sha256::digest(bytes)));
                    let view = app.transfer_status(id).unwrap();
                    assert_eq!(view["state"], "completed");
                    assert_eq!(view["bytes"], bytes.len());
                    assert_eq!(view["detail"], file.sha256);
                } else {
                    assert_eq!(reply.unwrap(), Reply::Declined);
                    assert!(receipt.is_err());
                    assert!(!app.storage.root().join("檔案.txt").exists());
                }
                assert_eq!(app.storage.active_count(), 0);
            }
            assert!(app.sources.release(&source));
            let (idle, peer) = tokio::io::duplex(64);
            let task = app.accept_airdrop_stream(idle).unwrap();
            app.stop_embedded().await;
            assert!(task.await.unwrap().is_err());
            assert!(app.accept_airdrop_stream(peer).is_err());
            assert!(app.air_connections.lock().unwrap().is_empty());
        })
        .await
        .unwrap();
    }
}
