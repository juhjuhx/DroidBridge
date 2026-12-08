use super::*;
use serde_json::{json, Value};
use std::future::pending;
use std::sync::Arc;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    sync::Notify,
};
use zbus::{
    connection::Builder,
    message::{Flags, Header},
};

fn capabilities() -> Value {
    json!({
        "station": "wlan0", "driver": "mt7925e", "device": "14c3:7925",
        "status": "tested", "mode": "shared", "channel": 44, "hardware": true,
        "card": {
            "phy": "phy0", "ibss": true, "ap": true, "active_monitor": true,
            "monitor_beside_station": true, "ibss_beside_station": true,
            "self_managed_reg": false, "regdom": "TW", "channels": [
                {"channel": 44, "freq": 5220, "transmit": true}
            ],
        },
        "missing": [], "issues": []
    })
}

#[test]
fn strict_fields_and_distinct_modes_match_pinned_owly() {
    let mut caps = capabilities();
    caps["future_field"] = json!(true);
    let report = decode(&caps.to_string()).unwrap();
    assert_eq!(report.assessment, HardwareAssessment::Compatible);
    assert_eq!(report.mode, Some(Mode::Shared));
    assert!(report.to_string().contains("runtime=unverified"));
    caps["mode"] = json!("exclusive");
    assert_eq!(
        decode(&caps.to_string()).unwrap().mode,
        Some(Mode::Exclusive)
    );
    caps["mode"] = json!("active-monitor");
    assert!(decode(&caps.to_string())
        .unwrap()
        .to_string()
        .contains("(exclusive)"));
    caps["mode"] = json!("future-mode");
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Incomplete
    );
    caps["mode"] = json!("shared");
    caps["card"]["monitor_beside_station"] = json!(false);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Blocked
    );
    caps["status"] = json!("untested");
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Untested
    );
    caps["status"] = json!("broken");
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Broken
    );
    caps["hardware"] = json!(false);
    caps["missing"] = json!([{"id":"hardware", "say":"The radio is not available."}]);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Unavailable
    );
    caps["missing"] = json!([{"id":"backend", "say":"Missing backend."}]);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Blocked
    );
    caps["missing"] = json!([{"id":"future", "say":"Unknown result."}]);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Incomplete
    );
    caps.as_object_mut().unwrap().remove("hardware");
    assert_eq!(decode(&caps.to_string()), Err(ProbeError::InvalidPayload));
    assert_eq!(
        decode("{\"hardware\":true}"),
        Err(ProbeError::InvalidPayload)
    );
    assert_eq!(decode("not JSON"), Err(ProbeError::InvalidPayload));
}

#[test]
fn concurrent_requires_explicit_group_owner_capability() {
    let mut caps = capabilities();
    caps["mode"] = json!("concurrent");
    caps["card"]["go_beside_station"] = json!(true);
    // Concurrent is not the same as a monitor sharing the station channel.
    caps["card"]["monitor_beside_station"] = json!(false);
    let report = decode(&caps.to_string()).unwrap();
    assert_eq!(report.mode, Some(Mode::Concurrent));
    assert_eq!(report.assessment, HardwareAssessment::Compatible);
    assert!(report.to_string().contains("runtime=unverified"));
    caps["card"]["go_beside_station"] = json!(false);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Blocked
    );
    caps["card"].as_object_mut().unwrap().remove("go_beside_station");
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Incomplete
    );
    caps["card"]["go_beside_station"] = json!(null);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Incomplete
    );
    caps["card"]["go_beside_station"] = json!(true);
    caps["channel"] = json!(36);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Incomplete
    );
    caps["channel"] = json!(44);
    caps["missing"] = json!([{"id":"radio", "say":"Unavailable."}]);
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Blocked
    );
    caps["missing"] = json!([]);
    caps["status"] = json!("untested");
    assert_eq!(
        decode(&caps.to_string()).unwrap().assessment,
        HardwareAssessment::Untested
    );
}

struct TestBus {
    _process: Child,
    directory: tempfile::TempDir,
    address: String,
}

impl TestBus {
    async fn start(activatable: bool) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("db-owly-")
            .tempdir()
            .unwrap();
        let service_dir = directory.path().join("services");
        std::fs::create_dir(&service_dir).unwrap();
        let marker = directory.path().join("activated");
        let script = directory.path().join("activation.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\nprintf activated > '{}'\n", marker.display()),
        )
        .unwrap();
        if activatable {
            std::fs::write(
                service_dir.join(format!("{SERVICE}.service")),
                format!(
                    "[D-BUS Service]\nName={SERVICE}\nExec=/bin/sh {}\n",
                    script.display()
                ),
            )
            .unwrap();
        }
        let config = directory.path().join("dbus.conf");
        std::fs::write(&config, format!(
            "<busconfig><type>session</type><listen>unix:tmpdir={0}</listen><auth>EXTERNAL</auth><servicedir>{0}/services</servicedir><policy context=\"default\"><allow send_destination=\"*\"/><allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>",
            directory.path().display()
        )).unwrap();
        let binary = std::env::var_os("DROPBRIDGE_TEST_DBUS_DAEMON")
            .expect("use a real dbus-daemon via DROPBRIDGE_TEST_DBUS_DAEMON");
        let mut command = Command::new(binary);
        if let Some(lib) = std::env::var_os("DROPBRIDGE_TEST_DBUS_LIB") {
            command.env("DYLD_LIBRARY_PATH", lib);
        }
        let mut process = command
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut address = String::new();
        tokio::time::timeout(
            Duration::from_secs(2),
            BufReader::new(process.stdout.take().unwrap()).read_line(&mut address),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(address.starts_with("unix:"), "{address:?}");
        Self {
            _process: process,
            directory,
            address: address.trim().into(),
        }
    }

    async fn connect(&self) -> zbus::Result<Connection> {
        Builder::address(self.address.as_str())?.build().await
    }

    async fn call(&self) -> Result<Diagnostic, ProbeError> {
        probe(self.connect(), pending(), Duration::from_secs(2)).await
    }

    async fn serve(&self, radio: Radio) -> Connection {
        Builder::address(self.address.as_str())
            .unwrap()
            .name(SERVICE)
            .unwrap()
            .serve_at(PATH, radio)
            .unwrap()
            .build()
            .await
            .unwrap()
    }

    fn activated(&self) -> bool {
        self.directory.path().join("activated").is_file()
    }
}

#[derive(Clone)]
struct Radio {
    response: &'static str,
    gate: Option<(Arc<Notify>, Arc<Notify>)>,
}

#[zbus::interface(name = "io.github.t4t5.Owly.Radio1")]
impl Radio {
    async fn probe(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<String> {
        assert!(header.primary().flags().contains(Flags::NoAutoStart));
        assert!(!header
            .primary()
            .flags()
            .contains(Flags::AllowInteractiveAuth));
        assert!(header.destination().unwrap().as_str().starts_with(':'));
        if let Some((entered, release)) = &self.gate {
            entered.notify_one();
            release.notified().await;
        }
        if self.response == "denied" {
            return Err(fdo::Error::AccessDenied("fixture".into()));
        }
        Ok(if self.response == "valid" {
            capabilities().to_string()
        } else {
            self.response.into()
        })
    }
}

#[tokio::test]
async fn absent_system_bus() {
    let directory = tempfile::tempdir().unwrap();
    let missing = format!("unix:path={}/no-bus", directory.path().display());
    assert_eq!(
        probe(
            Builder::address(missing.as_str()).unwrap().build(),
            pending(),
            Duration::from_secs(1)
        )
        .await,
        Err(ProbeError::BusUnavailable)
    );
}

#[tokio::test]
#[ignore = "requires an isolated dbus-daemon fixture"]
async fn inactive_activatable_service_is_never_started() {
    let bus = TestBus::start(true).await;
    let conn = bus.connect().await.unwrap();
    let driver = fdo::DBusProxy::new(&conn).await.unwrap();
    assert!(driver
        .list_activatable_names()
        .await
        .unwrap()
        .iter()
        .any(|n| n.as_str() == SERVICE));
    for _ in 0..4 {
        assert_eq!(bus.call().await, Err(ProbeError::ServiceAbsent));
        assert!(!bus.activated());
    }
    eprintln!("isolated D-Bus: four DropBridge probes left the activation marker absent");
    // Positive control. Explicitly activate only the harmless marker script on
    // this private broker. The marker exits without claiming the bus name.
    let name = zbus::names::WellKnownName::try_from(SERVICE).unwrap();
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        driver.start_service_by_name(name, 0),
    )
    .await;
    assert!(bus.activated());
    eprintln!("isolated D-Bus: explicit fixture-only positive control wrote the marker");
}

#[tokio::test]
#[ignore = "requires an isolated dbus-daemon fixture"]
async fn no_owner_or_activation_entry_is_reported_as_absent() {
    let bus = TestBus::start(false).await;
    assert_eq!(bus.call().await, Err(ProbeError::ServiceAbsent));
    assert!(!bus.activated());
}

struct OtherInterface;

#[zbus::interface(name = "io.github.t4t5.Fixture")]
impl OtherInterface {
    fn ping(&self) {}
}

async fn assert_names_restored(
    driver: &fdo::DBusProxy<'_>,
    expected: &[zbus::names::OwnedBusName],
) {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let names = driver.list_names().await.unwrap();
            if names.len() == expected.len() && expected.iter().all(|name| names.contains(name)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("D-Bus retained a probe connection");
}

#[tokio::test]
#[ignore = "requires an isolated dbus-daemon fixture"]
async fn responses_permissions_and_repeated_calls_release_connections() {
    let bus = TestBus::start(true).await;
    let monitor = bus.connect().await.unwrap();
    let driver = fdo::DBusProxy::new(&monitor).await.unwrap();
    let empty = Builder::address(bus.address.as_str())
        .unwrap()
        .name(SERVICE)
        .unwrap()
        .serve_at(PATH, OtherInterface)
        .unwrap()
        .build()
        .await
        .unwrap();
    assert_eq!(bus.call().await, Err(ProbeError::InterfaceUnavailable));
    empty.release_name(SERVICE).await.unwrap();
    drop(empty);

    let valid = bus
        .serve(Radio {
            response: "valid",
            gate: None,
        })
        .await;
    let baseline = driver.list_names().await.unwrap();
    for _ in 0..8 {
        assert_eq!(
            bus.call().await.unwrap().assessment,
            HardwareAssessment::Compatible
        );
    }
    assert_names_restored(&driver, &baseline).await;
    valid.release_name(SERVICE).await.unwrap();
    drop(valid);

    for (response, expected) in [
        ("not JSON", ProbeError::InvalidPayload),
        ("denied", ProbeError::PermissionDenied),
    ] {
        let service = bus
            .serve(Radio {
                response,
                gate: None,
            })
            .await;
        assert_eq!(bus.call().await, Err(expected));
        service.release_name(SERVICE).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires an isolated dbus-daemon fixture"]
async fn owner_disappearance_and_replacement_do_not_return_stale_readiness() {
    let bus = TestBus::start(true).await;
    for replace in [false, true] {
        let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let first = bus
            .serve(Radio {
                response: "valid",
                gate: Some((entered.clone(), release.clone())),
            })
            .await;
        let result = async {
            entered.notified().await;
            if replace {
                first.release_name(SERVICE).await.unwrap();
                let other = bus
                    .serve(Radio {
                        response: "denied",
                        gate: None,
                    })
                    .await;
                release.notify_one();
                Some(other)
            } else {
                first.close().await.unwrap();
                release.notify_one();
                None
            }
        };
        let (result, replacement) = tokio::join!(bus.call(), result);
        assert_eq!(
            result,
            Err(if replace {
                ProbeError::OwnerReplaced
            } else {
                ProbeError::OwnerDisappeared
            })
        );
        if let Some(connection) = replacement {
            connection.release_name(SERVICE).await.unwrap();
        }
        assert!(!bus.activated());
    }
}

#[tokio::test]
#[ignore = "requires an isolated dbus-daemon fixture"]
async fn deadline_and_shutdown_drop_in_flight_connections() {
    let bus = TestBus::start(true).await;
    let monitor = bus.connect().await.unwrap();
    let driver = fdo::DBusProxy::new(&monitor).await.unwrap();
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let _service = bus
        .serve(Radio {
            response: "valid",
            gate: Some((entered.clone(), release.clone())),
        })
        .await;
    let baseline = driver.list_names().await.unwrap();

    let (timed, _) = tokio::join!(
        probe(bus.connect(), pending(), Duration::from_millis(400)),
        tokio::time::timeout(Duration::from_secs(1), entered.notified())
    );
    assert_eq!(timed, Err(ProbeError::Timeout));
    assert_names_restored(&driver, &baseline).await;
    release.notify_one();

    let cancelled = probe(bus.connect(), entered.notified(), Duration::from_secs(2)).await;
    assert_eq!(cancelled, Err(ProbeError::Cancelled));
    assert_names_restored(&driver, &baseline).await;
    release.notify_one();
}
