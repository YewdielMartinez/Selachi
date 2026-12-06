//! The panel's state machine, without GPUI: the project, the discovered `.http` files, the loaded
//! document, the active environment, the selected request, the last response and the run history.
//!
//! File discovery and "which request is under this line" are pure and unit-tested; the panel itself
//! only paints what is here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use http_core::{Environments, HistoryEntry, HttpFile, HttpResult, PreparedRequest};

/// Extensions the panel opens.
pub const EXTENSIONS: [&str; 2] = ["http", "rest"];
/// Maximum files discovered under a project.
pub const MAX_FILES: usize = 200;
/// Maximum folder depth walked when looking for `.http` files.
pub const MAX_DEPTH: usize = 3;

/// Whether `path` is an API runner file.
pub fn is_http_path(path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| {
            EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

/// Finds `.http` / `.rest` files under `root` (skipping build and dependency folders).
pub fn discover_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(root, 0, &mut out);
    out.sort();
    out.truncate(MAX_FILES);
    out
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            if matches!(
                name.as_str(),
                ".git" | "target" | "node_modules" | "dist" | "build" | ".next" | "vendor"
            ) {
                continue;
            }
            folders.push(path);
        } else if is_http_path(&path) {
            out.push(path);
        }
        if out.len() >= MAX_FILES {
            return;
        }
    }
    for folder in folders {
        walk(&folder, depth + 1, out);
    }
}

/// The request that contains `line` (0-based): the last one whose method line is at or above it.
pub fn request_at_line(file: &HttpFile, line: usize) -> Option<usize> {
    if file.requests.is_empty() {
        return None;
    }
    let mut chosen = 0;
    for (index, request) in file.requests.iter().enumerate() {
        if request.line <= line {
            chosen = index;
        } else {
            break;
        }
    }
    Some(chosen)
}

/// One loaded file.
pub struct Doc {
    pub path: PathBuf,
    pub text: String,
    pub http: HttpFile,
    pub envs: Environments,
    pub read_error: Option<String>,
}

impl Doc {
    pub fn load(path: &Path) -> Self {
        let (text, read_error) = match std::fs::read_to_string(path) {
            Ok(text) => (text, None),
            Err(error) => (
                String::new(),
                Some(format!("No se pudo leer el archivo: {error}")),
            ),
        };
        let http = http_core::parse(&text);
        let envs = http_core::load_environments(path.parent().unwrap_or(Path::new(".")), None);
        Self {
            path: path.to_path_buf(),
            text,
            http,
            envs,
            read_error,
        }
    }

    pub fn requests(&self) -> &[http_core::Request] {
        &self.http.requests
    }
}

/// The result of one run, kept for the response pane.
pub enum Outcome {
    Ok(HttpResult),
    Err(String),
}

pub struct RunView {
    pub request: usize,
    pub prepared: PreparedRequest,
    pub outcome: Outcome,
}

impl RunView {
    pub fn status(&self) -> Option<u16> {
        match &self.outcome {
            Outcome::Ok(result) => Some(result.status),
            Outcome::Err(_) => None,
        }
    }
}

#[derive(Default)]
pub struct HttpState {
    root: Option<PathBuf>,
    files: Vec<PathBuf>,
    doc: Option<Arc<Doc>>,
    env_name: Option<String>,
    selected: Option<usize>,
    run: Option<RunView>,
    history: Vec<HistoryEntry>,
    history_open: bool,
    headers_open: bool,
    running: Option<usize>,
    cancel: Option<Arc<AtomicBool>>,
    generation: u64,
    notice: Option<String>,
}

impl HttpState {
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn doc(&self) -> Option<&Arc<Doc>> {
        self.doc.as_ref()
    }

    pub fn env_name(&self) -> Option<&str> {
        self.env_name.as_deref()
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn run(&self) -> Option<&RunView> {
        self.run.as_ref()
    }

    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    pub fn history_open(&self) -> bool {
        self.history_open
    }

    pub fn headers_open(&self) -> bool {
        self.headers_open
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn running_request(&self) -> Option<usize> {
        self.running
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Points the panel at `root`. `true` when it changed (the caller rescans).
    pub fn set_root(&mut self, root: Option<PathBuf>) -> bool {
        if self.root == root {
            return false;
        }
        self.root = root;
        self.files.clear();
        self.doc = None;
        self.env_name = None;
        self.selected = None;
        self.run = None;
        self.running = None;
        self.cancel = None;
        self.notice = None;
        true
    }

    pub fn set_files(&mut self, files: Vec<PathBuf>) {
        self.files = files;
    }

    /// Installs a loaded document. Keeps the file's environment selection when possible.
    pub fn set_doc(&mut self, doc: Doc) {
        self.env_name = doc.envs.active.clone();
        self.selected = (!doc.requests().is_empty()).then_some(0);
        self.run = None;
        self.running = None;
        self.cancel = None;
        self.doc = Some(Arc::new(doc));
    }

    pub fn set_env(&mut self, name: Option<String>) {
        self.env_name = name;
        self.run = None;
    }

    pub fn select(&mut self, index: usize) {
        if self
            .doc
            .as_ref()
            .is_some_and(|doc| index < doc.requests().len())
        {
            self.selected = Some(index);
        }
    }

    /// Marks `index` as running and returns the generation that owns the result.
    pub fn begin_run(&mut self, index: usize, cancel: Arc<AtomicBool>) -> u64 {
        self.generation += 1;
        self.running = Some(index);
        self.cancel = Some(cancel);
        self.run = None;
        self.notice = None;
        self.generation
    }

    /// Stores a finished run unless a newer one (or a cancellation) replaced it.
    pub fn finish_run(
        &mut self,
        generation: u64,
        run: RunView,
        history: Vec<HistoryEntry>,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        self.running = None;
        self.cancel = None;
        self.run = Some(run);
        self.history = history;
        true
    }

    /// Asks the worker to stop; the result still arrives as [`Outcome::Err`] "cancelada".
    pub fn cancel_run(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn set_history(&mut self, history: Vec<HistoryEntry>) {
        self.history = history;
    }

    pub fn toggle_history(&mut self) {
        self.history_open = !self.history_open;
    }

    pub fn toggle_headers(&mut self) {
        self.headers_open = !self.headers_open;
    }

    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_core::parse;

    #[test]
    fn only_http_and_rest_paths_are_accepted() {
        assert!(is_http_path(Path::new("C:/a/api.http")));
        assert!(is_http_path(Path::new("C:/a/api.REST")));
        assert!(!is_http_path(Path::new("C:/a/api.txt")));
        assert!(!is_http_path(Path::new("C:/a/http")));
    }

    #[test]
    fn discovery_finds_nested_files_and_skips_target() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("src").join("api");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("root.http"), "").unwrap();
        std::fs::write(nested.join("main.rest"), "").unwrap();
        std::fs::write(nested.join("notes.txt"), "").unwrap();
        std::fs::write(dir.path().join("target").join("ignored.http"), "").unwrap();

        let files = discover_files(dir.path());
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["root.http".to_string(), "main.rest".to_string()]
        );
    }

    #[test]
    fn the_line_selects_the_last_request_at_or_above_it() {
        let file = parse(
            "# @name a\nGET http://x/a\n\n### b\n# @name b\nGET http://x/b\n\n### c\nGET http://x/c\n",
        );
        assert_eq!(request_at_line(&file, 0), Some(0));
        assert_eq!(request_at_line(&file, 1), Some(0));
        assert_eq!(request_at_line(&file, 5), Some(1));
        assert_eq!(request_at_line(&file, 8), Some(2));
        assert_eq!(request_at_line(&parse(""), 0), None);
    }

    #[test]
    fn a_document_selects_its_first_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.http");
        std::fs::write(&path, "GET http://x\n\n### second\nPOST http://y\n").unwrap();
        let doc = Doc::load(&path);
        assert_eq!(doc.requests().len(), 2);
        let mut state = HttpState::default();
        state.set_doc(doc);
        assert_eq!(state.selected(), Some(0));
    }
}
