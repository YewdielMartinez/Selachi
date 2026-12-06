//! The `CommandPalette` entity: the shell's command surface on top of `mk_ui::CommandPalette`.
//!
//! All the logic lives in [`crate::model`]: this file schedules the source queries (background
//! executor, 30 ms debounce for store-backed sources, stale queries cancelled) and turns the
//! merged rows into [`CommandItem`]s. The card, the field, the grouped list, the scroll, the
//! morph animation and the keyboard navigation come from motion-kit. The inline parameter form is
//! the same card listing the parameters as rows, with the active value in the field.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, IntoElement, KeyBinding,
    ParentElement, Render, SharedString, Subscription, Task, Window, actions, div, prelude::*,
};
use panel_api::{TabId, TabInfo};
use store::StateDb;
use theme::Theme;
use ui_kit::command_palette::{
    CommandGroup, CommandItem, CommandNext, CommandPalette as MkCommandPalette, CommandPrev,
};
use ui_kit::text_field::act as text_act;
use ui_kit::{TextField, TextFieldEvent};

use crate::item::{Effect, PaletteEvent, PaletteItem};
use crate::model::{Confirmed, LayoutRow, PaletteModel, Section, plan, run_source};
use crate::query::{Query, Scope};
use crate::source::{Cancel, Latency, PaletteSource, SourceCtx};

actions!(
    ui_palette,
    [
        /// Open the palette if closed, close it if open. Bind it to Ctrl+K ([`bind_toggle_key`]).
        TogglePalette,
        SelectNext,
        SelectPrev,
        PageDown,
        PageUp,
        Confirm,
        ConfirmAlt,
        Dismiss,
        NextScope,
        PrevScope,
    ]
);

/// Key context of the palette overlay. The motion-kit card adds its own
/// (`mk_ui::command_palette::CONTEXT`) underneath.
pub const CONTEXT: &str = "CommandPalette";

/// Quiet period before the store-backed sources (history, tasks, snippets, projects) are queried
/// after a keystroke. In-memory sources are queried on every keystroke without waiting.
pub const DEBOUNCE: Duration = Duration::from_millis(30);

/// Registers the palette's extra key bindings (`Ctrl+P` / `Ctrl+N` / `PageUp` / `PageDown`) and the
/// kit's. Opening and dismissing are handled by the motion-kit card (`Up` / `Down` / `Home` /
/// `End` / `Enter` / `Esc`); `Ctrl+Enter` (the alternative action), `Tab` / `Shift+Tab` (the scope
/// prefixes) and the parameter form's keys are captured by the overlay before the field sees them.
/// Call once at startup. Does **not** bind the opening shortcut: see [`bind_toggle_key`].
pub fn init(cx: &mut App) {
    ui_kit::init(cx);
    cx.bind_keys([
        KeyBinding::new("ctrl-p", SelectPrev, Some(CONTEXT)),
        KeyBinding::new("ctrl-n", SelectNext, Some(CONTEXT)),
        KeyBinding::new("pageup", PageUp, Some(CONTEXT)),
        KeyBinding::new("pagedown", PageDown, Some(CONTEXT)),
    ]);
}

/// The default opening shortcut, in gpui's keystroke syntax.
pub const DEFAULT_TOGGLE_KEY: &str = "ctrl-k";

/// The binding of [`TogglePalette`] to `keystroke` (gpui syntax, `ctrl-k`), everywhere. A host
/// with rebindable shortcuts builds this one from its keymap instead of calling
/// [`bind_toggle_key`], so the palette follows the same mechanism as every other shortcut.
pub fn toggle_binding(keystroke: &str) -> KeyBinding {
    KeyBinding::new(keystroke, TogglePalette, None)
}

/// Binds `Ctrl+K` (everywhere) to [`TogglePalette`]. The host handles the action with
/// `cx.on_action(|_: &TogglePalette, cx| ...)`. Hosts that let the user rebind it use
/// [`toggle_binding`] instead.
pub fn bind_toggle_key(cx: &mut App) {
    cx.bind_keys([toggle_binding(DEFAULT_TOGGLE_KEY)]);
}

/// What the host tells the palette when it opens.
#[derive(Clone, Debug, Default)]
pub struct OpenContext {
    /// Working directory of the active tab.
    pub cwd: Option<std::path::PathBuf>,
    /// Git root / project folder that contains `cwd`.
    pub project_root: Option<std::path::PathBuf>,
    /// Snapshot of every tab (`TabHandle::info`).
    pub tabs: Vec<TabInfo>,
    pub active_tab: Option<TabId>,
    /// Text to start with: `">"` opens in the actions scope, `"!"` in tasks...
    pub initial: String,
}

impl OpenContext {
    fn source_ctx(&self) -> SourceCtx {
        SourceCtx {
            cwd: self.cwd.clone(),
            project_root: self.project_root.clone(),
            tabs: self.tabs.clone(),
            active_tab: self.active_tab,
        }
    }
}

/// How long the last query took, for the demo and the host's own metrics.
#[derive(Clone, Debug, Default)]
pub struct Timings {
    /// Query start to the first source answering (UI thread time of that answer included).
    pub first_results: Option<Duration>,
    /// Query start to each source's answer, in arrival order.
    pub per_source: Vec<(&'static str, Duration)>,
}

pub struct CommandPalette {
    theme: Theme,
    db: Option<StateDb>,
    sources: Vec<Arc<dyn PaletteSource>>,
    input: Entity<TextField>,
    open: bool,
    ctx: Arc<SourceCtx>,
    query: Query,
    generation: u64,
    cancel: Cancel,
    tasks: Vec<Task<()>>,
    pending: usize,
    started: Instant,
    timings: Timings,
    model: PaletteModel,
    prev_focus: Option<FocusHandle>,
    /// The form was opened by the row the card just executed; the card's post-execution
    /// dismissal (same tick) must not immediately close it.
    form_just_opened: bool,
    _input_sub: Option<Subscription>,
}

impl EventEmitter<PaletteEvent> for CommandPalette {}

/// Creates the palette entity. `db` is used to record snippet / project use after a pick.
pub fn command_palette(
    theme: Theme,
    db: Option<StateDb>,
    sources: Vec<Arc<dyn PaletteSource>>,
    cx: &mut App,
) -> Entity<CommandPalette> {
    cx.new(|cx| CommandPalette::new(theme, db, sources, cx))
}

impl CommandPalette {
    pub fn new(
        theme: Theme,
        db: Option<StateDb>,
        sources: Vec<Arc<dyn PaletteSource>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder(Scope::All.placeholder())
        });
        Self {
            theme,
            db,
            sources,
            input,
            open: false,
            ctx: Arc::new(SourceCtx::default()),
            query: Query::parse(""),
            generation: 0,
            cancel: Cancel::new(),
            tasks: Vec::new(),
            pending: 0,
            started: Instant::now(),
            timings: Timings::default(),
            model: PaletteModel::default(),
            prev_focus: None,
            form_just_opened: false,
            _input_sub: None,
        }
    }

    /// Listens to the shared field (list query and form value). Needs the window (confirming and
    /// closing move the focus), so it is done by the first [`open`](Self::open).
    fn listen_to_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self._input_sub.is_some() {
            return;
        }
        self._input_sub = Some(cx.subscribe_in(
            &self.input,
            window,
            |this, _field, event: &TextFieldEvent, window, cx| match event {
                TextFieldEvent::Changed => this.on_text_changed(cx),
                TextFieldEvent::Submit => this.confirm_selected(false, window, cx),
                TextFieldEvent::Cancel => {
                    if this.in_form() {
                        this.leave_form(window, cx);
                    } else {
                        this.on_mk_dismiss(window, cx);
                    }
                }
                TextFieldEvent::SubmitReverse | TextFieldEvent::Blur | TextFieldEvent::Nav(_) => {}
            },
        ));
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub(crate) fn input_text(&self, cx: &App) -> String {
        self.input.read(cx).text().to_string()
    }

    #[cfg(test)]
    pub(crate) fn in_form_for_test(&self) -> bool {
        self.in_form()
    }

    pub fn timings(&self) -> &Timings {
        &self.timings
    }

    /// Adds a source, or replaces the one with the same id (for example a rebuilt actions list).
    pub fn set_source(&mut self, source: Arc<dyn PaletteSource>) {
        match self.sources.iter_mut().find(|s| s.id() == source.id()) {
            Some(slot) => *slot = source,
            None => self.sources.push(source),
        }
    }

    pub fn remove_source(&mut self, id: &str) {
        self.sources.retain(|s| s.id() != id);
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.input.update(cx, |i, cx| i.set_theme(theme, cx));
        cx.notify();
    }

    /// Opens the palette (no-op when it already is), focuses the search field and queries the
    /// in-memory sources right away.
    pub fn open(&mut self, ctx: OpenContext, window: &mut Window, cx: &mut Context<Self>) {
        self.listen_to_input(window, cx);
        if self.open {
            self.input.read(cx).focus(window);
            return;
        }
        self.prev_focus = window.focused(cx);
        self.ctx = Arc::new(ctx.source_ctx());
        self.open = true;
        self.model.clear();
        self.query = Query::parse(&ctx.initial);
        self.input.update(cx, |i, cx| {
            i.set_text(&ctx.initial, cx);
            i.set_placeholder(self.query.scope.placeholder(), cx);
            i.set_read_only(false, cx);
        });
        self.input.read(cx).focus(window);
        self.run_query(true, cx);
        cx.notify();
    }

    pub fn toggle(&mut self, ctx: OpenContext, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        } else {
            self.open(ctx, window, cx);
        }
    }

    /// Closes the palette, gives the focus back and emits [`PaletteEvent::Closed`]. Drops every
    /// task and cache: a closed palette costs nothing.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.close_silently(window, cx);
        cx.emit(PaletteEvent::Closed);
    }

    fn close_silently(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.cancel.cancel();
        self.tasks.clear();
        self.pending = 0;
        self.model.clear();
        self.form_just_opened = false;
        self.ctx = Arc::new(SourceCtx::default());
        for s in &self.sources {
            s.on_close();
        }
        self.input.update(cx, |i, cx| {
            i.set_text("", cx);
            i.set_read_only(false, cx);
        });
        if let Some(prev) = self.prev_focus.take() {
            window.focus(&prev);
        }
        cx.notify();
    }

    // ---- querying ---------------------------------------------------------------------------

    fn on_text_changed(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let text = self.input.read(cx).text().to_string();
        if let Some(form) = &mut self.model.form {
            form.set_active_value(&text);
            cx.notify();
            return;
        }
        let query = Query::parse(&text);
        if query.scope != self.query.scope {
            self.input
                .update(cx, |i, cx| i.set_placeholder(query.scope.placeholder(), cx));
        }
        self.query = query;
        self.run_query(false, cx);
        cx.notify();
    }

    /// Starts a new generation: cancels the previous one and queries every applicable source on
    /// the background executor, merging answers as they arrive.
    fn run_query(&mut self, immediate: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.cancel.cancel();
        self.cancel = Cancel::new();
        self.tasks.clear();
        self.started = Instant::now();
        self.timings = Timings::default();

        let planned = plan(&self.sources, &self.query);
        self.model
            .results
            .begin(generation, |id| planned.iter().any(|(s, _)| s.id() == id));
        self.model.query_changed();
        self.pending = planned.len();
        self.model.relayout(self.query.is_empty());

        for (source, limit) in planned {
            let query = self.query.clone();
            let ctx = self.ctx.clone();
            let cancel = self.cancel.clone();
            let started = self.started;
            let wait = (!immediate && source.latency() == Latency::Store).then_some(DEBOUNCE);
            let task = cx.spawn(async move |this, cx| {
                if let Some(wait) = wait {
                    cx.background_executor().timer(wait).await;
                }
                let section = cx
                    .background_executor()
                    .spawn(async move { run_source(source.as_ref(), limit, &query, &ctx, &cancel) })
                    .await;
                let elapsed = started.elapsed();
                let _ = this.update(cx, |p, cx| p.on_section(generation, section, elapsed, cx));
            });
            self.tasks.push(task);
        }
    }

    fn on_section(
        &mut self,
        generation: u64,
        section: Section,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) {
        let id = section.id;
        if !self.open || !self.model.results.push(generation, section) {
            return;
        }
        self.pending = self.pending.saturating_sub(1);
        self.timings.first_results.get_or_insert(elapsed);
        self.timings.per_source.push((id, elapsed));
        self.model.relayout(self.query.is_empty());
        cx.notify();
    }

    // ---- actions ----------------------------------------------------------------------------

    fn in_form(&self) -> bool {
        self.model.form.is_some()
    }

    /// A row was activated (Enter or click in the motion-kit list): run its primary action.
    fn pick_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.select_by_key(key) {
            return;
        }
        self.confirm_selected(false, window, cx);
    }

    fn confirm_selected(&mut self, alt: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.confirm(alt) {
            Confirmed::Emit(event, effect) => {
                if let Some(effect) = effect {
                    self.apply_effect(&effect);
                }
                self.close_silently(window, cx);
                cx.emit(event);
                cx.emit(PaletteEvent::Closed);
            }
            Confirmed::FormOpened => self.open_form(cx),
            Confirmed::NextField => {
                self.sync_form_input(cx);
                // Enter walked to the next field: the card's highlight follows it.
                window.dispatch_action(Box::new(CommandNext), cx);
            }
            Confirmed::FormInvalid | Confirmed::Nothing => cx.notify(),
        }
    }

    fn apply_effect(&self, effect: &Effect) {
        let Some(db) = &self.db else { return };
        // Bookkeeping only: a failure must never stop the pick.
        match effect {
            Effect::SnippetUsed(id) => {
                let _ = db.record_snippet_use(*id);
            }
            Effect::PathOpened(path) => {
                let _ = db.mark_project_opened(path);
                let _ = db.record_visit(path);
            }
        }
    }

    /// The motion-kit card dismissed itself (Esc, scrim click, or after running a row). While the
    /// inline form is up, `Esc` returns to the list first; the dismissal that follows running the
    /// row that opened the form only takes the focus back (see `form_just_opened`).
    fn on_mk_dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        if self.in_form() {
            if self.form_just_opened {
                // The card ran the row that opened the form and restores the focus to the opener
                // right after; the field is still mounted, so take it back and keep the form.
                self.form_just_opened = false;
                self.input.read(cx).focus(window);
                return;
            }
            // Esc: back to the list first.
            self.leave_form(window, cx);
            return;
        }
        self.close(window, cx);
    }

    /// Esc in the inline form: back to the list.
    fn leave_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close_form();
        self.form_just_opened = false;
        let raw = self.query.rewritten(self.query.scope);
        self.input.update(cx, |i, cx| {
            i.set_text(&raw, cx);
            i.set_read_only(false, cx);
            i.set_placeholder(self.query.scope.placeholder(), cx);
        });
        self.input.read(cx).focus(window);
        self.run_query(true, cx);
        cx.notify();
    }

    /// An item with a form was picked: the card keeps running and shows the parameters as rows;
    /// the shared field holds the active value (the keyboard focus never leaves it).
    fn open_form(&mut self, cx: &mut Context<Self>) {
        self.form_just_opened = true;
        self.sync_form_input(cx);
        cx.notify();
    }

    /// `Tab` / `Shift+Tab`: the next / previous form field, or outside a form the next scope prefix.
    fn tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_form() {
            self.move_form_field(delta, cx);
            // Keep the card's own highlight on the same field.
            let action = if delta >= 0 {
                Box::new(CommandNext) as Box<dyn gpui::Action>
            } else {
                Box::new(CommandPrev) as Box<dyn gpui::Action>
            };
            window.dispatch_action(action, cx);
        } else {
            self.cycle_scope(delta, cx);
        }
    }

    /// Tab outside a form: next scope prefix.
    fn cycle_scope(&mut self, delta: isize, cx: &mut Context<Self>) {
        let scope = if delta >= 0 {
            self.query.scope.next()
        } else {
            self.query.scope.prev()
        };
        let raw = self.query.rewritten(scope);
        self.input.update(cx, |i, cx| i.set_text(&raw, cx));
        self.on_text_changed(cx);
    }

    fn move_form_field(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.model.form {
            f.move_active(delta.signum());
        }
        self.sync_form_input(cx);
    }

    /// `Home` / `End` in the form: first / last parameter.
    fn form_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.model.form
            && !f.is_empty()
        {
            f.active = if last { f.len() - 1 } else { 0 };
        }
        self.sync_form_input(cx);
    }

    fn move_selection(&mut self, delta: isize) {
        if !self.in_form() {
            self.model.move_selection(delta);
        }
    }

    /// `PageUp` / `PageDown`: move the model selection and ask the motion-kit list to follow so
    /// both stay on the same row (the alternative action uses the model selection).
    fn page_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_form() {
            return;
        }
        let before = self.model.selected_index() as isize;
        self.model.page_selection(delta);
        let steps = self.model.selected_index() as isize - before;
        for _ in 0..steps.abs() {
            let action = if steps > 0 {
                Box::new(CommandNext) as Box<dyn gpui::Action>
            } else {
                Box::new(CommandPrev) as Box<dyn gpui::Action>
            };
            window.dispatch_action(action, cx);
        }
    }

    /// Puts the active form field's value into the shared field.
    fn sync_form_input(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.model.form else { return };
        let value = form.active_value().to_string();
        let choice = form.active_is_choice();
        let hint = form
            .active_param()
            .map(|p| {
                p.default
                    .as_ref()
                    .map_or_else(|| p.name.clone(), |d| format!("{} ({d})", p.name))
            })
            .unwrap_or_default();
        self.input.update(cx, |i, cx| {
            i.set_text(&value, cx);
            i.set_read_only(choice, cx);
            i.set_placeholder(hint, cx);
        });
        cx.notify();
    }

    /// The active form parameter is a pick-one (its field is read-only: arrows cycle the options).
    fn on_choice(&self) -> bool {
        self.model
            .form
            .as_ref()
            .is_some_and(|f| f.active_is_choice())
    }

    fn cycle_choice(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.model.form
            && f.active_is_choice()
        {
            f.cycle_choice(delta);
            self.sync_form_input(cx);
        }
    }

    fn select_field(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        // This runs from the card's click handler, which dismisses right after: the form must
        // survive that dismissal (Esc comes through `on_mk_dismiss` without this flag).
        self.form_just_opened = true;
        if let Some(f) = &mut self.model.form {
            f.active = ix.min(f.len().saturating_sub(1));
        }
        self.input.read(cx).focus(window);
        self.sync_form_input(cx);
    }

    // ---- painting ---------------------------------------------------------------------------

    /// The merged rows as motion-kit command groups, in display order (or the open form's fields).
    fn command_groups(&self, this: &Entity<Self>) -> Vec<CommandGroup> {
        if self.in_form() {
            return self.form_groups(this);
        }
        let mut groups = Vec::new();
        let mut title: SharedString = SharedString::default();
        let mut items: Vec<CommandItem> = Vec::new();
        for row in &self.model.rows {
            match row {
                LayoutRow::Header(section) => {
                    if !items.is_empty() {
                        groups.push(CommandGroup::new(title.clone(), std::mem::take(&mut items)));
                    }
                    title = SharedString::from(*section);
                }
                LayoutRow::Item(item) => items.push(self.command_item(item, this)),
            }
        }
        if !items.is_empty() {
            groups.push(CommandGroup::new(title, items));
        }
        groups
    }

    /// The parameters as rows: the active one is the card's highlighted row, the field above edits
    /// it, and the preview is a disabled row at the bottom.
    fn form_groups(&self, this: &Entity<Self>) -> Vec<CommandGroup> {
        let Some(form) = &self.model.form else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        for (i, p) in form.spec.params.iter().enumerate() {
            let value = form.values.get(i).cloned().unwrap_or_default();
            let label: SharedString = p.name.replace(['_', '-'], " ").into();
            let description: SharedString = if p.options.is_empty() {
                if value.is_empty() {
                    "Escribe un valor".into()
                } else {
                    value.into()
                }
            } else {
                format!("{value}   ·   {}", p.options.join(" / ")).into()
            };
            let entity = this.clone();
            rows.push(
                CommandItem::new(format!("form:{i}"), label)
                    .description(description)
                    .on_select(move |window, cx| {
                        entity.update(cx, |palette, cx| palette.select_field(i, window, cx));
                    }),
            );
        }
        let preview = match form.preview() {
            Ok(line) => line,
            Err(e) => form.error.clone().unwrap_or(e),
        };
        let preview = CommandItem::new("form:preview", preview).disabled(true);
        vec![
            CommandGroup::new("Parámetros", rows),
            CommandGroup::new("Vista previa", [preview]),
        ]
    }

    fn command_item(&self, item: &PaletteItem, this: &Entity<Self>) -> CommandItem {
        let mut command = CommandItem::new(item.key.clone(), item.title.clone());
        if let Some(subtitle) = &item.subtitle {
            command = command.description(subtitle.clone());
        }
        if let Some(meta) = &item.meta {
            command = command.shortcut(meta.clone());
        }
        if let Some(icon) = item.icon {
            command = command.icon(icon);
        }
        let entity = this.clone();
        let key = item.key.clone();
        command.on_select(move |window, cx| {
            entity.update(cx, |palette, cx| palette.pick_key(&key, window, cx));
        })
    }

    fn empty_label(&self) -> SharedString {
        if self.pending > 0 {
            SharedString::from("Buscando…")
        } else if self.query.is_empty() {
            SharedString::from("Nada que mostrar")
        } else {
            SharedString::from(format!("Sin resultados para «{}»", self.query.text))
        }
    }

    fn render_palette(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let this = cx.entity();
        let dismiss = this.clone();
        // The sources already ranked and filtered the rows (and tokenise better: several words,
        // accents, database ranking), so the card shows them as given (`filtered_externally`).
        // Its query is only a signal: a new generation resets its highlight and scroll to the top.
        let query_signal: SharedString = " ".repeat(self.generation as usize).into();
        let groups = self.command_groups(&this);
        let card = MkCommandPalette::new("selachi-command-palette", &theme)
            .open(self.open)
            .input(self.input.clone())
            .query(query_signal)
            .filtered_externally(true)
            .groups(groups)
            .empty_label(self.empty_label())
            .on_dismiss(move |window, cx| {
                dismiss.update(cx, |palette, cx| palette.on_mk_dismiss(window, cx));
            });

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .key_context(CONTEXT)
            // Mirror the list cursor so Ctrl+Enter (the alternative action) targets the row the
            // motion-kit card has highlighted. The card handles the move right after this.
            .capture_action(cx.listener(|this, _: &text_act::Up, _, cx| {
                if this.in_form() {
                    this.move_form_field(-1, cx);
                } else {
                    this.move_selection(-1);
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Down, _, cx| {
                if this.in_form() {
                    this.move_form_field(1, cx);
                } else {
                    this.move_selection(1);
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Home, _, cx| {
                if this.in_form() {
                    this.form_edge(false, cx);
                } else {
                    this.model.select_first();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::End, _, cx| {
                if this.in_form() {
                    this.form_edge(true, cx);
                } else {
                    this.model.select_last();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::TabKey, window, cx| {
                this.tab(1, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &text_act::BackTab, window, cx| {
                this.tab(-1, window, cx);
                cx.stop_propagation();
            }))
            // In the form, Enter walks the fields / submits; in the list the card executes the
            // highlighted row on its own.
            .capture_action(cx.listener(|this, _: &text_act::Enter, window, cx| {
                if this.in_form() {
                    this.confirm_selected(false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::CtrlEnter, window, cx| {
                this.confirm_selected(true, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &text_act::Left, _, cx| {
                if this.in_form() && this.on_choice() {
                    this.cycle_choice(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Right, _, cx| {
                if this.in_form() && this.on_choice() {
                    this.cycle_choice(1, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                this.move_selection(1);
                window.dispatch_action(Box::new(CommandNext), cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, window, cx| {
                this.move_selection(-1);
                window.dispatch_action(Box::new(CommandPrev), cx);
            }))
            .on_action(cx.listener(|this, _: &PageDown, window, cx| {
                this.page_selection(7, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PageUp, window, cx| {
                this.page_selection(-7, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                this.confirm_selected(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ConfirmAlt, window, cx| {
                this.confirm_selected(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                this.on_mk_dismiss(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                this.close(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextScope, _, cx| this.cycle_scope(1, cx)))
            .on_action(cx.listener(|this, _: &PrevScope, _, cx| this.cycle_scope(-1, cx)))
            .child(card)
            .into_any_element()
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_palette(cx)
    }
}
