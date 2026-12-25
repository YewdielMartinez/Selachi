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
    Button, ContextMenu, Gap, Icon, IconButton, MenuItem, Segments, SelectableText, SelectionGroup,
    icon,
};

use crate::chat_view::ChatView;
use crate::copy::{
    CopyKind, CopySettings, conversation_markdown, copied_label, markdown_to_plain, prepare,
    quote_markdown,
};
use crate::hub::{ChatEvent, ExportFormat, PathAction};
use crate::rows::{ChatRow, RowKey, RowKind};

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

/// Which `⋯` menu a demo asked to open (the menu opens when its button is painted).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CopyMenu {
    Message(RowKey),
    /// The thread menu (it carries the export formats).
    Export,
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
        // Paths in messages and outputs (`selachi-file:<absolute path>`) act on the file; web
        // links open in the browser. Shift+click reveals in the explorer, Ctrl+click opens in
        // the external editor.
        let this = cx.entity().downgrade();
        g.on_link(move |url, window, cx| {
            if let Some((path, line)) = crate::tint::parse_file_url(url) {
                let m = window.modifiers();
                let action = if m.shift {
                    PathAction::Reveal
                } else if m.control {
                    PathAction::OpenInEditor
                } else {
                    PathAction::Open
                };
                this.update(cx, |v, cx| v.open_path(path, line, action, cx))
                    .ok();
            } else if crate::md::is_openable(url) {
                cx.open_url(url);
            }
        });
        self.selections.insert((key.clone(), sub), g.clone());
        g
    }

    /// A file path of the conversation was clicked: the host opens, reveals or hands it to the
    /// external editor (with `line` when known). `path` is absolute.
    pub(crate) fn open_path(
        &mut self,
        path: String,
        line: Option<u32>,
        action: PathAction,
        cx: &mut Context<Self>,
    ) {
        let ev = match action {
            PathAction::Open => ChatEvent::OpenPath { path, line },
            PathAction::Reveal => ChatEvent::RevealPath { path },
            PathAction::OpenInEditor => ChatEvent::OpenInEditor { path, line },
        };
        self.hub.update(cx, |_, cx| cx.emit(ev));
    }

    /// "Enviar a nota" / "Guardar como nota": the host creates a note under the thread's project.
    pub(crate) fn send_to_note(&mut self, text: String, cx: &mut Context<Self>) {
        let root = self.cwd();
        self.hub
            .update(cx, |_, cx| cx.emit(ChatEvent::SendToNote { text, root }));
        self.menu = None;
        cx.notify();
    }

    /// "Guardar en Quetzal": one message (`Some`) or the whole thread.
    /// `memory`: "Guardar como memoria".
    pub(crate) fn save_to_quetzal(
        &mut self,
        message: Option<String>,
        memory: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.thread_id() else {
            return;
        };
        self.hub.update(cx, |_, cx| {
            cx.emit(ChatEvent::SaveToQuetzal {
                thread,
                message,
                memory,
            })
        });
        self.menu = None;
        cx.notify();
    }

    /// "Crear tarea": the host opens its dialog with `text`.
    pub(crate) fn create_task(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(thread) = self.thread_id() else {
            return;
        };
        self.hub
            .update(cx, |_, cx| cx.emit(ChatEvent::CreateTask { thread, text }));
        self.menu = None;
        cx.notify();
    }

    /// "Enviar a la terminal": the host types it in the active terminal.
    pub(crate) fn send_to_terminal(&mut self, text: String, cx: &mut Context<Self>) {
        self.hub
            .update(cx, |_, cx| cx.emit(ChatEvent::SendToTerminal { text }));
        self.menu = None;
        cx.notify();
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
            || self.msg_menus.get(key).is_some_and(|m| m.handle.is_open())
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
        window: &mut Window,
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
        let is_reply = matches!(row.kind, RowKind::Text { .. });
        let note_text = is_reply
            .then(|| self.row_text(&key).map(|(t, _)| t))
            .flatten();
        let k_copy = key.clone();
        let more = self.msg_menus.entry(key.clone()).or_default().clone();
        // A demo asked for this row's `⋯` menu (`debug_select`): open it once the button is placed.
        if self.menu == Some(CopyMenu::Message(key.clone())) {
            if more.is_placed() {
                self.menu = None;
                more.open(window);
            } else {
                cx.notify();
            }
        }
        let items = self.message_actions(&key, is_reply, cx);
        let more_click = more.clone();
        let menu = ContextMenu::new(format!("msg-more-ctx-{id}"), &t)
            .handle(&more.handle)
            .items(items)
            .target(
                more.wrap(
                    IconButton::new(format!("msg-more-{id}"), &t, Icon::Dots)
                        .size(24.0)
                        .passthrough(true)
                        .tooltip("Más opciones")
                        .on_click(move |_, window, _| more_click.toggle(window)),
                ),
            );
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
                .when_some(note_text, |d, text| {
                    d.child(
                        Button::ghost(format!("msg-note-{id}"), &t, "Nota")
                            .icon(Icon::Note)
                            .tooltip("Guardar esta respuesta como nota")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let text = text.clone();
                                this.send_to_note(text, cx)
                            })),
                    )
                })
                .children(self.history_actions(row, id, cx))
                .child(menu)
                .into_any_element(),
        )
    }

    /// `⋯` of the thread header: "Copiar conversación", the export formats and the redaction
    /// toggles, in one context menu (no nested section: the menu has no submenus yet).
    pub(crate) fn thread_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let settings = self.settings(cx);
        let this = cx.entity();
        let more = self.thread_more.clone();
        // A demo asked for the thread menu (`debug_open_export`): open it once the button is placed.
        if self.menu == Some(CopyMenu::Export) {
            if more.is_placed() {
                self.menu = None;
                more.open(window);
            } else {
                cx.notify();
            }
        }
        let act = |id: &'static str, label: &'static str, icon: Icon| {
            MenuItem::action(id, label).icon(icon)
        };
        let export = |id: &'static str, label: &'static str, format: ExportFormat, save: bool| {
            let this = this.clone();
            act(id, label, if save { Icon::Download } else { Icon::Copy }).on_select(
                move |_, cx| {
                    this.update(cx, |v, cx| {
                        if save {
                            v.export_save(format, cx)
                        } else {
                            v.export_copy(format, cx)
                        }
                    })
                },
            )
        };
        let items = vec![
            act("thread-copy", "Copiar conversación", Icon::Copy).on_select({
                let this = this.clone();
                move |_, cx| this.update(cx, |v, cx| v.copy_conversation(cx))
            }),
            act("thread-quetzal", "Guardar en Quetzal", Icon::Download).on_select({
                let this = this.clone();
                move |_, cx| this.update(cx, |v, cx| v.save_to_quetzal(None, false, cx))
            }),
            act("thread-memory", "Guardar como memoria", Icon::Note).on_select({
                let this = this.clone();
                move |_, cx| this.update(cx, |v, cx| v.save_to_quetzal(None, true, cx))
            }),
            MenuItem::separator(),
            MenuItem::label("Exportar"),
            export(
                "thread-export-copy-md",
                "Copiar como Markdown",
                ExportFormat::Markdown,
                false,
            ),
            export(
                "thread-export-copy-handoff",
                "Copiar para otro agente",
                ExportFormat::Handoff,
                false,
            ),
            export(
                "thread-export-save-md",
                "Guardar como Markdown…",
                ExportFormat::Markdown,
                true,
            ),
            export(
                "thread-export-save-json",
                "Guardar como JSON…",
                ExportFormat::Json,
                true,
            ),
            MenuItem::separator(),
            MenuItem::action("thread-redact-text", "Ocultar secretos en el texto")
                .checked(settings.redact_text)
                .on_select({
                    let this = this.clone();
                    move |_, cx| this.update(cx, |v, cx| v.toggle_redaction(CopyKind::Text, cx))
                }),
            MenuItem::action(
                "thread-redact-cmd",
                "Ocultar secretos en salidas de comandos",
            )
            .checked(settings.redact_commands)
            .on_select({
                let this = this.clone();
                move |_, cx| this.update(cx, |v, cx| v.toggle_redaction(CopyKind::Command, cx))
            }),
        ];
        let click = more.clone();
        let menu = ContextMenu::new("thread-ctx", &t)
            .handle(&more.handle)
            .items(items)
            .target(
                more.wrap(
                    IconButton::new("thread-more", &t, Icon::Dots)
                        .size(28.0)
                        .passthrough(true)
                        .tooltip("Más opciones")
                        .on_click(move |_, window, _| click.toggle(window)),
                ),
            );
        // In a button-high box: the menu root would pin itself to the top of the header row.
        crate::widgets::MoreMenu::slot(28.0, menu).into_any_element()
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

    /// The actions of a whole message (the `⋯` of its bar and the right click without a
    /// selection): the copy modes, "save as note" for a reply, and the redaction switch.
    pub(crate) fn message_actions(
        &self,
        key: &RowKey,
        is_reply: bool,
        cx: &mut Context<Self>,
    ) -> Vec<MenuItem> {
        let this = cx.entity();
        let settings = self.settings(cx);
        let copy_item = |id: &'static str, label: &'static str, mode: CopyMode| {
            let (this, k) = (this.clone(), key.clone());
            MenuItem::action(id, label)
                .icon(Icon::Copy)
                .on_select(move |_, cx| this.update(cx, |v, cx| v.copy_message(&k, mode, cx)))
        };
        let mut items = vec![
            copy_item(
                "msg-ctx-copy-message",
                "Copiar como Markdown",
                CopyMode::Markdown,
            ),
            copy_item(
                "msg-ctx-copy-plain",
                "Copiar como texto plano",
                CopyMode::Plain,
            ),
        ];
        if is_reply {
            let text = self.row_text(key).map(|(t, _)| t).unwrap_or_default();
            let this = this.clone();
            items.push(
                MenuItem::action("msg-ctx-note", "Guardar como nota")
                    .icon(Icon::Note)
                    .on_select(move |_, cx| {
                        let text = text.clone();
                        this.update(cx, |v, cx| v.send_to_note(text, cx))
                    }),
            );
        }
        if let Some((text, _)) = self.row_text(key) {
            let (task_text, task_this) = (text.clone(), this.clone());
            items.push(
                MenuItem::action("msg-ctx-task", "Crear tarea")
                    .icon(Icon::Task)
                    .on_select(move |_, cx| {
                        let text = task_text.clone();
                        task_this.update(cx, |v, cx| v.create_task(text, cx))
                    }),
            );
            let (memory_text, memory_this) = (text.clone(), this.clone());
            let this = this.clone();
            items.push(
                MenuItem::action("msg-ctx-quetzal", "Guardar en Quetzal")
                    .icon(Icon::Download)
                    .on_select(move |_, cx| {
                        let text = text.clone();
                        this.update(cx, |v, cx| v.save_to_quetzal(Some(text), false, cx))
                    }),
            );
            items.push(
                MenuItem::action("msg-ctx-memory", "Guardar como memoria")
                    .icon(Icon::Note)
                    .on_select(move |_, cx| {
                        let text = memory_text.clone();
                        memory_this
                            .update(cx, |v, cx| v.save_to_quetzal(Some(text), true, cx))
                    }),
            );
        }
        items.push(MenuItem::separator());
        let this = this.clone();
        items.push(
            MenuItem::action("msg-ctx-redact", "Ocultar secretos al copiar")
                .checked(settings.redact_text)
                .on_select(move |_, cx| {
                    this.update(cx, |v, cx| v.toggle_redaction(CopyKind::Text, cx))
                }),
        );
        items
    }

    /// The right-click menu of a message. With a selection: copy it, quote it in this thread's
    /// composer, send it to a note or to the terminal, ask the agent about it, or send the quote
    /// to another open thread. Without one: "Copiar mensaje" (and "Guardar como nota" on an
    /// assistant reply). "Buscar en el proyecto" is left out: the app has no project search yet.
    /// Built at render time from the selection of the row (see `render_row`).
    pub(crate) fn message_menu(
        &self,
        key: &RowKey,
        selected: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<MenuItem> {
        let this = cx.entity();
        let is_reply = self
            .rows
            .iter()
            .find(|r| &r.key == key)
            .is_some_and(|r| matches!(r.kind, RowKind::Text { .. }));
        let Some(sel) = selected else {
            return self.message_actions(key, is_reply, cx);
        };
        let (s_copy, s_cite, s_note, s_term, s_ask) = (
            sel.clone(),
            sel.clone(),
            sel.clone(),
            sel.clone(),
            sel.clone(),
        );
        let (t_copy, t_cite, t_note, t_term, t_ask) = (
            this.clone(),
            this.clone(),
            this.clone(),
            this.clone(),
            this.clone(),
        );
        let (s_task, t_task) = (sel.clone(), this.clone());
        let mut items = vec![
            MenuItem::action("msg-ctx-copy", "Copiar")
                .icon(Icon::Copy)
                .shortcut("Ctrl+C")
                .on_select(move |_, cx| {
                    let s = s_copy.clone();
                    t_copy.update(cx, |v, cx| v.copy_out(s, CopyKind::Text, cx))
                }),
            MenuItem::separator(),
            MenuItem::action("msg-ctx-cite", "Citar en el mensaje")
                .icon(Icon::Reply)
                .on_select(move |window, cx| {
                    let s = s_cite.clone();
                    t_cite.update(cx, |v, cx| v.cite_selection(&s, false, window, cx))
                }),
            MenuItem::action("msg-ctx-note", "Enviar a nota")
                .icon(Icon::Note)
                .on_select(move |_, cx| {
                    let s = s_note.clone();
                    t_note.update(cx, |v, cx| v.send_to_note(s, cx))
                }),
            MenuItem::action("msg-ctx-task", "Crear tarea")
                .icon(Icon::Task)
                .on_select(move |_, cx| {
                    let s = s_task.clone();
                    t_task.update(cx, |v, cx| v.create_task(s, cx))
                }),
            MenuItem::action("msg-ctx-terminal", "Enviar a la terminal")
                .icon(Icon::Terminal)
                .on_select(move |_, cx| {
                    let s = s_term.clone();
                    t_term.update(cx, |v, cx| v.send_to_terminal(s, cx))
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

    /// The small floating bar shown while a message has a selection: the same actions as the
    /// right-click menu, without having to right-click (`docs/olas/experiencia-diaria.md`).
    pub(crate) fn selection_bar(
        &self,
        key: &RowKey,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sel = self.selected_text_of(key)?;
        let t = self.theme;
        let c = t.colors;
        let button = |name: &'static str, label: &'static str| Button::ghost(name, &t, label);
        let (s_copy, s_cite, s_note, s_task, s_term) =
            (sel.clone(), sel.clone(), sel.clone(), sel.clone(), sel);
        Some(
            div()
                .id(("sel-bar", id))
                .debug_selector(move || format!("sel-bar-{id}"))
                .absolute()
                .bottom(px(4.0))
                .right(px(8.0))
                .p(px(3.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .rounded(px(Radius::SM))
                .bg(c.surface_2)
                .border_1()
                .border_color(c.outline_soft)
                .occlude()
                .child(button("sel-copy", "Copiar").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let s = s_copy.clone();
                        this.copy_out(s, CopyKind::Text, cx);
                    },
                )))
                .child(button("sel-cite", "Citar").on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        let s = s_cite.clone();
                        this.cite_selection(&s, false, window, cx);
                    },
                )))
                .child(button("sel-note", "Nota").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let s = s_note.clone();
                        this.send_to_note(s, cx);
                    },
                )))
                .child(button("sel-task", "Tarea").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let s = s_task.clone();
                        this.create_task(s, cx);
                    },
                )))
                .child(button("sel-term", "Terminal").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let s = s_term.clone();
                        this.send_to_terminal(s, cx);
                    },
                )))
                .into_any_element(),
        )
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
