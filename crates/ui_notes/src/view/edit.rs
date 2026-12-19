//! Opening, saving, renaming and deleting notes, and the Markdown editing actions.
//!
//! Moved out of `view.rs`.

use super::*;

impl NotesPanel {
    /// Opens `path` (scope `scope`) in the editor. Pending edits of the previous note are saved first.
    pub fn open_note(
        &mut self,
        path: PathBuf,
        scope: NoteScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush(cx);
        editor::install_keys(cx);
        let note = match notes_core::read(&path) {
            Ok(n) => n,
            Err(e) => {
                self.notice = Some(format!("No se pudo abrir la nota: {e}").into());
                cx.notify();
                return;
            }
        };
        let theme = self.theme;
        let panel = cx.entity().downgrade();
        let editor = cx.new(|cx| {
            let panel = panel.clone();
            TextField::area(theme, cx)
                .bare()
                .monospace(true)
                .enter_mode(EnterMode::Newline)
                .lines(12, 100_000)
                .placeholder("Escribe en Markdown. Enlaza otra nota con [[nombre]].")
                .on_key_intercept(move |event, state, window, cx| {
                    let Some(panel) = panel.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.intercept_key(event, state, window, cx)
                    })
                })
        });
        editor.update(cx, |e, cx| e.set_text(&note.body, cx));
        let sub = cx.subscribe(&editor, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed => this.on_edit(cx),
            TextFieldEvent::Blur => this.flush(cx),
            TextFieldEvent::Nav(nav) => this.on_nav(*nav, cx),
            TextFieldEvent::Cancel => this.on_cancel(cx),
            _ => {}
        });
        editor.read(cx).focus(window);
        self.links = notes_core::links(&note.body);
        self.open = Some(Open {
            path,
            scope,
            pinned: note.pinned,
        });
        self.editor = Some(editor);
        self.editor_subs = vec![sub];
        self.preview = false;
        self.parsed = None;
        self.dirty = false;
        self.phase = SavePhase::Idle;
        self.confirm_delete = false;
        self.notice = None;
        self.menu = None;
        self.table_prompt = None;
        self.shortcuts = false;
        cx.notify();
    }

    /// Clears the editor without saving anything.
    pub(super) fn detach(&mut self) {
        self.open = None;
        self.editor = None;
        self.editor_subs.clear();
        self.links.clear();
        self.parsed = None;
        self.dirty = false;
        self.save_task = None;
        self.rename = None;
        self.rename_subs.clear();
        self.confirm_delete = false;
        self.phase = SavePhase::Idle;
        self.menu = None;
        self.table_prompt = None;
        self.shortcuts = false;
    }

    /// Writes the open note now if it has unsaved edits (synchronous: a small file, on a user
    /// action such as switching notes or leaving the field).
    pub(super) fn flush(&mut self, cx: &mut Context<Self>) {
        if !self.dirty {
            return;
        }
        let (Some(open), Some(editor)) = (self.open.clone(), self.editor.clone()) else {
            return;
        };
        let body = editor.read(cx).text().to_string();
        self.dirty = false;
        self.save_task = None;
        match notes_core::save(&open.path, &body, open.pinned) {
            Ok(()) => {
                self.phase = SavePhase::Saved(None);
                self.model
                    .update(cx, |m, cx| m.note_saved(&open.path, &body, open.pinned, cx));
            }
            Err(e) => {
                log::warn!("notes: saving {} failed: {e}", open.path.display());
                self.phase = SavePhase::Error(None);
            }
        }
        cx.notify();
    }

    fn on_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        self.links = notes_core::links(editor.read(cx).text());
        self.dirty = true;
        self.parsed = None;
        self.phase = SavePhase::Dirty;
        self.refresh_menus(cx);
        // One pause after the last key; a new edit replaces the pending task (dropping it cancels it).
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |v, cx| v.save_now(cx));
        }));
        cx.notify();
    }

    fn save_now(&mut self, cx: &mut Context<Self>) {
        if !self.dirty {
            return;
        }
        let (Some(open), Some(editor)) = (self.open.clone(), self.editor.clone()) else {
            return;
        };
        let body = editor.read(cx).text().to_string();
        self.dirty = false;
        self.phase = SavePhase::Saving;
        let write = body.clone();
        let path = open.path.clone();
        let pinned = open.pinned;
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let target = path.clone();
            let ok = cx
                .background_executor()
                .spawn(async move { notes_core::save(&target, &write, pinned).is_ok() })
                .await;
            let _ = this.update(cx, |v, cx| v.saved(path, body, pinned, ok, cx));
        }));
        cx.notify();
    }

    fn saved(
        &mut self,
        path: PathBuf,
        body: String,
        pinned: bool,
        ok: bool,
        cx: &mut Context<Self>,
    ) {
        // A save that finishes after the user moved to another note only updates the model.
        let current = self.open.as_ref().is_some_and(|o| o.path == path);
        if ok {
            if current {
                self.phase = if self.dirty {
                    SavePhase::Dirty
                } else {
                    SavePhase::Saved(None)
                };
            }
            self.model
                .update(cx, |m, cx| m.note_saved(&path, &body, pinned, cx));
        } else if current {
            self.phase = SavePhase::Error(None);
        }
        cx.notify();
    }

    pub(super) fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.open.clone() else {
            return;
        };
        self.flush(cx);
        let pinned = !open.pinned;
        match self
            .model
            .update(cx, |m, cx| m.set_pinned(&open.path, pinned, cx))
        {
            Ok(()) => {
                if let Some(o) = self.open.as_mut() {
                    o.pinned = pinned;
                }
            }
            Err(e) => self.notice = Some(format!("No se pudo fijar: {e}").into()),
        }
        cx.notify();
    }

    pub(super) fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.clone() else {
            return;
        };
        self.flush(cx);
        let title = open
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let theme = self.theme;
        let field = cx.new(|cx| {
            TextField::new(theme, cx)
                .placeholder("Nombre de la nota")
                .with_text(&title)
        });
        field.update(cx, |f, cx| f.select_all(cx));
        field.read(cx).focus(window);
        let sub = cx.subscribe(&field, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Submit => this.commit_rename(cx),
            TextFieldEvent::Cancel => this.cancel_rename(cx),
            _ => {}
        });
        self.rename = Some(field);
        self.rename_subs = vec![sub];
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.rename = None;
        self.rename_subs.clear();
        cx.notify();
    }

    pub(super) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let (Some(field), Some(open)) = (self.rename.clone(), self.open.clone()) else {
            return;
        };
        let name = field.read(cx).text().trim().to_string();
        self.rename = None;
        self.rename_subs.clear();
        if name.is_empty() {
            cx.notify();
            return;
        }
        match self
            .model
            .update(cx, |m, cx| m.rename(&open.path, &name, cx))
        {
            Ok(new_path) => {
                if let Some(o) = self.open.as_mut() {
                    o.path = new_path;
                }
                self.notice = None;
            }
            Err(e) => self.notice = Some(format!("No se pudo renombrar: {e}").into()),
        }
        cx.notify();
    }

    pub(super) fn delete_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.open.clone() else {
            return;
        };
        // The text is not written back: the note is going away.
        self.dirty = false;
        match self.model.update(cx, |m, cx| m.delete(&open.path, cx)) {
            Ok(()) => self.detach(),
            Err(e) => {
                self.confirm_delete = false;
                self.notice = Some(format!("No se pudo borrar: {e}").into());
            }
        }
        cx.notify();
    }

    pub(super) fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush(cx);
        match self.model.update(cx, |m, cx| m.quick_note(cx)) {
            Ok((path, scope)) => self.open_note(path, scope, window, cx),
            Err(e) => {
                self.notice = Some(format!("No se pudo crear la nota: {e}").into());
                cx.notify();
            }
        }
    }

    /// A `[[target]]` link: opens the note it names, or creates it in the same folder.
    pub(super) fn follow_link(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush(cx);
        let found = self
            .model
            .read(cx)
            .find(target)
            .map(|e| (e.note.path.clone(), e.scope));
        if let Some((path, scope)) = found {
            self.open_note(path, scope, window, cx);
            return;
        }
        let scope = self.open.as_ref().map_or(NoteScope::Global, |o| o.scope);
        match self.model.update(cx, |m, cx| m.create(scope, target, cx)) {
            Ok(path) => self.open_note(path, scope, window, cx),
            Err(e) => {
                self.notice = Some(format!("No se pudo crear «{target}»: {e}").into());
                cx.notify();
            }
        }
    }

    pub(super) fn send_to_agent(&mut self, cx: &mut Context<Self>) {
        self.flush(cx);
        if let Some(open) = self.open.clone() {
            self.model
                .update(cx, |m, cx| m.send_to_agent(open.path, cx));
        }
    }

    /// The selection of the editor, or the whole note when nothing is selected.
    fn current_text(&self, cx: &gpui::App) -> String {
        let Some(editor) = &self.editor else {
            return String::new();
        };
        let field = editor.read(cx);
        let selection = field.selection();
        if selection.is_empty() {
            field.text().to_string()
        } else {
            field.text().get(selection).unwrap_or_default().to_string()
        }
    }

    pub(super) fn send_chat(&mut self, cx: &mut Context<Self>) {
        self.flush(cx);
        let text = self.current_text(cx);
        self.model.update(cx, |m, cx| m.send_text(text, cx));
    }

    pub(super) fn send_to_terminal(&mut self, cx: &mut Context<Self>) {
        self.flush(cx);
        let text = self.current_text(cx);
        self.model.update(cx, |m, cx| m.send_to_terminal(text, cx));
    }

    // ---- Markdown editing -----------------------------------------------------------------

    /// Text and selection of the open editor.
    pub(super) fn caret_state(&self, cx: &gpui::App) -> Option<(String, std::ops::Range<usize>)> {
        self.editor.as_ref().map(|e| editor::state(e, cx))
    }

    pub(super) fn apply(&mut self, edit: Option<notes_core::Edit>, cx: &mut Context<Self>) {
        let (Some(editor), Some(edit)) = (self.editor.clone(), edit) else {
            return;
        };
        editor::apply_edit(&editor, edit, cx);
    }

    fn clipboard(&self, cx: &gpui::App) -> Option<String> {
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    fn toggle_mark(&mut self, mark: &str, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_inline(&text, sel, mark), cx);
    }

    pub fn bold(&mut self, cx: &mut Context<Self>) {
        self.toggle_mark("**", cx);
    }

    pub fn italic(&mut self, cx: &mut Context<Self>) {
        self.toggle_mark("*", cx);
    }

    pub fn strike(&mut self, cx: &mut Context<Self>) {
        self.toggle_mark("~~", cx);
    }

    pub fn code(&mut self, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_code(&text, sel), cx);
    }

    pub fn link(&mut self, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        let clip = self.clipboard(cx);
        let has_url = clip.as_deref().is_some_and(notes_core::looks_like_url);
        let mut edit = notes_core::toggle_link(&text, sel, clip.as_deref());
        if !has_url && let Some(edit) = edit.as_mut() {
            editor::select_url_placeholder(edit);
        }
        self.apply(edit, cx);
    }

    pub fn note_link(&mut self, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_note_link(&text, sel, None), cx);
    }

    pub fn heading(&mut self, level: u8, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_heading(&text, sel, level), cx);
    }

    pub fn list(&mut self, kind: notes_core::ListKind, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_list(&text, sel, kind), cx);
    }

    /// `Tab` / `Shift+Tab`: a table cell, or a list indent.
    fn indent(&mut self, backward: bool, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        if sel.is_empty() && notes_core::in_table(&text, sel.start) {
            self.apply(notes_core::table_tab(&text, sel.start, backward), cx);
            return;
        }
        self.apply(notes_core::indent_list(&text, sel, backward), cx);
    }

    pub fn toggle_task_at_caret(&mut self, cx: &mut Context<Self>) {
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_task_at(&text, caret.start), cx);
    }

    /// Key hook of the editor, called by the field before it handles the key. `Enter` / `Tab` /
    /// `Shift+Tab` are handled here (continue a list, add a table row, indent) instead of
    /// rebinding the field's actions; every other key returns `false` and follows its own path
    /// (formatting actions or text input).
    pub fn intercept_key(
        &mut self,
        event: &gpui::KeystrokeEvent,
        _state: &ui_kit::text_field::FieldKeyState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "enter" => {
                // Ctrl+Enter toggles a task and Shift+Enter adds a line: their actions do that.
                if modifiers.control || modifiers.shift || modifiers.alt || modifiers.platform {
                    return false;
                }
                self.enter(window, cx);
                true
            }
            "tab" => {
                if modifiers.control || modifiers.alt || modifiers.platform {
                    return false;
                }
                // With a completion or the shortcuts sheet open, Tab must not touch the text nor
                // move the focus: swallow it (the menu list owns Up/Down/Enter).
                if self.menu.is_some() || self.shortcuts {
                    return true;
                }
                self.indent(modifiers.shift, cx);
                true
            }
            _ => false,
        }
    }

    /// `Enter`: accept an open menu, add a table row, continue a list or insert a newline.
    pub fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.accept_menu(window, cx);
            return;
        }
        if self.table_prompt.is_some() {
            self.accept_table(cx);
            return;
        }
        if self.shortcuts {
            self.shortcuts = false;
            cx.notify();
            return;
        }
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        if notes_core::in_table(&text, caret.start) {
            self.apply(notes_core::add_table_row(&text, caret.start), cx);
            return;
        }
        if let Some(edit) = notes_core::continue_list(&text, caret.start) {
            self.apply(Some(edit), cx);
            return;
        }
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert("\n", cx));
        }
    }

    /// `Ctrl+V`: a URL over a selection becomes a link; anything else is pasted as usual.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(clip) = self.clipboard(cx) else {
            return;
        };
        if let Some((text, sel)) = self.caret_state(cx)
            && !sel.is_empty()
            && notes_core::looks_like_url(&clip)
        {
            self.apply(notes_core::toggle_link(&text, sel, Some(&clip)), cx);
            return;
        }
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert(&clip, cx));
        }
    }
}
