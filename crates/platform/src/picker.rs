//! Desktop selection returns paths granted by the OS dialog. The HTTP caller
//! supplies no paths. Mobile shells continue to own their native pickers.
use bridge_core::BridgeError;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
pub fn share_helper() -> PathBuf {
    std::env::var_os("DROPMOBILE_SHARE_HELPER").map(PathBuf::from).unwrap_or_else(|| {
        std::env::current_exe().ok().and_then(|exe|
            exe.parent()?.parent().map(|bundle| bundle.join("Resources/DropBridgeShareHelper"))
        ).unwrap_or_default()
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub async fn choose_files(folder: bool) -> Result<Vec<PathBuf>, BridgeError> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = tokio::process::Command::new(share_helper());
        command.arg(if folder { "--pick-folder" } else { "--pick-files" });
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = tokio::process::Command::new("powershell.exe");
        command.env("DROPBRIDGE_PICK_FOLDER", if folder { "1" } else { "0" });
        command.args(["-NoProfile", "-STA", "-Command", r#"
            $ErrorActionPreference = 'Stop'
            [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
            Add-Type -AssemblyName System.Windows.Forms
            if ($env:DROPBRIDGE_PICK_FOLDER -eq '1') {
                $dialog = New-Object System.Windows.Forms.FolderBrowserDialog
                try {
                    if ($dialog.ShowDialog() -eq 'OK') { ConvertTo-Json -Compress -InputObject @($dialog.SelectedPath) }
                    else { '[]' }
                } finally { $dialog.Dispose() }
                exit
            }
            $dialog = New-Object System.Windows.Forms.OpenFileDialog
            $dialog.Multiselect = $true
            try {
                if ($dialog.ShowDialog() -eq 'OK') { ConvertTo-Json -Compress -InputObject @($dialog.FileNames) }
                else { '[]' }
            } finally { $dialog.Dispose() }
        "#]);
        command
    };
    let output = command.kill_on_drop(true).output().await?;
    if !output.status.success() {
        return Err(BridgeError::Protocol(format!("file picker exited with {}", output.status)));
    }
    serde_json::from_slice(&output.stdout).map_err(|err| BridgeError::Protocol(err.to_string()))
}


#[cfg(target_os = "linux")]
pub async fn choose_files(folder: bool) -> Result<Vec<PathBuf>, BridgeError> {
    use std::os::unix::ffi::OsStringExt;
    let mut command = tokio::process::Command::new("zenity");
    command.arg("--file-selection");
    if folder { command.arg("--directory"); }
    let output = command.kill_on_drop(true).output().await?;
    if output.status.code() == Some(1) { return Ok(Vec::new()); }
    if !output.status.success() { return Err(BridgeError::Protocol("無法開啟 Linux 檔案選擇器".into())); }
    let bytes = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    Ok(vec![std::ffi::OsString::from_vec(bytes.to_vec()).into()])
}

pub fn available() -> bool {
    #[cfg(target_os = "macos")]
    { share_helper().is_file() }
    #[cfg(target_os = "windows")]
    { true }
    #[cfg(target_os = "linux")]
    { std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join("zenity").is_file())) }
}
