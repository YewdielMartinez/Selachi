//! The notes plugin's wiring in the shell: "Enviar al agente" (the note becomes an `@` mention in
//! the chat in front, as the file tree does), "Enviar al chat" / "a la terminal" / "Asignar a
//! agente" (the taskline bridge), the palette's quick capture (`note: texto`) and "Nota rápida…".
//! The panel itself lives in `ui_notes`.

use super::chat::Deliver;
use super::*;
use ui_notes::NotesEvent;

/// What a note task asked for: the line to mark once its chat thread exists.
#[derive(Clone, Debug)]
struct TaskLink {
    note: PathBuf,
    line: usize,
    title: String,
}

/// Correspondence between note tasks and the chat threads started from them. Kept in a gpui global
/// so the shell needs no extra field; `by_origin` holds the link while the draft has no thread yet.
#[derive(Default)]
struct TaskLinks {
    by_origin: HashMap<String, TaskLink>,
    by_thread: HashMap<ThreadId, TaskLink>,
    offered: HashSet<ThreadId>,
    next: u64,
}

impl gpui::Global for TaskLinks {}

fn task_links(cx: &mut App) -> &mut TaskLinks {
    if cx.try_global::<TaskLinks>().is_none() {
        cx.set_global(TaskLinks::default());
    }
    cx.global_mut::<TaskLinks>()
}

/// The marker text of a task: its first non-empty line, without the checklist bullet, shortened.
fn task_title(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim_start_matches(['-', '*', '>', '#', ' '])
        .trim();
    let line = line
        .strip_prefix("[ ]")
        .or_else(|| line.strip_prefix("[x]"))
        .or_else(|| line.strip_prefix("[X]"))
        .unwrap_or(line)
        .trim();
    let mut out: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        out.push('…');
    }
    if out.is_empty() {
        "Tarea".to_string()
    } else {
        out
    }
}

impl AppShell {
    /// Subscribes to the notes model: its bridge events reuse the shell's paths (the file tree's
    /// mention, the common "Enviar a…", a new chat for an assigned task and the task→thread link).
    pub(super) fn mount_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) else {
            return;
        };
        self._subs.push(
            cx.subscribe_in(
                &notes,
                window,
                |this, _, ev: &NotesEvent, window, cx| match ev {
                    NotesEvent::SendToAgent { path, root } => {
                        this.send_path_to_agent(path.clone(), root.clone(), window, cx);
                    }
                    NotesEvent::SendText { text, root } => {
                        let body = format!("{text}\n\n");
                        let root = root.clone().or_else(|| this.notes_root(cx));
                        this.deliver_text(Deliver::Chat, &body, root, window, cx);
                    }
                    NotesEvent::SendToTerminal { text } => {
                        this.deliver_text(Deliver::Terminal, text, None, window, cx);
                    }
                    NotesEvent::AssignTask {
                        note,
                        line,
                        text,
                        root,
                    } => this.assign_note_task(
                        note.clone(),
                        *line,
                        text.clone(),
                        root.clone(),
                        window,
                        cx,
                    ),
                    NotesEvent::OpenThread { thread } => {
                        this.open_chat_thread(ThreadId(*thread), window, cx)
                    }
                    NotesEvent::OpenInDronte { sql, connection } => {
                        this.dronte_open_sql(sql.clone(), connection.clone(), cx)
                    }
                    NotesEvent::OpenInQuetzal { path, scope } => {
                        this.open_note_in_quetzal(path.clone(), *scope, cx)
                    }
                    NotesEvent::Changed => {
                        if let Some(hub) = this.chat.read(cx).hub() {
                            hub.update(cx, |h, cx| h.notes_changed(cx));
                        }
                    }
                    NotesEvent::ShowShortcuts => {}
                },
            ),
        );
    }

    /// "Asignar a agente": a chat whose draft is the task. The task is marked with the thread
    /// (and a link to it) when the draft's first message creates the thread, not before.
    fn assign_note_task(
        &mut self,
        note: PathBuf,
        line: usize,
        text: String,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = root.or_else(|| self.notes_root(cx));
        let Some(hub) = self.chat.read(cx).hub() else {
            // Chat still loading: the plain draft works (it becomes a thread on send), but the note
            // cannot be linked to it from here.
            self.new_chat_tab_from_draft(
                ui_chat::DraftPrefill {
                    project,
                    agent: agents_driver::AgentKind::ClaudeCode,
                    model: None,
                    text,
                    attachments: Vec::new(),
                },
                window,
                cx,
            );
            return;
        };
        let origin = {
            let links = task_links(cx);
            links.next += 1;
            let origin = format!("note-task-{}", links.next);
            links.by_origin.insert(
                origin.clone(),
                TaskLink {
                    note,
                    line,
                    title: task_title(&text),
                },
            );
            origin
        };
        let mut start = hub.read(cx).effective_start();
        start.agent = agents_driver::AgentKind::ClaudeCode;
        start.model = None;
        start.effort = None;
        let handle = hub.update(cx, |h, cx| {
            h.new_tagged_thread_tab_with(project.clone(), start, origin, cx)
        });
        self.add_handle_tab(handle, window, cx);
        if let Some(tab) = self.active_chat_tab(cx) {
            let view = tab.read(cx).view().clone();
            view.update(cx, |v, cx| {
                v.prefill_draft(
                    ui_chat::DraftPrefill {
                        project,
                        agent: agents_driver::AgentKind::ClaudeCode,
                        model: None,
                        text,
                        attachments: Vec::new(),
                    },
                    window,
                    cx,
                )
            });
        }
    }

    /// [`ChatEvent::ThreadStarted`]: a task's draft sent its first message. Mark the note line with
    /// the thread (title + `selachi://thread/<id>` link) and remember it to offer `[x]` at the end.
    pub(super) fn link_task_thread(
        &mut self,
        thread: ThreadId,
        origin: &str,
        cx: &mut Context<Self>,
    ) {
        let link = {
            let links = task_links(cx);
            let link = links.by_origin.remove(origin);
            if let Some(l) = &link {
                links.by_thread.insert(thread, l.clone());
            }
            link
        };
        let Some(link) = link else {
            return;
        };
        let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) else {
            return;
        };
        match notes.update(cx, |m, cx| {
            m.assign_task(&link.note, link.line, &link.title, thread.0, cx)
        }) {
            Ok(true) => self.show_hint(
                Hint::text(format!("Tarea vinculada al hilo: «{}»", link.title)),
                cx,
            ),
            Ok(false) => {}
            Err(e) => self.show_hint(
                Hint::text(format!("No se pudo marcar la tarea en la nota: {e}")),
                cx,
            ),
        }
    }

    /// The assigned thread finished: offer (never do it automatically) to check the task.
    pub(super) fn offer_complete_task(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        let link = {
            let links = task_links(cx);
            if links.offered.contains(&thread) {
                return;
            }
            let Some(link) = links.by_thread.get(&thread).cloned() else {
                return;
            };
            links.offered.insert(thread);
            link
        };
        let text = format!("La tarea «{}» terminó. ¿Marcarla como hecha?", link.title);
        self.show_hint(
            Hint::text(text).with_action(
                "Marcar hecha",
                crate::hint::HintAction::CompleteTask {
                    note: link.note,
                    line: link.line,
                },
            ),
            cx,
        );
    }

    /// The hint's "Marcar hecha": checks the task in its note.
    pub(super) fn complete_note_task(
        &mut self,
        note: PathBuf,
        line: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) else {
            return;
        };
        match notes.update(cx, |m, cx| m.complete_task(&note, line, cx)) {
            Ok(true) => self.show_hint(Hint::text("Tarea marcada como hecha"), cx),
            Ok(false) => self.show_hint(Hint::text("La tarea ya estaba hecha"), cx),
            Err(e) => self.show_hint(Hint::text(format!("No se pudo marcar la tarea: {e}")), cx),
        }
    }

    /// The project (or folder) of the tab in front: where quick notes go.
    fn notes_root(&self, cx: &App) -> Option<PathBuf> {
        self.active_info(cx).and_then(|i| i.project_root.or(i.cwd))
    }

    /// Palette: "Nota rápida…" creates a dated note in the project (open it from the notes panel).
    pub(super) fn quick_note(&mut self, cx: &mut Context<Self>) {
        let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) else {
            return;
        };
        let root = self.notes_root(cx);
        notes.update(cx, |m, cx| m.set_project_root(root, cx));
        let made = notes.update(cx, |m, cx| m.quick_note(cx));
        match made {
            Ok(_) => {
                self.show_hint(Hint::text("Nota creada: ábrela en el panel Notas"), cx);
            }
            Err(e) => self.show_hint(Hint::text(format!("No se pudo crear la nota: {e}")), cx),
        }
    }

    /// Palette: `note: texto` saves `text` as a dated note (project, or "Bandeja" without one).
    pub(super) fn capture_note(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) else {
            return;
        };
        let root = self.notes_root(cx);
        notes.update(cx, |m, cx| m.set_project_root(root, cx));
        match notes.update(cx, |m, cx| m.capture(text, cx)) {
            Ok((_path, ui_notes::NoteScope::Project)) => {
                self.show_hint(Hint::text("Nota guardada en las notas del proyecto"), cx)
            }
            Ok((_path, ui_notes::NoteScope::Global)) => {
                self.show_hint(Hint::text("Nota guardada en Bandeja (global)"), cx)
            }
            Err(e) => self.show_hint(Hint::text(format!("No se pudo guardar la nota: {e}")), cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::task_title;

    #[test]
    fn a_task_title_is_its_first_line_without_the_bullet() {
        assert_eq!(task_title("- [ ] arreglar el parser"), "arreglar el parser");
        assert_eq!(task_title("* [x] ya hecha\n- otra"), "ya hecha");
        assert_eq!(task_title("   "), "Tarea");
        let long = "x".repeat(80);
        let short = task_title(&long);
        assert_eq!(short.chars().count(), 61, "60 chars plus the ellipsis");
        assert!(short.ends_with('…'));
    }
}
