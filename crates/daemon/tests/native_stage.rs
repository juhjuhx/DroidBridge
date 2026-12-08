use bridge_daemon::app::{App, AppConfig};
use std::time::Duration;

fn config(root: &std::path::Path) -> AppConfig {
    AppConfig {
        api_port: 0,
        token: "test".into(),
        share_dir: root.join("shared"),
        spool_dir: root.join("spool"),
        alias: "stage-test".into(),
        guest_ttl: Duration::from_secs(60),
        connect_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(10),
    }
}

#[tokio::test]
async fn staged_empty_file_uses_only_its_share_of_the_active_budget() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(config(dir.path()));
    app.storage.update_limits(bridge_core::StorageLimits {
        max_file_bytes: 64,
        max_active_bytes: 64,
        ..app.storage.limits()
    });
    let occupied = app.storage.reserve(63).unwrap();
    let staged = app
        .stage_file("empty.txt", Some(0), axum::body::Body::empty())
        .await
        .unwrap();
    let id = staged["id"].as_str().unwrap();
    assert_eq!(staged["size"], 0);
    let file = dir.path().join("shared/empty.txt");
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
    assert_eq!(app.storage.active_bytes(), 64);
    assert!(app.sources.release(id));
    assert_eq!(app.storage.active_bytes(), 63);
    assert!(!file.exists());
    drop(occupied);
    assert_eq!(app.storage.active_bytes(), 0);
}

#[test]
fn unknown_size_abort_zero_length_and_duplicate_names_are_safe() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("shared")).unwrap();
    std::fs::create_dir_all(dir.path().join("spool")).unwrap();
    let app = App::new(config(dir.path()));

    // Unknown-size stream: ceiling reservation, chunked append, real reader path.
    let stage = app.begin_native_stage("clip.bin", 0).unwrap();
    app.append_native_stage(&stage, b"abc").unwrap();
    app.append_native_stage(&stage, b"def").unwrap();
    let source_id = app.finish_native_stage(&stage).unwrap();
    let source = app.sources.get(&source_id).unwrap();
    assert_eq!(source.size, 6);
    assert_eq!(
        std::fs::read(source.local_path.unwrap()).unwrap(),
        b"abcdef"
    );

    // Abort releases the budget and partial bytes.
    let before = app.storage.active_bytes();
    let abort = app.begin_native_stage("abort.bin", 16).unwrap();
    app.append_native_stage(&abort, b"partial").unwrap();
    assert!(app.storage.active_bytes() > before);
    assert!(app.abort_native_stage(&abort));
    assert_eq!(app.storage.active_bytes(), before);
    assert!(!app.abort_native_stage(&abort));

    // Zero-length is a valid empty source.
    let empty = app.begin_native_stage("empty.txt", 0).unwrap();
    let empty_source = app.finish_native_stage(&empty).unwrap();
    let empty_source = app.sources.get(&empty_source).unwrap();
    assert_eq!(empty_source.size, 0);
    assert_eq!(
        std::fs::read(empty_source.local_path.unwrap())
            .unwrap()
            .len(),
        0
    );

    // Duplicate display names never overwrite each other.
    let a = app.begin_native_stage("same.txt", 3).unwrap();
    app.append_native_stage(&a, b"one").unwrap();
    let a_source = app.finish_native_stage(&a).unwrap();
    let b = app.begin_native_stage("same.txt", 3).unwrap();
    app.append_native_stage(&b, b"two").unwrap();
    let b_source = app.finish_native_stage(&b).unwrap();
    let pa = app.sources.get(&a_source).unwrap().local_path.unwrap();
    let pb = app.sources.get(&b_source).unwrap().local_path.unwrap();
    assert_ne!(pa, pb);
    assert_eq!(std::fs::read(pa).unwrap(), b"one");
    assert_eq!(std::fs::read(pb).unwrap(), b"two");
}
