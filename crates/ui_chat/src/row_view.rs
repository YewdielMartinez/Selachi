//! Painting of the conversation rows (`ChatRow` -> gpui elements). The rows are the view-model of
//! [`crate::rows`]; this file only decides how each kind looks.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use chat_core::{ApprovalState, CostSource, ToolClass, ToolStatus};
use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, IntoElement, ObjectFit, ParentElement as _,
    SharedString, Styled as _, Window, canvas, div, img, prelude::*, px, relative,
};
use theme::{Radius, Theme};
use ui_kit::{
    Button, ContextMenu, Gap, Icon, ScrollArea, Segments, SelectableText, Spinner, Tooltip, icon,
};

use crate::chat_view::ChatView;
use crate::copy::CopyKind;
use crate::hub::RewindConfirm;
use crate::rows::{ChatRow, RowKey, RowKind, approval_outcome};
use crate::util::{file_name, format_cost, format_duration_ms, format_tokens};
use crate::widgets::{file_chip, file_glyph, tool_line, working_bars};

/// A compact skill chip: the skill icon and its name (a message chip, the palette's catalog, the
/// composer's "skills in this message" row).
pub(crate) fn skill_pill(theme: &Theme, name: &str) -> gpui::Div {
    pill(theme, Icon::Sparkle, name)
}

/// The chip of a skill or of an MCP prompt (plug icon, `server · prompt`).
pub(crate) fn entry_pill(theme: &Theme, entry: &crate::slash::SkillEntry) -> gpui::Div {
    let glyph = if entry.mcp().is_some() {
        Icon::Plugin
    } else {
        Icon::Sparkle
    };
    pill(theme, glyph, &entry.chip_label())
}

/// The chip of an MCP tool call: the plug icon and `server · tool`.
pub(crate) fn mcp_pill(theme: &Theme, server: &str, tool: &str) -> gpui::Div {
    pill(theme, Icon::Plugin, &format!("{server} · {tool}"))
}

/// The tooltip of a skill or MCP prompt chip: its description, else where it comes from.
pub(crate) fn entry_tip(entry: &crate::slash::SkillEntry) -> String {
    if !entry.description.trim().is_empty() {
        return entry.description.clone();
    }
    match entry.mcp() {
        Some((server, prompt)) => format!("Prompt «{prompt}» del servidor MCP «{server}»"),
        None if entry.path.as_os_str().is_empty() => format!("Skill de {}", entry.scope_badge()),
        None => entry.path.display().to_string(),
    }
}

fn pill(theme: &Theme, glyph: Icon, name: &str) -> gpui::Div {
    let c = theme.colors;
    let ty = theme.typography;
    div()
        .h(px(24.0))
        .max_w_full()
        .min_w_0()
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(Radius::PILL))
        .bg(c.surface_3)
        .text_size(px(ty.ui_size_sm))
        .text_color(c.text)
        .child(icon(glyph, 14.0, c.accent))
        .child(
            div()
                .min_w_0()
                .max_w(px(280.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(SharedString::from(name.to_string())),
        )
}

/// How long after pressing send a new user row still counts as "the message just sent".
const SEND_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// The entrance of the user bubble that was just sent (motion-kit's chat new-message pose, 0.7 s;
/// no animation under reduced motion). It exists only while it runs: nothing repaints at rest.
#[derive(Clone, Debug)]
pub(crate) struct SendAnim {
    pub(crate) key: RowKey,
    pub(crate) start: std::time::Instant,
}

impl SendAnim {
    pub(crate) fn pose(&self, at: std::time::Instant) -> ui_kit::chat::BubblePose {
        ui_kit::chat::bubble_pose_at(Some(self.start), 0, at)
    }
}

/// Rise of the entering bubble at the start of the animation, in px.
const SEND_RISE: f32 = 24.0;

pub(crate) fn row_id(key: &RowKey) -> usize {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish() as usize
}

impl ChatView {
    /// After a rows update: when the user just sent a message and a new user row appeared, that
    /// row animates in. Rows that were already there (history, a thread switch) never do.
    pub(crate) fn start_send_anim(&mut self, new_keys: &[(RowKey, u64)]) {
        let Some(mark) = self.send_mark else { return };
        let now = ui_kit::motion::now();
        if now.saturating_duration_since(mark) > SEND_WINDOW {
            self.send_mark = None;
            return;
        }
        let fresh = new_keys
            .iter()
            .rev()
            .map(|(k, _)| k)
            .find(|k| matches!(k, RowKey::User(_)) && !self.keys.iter().any(|(o, _)| o == *k));
        if let Some(key) = fresh {
            self.send_mark = None;
            if !ui_kit::reduced_motion() && !self.keys.is_empty() {
                self.send_anim = Some(SendAnim {
                    key: key.clone(),
                    start: now,
                });
            }
        }
    }

    /// Wraps the sent user bubble in its entrance (fade + rise) while it runs, asking for the next
    /// frame; once it ends the animation is dropped and nothing is requested again.
    fn animate_sent(&mut self, key: &RowKey, body: AnyElement, window: &mut Window) -> AnyElement {
        let Some(anim) = self.send_anim.as_ref().filter(|a| &a.key == key) else {
            return body;
        };
        let pose = anim.pose(ui_kit::motion::now());
        if !pose.running {
            self.send_anim = None;
            return body;
        }
        window.request_animation_frame();
        div()
            .w_full()
            .min_w_0()
            .relative()
            .top(px(SEND_RISE * (1.0 - pose.scale) * 2.0))
            .opacity(pose.opacity)
            .child(body)
            .into_any_element()
    }

    /// Starts (once) the background scan of the project's skills so message chips can show names,
    /// descriptions and the `SKILL.md` path. Never scans on the render path.
    fn ensure_skills(&mut self, cx: &mut Context<Self>) {
        let root = self.cwd();
        if root.as_os_str().is_empty() {
            return;
        }
        let account = self.hub.read(cx).active_account_dir();
        let home = crate::slash::home_dir();
        if !crate::slash::begin_load(Some(&root), false) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let scan_root = root.clone();
            let index = cx
                .background_executor()
                .spawn(async move {
                    crate::slash::SkillIndex::scan(
                        Some(&scan_root),
                        home.as_deref(),
                        account.as_deref().map(std::path::Path::new),
                    )
                })
                .await;
            crate::slash::store_index(Some(&root), index);
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

impl ChatView {
    /// The list item of row `ix`, centered in the reading column.
    pub(crate) fn render_row(
        &mut self,
        ix: usize,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        self.frame_rows.insert(row.key.clone());
        let expanded = self.expanded.contains(&row.key);
        let last = ix + 1 == self.rows.len();
        let body = self.row_body(&row, expanded, window, cx);
        let body = self.animate_sent(&row.key, body, window);
        let id = row_id(&row.key);
        let bar = self.message_bar(&row, id, window, cx);
        let history = self.history_bar(&row, id, window, cx);
        let hoverable = matches!(row.kind, RowKind::Text { .. } | RowKind::User { .. });
        let selection_bar = hoverable
            .then(|| self.selection_bar(&row.key, id, cx))
            .flatten();
        let key = row.key.clone();
        let selecting = self.selecting;
        // A left press on the text may start a selection drag: track it so the hover bar is not
        // shown, hidden or moved while the user drags (the bar is an absolute overlay: it never
        // changes the row's height, the text stays under the pointer).
        let body = if hoverable {
            div()
                .w_full()
                .min_w_0()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                        this.begin_selection_drag(cx)
                    }),
                )
                .child(body)
                .into_any_element()
        } else {
            body
        };
        let hover = div()
            .id(("row-hover", id))
            .debug_selector(move || format!("row-hover-{id}"))
            .relative()
            .w_full()
            .min_w_0()
            // While a selection drag is active the probe is left out: the pointer does not move
            // the hover state (or notify the view) until the button is released.
            .when(!selecting, |d| d.child(self.hover_probe(&key, cx)))
            .child(body)
            .children(self.rewind_panel(&row, id, cx))
            .children(self.taste_under_user(&row, id, cx))
            .children(selection_bar)
            .children(bar)
            .children(history)
            // A right press rebuilds this frame, so the menu sees the selection as it is now (the
            // selection engine does not notify the view).
            .when(hoverable, |d| {
                d.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(|_, _, _, cx| cx.notify()),
                )
            });
        let body = if hoverable {
            let selected = self.selected_text_of(&key);
            let items = self.message_menu(&key, selected, cx);
            ContextMenu::new(format!("msg-ctx-{id}"), &self.theme)
                .fill(true)
                .items(items)
                .target(hover)
                .into_any_element()
        } else {
            hover.into_any_element()
        };
        let col_max = self.column_max();
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .justify_center()
            .px(px(24.0))
            .when(ix == 0, |d| d.pt(px(18.0)))
            .when(last, |d| d.pb(px(20.0)))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .when_some(col_max, |d, w| d.max_w(px(w)))
                    .child(body),
            )
            .into_any_element()
    }

    /// [`Self::render_row`] without the virtualized list or the hover bar: demos paint every row
    /// in one scroll column so a screenshot captures the conversation.
    pub(crate) fn render_static_row(
        &mut self,
        ix: usize,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        self.frame_rows.insert(row.key.clone());
        let expanded = self.expanded.contains(&row.key);
        let body = self.row_body(&row, expanded, window, cx);
        let id = row_id(&row.key);
        let hoverable = matches!(row.kind, RowKind::Text { .. } | RowKind::User { .. });
        let selection_bar = hoverable
            .then(|| self.selection_bar(&row.key, id, cx))
            .flatten();
        let key = row.key.clone();
        let hover = div()
            .id(("static-row", id))
            .relative()
            .w_full()
            .min_w_0()
            .child(body)
            .children(selection_bar);
        let body = if hoverable {
            let selected = self.selected_text_of(&key);
            let items = self.message_menu(&key, selected, cx);
            ContextMenu::new(format!("static-ctx-{id}"), &self.theme)
                .fill(true)
                .items(items)
                .target(hover)
                .into_any_element()
        } else {
            hover.into_any_element()
        };
        let col_max = self.column_max();
        div()
            .w_full()
            .min_w_0()
            .py(px(4.0))
            .flex()
            .flex_row()
            .justify_center()
            .px(px(24.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .when_some(col_max, |d, w| d.max_w(px(w)))
                    .child(body),
            )
            .into_any_element()
    }

    fn row_body(
        &mut self,
        row: &Rc<ChatRow>,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let id = row_id(&row.key);
        let key = row.key.clone();
        let handler = |cx: &mut Context<Self>| -> Option<crate::widgets::Handler> {
            let key = key.clone();
            let f = cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(&key, cx));
            Some(Box::new(f))
        };
        match &row.kind {
            RowKind::User {
                text,
                attachments,
                dronte_tables,
                ..
            } => {
                let cwd = self.cwd();
                let paths = self.paths.clone();
                let group = self.group_for(&key, 0, CopyKind::Text, cx);
                // Every known `/name` (the leading one and any later ones) becomes a chip; the
                // rest of the message stays as typed. The "Usa también las skills" line the
                // composer appends on send is hidden: its content is already shown as chips.
                let text = crate::slash::strip_extra_skills_line(text);
                if !crate::slash::skill_tokens(text).is_empty() {
                    self.ensure_skills(cx);
                }
                let uses = crate::slash::skill_uses(
                    text,
                    &crate::slash::index_for(Some(&cwd)),
                    &[&self.meta.info.commands, &self.discovered],
                );
                let ranges: Vec<std::ops::Range<usize>> =
                    uses.iter().map(|use_| use_.range.clone()).collect();
                let shown = crate::slash::strip_skill_tokens(text, &ranges);
                let text_el = crate::md::render_plain_selectable_hl(
                    &shown,
                    t,
                    id,
                    &group,
                    &cwd,
                    &paths,
                    self.find_highlight(),
                );
                let chip_list: Vec<AnyElement> = crate::slash::unique_skill_uses(uses)
                    .into_iter()
                    .map(|use_| {
                        let entry = &use_.entry;
                        let path = entry.path.display().to_string();
                        let tip = entry_tip(entry);
                        let name = entry.name.clone();
                        let chip_id = SharedString::from(format!("user-skill-{id}-{name}"));
                        entry_pill(&t, entry)
                            .id(chip_id)
                            .when(!path.is_empty(), |d| d.cursor_pointer())
                            .tooltip(Tooltip::text(&t, tip))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if path.is_empty() {
                                    return;
                                }
                                this.hub.update(cx, |h, cx| {
                                    h.emit_event(
                                        crate::hub::ChatEvent::OpenPath {
                                            path: path.clone(),
                                            line: None,
                                        },
                                        cx,
                                    )
                                });
                            }))
                            .into_any_element()
                    })
                    .collect();
                let chips = (!chip_list.is_empty()).then(|| {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .children(chip_list)
                });
                div()
                    .w_full()
                    .min_w_0()
                    .pt(px(14.0))
                    .pb(px(6.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .child(
                        div()
                            .debug_selector(move || format!("user-bubble-{id}"))
                            .max_w(relative(0.82))
                            .min_w_0()
                            .overflow_hidden()
                            .px(px(16.0))
                            .py(px(11.0))
                            .rounded(px(Radius::MD))
                            .bg(c.surface_2)
                            .font_family(ty.ui_family)
                            .text_size(px(14.5))
                            .line_height(relative(1.55))
                            .text_color(c.text)
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .children(chips)
                            .child(div().w_full().min_w_0().child(text_el))
                            .when(!attachments.is_empty(), |d| {
                                d.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap(px(6.0))
                                        .children(attachments.iter().map(|p| {
                                            let name = p
                                                .file_name()
                                                .map(|n| n.to_string_lossy().to_string())
                                                .unwrap_or_default();
                                            if chat_core::pasted::is_pasted_text(p) {
                                                // Sent inline to the agent; the chip opens it. A
                                                // long Dronte mention shows its `@token`.
                                                let open = p.display().to_string();
                                                let dronte = chat_core::pasted::dronte_token(p);
                                                let (chip_icon, chip_label, chip_tip) =
                                                    match dronte {
                                                        Some(token) => (
                                                            Icon::Grid,
                                                            token,
                                                            "Estructura de Dronte · enviada completa al agente · clic para abrirla",
                                                        ),
                                                        None => (
                                                            Icon::Note,
                                                            "Texto pegado".to_string(),
                                                            "Texto pegado · enviado completo al agente · clic para abrirlo",
                                                        ),
                                                    };
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "msg-paste-{}",
                                                        p.display()
                                                    )))
                                                    .h(px(24.0))
                                                    .px(px(8.0))
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .rounded(px(Radius::CONTROL))
                                                    .bg(c.surface_3)
                                                    .text_size(px(ty.ui_size_sm))
                                                    .text_color(c.text)
                                                    .cursor_pointer()
                                                    .tooltip(Tooltip::text(&t, chip_tip))
                                                    .child(icon(chip_icon, 14.0, c.muted))
                                                    .child(SharedString::from(chip_label))
                                                    .on_click(cx.listener(
                                                        move |this, _: &ClickEvent, _, cx| {
                                                            let ev = crate::hub::ChatEvent::OpenPath {
                                                                path: open.clone(),
                                                                line: None,
                                                            };
                                                            this.hub.update(cx, |h, cx| {
                                                                h.emit_event(ev, cx)
                                                            });
                                                        },
                                                    ))
                                                    .into_any_element()
                                            } else if crate::composer::is_image_path(p) {
                                                let open = p.clone();
                                                file_chip(&t, &name, c.muted)
                                                    .id(SharedString::from(format!(
                                                        "msg-att-{}",
                                                        p.display()
                                                    )))
                                                    .on_click(cx.listener(
                                                        move |this, _: &ClickEvent, _, cx| {
                                                            this.pending_image = Some(open.clone());
                                                            cx.notify();
                                                        },
                                                    ))
                                                    .into_any_element()
                                            } else {
                                                let open = p.display().to_string();
                                                file_chip(&t, &name, c.text)
                                                    .id(SharedString::from(format!(
                                                        "msg-att-{}",
                                                        p.display()
                                                    )))
                                                    .cursor_pointer()
                                                    .tooltip(Tooltip::text(&t, open.clone()))
                                                    .on_click(cx.listener(
                                                        move |this, _: &ClickEvent, _, cx| {
                                                            let ev = crate::hub::ChatEvent::OpenPath {
                                                                path: open.clone(),
                                                                line: None,
                                                            };
                                                            this.hub.update(cx, |h, cx| {
                                                                h.emit_event(ev, cx)
                                                            });
                                                        },
                                                    ))
                                                    .into_any_element()
                                            }
                                        })),
                                )
                            })
                            .when(!dronte_tables.is_empty(), |d| {
                                d.children(dronte_tables.iter().map(|table| {
                                    self.render_mini_table(&key, table, cx)
                                }))
                            }),
                    )
                    .into_any_element()
            }
            RowKind::Checkpoint { id: cp, label } => {
                let cp = cp.clone();
                let thread = self.thread_id();
                div()
                    .w_full()
                    .min_w_0()
                    .py(px(4.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(12.5))
                    .text_color(c.muted)
                    .child(icon(Icon::History, 16.0, c.muted))
                    .child(format!("Checkpoint · {label}"))
                    .child(
                        Button::ghost(format!("restore-{id}"), &t, "Restaurar…")
                            .tooltip("Vuelve el repositorio a este punto (te pedirá confirmación)")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Some(thread) = thread {
                                    let ev = crate::hub::ChatEvent::RestoreCheckpoint {
                                        thread,
                                        id: cp.clone(),
                                    };
                                    this.hub.update(cx, |h, cx| h.emit_event(ev, cx));
                                }
                            })),
                    )
                    .into_any_element()
            }
            RowKind::Text { body, .. } => {
                let group = self.group_for(&key, 0, CopyKind::Text, cx);
                let cwd = self.cwd();
                let paths = self.paths.clone();
                let md_images = crate::md::local_images(body.parsed(), &cwd);
                // The command blocks of a thread's text run through the same hook as the tool
                // rows' "Abrir en terminal".
                let dronte_present = crate::dronte::present(cx);
                if dronte_present {
                    self.ensure_sql_validations(body.parsed(), cx);
                }
                let run = self.thread_id().map(|thread| {
                    let hub = self.hub.clone();
                    let cwd = cwd.clone();
                    Rc::new(move |command: &str, _: &mut Window, cx: &mut App| {
                        let ev = crate::hub::ChatEvent::OpenInTerminal {
                            thread,
                            command: command.to_owned(),
                            cwd: cwd.clone(),
                        };
                        hub.update(cx, |h, cx| h.emit_event(ev, cx));
                    }) as crate::md::RunCode
                });
                div()
                    .w_full()
                    .min_w_0()
                    .py(px(2.0))
                    .font_family(ty.ui_family)
                    .child(crate::md::render_md_selectable_in_hl(
                        body.parsed(),
                        t,
                        id,
                        &group,
                        &cwd,
                        &paths,
                        run,
                        self.find_highlight(),
                        dronte_present,
                    ))
                    .when(!md_images.is_empty(), |d| {
                        d.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(6.0))
                                .pb(px(4.0))
                                .children(md_images.into_iter().map(|p| {
                                    let name = p
                                        .file_name()
                                        .map(|n| n.to_string_lossy().to_string())
                                        .unwrap_or_default();
                                    let open = p.clone();
                                    file_chip(&t, &name, c.muted)
                                        .id(SharedString::from(format!("md-img-{}", p.display())))
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.pending_image = Some(open.clone());
                                                cx.notify();
                                            },
                                        ))
                                        .into_any_element()
                                })),
                        )
                    })
                    .into_any_element()
            }
            RowKind::Thinking { text, streaming } => {
                let lead: AnyElement = if *streaming {
                    Spinner::new(c.accent).into_any_element()
                } else {
                    icon(Icon::Agents, 16.0, c.muted).into_any_element()
                };
                let label = if *streaming {
                    "Pensando…"
                } else {
                    "Pensamiento"
                };
                let line = tool_line(
                    ("think", id),
                    &t,
                    lead,
                    div().child(label).into_any_element(),
                    None,
                    (!text.trim().is_empty()).then_some(expanded),
                    handler(cx),
                );
                // An empty block (thinking omitted by the agent) must not open an empty box.
                let expanded = expanded && !text.trim().is_empty();
                let sel_el =
                    expanded.then(|| self.selectable_block(&key, 0, CopyKind::Text, text, id, cx));
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(line)
                    .when(expanded, |d| {
                        d.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .my(px(4.0))
                                .px(px(14.0))
                                .py(px(10.0))
                                .rounded(px(Radius::SM))
                                .bg(c.surface_1)
                                .font_family(ty.ui_family)
                                .text_size(px(ty.ui_size_md))
                                .line_height(relative(1.55))
                                .text_color(c.muted)
                                .children(sel_el),
                        )
                    })
                    .into_any_element()
            }
            RowKind::Explored {
                label,
                items,
                running,
            } => {
                let lead: AnyElement = if *running {
                    Spinner::new(c.accent).into_any_element()
                } else {
                    icon(Icon::Search, 16.0, c.muted).into_any_element()
                };
                let line = tool_line(
                    ("explored", id),
                    &t,
                    lead,
                    div()
                        .child(SharedString::from(label.clone()))
                        .into_any_element(),
                    None,
                    Some(expanded),
                    handler(cx),
                );
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(line)
                    .when(expanded, |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .ml(px(24.0))
                                .mb(px(4.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .children(items.iter().map(|it| {
                                    let glyph: AnyElement = match it.class {
                                        ToolClass::List => {
                                            icon(Icon::Folder, 14.0, c.muted).into_any_element()
                                        }
                                        ToolClass::Search => {
                                            icon(Icon::Search, 14.0, c.muted).into_any_element()
                                        }
                                        _ => file_glyph(
                                            it.label.rsplit(' ').next().unwrap_or(""),
                                            c.muted,
                                        ),
                                    };
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .h(px(24.0))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .text_size(px(12.5))
                                        .text_color(c.muted)
                                        .child(glyph)
                                        .child(
                                            div()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(SharedString::from(it.label.clone())),
                                        )
                                })),
                        )
                    })
                    .into_any_element()
            }
            RowKind::Command {
                cmd,
                status,
                duration_ms,
                output,
            } => {
                let (verb, lead): (&str, AnyElement) = match status {
                    ToolStatus::Running => ("Running", Spinner::new(c.accent).into_any_element()),
                    ToolStatus::Ok => (
                        "Ran",
                        icon(Icon::Terminal, 16.0, c.muted).into_any_element(),
                    ),
                    ToolStatus::Failed => (
                        "Failed",
                        icon(Icon::Terminal, 16.0, t.colors.error).into_any_element(),
                    ),
                    ToolStatus::Cancelled => (
                        "Cancelled",
                        icon(Icon::Terminal, 16.0, c.muted).into_any_element(),
                    ),
                };
                let label = div()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_none()
                            .text_color(if *status == ToolStatus::Failed {
                                t.colors.error
                            } else {
                                c.muted
                            })
                            .child(verb),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink()
                            .max_w(px(560.0))
                            .px(px(7.0))
                            .py(px(1.0))
                            .rounded(px(Radius::CHIP))
                            .bg(c.surface_2)
                            .font_family(ty.mono_family)
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(crate::md::command_text(
                                cmd.lines().next().unwrap_or(""),
                                &t,
                            )),
                    )
                    .into_any_element();
                let meta = duration_ms.map(|d| {
                    div()
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.outline)
                        .child(format_duration_ms(d))
                        .into_any_element()
                });
                let line = tool_line(
                    ("cmd", id),
                    &t,
                    lead,
                    label,
                    meta,
                    Some(expanded),
                    handler(cx),
                );
                let thread = self.thread_id();
                let cwd = self.cwd();
                let cmd_full = cmd.clone();
                // Only the tail is shaped and kept alive by the selection group; "Copiar salida"
                // reads the whole output from the row.
                let out_text = match output.as_deref() {
                    Some(o) => {
                        let (tail, omitted) =
                            crate::util::tail_of(o, crate::util::OUTPUT_SHOW_BYTES);
                        if omitted == 0 {
                            tail.to_string()
                        } else {
                            format!(
                                "… {} KB anteriores omitidos (Copiar salida los incluye)\n{tail}",
                                omitted / 1024
                            )
                        }
                    }
                    None if *status == ToolStatus::Running => "…".into(),
                    None => "(sin salida)".into(),
                };
                let paths = self.paths.clone();
                let expanded_parts = expanded.then(|| {
                    let g = self.group_for(&key, 0, CopyKind::Command, cx);
                    let mut segs = Segments::new();
                    let seg = segs.push(out_text.clone(), Gap::Block);
                    g.set_segments(segs);
                    let (out_hl, out_links) =
                        crate::md::output_tint_in(&out_text, &t, Some(&cwd), Some(&paths));
                    let out_el = g
                        .container(("cmd-sel", id), &t)
                        .w_full()
                        .min_w_0()
                        .child(
                            ScrollArea::new(("cmd-out", id), &t)
                                .w_full()
                                .min_w_0()
                                .max_h(px(220.0))
                                .px(px(14.0))
                                .pt(px(10.0))
                                .pb(px(6.0))
                                .font_family(ty.mono_family)
                                .text_size(px(ty.ui_size_sm))
                                .line_height(relative(1.45))
                                .text_color(c.muted)
                                .child(
                                    SelectableText::new(
                                        &g,
                                        seg,
                                        SharedString::from(out_text.clone()),
                                    )
                                    .with_highlights(out_hl)
                                    .links(out_links),
                                ),
                        )
                        .into_any_element();
                    (out_el, self.command_copy_buttons(&key, id, cx))
                });
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(line)
                    .children(expanded_parts.map(|(out_el, copy_btns)| {
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .my(px(4.0))
                            .ml(px(24.0))
                            .rounded(px(Radius::SM))
                            .bg(c.surface_1)
                            .flex()
                            .flex_col()
                            .child(out_el)
                            .child(
                                div()
                                    .px(px(8.0))
                                    .pb(px(8.0))
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(4.0))
                                    .children(copy_btns)
                                    .child(
                                        Button::ghost(format!("open-term-{id}"), &t, "Abrir en terminal")
                                            .icon(Icon::Terminal)
                                            .tooltip("Muestra el comando con su salida real en una pestaña de terminal")
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                if let Some(thread) = thread {
                                                    let ev = crate::hub::ChatEvent::OpenInTerminal {
                                                        thread,
                                                        command: cmd_full.clone(),
                                                        cwd: cwd.clone(),
                                                    };
                                                    this.hub.update(cx, |h, cx| h.emit_event(ev, cx));
                                                }
                                            })),
                                    ),
                            )
                    }))
                    .into_any_element()
            }
            RowKind::Edit {
                verb,
                path,
                title,
                adds,
                dels,
                status,
                summary,
            } => {
                let shown = path.clone().unwrap_or_else(|| title.clone());
                let name = file_name(&shown).to_string();
                let lead: AnyElement = match status {
                    ToolStatus::Running => Spinner::new(c.accent).into_any_element(),
                    ToolStatus::Failed => {
                        icon(Icon::Alert, 16.0, t.colors.error).into_any_element()
                    }
                    _ => icon(Icon::Edit, 16.0, c.muted).into_any_element(),
                };
                let opens = path.clone();
                let thread = self.thread_id();
                let cwd = self.cwd();
                let chip = file_chip(&t, &name, c.text)
                    .id(("edit-chip", id))
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_4))
                    .tooltip(Tooltip::text(&t, format!("{shown}\nAbrir con su diff")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let (Some(thread), Some(p)) = (thread, opens.clone()) {
                            let ev = crate::hub::ChatEvent::OpenDiff {
                                thread,
                                path: p,
                                cwd: cwd.clone(),
                            };
                            this.hub.update(cx, |h, cx| h.emit_event(ev, cx));
                        }
                    }));
                let label = div()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_none().child(*verb))
                    .child(chip)
                    .when_some(*adds, |d, a| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(t.colors.success)
                                .child(format!("+{a}")),
                        )
                    })
                    .when_some(*dels, |d, x| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(t.colors.error)
                                .child(format!("−{x}")),
                        )
                    })
                    .into_any_element();
                let expandable = summary.is_some();
                let line = tool_line(
                    ("edit", id),
                    &t,
                    lead,
                    label,
                    None,
                    expandable.then_some(expanded),
                    if expandable { handler(cx) } else { None },
                );
                let sel_el = (expanded && expandable).then(|| {
                    self.selectable_block(
                        &key,
                        0,
                        CopyKind::Command,
                        summary.as_deref().unwrap_or(""),
                        id,
                        cx,
                    )
                });
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(line)
                    .when(expanded && expandable, |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .my(px(4.0))
                                .ml(px(24.0))
                                .px(px(14.0))
                                .py(px(10.0))
                                .rounded(px(Radius::SM))
                                .bg(c.surface_1)
                                .font_family(ty.mono_family)
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .children(sel_el),
                        )
                    })
                    .into_any_element()
            }
            RowKind::Tool {
                title,
                class,
                status,
                duration_ms,
                summary,
                mcp,
            } => {
                let lead: AnyElement = match status {
                    ToolStatus::Running => Spinner::new(c.accent).into_any_element(),
                    ToolStatus::Failed => {
                        icon(Icon::Alert, 16.0, t.colors.error).into_any_element()
                    }
                    _ => icon(
                        match class {
                            _ if mcp.is_some() => Icon::Plugin,
                            ToolClass::Web => Icon::Search,
                            ToolClass::Task => Icon::Task,
                            _ => Icon::Snippet,
                        },
                        16.0,
                        c.muted,
                    )
                    .into_any_element(),
                };
                let meta = duration_ms.map(|d| {
                    div()
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.outline)
                        .child(format_duration_ms(d))
                        .into_any_element()
                });
                let expandable = summary.is_some();
                let title_el = |text: String| {
                    div()
                        .min_w_0()
                        .max_w(px(640.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(SharedString::from(text))
                };
                // An MCP call reads "MCP [server · tool] title": the chip names the server, the
                // title stays only when it says more than the tool's own name.
                let label = match mcp {
                    Some((server, tool)) => {
                        let extra = title.trim();
                        let redundant = extra.is_empty()
                            || extra.eq_ignore_ascii_case(tool)
                            || crate::slash::mcp_parts(extra).is_some();
                        div()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().flex_none().child("MCP"))
                            .child(
                                mcp_pill(&t, server, tool)
                                    .flex_none()
                                    .id(("mcp-chip", id))
                                    .tooltip(Tooltip::text(
                                        &t,
                                        format!("Herramienta «{tool}» del servidor MCP «{server}»"),
                                    )),
                            )
                            .when(!redundant, |d| d.child(title_el(extra.to_string())))
                            .into_any_element()
                    }
                    None => title_el(title.clone()).into_any_element(),
                };
                let line = tool_line(
                    ("tool", id),
                    &t,
                    lead,
                    label,
                    meta,
                    expandable.then_some(expanded),
                    if expandable { handler(cx) } else { None },
                );
                let sel_el = (expanded && expandable).then(|| {
                    self.selectable_block(
                        &key,
                        0,
                        CopyKind::Command,
                        summary.as_deref().unwrap_or(""),
                        id,
                        cx,
                    )
                });
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(line)
                    .when(expanded && expandable, |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .my(px(4.0))
                                .ml(px(24.0))
                                .px(px(14.0))
                                .py(px(10.0))
                                .rounded(px(Radius::SM))
                                .bg(c.surface_1)
                                .text_size(px(12.5))
                                .text_color(c.muted)
                                .children(sel_el),
                        )
                    })
                    .into_any_element()
            }
            RowKind::Skill { name } => {
                let cwd = self.cwd();
                self.ensure_skills(cx);
                let entry = crate::slash::index_for(Some(&cwd)).get(name).cloned();
                let tip = entry
                    .as_ref()
                    .map(|e| e.description.clone())
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or_else(|| {
                        "Skill del agente · clic para abrir su SKILL.md".to_string()
                    });
                let known = entry.as_ref().map(|e| e.path.clone());
                let fallback = name.clone();
                let resolve_cwd = cwd;
                div()
                    .w_full()
                    .min_w_0()
                    .py(px(2.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(div().flex_none().child("Skill"))
                    .child(
                        skill_pill(&t, name)
                            .id(("skill-chip", id))
                            .cursor_pointer()
                            .tooltip(Tooltip::text(&t, tip))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let found = known.clone().or_else(|| {
                                    crate::slash::resolve_skill_path(Some(&resolve_cwd), &fallback)
                                });
                                if let Some(path) = found {
                                    this.hub.update(cx, |h, cx| {
                                        h.emit_event(
                                            crate::hub::ChatEvent::OpenPath {
                                                path: path.display().to_string(),
                                                line: None,
                                            },
                                            cx,
                                        )
                                    });
                                }
                            })),
                    )
                    .into_any_element()
            }
            RowKind::Approval {
                request_id,
                tool,
                detail,
                state,
            } => {
                // Structured questionnaires (Claude `AskUserQuestion`) have their own card.
                if crate::questions::is_question_tool(tool)
                    && let Some(el) =
                        self.question_card(&row.key, request_id, detail, *state, window, cx)
                {
                    return el;
                }
                // A plan approval belongs to the plan card (its footer accepts or refines).
                if tool == crate::artifacts::PLAN_TOOL && self.plan_owns_approval(request_id) {
                    return div().w_full().h(px(0.0)).into_any_element();
                }
                if *state == ApprovalState::Pending {
                    self.permission_card(&row.key, id, request_id, tool, detail, window, cx)
                } else {
                    let ok = matches!(state, ApprovalState::Allowed | ApprovalState::AlwaysAllowed);
                    div()
                        .w_full()
                        .min_w_0()
                        .h(px(28.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.muted)
                        .child(icon(
                            if ok { Icon::Check } else { Icon::Close },
                            16.0,
                            if ok { t.colors.success } else { c.muted },
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(SharedString::from(format!(
                                    "{} · {tool}{}",
                                    approval_outcome(*state),
                                    if detail.trim().is_empty() {
                                        String::new()
                                    } else {
                                        format!(" {}", detail.lines().next().unwrap_or(""))
                                    }
                                ))),
                        )
                        .into_any_element()
                }
            }
            RowKind::Limit { card } => self.limit_card_el(card, cx),
            RowKind::System { text } => div()
                .w_full()
                .min_w_0()
                .py(px(4.0))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .text_size(px(12.5))
                .line_height(relative(1.5))
                .text_color(c.muted)
                .child(div().pt(px(1.0)).child(icon(Icon::Dots, 16.0, c.muted)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(SharedString::from(text.clone())),
                )
                .into_any_element(),
            RowKind::Images { paths } => div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .py(px(6.0))
                .children(paths.iter().map(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let open = p.clone();
                    let mut h = DefaultHasher::new();
                    p.hash(&mut h);
                    let thumb = self.shot_thumb(p, window, cx);
                    div()
                        .id(("shot", h.finish()))
                        .w(px(168.0))
                        .h(px(120.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .cursor_pointer()
                        .tooltip(Tooltip::text(&t, p.display().to_string()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.pending_image = Some(open.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w_full()
                                .h(px(96.0))
                                .rounded(px(Radius::SM))
                                .overflow_hidden()
                                .bg(c.surface_2)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(match &thumb {
                                    Some(ready) => img(ready.clone())
                                        .size_full()
                                        .object_fit(ObjectFit::Contain)
                                        .into_any_element(),
                                    None => file_glyph(&name, c.muted),
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(18.0))
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from(name)),
                        )
                }))
                .into_any_element(),
            RowKind::Plan {
                body,
                version,
                approval,
            } => self.plan_artifact_el(
                &row.key,
                body.text(),
                *version,
                approval.clone(),
                expanded,
                window,
                cx,
            ),
            RowKind::Todos { items, latest } => {
                self.todos_artifact_el(&row.key, items, *latest, window, cx)
            }
            RowKind::TurnSummary { summary } => {
                self.turn_summary_el(&row.key, summary, expanded, window, cx)
            }
            RowKind::Footer { cost, tokens } => {
                let mut parts = Vec::new();
                let mut tip = Vec::new();
                if let Some(cost) = cost {
                    let src = match cost.source {
                        CostSource::Reported => "reportado",
                        CostSource::Estimated => "estimado",
                    };
                    parts.push(format_cost(cost.usd));
                    tip.push(format!("{} · {src}", format_cost(cost.usd)));
                }
                if *tokens > 0 {
                    parts.push(format!("{} tokens", format_tokens(*tokens)));
                    tip.push(format!("{} tokens en este mensaje", format_tokens(*tokens)));
                }
                div()
                    .id(("footer", id))
                    .w_full()
                    .h(px(22.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(c.outline)
                    .child(div().child(parts.join(" · ")))
                    .tooltip(Tooltip::text(&t, tip.join("\n")))
                    .into_any_element()
            }
            RowKind::Working => div()
                .w_full()
                .h(px(32.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child(working_bars(&t))
                .child("Working…")
                .into_any_element(),
            RowKind::Error { text } => div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .my(px(6.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(Radius::SM))
                .bg(c.surface_1)
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .text_size(px(ty.ui_size_md))
                .line_height(relative(1.5))
                .text_color(c.error)
                .child(div().pt(px(1.0)).child(icon(Icon::Alert, 16.0, c.error)))
                .child(div().flex_1().min_w_0().child(self.selectable_block(
                    &key,
                    0,
                    CopyKind::Text,
                    text,
                    id,
                    cx,
                )))
                .into_any_element(),
        }
    }

    /// The "Restaurar" / "Bifurcar" actions of a hovered message bar. "Restaurar" is only offered
    /// on user messages and, without a checkpoint, is disabled with the reason in its tooltip.
    pub(crate) fn history_actions(
        &mut self,
        row: &ChatRow,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = self.theme;
        let mut out = Vec::new();
        let Some(seq) = row.key.seq() else {
            return out;
        };
        if matches!(row.kind, RowKind::User { .. }) {
            let has_checkpoint = matches!(
                &row.kind,
                RowKind::User {
                    checkpoint: Some(_),
                    ..
                }
            );
            let pending = self
                .hub
                .read(cx)
                .rewind_confirm(self.thread_id(), seq)
                .is_some();
            if !pending {
                let mut button = Button::ghost(format!("rewind-{id}"), &t, "Restaurar")
                    .icon(Icon::History)
                    .tooltip(
                        "Restaurar hasta aquí: descarta los mensajes posteriores y vuelve los \
                         archivos a este punto",
                    );
                if has_checkpoint {
                    button =
                        button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.request_rewind(seq, cx)
                        }));
                } else {
                    button = button.disabled(true).tooltip(
                        "Este mensaje no tiene checkpoint de archivos: no se puede restaurar el \
                         proyecto a este punto",
                    );
                }
                out.push(button.into_any_element());
            }
        }
        out.push(
            Button::ghost(format!("fork-{id}"), &t, "Bifurcar")
                .icon(Icon::GitBranch)
                .tooltip(
                    "Bifurcar desde aquí: crea un hilo nuevo con la conversación hasta este mensaje",
                )
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.start_fork(seq, cx)),
                )
                .into_any_element(),
        );
        out
    }

    /// The floating history bar of a row that does not get the message bar (tool, thinking,
    /// checkpoint, system rows...): only "Bifurcar", shown while the row is hovered.
    fn history_bar(
        &mut self,
        row: &Rc<ChatRow>,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if matches!(row.kind, RowKind::Text { .. } | RowKind::User { .. }) {
            return None;
        }
        row.key.seq()?;
        let key = row.key.clone();
        let visible = self.hover_row.as_ref() == Some(&key)
            || self
                .bar_focus
                .get(&key)
                .is_some_and(|h| h.contains_focused(window, cx));
        if !visible {
            return None;
        }
        self.bar_built = Some(key.clone());
        let actions = self.history_actions(row, id, cx);
        if actions.is_empty() {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let zone = self.bar_zone.clone();
        let zone_key = key;
        Some(
            div()
                .id(("history-bar", id))
                .absolute()
                .top(px(-8.0))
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
                .children(actions)
                .into_any_element(),
        )
    }

    /// The confirmation card under the user message a rewind points at. Nothing is dropped until
    /// its "Restaurar" button is pressed.
    fn rewind_panel(
        &mut self,
        row: &ChatRow,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(row.kind, RowKind::User { .. }) {
            return None;
        }
        let seq = row.key.seq()?;
        let thread = self.thread_id()?;
        let confirm = self
            .hub
            .read(cx)
            .rewind_confirm(Some(thread), seq)
            .cloned()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let ok = confirm.clone();
        let n = confirm.discarded;
        Some(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .pt(px(4.0))
                .child(
                    div()
                        .max_w(relative(0.82))
                        .min_w_0()
                        .px(px(14.0))
                        .py(px(12.0))
                        .rounded(px(Radius::MD))
                        .border_1()
                        .border_color(c.outline_soft)
                        .bg(c.surface_1)
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c.text)
                                .child("Restaurar hasta aquí"),
                        )
                        .child(
                            div()
                                .text_size(px(ty.ui_size_md))
                                .line_height(relative(1.5))
                                .text_color(c.muted)
                                .child(SharedString::from(format!(
                                    "Se descartarán {n} mensajes y los cambios de archivos \
                                     posteriores. El mensaje volverá al cuadro de texto para \
                                     editarlo."
                                ))),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    Button::action(format!("rewind-ok-{id}"), &t, "Restaurar")
                                        .icon(Icon::History)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.confirm_rewind(ok.clone(), cx)
                                            },
                                        )),
                                )
                                .child(
                                    Button::ghost(format!("rewind-cancel-{id}"), &t, "Cancelar")
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.hub.update(cx, |h, cx| h.cancel_rewind(cx));
                                                cx.notify();
                                            },
                                        )),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// "Restaurar" was clicked: remember what the confirmation says and show it under the row.
    fn request_rewind(&mut self, seq: u32, cx: &mut Context<Self>) {
        let Some(thread) = self.thread_id() else {
            return;
        };
        let Some(rt) = self.runtime() else {
            return;
        };
        let (prompt, attachments, discarded) =
            rt.with_state(|st| match st.messages.get(seq as usize) {
                Some(m) => (
                    m.plain_text(),
                    m.attachments.clone(),
                    st.messages.len() - seq as usize,
                ),
                None => (String::new(), Vec::new(), 0),
            });
        if prompt.trim().is_empty() && attachments.is_empty() {
            return;
        }
        self.hub.update(cx, |h, cx| {
            h.request_rewind(
                RewindConfirm {
                    thread,
                    seq,
                    prompt,
                    attachments,
                    discarded,
                },
                cx,
            )
        });
        cx.notify();
    }

    /// The user confirmed the rewind: the runtime restores the files and truncates the thread; the
    /// message goes back to the composer.
    fn confirm_rewind(&mut self, confirm: RewindConfirm, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime().cloned() else {
            return;
        };
        match rt.rewind_to(confirm.seq) {
            Ok(point) => {
                self.hub.update(cx, |h, cx| h.cancel_rewind(cx));
                let (text, attachments) = (point.prompt, point.attachments);
                self.composer().clone().update(cx, |c, cx| {
                    c.set_text(&text, cx);
                    if !attachments.is_empty() {
                        c.add_attachments(attachments, cx);
                    }
                });
                self.show_toast(
                    format!("Hilo rebobinado: {} mensajes descartados", point.discarded),
                    false,
                    cx,
                );
                cx.notify();
            }
            Err(e) => self.show_toast(format!("No se pudo rebobinar: {e}"), true, cx),
        }
    }

    /// "Bifurcar desde aquí": creates the fork off the UI thread (a worktree may be created) and
    /// asks the host to open it. The original thread is untouched.
    fn start_fork(&mut self, seq: u32, cx: &mut Context<Self>) {
        let Some(thread) = self.thread_id() else {
            return;
        };
        let store = self.hub.read(cx).store().clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { store.fork_thread(thread, seq) })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(rec) => view.hub.update(cx, |h, cx| {
                    h.emit_event(crate::hub::ChatEvent::OpenThread(rec.id), cx)
                }),
                Err(e) => view.show_toast(format!("No se pudo bifurcar: {e}"), true, cx),
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod send_anim_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn anim() -> (SendAnim, Instant) {
        let start = Instant::now();
        (
            SendAnim {
                key: RowKey::User(1),
                start,
            },
            start,
        )
    }

    #[test]
    fn the_sent_bubble_enters_then_rests() {
        let _r = ui_kit::motion::testing::reduced_motion_override(false);
        let (a, start) = anim();
        let first = a.pose(start + Duration::from_millis(1));
        assert!(
            first.running && first.opacity < 0.5,
            "starts hidden and running"
        );
        let mid = a.pose(start + Duration::from_millis(300));
        assert!(mid.running && mid.opacity > first.opacity);
        let end = a.pose(start + Duration::from_millis(800));
        assert!(!end.running, "ends: no more frames are needed");
        assert_eq!((end.scale, end.opacity), (1.0, 1.0));
    }

    #[test]
    fn reduced_motion_skips_the_animation() {
        let _r = ui_kit::motion::testing::reduced_motion_override(true);
        let (a, start) = anim();
        assert!(!a.pose(start + Duration::from_millis(1)).running);
    }
}
