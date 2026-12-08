//! Per-session decisions and a bounded view of the existing terminal JSONL journal.
use crate::app::PendingConsent;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const HISTORY_LIMIT: usize = 200;
const JOURNAL_WINDOW: u64 = 4 * 1024 * 1024;

pub(crate) struct ConsentState {
    pending: HashMap<String, (PendingConsent, oneshot::Sender<bool>, CancellationToken)>,
    committing: HashSet<String>,
    history: VecDeque<PendingConsent>,
    path: PathBuf,
    error: Option<String>,
}

impl ConsentState {
    pub fn open(path: PathBuf) -> Self {
        let mut state = Self {
            pending: HashMap::new(),
            committing: HashSet::new(),
            history: VecDeque::new(),
            path,
            error: None,
        };
        if let Err(error) = state.load() {
            state.report(error);
        }
        state
    }

    fn report(&mut self, error: io::Error) {
        tracing::error!(%error, "consent history I/O failed");
        self.error = Some(error.to_string());
    }

    fn load(&mut self) -> io::Result<()> {
        let mut file = match File::open(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        let end = file.metadata()?.len();
        let start = end.saturating_sub(JOURNAL_WINDOW);
        file.seek(SeekFrom::Start(start.saturating_sub(1)))?;
        let mut bytes = Vec::new();
        file.take(JOURNAL_WINDOW + 1).read_to_end(&mut bytes)?;
        let mut lines = bytes.split(|b| *b == b'\n');
        if start > 0 {
            lines.next();
        }
        for line in lines.filter(|line| !line.is_empty()) {
            match serde_json::from_slice::<PendingConsent>(line) {
                Ok(row) if row.decision != "pending" => self.remember(row),
                Ok(_) => (),
                Err(error) => self.report(io::Error::new(io::ErrorKind::InvalidData, error)),
            }
        }
        Ok(())
    }

    fn remember(&mut self, row: PendingConsent) {
        self.history.retain(|old| old.session_id != row.session_id);
        if self.history.len() == HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back(row);
    }

    pub fn insert(
        &mut self,
        row: PendingConsent,
        tx: oneshot::Sender<bool>,
    ) -> Option<CancellationToken> {
        if self.committing.contains(&row.session_id)
            || self.pending.contains_key(&row.session_id)
            || self
                .history
                .iter()
                .any(|old| old.session_id == row.session_id)
        {
            return None;
        }
        let completed = CancellationToken::new();
        self.pending
            .insert(row.session_id.clone(), (row, tx, completed.clone()));
        Some(completed)
    }

    pub fn claim(
        &mut self,
        id: &str,
        requested: &str,
        now: u64,
    ) -> Option<(PendingConsent, oneshot::Sender<bool>, PathBuf)> {
        let (mut row, tx, completed) = self.pending.remove(id)?;
        completed.cancel();
        row.decision = if now >= row.expires_at {
            "timeout"
        } else if tx.is_closed() {
            "cancelled"
        } else {
            requested
        }
        .into();
        self.committing.insert(id.to_owned());
        Some((row, tx, self.path.clone()))
    }

    pub fn record(
        &mut self,
        mut row: PendingConsent,
        write: io::Result<()>,
    ) -> (PendingConsent, Option<String>) {
        self.committing.remove(&row.session_id);
        let failure = write.err().map(|error| {
            let message = error.to_string();
            self.report(error);
            row.decision = "cancelled".into();
            message
        });
        self.remember(row.clone());
        (row, failure)
    }

    pub fn snapshot(&self) -> Value {
        let pending: Vec<_> = self.pending.values().map(|(offer, _, _)| offer).collect();
        json!({"pending": pending, "history": self.history, "historyError": self.error})
    }
}

/// Called outside the state lock and the async executor.
pub(crate) fn append(path: &std::path::Path, row: &PendingConsent) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(row)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > JOURNAL_WINDOW {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "consent record exceeds journal read window",
        ));
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    bridge_core::storage::try_lock_file(&lock).map_err(io::Error::from)?;
    let mut journal = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)?;
    let end = journal.metadata()?.len();
    if end + bytes.len() as u64 <= JOURNAL_WINDOW * 2 {
        return journal.write_all(&bytes);
    }
    // Keep complete recent JSONL records, then atomically publish the new journal.
    let mut tail = Vec::new();
    journal.seek(SeekFrom::Start(end.saturating_sub(JOURNAL_WINDOW + 1)))?;
    journal.take(JOURNAL_WINDOW + 1).read_to_end(&mut tail)?;
    let offset = tail
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(tail.len(), |n| n + 1);
    let mut compact = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    compact.write_all(&tail[offset..])?;
    compact.write_all(&bytes)?;
    compact.persist(&path)?;
    Ok(())
}
