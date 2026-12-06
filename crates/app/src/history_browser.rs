//! "Historial de comandos…" (ECOSISTEMA 5.7): a centered search overlay with project / failed /
//! today filters. It never executes by itself: Enter inserts the command in the active terminal,
//! Ctrl+Enter runs it, and the footer can copy it. It opens on the active project and on the
//! commands the user started ("Míos"); two chip groups change the scope (project / all) and the
//! origin (Míos / Agentes / Todos). `Ctrl+Alt+R` opens it (`Ctrl+R` is PSReadLine's reverse search
//! in PowerShell, so it is left to the shell).
//!
//! The database is `history_core`'s own `history.db`. Queries run on the background executor; a
//! newer one cancels the older by generation. Closed, the overlay renders nothing and holds
//! neither tasks nor timers.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    IntoElement, ListAlignment, ListState, MouseButton, ParentElement, Render, SharedString,
    Subscription, Task, Window, actions, div, list, point, prelude::*, px,
};
use history_core::{HistoryDb, HistoryEntry, HistoryFilter, OriginFilter};
use term_core::CommandOrigin;
use theme::{Radius, Theme};
use ui_kit::text_field::act as text_act;
use ui_kit::{Icon, ListRow, Nav, Pill, SegmentedControl, TextField, TextFieldEvent, icon};

actions!(
    history_browser,
    [
        /// Open (or close) the history search. Bound to `Ctrl+Alt+R`.
        ToggleHistory,
        HistoryNext,
        HistoryPrev,
        HistoryConfirm,
        HistoryConfirmAlt,
        HistoryDismiss,
        HistoryCopy,
        HistoryProject,
        HistoryFailed,
        HistoryToday,
    ]
);

/// Key context of the overlay card.
pub const CONTEXT: &str = "HistoryBrowser";
/// The opening shortcut. PSReadLine owns `Ctrl+R` in PowerShell, so the default is the Alt form.
pub const TOGGLE_KEY: &str = "ctrl-alt-r";

const CARD_WIDTH: f32 = 760.0;
const HEADER_H: f32 = 56.0;
const FILTER_H: f32 = 42.0;
const ITEM_H: f32 = 48.0;
const LIST_PAD: f32 = 8.0;
const FOOTER_H: f32 = 34.0;

/// What the host does with a pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryBrowserEvent {
    /// Type the command at the active prompt, without pressing Enter.
    Insert(String),
    /// Type the command and press Enter.
    Run(String),
    /// Copy the command to the clipboard.
    Copy(String),
    /// The overlay closed.
    Closed,
}

/// What the host knows when opening it.
#[derive(Clone, Debug, Default)]
pub struct HistoryOpen {
    /// Folder of the active terminal (a boost, and the "today"/row context).
    pub cwd: Option<String>,
    /// Project / git root of the active terminal.
    pub project: Option<String>,
}

/// The filter the overlay opens with: the active project (when there is one) and the commands
/// the user started. Agents' commands are one chip away ("Agentes" / "Todos").
pub fn default_filter(ctx: &HistoryOpen) -> HistoryFilter {
    HistoryFilter {
        project: ctx.project.clone(),
        origin: OriginFilter::User,
        failed_only: false,
        today: false,
        cwd: ctx.cwd.clone(),
    }
}

/// Position of an origin in the "Míos / Agentes / Todos" chip group.
fn origin_index(origin: OriginFilter) -> usize {
    match origin {
        OriginFilter::User => 0,
        OriginFilter::Agents => 1,
        OriginFilter::All => 2,
    }
}

/// The origin behind a chip position (see [`origin_index`]).
fn origin_from_index(ix: usize) -> OriginFilter {
    match ix {
        0 => OriginFilter::User,
        1 => OriginFilter::Agents,
        _ => OriginFilter::All,
    }
}

/// The tag a row shows for a run that was not the user's (`None` for the user's own).
fn origin_tag(origin: CommandOrigin) -> Option<&'static str> {
    match origin {
        CommandOrigin::User => None,
        CommandOrigin::Agent => Some("agente"),
        CommandOrigin::Task => Some("tarea"),
    }
}

/// Register the overlay's key bindings. Call once at startup.
pub fn init(cx: &mut App) {
    ui_kit::init(cx);
    cx.bind_keys([
        gpui::KeyBinding::new(TOGGLE_KEY, ToggleHistory, None),
        gpui::KeyBinding::new("ctrl-p", HistoryPrev, Some(CONTEXT)),
        gpui::KeyBinding::new("ctrl-n", HistoryNext, Some(CONTEXT)),
        gpui::KeyBinding::new("ctrl-shift-c", HistoryCopy, Some(CONTEXT)),
    ]);
}

pub struct HistoryBrowser {
    theme: Theme,
    db: Option<HistoryDb>,
    input: Entity<TextField>,
    open: bool,
    prev_focus: Option<FocusHandle>,
    input_sub: Option<Subscription>,
    filter: HistoryFilter,
    /// Display label of the active project (for the filter chip).
    project_label: Option<String>,
    rows: Vec<HistoryEntry>,
    selected: usize,
    list: ListState,
    generation: u64,
    tasks: Vec<Task<()>>,
    pending: bool,
    error: Option<SharedString>,
    note: Option<SharedString>,
}

impl EventEmitter<HistoryBrowserEvent> for HistoryBrowser {}

impl HistoryBrowser {
    pub fn new(theme: Theme, db: Option<HistoryDb>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            let mut f = TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar en el historial de comandos…");
            f.set_capture_nav(true);
            f
        });
        Self {
            theme,
            db,
            input,
            open: false,
            prev_focus: None,
            input_sub: None,
            filter: HistoryFilter::default(),
            project_label: None,
            rows: Vec::new(),
            selected: 0,
            list: ListState::new(0, ListAlignment::Top, px(200.0)),
            generation: 0,
            tasks: Vec::new(),
            pending: false,
            error: None,
            note: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.input.update(cx, |i, cx| i.set_theme(theme, cx));
        cx.notify();
    }

    fn listen_to_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_sub.is_some() {
            return;
        }
        self.input_sub = Some(cx.subscribe_in(
            &self.input,
            window,
            |this, _, event: &TextFieldEvent, window, cx| match event {
                TextFieldEvent::Changed => this.run_search(cx),
                TextFieldEvent::Submit => this.confirm(false, window, cx),
                TextFieldEvent::SubmitReverse => this.confirm(true, window, cx),
                TextFieldEvent::Cancel => this.close(window, cx),
                TextFieldEvent::Nav(Nav::Up) => this.move_selection(-1, cx),
                TextFieldEvent::Nav(Nav::Down) => this.move_selection(1, cx),
                TextFieldEvent::Nav(Nav::Tab) | TextFieldEvent::Blur => {}
            },
        ));
    }

    pub fn open(&mut self, ctx: HistoryOpen, window: &mut Window, cx: &mut Context<Self>) {
        self.listen_to_input(window, cx);
        if self.open {
            self.input.read(cx).focus(window);
            return;
        }
        self.prev_focus = window.focused(cx);
        self.open = true;
        self.error = None;
        self.note = None;
        self.selected = 0;
        self.filter = default_filter(&ctx);
        self.project_label = ctx.project;
        self.input.update(cx, |i, cx| {
            i.set_text("", cx);
            i.set_placeholder("Buscar en el historial de comandos…", cx);
        });
        self.input.read(cx).focus(window);
        self.run_search(cx);
        cx.notify();
    }

    pub fn toggle(&mut self, ctx: HistoryOpen, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        } else {
            self.open(ctx, window, cx);
        }
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.generation += 1;
        self.tasks.clear();
        self.pending = false;
        self.rows.clear();
        self.list.reset(0);
        if let Some(prev) = self.prev_focus.take() {
            window.focus(&prev);
        }
        cx.emit(HistoryBrowserEvent::Closed);
        cx.notify();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let Some(db) = self.db.clone() else {
            self.rows.clear();
            self.pending = false;
            self.error = Some("El historial no está disponible".into());
            self.relayout(cx);
            return;
        };
        self.generation += 1;
        let generation = self.generation;
        self.tasks.clear();
        self.pending = true;
        let query = self.input.read(cx).text().to_string();
        let filter = self.filter.clone();
        let task = cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move { db.search(&query, &filter, 200) })
                .await;
            let _ = this.update(cx, |b, cx| {
                if b.open && b.generation == generation {
                    b.pending = false;
                    match rows {
                        Ok(rows) => {
                            b.error = None;
                            b.rows = rows;
                            b.selected = 0;
                        }
                        Err(e) => {
                            b.rows.clear();
                            b.error = Some(e.to_string().into());
                        }
                    }
                    b.relayout(cx);
                    cx.notify();
                }
            });
        });
        self.tasks.push(task);
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let len = self.rows.len();
        let old = self.list.item_count();
        self.list.splice(0..old, len);
        self.selected = self.selected.min(len.saturating_sub(1));
        if len > 0 {
            self.list.scroll_to_reveal_item(self.selected);
        }
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let n = self.rows.len() as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(n)) as usize;
        self.list.scroll_to_reveal_item(self.selected);
        cx.notify();
    }

    fn selected_command(&self) -> Option<&str> {
        self.rows.get(self.selected).map(|e| e.command.as_str())
    }

    fn confirm(&mut self, alt: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.selected_command().map(str::to_owned) else {
            return;
        };
        let event = if alt {
            HistoryBrowserEvent::Run(command)
        } else {
            HistoryBrowserEvent::Insert(command)
        };
        self.close(window, cx);
        cx.emit(event);
    }

    fn copy_selected(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.selected_command().map(str::to_owned) else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.clone()));
        cx.emit(HistoryBrowserEvent::Copy(command));
        self.note = Some("Copiado".into());
        cx.notify();
    }

    fn toggle_filter(&mut self, which: Filter, _window: &mut Window, cx: &mut Context<Self>) {
        match which {
            Filter::Failed => self.filter.failed_only = !self.filter.failed_only,
            Filter::Today => self.filter.today = !self.filter.today,
        }
        self.run_search(cx);
    }

    /// The "Este proyecto / Todos" chip: `project` limits the search to the active project.
    fn set_project_scope(&mut self, project: bool, cx: &mut Context<Self>) {
        let wanted = if project {
            self.project_label.clone()
        } else {
            None
        };
        if self.filter.project != wanted {
            self.filter.project = wanted;
            self.run_search(cx);
        }
    }

    /// The "Míos / Agentes / Todos" chip group.
    fn set_origin(&mut self, origin: OriginFilter, cx: &mut Context<Self>) {
        if self.filter.origin != origin {
            self.filter.origin = origin;
            self.run_search(cx);
        }
    }

    fn filter_pill(
        &self,
        which: Filter,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = match which {
            Filter::Failed => self.filter.failed_only,
            Filter::Today => self.filter.today,
        };
        let this = cx.entity();
        Pill::compact(format!("history-filter-{}", which.id()), &self.theme)
            .label(label)
            .active(active)
            .on_click(move |_, window, cx| {
                this.update(cx, |b, cx| b.toggle_filter(which, window, cx));
            })
            .into_any_element()
    }

    fn content_height(&self) -> f32 {
        (self.rows.len() as f32 * ITEM_H + LIST_PAD).max(ITEM_H + LIST_PAD)
    }

    fn render_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(entry) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let selected = self.selected == ix;
        let line = entry.command.lines().next().unwrap_or("").to_string();
        let failed = entry.last_exit_code.is_some_and(|c| c != 0);
        let mut meta = ago(entry.last_started_ms);
        if entry.count > 1 {
            meta = format!("{}× · {meta}", entry.count);
        }
        if let Some(ms) = entry.last_duration_ms {
            meta = format!("{meta} · {:.1} s", ms as f64 / 1000.0);
        }
        if let Some(code) = entry.last_exit_code.filter(|c| *c != 0) {
            meta = format!("{meta} · salida {code}");
        }
        if let Some(tag) = origin_tag(entry.last_origin) {
            meta = format!("{meta} · {tag}");
        }
        let subtitle = entry
            .last_project
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| entry.last_cwd.clone());
        let mut row = ListRow::new(SharedString::from(format!("history-row-{ix}")), &theme)
            .title(SharedString::from(line))
            .subtitle(SharedString::from(display_path(&subtitle)))
            .meta(SharedString::from(meta))
            .icon(Icon::History)
            .selected(selected)
            .focusable(false);
        if failed {
            row = row.status(ui_kit::RowStatus::Error);
        }
        let this = cx.entity();
        row = row.on_click(move |ev: &ClickEvent, window, cx| {
            let alt = ev.modifiers().control;
            this.update(cx, |b, cx| {
                b.selected = ix;
                b.confirm(alt, window, cx);
            });
        });
        div().px(px(6.0)).child(row).into_any_element()
    }

    fn render_keys(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let hints: Vec<(&str, &str)> = vec![
            ("↑↓", "navegar"),
            ("Enter", "insertar"),
            ("Ctrl+Enter", "ejecutar"),
            ("Ctrl+Shift+C", "copiar"),
            ("Esc", "cerrar"),
        ];
        div()
            .h(px(FOOTER_H))
            .flex_none()
            .px(px(18.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .text_size(px(t.typography.ui_size_sm))
            .text_color(c.muted)
            .children(hints.into_iter().map(|(k, label)| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .h(px(18.0))
                            .px(px(6.0))
                            .flex()
                            .items_center()
                            .rounded(px(Radius::CHIP))
                            .bg(c.surface_3)
                            .text_size(px(t.typography.ui_size_xs))
                            .text_color(c.text)
                            .child(k),
                    )
                    .child(label)
            }))
            .when_some(self.note.clone(), |d, note| {
                d.child(div().text_color(c.success).child(note))
            })
            .child(div().flex_1())
            .child(
                Pill::compact("history-copy-btn", &t)
                    .label("Copiar")
                    .focusable(false)
                    .on_click(move |_, _, cx| this.update(cx, |b, cx| b.copy_selected(cx))),
            )
            .into_any_element()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    Failed,
    Today,
}

impl Filter {
    fn id(self) -> &'static str {
        match self {
            Filter::Failed => "failed",
            Filter::Today => "today",
        }
    }
}

impl Render for HistoryBrowser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().hidden().into_any_element();
        }
        let t = self.theme;
        let c = t.colors;
        let vp = window.viewport_size();
        let card_w = CARD_WIDTH.min(f32::from(vp.width) - 32.0).max(300.0);
        let max_card_h = f32::from(vp.height) * 0.7;
        let top = (f32::from(vp.height) * 0.10).max(24.0);
        let list_budget = (max_card_h - HEADER_H - FILTER_H - FOOTER_H - 12.0).max(120.0);
        let empty = self.rows.is_empty();
        let list_h = if empty {
            84.0
        } else {
            self.content_height().min(list_budget)
        };

        let scope_ix = usize::from(self.filter.project.is_none());
        let origin_ix = origin_index(self.filter.origin);
        let this = cx.entity();
        let scope_this = this.clone();
        let scope = SegmentedControl::new("history-scope", &t, ["Este proyecto", "Todos"])
            .selected(scope_ix)
            .compact(true)
            .focusable(false)
            .on_change(move |ix, _, cx| {
                scope_this.update(cx, |b, cx| b.set_project_scope(ix == 0, cx))
            });
        let origin = SegmentedControl::new("history-origin", &t, ["Míos", "Agentes", "Todos"])
            .selected(origin_ix)
            .compact(true)
            .focusable(false)
            .on_change(move |ix, _, cx| {
                this.update(cx, |b, cx| b.set_origin(origin_from_index(ix), cx))
            });

        let filters = div()
            .h(px(FILTER_H))
            .flex_none()
            .px(px(18.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_size(px(t.typography.ui_size_sm))
            .child(origin)
            .child(scope)
            .child(self.filter_pill(Filter::Failed, "Solo fallidos", cx))
            .child(self.filter_pill(Filter::Today, "Hoy", cx))
            .when(self.pending, |d| {
                d.child(div().flex_1().text_color(c.muted).child("Buscando…"))
            });

        let body: AnyElement = if empty {
            let msg: SharedString = if self.pending {
                SharedString::default()
            } else if let Some(e) = &self.error {
                e.clone()
            } else if self.input.read(cx).text().trim().is_empty() {
                "Todavía no hay comandos guardados".into()
            } else {
                "Sin resultados".into()
            };
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(t.typography.ui_size_md))
                .text_color(c.muted)
                .child(msg)
                .into_any_element()
        } else {
            div()
                .size_full()
                .pt(px(LIST_PAD / 2.0))
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, ix, _window, cx| this.render_row(ix, cx)),
                    )
                    .size_full(),
                )
                .into_any_element()
        };

        let panel = div()
            .mx(px(8.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_1)
            .overflow_hidden()
            .flex_none()
            .h(px(list_h))
            .child(body);

        let card = div()
            .id("history-card")
            .key_context(CONTEXT)
            .occlude()
            .w(px(card_w))
            .max_h(px(max_card_h))
            .flex()
            .flex_col()
            .rounded(px(Radius::LG))
            .bg(c.surface_2)
            .border_1()
            .border_color(c.outline_soft)
            .shadow(vec![BoxShadow {
                color: gpui::Rgba { a: 0.35, ..c.scrim }.into(),
                offset: point(px(0.0), px(18.0)),
                blur_radius: px(48.0),
                spread_radius: px(0.0),
            }])
            .overflow_hidden()
            .font_family(t.typography.ui_family)
            .text_size(px(t.typography.ui_size_md))
            .text_color(c.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &HistoryNext, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &HistoryPrev, _, cx| this.move_selection(-1, cx)))
            .on_action(
                cx.listener(|this, _: &HistoryConfirm, window, cx| this.confirm(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &HistoryConfirmAlt, window, cx| {
                    this.confirm(true, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &HistoryDismiss, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &HistoryCopy, _, cx| this.copy_selected(cx)))
            .on_action(cx.listener(|this, _: &ToggleHistory, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &HistoryProject, _, cx| {
                let on = this.filter.project.is_none();
                this.set_project_scope(on, cx)
            }))
            .on_action(cx.listener(|this, _: &HistoryFailed, window, cx| {
                this.toggle_filter(Filter::Failed, window, cx)
            }))
            .on_action(cx.listener(|this, _: &HistoryToday, window, cx| {
                this.toggle_filter(Filter::Today, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &text_act::CtrlEnter, window, cx| {
                this.confirm(true, window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .h(px(HEADER_H))
                    .flex_none()
                    .px(px(18.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(icon(Icon::History, 16.0, c.muted))
                    .child(self.input.clone()),
            )
            .child(filters)
            .child(panel)
            .child(self.render_keys(cx));

        div()
            .id("history-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(c.scrim)
            .pt(px(top))
            .flex()
            .flex_col()
            .items_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close(window, cx)),
            )
            .child(card)
            .into_any_element()
    }
}

/// `12 s` / `5 min` / `3 h` / `2 d` ago, for the row's meta.
fn ago(ts_ms: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(ts_ms);
    let secs = ((now - ts_ms).max(0) / 1000) as u64;
    match secs {
        0..=59 => format!("hace {secs} s"),
        60..=3_599 => format!("hace {} min", secs / 60),
        3_600..=86_399 => format!("hace {} h", secs / 3_600),
        _ => format!("hace {} d", secs / 86_400),
    }
}

/// `C:\Users\me\code\proj` -> `~/code/proj` (short, never broken by a `\`).
fn display_path(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    if let Some(home) = std::env::var_os("USERPROFILE").and_then(|h| h.into_string().ok()) {
        let home = home.replace('\\', "/");
        let home = home.trim_end_matches('/');
        if s.len() >= home.len() && s[..home.len()].eq_ignore_ascii_case(home) {
            let rest = &s[home.len()..];
            if rest.is_empty() || rest.starts_with('/') {
                s = format!("~{rest}");
            }
        }
    }
    if s.chars().count() > 64 {
        let tail: String = s
            .chars()
            .rev()
            .take(60)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        s = format!("…{tail}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_on_this_project_and_the_users_own_commands() {
        let f = default_filter(&HistoryOpen {
            cwd: Some("C:/p/src".into()),
            project: Some("C:/p".into()),
        });
        assert_eq!(f.project.as_deref(), Some("C:/p"));
        assert_eq!(f.origin, OriginFilter::User);
        assert_eq!(f.cwd.as_deref(), Some("C:/p/src"), "the folder is a boost");
        assert!(!f.failed_only && !f.today);
    }

    #[test]
    fn without_a_project_the_scope_is_everything_but_still_the_users() {
        let f = default_filter(&HistoryOpen::default());
        assert_eq!(f.project, None);
        assert_eq!(f.origin, OriginFilter::User);
    }

    #[test]
    fn the_origin_chips_map_both_ways() {
        for origin in [OriginFilter::User, OriginFilter::Agents, OriginFilter::All] {
            assert_eq!(origin_from_index(origin_index(origin)), origin);
        }
        assert_eq!(
            origin_index(OriginFilter::User),
            0,
            "Míos is the first chip"
        );
    }

    #[test]
    fn only_runs_that_were_not_the_users_get_a_tag() {
        assert_eq!(origin_tag(CommandOrigin::User), None);
        assert_eq!(origin_tag(CommandOrigin::Agent), Some("agente"));
        assert_eq!(origin_tag(CommandOrigin::Task), Some("tarea"));
    }
}
