//! Read-only diagnostics for the pinned Owly Radio1 protocol.
use serde::Deserialize;
use std::{fmt, future::Future, time::Duration};
use zbus::{fdo, names::OwnedUniqueName, proxy::MethodFlags, Connection, Proxy};

const SERVICE: &str = "io.github.t4t5.Owly";
const PATH: &str = "/io/github/t4t5/Owly";
const INTERFACE: &str = "io.github.t4t5.Owly.Radio1";
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeError {
    BusUnavailable,
    ServiceAbsent,
    OwnerDisappeared,
    OwnerReplaced,
    InterfaceUnavailable,
    PermissionDenied,
    Timeout,
    Cancelled,
    InvalidPayload,
    CallFailed,
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::BusUnavailable => "system bus unavailable",
            Self::ServiceAbsent => "no active Owly owner",
            Self::OwnerDisappeared => "Owly owner disappeared during probe",
            Self::OwnerReplaced => "Owly owner changed during probe",
            Self::InterfaceUnavailable => "Owly Radio1 Probe unavailable",
            Self::PermissionDenied => "permission denied",
            Self::Timeout => "probe timed out",
            Self::Cancelled => "probe cancelled",
            Self::InvalidPayload => "invalid Owly capability response",
            Self::CallFailed => "D-Bus probe failed",
        };
        f.write_str(message)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    Shared,
    Exclusive,
    ActiveMonitor,
    Concurrent,
    #[serde(other)]
    Unknown,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Exclusive => "exclusive",
            Self::ActiveMonitor => "active-monitor (exclusive)",
            Self::Concurrent => "concurrent",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Tested,
    Untested,
    Broken,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct Card {
    ibss: bool,
    ap: bool,
    active_monitor: bool,
    monitor_beside_station: bool,
    // Older Radio1 payloads omit this field; absence cannot qualify concurrent mode.
    go_beside_station: Option<bool>,
}

#[derive(Deserialize)]
struct Missing {
    id: MissingKind,
    #[serde(rename = "say")]
    _description: String,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum MissingKind {
    Hardware,
    Backend,
    Radio,
    #[serde(other)]
    Unknown,
}

// Required scalars and lists must be present. Owly emits null for inapplicable
// details. Omitted or new detail values cannot qualify a radio as compatible.
#[derive(Deserialize)]
struct Capabilities {
    hardware: bool,
    station: Option<String>,
    driver: Option<String>,
    status: Option<Status>,
    mode: Option<Mode>,
    channel: Option<u8>,
    card: Option<Card>,
    missing: Vec<Missing>,
    issues: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum HardwareAssessment {
    Unavailable,
    Untested,
    Broken,
    Blocked,
    Incomplete,
    Compatible,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Diagnostic {
    reported_hardware: bool,
    mode: Option<Mode>,
    assessment: HardwareAssessment,
    issue_count: usize,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let assessment = match self.assessment {
            HardwareAssessment::Unavailable => {
                "hardware unavailable, unsupported or untested under current policy"
            }
            HardwareAssessment::Untested => "untested hardware",
            HardwareAssessment::Broken => "known incompatible hardware",
            HardwareAssessment::Blocked => "hardware, backend or radio requirements unmet",
            HardwareAssessment::Incomplete => "incomplete or unknown capability report",
            HardwareAssessment::Compatible => "reported compatible",
        };
        write!(
            f,
            "{assessment}, hardware_reported={}, mode={}, issues={}, acquire_permission=unverified, runtime=unverified, airdrop_service=unverified",
            self.reported_hardware,
            self.mode.map_or("unknown", Mode::label),
            self.issue_count
        )
    }
}

fn decode(payload: &str) -> Result<Diagnostic, ProbeError> {
    use HardwareAssessment::*;
    if payload.len() > 64 * 1024 {
        return Err(ProbeError::InvalidPayload);
    }
    let caps: Capabilities =
        serde_json::from_str(payload).map_err(|_| ProbeError::InvalidPayload)?;
    let mode_supported = match (&caps.card, caps.mode) {
        (Some(card), Some(Mode::Shared)) => Some(card.monitor_beside_station),
        (Some(card), Some(Mode::Exclusive)) => Some(card.ibss || card.ap),
        (Some(card), Some(Mode::ActiveMonitor)) => Some(card.active_monitor),
        (Some(card), Some(Mode::Concurrent)) => card.go_beside_station,
        _ => None,
    };
    let assessment = match (caps.hardware, caps.status) {
        (true, Some(Status::Untested)) => Untested,
        (true, Some(Status::Broken)) => Broken,
        (false, _) if caps.missing.iter().any(|m| m.id == MissingKind::Hardware) => Unavailable,
        _ if caps.missing.iter().any(|m| m.id == MissingKind::Unknown) => Incomplete,
        _ if !caps.missing.is_empty() || mode_supported == Some(false) => Blocked,
        (true, Some(Status::Tested))
            if mode_supported == Some(true)
                && matches!(caps.channel, Some(6 | 44 | 149))
                && caps.station.is_some_and(|value| !value.is_empty())
                && caps.driver.is_some_and(|value| !value.is_empty()) =>
        {
            Compatible
        }
        _ => Incomplete,
    };
    Ok(Diagnostic {
        reported_hardware: caps.hardware,
        mode: caps.mode,
        assessment,
        issue_count: caps.issues.len(),
    })
}

pub async fn probe_system(shutdown: impl Future<Output = ()>) -> Result<Diagnostic, ProbeError> {
    probe(Connection::system(), shutdown, TIMEOUT).await
}

// The connection is owned only by this future. A timeout or shutdown drops it
// along with the in-flight call. No polling task or connection is kept by us.
async fn probe(
    connect: impl Future<Output = zbus::Result<Connection>>,
    shutdown: impl Future<Output = ()>,
    budget: Duration,
) -> Result<Diagnostic, ProbeError> {
    tokio::select! {
        biased;
        _ = shutdown => Err(ProbeError::Cancelled),
        result = tokio::time::timeout(budget, async {
            let conn = connect.await.map_err(|err| match call_error(err) {
                ProbeError::PermissionDenied => ProbeError::PermissionDenied,
                _ => ProbeError::BusUnavailable,
            })?;
            probe_owner(&conn).await
        }) => result.unwrap_or(Err(ProbeError::Timeout)),
    }
}

async fn owner(bus: &fdo::DBusProxy<'_>) -> Result<OwnedUniqueName, ProbeError> {
    let name = zbus::names::BusName::try_from(SERVICE).map_err(|_| ProbeError::CallFailed)?;
    bus.get_name_owner(name)
        .await
        .map_err(|err| call_error(err.into()))
}

async fn probe_owner(conn: &Connection) -> Result<Diagnostic, ProbeError> {
    let bus = fdo::DBusProxy::new(conn).await.map_err(call_error)?;
    let current = owner(&bus).await?;
    let proxy: Proxy<'_> = zbus::proxy::Builder::new(conn)
        .destination(current.inner().clone())
        .map_err(call_error)?
        .path(PATH)
        .map_err(call_error)?
        .interface(INTERFACE)
        .map_err(call_error)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(call_error)?;
    let reply = proxy
        .call_with_flags::<_, _, String>("Probe", MethodFlags::NoAutoStart.into(), &())
        .await;
    match owner(&bus).await {
        Ok(latest) if latest != current => return Err(ProbeError::OwnerReplaced),
        Err(ProbeError::ServiceAbsent) => return Err(ProbeError::OwnerDisappeared),
        Err(err) => return Err(err),
        Ok(_) => {}
    }
    decode(
        &reply
            .map_err(call_error)?
            .ok_or(ProbeError::InvalidPayload)?,
    )
}

fn call_error(error: zbus::Error) -> ProbeError {
    use fdo::Error as Fdo;
    match Fdo::from(error) {
        Fdo::NameHasNoOwner(_) | Fdo::ServiceUnknown(_) => ProbeError::ServiceAbsent,
        Fdo::UnknownInterface(_)
        | Fdo::UnknownMethod(_)
        | Fdo::UnknownObject(_)
        | Fdo::ZBus(zbus::Error::InterfaceNotFound) => ProbeError::InterfaceUnavailable,
        Fdo::AccessDenied(_) | Fdo::AuthFailed(_) | Fdo::InteractiveAuthorizationRequired(_) => {
            ProbeError::PermissionDenied
        }
        Fdo::Disconnected(_)
        | Fdo::NoServer(_)
        | Fdo::NoNetwork(_)
        | Fdo::IOError(_)
        | Fdo::ZBus(
            zbus::Error::InputOutput(_) | zbus::Error::Address(_) | zbus::Error::Connection(..),
        ) => ProbeError::BusUnavailable,
        Fdo::NoReply(_) | Fdo::Timeout(_) | Fdo::TimedOut(_) => ProbeError::Timeout,
        Fdo::ZBus(zbus::Error::Variant(_) | zbus::Error::InvalidReply) => {
            ProbeError::InvalidPayload
        }
        _ => ProbeError::CallFailed,
    }
}

#[cfg(all(test, unix))]
mod tests;
