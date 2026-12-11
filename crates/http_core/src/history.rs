//! The local run log.
//!
//! One JSON array under the Selachi data directory (`http-history.json`), newest first, capped at
//! [`HISTORY_CAP`] entries. Before anything is written, `Authorization` (and the other credential
//! headers) are replaced with [`secrets_core::MASK`] and [`secrets_core::redact`] runs over what is
//! left, so a token is never persisted by accident.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Entries kept on disk.
pub const HISTORY_CAP: usize = 100;
/// File name inside the data directory.
pub const HISTORY_FILE: &str = "http-history.json";

/// One recorded run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Unix seconds.
    pub timestamp: i64,
    pub method: String,
    pub url: String,
    pub name: Option<String>,
    pub file: Option<String>,
    pub status: Option<u16>,
    pub elapsed_ms: u64,
    pub size: u64,
    pub error: Option<String>,
    #[serde(default)]
    pub request_headers: Vec<(String, String)>,
    #[serde(default)]
    pub response_headers: Vec<(String, String)>,
}

impl HistoryEntry {
    pub fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

/// `dir/http-history.json`.
pub fn history_path(dir: &Path) -> PathBuf {
    dir.join(HISTORY_FILE)
}

/// The history of one data directory. Loaded once; [`record`](Self::record) appends and rewrites.
#[derive(Debug, Clone)]
pub struct History {
    path: PathBuf,
    entries: Vec<HistoryEntry>,
}

impl History {
    /// Opens (or starts) the history of `dir`. Missing or unreadable files give an empty list.
    pub fn open(dir: &Path) -> Self {
        Self::from_path(history_path(dir))
    }

    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let entries = load_entries(&path);
        Self { path, entries }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Masks the entry, puts it first, trims to [`HISTORY_CAP`] and writes the file.
    pub fn record(&mut self, mut entry: HistoryEntry) -> io::Result<()> {
        mask_entry(&mut entry);
        self.entries.insert(0, entry);
        self.entries.truncate(HISTORY_CAP);
        self.save()
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.entries.clear();
        self.save()
    }

    /// Re-reads the file (for a panel that was not the writer).
    pub fn reload(&mut self) {
        self.entries = load_entries(&self.path);
    }

    fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(&self.entries).map_err(io::Error::other)?;
        std::fs::write(&self.path, json)
    }
}

fn load_entries(path: &Path) -> Vec<HistoryEntry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries: Vec<HistoryEntry> = serde_json::from_str(&text).unwrap_or_default();
    entries.truncate(HISTORY_CAP);
    entries
}

fn mask_entry(entry: &mut HistoryEntry) {
    entry.url = secrets_core::redact(&entry.url);
    entry.name = entry.name.as_deref().map(secrets_core::redact);
    entry.error = entry.error.as_deref().map(secrets_core::redact);
    mask_headers(&mut entry.request_headers);
    mask_headers(&mut entry.response_headers);
}

fn mask_headers(headers: &mut [(String, String)]) {
    for (name, value) in headers {
        if is_credential_header(name) {
            *value = secrets_core::MASK.to_string();
        } else {
            *value = secrets_core::redact(value);
        }
    }
}

/// Headers whose value is always hidden in the history.
pub fn is_credential_header(name: &str) -> bool {
    const CREDENTIAL: [&str; 8] = [
        "authorization",
        "proxy-authorization",
        "cookie",
        "set-cookie",
        "x-api-key",
        "api-key",
        "apikey",
        "x-auth-token",
    ];
    CREDENTIAL
        .iter()
        .any(|credential| name.eq_ignore_ascii_case(credential))
}
