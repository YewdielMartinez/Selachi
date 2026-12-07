//! The panel: the launchers of the project in front, the suggestions its folder gives, and the
//! global ones (AWS tunnels and the like). Each row has play / stop / restart, edit and delete; a
//! small form adds or edits one. Nothing ticks: the rows repaint when the shared [`Launchers`]
//! changes, which the app shell drives from the tabs' own events.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClickEvent, Context, Entity, Focusable as _,
    FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Task, Window, div, px,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, RowStatus, WidthClass};
use theme::{Radius, Theme};
use ui_kit::{
    Button, ButtonSize, Chip, IconButton, ScrollArea, SectionLabel, StatusGlyph, TextArea,
    TextField, TextFieldEvent,
};

use crate::detect::{Suggestion, suggest, unsaved};
use crate::model::{Launcher, format_env, parse_env};
use crate::ports::PortInUse;
use crate::runs::{HostFn, LauncherAction, Launchers, LaunchersGlobal, RunState};

/// Panel id stored in `layout.*_panel`.
pub const PANEL_ID: &str = "launcher";


/// What a launcher row shows of its run: state, announced URL and port clash.
type RunRow = (RunState, Option<String>, Option<PortInUse>);
/// Registers as `launcher`.
pub struct LauncherPanelProvider {
    model: Entity<Launchers>,
    host: HostFn,
}

impl LauncherPanelProvider {
    pub fn new(model: Entity<Launchers>, host: HostFn) -> Self {
        Self { model, host }
    }

    /// The provider over the app's shared list (see [`crate::install`]).
    pub fn from_global(host: HostFn, cx: &App) -> Self {
        Self::new(cx.global::<LaunchersGlobal>().0.clone(), host)
    }
}

impl PanelProvider for LauncherPanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Lanzadores".into()
    }

    fn icon(&self) -> Icon {
        Icon::Bolt
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[
            PanelZone::Right,
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
        ]
    }

    fn build(&self, ctx: PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
        let (model, host) = (self.model.clone(), self.host.clone());
        cx.new(|cx| LauncherPanel::new(ctx, model, host, window, cx))
            .into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<LauncherPanel>() else {
            return false;
        };
        panel.update(cx, |p, cx| p.retarget(ctx.clone(), cx));
        true
    }
}

/// The project a panel context points at: its root, or the working directory.
fn project_root(ctx: &PanelCtx) -> Option<PathBuf> {
    ctx.project_root.clone().or_else(|| ctx.cwd.clone())
}

/// The add / edit form.
struct Form {
    editing: Option<u64>,
    /// Belongs to no project (only possible to turn off when there is one).
    global: bool,
    /// The project it is saved under (the panel's folder when the form opened).
    project: Option<PathBuf>,
    name: Entity<TextField>,
    command: Entity<TextField>,
    cwd: Entity<TextField>,
    env: Entity<TextArea>,
    error: Option<&'static str>,
    _subs: Vec<Subscription>,
}

pub struct LauncherPanel {
    ctx: PanelCtx,
    model: Entity<Launchers>,
    host: HostFn,
    root: Option<PathBuf>,
    /// Where the context pointed last: a request for another project does not count as a change.
    ctx_root: Option<PathBuf>,
    /// Everything the folder suggests; the ones already saved are filtered when painting.
    found: Vec<Suggestion>,
    scanning: bool,
    scan: Option<Task<()>>,
    form: Option<Form>,
    /// The row whose delete button was pressed once.
    pending_delete: Option<u64>,
    _sub: Subscription,
}

impl LauncherPanel {
    pub(crate) fn new(
        ctx: PanelCtx,
        model: Entity<Launchers>,
        host: HostFn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe_in(&model, window, |this, _, window, cx| {
            this.take_request(window, cx);
            cx.notify();
        });
        let mut panel = Self {
            root: project_root(&ctx),
            ctx_root: project_root(&ctx),
            ctx,
            model,
            host,
            found: Vec::new(),
            scanning: false,
            scan: None,
            form: None,
            pending_delete: None,
            _sub: sub,
        };
        panel.rescan(cx);
        panel.take_request(window, cx);
        panel
    }

    #[cfg(test)]
    pub(crate) fn root_for_test(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn form_open_for_test(&self) -> bool {
        self.form.is_some()
    }

    /// A request from the sidebar: show that project, with its add form when asked.
    fn take_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(req) = self.model.update(cx, |m, _| m.take_request()) else {
            return;
        };
        if self.root.as_deref() != Some(req.project.as_path()) {
            self.root = Some(req.project);
            self.found.clear();
            self.form = None;
            self.rescan(cx);
        }
        if req.form {
            self.open_form(None, window, cx);
        }
    }

    fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        let root = project_root(&ctx);
        self.ctx = ctx;
        if self.ctx_root != root {
            self.ctx_root = root.clone();
            self.root = root;
            self.found.clear();
            self.form = None;
            self.rescan(cx);
        }
        cx.notify();
    }

    /// Looks for suggestions on a background thread. A scan already running is replaced.
    fn rescan(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.scanning = false;
            return;
        };
        self.scanning = true;
        self.scan = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { suggest(&root) })
                .await;
            let _ = this.update(cx, |p, cx| {
                p.found = found;
                p.scanning = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn run(&mut self, launcher: Launcher, cx: &mut Context<Self>) {
        (self.host)(LauncherAction::Run(launcher), cx);
    }

    /// Saves the suggestion as a launcher of the project; `run` also starts it.
    fn accept(&mut self, s: Suggestion, run: bool, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let mut launcher = s.into_launcher(&root);
        match self
            .model
            .update(cx, |m, cx| m.upsert(launcher.clone(), cx))
        {
            Ok(id) => launcher.id = id,
            Err(e) => {
                log::warn!("launchers: no se pudo guardar: {e}");
                return;
            }
        }
        if run {
            self.run(launcher, cx);
        }
    }

    fn delete(&mut self, id: u64, cx: &mut Context<Self>) {
        self.pending_delete = None;
        if let Err(e) = self.model.update(cx, |m, cx| m.remove(id, cx)) {
            log::warn!("launchers: no se pudo guardar: {e}");
        }
        cx.notify();
    }

    // ------------------------------------------------------------------------------------
    // Form
    // ------------------------------------------------------------------------------------

    fn open_form(
        &mut self,
        editing: Option<Launcher>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme = self.ctx.theme;
        let field = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| TextField::new(theme, cx).placeholder(placeholder))
        };
        let name = field("Nombre (p. ej. API · watch)", cx);
        let command = cx.new(|cx| {
            TextField::new(theme, cx)
                .monospace(true)
                .placeholder("Comando (p. ej. npm run dev)")
        });
        let cwd = field("Carpeta (vacío = la del proyecto)", cx);
        let env = cx.new(|cx| {
            TextArea::area(theme, cx)
                .monospace(true)
                .lines(2, 5)
                .placeholder("Variables, una por línea: AWS_PROFILE=dev")
        });
        let mut global = self.root.is_none();
        let mut project = self.root.clone();
        if let Some(l) = &editing {
            name.update(cx, |t, cx| t.set_text(&l.name, cx));
            command.update(cx, |t, cx| t.set_text(&l.command, cx));
            if let Some(c) = &l.cwd {
                cwd.update(cx, |t, cx| t.set_text(&c.to_string_lossy(), cx));
            }
            env.update(cx, |t, cx| t.set_text(&format_env(&l.env), cx));
            global = l.project.is_none();
            project = l.project.clone().or(project);
        }
        let mut subs = Vec::new();
        for f in [&name, &command, &cwd] {
            subs.push(
                cx.subscribe_in(f, window, |this, _, ev: &TextFieldEvent, window, cx| {
                    this.on_field(ev, window, cx)
                }),
            );
        }
        subs.push(
            cx.subscribe_in(&env, window, |this, _, ev: &TextFieldEvent, window, cx| {
                this.on_field(ev, window, cx)
            }),
        );
        let focus = name.read(cx).focus_handle(cx);
        self.form = Some(Form {
            editing: editing.map(|l| l.id),
            global,
            project,
            name,
            command,
            cwd,
            env,
            error: None,
            _subs: subs,
        });
        window.focus(&focus);
        cx.notify();
    }

    fn on_field(&mut self, ev: &TextFieldEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            TextFieldEvent::Submit => self.submit(cx),
            TextFieldEvent::Cancel => {
                self.form = None;
                cx.notify();
            }
            TextFieldEvent::Changed => {
                if let Some(f) = &mut self.form
                    && f.error.take().is_some()
                {
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        let cwd = form.cwd.read(cx).text().trim().to_string();
        let launcher = Launcher {
            id: form.editing.unwrap_or(0),
            name: form.name.read(cx).text().to_string(),
            command: form.command.read(cx).text().to_string(),
            cwd: (!cwd.is_empty()).then(|| PathBuf::from(cwd)),
            env: parse_env(form.env.read(cx).text()),
            project: if form.global { None } else { form.project.clone() },
        };
        if let Some(problem) = launcher.problem() {
            if let Some(f) = &mut self.form {
                f.error = Some(problem);
            }
            cx.notify();
            return;
        }
        match self.model.update(cx, |m, cx| m.upsert(launcher, cx)) {
            Ok(_) => self.form = None,
            Err(e) => {
                log::warn!("launchers: no se pudo guardar: {e}");
                if let Some(f) = &mut self.form {
                    f.error = Some("No se pudo guardar la lista.");
                }
            }
        }
        cx.notify();
    }

    // ------------------------------------------------------------------------------------
    // Painting
    // ------------------------------------------------------------------------------------

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme.colors;
        let ty = theme.typography;
        let project = self
            .root
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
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
                    .child("Lanzadores"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(project),
            )
            .child(
                IconButton::new("launcher-rescan", theme, Icon::Update)
                    .size(24.0)
                    .tooltip("Buscar sugerencias en la carpeta")
                    .disabled(self.scanning || self.root.is_none())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.rescan(cx))),
            )
            .child(
                IconButton::new("launcher-new", theme, Icon::Plus)
                    .size(24.0)
                    .tooltip("Nuevo lanzador")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_form(None, window, cx)
                    })),
            )
    }

    fn note(theme: &Theme, text: impl Into<SharedString>) -> AnyElement {
        div()
            .text_size(px(theme.typography.ui_size_xs))
            .text_color(theme.colors.muted)
            .child(text.into())
            .into_any_element()
    }

    fn row_shell(theme: &Theme, id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
        let c = theme.colors;
        div()
            .id(id.into())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(Radius::CHIP))
            .hover(move |s| s.bg(c.surface_2))
    }

    fn labels(theme: &Theme, name: &str, command: &str, muted_name: bool) -> impl IntoElement {
        let c = theme.colors;
        let ty = theme.typography;
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(if muted_name { c.muted } else { c.text })
                    .child(name.to_string()),
            )
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_family(ty.mono_family)
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(command.to_string()),
            )
    }

    /// One saved launcher: state, name and command, and its buttons. When its output announced a
    /// local URL, a chip opens it in the browser; a port clash shows next to the name.
    fn row(
        &self,
        theme: &Theme,
        l: &Launcher,
        state: RunState,
        url: Option<&str>,
        conflict: Option<PortInUse>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let id = l.id;
        let glyph: AnyElement = match state {
            RunState::Running => StatusGlyph::new(theme, RowStatus::Working).into_any_element(),
            RunState::Idle => StatusGlyph::new(theme, RowStatus::Done).into_any_element(),
            RunState::Stopped => div().size(px(16.)).into_any_element(),
        };
        let mut row = Self::row_shell(theme, format!("launcher-row-{id}"))
            .child(div().flex_none().child(glyph))
            .child(Self::labels(theme, &l.name, &l.command, false));
        if let Some(conflict) = conflict {
            let text = match conflict.port {
                Some(port) => format!("Puerto {port} en uso"),
                None => "Puerto en uso".to_string(),
            };
            row = row.child(
                div()
                    .flex_none()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.warning)
                    .child(text),
            );
        }
        if state == RunState::Running
            && let Some(url) = url
        {
            let open = url.to_string();
            row = row.child(
                div().flex_none().child(
                    Chip::new(format!("launcher-url-{id}"), theme, url.to_string())
                        .compact(true)
                        .icon(Icon::Link)
                        .tooltip("Abrir en el navegador")
                        .on_click(move |_, _, cx| cx.open_url(&open)),
                ),
            );
        }
        if self.pending_delete == Some(id) {
            return row
                .child(
                    Button::tonal(format!("launcher-del-ok-{id}"), theme, "Borrar")
                        .size(ButtonSize::Sm)
                        .on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.delete(id, cx)),
                        ),
                )
                .child(
                    Button::ghost(format!("launcher-del-no-{id}"), theme, "No")
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.pending_delete = None;
                            cx.notify();
                        })),
                )
                .border_1()
                .border_color(c.warning)
                .into_any_element();
        }
        let launcher = l.clone();
        if state == RunState::Running {
            let for_restart = launcher.clone();
            row = row
                .child(
                    IconButton::new(format!("launcher-stop-{id}"), theme, Icon::Stop)
                        .size(24.0)
                        .tooltip("Detener (Ctrl+C)")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            (this.host)(LauncherAction::Stop(id), cx)
                        })),
                )
                .child(
                    IconButton::new(format!("launcher-restart-{id}"), theme, Icon::Update)
                        .size(24.0)
                        .tooltip("Reiniciar")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            (this.host)(LauncherAction::Restart(for_restart.clone()), cx)
                        })),
                );
        } else {
            let tip = if state == RunState::Idle {
                "Ejecutar de nuevo"
            } else {
                "Ejecutar en una pestaña nueva"
            };
            let run = launcher.clone();
            row = row.child(
                IconButton::new(format!("launcher-play-{id}"), theme, Icon::Play)
                    .size(24.0)
                    .tooltip(tip)
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.run(run.clone(), cx)),
                    ),
            );
        }
        let edit = launcher;
        row.child(
            IconButton::new(format!("launcher-edit-{id}"), theme, Icon::Edit)
                .size(24.0)
                .tooltip("Editar")
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_form(Some(edit.clone()), window, cx)
                })),
        )
        .child(
            IconButton::new(format!("launcher-del-{id}"), theme, Icon::Trash)
                .size(24.0)
                .tooltip("Borrar")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.pending_delete = Some(id);
                    cx.notify();
                })),
        )
        .into_any_element()
    }

    /// One suggestion of the folder: save it, or save it and run it.
    fn suggestion_row(
        &self,
        theme: &Theme,
        ix: usize,
        s: &Suggestion,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (save, run) = (s.clone(), s.clone());
        Self::row_shell(theme, format!("launcher-sug-{ix}"))
            .child(div().flex_none().size(px(16.)))
            .child(Self::labels(theme, &s.name, &s.command, true))
            .child(
                IconButton::new(format!("launcher-sug-run-{ix}"), theme, Icon::Play)
                    .size(24.0)
                    .tooltip("Guardar y ejecutar")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.accept(run.clone(), true, cx)
                    })),
            )
            .child(
                IconButton::new(format!("launcher-sug-add-{ix}"), theme, Icon::Plus)
                    .size(24.0)
                    .tooltip("Guardar como lanzador")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.accept(save.clone(), false, cx)
                    })),
            )
            .into_any_element()
    }

    fn form_view(&self, theme: &Theme, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let title = if form.editing.is_some() {
            "Editar lanzador"
        } else {
            "Nuevo lanzador"
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(Radius::CONTROL))
            .border_1()
            .border_color(c.accent)
            .child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(form.name.clone())
            .child(form.command.clone())
            .child(form.cwd.clone())
            .child(form.env.clone());
        if self.root.is_some() {
            let global = form.global;
            let pick = |id: &'static str, label: &'static str, on: bool, value: bool| {
                let b = if on {
                    Button::primary(id, theme, label)
                } else {
                    Button::tonal(id, theme, label)
                };
                b.size(ButtonSize::Sm)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(f) = &mut this.form {
                            f.global = value;
                        }
                        cx.notify();
                    }))
            };
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .child(pick(
                        "launcher-scope-project",
                        "Este proyecto",
                        !global,
                        false,
                    ))
                    .child(pick("launcher-scope-global", "Global", global, true)),
            );
        }
        if let Some(error) = form.error {
            col = col.child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.error)
                    .child(error),
            );
        }
        col.child(
            div()
                .flex()
                .flex_row()
                .gap(px(6.))
                .child(
                    Button::tonal("launcher-cancel", theme, "Cancelar")
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.form = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::primary("launcher-save", theme, "Guardar")
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx))),
                ),
        )
        .into_any_element()
    }
}

impl Render for LauncherPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let pad = if self.ctx.width_class == WidthClass::Compact {
            12.0
        } else {
            16.0
        };

        let (saved, runs): (Vec<Launcher>, Vec<RunRow>) = {
            let m = self.model.read(cx);
            let items = m.items().to_vec();
            let runs = items
                .iter()
                .map(|l| {
                    (
                        m.state(l.id),
                        m.url(l.id).map(str::to_owned),
                        m.conflict(l.id),
                    )
                })
                .collect();
            (items, runs)
        };
        let mut project_rows = Vec::new();
        let mut global_rows = Vec::new();
        for (l, (state, url, conflict)) in saved.iter().zip(&runs) {
            let row = self.row(&theme, l, *state, url.as_deref(), *conflict, cx);
            if l.project.is_none() {
                global_rows.push(row);
            } else if self.root.as_deref().is_some_and(|r| l.belongs_to(r)) {
                project_rows.push(row);
            }
        }
        let suggestions = unsaved(&self.found, &saved);

        let mut list = div().flex().flex_col().gap(px(10.));
        if let Some(form) = &self.form {
            list = list.child(self.form_view(&theme, form, cx));
        }
        if self.root.is_some() {
            list = list.child(Self::section(
                &theme,
                "Este proyecto",
                project_rows,
                || "Sin lanzadores. Guarda una sugerencia o crea uno con +.",
            ));
        } else {
            list = list.child(Self::note(
                &theme,
                "Abre un proyecto para ver sus lanzadores y sugerencias.",
            ));
        }
        if !suggestions.is_empty() {
            let rows = suggestions
                .iter()
                .enumerate()
                .map(|(ix, s)| self.suggestion_row(&theme, ix, s, cx))
                .collect();
            list = list.child(Self::section(&theme, "Sugeridos", rows, || ""));
        }
        list = list.child(Self::section(
            &theme,
            "Globales",
            global_rows,
            || "Para lo que no es de un proyecto: túneles de AWS, VPN, etc.",
        ));

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(pad))
            .font_family(ty.ui_family)
            .text_color(c.text)
            .text_size(px(ty.ui_size_sm))
            .child(self.header(&theme, cx))
            .child(
                ScrollArea::new("launcher-list", &theme)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list),
            )
    }
}

impl LauncherPanel {
    /// A titled group of rows; `empty` is the hint under the title when there are none.
    fn section(
        theme: &Theme,
        title: &'static str,
        rows: Vec<AnyElement>,
        empty: impl FnOnce() -> &'static str,
    ) -> AnyElement {
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(SectionLabel::new(theme, title));
        if rows.is_empty() {
            col = col.child(div().px(px(8.)).child(Self::note(theme, empty())));
        }
        col.children(rows).into_any_element()
    }
}
