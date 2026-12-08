//! Owns Guest listeners and their optional temporary Linux network together.

use super::App;
use bridge_adapters::guest::GuestServer;
use bridge_core::BridgeError;
use bridge_platform::hotspot::{self, HotspotConfig, HotspotSession, HotspotStartError};
use serde::Serialize;
use serde_json::{json, Value};
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

trait HotspotDriver: Send + Sync {
    fn start(&self, config: &HotspotConfig) -> Result<HotspotSession, HotspotStartError>;
    fn stop(&self, session: &HotspotSession) -> Result<(), BridgeError>;
}

struct NetworkManager;

impl HotspotDriver for NetworkManager {
    fn start(&self, config: &HotspotConfig) -> Result<HotspotSession, HotspotStartError> {
        hotspot::start(config)
    }

    fn stop(&self, session: &HotspotSession) -> Result<(), BridgeError> {
        hotspot::teardown(session)
    }
}

pub(super) struct GuestAccess {
    // Only Guest mutations take this lock. Status reads use the short state lock.
    transition: tokio::sync::Mutex<()>,
    state: Mutex<GuestState>,
    driver: Arc<dyn HotspotDriver>,
}

impl Default for GuestAccess {
    fn default() -> Self {
        Self {
            transition: tokio::sync::Mutex::new(()),
            state: Mutex::new(GuestState::default()),
            driver: Arc::new(NetworkManager),
        }
    }
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "snake_case")]
enum HotspotPhase {
    #[default]
    Idle,
    Starting,
    Active,
    Stopping,
    CleanupRequired,
}

#[derive(Default)]
struct GuestState {
    listener: Option<GuestServer>,
    hotspot: Option<HotspotSession>,
    invitation: Option<HotspotInvitation>,
    phase: HotspotPhase,
}

struct HotspotInvitation {
    ssid: String,
    password: String,
    deadline: Instant,
    stopped: CancellationToken,
}

impl GuestAccess {
    pub(super) fn listener_active(&self) -> bool {
        self.state.lock().unwrap().listener.is_some()
    }

    pub(super) fn hotspot_phase(&self) -> impl Serialize {
        self.state.lock().unwrap().phase
    }

    async fn stop_locked(&self) -> Result<bool, BridgeError> {
        let (listener, hotspot) = {
            let mut state = self.state.lock().unwrap();
            if let Some(invitation) = state.invitation.take() {
                invitation.stopped.cancel();
            }
            if state.hotspot.is_some() {
                state.phase = HotspotPhase::Stopping;
            }
            (state.listener.take(), state.hotspot.take())
        };
        let stopped = listener.is_some() || hotspot.is_some();
        if let Some(mut listener) = listener {
            listener.stop_and_wait().await;
        }
        if let Some(hotspot) = hotspot {
            self.restore(hotspot).await?;
        }
        Ok(stopped)
    }

    async fn restore(&self, hotspot: HotspotSession) -> Result<(), BridgeError> {
        let driver = self.driver.clone();
        let recovery = hotspot.clone();
        let result = tokio::task::spawn_blocking(move || driver.stop(&hotspot)).await;
        let result = result.map_err(task_error).and_then(|result| result);
        let mut state = self.state.lock().unwrap();
        if result.is_ok() {
            state.phase = HotspotPhase::Idle;
        } else {
            state.phase = HotspotPhase::CleanupRequired;
            state.hotspot = Some(recovery);
        }
        result
    }

    fn hotspot_bind(&self) -> Result<Option<(SocketAddr, Instant)>, BridgeError> {
        let state = self.state.lock().unwrap();
        match (&state.hotspot, &state.invitation) {
            (None, _) => Ok(None),
            (Some(hotspot), Some(invitation)) if invitation.deadline > Instant::now() => {
                Ok(Some((hotspot_address(hotspot)?, invitation.deadline)))
            }
            _ => Err(BridgeError::Protocol(
                "熱點分享已到期或尚待回復，請先停止熱點".into(),
            )),
        }
    }
}

fn hotspot_address(hotspot: &HotspotSession) -> Result<SocketAddr, BridgeError> {
    let address: Ipv4Addr = hotspot.address.parse().map_err(task_error)?;
    if address.is_unspecified() || address.is_multicast() || address.is_broadcast() {
        return Err(BridgeError::NoRoute);
    }
    Ok(SocketAddr::from((address, 0)))
}

fn task_error(error: impl std::fmt::Display) -> BridgeError {
    BridgeError::Protocol(error.to_string())
}

// Keep the operation owned by the runtime if the browser closes its request.
async fn guest_task<T: Send + 'static>(
    task: impl Future<Output = Result<T, BridgeError>> + Send + 'static,
) -> Result<T, BridgeError> {
    tokio::spawn(task).await.map_err(task_error)?
}

impl App {
    pub(crate) fn hotspot_status(&self) -> Value {
        let state = self.guest.state.lock().unwrap();
        let invitation = state
            .invitation
            .as_ref()
            .filter(|invite| invite.deadline > Instant::now());
        json!({
            "supported": cfg!(target_os = "linux"),
            "state": state.phase,
            "guestActive": state.listener.is_some(),
            "interface": state.hotspot.as_ref().map(|hotspot| &hotspot.interface),
            "ssid": invitation.map(|invite| &invite.ssid),
            "password": invitation.map(|invite| &invite.password),
            "expiresInSeconds": invitation.map(|invite| invite.deadline.saturating_duration_since(Instant::now()).as_secs()),
            "url": invitation.and_then(|_| state.listener.as_ref().map(GuestServer::landing_url)),
        })
    }

    pub(crate) async fn start_guest_hotspot(
        &self,
        interface: String,
        allow_disruptive: bool,
    ) -> Result<Value, BridgeError> {
        if !allow_disruptive {
            return Err(BridgeError::ConsentRequired);
        }
        let app = self.clone();
        guest_task(async move { app.start_guest_hotspot_owned(interface).await }).await
    }

    async fn start_guest_hotspot_owned(&self, interface: String) -> Result<Value, BridgeError> {
        let _transition = self.guest.transition.lock().await;
        if self.shutdown.is_cancelled() {
            return Err(BridgeError::NoRoute);
        }
        {
            let mut state = self.guest.state.lock().unwrap();
            if state.listener.is_some() || state.hotspot.is_some() {
                return Err(BridgeError::Protocol(
                    "請先停止現有 Guest 分享或完成熱點回復".into(),
                ));
            }
            state.phase = HotspotPhase::Starting;
        }
        self.emit("guest_state_changed", json!({}));

        let id = uuid::Uuid::new_v4().simple().to_string();
        let ssid = format!("DropBridge-{}", &id[..8]);
        let password = uuid::Uuid::new_v4().simple().to_string();
        let config = HotspotConfig {
            interface,
            ssid: ssid.clone(),
            password: password.clone(),
            // Only the authenticated API accepts this action after explicit consent.
            allow_disruptive: true,
        };
        let driver = self.guest.driver.clone();
        let result = tokio::task::spawn_blocking(move || driver.start(&config))
            .await
            .unwrap_or_else(|error| Err(task_error(error).into()));
        let hotspot = match result {
            Ok(hotspot) => hotspot,
            Err(failure) => {
                {
                    let mut state = self.guest.state.lock().unwrap();
                    state.hotspot = failure.pending_cleanup;
                    state.phase = if state.hotspot.is_some() {
                        HotspotPhase::CleanupRequired
                    } else {
                        HotspotPhase::Idle
                    };
                }
                self.emit("guest_state_changed", json!({}));
                return Err(failure.error);
            }
        };

        let mut guest_config = self.base_guest_config();
        let listener = match hotspot_address(&hotspot) {
            Ok(bind) if !self.shutdown.is_cancelled() => {
                guest_config.bind = bind;
                GuestServer::start(guest_config).await
            }
            Ok(_) => Err(BridgeError::NoRoute),
            Err(error) => Err(error),
        };
        let listener = match listener {
            Ok(listener) if !self.shutdown.is_cancelled() => Ok(listener),
            Ok(mut listener) => {
                listener.stop_and_wait().await;
                Err(BridgeError::NoRoute)
            }
            Err(error) => Err(error),
        };
        let listener = match listener {
            Ok(listener) => listener,
            Err(error) => {
                let restored = self.guest.restore(hotspot).await;
                self.emit("guest_state_changed", json!({}));
                return Err(match restored {
                    Ok(()) => error,
                    Err(restore) => {
                        BridgeError::Protocol(format!("{error}; 熱點回復失敗：{restore}"))
                    }
                });
            }
        };

        let deadline = Instant::now() + self.config.guest_ttl;
        let stopped = CancellationToken::new();
        let generation = hotspot.profile.clone();
        {
            let mut state = self.guest.state.lock().unwrap();
            state.hotspot = Some(hotspot);
            state.listener = Some(listener);
            state.phase = HotspotPhase::Active;
            state.invitation = Some(HotspotInvitation {
                ssid,
                password,
                deadline,
                stopped: stopped.clone(),
            });
        }
        let app = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = stopped.cancelled() => {},
                _ = tokio::time::sleep_until(deadline) => {
                    let _transition = app.guest.transition.lock().await;
                    let matches = app.guest.state.lock().unwrap().hotspot.as_ref()
                        .is_some_and(|hotspot| hotspot.profile == generation);
                    if matches {
                        if let Err(error) = app.guest.stop_locked().await {
                            tracing::warn!(%error, "Expired Guest hotspot could not be restored");
                        }
                        app.emit("guest_state_changed", json!({}));
                    }
                }
            }
        });
        self.emit("guest_state_changed", json!({}));
        Ok(self.hotspot_status())
    }

    pub(super) async fn publish_guest(
        &self,
        file: Option<PathBuf>,
        lease: Option<bridge_adapters::guest::GuestSourceLease>,
    ) -> Result<Value, BridgeError> {
        let app = self.clone();
        guest_task(async move {
            let _transition = app.guest.transition.lock().await;
            if app.shutdown.is_cancelled() {
                return Err(BridgeError::NoRoute);
            }
            let hotspot = app.guest.hotspot_bind()?;
            let mut config = match hotspot {
                Some((bind, deadline)) => {
                    let mut config = app.base_guest_config();
                    config.bind = bind;
                    config.ttl = deadline.saturating_duration_since(Instant::now());
                    config
                }
                None => app.guest_config()?,
            };
            let ttl = config.ttl;
            let download = file.is_some();
            config.file = file;
            config.source_lease = lease;
            let mut server = GuestServer::start(config).await?;
            if app.shutdown.is_cancelled() {
                server.stop_and_wait().await;
                return Err(BridgeError::NoRoute);
            }
            let mut reply = json!({
                "url": server.landing_url(),
                "token": server.token,
                "expiresInSeconds": ttl.as_secs(),
                "transport": "LAN plaintext HTTP; trusted networks only",
            });
            if download {
                reply["downloadUrl"] = json!(server.url());
            } else {
                reply["tusUrl"] = json!(server.url_for("uploads"));
            }
            let previous = app.guest.state.lock().unwrap().listener.replace(server);
            if let Some(mut previous) = previous {
                previous.stop_and_wait().await;
            }
            app.emit("guest_state_changed", json!({}));
            Ok(reply)
        })
        .await
    }

    /// Stops the guest listener before restoring the optional NetworkManager link.
    pub async fn stop_guest(&self) -> Result<bool, BridgeError> {
        let app = self.clone();
        guest_task(async move {
            let _transition = app.guest.transition.lock().await;
            let result = app.guest.stop_locked().await;
            app.emit("guest_state_changed", json!({}));
            result
        })
        .await
    }

    /// Closes Guest and restores its network before shutting down management.
    /// A failed restoration leaves management available for a retry.
    pub async fn shutdown_after_guest(&self) -> Result<(), BridgeError> {
        let app = self.clone();
        guest_task(async move {
            let _transition = app.guest.transition.lock().await;
            let result = app.guest.stop_locked().await;
            app.emit("guest_state_changed", json!({}));
            result?;
            app.shutdown.cancel();
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppConfig;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct DriverFixture {
        address: Ipv4Addr,
        listener: Mutex<Option<SocketAddr>>,
        calls: Mutex<Vec<&'static str>>,
        fail_stop: AtomicBool,
        starting: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl HotspotDriver for DriverFixture {
        fn start(&self, config: &HotspotConfig) -> Result<HotspotSession, HotspotStartError> {
            config.validate()?;
            assert!(config.allow_disruptive);
            self.calls.lock().unwrap().push("start");
            if let Some(wait) = self.starting.lock().unwrap().take() {
                wait.recv_timeout(Duration::from_secs(2))
                    .map_err(task_error)?;
            }
            Ok(HotspotSession {
                interface: config.interface.clone(),
                profile: uuid::Uuid::new_v4().to_string(),
                address: self.address.to_string(),
                previous_connection: None,
            })
        }

        fn stop(&self, _: &HotspotSession) -> Result<(), BridgeError> {
            self.calls.lock().unwrap().push("stop");
            if let Some(address) = *self.listener.lock().unwrap() {
                assert!(
                    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(100))
                        .is_err()
                );
            }
            if self.fail_stop.load(Ordering::Relaxed) {
                return Err(BridgeError::Protocol("fixture restoration failed".into()));
            }
            Ok(())
        }
    }

    fn fixture(address: Ipv4Addr, ttl: Duration) -> (tempfile::TempDir, App, Arc<DriverFixture>) {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(AppConfig {
            spool_dir: dir.path().join("received"),
            share_dir: dir.path().join("shared"),
            guest_ttl: ttl,
            ..Default::default()
        });
        let driver = Arc::new(DriverFixture {
            address,
            listener: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            fail_stop: AtomicBool::new(false),
            starting: Mutex::new(None),
        });
        Arc::get_mut(&mut app.guest).unwrap().driver = driver.clone();
        (dir, app, driver)
    }

    #[tokio::test]
    async fn hotspot_guest_upload_download_and_shutdown_restore_in_order() {
        let (_dir, app, driver) = fixture(Ipv4Addr::LOCALHOST, Duration::from_secs(10));
        app.settings.lock().unwrap().network_interface = "absent-interface".into();
        assert!(matches!(
            app.start_guest_hotspot("fixture0".into(), false).await,
            Err(BridgeError::ConsentRequired)
        ));
        assert!(driver.calls.lock().unwrap().is_empty());
        let hotspot = app
            .start_guest_hotspot("fixture0".into(), true)
            .await
            .unwrap();
        assert_eq!(hotspot["state"], "active");
        assert_eq!(hotspot["interface"], "fixture0");
        assert_eq!(hotspot["password"].as_str().unwrap().len(), 32);
        let upload = hotspot["url"].as_str().unwrap();
        assert!(upload.starts_with("http://127.0.0.1:"));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let sent = client
            .post(format!("{upload}/upload?name=hotspot.txt"))
            .body("Guest fixture")
            .send()
            .await
            .unwrap();
        assert!(sent.status().is_success());
        assert_eq!(
            std::fs::read(app.config.spool_dir.join("hotspot.txt")).unwrap(),
            b"Guest fixture"
        );

        let (file, bytes) = ("download.txt", b"DropBridge fixture");
        std::fs::write(app.config.share_dir.join(file), bytes).unwrap();
        let shared = app.share_file(std::path::Path::new(file)).await.unwrap();
        let download = shared["downloadUrl"].as_str().unwrap();
        assert!(download.starts_with("http://127.0.0.1:"));
        let payload = client
            .get(download)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(payload.as_ref(), bytes);
        let port = download
            .split('/')
            .nth(2)
            .unwrap()
            .split(':')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        *driver.listener.lock().unwrap() = Some(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        app.shutdown_after_guest().await.unwrap();
        assert!(app.shutdown.is_cancelled());
        assert_eq!(app.hotspot_status()["state"], "idle");
        assert_eq!(*driver.calls.lock().unwrap(), ["start", "stop"]);
    }

    #[tokio::test]
    async fn hotspot_guest_bind_failure_rolls_back_radio() {
        let (_dir, app, driver) = fixture("192.0.2.11".parse().unwrap(), Duration::from_secs(10));
        assert!(app
            .start_guest_hotspot("fixture0".into(), true)
            .await
            .is_err());
        assert_eq!(app.hotspot_status()["state"], "idle");
        assert!(!app.guest.listener_active());
        assert_eq!(*driver.calls.lock().unwrap(), ["start", "stop"]);
    }

    #[tokio::test]
    async fn hotspot_guest_failed_restoration_retains_profile_for_retry() {
        let (_dir, app, driver) = fixture(Ipv4Addr::LOCALHOST, Duration::from_secs(10));
        app.start_guest_hotspot("fixture0".into(), true)
            .await
            .unwrap();
        driver.fail_stop.store(true, Ordering::Relaxed);
        assert!(app.shutdown_after_guest().await.is_err());
        assert!(!app.shutdown.is_cancelled());
        let status = app.hotspot_status();
        assert_eq!(status["state"], "cleanup_required");
        assert!(status["password"].is_null());
        assert!(status["url"].is_null());
        assert!(app.guest_invite().await.is_err());
        assert!(app
            .start_guest_hotspot("fixture0".into(), true)
            .await
            .is_err());
        driver.fail_stop.store(false, Ordering::Relaxed);
        assert!(app.stop_guest().await.unwrap());
        assert_eq!(*driver.calls.lock().unwrap(), ["start", "stop", "stop"]);
    }

    #[tokio::test]
    async fn hotspot_guest_expiration_restores_profile_without_browser() {
        let (_dir, app, driver) = fixture(Ipv4Addr::LOCALHOST, Duration::from_millis(100));
        app.start_guest_hotspot("fixture0".into(), true)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while app.hotspot_status()["state"] != "idle" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(!app.guest.listener_active());
        assert_eq!(*driver.calls.lock().unwrap(), ["start", "stop"]);
    }

    #[tokio::test]
    async fn hotspot_guest_browser_disconnect_leaves_runtime_in_control() {
        let (_dir, app, driver) = fixture(Ipv4Addr::LOCALHOST, Duration::from_secs(10));
        let (resume, waiting) = std::sync::mpsc::channel();
        *driver.starting.lock().unwrap() = Some(waiting);
        let worker = {
            let app = app.clone();
            tokio::spawn(async move { app.start_guest_hotspot("fixture0".into(), true).await })
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            while driver.calls.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        app.shutdown.cancel();
        resume.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), app.stop_embedded())
            .await
            .unwrap();
        assert_eq!(app.hotspot_status()["state"], "idle");
        assert!(!app.guest.listener_active());
        assert_eq!(*driver.calls.lock().unwrap(), ["start", "stop"]);
    }
}
