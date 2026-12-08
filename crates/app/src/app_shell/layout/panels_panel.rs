//! The «Paneles» picker: its global, its events and the [`PanelsPanel`] entity.
//! Moved out of `layout.rs`.

use super::*;
use gpui::{Bounds, ElementId, EventEmitter, Global, Pixels};
use ui_kit::{
    Align, Button, Card, CommandGroup, CommandItem, CommandPalette, Icon, ListRow, Positioned,
    ScrollArea, Side, TextField, TextFieldEvent, text_field::act as tf_act,
};

/// The panel selector (rail button / `Ctrl+Shift+P`): a floating «Paneles» card over the window.
pub(crate) struct PanelsUi {
    pub(crate) panel: Entity<PanelsPanel>,
}

impl Global for PanelsUi {}

/// What the picker asks of the shell.
pub(crate) enum PanelsPanelEvent {
    /// The user picked a panel: show it (never toggle it closed).
    Open(PanelId),
    /// The user picked a zone of the «Abrir en…» row: mount it there.
    OpenIn(PanelId, PanelZone),
}

/// The first zone in the preference order that `zones` allows: Right, Sidebar, Main, Bottom.
pub(crate) fn panel_target_zone(zones: &[PanelZone]) -> Option<PanelZone> {
    [
        PanelZone::Right,
        PanelZone::Sidebar,
        PanelZone::Main,
        PanelZone::Bottom,
    ]
    .into_iter()
    .find(|z| zones.contains(z))
}

/// Stable order of the zones in the picker groups.
fn zone_order(zone: PanelZone) -> usize {
    match zone {
        PanelZone::Sidebar => 0,
        PanelZone::Main => 1,
        PanelZone::Right => 2,
        PanelZone::Bottom => 3,
    }
}

// ---------------------------------------------------------------------------------------------
// The «Paneles» picker
// ---------------------------------------------------------------------------------------------

/// Number of panels from which the picker shows its search box.
const PICKER_SEARCH_FROM: usize = 9;

/// Width of the anchored picker card.
const PICKER_W: f32 = 300.0;
/// Gap between the trigger and the anchored card.
const PICKER_GAP: f32 = 6.0;

/// One registered panel as the picker lists it.
#[derive(Clone)]
struct PanelRow {
    id: PanelId,
    title: SharedString,
    icon: Icon,
    zones: &'static [PanelZone],
}

/// How the picker is presented: the centered modal ([`Dialog`]) the shortcut opens, or the
/// popover anchored to the button that opened it.
#[derive(Clone, Copy)]
pub(crate) enum PanelsMode {
    Centered,
    Anchored { bounds: Bounds<Pixels>, side: Side },
}

pub(crate) struct PanelsPanel {
    theme: Theme,
    open: bool,
    pub(crate) mode: PanelsMode,
    query: String,
    /// The row the keyboard is on (`Up`/`Down` move it, `Enter` opens it).
    highlight: usize,
    /// Where the focus was before an anchored open: closing returns it there.
    prev_focus: Option<FocusHandle>,
    focus: FocusHandle,
    search: Entity<TextField>,
    _search_sub: Option<Subscription>,
}

impl PanelsPanel {
    pub(super) fn new(theme: Theme, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextField::new(theme, cx).placeholder("Buscar paneles…"));
        let mut this = Self {
            theme,
            open: false,
            mode: PanelsMode::Centered,
            query: String::new(),
            highlight: 0,
            prev_focus: None,
            focus: cx.focus_handle(),
            search,
            _search_sub: None,
        };
        this._search_sub = Some(cx.subscribe(
            &this.search,
            |this, field, event: &TextFieldEvent, cx| match event {
                TextFieldEvent::Changed => {
                    this.query = field.read(cx).text().to_string();
                    this.highlight = 0;
                    cx.notify();
                }
                // Enter/Esc are captured by the card (they need the window); this is the fallback
                // for a bare `TextFieldEvent::Submit` coming from somewhere else.
                TextFieldEvent::Submit => this.submit(cx),
                _ => {}
            },
        ));
        this
    }
}

impl PanelsPanel {
    fn registry_rows(cx: &App) -> Vec<PanelRow> {
        let mut rows: Vec<PanelRow> = cx
            .try_global::<PanelRegistry>()
            .map(|reg| {
                reg.all()
                    .map(|p| PanelRow {
                        id: p.id(),
                        title: p.title(),
                        icon: p.icon(),
                        zones: p.allowed_zones(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        rows.sort_by_key(|r| {
            let zone_ix = panel_target_zone(r.zones).map_or(4, zone_order);
            (zone_ix, r.title.to_lowercase())
        });
        rows
    }

    fn visible(&self, cx: &App) -> Vec<PanelRow> {
        let words: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        Self::registry_rows(cx)
            .into_iter()
            .filter(|r| {
                let hay = format!("{} {}", r.title.to_lowercase(), r.id.as_str()).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect()
    }

    fn wants_search(&self, cx: &App) -> bool {
        Self::registry_rows(cx).len() >= PICKER_SEARCH_FROM
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Clears the query and the keyboard row, and empties the search box.
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.query.clear();
        self.highlight = 0;
        self.search.update(cx, |f, cx| f.set_text("", cx));
    }

    /// Shared bookkeeping of both presentations: remembers the previous focus, resets the query
    /// and gives the search box (or the card) the focus.
    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        self.prev_focus = window.focused(cx);
        self.reset(cx);
        self.focus_input(window, cx);
        cx.notify();
    }

    fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wants_search(cx) {
            self.search.read(cx).focus(window);
        } else {
            window.focus(&self.focus);
        }
    }

    /// `Ctrl+Shift+P` / the palette: a centered modal with a dimmed backdrop.
    pub(crate) fn open_centered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = PanelsMode::Centered;
        self.begin(window, cx);
        // The `Dialog` focuses its own surface when it first renders; bring the search box back
        // on the next frame so the user can type straight away.
        if self.wants_search(cx) {
            let search = self.search.clone();
            window.on_next_frame(move |window, cx| search.read(cx).focus(window));
        }
    }

    /// The titlebar / rail button: a popover anchored to `bounds` (flips and clamps so it never
    /// leaves the window).
    pub(crate) fn open_at(
        &mut self,
        bounds: Bounds<Pixels>,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mode = PanelsMode::Anchored { bounds, side };
        self.begin(window, cx);
    }

    /// Closes without touching the focus (the toggle path; the centered `Dialog` restores it).
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.prev_focus = None;
        self.reset(cx);
        cx.notify();
    }

    /// Closes an anchored popover and returns the focus to where it was.
    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.reset(cx);
        if let PanelsMode::Anchored { .. } = self.mode
            && let Some(prev) = self.prev_focus.take()
        {
            window.focus(&prev);
        }
        cx.notify();
    }

    pub(crate) fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.query = query.to_string();
        self.highlight = 0;
        self.search.update(cx, |f, cx| f.set_text(query, cx));
        cx.notify();
    }

    pub(crate) fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.search.update(cx, |f, cx| f.set_theme(theme, cx));
        cx.notify();
    }

    fn choose(&mut self, id: PanelId, cx: &mut Context<Self>) {
        self.open = false;
        self.prev_focus = None;
        self.reset(cx);
        cx.emit(PanelsPanelEvent::Open(id));
        cx.notify();
    }

    /// The «Abrir en…» row: the panel goes to the exact zone the user clicked.
    fn choose_zone(&mut self, id: PanelId, zone: PanelZone, cx: &mut Context<Self>) {
        self.open = false;
        self.prev_focus = None;
        self.reset(cx);
        cx.emit(PanelsPanelEvent::OpenIn(id, zone));
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let rows = self.visible(cx);
        let row = rows
            .get(self.highlight)
            .or_else(|| rows.first())
            .map(|r| r.id.clone());
        if let Some(id) = row {
            self.choose(id, cx);
        }
    }

    /// Moves the keyboard row `delta` steps, wrapping.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.visible(cx).len();
        if len == 0 {
            return;
        }
        self.highlight = (self.highlight as isize + delta).rem_euclid(len as isize) as usize;
        cx.notify();
    }

    /// The rows plus (when it fits) the search box. `with_header` adds the «Paneles» label used by
    /// the anchored card; the [`Dialog`] already has its own title.
    fn body(&self, me: &Entity<Self>, cx: &App, with_header: bool) -> Div {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let rows = self.visible(cx);
        let highlighted = rows
            .get(self.highlight)
            .or_else(|| rows.first())
            .map(|r| (r.id.clone(), r.zones));
        let mut list = ScrollArea::new("panels-picker-list", &theme).max_h(px(360.0));
        if rows.is_empty() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child("Sin paneles"),
            );
        }
        let mut group: Option<PanelZone> = None;
        for (ix, row) in rows.into_iter().enumerate() {
            let zone = panel_target_zone(row.zones);
            if zone != group {
                group = zone;
                if let Some(z) = zone {
                    list = list.child(
                        div()
                            .px(px(8.0))
                            .pt(px(6.0))
                            .pb(px(2.0))
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(panel_api::zone_label(z)),
                    );
                }
            }
            let pick = me.clone();
            let id = row.id.clone();
            let meta = zone.map(panel_api::zone_label).unwrap_or("");
            list = list.child(
                ListRow::new(
                    ElementId::Name(format!("picker-{}", row.id.as_str()).into()),
                    &theme,
                )
                .icon(row.icon)
                .title(row.title)
                .meta(meta)
                .selected(ix == self.highlight)
                .on_click(move |_, _, cx| {
                    pick.update(cx, |p, cx| p.choose(id.clone(), cx));
                }),
            );
        }
        let mut content = div().w_full().flex().flex_col().gap(px(4.0));
        if with_header {
            content = content.child(
                div()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("Paneles"),
            );
        }
        content = content.children(
            self.wants_search(cx)
                .then(|| div().px(px(2.0)).child(self.search.clone())),
        );
        content = content.child(list);
        if let Some((id, zones)) = highlighted {
            let mut zone_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .pt(px(2.0))
                .flex_wrap()
                .child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child("Abrir en"),
                );
            for zone in zones {
                let pick = me.clone();
                let id = id.clone();
                let pill = Button::ghost(
                    format!("pick-zone-{}", zone_key(*zone)),
                    &theme,
                    panel_api::zone_label(*zone),
                )
                .on_click(move |_, _, cx| {
                    pick.update(cx, |p, cx| p.choose_zone(id.clone(), *zone, cx));
                });
                zone_row = zone_row.child(pill);
            }
            content = content.child(zone_row);
        }
        content
    }

    /// Wraps the content with the keyboard: `Up`/`Down`/`Enter` are captured even while the search
    /// box has the focus (they would otherwise move the text cursor). `Cancel` (Esc) closes an
    /// anchored popover with the window needed to restore the focus.
    fn keyed(&self, me: &Entity<Self>, cx: &mut Context<Self>, content: Div) -> Div {
        let content = content
            .capture_action({
                let m = me.clone();
                move |_: &tf_act::Down, _, cx| {
                    m.update(cx, |p, cx| p.step(1, cx));
                    cx.stop_propagation();
                }
            })
            .capture_action({
                let m = me.clone();
                move |_: &tf_act::Up, _, cx| {
                    m.update(cx, |p, cx| p.step(-1, cx));
                    cx.stop_propagation();
                }
            })
            .capture_action({
                let m = me.clone();
                move |_: &tf_act::Enter, _, cx| {
                    m.update(cx, |p, cx| p.submit(cx));
                    cx.stop_propagation();
                }
            });
        let content = content.capture_action({
            let m = me.clone();
            move |_: &tf_act::Cancel, window, cx| {
                m.update(cx, |p, cx| p.dismiss(window, cx));
                cx.stop_propagation();
            }
        });
        content.track_focus(&self.focus).on_key_down(cx.listener(
            |this, event: &gpui::KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                "escape" => this.dismiss(window, cx),
                "down" => this.step(1, cx),
                "up" => this.step(-1, cx),
                "enter" => this.submit(cx),
                _ => {}
            },
        ))
    }

    /// The centered modal: the library [`CommandPalette`] (its own fuzzy search, grouped rows,
    /// keyboard navigation, Esc and focus restoration). «Paneles» opens each panel in its
    /// preferred zone; the «Abrir en…» groups mount it in an exact zone.
    fn render_centered(&self, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity();
        let rows = Self::registry_rows(cx);
        let mut default_items = Vec::with_capacity(rows.len());
        for row in &rows {
            let pick = me.clone();
            let id = row.id.clone();
            let zones = row
                .zones
                .iter()
                .map(|z| panel_api::zone_label(*z))
                .collect::<Vec<_>>()
                .join(" · ");
            default_items.push(
                CommandItem::new(
                    SharedString::from(format!("open:{}", row.id.as_str())),
                    row.title.clone(),
                )
                .icon(row.icon)
                .description(zones)
                .on_select(move |_, cx| {
                    pick.update(cx, |p, cx| p.choose(id.clone(), cx));
                }),
            );
        }
        let mut groups = vec![CommandGroup::new("Paneles", default_items)];
        for zone in [
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Right,
            PanelZone::Bottom,
        ] {
            let mut items = Vec::new();
            for row in rows.iter().filter(|r| r.zones.contains(&zone)) {
                let pick = me.clone();
                let id = row.id.clone();
                items.push(
                    CommandItem::new(
                        SharedString::from(format!("open:{}:{}", row.id.as_str(), zone_key(zone))),
                        row.title.clone(),
                    )
                    .icon(row.icon)
                    .shortcut(panel_api::zone_label(zone))
                    .on_select(move |_, cx| {
                        pick.update(cx, |p, cx| p.choose_zone(id.clone(), zone, cx));
                    }),
                );
            }
            if !items.is_empty() {
                groups.push(CommandGroup::new(
                    SharedString::from(format!("Abrir en · {}", panel_api::zone_label(zone))),
                    items,
                ));
            }
        }
        let close = me;
        CommandPalette::new("panels-picker-palette", &self.theme)
            .open(self.open)
            .input(self.search.clone())
            .groups(groups)
            .placeholder("Buscar paneles…")
            .empty_label("Sin paneles")
            .on_dismiss(move |_window, cx| close.update(cx, |p, cx| p.close(cx)))
            .into_any_element()
    }

    /// The anchored popover: [`Positioned`] places the card next to the trigger and flips/clamps it
    /// inside the window. A transparent, occluding layer closes it on an outside click.
    fn render_anchored(
        &self,
        bounds: Bounds<Pixels>,
        side: Side,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.open {
            return div().into_any_element();
        }
        let me = cx.entity();
        let dismiss = me.clone();
        let content = self.body(&me, cx, true);
        let content = self.keyed(&me, cx, content);
        let card = Card::new(&self.theme)
            .w(px(PICKER_W))
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(content);
        let panel = Positioned::new(bounds)
            .preferred_side(side)
            .align(Align::Start)
            .offset(px(PICKER_GAP))
            .margin(px(8.0))
            .flip(true)
            .clamp(true)
            .child(
                div()
                    .debug_selector(|| "panels-picker-card".to_string())
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(card),
            );
        div()
            .id("panels-picker")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                dismiss.update(cx, |p, cx| p.dismiss(window, cx));
            })
            .child(panel)
            .into_any_element()
    }
}

impl EventEmitter<PanelsPanelEvent> for PanelsPanel {}

impl Render for PanelsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.mode {
            PanelsMode::Centered => self.render_centered(cx),
            PanelsMode::Anchored { bounds, side } => self.render_anchored(bounds, side, cx),
        }
    }
}
