//! The gpui view of the layout panel.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable, IntoElement, Render,
    ScrollHandle, SharedString, Subscription, Window, div, prelude::*, px,
};
use store::{BuiltinPreset, LayoutConfig, PresetId, ResolvedLayout};
use theme::{Radius, Theme};
use ui_kit::{Icon, MeasuredWidth, ScrollArea, TextField, TextFieldEvent, icon};

use crate::state::{LayoutState, Scope, builtin_description, builtin_name};
use crate::{FocusNextField, FocusPrevField, PANEL_CONTEXT};

mod controls;
mod presets;
mod sections;

/// Width of the panel content in px.
pub const PANEL_WIDTH: f32 = 560.0;
const PAD: f32 = 14.0;
const CARD_W: f32 = 101.0;
/// Below this measured width a row puts its control under the label.
const STACK_BELOW: f32 = 480.0;
/// A segmented control with this many segments is compact, and its row stacks ([`LayoutPanel::row_wide`]).
const WIDE_SEG: usize = 4;
/// Blocks of the scroll column: header, presets, tabs, sidebar, titlebar, zones, look.
const BLOCKS: usize = 7;

/// Buttons the titlebar can show, in display order: `(id, label)`. `review` opens the review tab
/// and `layout` is this panel's own popover.
const TITLEBAR_BUTTONS: [(&str, &str); 7] = [
    ("git", "Git"),
    ("files", "Archivos"),
    ("procs", "Procesos"),
    ("usage", "Uso"),
    ("review", "Revisión"),
    ("attention", "Atención"),
    ("layout", "Layout"),
];

type ChangeFn = Rc<dyn Fn(LayoutConfig, &mut Window, &mut App) + 'static>;

/// A one-line status under the preset row (export / import results, validation errors).
struct Message {
    text: String,
    error: bool,
}

/// The layout customization panel. Build it with [`layout_panel`].
pub struct LayoutPanel {
    state: LayoutState,
    theme: Theme,
    on_change: ChangeFn,
    root_focus: FocusHandle,
    /// Roving lists: one tab stop each, the arrows (`StepPrev` / `StepNext`) move the selection.
    presets_focus: FocusHandle,
    splits_focus: FocusHandle,
    /// One non-tab-stop handle per block of the scroll column, to scroll the block that holds the
    /// focus into view after `Tab` (see `reveal_focus`).
    blocks: [FocusHandle; BLOCKS],
    naming: Option<Entity<TextField>>,
    _naming_sub: Option<Subscription>,
    message: Option<Message>,
    scroll: ScrollHandle,
    /// Child index of each block in the scroll container.
    block_ix: [usize; BLOCKS],
    /// The built-in presets, already resolved and normalized: their thumbnails never change, so
    /// `render` does not rebuild them on every frame (hovering a control repaints the panel).
    builtins: Vec<(PresetId, String, &'static str, ResolvedLayout)>,
    /// The zone width really measured (the panel is a popover, a tab or a Settings block).
    measured: MeasuredWidth,
    /// Rows stack their control under the label (decided each frame from `measured`).
    stacked: bool,
    /// Hosted inside another screen (Settings > Diseño): full width, no card chrome, no own scroll.
    embedded: bool,
}

/// Create the panel.
///
/// * `initial`: the `[layout]` section of the config.
/// * `cwd`: working directory of the active terminal, enabling the "Este proyecto" scope.
/// * `on_change`: called (deferred, never re-entrantly) with the full new `LayoutConfig` after
///   every change. Sliders emit while dragging, so persist it with a debounce.
pub fn layout_panel(
    initial: LayoutConfig,
    cwd: Option<PathBuf>,
    theme: Theme,
    on_change: impl Fn(LayoutConfig, &mut Window, &mut App) + 'static,
    cx: &mut App,
) -> Entity<LayoutPanel> {
    let builtins = BuiltinPreset::ALL
        .iter()
        .map(|b| {
            let mut l = ResolvedLayout::builtin(*b);
            let _ = l.normalize();
            (
                PresetId::Builtin(*b),
                builtin_name(*b).to_string(),
                builtin_description(*b),
                l,
            )
        })
        .collect();
    cx.new(|cx| LayoutPanel {
        state: LayoutState::new(initial, cwd),
        theme,
        on_change: Rc::new(on_change),
        root_focus: cx.focus_handle(),
        presets_focus: cx.focus_handle().tab_stop(true),
        splits_focus: cx.focus_handle().tab_stop(true),
        blocks: std::array::from_fn(|_| cx.focus_handle()),
        naming: None,
        _naming_sub: None,
        message: None,
        scroll: ScrollHandle::new(),
        block_ix: [0, 1, 2, 3, 4, 5, 6],
        builtins,
        measured: MeasuredWidth::new(STACK_BELOW),
        stacked: false,
        embedded: false,
    })
}

impl Focusable for LayoutPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl LayoutPanel {
    /// Embedded mode (Settings > Diseño): the panel takes the full width of its host, drops the
    /// 560 px card (background, rounded corners) and its own scroll area (the host scrolls).
    pub fn set_embedded(&mut self, embedded: bool, cx: &mut Context<Self>) {
        if self.embedded != embedded {
            self.embedded = embedded;
            cx.notify();
        }
    }

    pub fn is_embedded(&self) -> bool {
        self.embedded
    }

    /// Follow a theme change.
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        if let Some(n) = &self.naming {
            n.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        cx.notify();
    }

    /// Follow a config hot reload. Identical configs (the echo of our own change) are ignored.
    pub fn set_config(&mut self, config: LayoutConfig, cx: &mut Context<Self>) {
        if *self.state.config() != config {
            self.state.set_config(config);
            cx.notify();
        }
    }

    /// The working directory of the active terminal changed.
    pub fn set_cwd(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        self.state.set_cwd(cwd);
        cx.notify();
    }

    /// The layout currently shown (resolved for the scope being edited).
    pub fn layout(&self) -> ResolvedLayout {
        self.state.layout()
    }

    pub fn config(&self) -> &LayoutConfig {
        self.state.config()
    }

    pub fn scope(&self) -> Scope {
        self.state.scope()
    }

    /// Move the keyboard focus into the panel (call when the popover opens).
    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.root_focus);
    }

    /// Scroll the block that holds the focused control into view (after Tab / Shift+Tab).
    fn reveal_focus(&self, window: &Window, cx: &App) {
        if let Some(slot) = self
            .blocks
            .iter()
            .position(|h| h.contains_focused(window, cx))
        {
            self.scroll.scroll_to_item(self.block_ix[slot]);
        }
    }

    /// Scroll the panel to its end (screenshots, tests).
    pub fn scroll_to_end(&self) {
        self.scroll.scroll_to_bottom();
    }

    // -------------------------------------------------------------------------------------
    // Actions
    // -------------------------------------------------------------------------------------

    fn emit(&mut self, changed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if changed {
            let f = self.on_change.clone();
            let config = self.state.config().clone();
            window.defer(cx, move |window, cx| f(config, window, cx));
        }
        cx.notify();
    }

    /// Apply a programmatic change to the layout of the current scope (a palette command, a
    /// shortcut): same path as the controls, so it is diffed, validated and reported the same.
    pub fn edit_layout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut ResolvedLayout),
    ) {
        self.edit(window, cx, f);
    }

    fn edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut ResolvedLayout),
    ) {
        self.message = None;
        let changed = self.state.apply(f);
        self.emit(changed, window, cx);
    }

    fn pick_preset(&mut self, id: PresetId, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        let changed = self.state.select_preset(id);
        self.emit(changed, window, cx);
    }

    /// The arrow keys on the preset grid: pick the neighbour of the active card.
    fn step_preset(
        &mut self,
        ids: &[PresetId],
        active: Option<usize>,
        dir: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix = stepped(active, ids.len(), dir);
        if let Some(id) = ids.get(ix).cloned()
            && Some(ix) != active
        {
            self.pick_preset(id, window, cx);
        }
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        let changed = self.state.reset();
        self.emit(changed, window, cx);
    }

    fn remove_override(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        let changed = self.state.remove_project_override();
        self.emit(changed, window, cx);
    }

    /// Switch between editing the global layout and this project's override.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.message = None;
        self.state.set_scope(scope);
        cx.notify();
    }

    fn start_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = self.theme;
        let field = cx.new(|cx| TextField::new(theme, cx).placeholder("Nombre del preset"));
        self._naming_sub = Some(cx.subscribe_in(
            &field,
            window,
            |this, _, event: &TextFieldEvent, window, cx| match event {
                TextFieldEvent::Submit => this.confirm_naming(window, cx),
                TextFieldEvent::Cancel => this.cancel_naming(window, cx),
                _ => {}
            },
        ));
        window.focus(&field.focus_handle(cx));
        self.naming = Some(field);
        self.message = None;
        cx.notify();
    }

    fn cancel_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.naming = None;
        self._naming_sub = None;
        window.focus(&self.root_focus);
        cx.notify();
    }

    fn confirm_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = &self.naming else { return };
        let name = field.read(cx).text().to_string();
        match self.state.save_custom_preset(&name) {
            Ok(()) => {
                self.message = Some(Message {
                    text: format!("Preset \"{}\" guardado", name.trim()),
                    error: false,
                });
                self.naming = None;
                self._naming_sub = None;
                window.focus(&self.root_focus);
                self.emit(true, window, cx);
            }
            Err(e) => {
                self.message = Some(Message {
                    text: e,
                    error: true,
                });
                cx.notify();
            }
        }
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.state.export_toml()));
        self.message = Some(Message {
            text: "TOML del layout copiado al portapapeles".into(),
            error: false,
        });
        cx.notify();
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) else {
            self.message = Some(Message {
                text: "El portapapeles no tiene texto".into(),
                error: true,
            });
            cx.notify();
            return;
        };
        match self.state.import_toml(&text) {
            Ok(name) => {
                self.message = Some(Message {
                    text: format!("Preset \"{name}\" importado"),
                    error: false,
                });
                self.emit(true, window, cx);
            }
            Err(e) => {
                self.message = Some(Message {
                    text: e,
                    error: true,
                });
                cx.notify();
            }
        }
    }

    fn delete_preset(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let removed = self.state.delete_custom_preset(name);
        self.message = None;
        self.emit(removed, window, cx);
    }

    fn notes(&self) -> Option<Div> {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let warnings = self.state.warnings();
        if warnings.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .px(px(4.0))
                .children(warnings.iter().map(|w| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(Icon::Alert, 14.0, c.muted))
                        .child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from(w.clone())),
                        )
                })),
        )
    }
}

/// Stable element-id key of a preset: its name, tagged so a custom preset that shares a built-in
/// name never collides with it (and survives other presets being added or deleted).
fn preset_key(id: &PresetId) -> String {
    match id {
        PresetId::Builtin(b) => format!("b-{}", builtin_name(*b)),
        PresetId::Custom(name) => format!("c-{name}"),
    }
}

/// The neighbour of `current` in a roving list of `len` items: `dir` < 0 is the previous one
/// (the first when nothing is selected), `dir` > 0 the next one; it clamps at both ends.
fn stepped(current: Option<usize>, len: usize, dir: isize) -> usize {
    let last = len.saturating_sub(1);
    match (current, dir < 0) {
        (None, _) => 0,
        (Some(s), true) => s.saturating_sub(1),
        (Some(s), false) => (s + 1).min(last),
    }
}

impl Render for LayoutPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let layout = self.state.layout();
        let max_h = (f32::from(window.viewport_size().height) - 96.0).clamp(280.0, 880.0);
        self.stacked = self.measured.narrow(window);

        let header = self.header(&layout, cx);
        let notes = self.notes();
        let presets = self.presets(window, cx);
        let [tabs, sidebar, titlebar, zones, look] = self.fine_options(&layout, window, cx);
        // Child index of each block in the scroll container (see `reveal_focus`).
        let first = 1 + usize::from(notes.is_some());
        self.block_ix = [
            0,
            first,
            first + 1,
            first + 2,
            first + 3,
            first + 4,
            first + 5,
        ];
        let embedded = self.embedded;
        let blocks = &self.blocks;
        let block = |ix: usize, el: Div| div().track_focus(&blocks[ix]).child(el);
        let stack = div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(block(0, header))
            .children(notes)
            .child(block(1, presets))
            .child(block(2, tabs))
            .child(block(3, sidebar))
            .child(block(4, titlebar))
            .child(block(5, zones))
            .child(block(6, look));

        div()
            .key_context(PANEL_CONTEXT)
            .track_focus(&self.root_focus)
            .on_action(cx.listener(|this, _: &FocusNextField, window, cx| {
                window.focus_next();
                this.reveal_focus(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FocusPrevField, window, cx| {
                window.focus_prev();
                this.reveal_focus(window, cx);
                cx.notify();
            }))
            .relative()
            .when(!embedded, |d| {
                d.w(px(PANEL_WIDTH))
                    .flex_none()
                    .rounded(px(Radius::SM))
                    .bg(c.surface_2)
            })
            .when(embedded, |d| d.w_full().min_w_0())
            .text_color(c.text)
            .font_family(t.typography.ui_family)
            .text_size(px(t.typography.ui_size_md))
            .child(self.measured.probe())
            .child(if embedded {
                stack.into_any_element()
            } else {
                // The standalone panel scrolls inside its own cap; embedded it grows with its host.
                ScrollArea::new("layout-panel-scroll", &t)
                    .max_h(px(max_h))
                    .track_scroll(self.scroll.clone())
                    .p(px(PAD))
                    .child(stack)
                    .into_any_element()
            })
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
