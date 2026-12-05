//! Copy and selection in the chat view (PLAN 21.1): selectable text per row, the hover action bar
//! of a message ("Copiar" and the `⋯` menu), "Copiar conversación" in the thread header, "Copiar
//! salida" for commands, the "Ocultar secretos al copiar" toggles and the "Copiado · incluye N
//! secretos ocultos" hint. Pure model in [`crate::copy`]; the selection engine is `ui_kit`'s.

use std::time::Duration;

use chat_core::ThreadId;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, DispatchPhase, IntoElement,
    MouseExitEvent, MouseMoveEvent, ParentElement as _, Pixels, Point, SharedString, Styled as _,
    Window, canvas, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{
    Button, Gap, Icon, IconButton, MenuItem, Placement, Popover, Segments, SelectableText,
    SelectionGroup, icon,
};

use crate::chat_view::ChatView;
use crate::copy::{
    CopyKind, CopySettings, conversation_markdown, copied_label, markdown_to_plain, prepare,
    quote_markdown,
};
use crate::hub::ChatEvent;
use crate::rows::{ChatRow, RowKey, RowKind};
use crate::widgets::menu_row;

/// How long a message's action bar outlives the pointer leaving its row (and its bar): long
/// enough to cross a gap or overshoot, short enough to feel immediate. The timer only runs while
/// the pointer is away.
const BAR_GRACE: Duration = Duration::from_millis(150);

/// Which text a "Copiar" of a message produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyMode {
    /// The original Markdown, fences included.
    Markdown,
    /// No syntax, no fences.
    Plain,
}

/// The line under the conversation after a copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Toast {
    pub text: String,
    /// Redaction removed something: shown in the warning tone.
    pub hidden: bool,
}

/// Which popover menu is open besides the composer's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CopyMenu {
    Message(RowKey),
    Thread,
}

impl ChatView {
    /// The selection group of `(row, sub)`, created on first use. Its copies go through
    /// [`Self::copy_out`] with the redaction policy of `kind`.
    pub(crate) fn group_for(
        &mut self,
        key: &RowKey,
        sub: u8,
        kind: CopyKind,
        cx: &mut Context<Self>,
    ) -> SelectionGroup {
        if let Some(g) = self.selections.get(&(key.clone(), sub)) {
            return g.clone();
        }
        // Not a tab stop: dozens of rows would make Tab useless. A click focuses the group, and
        // from there Ctrl+C / Ctrl+A work.
        let g = SelectionGroup::with_tab_stop(false, cx);
        let this = cx.entity().downgrade();
        g.on_copy(move |text, _, cx| {
            this.update(cx, |v, cx| v.copy_out(text, kind, cx)).ok();
        });
        // Paths in messages and outputs (`selachi-file:src/a.rs:12`) open in the viewer; web
        // links open in the browser.
        let this = cx.entity().downgrade();
        g.on_link(move |url, _, cx| {
            if let Some((path, line)) = crate::tint::parse_file_url(url) {
                this.update(cx, |v, cx| v.open_file(path, line, cx)).ok();
            } else if crate::md::is_openable(url) {
                cx.open_url(url);
            }
        });
        self.selections.insert((key.clone(), sub), g.clone());
        g
    }

    /// A file path of the conversation was clicked: the host opens it (with `line` when known).
    pub(crate) fn open_file(&mut self, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        let Some(thread) = self.thread_id() else {
            return;
        };
        let ev = crate::hub::OpenFile {
            thread,
            path,
            line,
            cwd: self.cwd(),
        };
        self.hub.update(cx, |_, cx| cx.emit(ev));
    }

    /// Drops the selection groups of rows the list did not ask for since the last frame (they
    /// scrolled out of the viewport and its overdraw). A group keeps the shaped lines of its
    /// text and a copy of the text itself: for a long thread with expanded outputs that was
    /// hundreds of MB. A group that is focused or holds a selection stays (the user is using it);
    /// a dropped one is created again, from the model, when its row comes back. Copying a row
    /// that is off screen never needed a group: it reads the text from `rows`.
    pub(crate) fn prune_selections(&mut self, window: &Window, cx: &App) {
        self.bar_built = None;
        // The bar of the new frame fills this in while it is built (see `message_bar`).
        *self.bar_zone.borrow_mut() = None;
        let seen = std::mem::take(&mut self.frame_rows);
        self.bar_focus
            .retain(|k, h| seen.contains(k) || h.contains_focused(window, cx));
        if self.selections.is_empty() || seen.is_empty() {
            return;
        }
        self.selections.retain(|(key, _), g| {
            seen.contains(key) || g.has_selection() || g.focus_handle().is_focused(window)
        });
    }

    /// `text` as one selectable block (a tool summary, a thought, a command output).
    pub(crate) fn selectable_block(
        &mut self,
        key: &RowKey,
        sub: u8,
        kind: CopyKind,
        text: &str,
        id: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let g = self.group_for(key, sub, kind, cx);
        let mut segs = Segments::new();
        let seg = segs.push(text.to_owned(), Gap::Block);
        g.set_segments(segs);
        g.container(
            gpui::ElementId::NamedChild(
                Box::new(gpui::ElementId::named_usize("sel-block", id)),
                SharedString::from(sub.to_string()),
            ),
            &self.theme,
        )
        .w_full()
        .min_w_0()
        .child(SelectableText::new(
            &g,
            seg,
            SharedString::from(text.to_owned()),
        ))
        .into_any_element()
    }

    fn settings(&self, cx: &App) -> CopySettings {
        self.hub.read(cx).copy_settings()
    }

    /// Writes `text` to the clipboard under the redaction policy of `kind` and tells the user.
    pub(crate) fn copy_out(&mut self, text: String, kind: CopyKind, cx: &mut Context<Self>) {
        let p = prepare(&text, kind, &self.settings(cx));
        cx.write_to_clipboard(ClipboardItem::new_string(p.text));
        self.show_toast(copied_label(p.hidden), p.hidden > 0, cx);
    }

    /// The hint line; it clears itself (one timer, no polling).
    pub(crate) fn show_toast(&mut self, text: String, hidden: bool, cx: &mut Context<Self>) {
        self.toast = Some(Toast { text, hidden });
        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(3200))
                .await;
            this.update(cx, |v, cx| {
                v.toast = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn row_text(&self, key: &RowKey) -> Option<(String, bool)> {
        self.rows
            .iter()
            .find(|r| &r.key == key)
            .and_then(|r| match &r.kind {
                RowKind::Text { body, .. } => Some((body.text().to_string(), true)),
                RowKind::User { text, .. } => Some((text.clone(), false)),
                _ => None,
            })
    }

    /// "Copiar" / "Copiar como texto plano" / "Copiar como Markdown" of one message block.
    pub(crate) fn copy_message(&mut self, key: &RowKey, mode: CopyMode, cx: &mut Context<Self>) {
        let Some((text, markdown)) = self.row_text(key) else {
            return;
        };
        let text = match mode {
            CopyMode::Plain if markdown => markdown_to_plain(&text),
            _ => text,
        };
        self.copy_out(text, CopyKind::Text, cx);
        self.menu = None;
    }

    /// "Copiar salida" of a command row.
    pub(crate) fn copy_command_output(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        let output = self
            .rows
            .iter()
            .find(|r| &r.key == key)
            .and_then(|r| match &r.kind {
                RowKind::Command { output, .. } => output.clone(),
                _ => None,
            });
        match output {
            Some(o) => self.copy_out(o, CopyKind::Command, cx),
            None => self.show_toast("Este comando no tiene salida".into(), false, cx),
        }
    }

    /// "Copiar conversación": the whole thread as Markdown with a heading per role.
    pub(crate) fn copy_conversation(&mut self, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime().cloned() else {
            return;
        };
        let settings = self.settings(cx);
        let p = rt.with_state(|st| conversation_markdown(&st.messages, &settings));
        self.menu = None;
        cx.write_to_clipboard(ClipboardItem::new_string(p.text));
        self.show_toast(copied_label(p.hidden), p.hidden > 0, cx);
    }

    pub(crate) fn toggle_redaction(&mut self, kind: CopyKind, cx: &mut Context<Self>) {
        let next = self.settings(cx).toggled(kind);
        self.hub.update(cx, |h, cx| {
            h.set_copy_settings(next, cx);
            // The host writes it back to `[chat]` in config.toml.
            h.emit_event(ChatEvent::CopySettingsChanged(next), cx);
        });
    }

    /// An invisible element filling the hover area of a message row. It decides which row owns
    /// the pointer **geometrically** (the row's bounds plus the painted bar's), on every mouse
    /// move, instead of asking gpui which hitbox is `hovered`: a hitbox that `occlude`s (every
    /// button does) hides its ancestors' hover, so the bar's own buttons used to un-hover the bar
    /// and the row and the bar was torn down under the pointer, then rebuilt on the next move.
    pub(crate) fn hover_probe(&self, key: &RowKey, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let key = key.clone();
        canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, _| {
                // A row half scrolled out is only hoverable where it is visible.
                let row = bounds.intersect(&window.content_mask().bounds);
                let (t, k) = (this.clone(), key.clone());
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        t.update(cx, |v, cx| v.pointer_moved(&k, row, ev.position, cx))
                            .ok();
                    }
                });
                let (t, k) = (this, key);
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        t.update(cx, |v, cx| v.pointer_exit(&k, cx)).ok();
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    /// The pointer is at `at`; `row` is the hover area of message `key`.
    pub(crate) fn pointer_moved(
        &mut self,
        key: &RowKey,
        row: Bounds<Pixels>,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let zone = self.bar_zone.borrow().clone();
        let bar_of = |k: &RowKey| {
            zone.as_ref()
                .filter(|(z, _)| z == k)
                .map(|(_, b)| *b)
                .filter(|b| b.contains(&at))
        };
        // The bar hangs over the row above: there the bar (of the row that owns the pointer) wins.
        let covered = self
            .hover_row
            .as_ref()
            .filter(|h| *h != key)
            .and_then(bar_of)
            .is_some();
        if bar_of(key).is_some() || (row.contains(&at) && !covered) {
            self.pointer_enter(key, cx);
        } else if self.hover_row.as_ref() == Some(key) {
            self.pointer_leave(cx);
        }
    }

    /// The pointer left the window.
    pub(crate) fn pointer_exit(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        if self.hover_row.as_ref() == Some(key) {
            self.pointer_leave(cx);
        }
    }

    fn pointer_enter(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        self.hover_leave = None;
        if self.hover_row.as_ref() != Some(key) {
            self.hover_row = Some(key.clone());
            cx.notify();
        }
    }

    /// Starts the grace timer (once): the bar goes away when it fires, unless the pointer came
    /// back first. No timer runs while the pointer is over a row.
    fn pointer_leave(&mut self, cx: &mut Context<Self>) {
        if self.hover_leave.is_some() {
            return;
        }
        self.hover_leave = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BAR_GRACE).await;
            this.update(cx, |v, cx| {
                if let Some(done) = v.hover_leave.take() {
                    done.detach();
                }
                if v.hover_row.take().is_some() {
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Is the bar of `key` up? While the pointer is on the row or its bar (or in the grace after
    /// leaving), while its menu is open, and while the message or the bar holds the keyboard
    /// focus (so `Tab` can reach "Copiar").
    fn bar_visible(&self, key: &RowKey, window: &Window, cx: &App) -> bool {
        self.hover_row.as_ref() == Some(key)
            || self.menu == Some(CopyMenu::Message(key.clone()))
            || self
                .selections
                .get(&(key.clone(), 0))
                .is_some_and(|g| g.focus_handle().is_focused(window))
            || self
                .bar_focus
                .get(key)
                .is_some_and(|h| h.contains_focused(window, cx))
    }

    /// The floating "Copiar" / `⋯` bar of a message, only while the row is hovered or its menu
    /// is open (nothing is built otherwise).
    pub(crate) fn message_bar(
        &mut self,
        row: &ChatRow,
        id: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(row.kind, RowKind::Text { .. } | RowKind::User { .. }) {
            return None;
        }
        let key = row.key.clone();
        if !self.bar_visible(&key, window, cx) {
            return None;
        }
        self.bar_built = Some(key.clone());
        let focus = self
            .bar_focus
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let zone = self.bar_zone.clone();
        let zone_key = key.clone();
        let t = self.theme;
        let c = t.colors;
        let settings = self.settings(cx);
        let open = self.menu == Some(CopyMenu::Message(key.clone()));
        let this = cx.entity();
        let k_copy = key.clone();
        let k_plain = key.clone();
        let k_md = key.clone();
        let k_open = key;
        let menu_row_id = |name: &'static str| (name, id);
        let menu = Popover::new(format!("msg-pop-{id}"), &t)
            .open(open)
            .placement(Placement::BottomEnd)
            .width(260.0)
            .padding(6.0)
            .on_dismiss({
                move |_, cx| {
                    this.update(cx, |v, cx| {
                        v.menu = None;
                        cx.notify();
                    })
                }
            })
            .trigger(
                IconButton::new(format!("msg-more-{id}"), &t, Icon::Dots)
                    .size(24.0)
                    .tooltip("Más opciones")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let me = CopyMenu::Message(k_open.clone());
                        this.menu = if this.menu.as_ref() == Some(&me) {
                            None
                        } else {
                            Some(me)
                        };
                        cx.notify();
                    })),
            )
            .child(menu_row(
                menu_row_id("msg-plain"),
                &t,
                None,
                "Copiar como texto plano",
                None,
                false,
                true,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.copy_message(&k_plain, CopyMode::Plain, cx)
                }),
            ))
            .child(menu_row(
                menu_row_id("msg-md"),
                &t,
                None,
                "Copiar como Markdown",
                None,
                false,
                true,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.copy_message(&k_md, CopyMode::Markdown, cx)
                }),
            ))
            .child(menu_row(
                menu_row_id("msg-redact"),
                &t,
                None,
                "Ocultar secretos al copiar",
                Some(
                    "En el texto del chat; las salidas de comandos tienen su propio ajuste".into(),
                ),
                settings.redact_text,
                true,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_redaction(CopyKind::Text, cx)
                }),
            ));
        Some(
            div()
                .id(("msg-bar", id))
                .debug_selector(move || format!("msg-bar-{id}"))
                .absolute()
                .top(px(-10.0))
                .right(px(4.0))
                .p(px(2.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .rounded(px(Radius::SM))
                .bg(c.surface_2)
                .border_1()
                .border_color(c.outline_soft)
                .occlude()
                .track_focus(&focus)
                // Reports where the bar is so the pointer can travel row -> bar -> its buttons.
                .child(
                    canvas(
                        move |bounds, _, _| {
                            *zone.borrow_mut() = Some((zone_key, bounds));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    Button::ghost(format!("msg-copy-{id}"), &t, "Copiar")
                        .tooltip("Copiar el mensaje (Markdown original)")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.copy_message(&k_copy, CopyMode::Markdown, cx)
                        })),
                )
                .child(menu)
                .into_any_element(),
        )
    }

    /// `⋯` of the thread header: "Copiar conversación" and the redaction toggles.
    pub(crate) fn thread_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let settings = self.settings(cx);
        let open = self.menu == Some(CopyMenu::Thread);
        let this = cx.entity();
        Popover::new("thread-pop", &t)
            .open(open)
            .placement(Placement::BottomEnd)
            .width(280.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| {
                this.update(cx, |v, cx| {
                    v.menu = None;
                    cx.notify();
                })
            })
            .trigger(
                IconButton::new("thread-more", &t, Icon::Dots)
                    .size(28.0)
                    .tooltip("Más opciones")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.menu = if this.menu == Some(CopyMenu::Thread) {
                            None
                        } else {
                            Some(CopyMenu::Thread)
                        };
                        cx.notify();
                    })),
            )
            .child(menu_row(
                "thread-copy",
                &t,
                None,
                "Copiar conversación",
                Some("Markdown, con un encabezado por rol".into()),
                false,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| this.copy_conversation(cx)),
            ))
            .child(menu_row(
                "thread-redact-text",
                &t,
                None,
                "Ocultar secretos en el texto",
                None,
                settings.redact_text,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toggle_redaction(CopyKind::Text, cx)
                }),
            ))
            .child(menu_row(
                "thread-redact-cmd",
                &t,
                None,
                "Ocultar secretos en salidas de comandos",
                None,
                settings.redact_commands,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toggle_redaction(CopyKind::Command, cx)
                }),
            ))
            .into_any_element()
    }

    /// The "Copiar salida" / "Ocultar secretos" buttons of an expanded command.
    pub(crate) fn command_copy_buttons(
        &self,
        key: &RowKey,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = self.theme;
        let on = self.settings(cx).redact_commands;
        let k = key.clone();
        let copy = Button::ghost(format!("copy-out-{id}"), &t, "Copiar salida")
            .tooltip("Copia la salida del comando")
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_command_output(&k, cx)),
            );
        let redact = Button::ghost(format!("redact-out-{id}"), &t, "Ocultar secretos")
            .when_icon(on)
            .tooltip(if on {
                "Al copiar, los secretos (tokens, claves) se ocultan. Clic para desactivar"
            } else {
                "Al copiar, la salida va tal cual. Clic para ocultar secretos"
            })
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.toggle_redaction(CopyKind::Command, cx)
            }));
        vec![copy.into_any_element(), redact.into_any_element()]
    }

    /// The hint under the conversation after a copy.
    pub(crate) fn toast_line(&self) -> Option<AnyElement> {
        let toast = self.toast.clone()?;
        let t = self.theme;
        let c = t.colors;
        let tone = if toast.hidden { c.warning } else { c.muted };
        // An overlay hung from a zero-height anchor above the composer: showing or hiding it must
        // not resize the conversation (every row would jump under the pointer).
        let pill = div()
            .id("chat-toast")
            .absolute()
            .bottom(px(6.0))
            .left_0()
            .right_0()
            .px(px(14.0))
            .py(px(7.0))
            .rounded(px(Radius::XS))
            .bg(c.surface_1)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_size(px(12.5))
            .text_color(tone)
            .child(icon(
                if toast.hidden {
                    Icon::Alert
                } else {
                    Icon::Check
                },
                16.0,
                tone,
            ))
            .child(SharedString::from(toast.text));
        Some(
            div()
                .relative()
                .w_full()
                .h(px(0.0))
                .child(pill)
                .into_any_element(),
        )
    }

    /// The text selected in message `key`, when there is some.
    pub(crate) fn selected_text_of(&self, key: &RowKey) -> Option<String> {
        self.selections
            .get(&(key.clone(), 0))?
            .selected_text()
            .filter(|t| !t.trim().is_empty())
    }

    /// The right-click menu of a message. With a selection: copy it, quote it in this thread's
    /// composer, ask the agent about it, or send the quote to another open thread. Without one:
    /// "Copiar mensaje". "Buscar en el proyecto" is left out: the app has no project search yet.
    /// Built at render time from the selection of the row (see `render_row`).
    pub(crate) fn message_menu(
        &self,
        key: &RowKey,
        selected: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<MenuItem> {
        let this = cx.entity();
        let Some(sel) = selected else {
            let k = key.clone();
            return vec![
                MenuItem::action("msg-ctx-copy-message", "Copiar mensaje")
                    .icon(Icon::Copy)
                    .on_select(move |_, cx| {
                        this.update(cx, |v, cx| v.copy_message(&k, CopyMode::Markdown, cx))
                    }),
            ];
        };
        let (s_copy, s_cite, s_ask) = (sel.clone(), sel.clone(), sel.clone());
        let (t_copy, t_cite, t_ask) = (this.clone(), this.clone(), this.clone());
        let mut items = vec![
            MenuItem::action("msg-ctx-copy", "Copiar")
                .icon(Icon::Copy)
                .shortcut("Ctrl+C")
                .on_select(move |_, cx| {
                    let s = s_copy.clone();
                    t_copy.update(cx, |v, cx| v.copy_out(s, CopyKind::Text, cx))
                }),
            MenuItem::separator(),
            MenuItem::action("msg-ctx-cite", "Citar en la respuesta")
                .icon(Icon::Reply)
                .on_select(move |window, cx| {
                    let s = s_cite.clone();
                    t_cite.update(cx, |v, cx| v.cite_selection(&s, false, window, cx))
                }),
            MenuItem::action("msg-ctx-ask", "Preguntar al agente sobre esto")
                .icon(Icon::Sparkle)
                .on_select(move |window, cx| {
                    let s = s_ask.clone();
                    t_ask.update(cx, |v, cx| v.cite_selection(&s, true, window, cx))
                }),
        ];
        let own = self.thread_id();
        let targets: Vec<(ThreadId, String)> = self
            .hub
            .read(cx)
            .open_threads(cx)
            .into_iter()
            .filter(|(id, _)| Some(*id) != own)
            .collect();
        if !targets.is_empty() {
            items.push(MenuItem::separator());
            items.push(MenuItem::label("Enviar a otro chat…"));
            for (id, title) in targets {
                let (t, s) = (this.clone(), sel.clone());
                items.push(
                    MenuItem::action(format!("msg-ctx-send-{}", id.0), title)
                        .icon(Icon::Chat)
                        .on_select(move |_, cx| {
                            let s = s.clone();
                            t.update(cx, |v, cx| v.cite_in_thread(id, &s, cx))
                        }),
                );
            }
        }
        items
    }

    /// "Citar en la respuesta" / "Preguntar al agente sobre esto": the selection as a quote in
    /// this thread's composer. `focus` moves the keyboard to the composer.
    pub(crate) fn cite_selection(
        &mut self,
        selected: &str,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quote = quote_markdown(selected);
        self.composer()
            .clone()
            .update(cx, |c, cx| c.insert_quote(&quote, cx));
        if focus {
            self.composer().read(cx).focus(window, cx);
        }
        self.menu = None;
        cx.notify();
    }

    /// "Enviar a otro chat…": the quote goes into the composer of the open thread `target`, and
    /// the host brings that thread forward (`ChatEvent::OpenThread`).
    pub(crate) fn cite_in_thread(
        &mut self,
        target: ThreadId,
        selected: &str,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        let quote = quote_markdown(selected);
        let Some(view) = self.hub.read(cx).open_chat_view(target, cx) else {
            self.show_toast("Ese chat ya no está abierto".into(), false, cx);
            return;
        };
        let composer = view.read(cx).composer().clone();
        composer.update(cx, |c, cx| c.insert_quote(&quote, cx));
        self.hub
            .update(cx, |h, cx| h.emit_event(ChatEvent::OpenThread(target), cx));
        cx.notify();
    }
}

/// `Button` has `.icon(Icon)`; this keeps the call site short: the check only while `on`.
trait WhenIcon {
    fn when_icon(self, on: bool) -> Self;
}

impl WhenIcon for Button {
    fn when_icon(self, on: bool) -> Self {
        if on { self.icon(Icon::Check) } else { self }
    }
}
