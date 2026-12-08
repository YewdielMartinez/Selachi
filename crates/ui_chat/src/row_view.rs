//! Painting of the conversation rows (`ChatRow` -> gpui elements). The rows are the view-model of
//! [`crate::rows`]; this file only decides how each kind looks.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use chat_core::{ApprovalDecision, ApprovalState, CostSource, ToolClass, ToolStatus};
use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, IntoElement, ObjectFit, ParentElement as _,
    SharedString, Styled as _, Window, div, img, prelude::*, px, relative,
};
use theme::Radius;
use ui_kit::{
    Button, ContextMenu, Gap, Icon, ScrollArea, Segments, SelectableText, Spinner, Tooltip, icon,
};

use crate::chat_view::ChatView;
use crate::copy::CopyKind;
use crate::rows::{ChatRow, RowKey, RowKind, approval_outcome};
use crate::util::{file_name, format_cost, format_duration_ms, format_tokens};
use crate::widgets::{file_chip, file_glyph, tool_line, working_bars};

pub(crate) fn row_id(key: &RowKey) -> usize {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish() as usize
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
        let id = row_id(&row.key);
        let bar = self.message_bar(&row, id, window, cx);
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
            .when(hoverable && !selecting, |d| {
                d.child(self.hover_probe(&key, cx))
            })
            .child(body)
            .children(selection_bar)
            .children(bar)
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
            RowKind::User { text, attachments } => {
                let cwd = self.cwd();
                let paths = self.paths.clone();
                let group = self.group_for(&key, 0, CopyKind::Text, cx);
                let text_el = crate::md::render_plain_selectable(text, t, id, &group, &cwd, &paths);
                div()
                    .w_full()
                    .min_w_0()
                    .pt(px(14.0))
                    .pb(px(6.0))
                    .flex()
                    .flex_row()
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
                                            if crate::composer::is_image_path(p) {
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
                                                file_chip(&t, &name, c.muted).into_any_element()
                                            }
                                        })),
                                )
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
                    .child(crate::md::render_md_selectable_in(
                        body.parsed(),
                        t,
                        id,
                        &group,
                        &cwd,
                        &paths,
                        run,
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
            } => {
                let lead: AnyElement = match status {
                    ToolStatus::Running => Spinner::new(c.accent).into_any_element(),
                    ToolStatus::Failed => {
                        icon(Icon::Alert, 16.0, t.colors.error).into_any_element()
                    }
                    _ => icon(
                        match class {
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
                let line = tool_line(
                    ("tool", id),
                    &t,
                    lead,
                    div()
                        .min_w_0()
                        .max_w(px(640.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(SharedString::from(title.clone()))
                        .into_any_element(),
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
            RowKind::Approval {
                request_id,
                tool,
                detail,
                state,
            } => {
                if *state == ApprovalState::Pending {
                    let (a, d, s) = (request_id.clone(), request_id.clone(), request_id.clone());
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .my(px(8.0))
                        .p(px(14.0))
                        .rounded(px(Radius::MD))
                        .bg(c.surface_1)
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c.text)
                                .child(icon(Icon::Alert, 16.0, t.colors.warning))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(SharedString::from(format!(
                                            "El agente pide permiso: {tool}"
                                        ))),
                                ),
                        )
                        .when(!detail.trim().is_empty(), |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(120.0))
                                    .overflow_hidden()
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(Radius::PILL))
                                    .bg(c.surface_2)
                                    .font_family(ty.mono_family)
                                    .text_size(px(ty.ui_size_sm))
                                    .text_color(c.muted)
                                    .child(SharedString::from(detail.clone())),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(Button::action(format!("approve-{id}"), &t, "Permitir").icon(Icon::Check).on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| this.approve(&a, ApprovalDecision::Allow, cx),
                                )))
                                .child(Button::tonal(format!("deny-{id}"), &t, "Rechazar").on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| this.approve(&d, ApprovalDecision::Deny, cx),
                                )))
                                .child(
                                    Button::ghost(format!("always-{id}"), &t, "Siempre")
                                        .tooltip("Permitir y no volver a preguntar por esta herramienta en este hilo")
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.approve(&s, ApprovalDecision::Always, cx))),
                                ),
                        )
                        .into_any_element()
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
}
