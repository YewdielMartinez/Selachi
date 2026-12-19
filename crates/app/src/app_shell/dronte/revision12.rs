//! Revision 1.2 actions of the shell towards Dronte: `open_in_dronte` (SQL from any source),
//! `check_entity` (report card in the chat), `@diagrama:tabla` (SVG card), and creating tasks in
//! Selachi's task panel with an attached query (from a SQL code block or a Dronte attachment).

use super::*;

impl AppShell {
    pub(in crate::app_shell) fn dronte_open_sql(
        &mut self,
        sql: String,
        connection: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.dronte.service() else {
            self.show_hint(
                Hint::text(dronte::link_error_message(
                    &dronte_link::LinkError::DronteAbsent,
                )),
                cx,
            );
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.open_in_dronte(&sql, connection) })
                .await;
            let _ = this.update(cx, |shell, cx| match result {
                Ok(()) => shell.show_hint(Hint::text("SQL abierto en Dronte (sin ejecutar)"), cx),
                Err(error) => shell.show_hint(Hint::text(dronte::link_error_message(&error)), cx),
            });
        })
        .detach();
    }

    /// «Comprobar contra la base (Dronte)»: sends `check_entity` off the UI thread, with the
    /// connection linked to `root`'s project, and shows the report as a card in the active chat.
    pub(in crate::app_shell) fn dronte_check_entity(
        &mut self,
        code: String,
        language: String,
        root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.dronte.service() else {
            self.show_hint(
                Hint::text(dronte::link_error_message(
                    &dronte_link::LinkError::DronteAbsent,
                )),
                cx,
            );
            return;
        };
        let Some(tab) = self.active_chat_tab(cx) else {
            return;
        };
        let view = tab.read(cx).view().clone();
        let root = root.or_else(|| {
            self.dronte_open_chats(cx)
                .into_iter()
                .find(|chat| chat.focused)
                .and_then(|chat| chat.project)
        });
        let connection = root
            .as_deref()
            .and_then(|path| self.dronte.link_for(path))
            .and_then(|link| link.connection_label.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.check_entity(&code, &language, None, connection) })
                .await;
            let _ = this.update(cx, |shell, cx| match result {
                Ok(report) => {
                    let report = ui_chat::DronteReport {
                        table: report.table,
                        issues: report
                            .issues
                            .into_iter()
                            .map(|i| ui_chat::DronteIssue {
                                field: i.field,
                                kind: i.kind,
                                detail: i.detail,
                            })
                            .collect(),
                    };
                    view.update(cx, |view, cx| view.set_dronte_report(report, cx));
                    if let Some(chat) = shell
                        .dronte_open_chats(cx)
                        .into_iter()
                        .find(|c| c.tab.read(cx).view() == &view)
                    {
                        shell.dronte_pulse_tab(chat.tab_id, cx);
                    }
                }
                Err(error) => shell.show_hint(Hint::text(dronte::link_error_message(&error)), cx),
            });
        })
        .detach();
    }

    /// `@diagrama:tabla`: asks Dronte for the mention card, writes its SVG to
    /// `<data>/dronte/diagrams/` and shows it as a card in the active chat (or a hint when Dronte
    /// has no diagram for it).
    pub(in crate::app_shell) fn dronte_show_diagram(
        &mut self,
        table: String,
        _root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.dronte.service() else {
            self.show_hint(
                Hint::text(dronte::link_error_message(
                    &dronte_link::LinkError::DronteAbsent,
                )),
                cx,
            );
            return;
        };
        let Some(tab) = self.active_chat_tab(cx) else {
            return;
        };
        let view = tab.read(cx).view().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fetch_diagram(&service, &table) })
                .await;
            let _ = this.update(cx, |shell, cx| match result {
                Ok(Some(diagram)) => {
                    view.update(cx, |view, cx| view.set_dronte_diagram(diagram, cx));
                }
                Ok(None) => {
                    shell.show_hint(Hint::text("Dronte no tiene diagrama para esa tabla"), cx)
                }
                Err(error) => shell.show_hint(Hint::text(dronte::link_error_message(&error)), cx),
            });
        })
        .detach();
    }

    /// Creates a task in Selachi's task panel (the «Tareas» section of Notas, in the project note
    /// `Tareas`) with the SQL and the Dronte connection alias (only its name) attached.
    pub(in crate::app_shell) fn create_task_with_query(
        &mut self,
        sql: &str,
        connection: Option<&str>,
        title: &str,
        root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if sql.trim().is_empty() {
            return;
        }
        let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) else {
            self.show_hint(Hint::text("El panel Notas está desactivado"), cx);
            return;
        };
        notes.update(cx, |m, cx| m.set_project_root(root.clone(), cx));
        let scope = if root.is_some() {
            ui_notes::NoteScope::Project
        } else {
            ui_notes::NoteScope::Global
        };
        let title = if title.trim().is_empty() {
            task_title_from_sql(sql)
        } else {
            title.trim().to_string()
        };
        match notes.update(cx, |m, cx| {
            m.add_query_task(scope, "Tareas", &title, sql, connection, cx)
        }) {
            Ok(_) => self.show_hint(
                Hint::text(format!("Tarea creada en Notas › Tareas: «{title}»")),
                cx,
            ),
            Err(e) => self.show_hint(Hint::text(format!("No se pudo crear la tarea: {e}")), cx),
        }
    }

    /// «Crear tarea con esta query» on a Dronte result attachment of the composer: reads its SQL
    /// block and connection line off the UI thread and creates the task.
    pub(in crate::app_shell) fn create_task_from_attachment(
        &mut self,
        path: PathBuf,
        root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let linked = root
            .as_deref()
            .and_then(|p| self.dronte.link_for(p))
            .and_then(|l| l.connection_label.clone());
        cx.spawn(async move |this, cx| {
            let parsed = cx
                .background_executor()
                .spawn(async move { dronte::parse_attachment_query(&path) })
                .await;
            let _ = this.update(cx, |shell, cx| match parsed {
                Some((sql, alias)) => {
                    let connection = alias.or(linked);
                    shell.create_task_with_query(&sql, connection.as_deref(), "", root, cx);
                }
                None => shell.show_hint(
                    Hint::text("El adjunto de Dronte no tiene una consulta SQL"),
                    cx,
                ),
            });
        })
        .detach();
    }
}

fn fetch_diagram(
    service: &dronte_link::LinkService,
    table: &str,
) -> Result<Option<ui_chat::DronteDiagram>, dronte_link::LinkError> {
    let cards = service.mention_cards(dronte_link::Mention::Diagram {
        table: table.to_string(),
        hops: 1,
    })?;
    let Some(card) = cards
        .into_iter()
        .find(|c| c.svg.as_deref().is_some_and(|s| !s.trim().is_empty()))
    else {
        return Ok(None);
    };
    let svg = card.svg.as_deref().unwrap_or_default();
    let path = dronte::write_diagram_file(svg)?;
    Ok(Some(ui_chat::DronteDiagram {
        table: table.to_string(),
        title: Some(card.title),
        subtitle: card.subtitle,
        svg_path: path,
    }))
}

/// Short task title derived from the SQL: its first non-empty line, cut to 48 characters.
fn task_title_from_sql(sql: &str) -> String {
    let first = sql
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Consulta SQL");
    let mut out: String = first.chars().take(48).collect();
    if first.chars().count() > 48 {
        out.push('…');
    }
    format!("Revisar SQL: {out}")
}
