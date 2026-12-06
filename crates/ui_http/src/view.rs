//! The API Runner panel: discovered `.http` / `.rest` files, one row per request with a run button,
//! environment selector, the response (status with its class color, time, size, collapsible headers,
//! JSON tree or plain body), "copy as curl" and the masked local history.
//!
//! Zero frames at rest: the only animations are the two disclosures and the JSON tree, and they
//! request frames only while they run.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClickEvent, ClipboardItem, Context, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, Rgba, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, div, px,
};
use http_core::{
    ClientOptions, Dynamic, History, HistoryEntry, HttpResult, Resolver, build_request_with,
    execute, to_curl,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::{Radius, Theme};
use ui_kit::{
    Button, ButtonSize, Disclosure, EmptyState, IconButton, JsonViewer, MenuItem, ReflowList,
    RowMenus, ScrollArea, Select, SelectEvent, SelectOption, Spinner,
};

use crate::launch::take_launch;
use crate::state::{
    Doc, HttpState, Outcome, RunView, discover_files, is_http_path, request_at_line,
};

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

/// The JSON tree of the last response, with its own expansion state so a click re-renders only it.
struct JsonBody {
    theme: Theme,
    text: SharedString,
    expanded: HashSet<SharedString>,
}

impl JsonBody {
    fn new(theme: Theme, text: String, _cx: &mut Context<Self>) -> Self {
        let mut expanded = HashSet::new();
        expanded.insert(SharedString::new_static("$"));
        Self {
            theme,
            text: text.into(),
            expanded,
        }
    }

    fn set(&mut self, text: String, cx: &mut Context<Self>) {
        if self.text.as_ref() != text {
            self.text = text.into();
            self.expanded.clear();
            self.expanded.insert(SharedString::new_static("$"));
            cx.notify();
        }
    }
}

impl Render for JsonBody {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        JsonViewer::parse("http-json", &self.theme, self.text.as_ref())
            .expanded(self.expanded.clone())
            .on_toggle(move |path, open, _, cx| {
                entity.update(cx, |body, cx| {
                    if open {
                        body.expanded.insert(path);
                    } else {
                        body.expanded.remove(&path);
                    }
                    cx.notify();
                });
            })
            .w_full()
    }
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

    /// Lists the project's `.http` / `.rest` files and loads the current one (or the first).
    fn rescan(&mut self, cx: &mut Context<Self>) {
        let root = self.state.root().map(Path::to_path_buf);
        let files = root.as_deref().map(discover_files).unwrap_or_default();
        self.state.set_files(files.clone());

        let options: Vec<SelectOption> = files
            .iter()
            .map(|path| {
                SelectOption::new(
                    path.to_string_lossy().into_owned(),
                    file_label(path, root.as_deref()),
                )
            })
            .collect();
        self.file_select
            .update(cx, |select, cx| select.set_options(options, cx));

        let current = self.state.doc().map(|doc| doc.path.clone());
        let next = current
            .filter(|path| files.contains(path))
            .or_else(|| files.first().cloned());
        match next {
            Some(path) => self.load_path(path, None, cx),
            None => cx.notify(),
        }
    }

    fn choose_file(&mut self, value: Option<SharedString>, cx: &mut Context<Self>) {
        let Some(value) = value else {
            return;
        };
        self.load_path(PathBuf::from(value.as_ref()), None, cx);
    }

    fn choose_env(&mut self, value: Option<SharedString>, cx: &mut Context<Self>) {
        if let Some(value) = value {
            self.state.set_env(Some(value.to_string()));
            self.state.set_notice(None);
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
        if let (Some(line), Some(doc)) = (line, self.state.doc())
            && let Some(index) = request_at_line(&doc.http, line)
        {
            self.state.select(index);
            self.run_index(index, cx);
        }
        cx.notify();
    }

    /// Runs the request at `index` on a background thread and records the result in the history.
    fn run_index(&mut self, index: usize, cx: &mut Context<Self>) {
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
        let prepared = build_request_with(&request, &resolver, &Dynamic::now());
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = self.state.begin_run(index, cancel.clone());
        let options = ClientOptions::default();
        let file = doc.path.clone();
        let file_name = file.file_name().map(|n| n.to_string_lossy().into_owned());
        let name = Some(request.display_name());
        let task_prepared = prepared.clone();
        let display_prepared = prepared;
        let json_body = self.json_body.clone();
        let data_dir = self.data_dir.clone();

        self.task = Some(cx.spawn(async move |this, cx| {
            let (outcome, history) = cx
                .background_executor()
                .spawn(async move {
                    let outcome = match execute(&task_prepared, &options, &cancel) {
                        Ok(result) => Outcome::Ok(result),
                        Err(error) => Outcome::Err(error.to_string()),
                    };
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
                    (outcome, entries)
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

    fn copy_curl(&mut self, cx: &mut Context<Self>) {
        let Some(curl) = self.state.run().map(|run| to_curl(&run.prepared)) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(curl));
        self.state
            .set_notice(Some("curl copiado al portapapeles.".to_string()));
        cx.notify();
    }

    /// The palette's one-shot request (run the request under a viewer line).
    fn consume_launch(&mut self, cx: &mut Context<Self>) {
        if let Some(launch) = take_launch(cx) {
            self.load_path(launch.file, Some(launch.line), cx);
        }
    }

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .min_w(px(0.))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_md))
                    .font_weight(FontWeight::MEDIUM)
                    .child("API"),
            )
            .child(div().flex_1().min_w(px(0.)).child(self.file_select.clone()))
            .child(
                IconButton::new("http-refresh", theme, Icon::History)
                    .size(28.0)
                    .icon_size(14.0)
                    .disabled(self.state.is_running())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.rescan(cx))),
            )
            .text_color(c.text)
            .into_any_element()
    }

    fn toolbar(&self, theme: &Theme, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let ty = theme.typography;
        let c = theme.colors;
        let running = self.state.is_running();
        let action: AnyElement = if running {
            Button::ghost("http-cancel", theme, "Cancelar")
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)))
                .into_any_element()
        } else {
            Button::primary("http-run", theme, "Ejecutar")
                .size(ButtonSize::Sm)
                .disabled(self.state.selected().is_none())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(index) = this.state.selected() {
                        this.run_index(index, cx);
                    }
                }))
                .into_any_element()
        };
        let label = div()
            .flex_none()
            .whitespace_nowrap()
            .text_size(px(ty.ui_size_xs))
            .text_color(c.muted)
            .child("Entorno");
        if compact {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .min_w(px(0.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .min_w(px(0.))
                        .child(label)
                        .child(div().flex_1().min_w(px(0.)).child(self.env_select.clone())),
                )
                .child(div().flex().flex_row().child(action))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w(px(0.))
                .child(label)
                .child(div().flex_1().min_w(px(0.)).child(self.env_select.clone()))
                .child(action)
                .into_any_element()
        }
    }

    fn empty_note(theme: &Theme, text: impl Into<SharedString>) -> AnyElement {
        EmptyState::new(theme, text)
            .padding_y(8.0)
            .into_any_element()
    }

    fn requests(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let Some(doc) = self.state.doc() else {
            return Self::empty_note(
                theme,
                "Abre un archivo .http o .rest del proyecto para lanzar sus peticiones.",
            );
        };
        if doc.requests().is_empty() {
            let text = doc.read_error.clone().unwrap_or_else(|| {
                "El archivo no tiene peticiones. Usa «GET url» y separa con «###».".to_string()
            });
            return Self::empty_note(theme, text);
        }
        let running = self.state.running_request();
        let rows = doc.requests().iter().enumerate().map(|(index, request)| {
            let selected = self.state.selected() == Some(index);
            let is_running = running == Some(index);
            let id = format!("http-req-{index}");
            let name = request.display_name();
            let method = request.method.clone();
            let url = request.url.clone();
            let method_color = method_color(theme, &method);
            let menu = self.menus.get(format!("http-req-{index}"));
            let mut row = div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .py(px(4.))
                .rounded(px(Radius::CHIP))
                .cursor_pointer();
            if selected {
                row = row.bg(theme.selected_fill());
            }
            row = row
                .hover(move |style| style.bg(c.surface_2))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.state.select(index);
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(METHOD_COL))
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(method_color)
                        .child(method),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.text)
                        .child(name),
                )
                .child(
                    IconButton::new(
                        SharedString::from(format!("http-play-{index}")),
                        theme,
                        Icon::Play,
                    )
                    .size(24.0)
                    .icon_size(12.0)
                    .disabled(self.state.is_running())
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.state.select(index);
                            this.run_index(index, cx);
                        },
                    )),
                );
            if is_running {
                row = row.child(Spinner::new(c.accent));
            }
            row = row.child(menu.more_button(format!("http-req-{index}"), theme));
            let (view, copy_url, copy_name) = (cx.entity(), url, request.display_name());
            let running_now = self.state.is_running();
            let items = vec![
                MenuItem::action("run", "Ejecutar")
                    .icon(Icon::Play)
                    .disabled(running_now)
                    .on_select(move |_, cx| {
                        view.update(cx, |this, cx| {
                            this.state.select(index);
                            this.run_index(index, cx);
                        });
                    }),
                MenuItem::separator(),
                MenuItem::action("copy-url", "Copiar URL")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                    }),
                MenuItem::action("copy-name", "Copiar nombre")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_name.clone()));
                    }),
            ];
            menu.wrap(format!("ctx-http-req-{index}"), theme, items, row)
        });
        ScrollArea::new("http-requests", theme)
            .flex_col()
            .gap(px(1.))
            .max_h(px(REQUESTS_MAX_H))
            .children(rows)
            .into_any_element()
    }

    fn header_row(headers: &[(String, String)], theme: &Theme) -> AnyElement {
        let ty = theme.typography;
        let c = theme.colors;
        let rows = headers.iter().map(|(name, value)| {
            div()
                .flex()
                .flex_row()
                .gap(px(4.))
                .min_w(px(0.))
                .py(px(1.))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format!("{name}:")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.text)
                        .child(value.clone()),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .children(rows)
            .into_any_element()
    }

    fn body_text(result: &HttpResult, theme: &Theme) -> AnyElement {
        let ty = theme.typography;
        let c = theme.colors;
        let text = result.body_text();
        let truncated = text.len() > DISPLAY_LIMIT;
        let shown = if truncated {
            let mut end = DISPLAY_LIMIT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            format!(
                "{}\n\n(vista truncada a {}; la respuesta completa tiene {})",
                &text[..end],
                format_bytes(DISPLAY_LIMIT as u64),
                format_bytes(result.size())
            )
        } else {
            text
        };
        ScrollArea::new("http-body-text", theme)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p(px(8.))
            .font_family(ty.mono_family)
            .text_size(px(ty.ui_size_xs))
            .text_color(c.text)
            .child(shown)
            .into_any_element()
    }

    fn response(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        if let Some(index) = self.state.running_request() {
            let label = self
                .state
                .doc()
                .and_then(|doc| doc.requests().get(index).map(|r| r.display_name()))
                .unwrap_or_else(|| "la petición".to_string());
            return div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .p(px(8.))
                .child(Spinner::new(c.accent))
                .child(Self::empty_note(theme, format!("Ejecutando {label}…")))
                .into_any_element();
        }
        let Some(run) = self.state.run() else {
            return Self::empty_note(theme, "Elige una petición y pulsa ▶ para ver su respuesta.");
        };

        let status = run.status();
        let (status_text, status_color) = match status {
            Some(code) => (code.to_string(), status_color(theme, code)),
            None => ("error".to_string(), c.error),
        };
        let mut meta = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .min_w(px(0.))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(Radius::CHIP))
                    .bg(c.surface_2)
                    .text_size(px(ty.ui_size_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(status_color)
                    .child(status_text),
            );
        if let Outcome::Ok(result) = &run.outcome {
            meta = meta
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format!("{} ms", result.elapsed.as_millis())),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format_bytes(result.size())),
                );
        }
        meta = meta.child(div().flex_1().min_w(px(0.))).child(
            Button::ghost("http-curl", theme, "Copiar curl")
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_curl(cx))),
        );

        let mut card = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_1)
            .border_1()
            .border_color(c.outline_soft)
            .child(meta);

        match &run.outcome {
            Outcome::Err(message) => {
                card = card.child(
                    ScrollArea::new("http-error", theme)
                        .flex_1()
                        .min_h_0()
                        .p(px(6.))
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.error)
                        .child(message.clone()),
                );
            }
            Outcome::Ok(result) => {
                let headers_id = "http-headers";
                let this = cx.entity().downgrade();
                card = card.child(
                    Disclosure::new(
                        headers_id,
                        theme,
                        format!("Cabeceras · {}", result.headers.len()),
                        self.state.headers_open(),
                    )
                    .toggled_at(self.toggled_at)
                    .on_toggle(move |_open, _, cx| {
                        let _ = this.update(cx, |panel, cx| {
                            panel.state.toggle_headers();
                            panel.toggled_at = Some(Instant::now());
                            cx.notify();
                        });
                    })
                    .body(Self::header_row(&result.headers, theme)),
                );
                let json_shown = result.is_json() && result.body.len() <= DISPLAY_LIMIT;
                let body: AnyElement = if json_shown {
                    ScrollArea::new("http-json-scroll", theme)
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .child(self.json_body.clone())
                        .into_any_element()
                } else {
                    Self::body_text(result, theme)
                };
                card = card.child(body);
            }
        }
        card.into_any_element()
    }

    fn history(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        if self.state.history().is_empty() {
            return div().into_any_element();
        }
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let rows = self.state.history().iter().map(|entry| {
            let (status_text, color) = match entry.status {
                Some(code) => (code.to_string(), status_color(theme, code)),
                None => ("error".to_string(), c.error),
            };
            // A stable key per entry (new entries come in on top; same-second repeats get a count).
            let base = format!("{}-{}-{}", entry.timestamp, entry.method, entry.url);
            let n = seen.entry(base.clone()).or_insert(0);
            let key = format!("hist-{base}-{n}");
            *n += 1;
            let (copy_url, copy_both) =
                (entry.url.clone(), format!("{} {}", entry.method, entry.url));
            let items = vec![
                MenuItem::action("copy-url", "Copiar URL")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                    }),
                MenuItem::action("copy-line", "Copiar método y URL")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_both.clone()));
                    }),
            ];
            let line = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w(px(0.))
                .py(px(2.))
                .child(
                    div()
                        .w(px(34.))
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(color)
                        .child(status_text),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(entry.method.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.text)
                        .child(entry.url.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(format!("{} ms", entry.elapsed_ms)),
                );
            let el = self
                .menus
                .get(key.clone())
                .wrap(format!("ctx-{key}"), theme, items, line);
            (key, el)
        });
        let this = cx.entity().downgrade();
        Disclosure::new(
            "http-history",
            theme,
            format!("Historial · {}", self.state.history().len()),
            self.state.history_open(),
        )
        .toggled_at(self.toggled_at)
        .on_toggle(move |_open, _, cx| {
            let _ = this.update(cx, |panel, cx| {
                panel.state.toggle_history();
                panel.toggled_at = Some(Instant::now());
                cx.notify();
            });
        })
        .body(
            ReflowList::new("http-history-list")
                .w_full()
                .gap(px(1.))
                .items(rows),
        )
        .into_any_element()
    }
}

impl Render for HttpPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.consume_launch(cx);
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
