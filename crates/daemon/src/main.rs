use bridge_adapters::discovery::ServiceType;
use bridge_adapters::guest::{GuestConfig, GuestServer};
use bridge_adapters::localsend::{
    ConsentRequest, LocalSendReceiver, LocalSendReceiverConfig, LocalSendSender, LOCAL_SEND_PORT,
};
use bridge_core::EndpointKey;
use bridge_daemon::{start_endpoint, AppConfig};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(
    name = "dropbridge",
    version,
    about = "Five-platform file sharing endpoint"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show local capability and interface diagnostics
    Status,
    /// List discovery service types or probe one authorized MS-CDP peer
    Scan {
        /// Send one UDP presence request to a selected local IPv4 address
        #[arg(long)]
        cdp_peer: Option<std::net::Ipv4Addr>,
    },
    /// Send one file to a LocalSend endpoint given as JSON
    Send {
        endpoint_json: String,
        path: PathBuf,
    },
    /// Start a LocalSend receiver; each transfer needs explicit consent
    Receive {
        #[arg(long)]
        accept: bool,
    },
    /// Serve one file to a browser with a short-lived token
    Guest {
        path: PathBuf,
        #[arg(long, default_value_t = 600)]
        ttl_seconds: u64,
    },
    /// Print environment and honest blocker report
    Doctor,
    /// Start the loopback management API and static WebUI
    Serve {
        #[arg(long)]
        port: Option<u16>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let config = AppConfig::default();
    match cli.command {
        Command::Status => {
            let status = bridge_daemon::App::new(config).status();
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        Command::Scan { cdp_peer } => {
            if let Some(peer) = cdp_peer {
                let hint = bridge_adapters::cdp::probe_local_peer(peer).await?;
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({
                    "protocol": "MS-CDP", "evidence": "SEEN", "authenticated": false,
                    "transfer_ready": false, "peer": peer, "presence": hint,
                }))?);
            } else {
                let services: Vec<ServiceType> = ServiceType::known_types();
                println!("{}", serde_json::to_string_pretty(&services)?);
                println!("SEEN is only a hint. Active radio probes require platform adapters and hardware.");
            }
        }
        Command::Send {
            endpoint_json,
            path,
        } => {
            let endpoint: EndpointKey = serde_json::from_str(&endpoint_json)?;
            let identity = bridge_adapters::localsend::LocalIdentity::generate()?;
            let sender = LocalSendSender::new(identity, config.alias, 0);
            let receipt = sender.send(&endpoint, &path).await?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
        }
        Command::Receive { accept } => {
            let (consent_tx, mut consent_rx) = mpsc::channel::<ConsentRequest>(16);
            let mut receiver = LocalSendReceiver::start(LocalSendReceiverConfig {
                bind_port: LOCAL_SEND_PORT,
                alias: config.alias,
                spool_root: config.spool_dir,
                registry: Arc::new(bridge_core::Registry::new()),
                consent_tx,
                epoch: 1,
                identity: None,
                storage: None,
            })
            .await?;
            println!("LocalSend receiver on port {}", receiver.port());
            loop {
                tokio::select! {
                    Some(request) = consent_rx.recv() => {
                        println!("consent requested from {}: {:?}", request.sender, request.files);
                        if accept {
                            // --accept is an explicit user decision for this process.
                            let _ = request.decision.send(true);
                        } else {
                            let _ = request.decision.send(false);
                        }
                    }
                    _ = tokio::signal::ctrl_c() => {
                        receiver.stop().await;
                        break;
                    }
                }
            }
        }
        Command::Guest { path, ttl_seconds } => {
            let canonical = path.canonicalize()?;
            let config = GuestConfig {
                file: Some(canonical),
                upload_dir: "received".into(),
                ttl: std::time::Duration::from_secs(ttl_seconds),
                ..GuestConfig::default()
            };
            let mut server = GuestServer::start(config).await?;
            println!("Guest link: {}", server.url());
            println!("Token: {}", server.token);
            tokio::signal::ctrl_c().await?;
            server.stop_and_wait().await;
        }
        Command::Doctor => {
            println!("rustc: {}", rustc_version());
            #[cfg(all(target_os = "linux", feature = "owly-probe"))]
            {
                let result = bridge_adapters::owly::probe_system(async {
                    if let Err(error) = shutdown_signal().await {
                        tracing::warn!(%error, "Owly 診斷無法設定停止訊號");
                        std::future::pending().await
                    }
                }).await;
                match result {
                    Ok(report) => println!("Owly radio probe: {report}"),
                    Err(error) => println!("Owly radio probe: {error}"),
                }
            }
            for line in capability_matrix() {
                println!("{line}");
            }
            println!(
                "interfaces: {:?}",
                bridge_platform::InterfaceState::snapshot()
            );
            let executable = std::env::current_exe().ok();
            let bundle = executable.as_deref().and_then(Path::parent);
            for (label, relative) in [
                ("upstream lock", "docs/upstream-lock.json"),
                ("NOTICE", "THIRD_PARTY_NOTICES.md"),
            ] {
                let bundled = bundle.is_some_and(|dir| dir.join(relative).is_file());
                println!("{label}: {}", bundled || Path::new(relative).is_file());
            }
            for line in blockers() {
                println!("BLOCKED: {line}");
            }
        }
        Command::Serve { port } => {
            let mut config = config;
            let root = platform_data_root();
            if config.share_dir.is_relative() {
                config.share_dir = root.join(config.share_dir);
            }
            if config.spool_dir.is_relative() {
                config.spool_dir = root.join(config.spool_dir);
            }
            std::fs::create_dir_all(&root)?;
            if let Some(port) = port {
                config.api_port = port;
            }
            let runtime_dir = root.join("runtime");
            std::fs::create_dir_all(&runtime_dir)?;
            let (app, listener) = start_endpoint(config).await?;
            let descriptor_started = std::time::Instant::now();
            let management_url = app.config.management_url();
            let url_file = runtime_dir.join("management-url.txt");
            use std::io::Write;
            let mut descriptor = tempfile::NamedTempFile::new_in(&runtime_dir)?;
            descriptor.write_all(management_url.as_bytes())?;
            descriptor.persist(&url_file)?;
            bridge_daemon::trace_startup("descriptor_publish", descriptor_started);
            eprintln!(
                "DropBridge management service on loopback port {}",
                app.config.api_port
            );
            let server = app.clone().serve_with_listener(listener);
            tokio::pin!(server);
            let result = loop {
                tokio::select! {
                    result = &mut server => break result,
                    signal = shutdown_signal() => match signal {
                        Ok(()) => match app.shutdown_after_guest().await {
                            Ok(()) => break server.await,
                            Err(error) => tracing::warn!(%error, "Runtime remains active for network recovery"),
                        },
                        Err(error) => {
                            tracing::warn!(%error, "Runtime signal handler unavailable");
                            break server.await;
                        }
                    }
                }
            };
            app.stop_embedded().await;
            if std::fs::read_to_string(&url_file).ok().as_ref() == Some(&management_url) {
                let _ = std::fs::remove_file(&url_file);
            }
            result?;
        }
    }
    Ok(())
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

fn rustc_version() -> String {
    std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_else(|| "unknown".into())
        .trim()
        .to_string()
}

/// Honest per-platform capability report. Never infers capability from an OS
/// name: only adapter_implemented can be true here for the common Rust paths.
fn platform_data_root() -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    let base = std::env::var("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("Library/Application Support");
    #[cfg(target_os = "windows")]
    let base = std::env::var("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    #[cfg(target_os = "linux")]
    let base = std::env::var("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
                .join(".local/share")
        });
    base.join("DropBridge")
}

fn capability_matrix() -> Vec<String> {
    let mut lines: Vec<_> = bridge_daemon::app::protocol_capabilities()
        .into_iter()
        .map(|cap| {
            let evidence = cap.runtime_verified.as_str().unwrap_or("false");
            format!(
                "{}: supported_by_os=unknown hardware_available=unknown permission_available=unknown adapter_implemented={} runtime_verified={evidence} blocker_reason=\"{}\"",
                cap.protocol, cap.adapter_implemented, cap.blocker_reason,
            )
        })
        .collect();
    lines.push("Wi-Fi Direct/SoftAP/NAN: supported_by_os=unknown hardware_available=unknown permission_available=unknown adapter_implemented=false runtime_verified=false blocker_reason=\"capability and entitlement not verified\"".into());
    lines
}

fn blockers() -> Vec<&'static str> {
    vec![
        "AirDrop Direct: physical AWDL link, service discovery and delivery unverified",
        "Quick Share native: no verified Android/Windows device evidence",
        "Apple/Wi-Fi Aware: entitlement and compatible devices not present",
        "Real-device interop matrix: 25 ordered pairs x 3 install modes require device evidence",
    ]
}
