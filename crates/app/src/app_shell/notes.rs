//! The notes plugin's wiring in the shell: "Enviar al agente" (the note becomes an `@` mention in
//! the chat in front, as the file tree does), the palette's quick capture (`note: texto`) and
//! "Nota rápida…". The panel itself lives in `ui_notes`.

use super::*;
use ui_notes::NotesEvent;

impl AppShell {
    /// Subscribes to the notes model: its "send to agent" requests go through the same path as
    /// the file tree's.
    pub(super) fn mount_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(notes) = cx.try_global::<Services>().map(|s| s.notes.clone()) else {
            return;
        };
        self._subs.push(
            cx.subscribe_in(&notes, window, |this, _, ev: &NotesEvent, window, cx| {
                if let NotesEvent::SendToAgent { path, root } = ev {
                    this.send_path_to_agent(path.clone(), root.clone(), window, cx);
                }
            }),
        );
    }

    /// The project (or folder) of the tab in front: where quick notes go.
    fn notes_root(&self, cx: &App) -> Option<PathBuf> {
        self.active_info(cx).and_then(|i| i.project_root.or(i.cwd))
    }

    /// Palette: "Nota rápida…" creates a dated note in the project (open it from the notes panel).
    pub(super) fn quick_note(&mut self, cx: &mut Context<Self>) {
        let Some(notes) = cx.try_global::<Services>().map(|s| s.notes.clone()) else {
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
        let Some(notes) = cx.try_global::<Services>().map(|s| s.notes.clone()) else {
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
