//! Real protocol-level loopback: our sender against our receiver, both using
//! the pinned LocalSend v2.2 Rust core with TLS client certificates.
//! This is self-interop evidence, not official-app interop.

use bridge_adapters::localsend::{
    ConsentRequest, LocalIdentity, LocalSendReceiver, LocalSendReceiverConfig, LocalSendSender,
};
use bridge_core::Registry;
use std::sync::Arc;
use tokio::sync::mpsc;

#[tokio::test]
async fn tls_transfer_succeeds_with_explicit_consent() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("received");
    let (consent_tx, mut consent_rx) = mpsc::channel::<ConsentRequest>(4);
    let mut receiver = LocalSendReceiver::start(LocalSendReceiverConfig {
        bind_port: 0,
        alias: "receiver".into(),
        spool_root: spool.clone(),
        registry: Arc::new(Registry::new()),
        consent_tx,
        epoch: 1,
        storage: None,
        identity: None,
    })
    .await
    .unwrap();

    // Test harness acts as the user: consent is explicit, never implicit.
    let consent_task = tokio::spawn(async move {
        if let Some(request) = consent_rx.recv().await {
            assert_eq!(request.files.len(), 1);
            let _ = request.decision.send(true);
        }
    });

    let source = dir.path().join("payload.bin");
    let payload: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
    std::fs::write(&source, &payload).unwrap();

    let sender = LocalSendSender::new(LocalIdentity::generate().unwrap(), "sender".into(), 0);
    let mut endpoint = receiver.endpoint();
    endpoint.address = "127.0.0.1".into();
    let receipt = sender.send(&endpoint, &source).await.unwrap();
    assert!(receipt.protocol_ack, "receipt: {}", receipt.detail);
    consent_task.await.unwrap();

    let mut received = None;
    for _ in 0..100 {
        if let Ok(entries) = std::fs::read_dir(&spool) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && !path.to_string_lossy().ends_with(".part") {
                    received = Some(path);
                    break;
                }
            }
        }
        if received.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let path = received.expect("receiver must store the file");
    assert_eq!(std::fs::read(&path).unwrap(), payload);
    assert!(receipt.detail.contains("not receiver hash"));
    receiver.stop().await;
}
