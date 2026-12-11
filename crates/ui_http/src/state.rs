//! The panel's state machine, without GPUI: the project, the discovered `.http` / Postman
//! collection files, the loaded document, the active environment, the selected request, the last
//! response and the run history.
//!
//! File discovery and "which request is under this line" are pure and unit-tested; the panel itself
//! only paints what is here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use http_core::{Environments, HistoryEntry, HttpFile, HttpResult, PreparedRequest, Var};

/// Label of the in-memory request loaded from the chat ("Probar en API"). It is never a file.
pub const SCRATCH_LABEL: &str = "Borrador del chat";
/// Extensions the panel opens.
pub const EXTENSIONS: [&str; 2] = ["http", "rest"];
/// Maximum files discovered under a project.
pub const MAX_FILES: usize = 200;
/// Maximum folder depth walked when looking for `.http` files.
pub const MAX_DEPTH: usize = 3;
/// Bytes read to tell a Postman collection from any other JSON.
const COLLECTION_PROBE: usize = 8 * 1024;

/// Whether `path` is an API runner file: `.http` / `.rest`, a `*.postman_collection.json`, or any
/// `.json` whose first kilobytes have the collection shape.
pub fn is_http_path(path: &Path) -> bool {
    if http_core::is_postman_env_path(path) {
        return false;
    }
    if let Some(ext) = path.extension().and_then(std::ffi::OsStr::to_str)
        && EXTENSIONS
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    {
        return true;
    }
    let name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if !name.ends_with(".json") {
        return false;
    }
    if name.ends_with(".postman_collection.json") {
        return true;
    }
    looks_like_collection_file(path)
}

fn looks_like_collection_file(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buffer = [0u8; COLLECTION_PROBE];
    let Ok(read) = file.read(&mut buffer) else {
        return false;
    };
    http_core::looks_like_collection_prefix(&buffer[..read])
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
    /// `true` when the file is a Postman collection (globals are saved back into it).
    pub postman: bool,
    /// `true` when the document is a chat draft that lives only in memory (never written to disk).
    pub scratch: bool,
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
        let (http, postman) = match http_core::parse_collection(&text) {
            Some(file) => (file, true),
            None => (http_core::parse(&text), false),
        };
        let envs = http_core::load_project_environments(path.parent().unwrap_or(Path::new(".")), None);
        Self {
            path: path.to_path_buf(),
            text,
            http,
            envs,
            read_error,
            postman,
            scratch: false,
        }
    }

    /// A one-request document that is not a file: the chat's "Probar en API" fills it. Its
    /// environments are the project's, so `{{vars}}` in the request still resolve.
    pub fn scratch(request: http_core::Request, root: Option<&Path>) -> Self {
        let envs = root
            .map(|root| http_core::load_project_environments(root, None))
            .unwrap_or_default();
        Self {
            path: PathBuf::from(SCRATCH_LABEL),
            text: String::new(),
            http: HttpFile {
                globals: Vec::new(),
                requests: vec![request],
            },
            envs,
            read_error: None,
            postman: false,
            scratch: true,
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
    /// The request's `# @assert` lines checked against the response (empty without any).
    pub asserts: Vec<http_core::AssertOutcome>,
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
    editor_open: bool,
    doc_rev: u64,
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

    /// The selected environment (falling back to the document's default).
    pub fn active_env(&self) -> Option<&http_core::Environment> {
        let doc = self.doc.as_ref()?;
        self.env_name
            .as_deref()
            .and_then(|name| doc.envs.list.iter().find(|env| env.name == name))
            .or_else(|| doc.envs.active_env())
    }

    /// Variables of the selected environment.
    pub fn env_vars(&self) -> Vec<Var> {
        self.active_env().map(|env| env.vars.clone()).unwrap_or_default()
    }

    /// Replaces the variables of `env_name` in memory (after they were written to disk).
    pub fn replace_env_vars(&mut self, env_name: &str, vars: Vec<Var>) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let mut envs = doc.envs.clone();
        if let Some(env) = envs.list.iter_mut().find(|env| env.name == env_name) {
            env.vars = vars;
        } else {
            return;
        }
        let mut next = Doc {
            path: doc.path.clone(),
            text: doc.text.clone(),
            http: doc.http.clone(),
            envs,
            read_error: doc.read_error.clone(),
            postman: doc.postman,
            scratch: doc.scratch,
        };
        next.envs.active = Some(env_name.to_string());
        self.doc = Some(Arc::new(next));
    }

    /// Replaces the document globals in memory (after they were written to disk).
    pub fn replace_globals(&mut self, vars: Vec<Var>) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let mut http = doc.http.clone();
        http.globals = vars;
        let next = Doc {
            path: doc.path.clone(),
            text: doc.text.clone(),
            http,
            envs: doc.envs.clone(),
            read_error: doc.read_error.clone(),
            postman: doc.postman,
            scratch: doc.scratch,
        };
        self.doc = Some(Arc::new(next));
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

    /// Whether the "Autenticación y aserciones" section is open.
    pub fn editor_open(&self) -> bool {
        self.editor_open
    }

    pub fn toggle_editor(&mut self) {
        self.editor_open = !self.editor_open;
    }

    /// Changes every time a different document is installed (not on in-place refreshes), so the
    /// editor fields are rebuilt only when the request they show may have changed.
    pub fn doc_rev(&self) -> u64 {
        self.doc_rev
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
        self.doc_rev += 1;
        self.env_name = doc.envs.active.clone();
        self.selected = (!doc.requests().is_empty()).then_some(0);
        self.run = None;
        self.running = None;
        self.cancel = None;
        self.doc = Some(Arc::new(doc));
    }

    /// Swaps in a re-read copy of the current file after an edit, keeping the selection, the
    /// environment and the last response.
    pub fn refresh_doc(&mut self, doc: Doc) {
        let count = doc.requests().len();
        self.doc = Some(Arc::new(doc));
        if self.selected.is_some_and(|index| index >= count) {
            self.selected = (count > 0).then_some(0);
        }
    }

    /// Changes one request of an in-memory document (a chat draft has no file to edit).
    pub fn update_request(&mut self, index: usize, edit: impl FnOnce(&mut http_core::Request)) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let mut http = doc.http.clone();
        let Some(request) = http.requests.get_mut(index) else {
            return;
        };
        edit(request);
        let next = Doc {
            path: doc.path.clone(),
            text: doc.text.clone(),
            http,
            envs: doc.envs.clone(),
            read_error: doc.read_error.clone(),
            postman: doc.postman,
            scratch: doc.scratch,
        };
        self.doc = Some(Arc::new(next));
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
        assert!(is_http_path(Path::new("C:/a/demo.postman_collection.json")));
        assert!(!is_http_path(Path::new("C:/a/dev.postman_environment.json")));
    }

    #[test]
    fn any_json_with_the_collection_shape_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let collection = dir.path().join("api.json");
        std::fs::write(
            &collection,
            r#"{"info":{"schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},"item":[]}"#,
        )
        .unwrap();
        let other = dir.path().join("package.json");
        std::fs::write(&other, r#"{"name":"x","version":"1.0.0"}"#).unwrap();
        assert!(is_http_path(&collection));
        assert!(!is_http_path(&other));
    }

    #[test]
    fn discovery_lists_collections_and_skips_environment_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("demo.postman_collection.json"),
            r#"{"info":{"schema":"collection"},"item":[]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("dev.postman_environment.json"),
            r#"{"name":"dev","values":[]}"#,
        )
        .unwrap();
        let files = discover_files(dir.path());
        let names: Vec<String> = files
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["demo.postman_collection.json".to_string()]);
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

    #[test]
    fn a_scratch_document_is_one_in_memory_request_ready_to_run() {
        let request =
            http_core::from_curl("curl -X POST https://x/items -H 'X-Trace: 1' -d '{\"a\":1}'")
                .unwrap();
        let doc = Doc::scratch(request, None);
        assert!(doc.scratch);
        assert_eq!(doc.path, PathBuf::from(SCRATCH_LABEL));
        assert!(doc.text.is_empty());
        assert_eq!(doc.requests().len(), 1);
        assert_eq!(doc.requests()[0].method, "POST");

        let mut state = HttpState::default();
        state.set_doc(doc);
        assert_eq!(state.selected(), Some(0));
        assert!(state.doc().unwrap().scratch);
    }
    #[test]
    fn refreshing_keeps_the_selection_and_a_new_document_bumps_the_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.http");
        std::fs::write(&path, "GET http://x

### b
POST http://y
").unwrap();
        let mut state = HttpState::default();
        state.set_doc(Doc::load(&path));
        let rev = state.doc_rev();
        state.select(1);
        std::fs::write(&path, "GET http://x
# @assert status == 200

### b
POST http://y
").unwrap();
        state.refresh_doc(Doc::load(&path));
        assert_eq!(state.selected(), Some(1));
        assert_eq!(state.doc_rev(), rev);
        assert_eq!(state.doc().unwrap().requests()[0].asserts.len(), 1);
        state.set_doc(Doc::load(&path));
        assert_eq!(state.doc_rev(), rev + 1);
        // A file that lost requests clamps the selection.
        state.select(1);
        std::fs::write(&path, "GET http://x
").unwrap();
        state.refresh_doc(Doc::load(&path));
        assert_eq!(state.selected(), Some(0));
    }

    #[test]
    fn a_draft_request_is_edited_in_memory() {
        let request = http_core::from_curl("curl https://x/items").unwrap();
        let mut state = HttpState::default();
        state.set_doc(Doc::scratch(request, None));
        state.update_request(0, |request| request.asserts.push("status == 200".into()));
        assert_eq!(state.doc().unwrap().requests()[0].asserts, vec!["status == 200"]);
        state.update_request(9, |_| panic!("no such request"));
    }
}
