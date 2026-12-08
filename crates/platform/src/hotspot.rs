//! Linux NetworkManager SoftAP with a temporary, owned WPA2 profile.
//!
//! Physical activation requires an AP-capable Wi-Fi interface and permission
//! to change its connection. An active link may only be replaced with consent.

use bridge_core::BridgeError;
use serde::Serialize;
use std::net::Ipv4Addr;
#[cfg(target_os = "linux")]
use std::{
    io::Write,
    process::{Command, Stdio},
};

/// WPA2 hotspot request. `allow_disruptive` must be set by a caller that has
/// obtained explicit user confirmation before touching an active Wi-Fi link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HotspotConfig {
    pub interface: String,
    pub ssid: String,
    /// WPA2 passphrase; 8–63 printable ASCII characters.
    pub password: String,
    pub allow_disruptive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NmcliCommand {
    Version,
    DeviceStatus,
    AccessPointCapability(String),
    ActiveConnection(String),
    AddProfile {
        ifname: String,
        profile: String,
        ssid: String,
    },
    Activate {
        ifname: String,
        profile: String,
        password: Option<String>,
    },
    InterfaceIp(String),
    DeleteProfile(String),
}

impl NmcliCommand {
    pub fn argv(&self) -> Vec<String> {
        let args: Vec<&str> = match self {
            Self::Version => vec!["--version"],
            Self::DeviceStatus => vec![
                "--terse",
                "--escape",
                "no",
                "--fields",
                "DEVICE,TYPE",
                "device",
                "status",
            ],
            Self::AccessPointCapability(ifname) => vec![
                "-g",
                "WIFI-PROPERTIES.AP,WIFI-PROPERTIES.WPA2",
                "device",
                "show",
                ifname,
            ],
            Self::ActiveConnection(ifname) => {
                vec!["-g", "GENERAL.CON-UUID", "device", "show", ifname]
            }
            Self::AddProfile {
                ifname,
                profile,
                ssid,
            } => vec![
                "connection",
                "add",
                "save",
                "no",
                "type",
                "wifi",
                "ifname",
                ifname,
                "con-name",
                "DropBridge SoftAP",
                "connection.uuid",
                profile,
                "connection.autoconnect",
                "no",
                "802-11-wireless.ssid",
                ssid,
                "802-11-wireless.mode",
                "ap",
                "802-11-wireless-security.key-mgmt",
                "wpa-psk",
                "802-11-wireless-security.proto",
                "rsn",
                "802-11-wireless-security.psk-flags",
                "2",
                "ipv4.method",
                "shared",
                "ipv6.method",
                "disabled",
            ],
            Self::Activate {
                ifname,
                profile,
                password,
            } => {
                let mut args = vec!["connection", "up", "uuid", profile, "ifname", ifname];
                if password.is_some() {
                    args.extend(["passwd-file", "/dev/stdin"]);
                }
                args
            }
            Self::InterfaceIp(ifname) => vec!["-g", "IP4.ADDRESS", "device", "show", ifname],
            Self::DeleteProfile(profile) => vec!["connection", "delete", "uuid", profile],
        };
        args.into_iter().map(str::to_owned).collect()
    }
}

/// Active state needed to plan a safe start.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HotspotPreconditions {
    pub nmcli_available: bool,
    pub ap_capable: bool,
    pub active_connection: Option<String>,
}

/// Owns the temporary NetworkManager profile and remembers the prior connection UUID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotspotSession {
    pub interface: String,
    pub profile: String,
    pub previous_connection: Option<String>,
    pub address: String,
}

#[derive(Debug)]
pub struct HotspotStartError {
    pub error: BridgeError,
    pub pending_cleanup: Option<HotspotSession>,
}

impl From<BridgeError> for HotspotStartError {
    fn from(error: BridgeError) -> Self {
        Self {
            error,
            pending_cleanup: None,
        }
    }
}

impl std::fmt::Display for HotspotStartError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(out)
    }
}

impl std::error::Error for HotspotStartError {}

fn safe_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
}

impl HotspotConfig {
    pub fn validate(&self) -> Result<(), BridgeError> {
        if !safe_token(&self.interface) || !safe_token(&self.ssid) {
            return Err(BridgeError::InvalidFilename);
        }
        // WPA2-PSK: 8–63 printable ASCII. Reject WEP/open implicitly by
        // requiring a real passphrase.
        if self.password.len() < 8 || self.password.len() > 63 {
            return Err(BridgeError::Protocol(
                "hotspot password must be 8-63 characters".into(),
            ));
        }
        if !self.password.chars().all(|c| c.is_ascii_graphic()) {
            return Err(BridgeError::Protocol(
                "hotspot password must be printable ASCII".into(),
            ));
        }
        Ok(())
    }
}

/// Pure validation shared by the live NetworkManager path and fixture.
fn validate_start(config: &HotspotConfig, pre: &HotspotPreconditions) -> Result<(), BridgeError> {
    config.validate()?;
    if !pre.nmcli_available || !pre.ap_capable {
        return Err(BridgeError::Protocol(
            "NetworkManager AP with WPA2 is unavailable on the selected interface".into(),
        ));
    }
    if pre.active_connection.is_some() && !config.allow_disruptive {
        return Err(BridgeError::Protocol(
            "active Wi-Fi link would be disrupted; explicit user confirmation required".into(),
        ));
    }
    Ok(())
}

fn execute(command: &NmcliCommand) -> Result<String, BridgeError> {
    #[cfg(target_os = "linux")]
    {
        let password = match command {
            NmcliCommand::Activate { password, .. } => password.as_deref(),
            _ => None,
        };
        let mut child = Command::new("nmcli")
            .args(["--wait", "12"])
            .args(command.argv())
            .env("LC_ALL", "C")
            .stdin(if password.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| BridgeError::Protocol(format!("nmcli exec: {e}")))?;
        let write_result = password.map(|password| {
            writeln!(
                child.stdin.take().expect("piped nmcli input"),
                "802-11-wireless-security.psk:{password}"
            )
        });
        let output = child.wait_with_output()?;
        if output.status.success()
            || (output.status.code() == Some(10)
                && matches!(command, NmcliCommand::DeleteProfile(_)))
        {
            if let Some(result) = write_result {
                result?;
            }
            return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = match password {
            Some(password) => stderr.replace(password, "[redacted]"),
            None => stderr.trim().to_owned(),
        };
        Err(BridgeError::Protocol(format!(
            "nmcli failed: {}",
            detail.trim()
        )))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = command;
        Err(BridgeError::Protocol(
            "NetworkManager hotspot requires Linux".into(),
        ))
    }
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn active_connection(
    interface: &str,
    run: &mut impl FnMut(&NmcliCommand) -> Result<String, BridgeError>,
) -> Result<Option<String>, BridgeError> {
    let uuid = run(&NmcliCommand::ActiveConnection(interface.to_owned()))?;
    match uuid.trim() {
        "" | "--" => Ok(None),
        uuid if is_uuid(uuid) => Ok(Some(uuid.to_owned())),
        _ => Err(BridgeError::Protocol(
            "invalid NetworkManager active connection UUID".into(),
        )),
    }
}

fn read_preconditions(interface: &str) -> Result<HotspotPreconditions, BridgeError> {
    execute(&NmcliCommand::Version)?;
    let capability = execute(&NmcliCommand::AccessPointCapability(interface.to_owned()))?;
    Ok(HotspotPreconditions {
        nmcli_available: true,
        ap_capable: capability.split_whitespace().eq(["yes", "yes"]),
        active_connection: active_connection(interface, &mut execute)?,
    })
}

/// Reads live preconditions without mutating the network.
pub fn preconditions(interface: &str) -> HotspotPreconditions {
    read_preconditions(interface).unwrap_or_default()
}

/// Lists Wi-Fi interfaces seen by NetworkManager, including disconnected devices.
pub fn wifi_interfaces() -> Result<Vec<String>, BridgeError> {
    let output = execute(&NmcliCommand::DeviceStatus)?;
    let mut interfaces: Vec<_> = output
        .lines()
        .filter_map(|line| {
            let (interface, kind) = line.split_once(':')?;
            (kind == "wifi" && safe_token(interface)).then(|| interface.to_owned())
        })
        .collect();
    interfaces.sort();
    interfaces.dedup();
    Ok(interfaces)
}

/// Starts a temporary WPA2 SoftAP. Failed rollback returns the owned profile for retry.
pub fn start(config: &HotspotConfig) -> Result<HotspotSession, HotspotStartError> {
    config.validate()?;
    let pre = read_preconditions(&config.interface)?;
    let profile =
        std::fs::read_to_string("/proc/sys/kernel/random/uuid").map_err(BridgeError::from)?;
    start_with(config, pre, profile.trim(), &mut execute)
}

fn start_with(
    config: &HotspotConfig,
    pre: HotspotPreconditions,
    profile: &str,
    run: &mut impl FnMut(&NmcliCommand) -> Result<String, BridgeError>,
) -> Result<HotspotSession, HotspotStartError> {
    validate_start(config, &pre)?;
    if !is_uuid(profile) {
        return Err(BridgeError::Protocol("invalid SoftAP profile UUID".into()).into());
    }
    let mut session = HotspotSession {
        interface: config.interface.clone(),
        profile: profile.to_owned(),
        previous_connection: pre.active_connection,
        address: String::new(),
    };
    let mut activation_attempted = false;
    let activation = (|| {
        run(&NmcliCommand::AddProfile {
            ifname: session.interface.clone(),
            profile: session.profile.clone(),
            ssid: config.ssid.clone(),
        })?;
        if active_connection(&session.interface, run)? != session.previous_connection {
            return Err(BridgeError::Protocol(
                "Wi-Fi connection changed before SoftAP activation".into(),
            ));
        }
        activation_attempted = true;
        run(&NmcliCommand::Activate {
            ifname: session.interface.clone(),
            profile: session.profile.clone(),
            password: Some(config.password.clone()),
        })?;
        if active_connection(&session.interface, run)?.as_deref() != Some(profile) {
            return Err(BridgeError::Protocol(
                "SoftAP profile is no longer active".into(),
            ));
        }
        let ip = run(&NmcliCommand::InterfaceIp(session.interface.clone()))?;
        ip.lines()
            .filter_map(|line| line.split('/').next()?.trim().parse::<Ipv4Addr>().ok())
            .find(|address| !address.is_unspecified() && !address.is_loopback())
            .ok_or_else(|| BridgeError::Protocol("SoftAP started without an IPv4 address".into()))
    })();
    match activation {
        Ok(address) => {
            session.address = address.to_string();
            Ok(session)
        }
        Err(error) => {
            if !activation_attempted {
                session.previous_connection = None;
            }
            match teardown_with(&session, run) {
                Ok(()) => Err(error.into()),
                Err(rollback) => Err(HotspotStartError {
                    error: BridgeError::Protocol(format!(
                        "{error}; SoftAP cleanup failed: {rollback}"
                    )),
                    pending_cleanup: Some(session),
                }),
            }
        }
    }
}

/// Tears down the owned profile and restores the previous link if still needed.
pub fn teardown(session: &HotspotSession) -> Result<(), BridgeError> {
    teardown_with(session, &mut execute)
}

fn teardown_with(
    session: &HotspotSession,
    run: &mut impl FnMut(&NmcliCommand) -> Result<String, BridgeError>,
) -> Result<(), BridgeError> {
    let previous = match &session.previous_connection {
        Some(previous) => active_connection(&session.interface, run).map(|current| {
            current
                .as_deref()
                .is_none_or(|uuid| uuid == session.profile)
                .then_some(previous)
        }),
        None => Ok(None),
    };
    run(&NmcliCommand::DeleteProfile(session.profile.clone()))?;
    if let Some(previous) = previous? {
        if active_connection(&session.interface, run)?.is_none() {
            run(&NmcliCommand::Activate {
                ifname: session.interface.clone(),
                profile: previous.clone(),
                password: None,
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNED: &str = "4b9abc68-a802-4a87-be75-142319607e61";
    const PREVIOUS: &str = "5b9abc68-a802-4a87-be75-142319607e61";
    const OTHER: &str = "6b9abc68-a802-4a87-be75-142319607e61";

    fn config(allow: bool) -> HotspotConfig {
        HotspotConfig {
            interface: "wlan0".into(),
            ssid: "DropBridge".into(),
            password: "wpa2-passphrase".into(),
            allow_disruptive: allow,
        }
    }

    fn pre() -> HotspotPreconditions {
        HotspotPreconditions {
            nmcli_available: true,
            ap_capable: true,
            active_connection: Some(PREVIOUS.into()),
        }
    }

    #[test]
    fn weak_or_open_security_is_rejected() {
        let mut weak = config(true);
        weak.password = "short".into();
        assert!(weak.validate().is_err());
        weak.password = "pass word\t".into();
        assert!(weak.validate().is_err());
        assert!(config(true).validate().is_ok());
    }

    #[test]
    fn active_wifi_requires_explicit_consent() {
        assert!(start_with(&config(false), pre(), OWNED, &mut |_| {
            panic!("no mutation before consent");
        })
        .is_err());
    }

    #[test]
    fn profile_uses_wpa2_password_and_restores_previous_link() {
        let mut active = PREVIOUS.to_owned();
        let mut removed = false;
        let mut run = |command: &NmcliCommand| -> Result<String, BridgeError> {
            match command {
                NmcliCommand::AddProfile { profile, .. } => {
                    assert_eq!(profile, OWNED);
                    let argv = command.argv();
                    assert!(argv.windows(2).any(|args| args == ["save", "no"]));
                    assert!(argv
                        .windows(2)
                        .any(|args| args == ["802-11-wireless-security.key-mgmt", "wpa-psk"]));
                    assert!(argv
                        .windows(2)
                        .any(|args| args == ["802-11-wireless-security.proto", "rsn"]));
                }
                NmcliCommand::ActiveConnection(_) => return Ok(active.clone()),
                NmcliCommand::Activate {
                    ifname,
                    profile,
                    password,
                } => {
                    assert_eq!(ifname, "wlan0");
                    assert_eq!(password.is_some(), profile == OWNED);
                    if let Some(password) = password {
                        let argv = command.argv();
                        assert!(argv
                            .windows(2)
                            .any(|args| args == ["passwd-file", "/dev/stdin"]));
                        assert!(!argv.contains(password));
                    }
                    active = profile.clone();
                }
                NmcliCommand::InterfaceIp(_) => return Ok("10.42.0.1/24".into()),
                NmcliCommand::DeleteProfile(profile) => {
                    assert_eq!(profile, OWNED);
                    active.clear();
                    removed = true;
                }
                _ => panic!("unexpected command"),
            }
            Ok(String::new())
        };
        let session = start_with(&config(true), pre(), OWNED, &mut run).unwrap();
        assert_eq!(session.address, "10.42.0.1");
        teardown_with(&session, &mut run).unwrap();
        assert!(removed);
        assert_eq!(active, PREVIOUS);
    }

    #[test]
    fn missing_address_rolls_back_and_restores_the_original_profile() {
        let mut active = PREVIOUS.to_owned();
        let mut mutations = Vec::new();
        let mut run = |command: &NmcliCommand| -> Result<String, BridgeError> {
            match command {
                NmcliCommand::AddProfile { .. } => mutations.push("add"),
                NmcliCommand::ActiveConnection(_) => return Ok(active.clone()),
                NmcliCommand::Activate { profile, .. } => {
                    mutations.push(if profile == OWNED { "start" } else { "restore" });
                    active = profile.clone();
                }
                NmcliCommand::InterfaceIp(_) => return Ok("0.0.0.0/24".into()),
                NmcliCommand::DeleteProfile(profile) => {
                    assert_eq!(profile, OWNED);
                    mutations.push("delete");
                    active.clear();
                }
                _ => panic!("unexpected command"),
            }
            Ok(String::new())
        };
        let error = start_with(&config(true), pre(), OWNED, &mut run).unwrap_err();
        assert!(error.to_string().contains("without an IPv4 address"));
        assert_eq!(mutations, ["add", "start", "delete", "restore"]);
        assert_eq!(active, PREVIOUS);
    }

    #[test]
    fn changed_connection_before_activation_removes_only_the_new_profile() {
        let mut discarded = false;
        let error = start_with(&config(true), pre(), OWNED, &mut |command| {
            match command {
                NmcliCommand::AddProfile { .. } => {}
                NmcliCommand::ActiveConnection(_) => return Ok(OTHER.into()),
                NmcliCommand::DeleteProfile(profile) => {
                    assert_eq!(profile, OWNED);
                    discarded = true;
                }
                _ => panic!("a new active connection must not be disrupted"),
            }
            Ok(String::new())
        })
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("changed before SoftAP activation"));
        assert!(discarded);
    }

    #[test]
    fn failed_rollback_returns_the_owned_profile_for_retry() {
        let mut active = PREVIOUS;
        let error = start_with(&config(true), pre(), OWNED, &mut |command| {
            match command {
                NmcliCommand::AddProfile { .. } => {}
                NmcliCommand::ActiveConnection(_) => return Ok(active.into()),
                NmcliCommand::Activate { profile, .. } => {
                    assert_eq!(profile, OWNED);
                    active = OWNED;
                }
                NmcliCommand::InterfaceIp(_) => return Ok(String::new()),
                NmcliCommand::DeleteProfile(profile) => {
                    assert_eq!(profile, OWNED);
                    return Err(BridgeError::Protocol("fixture: delete failed".into()));
                }
                _ => panic!("unexpected command"),
            }
            Ok(String::new())
        })
        .unwrap_err();
        assert!(error.to_string().contains("fixture: delete failed"));
        let pending = error.pending_cleanup.unwrap();
        assert_eq!(pending.profile, OWNED);
        assert_eq!(pending.previous_connection.as_deref(), Some(PREVIOUS));
    }

    #[test]
    fn teardown_leaves_an_independently_selected_connection_running() {
        let session = HotspotSession {
            interface: "wlan0".into(),
            profile: OWNED.into(),
            previous_connection: Some(PREVIOUS.into()),
            address: "10.42.0.1".into(),
        };
        let mut removed = false;
        teardown_with(&session, &mut |command| {
            match command {
                NmcliCommand::ActiveConnection(_) => return Ok(OTHER.into()),
                NmcliCommand::DeleteProfile(profile) => {
                    assert_eq!(profile, OWNED);
                    removed = true;
                }
                _ => panic!("teardown must leave the user's new connection alone"),
            }
            Ok(String::new())
        })
        .unwrap();
        assert!(removed);
    }

    #[test]
    fn non_linux_execution_is_honest() {
        let result = execute(&NmcliCommand::Version);
        #[cfg(not(target_os = "linux"))]
        assert!(result.is_err());
        #[cfg(target_os = "linux")]
        let _ = result;
    }
}
