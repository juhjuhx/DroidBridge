//! DropBridge daemon: loopback management API, SSE events and static WebUI.

mod consent;
pub mod api;
pub mod app;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod archive;

pub use app::{start, App, AppConfig};

/// Reserve the actual control endpoint before starting the application services.
pub async fn start_endpoint(mut config: AppConfig) -> Result<(App, tokio::net::TcpListener), bridge_core::BridgeError> {
    let started = std::time::Instant::now();
    let listener = config.bind_management().await?;
    trace_startup("listener_bind", started);
    Ok((start(config).await?, listener))
}

/// Opt-in startup diagnostics. Emit only duration and a fixed stage name.
pub fn trace_startup(stage: &str, started: std::time::Instant) {
    if std::env::var_os("DROPBRIDGE_STARTUP_TIMINGS").is_some() {
        eprintln!("dropbridge_startup {stage} {}us", started.elapsed().as_micros());
    }
}
