//! Non-empty daemon-level transfer: real LocalSend sender/receiver, real
//! consent, real bytes and a completed TransferRuntime. No fake progress.

use bridge_adapters::localsend::{
    LocalIdentity, LocalSendReceiver, LocalSendReceiverConfig, LocalSendSender,
};
use bridge_core::Registry;
use bridge_daemon::app::{App, AppConfig};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn app_config(share: &std::path::Path, spool: &std::path::Path) -> AppConfig {
    AppConfig {
        api_port: 0,
        token: "test-token".into(),
        share_dir: share.to_path_buf(),
        spool_dir: spool.to_path_buf(),
        alias: "sender".into(),
        guest_ttl: Duration::from_secs(60),
        connect_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(20),
    }
}

#[tokio::test]
async fn saved_device_name_is_used_by_localsend_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let config = app_config(&root.path().join("shared"), &root.path().join("received"));
    let peer = LocalIdentity::generate().unwrap();
    let pem = format!("{}\n{}", peer.certificate_pem, peer.private_key_pem);
    let client = reqwest::Client::builder()
        .no_proxy()
        .identity(reqwest::Identity::from_pem(pem.as_bytes()).unwrap())
        // The test owns the loopback listener and its temporary certificate.
        .tls_danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let mut aliases = Vec::new();
    let saved_name = "DropBridge測試裝置";
    for rename in [true, false] {
        let app = bridge_daemon::start(config.clone()).await.unwrap();
        let port = app.status()["localSendPort"].as_u64().unwrap();
        let mut settings = app.settings();
        if rename {
            settings.device_name = saved_name.into();
            app.update_settings(settings).unwrap();
        } else {
            assert_eq!(settings.device_name, saved_name);
        }
        let response = client
            .get(format!("https://127.0.0.1:{port}/api/localsend/v2/info"))
            .send()
            .await;
        app.stop_embedded().await;
        let body = response.unwrap().error_for_status().unwrap().text().await.unwrap();
        let info: serde_json::Value = serde_json::from_str(&body).unwrap();
        aliases.push(info["alias"].as_str().unwrap().to_owned());
    }
    assert_eq!(aliases, [config.alias.as_str(), saved_name]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_sends_real_file_to_receiver_and_reports_completion() {
    check_daemon_transfer(None).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires an explicit macOS loopback IPv6 scope ID"]
async fn daemon_sends_and_honors_rejection_over_discovered_ipv6_route() {
    let scope: u32 = std::env::var("DROPBRIDGE_QA_LO0_SCOPE")
        .expect("set DROPBRIDGE_QA_LO0_SCOPE to the loopback interface index")
        .parse()
        .unwrap();
    assert_ne!(scope, 0);
    check_daemon_transfer(Some(scope)).await;
}

async fn check_daemon_transfer(scope: Option<u32>) {
    let root = tempfile::tempdir().unwrap();
    let share = root.path().join("shared");
    let sender_spool = root.path().join("sender-spool");
    let receiver_spool = root.path().join("receiver-spool");
    for dir in [&share, &sender_spool, &receiver_spool] {
        std::fs::create_dir_all(dir).unwrap();
    }

    let payload = b"dropbridge daemon e2e payload".repeat(2048);
    std::fs::write(share.join("payload.bin"), &payload).unwrap();

    let sender = App::new(app_config(&share, &sender_spool));
    let (consent_tx, mut consent_rx) = mpsc::channel(4);
    let receiver_identity = LocalIdentity::generate().unwrap();
    let receiver_fingerprint = receiver_identity.fingerprint.clone();
    let mut remote = LocalSendReceiver::start(LocalSendReceiverConfig {
        bind_port: 0,
        alias: "receiver".into(),
        spool_root: receiver_spool.clone(),
        registry: Arc::new(Registry::new()),
        consent_tx,
        epoch: 1,
        identity: Some(receiver_identity.clone()),
        storage: None,
    })
    .await
    .unwrap();
    let receiver_port = remote.port();

    // Receiver-side consent: explicit accept in this isolated test.
    tokio::spawn(async move {
        let mut first = true;
        while let Some(request) = consent_rx.recv().await {
            let _ = request.decision.send(first);
            first = false;
        }
    });

    *sender.sender.lock().unwrap() = Some(LocalSendSender::new(
        LocalIdentity::generate().unwrap(),
        "sender".into(),
        receiver_port,
    ));

    let key = if let Some(scope) = scope {
        let address = format!("fe80::1%{scope}");
        let (tx, _rx) = mpsc::channel(1);
        let mut discovery_listener = sender
            .start_inbound_receiver(LocalSendReceiverConfig {
                bind_port: 0,
                alias: "discovery-listener".into(),
                spool_root: sender_spool.clone(),
                registry: sender.registry.clone(),
                consent_tx: tx,
                epoch: 1,
                identity: None,
                storage: None,
            })
            .await
            .unwrap();
        let discovery_endpoint = discovery_listener.endpoint();
        LocalSendSender::new(receiver_identity, "receiver".into(), receiver_port)
            .probe(
                &address,
                discovery_endpoint.port,
                "receiver",
                Some(discovery_endpoint.service_instance),
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(peer) = sender.registry.peers().into_iter().find(|p| p.capability.is_ready()) {
                    return peer;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        discovery_listener.stop().await;
        let peer = result.expect("the actual TLS registration must populate the peer registry");
        assert!(peer.capability.is_ready());
        assert_eq!(
            peer.observation.source,
            bridge_core::DiscoverySource::Multicast
        );
        assert_eq!(peer.observation.key.address, address);
        assert_eq!(peer.observation.key.interface_id, format!("if{scope}"));
        peer.observation.key
    } else {
        sender
            .register_manual_peer(
                bridge_core::Protocol::LocalSend,
                "127.0.0.1".into(),
                receiver_port,
                None,
            )
            .await
            .unwrap()
    };
    assert_eq!(key.service_instance, receiver_fingerprint);
    assert_eq!(key.port, receiver_port);
    let prepared = sender.prepare_send("payload.bin", &key, None).unwrap();
    let id = uuid::Uuid::parse_str(prepared["id"].as_str().unwrap()).unwrap();
    assert_eq!(prepared["status"], "local_authorized");

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut last = String::new();
    while Instant::now() < deadline {
        if let Some(status) = sender.transfer_status(id) {
            last = status["state"].as_str().unwrap_or("").to_string();
            if matches!(last.as_str(), "completed" | "failed" | "cancelled") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        last,
        "completed",
        "real transfer must finish: {:?}",
        sender.transfer_status(id)
    );
    assert!(
        !sender.sessions.can_send(id),
        "completed jobs must release send authorization"
    );
    assert_eq!(
        sender.sessions.snapshot(id).unwrap().status,
        bridge_core::PeerState::Completed
    );
    assert!(!sender.cancel_transfer(id));
    assert_eq!(sender.transfer_status(id).unwrap()["state"], "completed");
    let received = receiver_spool.join("payload.bin");
    assert_eq!(
        std::fs::read(&received).unwrap(),
        payload,
        "byte-exact delivery"
    );

    let all = sender.all_transfer_status();
    assert!(
        !all["transfers"].as_array().unwrap().is_empty(),
        "non-empty queue"
    );
    let rejected = sender.prepare_send("payload.bin", &key, None).unwrap();
    let rejected_id = uuid::Uuid::parse_str(rejected["id"].as_str().unwrap()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if sender
                .sessions
                .snapshot(rejected_id)
                .unwrap()
                .status
                .is_terminal()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        sender.transfer_status(rejected_id).unwrap()["state"],
        "rejected"
    );
    assert!(!sender.sessions.can_send(rejected_id));
    assert_eq!(
        sender.sessions.snapshot(id).unwrap().status,
        bridge_core::PeerState::Completed
    );
    remote.stop().await;
}

/// One real TLS receiver and a separate HTTP client for the lifetime of each batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_batch_and_sender_withdrawal() {
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let spool = root.path().join("received");
    let app = App::new(app_config(&root.path().join("shared"), &spool));
    let (tx, rx) = mpsc::channel(4);
    app.spawn_consent_listener(rx);
    let mut events = app.events.subscribe();
    let identity = LocalIdentity::generate().unwrap();
    let mut remote = app
        .start_inbound_receiver(LocalSendReceiverConfig {
            bind_port: 0,
            alias: "receiver".into(),
            spool_root: spool.clone(),
            registry: app.registry.clone(),
            consent_tx: tx,
            epoch: 1,
            identity: Some(identity.clone()),
            storage: Some(app.storage.clone()),
        })
        .await
        .unwrap();
    let sender = LocalIdentity::generate().unwrap();
    let pem = format!("{}\n{}", sender.certificate_pem, sender.private_key_pem);
    let client = reqwest::Client::builder()
        .identity(reqwest::Identity::from_pem(pem.as_bytes()).unwrap())
        .no_proxy()
        .http1_only()
        .tls_certs_only([
            reqwest::Certificate::from_pem(identity.certificate_pem.as_bytes()).unwrap(),
        ])
        .tls_danger_accept_invalid_hostnames(true)
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let url = format!("https://127.0.0.1:{}/api/localsend/v2", remote.port());
    let a = b"first file";
    let b = b"second file";
    for mode in [
        "withdraw", "serial", "parallel", "retry", "partial", "cancel",
    ] {
        let dto = |id: &str, bytes: &[u8]| {
            json!({"id":id,"fileName":format!("{mode}-{id}"),
            "fileType":"application/octet-stream","size":bytes.len(),"sha256":hex::encode(Sha256::digest(bytes))})
        };
        let body = json!({"info":{"alias":"sender","version":"2.1","fingerprint":sender.fingerprint,"port":53317,"protocol":"https"},
            "files":{"a":dto("a",a),"b":dto("b",b)}});
        let prepare = client
            .post(format!("{url}/prepare-upload"))
            .body(body.to_string());
        let pending = tokio::spawn(async move { prepare.send().await.unwrap() });
        let offer = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let event = events.recv().await.unwrap();
                if event["kind"] == "consent_requested" {
                    break event["payload"].clone();
                }
            }
        })
        .await
        .expect("receiver consent deadline");
        let id = offer["session_id"].as_str().unwrap();
        assert_eq!(offer["files"].as_array().unwrap().len(), 2);
        if mode == "withdraw" {
            pending.abort();
            assert!(pending.await.unwrap_err().is_cancelled());
            let event = tokio::time::timeout(Duration::from_secs(4), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event["kind"], "consent_decided");
            assert_eq!(event["payload"]["decision"], "cancelled");
            assert!(app.consents()["pending"].as_array().unwrap().is_empty());
            continue;
        }
        assert!(app.decide(id, true));
        let response = pending.await.unwrap().error_for_status().unwrap();
        let grant: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(grant["sessionId"], id);
        let token = |file: &str| grant["files"][file].as_str().unwrap();
        assert_ne!(token("a"), token("b"));
        let upload = |file: &str, key: &str, bytes: &[u8]| {
            client
                .post(format!(
                    "{url}/upload?sessionId={id}&fileId={file}&token={key}"
                ))
                .body(bytes.to_vec())
                .send()
        };
        if mode == "cancel" {
            assert_eq!(upload("b", token("b"), b).await.unwrap().status(), 200);
            use futures::StreamExt;
            let body = futures::stream::once(async { Ok::<_, std::io::Error>(b"f".to_vec()) })
                .chain(futures::stream::pending());
            let request = client
                .post(format!(
                    "{url}/upload?sessionId={id}&fileId=a&token={}",
                    token("a")
                ))
                .body(reqwest::Body::wrap_stream(body));
            let worker = tokio::spawn(request.send());
            tokio::time::timeout(Duration::from_secs(2), async {
                while app.storage.active_bytes() == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("body reader acquired storage");
            // A different TLS client on the same loopback address knows the ID.
            let other = LocalIdentity::generate().unwrap();
            let pem = format!("{}\n{}", other.certificate_pem, other.private_key_pem);
            let stranger = reqwest::Client::builder()
                .identity(reqwest::Identity::from_pem(pem.as_bytes()).unwrap())
                .no_proxy()
                .tls_certs_only([reqwest::Certificate::from_pem(identity.certificate_pem.as_bytes()).unwrap()])
                .tls_danger_accept_invalid_hostnames(true)
                .timeout(Duration::from_secs(2)).build().unwrap();
            stranger.post(format!("{url}/cancel?sessionId={id}")).send().await.unwrap();
            client.post(format!("{url}/cancel?sessionId=wrong")).send().await.unwrap();
            assert_eq!(app.transfer_status(uuid::Uuid::parse_str(id).unwrap()).unwrap()["canCancel"], true);
            assert!(app.storage.active_bytes() > 0);
            assert!(client
                .post(format!("{url}/cancel?sessionId={id}"))
                .send()
                .await
                .unwrap()
                .status()
                .is_success());
            assert_eq!(upload("b", token("b"), b).await.unwrap().status(), 403);
            let drained = tokio::time::timeout(Duration::from_secs(2), async {
                while app.storage.active_bytes() != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            worker.abort();
            let _ = worker.await;
            drained.expect("cancel must stop the claimed body reader");
            assert!(!spool.join("cancel-a").exists());
        } else if mode == "partial" {
            for _ in 0..3 {
                assert_eq!(
                    upload("a", token("a"), b"wrong file")
                        .await
                        .unwrap()
                        .status(),
                    422
                );
            }
            assert_eq!(upload("a", token("a"), a).await.unwrap().status(), 403);
            assert_eq!(upload("b", token("b"), b).await.unwrap().status(), 200);
            assert_eq!(std::fs::read(spool.join("partial-b")).unwrap(), b);
            assert!(!spool.join("partial-a").exists());
        } else {
            if mode == "retry" {
                assert_eq!(
                    upload("a", token("a"), b"wrong file")
                        .await
                        .unwrap()
                        .status(),
                    422
                );
                assert!(!spool.join("retry-a").exists());
                let row = app
                    .transfer_status(uuid::Uuid::parse_str(id).unwrap())
                    .unwrap();
                assert_eq!(row["state"], "receiving");
                assert_eq!(row["files"]["a"]["state"], "retryable_failure");
            }
            if mode == "parallel" {
                let (first, second) =
                    tokio::join!(upload("a", token("a"), a), upload("b", token("b"), b));
                assert_eq!(first.unwrap().status(), 200);
                assert_eq!(second.unwrap().status(), 200);
            } else {
                assert_eq!(upload("a", token("a"), a).await.unwrap().status(), 200);
                assert_eq!(upload("a", token("a"), a).await.unwrap().status(), 403);
                assert_eq!(upload("b", token("b"), b).await.unwrap().status(), 200);
            }
            for (file, bytes) in [("a", &a[..]), ("b", &b[..])] {
                let received = std::fs::read(spool.join(format!("{mode}-{file}"))).unwrap();
                assert_eq!(received, bytes);
                assert_eq!(Sha256::digest(&received), Sha256::digest(bytes));
            }
        }
        let terminal = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = events.recv().await.unwrap();
                if event["kind"] == "transfer_finished" && event["payload"]["id"] == id {
                    break event["payload"].clone();
                }
            }
        })
        .await
        .unwrap();
        let expected = match mode {
            "cancel" => "cancelled",
            "partial" => "partial",
            _ => "completed",
        };
        assert_eq!(terminal["state"], expected);
        use tower::ServiceExt;
        let response = bridge_daemon::api::router(app.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/transfers")
                    .header("Host", "127.0.0.1")
                    .header("X-DropBridge-Token", "test-token")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let payload: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        let row = payload["transfers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        assert_eq!(row["state"], expected);
        assert_eq!(row["files"]["b"]["state"], "completed");
        assert_eq!(
            row["files"]["a"]["state"],
            match mode {
                "partial" => "failed",
                "cancel" => "cancelled",
                _ => "completed",
            }
        );
        assert_eq!(app.storage.active_bytes(), 0);
        assert!(app.sources.all().is_empty());
        assert!(!spool
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|s| s == "part")));
    }
    remote.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_offer_per_batch_and_shutdown_drains_pending_consent() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let temp = tempfile::tempdir().unwrap();
        let share = temp.path().join("share");
        let spool = temp.path().join("received");
        std::fs::create_dir_all(&share).unwrap();
        std::fs::create_dir_all(&spool).unwrap();
        std::fs::write(share.join("空.txt"), []).unwrap();
        std::fs::write(share.join("原檔.bin"), b"abc").unwrap();
        let mut config = app_config(&share, &temp.path().join("sender"));
        config.idle_timeout = Duration::from_secs(4);
        let app = App::new(config);
        let (consent_tx, mut requests) = mpsc::channel(4);
        let mut remote = LocalSendReceiver::start(LocalSendReceiverConfig {
            bind_port: 0, alias: "receiver".into(), spool_root: spool.clone(),
            registry: Arc::new(Registry::new()), consent_tx, epoch: 1,
            identity: None, storage: None,
        }).await.unwrap();
        *app.sender.lock().unwrap() = Some(LocalSendSender::new(
            LocalIdentity::generate().unwrap(), "sender".into(), remote.port(),
        ));
        let key = app.register_manual_peer(bridge_core::Protocol::LocalSend,
            "127.0.0.1".into(), remote.port(), None).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/send/batch", listener.local_addr().unwrap());
        let server = tokio::spawn(app.clone().serve_with_listener(listener));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for state in ["rejected", "completed", "failed", "cancelled"] {
            let body = serde_json::json!({"endpoint":key,"items":[{"file":"空.txt"},{"file":"原檔.bin"}]});
            let reply = client.post(&url).header("x-dropbridge-token","test-token")
                .header("content-type","application/json").body(body.to_string())
                .send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
            let view: serde_json::Value = serde_json::from_str(&reply).unwrap();
            let jobs = view["jobs"].as_array().unwrap();
            assert_eq!(jobs.len(), 2);
            let request = requests.recv().await.unwrap();
            assert_eq!(request.files.len(), 2);
            assert_eq!(request.total_bytes, 3);
            if state == "rejected" {
                // A second independent request must not displace the pending offer.
                let other = app.prepare_send("原檔.bin", &key, None).unwrap();
                let id = uuid::Uuid::parse_str(other["id"].as_str().unwrap()).unwrap();
                while !app.sessions.snapshot(id).unwrap().status.is_terminal() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let busy = app.transfer_status(id).unwrap();
                assert_eq!(busy["state"], "failed");
                assert!(busy["detail"].as_str().unwrap().contains("409"), "{busy}");
            }
            if state == "completed" {
                // A new offer must not use the withdrawn route. This existing
                // TLS session, however, still owns both file grants.
                app.registry.remove(&key);
                assert!(app.prepare_send("空.txt", &key, None).is_err());
            }
            if state == "cancelled" {
                app.stop_embedded().await;
            } else if state != "failed" {
                request.decision.send(state == "completed").unwrap();
            }
            for job in jobs {
                let id = uuid::Uuid::parse_str(job["id"].as_str().unwrap()).unwrap();
                loop {
                    let status = app.transfer_status(id).unwrap();
                    if !matches!(status["state"].as_str(), Some("sending" | "local_authorized")) {
                        assert_eq!(status["state"], state, "{status}");
                        if state == "failed" {
                            assert!(status["detail"].as_str().unwrap().contains("idle timeout"), "{status}");
                        }
                        break;
                    }
                    assert_ne!(state, "cancelled", "shutdown returned with active job");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            assert!(requests.try_recv().is_err());
            if state == "completed" {
                let renewed = app.register_manual_peer(bridge_core::Protocol::LocalSend,
                    "127.0.0.1".into(), remote.port(), Some(key.service_instance.clone())).await.unwrap();
                assert_eq!(key, renewed);
            }
            if state == "rejected" {
                assert_eq!(spool.read_dir().unwrap().count(), 0);
            } else {
                assert_eq!(std::fs::read(spool.join("原檔.bin")).unwrap(), b"abc");
                assert_eq!(spool.join("空.txt").metadata().unwrap().len(), 0);
            }
        }
        server.await.unwrap().unwrap();
        remote.stop().await;
    }).await.expect("batch consent or shutdown stalled");
}

#[tokio::test]
async fn same_length_mutation_after_offer_never_completes() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let root = tempfile::tempdir().unwrap();
        let share = root.path().join("share");
        let spool = root.path().join("receiver");
        std::fs::create_dir(&share).unwrap();
        let path = share.join("原檔");
        std::fs::write(&path, b"before").unwrap();
        let app = App::new(app_config(&share, &root.path().join("sender")));
        let (consent_tx, mut requests) = mpsc::channel(1);
        let mut remote = LocalSendReceiver::start(LocalSendReceiverConfig {
            bind_port: 0, alias: "receiver".into(), spool_root: spool.clone(),
            registry: Arc::new(Registry::new()), consent_tx, epoch: 1,
            identity: None, storage: Some(app.storage.clone()),
        }).await.unwrap();
        *app.sender.lock().unwrap() = Some(LocalSendSender::new(
            LocalIdentity::generate().unwrap(), "sender".into(), 0,
        ));
        let key = app.register_manual_peer(bridge_core::Protocol::LocalSend,
            "127.0.0.1".into(), remote.port(), None).await.unwrap();
        let job = app.prepare_send("原檔", &key, None).unwrap();
        let id = uuid::Uuid::parse_str(job["id"].as_str().unwrap()).unwrap();
        let request = requests.recv().await.unwrap();
        std::fs::write(&path, b"change").unwrap();
        request.decision.send(true).unwrap();
        while !app.sessions.snapshot(id).unwrap().status.is_terminal() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        app.stop_embedded().await;
        remote.stop().await;
        let result = app.transfer_status(id).unwrap();
        assert_eq!(result["state"], "failed", "{result}");
        assert!(result["detail"].as_str().unwrap().contains("source changed"), "{result}");
        assert_eq!(app.storage.active_bytes(), 0);
        assert_eq!(spool.read_dir().unwrap().count(), 0);
        assert_eq!(std::fs::read(path).unwrap(), b"change");
    }).await.expect("source mutation cleanup stalled");
}
