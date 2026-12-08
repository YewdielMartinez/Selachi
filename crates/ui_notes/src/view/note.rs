//! The open note: header, Markdown editor/preview, format bar, menus and the send row.
//!
//! Moved out of `view.rs`.

use super::*;

impl NotesPanel {
    fn render_format_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let e = cx.entity();
        let button = |id: &'static str, label: &'static str| GhostButton::new(id, &t, label);
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(tokens::space::S1))
            .child({
                let e = e.clone();
                button("notes-fmt-bold", "B")
                    .tooltip("Negrita (Ctrl+B)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.bold(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-italic", "I")
                    .tooltip("Cursiva (Ctrl+I)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.italic(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-strike", "S")
                    .tooltip("Tachado (Ctrl+Shift+X)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.strike(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-code", "C")
                    .tooltip("Código (Ctrl+E)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.code(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-link", "Enlace")
                    .icon(Icon::Link)
                    .tooltip("Enlace (Ctrl+K)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.link(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-list", "Lista")
                    .icon(Icon::List)
                    .tooltip("Viñetas (Ctrl+Shift+8)")
                    .on_click(move |_, _, cx| {
                        e.update(cx, |v, cx| v.list(notes_core::ListKind::Bullet, cx))
                    })
            })
            .child({
                let e = e.clone();
                button("notes-fmt-task", "Tarea")
                    .icon(Icon::Task)
                    .tooltip("Tarea (Ctrl+Shift+9)")
                    .on_click(move |_, _, cx| {
                        e.update(cx, |v, cx| v.list(notes_core::ListKind::Task, cx))
                    })
            })
            .child({
                let e = e.clone();
                button("notes-fmt-table", "Tabla")
                    .icon(Icon::Grid)
                    .tooltip("Insertar tabla (Ctrl+Alt+T)")
                    .on_click(move |_, window, cx| {
                        e.update(cx, |v, cx| v.open_table_prompt(window, cx))
                    })
            })
            .child({
                button("notes-fmt-help", "?")
                    .tooltip("Atajos de Markdown")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.toggle_shortcuts(cx)))
            });
        bar = bar.flex_none();
        bar.into_any_element()
    }

    fn render_table_prompt(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let prompt = self.table_prompt.as_ref()?;
        let t = self.theme;
        let e = cx.entity();
        let label = |text: &'static str| {
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_color(t.colors.muted)
                .text_size(px(t.typography.ui_size_xs))
                .child(text)
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::space::S2))
                .p(px(tokens::space::S2))
                .rounded(px(Radius::CONTROL))
                .bg(t.colors.surface_2)
                .child(label("Filas"))
                .child(div().w(px(56.0)).child(prompt.rows.clone()))
                .child(label("Columnas"))
                .child(div().w(px(56.0)).child(prompt.cols.clone()))
                .child({
                    let e = e.clone();
                    GhostButton::new("notes-table-insert", &t, "Insertar")
                        .on_click(move |_, _, cx| e.update(cx, |v, cx| v.accept_table(cx)))
                })
                .child({
                    GhostButton::new("notes-table-cancel", &t, "Cancelar")
                        .on_click(move |_, _, cx| e.update(cx, |v, cx| v.cancel_table(cx)))
                })
                .into_any_element(),
        )
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(menu) = &self.menu else {
            return div().into_any_element();
        };
        let t = self.theme;
        let e = cx.entity();
        // Keyboard focus stays in the editor (the menu filters while typing), so this is a
        // scrollable list rather than a `Menu`, which takes focus when it opens.
        let mut card = ScrollArea::new("notes-menu", &t)
            .flex_none()
            .max_h(px(220.0))
            .flex_col()
            .gap(px(tokens::space::S1))
            .p(px(tokens::space::S1))
            .rounded(px(Radius::CONTROL))
            .bg(t.colors.surface_2);
        for (ix, row) in menu.rows.iter().enumerate() {
            let selected = ix == menu.selected;
            let mut item = div()
                .id(("notes-menu-row", ix))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(tokens::space::S2))
                .px(px(tokens::space::S2))
                .py(px(tokens::space::S1))
                .rounded(px(Radius::SM))
                .text_color(t.colors.text)
                .child(div().flex_1().min_w_0().truncate().child(row.label.clone()));
            if !row.hint.is_empty() {
                item = item.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(t.colors.muted)
                        .text_size(px(t.typography.ui_size_xs))
                        .child(row.hint.clone()),
                );
            }
            if selected {
                item = item.bg(t.colors.surface_3);
            }
            let e = e.clone();
            card = card.child(item.on_click(move |_, window, cx| {
                e.update(cx, |v, cx| {
                    if let Some(m) = &mut v.menu {
                        m.selected = ix;
                    }
                    v.accept_menu(window, cx);
                })
            }));
        }
        card.into_any_element()
    }

    pub(super) fn render_shortcuts(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let e = cx.entity();
        let rows = [
            ("Ctrl+B", "Negrita"),
            ("Ctrl+I", "Cursiva"),
            ("Ctrl+Shift+X", "Tachado"),
            ("Ctrl+E", "Código (bloque si varias líneas)"),
            ("Ctrl+K", "Enlace: el portapapeles o la URL seleccionada"),
            ("Ctrl+Shift+K", "Enlace a nota [[…]] con autocompletado"),
            ("Ctrl+1 / 2 / 3", "Título 1, 2 o 3 (alterna)"),
            ("Ctrl+Shift+7", "Lista numerada"),
            ("Ctrl+Shift+8", "Viñetas"),
            ("Ctrl+Shift+9", "Tarea - [ ]"),
            ("Ctrl+Shift+.", "Cita"),
            (
                "Tab / Shift+Tab",
                "Sangrar / desangrar la lista; saltar celdas",
            ),
            ("Enter", "Siguiente elemento; nueva fila en una tabla"),
            ("Ctrl+Enter", "Marcar o desmarcar la tarea del cursor"),
            ("Ctrl+Alt+T", "Insertar tabla"),
            ("/", "Comandos al inicio de línea"),
        ];
        let mut list = ScrollArea::new("notes-shortcuts-list", &t)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S1));
        for (ix, (keys, label)) in rows.iter().enumerate() {
            list = list.child(
                div()
                    .id(("notes-shortcut", ix))
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(tokens::space::S2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(t.colors.text)
                            .child(*label),
                    )
                    .child(Pill::compact(format!("notes-shortcut-key-{ix}"), &t).label(*keys)),
            );
        }
        div()
            .id("notes-shortcuts")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S2))
            .p(px(tokens::space::S3))
            .rounded(px(Radius::MD))
            .bg(t.colors.surface_1)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(tokens::space::S2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.colors.text)
                            .child("Atajos de Markdown"),
                    )
                    .child({
                        IconButton::new("notes-shortcuts-close", &t, Icon::Close)
                            .on_click(move |_, _, cx| e.update(cx, |v, cx| v.toggle_shortcuts(cx)))
                    }),
            )
            .child(list)
            .child(
                div()
                    .flex_none()
                    .text_color(t.colors.muted)
                    .text_size(px(t.typography.ui_size_xs))
                    .child(
                        "Ctrl+B, Ctrl+K y Ctrl+1–3 también son atajos globales de la app; \
                         dentro del editor hacen formato.",
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_note(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let Some(open) = self.open.clone() else {
            return div().into_any_element();
        };
        let entity = cx.entity();
        let title = self.entry_title(&open.path, cx);

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S2))
            .size_full()
            .min_h_0()
            .child(self.note_header(&open, &title, cx));

        if let Some(field) = &self.rename {
            let e = entity.clone();
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(tokens::space::S2))
                    .child(div().flex_1().min_w_0().child(field.clone()))
                    .child(
                        GhostButton::new("notes-rename-ok", &t, "Aceptar")
                            .on_click(move |_, _, cx| e.update(cx, |v, cx| v.commit_rename(cx))),
                    ),
            );
        }
        if self.confirm_delete {
            let (ok, cancel) = (entity.clone(), entity);
            col =
                col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(tokens::space::S2))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(t.colors.text)
                                .child("¿Borrar esta nota?"),
                        )
                        .child(GhostButton::new("notes-delete-ok", &t, "Borrar").on_click(
                            move |_, _, cx| ok.update(cx, |v, cx| v.delete_confirmed(cx)),
                        ))
                        .child(
                            GhostButton::new("notes-delete-no", &t, "Cancelar").on_click(
                                move |_, _, cx| {
                                    cancel.update(cx, |v, cx| {
                                        v.confirm_delete = false;
                                        cx.notify();
                                    })
                                },
                            ),
                        ),
                );
        }
        col = col.child(self.note_toolbar(cx));
        if !self.preview && !self.shortcuts {
            col = col.child(self.render_format_bar(cx));
        }
        if let Some(notice) = &self.notice {
            col = col.child(
                div()
                    .text_color(t.colors.muted)
                    .text_size(px(t.typography.ui_size_xs))
                    .child(notice.clone()),
            );
        }
        if let Some(prompt) = self.render_table_prompt(cx) {
            col = col.child(prompt);
        }
        if self.menu.is_some() {
            col = col.child(self.render_menu(cx));
        }

        col = col.child(self.note_content(cx));
        if let Some(links) = self.note_link_pills(cx) {
            col = col.child(links);
        }
        col = col.child(self.note_send_row(cx));
        col.into_any_element()
    }

    fn note_header(&self, open: &Open, title: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let entity = cx.entity();
        let scope_label = match open.scope {
            NoteScope::Project => "Proyecto",
            NoteScope::Global => "Global",
        };
        let back = {
            let e = entity.clone();
            IconButton::new("notes-back", &t, Icon::Close).on_click(move |_, _, cx| {
                e.update(cx, |v, cx| {
                    v.flush(cx);
                    v.detach();
                    cx.notify();
                });
            })
        };
        div()
            .flex()
            .items_center()
            .gap(px(tokens::space::S2))
            .child(back)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.colors.text)
                    .child(display_title(title)),
            )
            .child(Pill::compact("notes-scope", &t).label(scope_label))
            .child({
                let e = entity.clone();
                IconButton::new("notes-pin", &t, Icon::Pin)
                    .active(open.pinned)
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.toggle_pin(cx)))
            })
            .child({
                let e = entity.clone();
                IconButton::new("notes-rename", &t, Icon::Edit)
                    .on_click(move |_, window, cx| e.update(cx, |v, cx| v.start_rename(window, cx)))
            })
            .child({
                let e = entity;
                IconButton::new("notes-delete", &t, Icon::Trash).on_click(move |_, _, cx| {
                    e.update(cx, |v, cx| {
                        v.confirm_delete = true;
                        cx.notify();
                    })
                })
            })
            .into_any_element()
    }

    fn note_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let entity = cx.entity();
        let mode = SegmentedControl::new("notes-mode", &t, ["Editar", "Ver"])
            .compact(true)
            .selected(usize::from(self.preview))
            .on_change({
                let e = entity;
                move |ix, _, cx| e.update(cx, |v, cx| v.set_preview(ix == 1, cx))
            });
        let status = SaveStatus::new("notes-save", &t, self.phase.clone())
            .saved_label("Guardada")
            .saving_label("Guardando…")
            .dirty_label("Sin guardar")
            .error_label("No se pudo guardar")
            .focusable(false);
        div()
            .flex()
            .items_center()
            .gap(px(tokens::space::S2))
            .child(mode)
            .child(div().flex_1())
            .child(status)
            .into_any_element()
    }

    fn note_content(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        if self.shortcuts {
            self.render_shortcuts(cx)
        } else if self.preview {
            let parsed = self.parsed.clone().unwrap_or_else(|| parse_markdown(""));
            ScrollArea::new("notes-preview", &t)
                .flex_1()
                .min_h_0()
                .child(render_md(&parsed, t, 9_100))
                .into_any_element()
        } else {
            div()
                .id("notes-editor")
                .key_context(editor::WRAPPER_CONTEXT)
                .on_action(cx.listener(|v, _: &editor::act::Bold, _, cx| v.bold(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Italic, _, cx| v.italic(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Strike, _, cx| v.strike(cx)))
                .on_action(cx.listener(|v, _: &editor::act::InlineCode, _, cx| v.code(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Link, _, cx| v.link(cx)))
                .on_action(cx.listener(|v, _: &editor::act::NoteLink, _, cx| v.note_link(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Heading1, _, cx| v.heading(1, cx)))
                .on_action(cx.listener(|v, _: &editor::act::Heading2, _, cx| v.heading(2, cx)))
                .on_action(cx.listener(|v, _: &editor::act::Heading3, _, cx| v.heading(3, cx)))
                .on_action(cx.listener(|v, _: &editor::act::OrderedList, _, cx| {
                    v.list(notes_core::ListKind::Ordered, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::BulletList, _, cx| {
                    v.list(notes_core::ListKind::Bullet, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::TaskList, _, cx| {
                    v.list(notes_core::ListKind::Task, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::Quote, _, cx| {
                    v.list(notes_core::ListKind::Quote, cx)
                }))
                .on_action(
                    cx.listener(|v, _: &editor::act::ToggleTask, _, cx| v.toggle_task_at_caret(cx)),
                )
                .on_action(cx.listener(|v, _: &editor::act::Table, window, cx| {
                    v.open_table_prompt(window, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::Paste, _, cx| v.paste(cx)))
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    ScrollArea::new("notes-editor-scroll", &t)
                        .flex_1()
                        .min_h_0()
                        .children(self.editor.clone()),
                )
                .into_any_element()
        }
    }

    fn note_link_pills(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.links.is_empty() {
            return None;
        }
        let t = self.theme;
        let entity = cx.entity();
        let pills = self.links.iter().enumerate().map(|(i, target)| {
            let e = entity.clone();
            let target = target.clone();
            Pill::new(format!("notes-link-{i}"), &t)
                .icon(Icon::Link)
                .label(target.clone())
                .on_click(move |_, window, cx| {
                    e.update(cx, |v, cx| v.follow_link(&target, window, cx))
                })
        });
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap(px(tokens::space::S1))
                .children(pills)
                .into_any_element(),
        )
    }

    fn note_send_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let entity = cx.entity();
        let chat = {
            let e = entity.clone();
            GhostButton::new("notes-send-chat", &t, "Enviar al chat")
                .icon(Icon::Send)
                .on_click(move |_, _, cx| e.update(cx, |v, cx| v.send_chat(cx)))
        };
        let terminal = {
            let e = entity.clone();
            GhostButton::new("notes-send-terminal", &t, "Enviar a la terminal")
                .icon(Icon::Terminal)
                .on_click(move |_, _, cx| e.update(cx, |v, cx| v.send_to_terminal(cx)))
        };
        let send = {
            let e = entity;
            GhostButton::new("notes-send", &t, "Enviar al agente")
                .icon(Icon::Send)
                .on_click(move |_, _, cx| e.update(cx, |v, cx| v.send_to_agent(cx)))
        };
        div()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap(px(tokens::space::S1))
            .child(chat)
            .child(terminal)
            .child(send)
            .into_any_element()
    }
}
