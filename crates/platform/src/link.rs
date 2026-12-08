//! Link capability probing. Read-only, best-effort and honest: an unsupported
//! or unprobed capability is NEVER reported as ready. Actual hotspot/Wi-Fi
//! Direct setup requires platform APIs, entitlements and compatible hardware.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum CapabilityState {
    Supported,
    Unsupported,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct LinkCapabilities {
    pub ap_sta_concurrency: CapabilityState,
    pub wifi_direct: CapabilityState,
    pub softap: CapabilityState,
    pub interface_events: CapabilityState,
    pub evidence: Vec<String>,
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn run(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn summary() -> LinkCapabilities {
    LinkCapabilities {
        ap_sta_concurrency: CapabilityState::Unknown,
        wifi_direct: CapabilityState::Unknown,
        softap: CapabilityState::Unknown,
        interface_events: CapabilityState::Supported, // implemented via snapshot diff
        evidence: match std::env::consts::OS {
            "macos" => vec!["macOS AP+STA/AWDL capability requires entitlement".into()],
            "linux" | "windows" => Vec::new(),
            _ => vec!["unsupported host for link probing".into()],
        },
    }
}

pub fn probe() -> LinkCapabilities {
    let mut evidence = Vec::new();

    #[cfg(target_os = "macos")]
    {
        if let Some(text) = run("networksetup", &["-listallhardwareports"]) {
            let has_wifi = text.to_ascii_lowercase().contains("wi-fi");
            evidence.push(format!("networksetup hardware ports: wifi={has_wifi}"));
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(text) = run("iw", &["dev"]) {
            let managed = text.contains("type managed");
            evidence.push(format!("iw dev: managed={managed}"));
        }
        if let Some(text) = run("iw", &["list"]) {
            let ap = text.contains("* AP");
            evidence.push(format!("iw list: ap_mode={ap}"));
        }
        if run("hostapd", &["-v"]).is_some() {
            evidence.push("hostapd binary present".into());
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(text) = run("netsh", &["wlan", "show", "drivers"]) {
            let lower = text.to_ascii_lowercase();
            if lower.contains("hosted network supported  : yes") {
                evidence.push("netsh: hosted network supported".into());
            }
        }
    }

    let capabilities = summary();
    evidence.extend(capabilities.evidence);
    LinkCapabilities {
        evidence,
        ..capabilities
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_never_fabricates_support() {
        let caps = probe();
        assert_eq!(caps.interface_events, CapabilityState::Supported);
        assert_ne!(caps.softap, CapabilityState::Supported);
        assert_ne!(caps.wifi_direct, CapabilityState::Supported);
        assert_ne!(caps.ap_sta_concurrency, CapabilityState::Supported);
    }
}
