//! The shell's side of the ecosystem link ([`crate::eco`]): what an incoming request does, and the
//! "Guardar en Quetzal" / "Abrir en Quetzal" actions.

use std::path::{Path, PathBuf};

use chat_core::ThreadId;
use eco_link::{App as LinkApp, Reply};
use store::StateDb;
use ui_notes::NoteScope;

use super::*;
use super::eco_dialogs::PickThen;
use crate::chat_host::ChatIntent;
use crate::eco::{self, LinkAction, Saved};
use crate::eco_task::{self, Wanted};

/// Name of the project at `root`: the one Selachi's database has (Quetzal shows that one), else
/// the folder name.
pub(super) fn project_label(db: Option<&StateDb>, root: &Path) -> Option<String> {
    db.and_then(|db| db.projects().ok())
        .and_then(|list| {
            list.into_iter()
                .find(|p| crate::paths::same_path(Path::new(&p.path), root))
                .map(|p| p.name)
        })
        .or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
}

impl AppShell {
    /// Does what `action` asks. Never sends a message.
    pub(crate) fn on_link_action(
        &mut self,
        action: LinkAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        window.activate_window();
        match action {
            LinkAction::OpenProject(path) => return self.link_open_project(path, window, cx),
            LinkAction::OpenProjectId(id) => return self.link_open_project_id(&id, window, cx),
            _ => {}
        }
        // The rest needs the chat hub: queued until `chat.db` is open.
        if self.chat.read(cx).hub().is_none() {
            let queued = self
                .chat
                .update(cx, |c, cx| c.queue(ChatIntent::Link(action), cx));
            return if queued {
                Reply::ok("en espera del chat")
            } else {
                Reply::error("el chat no está disponible")
            };
        }
        match action {
            LinkAction::Compose { text, attachments } => {
                let root = self.new_chat_project(cx);
                let Some(composer) = self.chat_composer(root, window, cx) else {
                    return Reply::error("no se pudo abrir el chat");
                };
                let failed =
                    composer.update(cx, |c, cx| c.receive_external(&text, attachments, cx));
                composer.read(cx).focus(window, cx);
                if failed > 0 {
                    self.show_hint(
                        Hint::text(format!("No se pudieron adjuntar {failed} archivos")),
                        cx,
                    );
                    return Reply::error(format!("{failed} adjuntos no se pudieron guardar"));
                }
                self.show_hint(Hint::text("Añadido al mensaje: revísalo antes de enviar"), cx);
                Reply::ok("en el compositor, sin enviar")
            }
            LinkAction::OpenChat(id) => {
                let id = ThreadId(id);
                let exists = self.chat.read(cx).hub().is_some_and(|hub| {
                    let hub = hub.read(cx);
                    hub.thread(id).is_some()
                        || matches!(hub.store().get_thread(id), Ok(Some(_)))
                });
                if !exists {
                    self.show_hint(Hint::text("Ese chat ya no existe"), cx);
                    return Reply::error("el chat no existe");
                }
                self.open_chat_thread(id, window, cx);
                Reply::ok("chat abierto")
            }
            LinkAction::StartTask {
                project,
                text,
                task_uri,
            } => {
                let text = eco_task::task_text(&text, task_uri.as_deref());
                self.link_start_task(project.as_deref(), text, window, cx)
            }
            // Handled above: they need no hub.
            LinkAction::OpenProject(path) => self.link_open_project(path, window, cx),
            LinkAction::OpenProjectId(id) => self.link_open_project_id(&id, window, cx),
        }
    }

    /// `selachi://project/<path>`: only projects Selachi already knows.
    fn link_open_project(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        use crate::paths::same_path as same_folder;
        let open_tab = self.tabs.iter().find_map(|t| {
            let info = t.handle.info(cx);
            info.project_root
                .or(info.cwd)
                .is_some_and(|r| same_folder(&r, &path))
                .then(|| t.handle.id())
        });
        let known = open_tab.is_some()
            || self
                .spaces
                .known
                .iter()
                .any(|k| same_folder(&k.path, &path))
            || self
                .session
                .read(cx)
                .db()
                .and_then(|db| db.projects().ok())
                .is_some_and(|list| {
                    list.iter()
                        .any(|p| same_folder(Path::new(&p.path), &path))
                });
        if !known || !path.is_dir() {
            self.show_hint(
                Hint::text(format!(
                    "Selachi no conoce el proyecto {}. Añádelo desde la barra lateral.",
                    path.display()
                )),
                cx,
            );
            return Reply::error("proyecto desconocido");
        }
        self.show_project(path, window, cx);
        Reply::ok("proyecto abierto")
    }

    /// Selects the project at `path` and brings its tab forward, or opens one.
    pub(super) fn show_project(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open_tab = self.tabs.iter().find_map(|t| {
            let info = t.handle.info(cx);
            info.project_root
                .or(info.cwd)
                .is_some_and(|r| crate::paths::same_path(&r, &path))
                .then(|| t.handle.id())
        });
        self.set_selected(Some(path.clone()), cx);
        match open_tab {
            Some(id) => self.select_tab(id, window, cx),
            None => self.open_in_folder(path, window, cx),
        }
    }

    /// `selachi://project/<id>`: the known folder with that id; with several, the user picks.
    fn link_open_project_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let mut folders = eco_task::folders_with_id(&self.known_project_folders(cx), id);
        match folders.len() {
            0 => self.refuse("Selachi no conoce ningún proyecto con ese id", cx),
            1 => {
                self.show_project(folders.remove(0), window, cx);
                Reply::ok("proyecto abierto")
            }
            _ => self.pick_reply(folders, PickThen::Open, cx),
        }
    }

    fn pick_reply(
        &mut self,
        folders: Vec<PathBuf>,
        then: PickThen,
        cx: &mut Context<Self>,
    ) -> Reply {
        if self.open_folder_pick(folders, then, cx) {
            Reply::ok("hay varias carpetas con ese id: elige en Selachi")
        } else {
            self.refuse("Cierra el diálogo abierto en Selachi y vuelve a intentarlo", cx)
        }
    }

    /// Tells the user and the sender why a request was not done.
    fn refuse(&mut self, why: &'static str, cx: &mut Context<Self>) -> Reply {
        self.show_hint(Hint::text(why), cx);
        Reply::error(why)
    }

    /// Quetzal's "Enviar a Selachi": the text goes to a composer of that project. Never sent.
    fn link_start_task(
        &mut self,
        project: Option<&str>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let wanted = match eco_task::wanted_project(project) {
            Ok(wanted) => wanted,
            Err(e) => return Reply::error(e),
        };
        let root = match wanted {
            None => self.new_chat_project(cx),
            Some(Wanted::Id(id)) => {
                let mut folders = eco_task::folders_with_id(&self.known_project_folders(cx), &id);
                match folders.len() {
                    0 => return self.refuse("Selachi no conoce ningún proyecto con ese id", cx),
                    1 => Some(folders.remove(0)),
                    _ => return self.pick_reply(folders, PickThen::StartTask(text), cx),
                }
            }
            Some(Wanted::Path(path)) => {
                let known = self
                    .known_project_folders(cx)
                    .into_iter()
                    .find(|k| crate::paths::same_path(k, &path));
                if known.is_none() {
                    return self.refuse("Selachi no conoce ese proyecto", cx);
                }
                known
            }
        };
        self.fill_task(root, &text, window, cx)
    }

    /// Appends `text` to the composer of a chat of `root` (the one in front if it is from there),
    /// opening one when there is none.
    pub(super) fn fill_task(
        &mut self,
        root: Option<PathBuf>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let composer = match root {
            Some(root) => {
                self.set_selected(Some(root.clone()), cx);
                self.project_composer(root, window, cx)
            }
            None => self.chat_composer(None, window, cx),
        };
        let Some(composer) = composer else {
            return Reply::error("no se pudo abrir el chat");
        };
        let failed = composer.update(cx, |c, cx| c.receive_external(text, Vec::new(), cx));
        composer.read(cx).focus(window, cx);
        if failed > 0 {
            return self.refuse("No se pudo guardar el texto de la tarea", cx);
        }
        self.show_hint(Hint::text("Tarea en el mensaje: revísala antes de enviar"), cx);
        Reply::ok("en el compositor, sin enviar")
    }

    fn project_composer(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ui_chat::Composer>> {
        let of_root = |info: TabInfo| {
            info.project_root
                .or(info.cwd)
                .is_some_and(|r| crate::paths::same_path(&r, &root))
        };
        let active = self.active_id();
        let mut tabs: Vec<_> = self.tabs.iter().collect();
        tabs.sort_by_key(|t| Some(t.handle.id()) != active);
        let found = tabs.into_iter().find_map(|t| {
            let chat = t.handle.downcast::<ChatTab>()?;
            of_root(t.handle.info(cx)).then(|| (chat, Some(t.handle.id())))
        });
        let docked = || {
            let slot = &self.dock.as_ref()?.slot;
            let chat = slot.handle.downcast::<ChatTab>()?;
            of_root(slot.handle.info(cx)).then_some((chat, None))
        };
        let (chat, id) = match found.or_else(docked) {
            Some(found) => found,
            None => {
                self.run_chat_intent(ChatIntent::NewThread(Some(root)), window, cx);
                (self.active_chat_tab(cx)?, None)
            }
        };
        if let Some(id) = id {
            self.select_tab(id, window, cx);
        }
        let view = chat.read(cx).view().clone();
        Some(view.read(cx).composer().clone())
    }

    /// "Guardar en Quetzal": `message` is one message of `thread`, `None` the whole conversation.
    pub(super) fn save_to_quetzal(
        &mut self,
        thread: ThreadId,
        message: Option<String>,
        memory: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(hub) = self.chat.read(cx).hub() else {
            return;
        };
        let store = hub.read(cx).store().clone();
        let db = self.session.read(cx).db().cloned();
        let global = ui_notes::global_notes_dir();
        let task = cx.background_spawn(async move {
            let record = store
                .get_thread(thread)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "el chat ya no existe".to_string())?;
            let (title, markdown) = match message {
                Some(text) => {
                    let text = term_core::redact(&text).0;
                    (eco::message_title(&text), text)
                }
                None => {
                    let rt = store.open(thread).map_err(|e| e.to_string())?;
                    (record.display_title().to_string(), rt.export_markdown())
                }
            };
            let root = record.project_root.as_path();
            let project = project_label(db.as_ref(), root);
            let build = if memory {
                eco::memory_note
            } else {
                eco::chat_note
            };
            let note = build(thread.0, &title, &markdown, project.as_deref());
            let fallback = if root.is_dir() {
                notes_core::project_notes_dir(root)
            } else {
                global
            };
            eco::deliver(&note, &LinkApp::Quetzal.pipe_name(), &fallback)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |shell, cx| {
                let text = match result {
                    Ok(Saved::Quetzal) => "Guardado en Quetzal".to_string(),
                    Ok(Saved::Local(path)) => {
                        if let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) {
                            notes.update(cx, |m, cx| m.reload(cx));
                        }
                        format!(
                            "Quetzal no está abierto: guardado en {}",
                            path.display()
                        )
                    }
                    Err(e) => format!("No se pudo guardar la nota: {e}"),
                };
                if let Some(hub) = shell.chat.read(cx).hub() {
                    hub.update(cx, |h, cx| h.notes_changed(cx));
                }
                shell.show_hint(Hint::text(text), cx);
            })
            .ok();
        })
        .detach();
    }

    /// "Abrir en Quetzal" on a note of the panel: only folders Quetzal mounts (the global notes
    /// and the projects of Selachi's database).
    pub(super) fn open_note_in_quetzal(
        &mut self,
        path: PathBuf,
        scope: NoteScope,
        cx: &mut Context<Self>,
    ) {
        let db = self.session.read(cx).db().cloned();
        let task = cx.background_spawn(async move {
            // `<root>/.selachi/notes/<file>`.
            let root = (scope != NoteScope::Global)
                .then(|| path.ancestors().nth(3))
                .flatten();
            let mounted = scope == NoteScope::Global
                || db.as_ref().and_then(|db| db.projects().ok()).is_some_and(|list| {
                    root.is_some_and(|root| {
                        list.iter()
                            .any(|p| crate::paths::same_path(Path::new(&p.path), root))
                    })
                });
            if !mounted {
                return Err("Quetzal solo ve las notas de proyectos añadidos a Selachi".to_string());
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| "la nota no tiene nombre".to_string())?;
            let project = root.and_then(|root| project_label(db.as_ref(), root));
            let uri = eco::note_link(&name, project.as_deref());
            let opened = eco::open_in_quetzal(&LinkApp::Quetzal.pipe_name(), &uri)?;
            Ok((opened, uri))
        });
        cx.spawn(async move |this, cx| match task.await {
            Ok((eco::Opened::Delivered, _)) => {}
            // Its URI scheme starts it with the link.
            Ok((eco::Opened::NotRunning, uri)) => {
                this.update(cx, |_, cx| cx.open_url(&uri)).ok();
            }
            Err(e) => {
                this.update(cx, |shell, cx| shell.show_hint(Hint::text(e), cx))
                    .ok();
            }
        })
        .detach();
    }
}
