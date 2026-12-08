use bridge_core::BridgeError;
#[cfg(not(target_os = "windows"))]
use std::{future::Future, path::PathBuf};

#[cfg(target_os = "windows")]
mod windows;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareOutcome {
    HandedOff,
    Cancelled,
}

pub fn available() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::picker::share_helper().is_file()
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
pub async fn share(
    files: Vec<PathBuf>,
    shutdown: impl Future<Output = ()>,
) -> Result<ShareOutcome, BridgeError> {
    let mut helper = tokio::process::Command::new(crate::picker::share_helper())
        .args(files)
        .kill_on_drop(true)
        .spawn()?;
    tokio::select! {
        biased;
        result = helper.wait() => share_outcome(result?),
        _ = shutdown => {
            helper.kill().await?;
            Ok(ShareOutcome::Cancelled)
        }
    }
}

#[cfg(target_os = "macos")]
fn share_outcome(status: std::process::ExitStatus) -> Result<ShareOutcome, BridgeError> {
    match status.code() {
        Some(0) => Ok(ShareOutcome::HandedOff),
        Some(3) => Err(BridgeError::NoRoute),
        Some(5) => Ok(ShareOutcome::Cancelled),
        Some(4) => Err(BridgeError::Protocol("系統分享未完成".into())),
        _ => Err(BridgeError::Protocol(format!(
            "分享工具結束，狀態 {status}"
        ))),
    }
}

#[cfg(target_os = "windows")]
pub use self::windows::share;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub async fn share(
    _files: Vec<PathBuf>,
    _shutdown: impl Future<Output = ()>,
) -> Result<ShareOutcome, BridgeError> {
    Err(BridgeError::NoRoute)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn share_helper_exit_contract() {
        let result = |code| share_outcome(std::process::ExitStatus::from_raw(code << 8));
        assert_eq!(result(0).unwrap(), ShareOutcome::HandedOff);
        assert_eq!(result(5).unwrap(), ShareOutcome::Cancelled);
        assert!(matches!(result(3), Err(BridgeError::NoRoute)));
        assert!(matches!(result(4), Err(BridgeError::Protocol(_))));
    }
}
