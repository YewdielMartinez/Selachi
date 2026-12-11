//! The API Runner panel: discovered `.http` / `.rest` / Postman collection files, one row per
//! request with a run button, environment selector, editable variables (masked secrets), the
//! response (status with its class color, time, size, collapsible headers, JSON tree or plain
//! body), "copy as curl" and the masked local history.
//!
//! Zero frames at rest: the only animations are the two disclosures and the JSON tree, and they
//! request frames only while they run.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, ClipboardItem, Pixels, Context, IntoElement, ParentElement,
    Render, Rgba, SharedString, Styled, Subscription, Task, Window, div, px,
};
use http_core::{
    AssertOutcome, ClientOptions, CodeFormat, Dynamic, History, HistoryEntry, ResponseView, Resolver,
    TokenCache, build_request_with, evaluate_all, execute, to_curl,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::Theme;
use ui_kit::{EmptyState, RowMenu, RowMenus, Select, SelectEvent, SelectOption};

use crate::import::{import_into, import_paths};
use crate::launch::{take_launch, take_scratch};
use crate::state::{
    Doc, HttpState, Outcome, RunView, SCRATCH_LABEL, discover_files, is_http_path, request_at_line,
};

/// Where an import comes from.
pub(crate) enum Import {
    /// Several files and/or folders (Bruno collections).
    Paths(Vec<PathBuf>),
    Text(String),
}

pub(crate) mod editor;
mod history;
mod requests;
mod toolbar;
mod variables;

use self::editor::AuthEditor;
use self::toolbar::JsonBody;
use self::variables::VarRow;

/// Panel id stored in `layout.*_panel`.
pub const PANEL_ID: &str = "http";
/// Response body bytes rendered as a tree / text before truncating the view (the run cap is 10 MB).
const DISPLAY_LIMIT: usize = 1024 * 1024;
/// Height of the request list before it scrolls.
const REQUESTS_MAX_H: f32 = 190.0;
/// Width of the method column of a request row.
const METHOD_COL: f32 = 52.0;

/// Registers as `http`.
pub struct HttpPanelProvider;

impl PanelProvider for HttpPanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "API".into()
    }

    fn icon(&self) -> Icon {
        Icon::Link
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[
            PanelZone::Right,
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
        ]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        cx.new(|cx| HttpPanel::new(ctx, cx)).into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<HttpPanel>() else {
            return false;
        };
        panel.update(cx, |panel, cx| panel.retarget(ctx.clone(), cx));
        true
    }
}

fn project_root(ctx: &PanelCtx) -> Option<PathBuf> {
    ctx.project_root.clone().or_else(|| ctx.cwd.clone())
}

pub struct HttpPanel {
    pub(crate) ctx: PanelCtx,
    pub(crate) state: HttpState,
    file_select: gpui::Entity<Select>,
    env_select: gpui::Entity<Select>,
    json_body: gpui::Entity<JsonBody>,
    task: Option<Task<()>>,
    toggled_at: Option<Instant>,
    /// Where the history lives (`None` when the data directory is unavailable, e.g. tests).
    data_dir: Option<PathBuf>,
    /// Right-click / "..." menus of the request rows and the history rows.
    menus: RowMenus,
    /// Editable variables of the active environment and of the document globals.
    env_rows: Vec<VarRow>,
    global_rows: Vec<VarRow>,
    var_subs: Vec<Subscription>,
    /// Auth and assertion fields of the selected request (built while the section is open).
    editor: Option<AuthEditor>,
    /// OAuth2 tokens, in memory only, until they expire.
    tokens: Arc<TokenCache>,
    /// The "Copiar como…" menu and the bounds of its button.
    copy_menu: RowMenu,
    copy_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    _subs: Vec<Subscription>,
}

impl HttpPanel {
    pub(crate) fn new(ctx: PanelCtx, cx: &mut Context<Self>) -> Self {
        let data_dir = store::paths::app_data_dir().ok();
        Self::build(ctx, data_dir, cx)
    }

    /// Same panel with an explicit history directory (tests, portable data, the demo).
    pub fn with_data_dir(ctx: PanelCtx, data_dir: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        Self::build(ctx, data_dir, cx)
    }

    fn build(ctx: PanelCtx, data_dir: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        ui_kit::init(cx);
        let theme = ctx.theme;
        let file_select = cx.new(|cx| {
            Select::new("http-file", theme, cx)
                .placeholder("Archivo .http")
                .max_w(280.0)
        });
        let env_select = cx.new(|cx| {
            Select::new("http-env", theme, cx)
                .placeholder("Sin entornos")
                .max_w(180.0)
        });
        let json_body = cx.new(|cx| JsonBody::new(theme, String::new(), cx));
        let subs = vec![
            cx.subscribe(&file_select, |this, select, event: &SelectEvent, cx| {
                if matches!(event, SelectEvent::Changed(_)) {
                    let value = select.read(cx).value().cloned();
                    this.choose_file(value, cx);
                }
            }),
            cx.subscribe(&env_select, |this, select, event: &SelectEvent, cx| {
                if matches!(event, SelectEvent::Changed(_)) {
                    let value = select.read(cx).value().cloned();
                    this.choose_env(value, cx);
                }
            }),
        ];
        let mut state = HttpState::default();
        state.set_root(project_root(&ctx));
        if let Some(dir) = &data_dir {
            state.set_history(History::open(dir).entries().to_vec());
        }
        let mut panel = Self {
            ctx,
            state,
            file_select,
            env_select,
            json_body,
            task: None,
            toggled_at: None,
            data_dir,
            menus: RowMenus::new(),
            env_rows: Vec::new(),
            global_rows: Vec::new(),
            var_subs: Vec::new(),
            editor: None,
            tokens: Arc::new(TokenCache::new()),
            copy_menu: RowMenu::new(),
            copy_bounds: Rc::new(Cell::new(None)),
            _subs: subs,
        };
        panel.rescan(cx);
        panel
    }

    fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        self.ctx = ctx;
        if self.state.set_root(project_root(&self.ctx)) {
            self.rescan(cx);
        }
        cx.notify();
    }

    /// Lists the project's `.http` / `.rest` files and loads the current one (or the first). A
    /// chat draft in memory is kept (it is an option of the file selector until another file is
    /// picked).
    fn rescan(&mut self, cx: &mut Context<Self>) {
        let root = self.state.root().map(Path::to_path_buf);
        let files = root.as_deref().map(discover_files).unwrap_or_default();
        self.state.set_files(files);
        self.rebuild_file_options(cx);

        if self.state.doc().is_some_and(|doc| doc.scratch) {
            self.rebuild_var_rows(cx);
            cx.notify();
            return;
        }

        let current = self.state.doc().map(|doc| doc.path.clone());
        let files = self.state.files().to_vec();
        let next = current
            .filter(|path| files.contains(path))
            .or_else(|| files.first().cloned());
        match next {
            Some(path) => self.load_path(path, None, cx),
            None => {
                self.rebuild_var_rows(cx);
                cx.notify()
            }
        }
    }

    /// The file selector's options: the chat draft (when there is one) plus the discovered files.
    fn rebuild_file_options(&mut self, cx: &mut Context<Self>) {
        let root = self.state.root().map(Path::to_path_buf);
        let scratch = self.state.doc().is_some_and(|doc| doc.scratch);
        let mut options = Vec::new();
        if scratch {
            options.push(SelectOption::new(SCRATCH_LABEL, SCRATCH_LABEL));
        }
        options.extend(self.state.files().iter().map(|path| {
            SelectOption::new(
                path.to_string_lossy().into_owned(),
                file_label(path, root.as_deref()),
            )
        }));
        let selected = if scratch {
            Some(SCRATCH_LABEL.to_string())
        } else {
            self.state
                .doc()
                .map(|doc| doc.path.to_string_lossy().into_owned())
        };
        self.file_select.update(cx, |select, cx| {
            select.set_options(options, cx);
            if let Some(value) = &selected {
                select.select_value(value, cx);
            }
        });
    }

    fn choose_file(&mut self, value: Option<SharedString>, cx: &mut Context<Self>) {
        let Some(value) = value else {
            return;
        };
        if value.as_ref() == SCRATCH_LABEL {
            return;
        }
        self.load_path(PathBuf::from(value.as_ref()), None, cx);
    }

    fn choose_env(&mut self, value: Option<SharedString>, cx: &mut Context<Self>) {
        if let Some(value) = value {
            self.state.set_env(Some(value.to_string()));
            self.state.set_notice(None);
            self.rebuild_var_rows(cx);
            cx.notify();
        }
    }

    /// Reads `path`, updates the environment selector and, when `line` is given, selects and runs the
    /// request at that line.
    fn load_path(&mut self, path: PathBuf, line: Option<usize>, cx: &mut Context<Self>) {
        let doc = Doc::load(&path);
        let envs = doc.envs.clone();
        let active = envs.active.clone();
        let options: Vec<SelectOption> = envs
            .list
            .iter()
            .map(|env| SelectOption::new(env.name.clone(), env.name.clone()))
            .collect();
        self.env_select.update(cx, |select, cx| {
            select.set_options(options, cx);
            if let Some(active) = &active {
                select.select_value(active, cx);
            }
        });
        self.state.set_doc(doc);
        let selected = path.to_string_lossy().into_owned();
        self.file_select
            .update(cx, |select, cx| select.select_value(&selected, cx));
        self.rebuild_var_rows(cx);
        if let (Some(line), Some(doc)) = (line, self.state.doc())
            && let Some(index) = request_at_line(&doc.http, line)
        {
            self.state.select(index);
            self.run_index(index, cx);
        }
        cx.notify();
    }

    /// Loads a request from the chat as an in-memory draft ("Borrador del chat"). Nothing is
    /// written and nothing is run: the request is selected, ready for "Ejecutar".
    fn load_scratch(&mut self, request: http_core::Request, cx: &mut Context<Self>) {
        let root = self.state.root().map(Path::to_path_buf);
        let doc = Doc::scratch(request, root.as_deref());
        let envs = doc.envs.clone();
        let active = envs.active.clone();
        let options: Vec<SelectOption> = envs
            .list
            .iter()
            .map(|env| SelectOption::new(env.name.clone(), env.name.clone()))
            .collect();
        self.env_select.update(cx, |select, cx| {
            select.set_options(options, cx);
            if let Some(active) = &active {
                select.select_value(active, cx);
            }
        });
        self.state.set_doc(doc);
        self.rebuild_file_options(cx);
        self.rebuild_var_rows(cx);
        self.state.set_notice(Some(
            "Borrador del chat cargado. Pulsa Ejecutar.".to_string(),
        ));
        cx.notify();
    }

    /// The palette's one-shot request (run the request under a viewer line).
    fn consume_launch(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = take_scratch(cx) {
            self.load_scratch(request, cx);
            return;
        }
        if let Some(launch) = take_launch(cx) {
            self.load_path(launch.file, Some(launch.line), cx);
        }
    }

    /// Runs the request at `index` on a background thread and records the result in the history.
    fn run_index(&mut self, index: usize, cx: &mut Context<Self>) {
        self.apply_edits_to_memory(cx);
        let Some(doc) = self.state.doc().cloned() else {
            return;
        };
        let Some(request) = doc.requests().get(index).cloned() else {
            return;
        };
        let env_vars = match self
            .state
            .env_name()
            .and_then(|name| doc.envs.list.iter().find(|env| env.name == name))
        {
            Some(env) => env.vars.clone(),
            None => doc.envs.active_vars().to_vec(),
        };
        let resolver = Resolver::new(&doc.http.globals, &env_vars, &request.vars);
        let dynamic = Dynamic::now();
        let mut prepared = build_request_with(&request, &resolver, &dynamic);
        // OAuth2 client credentials: only when the request carries no Authorization of its own. The
        // settings are resolved here; the token is fetched on the worker and never stored in
        // `prepared` (which feeds the response pane, "copy as" and the history).
        let has_auth = prepared
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
        let oauth = request
            .oauth2
            .as_ref()
            .filter(|_| !has_auth)
            .map(|config| config.map(|text| resolver.substitute_with(text, &dynamic)));
        if oauth.is_some() {
            prepared.headers.push((
                "Authorization".to_string(),
                "Bearer <token OAuth2>".to_string(),
            ));
        }
        let tokens = self.tokens.clone();
        let assert_sources: Vec<String> = request.asserts.clone();
        let assert_resolved: Vec<String> = assert_sources
            .iter()
            .map(|text| resolver.substitute_with(text, &dynamic))
            .collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = self.state.begin_run(index, cancel.clone());
        let options = ClientOptions::default();
        let file = doc.path.clone();
        let file_name = (!doc.scratch)
            .then(|| file.file_name().map(|n| n.to_string_lossy().into_owned()))
            .flatten();
        let name = Some(request.display_name());
        let mut task_prepared = prepared.clone();
        if oauth.is_some() {
            task_prepared.headers.pop();
        }
        let display_prepared = prepared;
        let json_body = self.json_body.clone();
        let data_dir = self.data_dir.clone();

        self.task = Some(cx.spawn(async move |this, cx| {
            let (outcome, asserts, history) = cx
                .background_executor()
                .spawn(async move {
                    let mut wire = task_prepared.clone();
                    let token = match &oauth {
                        Some(config) => tokens.apply(&mut wire, config, &options, &cancel),
                        None => Ok(()),
                    };
                    let outcome = match token {
                        Err(message) => Outcome::Err(message),
                        Ok(()) => match execute(&wire, &options, &cancel) {
                            Ok(result) => Outcome::Ok(result),
                            Err(error) => Outcome::Err(error.to_string()),
                        },
                    };
                    drop(wire);
                    let asserts = check_asserts(&assert_sources, &assert_resolved, &outcome);
                    let entry =
                        history_entry(&task_prepared, &name, file_name.as_deref(), &outcome);
                    let entries = match &data_dir {
                        Some(dir) => {
                            let mut history = History::open(dir);
                            let _ = history.record(entry);
                            history.entries().to_vec()
                        }
                        None => Vec::new(),
                    };
                    (outcome, asserts, entries)
                })
                .await;

            let json = match &outcome {
                Outcome::Ok(result) if result.is_json() && result.body.len() <= DISPLAY_LIMIT => {
                    Some(result.body_text())
                }
                _ => None,
            };
            let run = RunView {
                request: index,
                prepared: display_prepared,
                outcome,
                asserts,
            };
            let _ = this.update(cx, |panel, cx| {
                if panel.state.finish_run(generation, run, history) {
                    if let Some(text) = json {
                        json_body.update(cx, |body, cx| body.set(text, cx));
                    }
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.state.cancel_run();
        cx.notify();
    }

    /// "Copiar como…": the last request as code, with the same resolved values as "Copiar curl".
    pub(crate) fn copy_as(&mut self, format: CodeFormat, cx: &mut Context<Self>) {
        let Some(code) = self.state.run().map(|run| format.generate(&run.prepared)) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        self.state.set_notice(Some(format!(
            "Código {} copiado al portapapeles.",
            format.label()
        )));
        cx.notify();
    }

    fn copy_curl(&mut self, cx: &mut Context<Self>) {
        let Some(curl) = self.state.run().map(|run| to_curl(&run.prepared)) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(curl));
        self.state
            .set_notice(Some("curl copiado al portapapeles.".to_string()));
        cx.notify();
    }

    /// "Importar" / "Carpeta": the native picker (several files, or a folder of Bruno requests);
    /// what is chosen is converted and written as `.http`.
    fn pick_import(&mut self, directories: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: !directories,
            directories,
            multiple: !directories,
            prompt: Some("Importar".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(picked))) = rx.await
                && !picked.is_empty()
            {
                this.update(cx, |panel, cx| panel.start_import(Import::Paths(picked), cx))
                    .ok();
            }
        })
        .detach();
    }

    /// "Pegar": imports a curl command or collection JSON from the clipboard.
    fn import_clipboard(&mut self, cx: &mut Context<Self>) {
        match cx.read_from_clipboard().and_then(|item| item.text()) {
            Some(text) => self.start_import(Import::Text(text), cx),
            None => {
                self.state
                    .set_notice(Some("El portapapeles no tiene texto que importar.".into()));
                cx.notify();
            }
        }
    }

    /// Converts and writes on the background executor, then lists, selects and reports.
    pub(crate) fn start_import(&mut self, source: Import, cx: &mut Context<Self>) {
        let Some(root) = self.state.root().map(Path::to_path_buf) else {
            return;
        };
        self.state.set_notice(Some("Importando…".to_string()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let task_root = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    match source {
                        Import::Paths(paths) => import_paths(&task_root, &paths),
                        Import::Text(text) => import_into(&task_root, &text),
                    }
                })
                .await;
            let _ = this.update(cx, |panel, cx| match result {
                Ok(outcome) => {
                    let files = discover_files(&root);
                    panel.state.set_files(files);
                    panel.rebuild_file_options(cx);
                    panel.load_path(outcome.path.clone(), None, cx);
                    panel.state.set_notice(Some(outcome.message(&root)));
                    cx.notify();
                }
                Err(message) => {
                    panel.state.set_notice(Some(message));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn empty_note(theme: &Theme, text: impl Into<SharedString>) -> AnyElement {
        EmptyState::new(theme, text)
            .padding_y(8.0)
            .into_any_element()
    }
}

impl Render for HttpPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.consume_launch(cx);
        self.sync_editor(cx);
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let compact = self.ctx.width_class == WidthClass::Compact;
        let pad = if compact { 10.0 } else { 14.0 };

        let body: AnyElement = if self.state.root().is_none() {
            Self::empty_note(
                &theme,
                "Abre un proyecto para ver sus archivos .http y .rest.",
            )
        } else {
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(self.toolbar(&theme, compact, cx))
                .child(self.requests(&theme, cx))
                .child(self.editor_section(&theme, cx))
                .child(self.variables_section(&theme, cx))
                .child(self.response(&theme, cx))
                .child(self.history(&theme, cx))
                .into_any_element()
        };

        let mut col = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(pad))
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.text)
            .child(self.header(&theme, cx))
            .child(body);
        if let Some(notice) = self.state.notice() {
            col = col.child(Self::empty_note(&theme, notice.to_string()));
        }
        col
    }
}

/// Short label of a discovered file: relative to the project when possible.
fn file_label(path: &Path, root: Option<&Path>) -> String {
    match root.and_then(|root| path.strip_prefix(root).ok()) {
        Some(relative) => relative.to_string_lossy().replace('\\', "/"),
        None => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned()),
    }
}

fn method_color(theme: &Theme, method: &str) -> Rgba {
    match method {
        "GET" | "HEAD" => theme.colors.success,
        "POST" => theme.colors.info,
        "PUT" | "PATCH" => theme.colors.warning,
        "DELETE" => theme.colors.error,
        _ => theme.colors.muted,
    }
}

fn status_color(theme: &Theme, status: u16) -> Rgba {
    match status {
        200..=299 => theme.colors.success,
        300..=399 => theme.colors.info,
        400..=499 => theme.colors.warning,
        _ => theme.colors.error,
    }
}

/// `1,2 kB` style size: bytes under 1 kB, then kB / MB with one decimal.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kb = bytes as f64 / 1024.0;
    if kb < 1024.0 {
        return format!("{kb:.1} kB");
    }
    format!("{:.1} MB", kb / 1024.0)
}

/// Checks the request's assertions against a received response. The shown text is the one written
/// in the file; the checked text has its `{{variables}}` resolved. No response, no verdicts.
fn check_asserts(sources: &[String], resolved: &[String], outcome: &Outcome) -> Vec<AssertOutcome> {
    let Outcome::Ok(result) = outcome else {
        return Vec::new();
    };
    let view = ResponseView {
        status: result.status,
        headers: &result.headers,
        body: &result.body,
        elapsed_ms: result.elapsed.as_millis() as u64,
    };
    let mut out = evaluate_all(resolved, &view);
    for (verdict, shown) in out.iter_mut().zip(sources) {
        verdict.source = shown.clone();
    }
    out
}

/// Builds the history entry of an outcome (the history masks it on write).
fn history_entry(
    prepared: &http_core::PreparedRequest,
    name: &Option<String>,
    file: Option<&str>,
    outcome: &Outcome,
) -> HistoryEntry {
    let (status, size, elapsed_ms, response_headers, error) = match outcome {
        Outcome::Ok(result) => (
            Some(result.status),
            result.size(),
            result.elapsed.as_millis() as u64,
            result.headers.clone(),
            None,
        ),
        Outcome::Err(message) => (None, 0, 0, Vec::new(), Some(message.clone())),
    };
    HistoryEntry {
        timestamp: HistoryEntry::now(),
        method: prepared.method.clone(),
        url: prepared.url.clone(),
        name: name.clone(),
        file: file.map(str::to_string),
        status,
        elapsed_ms,
        size,
        error,
        request_headers: prepared.headers.clone(),
        response_headers,
    }
}

/// Whether `path` is an API runner file (palette guard).
pub fn accepts_path(path: &Path) -> bool {
    is_http_path(path)
}
