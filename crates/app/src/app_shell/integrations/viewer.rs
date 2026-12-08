//! The file tree / viewer wiring: viewer events, `.gitignore`, opening files and the drop zone.
//! Moved out of `integrations.rs`.

use super::*;
use crate::app_shell::chat::Deliver;
use crate::viewer_host;
use ui_viewer::ViewerConfig;

impl AppShell {
    pub(super) fn on_viewer_event(
        &mut self,
        event: ViewerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ViewerEvent::OpenFile { path } => {
                self.open_viewer_as(path, None, false, None, true, window, cx)
            }
            ViewerEvent::OpenFileAt { path, line } => {
                self.open_viewer_as(path, Some(line as usize), false, None, false, window, cx)
            }
            ViewerEvent::OpenDiff { path, base } => {
                self.open_viewer(path, None, true, base, window, cx)
            }
            ViewerEvent::OpenInEditor { path, line } => {
                let editor = self.config.git.external_editor.clone();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { viewer_host::spawn_editor(&path, line, &editor) })
                        .await;
                    if let Err(e) = res {
                        this.update(cx, |shell, cx| shell.show_hint(Hint::text(e), cx))
                            .ok();
                    }
                })
                .detach();
            }
            // The viewer's light editor saved the file (it already re-read it): the tree and the
            // git marks catch up now instead of waiting for the watcher.
            ViewerEvent::Saved { .. } => self.after_git_operation(cx),
            // The banner of a file without highlighting: Ajustes > Plugins with that grammar open.
            ViewerEvent::InstallGrammar { id } => {
                self.open_settings(window, cx);
                if let Some(settings) = self.settings_view() {
                    settings.update(cx, |s, cx| {
                        s.handle(&ui_settings::SettingsEvent::InstallGrammar { id }, cx)
                    });
                }
            }
            ViewerEvent::Hint { message } => self.show_hint(Hint::text(message), cx),
            ViewerEvent::SendToAgent { path, root } => {
                self.send_path_to_agent(path, root, window, cx)
            }
            // "Enviar al agente" on a selection: a `@ruta:a-b` mention followed by the text, as a
            // draft in the chat in front (nothing is sent).
            ViewerEvent::SendSelection {
                path,
                lines,
                text,
                root,
            } => {
                let rel = root
                    .as_deref()
                    .and_then(|r| ui_viewer::relative_path(r, &path))
                    .unwrap_or_else(|| path.display().to_string());
                let (first, last) = lines;
                let mention = if first == last {
                    format!("@{rel}:{first}")
                } else {
                    format!("@{rel}:{first}-{last}")
                };
                let quote = format!("{mention}\n\n{text}\n\n");
                self.insert_text_in_chat(&quote, root, window, cx);
            }
            ViewerEvent::SendToNote { path, lines, text } => {
                let (first, last) = lines;
                let lines = if first == last {
                    first.to_string()
                } else {
                    format!("{first}-{last}")
                };
                let source = notes_core::NoteSource::file(path.display().to_string(), lines);
                self.deliver_text(Deliver::Note(source), &text, None, window, cx);
            }
            // "Buscar en el proyecto": the search panel opens with the text as its query.
            ViewerEvent::SearchText { text } => self.open_project_search(text, window, cx),
            ViewerEvent::OpenTerminalAt { dir } => {
                self.open_tab(Some(dir), window, cx);
            }
            ViewerEvent::RevealActive => {
                let path = self
                    .active_id()
                    .and_then(|id| self.slot(id))
                    .and_then(|s| s.handle.downcast::<ViewerTab>())
                    .map(|tab| tab.read(cx).path().to_path_buf());
                if let Some(path) = path {
                    self.reveal_in_tree(&path, window, cx);
                }
            }
            ViewerEvent::AddToGitignore { path, mode } => {
                let mode = match mode {
                    ui_viewer::GitignoreMode::File => git_svc::GitignoreMode::File,
                    ui_viewer::GitignoreMode::Folder => git_svc::GitignoreMode::Folder,
                    ui_viewer::GitignoreMode::Extension => git_svc::GitignoreMode::Extension,
                };
                self.add_to_gitignore(path, mode, cx);
            }
        }
    }

    /// Writes `path` into its repository's `.gitignore` (off the UI thread) and marks it in the
    /// tree as "Ya ignorado". `path` for `Folder` mode is the row itself; the folder is its parent
    /// for a file (the same rule as `git_svc`'s menu).
    fn add_to_gitignore(
        &mut self,
        path: PathBuf,
        mode: git_svc::GitignoreMode,
        cx: &mut Context<Self>,
    ) {
        let target = match mode {
            git_svc::GitignoreMode::Folder => git_svc::gitignore::folder_of(&path).unwrap_or(path),
            _ => path,
        };
        let Some(root) = ui_viewer::find_repo_root(&target) else {
            self.show_hint(
                Hint::text("No se encontró el repositorio de ese archivo"),
                cx,
            );
            return;
        };
        let dirty = target.clone();
        cx.spawn(async move |this, cx| {
            let done = {
                let root = root.clone();
                let target = target.clone();
                cx.background_executor()
                    .spawn(async move { git_svc::gitignore::add(&root, &target, mode) })
                    .await
            };
            this.update(cx, |shell, cx| match done {
                Ok(wrote) => {
                    shell.ignored_paths.insert(dirty.clone());
                    if let Some(files) = cx.try_global::<Services>().map(|s| s.files.clone()) {
                        files.set_ignored(shell.ignored_paths.clone(), cx);
                    }
                    let msg = if wrote {
                        "Añadido a .gitignore"
                    } else {
                        "Ya estaba en .gitignore"
                    };
                    shell.show_hint(Hint::text(msg), cx);
                }
                Err(e) => {
                    shell.show_hint(Hint::text(format!("No se pudo editar .gitignore: {e}")), cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// "Enviar al agente" from the file tree: `path` is mentioned (`@relative/path`, the same as a
    /// drop) in the composer of the chat in front, else of the docked chat, else of the first open
    /// chat tab, which is brought forward. With no chat open, a new one opens in `root`.
    pub(in crate::app_shell) fn send_path_to_agent(
        &mut self,
        path: PathBuf,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .active_chat_tab(cx)
            .or_else(|| {
                self.dock
                    .as_ref()
                    .and_then(|d| d.slot.handle.downcast::<ChatTab>())
            })
            .or_else(|| {
                self.tabs
                    .iter()
                    .find_map(|t| t.handle.downcast::<ChatTab>())
            });
        let target = match target {
            Some(tab) => tab,
            None => {
                // Not queued: a chat opened later would not get the mention.
                if self.chat.read(cx).hub().is_none() {
                    self.show_hint(Hint::text("El chat todavía no está disponible"), cx);
                    return;
                }
                self.run_chat_intent(crate::chat_host::ChatIntent::NewThread(root), window, cx);
                match self.active_chat_tab(cx) {
                    Some(tab) => tab,
                    None => return,
                }
            }
        };
        let view = target.read(cx).view().clone();
        view.update(cx, |v, cx| v.drop_paths(&[path], cx));
        let tab_id = self
            .tabs
            .iter()
            .find(|t| t.handle.downcast::<ChatTab>().is_some_and(|x| x == target))
            .map(|t| t.handle.id());
        if let Some(id) = tab_id {
            self.select_tab(id, window, cx);
        }
    }

    /// Opens `path` in a viewer tab of the main zone (or brings the one that shows it forward).
    /// `base`: a checkpoint commit for diffs (HEAD when `None`).
    pub(in crate::app_shell) fn open_viewer(
        &mut self,
        path: PathBuf,
        line: Option<usize>,
        diff: bool,
        base: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_viewer_as(path, line, diff, base, false, window, cx);
    }

    /// [`Self::open_viewer`]. `preview`: a single click in the file tree. The file opens as a
    /// preview tab (italics) that the next preview of the same project replaces; a second click
    /// on it right away, or opening it any other way, keeps it (`[tabs] preview`).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app_shell) fn open_viewer_as(
        &mut self,
        path: PathBuf,
        line: Option<usize>,
        diff: bool,
        base: Option<String>,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preview = preview && self.config.tabs.preview && !diff;
        let existing = self.tabs.iter().find_map(|t| {
            let tab = t.handle.downcast::<ViewerTab>()?;
            let same = tab.read(cx).path() == path.as_path()
                && (tab.read(cx).viewer().read(cx).body() == ui_viewer::Body::Diff) == diff;
            same.then(|| (t.handle.id(), tab))
        });
        if let Some((id, tab)) = existing {
            if let Some(line) = line {
                tab.read(cx)
                    .viewer()
                    .clone()
                    .update(cx, |v, cx| v.goto_line(line, cx));
            }
            if self.tabstate.is_preview(id) {
                // Opened on purpose (not a click in the tree), or clicked twice: keep it.
                let double = preview && self.preview_clicked(id);
                if !preview || double {
                    self.tabstate.set_preview(id, false);
                }
            }
            self.select_tab(id, window, cx);
            return;
        }
        let root = ui_viewer::find_repo_root(&path)
            .or_else(|| self.active_info(cx).and_then(|i| i.project_root));
        // The preview this one replaces (same project), and where it sits in the strip.
        let replaced = preview
            .then(|| {
                let key = root
                    .clone()
                    .or_else(|| path.parent().map(|p| p.to_path_buf()));
                self.preview_tab_of(key.as_ref(), cx)
            })
            .flatten();
        let mut cfg = ViewerConfig {
            project_root: root,
            line,
            open_in_diff: diff,
            ..ViewerConfig::default()
        };
        if let Some(sha) = base {
            cfg.base_label =
                Some(format!("checkpoint {}", sha.chars().take(7).collect::<String>()).into());
            cfg.diff_base = viewer_svc::GitBase::Commit(sha);
        }
        let theme = self.theme;
        let entity = cx.new(|cx| ViewerTab::new(path, cfg, theme, cx));
        let handle = TabHandle::new(entity.clone());
        let events = cx.subscribe_in(&entity, window, |this, _, ev: &ViewerEvent, window, cx| {
            this.on_viewer_event(ev.clone(), window, cx);
        });
        let id = handle.id();
        self.push_tab(handle, vec![events], cx);
        if preview {
            self.tabstate.set_preview(id, true);
            self.preview_clicked(id);
            // Takes the replaced preview's place in the list.
            if let Some(old) = replaced
                && let Some(ix) = self.tabs.iter().position(|t| t.handle.id() == old)
                && let Some(slot) = self.tabs.pop()
            {
                self.tabs.insert(ix, slot);
            }
        }
        self.show_new_tab(id, window, cx);
        if let Some(old) = replaced {
            self.close_tab(old, window, cx);
        }
        self.enforce_file_limit(id, window, cx);
    }

    /// The drop target of the file tree / viewer: opens the dropped files in the viewer.
    pub(in crate::app_shell) fn viewer_drop_zone(
        &self,
        id: &'static str,
        radius: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shell = cx.entity();
        ui_kit::DropZone::new(id, &self.theme, "Soltar para abrir en el visor")
            .radius(radius)
            .on_drop(move |paths, window, cx| {
                let paths = paths.to_vec();
                shell.update(cx, |s, cx| s.drop_on_viewer(&paths, window, cx));
            })
    }
}
