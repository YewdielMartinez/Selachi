//! The list of notes and the open-tasks section.
//!
//! Moved out of `view.rs`.

use super::*;

impl NotesPanel {
    pub(super) fn render_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let rows = self.visible(cx);
        let total = self.model.read(cx).entries().len();
        if total == 0 {
            return EmptyState::new(&t, "Sin notas")
                .icon(Icon::Note)
                .body("Crea una con + o escribe «note: texto» en la paleta de comandos.")
                .into_any_element();
        }
        if rows.is_empty() {
            return EmptyState::new(&t, "Ninguna nota coincide")
                .body("Prueba con otras palabras o cambia el filtro.")
                .into_any_element();
        }
        let entity = cx.entity();
        let entries: Vec<Entry> = {
            let m = self.model.read(cx);
            rows.iter().map(|&i| m.entries()[i].clone()).collect()
        };
        let model = self.model.clone();
        let keyed: Vec<(String, gpui::AnyElement)> = entries
            .into_iter()
            .enumerate()
            .map(|(n, e)| {
                let path = e.note.path.clone();
                let scope = e.scope;
                let pinned = e.note.pinned;
                let key = path.to_string_lossy().into_owned();
                let meta = match scope {
                    NoteScope::Project => "Proyecto",
                    NoteScope::Global => "Global",
                };
                let open_entity = entity.clone();
                let open_path = path.clone();
                let row = ListRow::new(("notes-row", n), &t)
                    .icon(if pinned { Icon::Pin } else { Icon::Note })
                    .title(display_title(&e.note.title))
                    .subtitle(snippet(&e.note.body))
                    .meta(meta)
                    .on_click(move |_: &ClickEvent, window, cx| {
                        open_entity.update(cx, |v, cx| {
                            v.open_note(open_path.clone(), scope, window, cx)
                        });
                    });
                let menu = self.menus.get(key.clone());
                let items = {
                    let (e_open, p_open) = (entity.clone(), path.clone());
                    let (m_pin, p_pin) = (model.clone(), path.clone());
                    let (e_ren, p_ren) = (entity.clone(), path.clone());
                    let (m_quetzal, p_quetzal) = (model.clone(), path.clone());
                    let (e_del, p_del) = (entity.clone(), path);
                    vec![
                        MenuItem::action("open", "Abrir")
                            .icon(Icon::FolderOpen)
                            .on_select(move |window, cx| {
                                e_open.update(cx, |v, cx| {
                                    v.open_note(p_open.clone(), scope, window, cx);
                                });
                            }),
                        MenuItem::action("pin", if pinned { "Desfijar" } else { "Fijar" })
                            .icon(Icon::Pin)
                            .on_select(move |_, cx| {
                                // A failed write leaves the list as it was; the next reload shows the truth.
                                let _ = m_pin.update(cx, |m, cx| m.set_pinned(&p_pin, !pinned, cx));
                            }),
                        MenuItem::action("rename", "Renombrar")
                            .icon(Icon::Edit)
                            .on_select(move |window, cx| {
                                e_ren.update(cx, |v, cx| {
                                    v.open_note(p_ren.clone(), scope, window, cx);
                                    v.start_rename(window, cx);
                                });
                            }),
                        MenuItem::action("quetzal", "Abrir en Quetzal")
                            .icon(Icon::Link)
                            .on_select(move |_, cx| {
                                m_quetzal.update(cx, |m, cx| {
                                    m.open_in_quetzal(p_quetzal.clone(), scope, cx)
                                });
                            }),
                        MenuItem::separator(),
                        MenuItem::action("delete", "Eliminar")
                            .icon(Icon::Trash)
                            .danger(true)
                            .on_select(move |window, cx| {
                                // The same confirmation as the editor's trash button.
                                e_del.update(cx, |v, cx| {
                                    v.open_note(p_del.clone(), scope, window, cx);
                                    v.confirm_delete = true;
                                    cx.notify();
                                });
                            }),
                    ]
                };
                let el = menu.wrap(format!("ctx-notes-row-{n}"), &t, items, row);
                (key, el)
            })
            .collect();
        ScrollArea::new("notes-list", &t)
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(ReflowList::new("notes-list-rows").w_full().items(keyed))
            .into_any_element()
    }

    pub(super) fn render_tasks(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let rows = self.project_tasks(cx);
        if rows.is_empty() {
            return None;
        }
        let t = self.theme;
        let entity = cx.entity();
        let mut col = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S1))
            .child(SectionLabel::new(&t, "Tareas"));
        for (ix, (entry, task)) in rows.into_iter().enumerate() {
            let path = entry.note.path.clone();
            let note_title = entry.note.title.clone();
            let line = task.line;
            let text = task.text.clone();
            let assigned = task.assigned.clone();
            let assigned_thread = task.assigned_thread;
            let check = {
                let e = entity.clone();
                let path = path.clone();
                Checkbox::new(format!("notes-task-{ix}"), &t)
                    .checked(false)
                    .label(text.clone())
                    .on_change(move |_done, _, cx| {
                        e.update(cx, |v, cx| v.toggle_task(&path, line, cx));
                    })
            };
            let assign = match assigned_thread {
                Some(id) => {
                    let e = entity.clone();
                    GhostButton::new(format!("notes-task-open-{ix}"), &t, "Abrir hilo").on_click(
                        move |_, _, cx| {
                            e.update(cx, |v, cx| {
                                v.model.update(cx, |m, cx| m.open_thread(id, cx))
                            })
                        },
                    )
                }
                None => {
                    let e = entity.clone();
                    let path = path.clone();
                    let text = text.clone();
                    GhostButton::new(format!("notes-task-assign-{ix}"), &t, "Asignar").on_click(
                        move |_, _, cx| {
                            e.update(cx, |v, cx| {
                                v.assign_task(path.clone(), line, text.clone(), cx)
                            });
                        },
                    )
                }
            };
            let mut meta = div()
                .flex()
                .items_center()
                .gap(px(tokens::space::S1))
                .pl(px(24.0))
                .child(Pill::compact(format!("notes-task-note-{ix}"), &t).label(note_title));
            if let Some(thread) = assigned {
                let label = format!("agente: {thread}");
                let pill = Pill::compact(format!("notes-task-agent-{ix}"), &t).label(label);
                meta = meta.child(match task.assigned_thread {
                    Some(id) => {
                        let e = entity.clone();
                        pill.on_click(move |_, _, cx| {
                            e.update(cx, |v, cx| {
                                v.model.update(cx, |m, cx| m.open_thread(id, cx))
                            })
                        })
                    }
                    None => pill,
                });
            }
            col = col.child({
                let mut item = div()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::space::S1))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(tokens::space::S1))
                            .child(div().flex_1().min_w_0().child(check))
                            .child(assign),
                    )
                    .child(meta);
                if let Some(query) = task.query.clone() {
                    let dronte = cx
                        .try_global::<ui_chat::DrontePresence>()
                        .is_some_and(|p| p.present());
                    let (sql, connection) = (query.sql.clone(), query.connection.clone());
                    let open = {
                        let e = entity.clone();
                        let (sql, connection) = (sql.clone(), connection.clone());
                        ui_kit::Button::ghost(
                            format!("notes-task-dronte-{ix}"),
                            &t,
                            "Abrir en Dronte",
                        )
                        .size(ui_kit::ButtonSize::Sm)
                        .disabled(!dronte)
                        .tooltip(if dronte {
                            "Abrir este SQL en Dronte (sin ejecutarlo)"
                        } else {
                            "Abre Dronte para usar esto"
                        })
                        .on_click(move |_, _, cx| {
                            let (sql, connection) = (sql.clone(), connection.clone());
                            e.update(cx, |v, cx| {
                                v.model.update(cx, |m, cx| {
                                    m.open_in_dronte(sql.clone(), connection.clone(), cx)
                                })
                            });
                        })
                    };
                    let mut head = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(tokens::space::S1))
                        .child(ui_kit::icon(Icon::Grid, 12.0, t.colors.muted))
                        .child(
                            div()
                                .text_size(px(t.typography.ui_size_xs))
                                .text_color(t.colors.muted)
                                .child("SQL adjunto"),
                        );
                    if let Some(alias) = connection
                        .as_deref()
                        .map(str::trim)
                        .filter(|a| !a.is_empty())
                    {
                        head = head.child(
                            Pill::compact(format!("notes-task-conn-{ix}"), &t)
                                .label(format!("Conexión: {alias}")),
                        );
                    }
                    let query_block = div()
                        .debug_selector(|| "notes-task-query".to_string())
                        .ml(px(24.0))
                        .p(px(8.0))
                        .rounded(px(Radius::SM))
                        .bg(t.colors.surface_1)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(tokens::space::S2))
                                .child(head.flex_1().min_w_0())
                                .child(open),
                        )
                        .child(
                            div()
                                .id(("notes-task-sql", ix))
                                .w_full()
                                .min_w_0()
                                .overflow_x_scroll()
                                .font_family(t.typography.mono_family)
                                .text_size(px(t.typography.ui_size_xs))
                                .text_color(t.colors.text)
                                .child(SharedString::from(sql)),
                        );
                    item = item.child(query_block);
                }
                item
            });
        }
        Some(col.into_any_element())
    }
}
