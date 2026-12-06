//! The panel: header, the git warning with its confirmation, the keys x files table (one row per
//! key, masked values, "falta" / "sobra" marks) and the terminal action. The table is a grid in a
//! regular-width panel and a stack (key, then one line per file) in a compact one.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClickEvent, ClipboardItem, Context, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use secrets_core::{MASK, append_gitignore_line, gitignore_target};
use theme::{Radius, Theme};
use ui_kit::{Button, ButtonSize, MenuItem, ReflowList, RowMenus, ScrollArea, Spinner};

use crate::snapshot::{CellKind, EnvSnapshot, Risk, load};
use crate::state::EnvState;

/// Panel id stored in `layout.*_panel`.
pub const PANEL_ID: &str = "env";

/// Width of the key column in the grid.
const KEY_COL: f32 = 96.0;
/// Width of the file label in the compact stack.
const LABEL_COL: f32 = 60.0;

/// Opens a terminal in `root` with these variables injected. The host decides how.
pub type OpenTerminalFn = Rc<dyn Fn(PathBuf, Vec<(String, String)>, &mut App)>;

/// Registers as `env`.
pub struct EnvPanelProvider {
    on_open: OpenTerminalFn,
}

impl EnvPanelProvider {
    pub fn new(on_open: OpenTerminalFn) -> Self {
        Self { on_open }
    }
}

impl PanelProvider for EnvPanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> gpui::SharedString {
        "Entorno".into()
    }

    fn icon(&self) -> Icon {
        Icon::Lock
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
        let on_open = self.on_open.clone();
        cx.new(|cx| EnvPanel::new(ctx, on_open, cx)).into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<EnvPanel>() else {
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

/// Short column title of an env file: `.env` is `base`, `.env.local` is `local`.
pub fn file_label(name: &str) -> String {
    match name.strip_prefix(".env.") {
        Some(rest) => rest.to_string(),
        None => "base".to_string(),
    }
}

/// Text of one table cell. Values are masked unless `revealed`.
pub fn cell_label(kind: CellKind, value: Option<&str>, revealed: bool) -> String {
    match kind {
        CellKind::Value | CellKind::Extra => match (revealed, value) {
            (true, Some("")) => "(vacío)".into(),
            (true, Some(v)) => v.to_string(),
            _ if kind == CellKind::Extra => "sobra".into(),
            _ => MASK.into(),
        },
        CellKind::Missing => "falta".into(),
        CellKind::Absent => "—".into(),
    }
}

/// Adds `/<file>` (anchored at the repo root) to its `.gitignore`. Returns the notice to show.
fn add_to_gitignore(root: &Path, file: &str) -> String {
    match gitignore_target(root, file) {
        None => "No es un repositorio git: no hay .gitignore que cambiar.".into(),
        Some((top, line)) => match append_gitignore_line(&top, &line) {
            Ok(true) => format!("Añadido «{line}» a .gitignore."),
            Ok(false) => format!("«{line}» ya estaba en .gitignore."),
            Err(e) => {
                log::warn!("env: no se pudo escribir .gitignore: {}", e.kind());
                "No se pudo escribir .gitignore.".into()
            }
        },
    }
}

pub struct EnvPanel {
    pub(crate) ctx: PanelCtx,
    pub(crate) state: EnvState,
    on_open: OpenTerminalFn,
    task: Option<Task<()>>,
    /// Right-click menus of the variable rows.
    menus: RowMenus,
}

impl EnvPanel {
    pub(crate) fn new(ctx: PanelCtx, on_open: OpenTerminalFn, cx: &mut Context<Self>) -> Self {
        let mut state = EnvState::default();
        state.set_root(project_root(&ctx));
        let mut panel = Self {
            ctx,
            state,
            on_open,
            task: None,
            menus: RowMenus::new(),
        };
        panel.reload(cx);
        panel
    }

    fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        let root = project_root(&ctx);
        self.ctx = ctx;
        if self.state.set_root(root) {
            self.reload(cx);
        }
        cx.notify();
    }

    /// Reads the files on a background thread. A load already running is replaced.
    fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some((generation, root)) = self.state.start_load() {
            self.task = Some(cx.spawn(async move |this, cx| {
                let snapshot = cx
                    .background_executor()
                    .spawn(async move { load(&root) })
                    .await;
                let _ = this.update(cx, |p, cx| {
                    if p.state.finish_load(generation, snapshot) {
                        cx.notify();
                    }
                });
            }));
        }
        cx.notify();
    }

    /// Performs the confirmed `.gitignore` change, then reloads so the warning disappears.
    fn confirm_gitignore(&mut self, cx: &mut Context<Self>) {
        let (Some(file), Some(root)) = (self.state.take_confirm(), self.state.root().cloned())
        else {
            return;
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let notice = cx
                .background_executor()
                .spawn(async move { add_to_gitignore(&root, &file) })
                .await;
            let _ = this.update(cx, |p, cx| {
                p.state.set_notice(Some(notice));
                p.reload(cx);
            });
        }));
        cx.notify();
    }

    fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(snap) = self.state.snapshot() else {
            return;
        };
        if snap.launch_vars.is_empty() {
            return;
        }
        let (root, vars) = (snap.root.clone(), snap.launch_vars.clone());
        (self.on_open)(root, vars, cx);
    }

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme.colors;
        let ty = theme.typography;
        let project = self
            .state
            .root()
            .and_then(|r| r.file_name())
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
                    .child("Entorno"),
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
                Button::tonal("env-refresh", theme, "Revisar")
                    .size(ButtonSize::Sm)
                    .disabled(self.state.is_loading() || self.state.root().is_none())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reload(cx))),
            )
    }

    fn note(theme: &Theme, text: impl Into<gpui::SharedString>) -> AnyElement {
        div()
            .text_size(px(theme.typography.ui_size_xs))
            .text_color(theme.colors.muted)
            .child(text.into())
            .into_any_element()
    }

    /// One risk: a warning card, with the fix behind a confirmation when git would publish it.
    fn risk_card(
        &self,
        theme: &Theme,
        name: &str,
        risk: Risk,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let message = match risk {
            Risk::NotIgnored => format!("«{name}» no está en .gitignore: git podría subirlo."),
            Risk::Tracked => {
                format!("«{name}» ya está en git. Ignorarlo no basta: sácalo con git rm --cached.")
            }
        };
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(Radius::CONTROL))
            .border_1()
            .border_color(c.warning)
            .text_size(px(theme.typography.ui_size_xs))
            .child(div().child(message));
        if risk == Risk::NotIgnored {
            let file = name.to_string();
            card = card.child(
                div().flex().flex_row().child(
                    Button::tonal(format!("env-ignore-{name}"), theme, "Añadir a .gitignore")
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.state.ask_gitignore(&file);
                            cx.notify();
                        })),
                ),
            );
        }
        card.into_any_element()
    }

    fn confirm_card(&self, theme: &Theme, file: &str, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(Radius::CONTROL))
            .border_1()
            .border_color(c.accent)
            .text_size(px(theme.typography.ui_size_xs))
            .child(div().child(format!(
                "¿Añadir «/{file}» al .gitignore del repositorio? Git dejará de incluirlo."
            )))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .child(
                        Button::tonal("env-ignore-cancel", theme, "Cancelar")
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.state.cancel_confirm();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::primary("env-ignore-ok", theme, "Confirmar")
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.confirm_gitignore(cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// One key × file cell. Values are masked; a click shows or hides one value.
    fn cell(
        &self,
        theme: &Theme,
        snap: &EnvSnapshot,
        key: &str,
        file: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let kind = snap.cell(key, file);
        let name = snap.files[file].name.clone();
        let value = snap.files[file].value(key);
        let revealed = self.state.revealed() == Some((name.as_str(), key));
        let clickable = matches!(kind, CellKind::Value | CellKind::Extra);
        let color = match kind {
            CellKind::Value => c.text,
            CellKind::Extra => c.info,
            CellKind::Missing => c.warning,
            CellKind::Absent => c.muted,
        };
        let cell_id = format!("env-cell-{file}-{key}");
        let mut el = div()
            .id(SharedString::from(cell_id.clone()))
            .debug_selector(move || cell_id)
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .px(px(4.))
            .py(px(2.))
            .rounded(px(Radius::CHIP))
            .font_family(ty.mono_family)
            .text_size(px(ty.ui_size_xs))
            .text_color(color)
            .child(cell_label(kind, value, revealed));
        if kind == CellKind::Missing {
            el = el.border_1().border_color(c.warning);
        }
        if clickable {
            let key = key.to_string();
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_2))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.state.toggle_reveal(&name, &key);
                    cx.notify();
                }));
        }
        el.into_any_element()
    }

    /// The menu of a variable row: copy its name, reveal / hide its value in each file that has one.
    fn row_menu(
        &self,
        theme: &Theme,
        snap: &EnvSnapshot,
        key: &str,
        row: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = key.to_string();
        let mut items = vec![
            MenuItem::action("copy-name", "Copiar nombre")
                .icon(Icon::Copy)
                .on_select(move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                }),
        ];
        let view = cx.entity();
        for (i, f) in snap.files.iter().enumerate() {
            if !matches!(snap.cell(key, i), CellKind::Value | CellKind::Extra) {
                continue;
            }
            let revealed = self.state.revealed() == Some((f.name.as_str(), key));
            if items.len() == 1 {
                items.push(MenuItem::separator());
            }
            let (view, file, k) = (view.clone(), f.name.clone(), key.to_string());
            items.push(
                MenuItem::action(
                    format!("reveal-{i}"),
                    format!(
                        "{} en {}",
                        if revealed { "Ocultar" } else { "Mostrar" },
                        file_label(&f.name)
                    ),
                )
                .icon(Icon::Lock)
                .on_select(move |_, cx| {
                    view.update(cx, |this, cx| {
                        this.state.toggle_reveal(&file, &k);
                        cx.notify();
                    });
                }),
            );
        }
        self.menus
            .get(key.to_string())
            .wrap(format!("ctx-env-{key}"), theme, items, row)
    }

    /// Wide: a grid, one row per key.
    fn grid(&self, theme: &Theme, snap: &EnvSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .text_size(px(ty.ui_size_xs))
            .text_color(c.muted)
            .child(
                div()
                    .w(px(KEY_COL))
                    .flex_none()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child("Clave"),
            )
            .children(snap.files.iter().map(|f| {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(file_label(&f.name))
            }));
        let rows = snap.comparison.rows.iter().map(|row| {
            let line = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .py(px(3.))
                .border_b_1()
                .border_color(c.outline_soft)
                .child(
                    div()
                        .w(px(KEY_COL))
                        .flex_none()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .text_size(px(ty.ui_size_xs))
                        .child(row.key.clone()),
                )
                .children((0..snap.files.len()).map(|i| self.cell(theme, snap, &row.key, i, cx)));
            let el = self.row_menu(theme, snap, &row.key, line, cx);
            (row.key.clone(), el)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(head)
            .child(
                ReflowList::new("env-grid-rows")
                    .w_full()
                    .gap(px(2.))
                    .items(rows),
            )
            .into_any_element()
    }

    /// Compact: each key, then one line per file.
    fn stack(&self, theme: &Theme, snap: &EnvSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        let blocks = snap.comparison.rows.iter().map(|row| {
            let block = div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .py(px(4.))
                .border_b_1()
                .border_color(c.outline_soft)
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .child(row.key.clone()),
                )
                .children(snap.files.iter().enumerate().map(|(i, f)| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .w(px(LABEL_COL))
                                .flex_none()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(file_label(&f.name)),
                        )
                        .child(self.cell(theme, snap, &row.key, i, cx))
                }));
            let el = self.row_menu(theme, snap, &row.key, block, cx);
            (row.key.clone(), el)
        });
        ReflowList::new("env-stack-rows")
            .w_full()
            .items(blocks)
            .into_any_element()
    }

    fn reveal_line(
        &self,
        theme: &Theme,
        snap: &EnvSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (file, key) = self.state.revealed()?;
        let c = theme.colors;
        let ty = theme.typography;
        let value = snap
            .files
            .iter()
            .find(|f| f.name == file)
            .and_then(|f| f.value(key))
            .map(|v| {
                if v.is_empty() {
                    "(vacío)".to_string()
                } else {
                    v.to_string()
                }
            })
            .unwrap_or_default();
        Some(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .p(px(8.))
                .rounded(px(Radius::CHIP))
                .bg(c.surface_2)
                .text_size(px(ty.ui_size_xs))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ty.mono_family)
                        .child(format!("{file} · {key}: {value}")),
                )
                .child(
                    Button::ghost("env-hide", theme, "Ocultar")
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.state.hide();
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn body(
        &self,
        theme: &Theme,
        snap: &EnvSnapshot,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme.colors;
        let ty = theme.typography;
        if snap.files.is_empty() {
            return Self::note(
                theme,
                "No hay archivos .env en este proyecto. Un .env.example documenta las variables que necesita.",
            );
        }
        let mut warnings = div().flex().flex_col().gap(px(6.));
        for (file, risk) in snap.risks() {
            warnings = warnings.child(self.risk_card(theme, &file.name, risk, cx));
        }
        if let Some(file) = self.state.pending_gitignore() {
            warnings = warnings.child(self.confirm_card(theme, file, cx));
        }

        let table = if compact {
            self.stack(theme, snap, cx)
        } else {
            self.grid(theme, snap, cx)
        };
        let table = ScrollArea::new("env-table", theme)
            .flex_1()
            .min_h_0()
            .w_full()
            .child(table);

        let summary = format!(
            "{} · {}",
            plural(snap.comparison.rows.len(), "clave", "claves"),
            plural(snap.comparison.gaps.len(), "hueco", "huecos"),
        );
        let vars = snap.launch_vars.len();
        let footer = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(summary),
            )
            .child(
                Button::primary("env-open", theme, "Abrir terminal con este entorno")
                    .disabled(vars == 0)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_terminal(cx))),
            )
            .child(Self::note(
                theme,
                format!(
                    "Inyecta {} de .env y .env.local. Los valores no se muestran.",
                    plural(vars, "variable", "variables")
                ),
            ));

        let mut col = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(warnings);
        if let Some(line) = self.reveal_line(theme, snap, cx) {
            col = col.child(line);
        }
        col.child(table).child(footer).into_any_element()
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Render for EnvPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let compact = self.ctx.width_class == WidthClass::Compact;
        let pad = if compact { 12.0 } else { 16.0 };

        let body: AnyElement = if self.state.root().is_none() {
            Self::note(
                &theme,
                "Abre un proyecto para ver sus variables de entorno.",
            )
        } else if let Some(snap) = self.state.snapshot().cloned() {
            self.body(&theme, &snap, compact, cx)
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(Spinner::new(c.accent))
                .child(Self::note(&theme, "Leyendo archivos…"))
                .into_any_element()
        };

        let mut col = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(pad))
            .font_family(ty.ui_family)
            .text_color(c.text)
            .text_size(px(ty.ui_size_sm))
            .child(self.header(&theme, cx))
            .child(body);
        if let Some(notice) = self.state.notice() {
            col = col.child(Self::note(&theme, notice.to_string()));
        }
        col
    }
}
