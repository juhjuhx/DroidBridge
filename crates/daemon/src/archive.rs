//! Package a folder returned by the native picker, using bounded streaming I/O.
use bridge_core::{BridgeError, SourceKind, Spool, TransferSource};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::app::App;

struct Entry {
    path: PathBuf,
    name: String,
    directory: bool,
    size: u64,
}

fn contents(root: &Path) -> Result<(Vec<Entry>, u64), BridgeError> {
    let mut entries = Vec::new();
    let mut pending = vec![root.to_owned()];
    let mut budget = 128u64;
    while let Some(parent) = pending.pop() {
        for child in std::fs::read_dir(parent)? {
            let child = child?;
            let path = child.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if !meta.is_dir() && !meta.is_file() {
                return Err(BridgeError::Protocol("資料夾含符號連結或特殊檔案".into()));
            }
            let relative = path.strip_prefix(root).map_err(|_| BridgeError::InvalidFilename)?;
            let segments = relative.iter().map(|part| {
                part.to_str().filter(|name| !name.contains(['\\', ':']) && !name.chars().any(char::is_control))
                    .ok_or(BridgeError::InvalidFilename)
            }).collect::<Result<Vec<_>, _>>()?;
            let name = segments.join("/");
            let size = if meta.is_dir() { 0 } else { meta.len() };
            budget = budget.checked_add(size).and_then(|n| n.checked_add(name.len() as u64 * 2 + 512))
                .ok_or(BridgeError::QuotaExceeded)?;
            if meta.is_dir() { pending.push(path.clone()); }
            entries.push(Entry {path, name, directory: meta.is_dir(), size});
            if entries.len() > 100_000 { return Err(BridgeError::QuotaExceeded); }
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((entries, budget))
}

pub(crate) fn register_folder(app: &App, selected: &Path) -> Result<String, BridgeError> {
    let root = selected.canonicalize()?;
    let folder_name = root.file_name().and_then(|name| name.to_str()).ok_or(BridgeError::InvalidFilename)?;
    let (entries, budget) = contents(&root)?;
    let reservation = app.storage.reserve(budget)?;
    let temp = tempfile::NamedTempFile::new_in(&app.config.share_dir)?;
    let (file, temp_path) = temp.into_parts();
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let zip_error = |err: zip::result::ZipError| BridgeError::Protocol(err.to_string());
    for entry in entries {
        if entry.path.canonicalize()? != entry.path { return Err(BridgeError::InvalidFilename); }
        if entry.directory {
            writer.add_directory(entry.name, options).map_err(zip_error)?;
        } else {
            writer.start_file(entry.name, options.large_file(entry.size >= u32::MAX as u64)).map_err(zip_error)?;
            let source = File::open(entry.path)?;
            if !source.metadata()?.is_file() { return Err(BridgeError::InvalidFilename); }
            let written = std::io::copy(&mut source.take(entry.size.saturating_add(1)), &mut writer)?;
            if written != entry.size { return Err(BridgeError::Protocol("建立 ZIP 期間來源檔案大小已變更".into())); }
        }
    }
    let file = writer.finish().map_err(zip_error)?;
    let size = file.metadata()?.len();
    drop(file);
    let saved = Spool::new(app.config.share_dir.clone()).publish(&temp_path, &format!("{folder_name}.zip"))?;
    let mut source = TransferSource::new(bridge_core::source::path_name(&saved), size, SourceKind::BrowserStaged,
        Some(saved), true, app.settings().visible_seconds.max(300), None);
    source.reservation = Some(reservation);
    Ok(app.sources.register(source))
}
