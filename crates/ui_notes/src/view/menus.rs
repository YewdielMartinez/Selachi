//! The slash-command / `[[note]]` menu, the table prompt, the shortcuts sheet and the task
//! helpers of the notes panel.
//!
//! Moved out of `view.rs`.

use super::*;

impl NotesPanel {
    // ---- menus ---------------------------------------------------------------------------

    fn sync_capture(&mut self, cx: &mut Context<Self>) {
        let on = self.menu.is_some();
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, _| e.set_capture_nav(on));
        }
    }

    pub(super) fn refresh_menus(&mut self, cx: &mut Context<Self>) {
        let Some((text, caret)) = self.caret_state(cx) else {
            self.close_menu(cx);
            return;
        };
        if let Some((_, _, query)) = notes_core::slash_range(&text, caret.start) {
            let filter = query.split_whitespace().next().unwrap_or("");
            let rows: Vec<MenuRow> = notes_core::commands_matching(filter)
                .into_iter()
                .map(|command| MenuRow {
                    label: command.label().into(),
                    hint: SharedString::default(),
                    action: MenuAction::Command(command),
                })
                .collect();
            if rows.is_empty() {
                self.close_menu(cx);
                return;
            }
            self.set_menu(MenuKind::Slash, rows, cx);
            return;
        }
        if let Some((_, query)) = editor::note_link_query(&text, caret.start) {
            let needle = query.to_lowercase();
            let titles: Vec<String> = {
                let model = self.model.read(cx);
                model
                    .entries()
                    .iter()
                    .filter(|e| e.note.title.to_lowercase().contains(&needle))
                    .take(8)
                    .map(|e| e.note.title.clone())
                    .collect()
            };
            if titles.is_empty() {
                self.close_menu(cx);
                return;
            }
            let rows = titles
                .into_iter()
                .map(|title| MenuRow {
                    label: title.clone().into(),
                    hint: "Nota".into(),
                    action: MenuAction::Note(title),
                })
                .collect();
            self.set_menu(MenuKind::NoteLink, rows, cx);
            return;
        }
        self.close_menu(cx);
    }

    fn set_menu(&mut self, kind: MenuKind, rows: Vec<MenuRow>, cx: &mut Context<Self>) {
        let same = self
            .menu
            .as_ref()
            .is_some_and(|m| m.kind == kind && m.rows == rows);
        if same {
            if let Some(menu) = &mut self.menu {
                menu.selected = menu.selected.min(rows.len().saturating_sub(1));
            }
        } else {
            self.menu = Some(Menu {
                kind,
                rows,
                selected: 0,
            });
        }
        self.sync_capture(cx);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            self.sync_capture(cx);
            cx.notify();
        }
    }

    fn menu_up(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.menu
            && !menu.rows.is_empty()
        {
            menu.selected = menu.selected.saturating_sub(1);
            cx.notify();
        }
    }

    fn menu_down(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.menu
            && !menu.rows.is_empty()
        {
            menu.selected = (menu.selected + 1).min(menu.rows.len() - 1);
            cx.notify();
        }
    }

    pub(super) fn on_nav(&mut self, nav: ui_kit::Nav, cx: &mut Context<Self>) {
        match nav {
            ui_kit::Nav::Up => self.menu_up(cx),
            ui_kit::Nav::Down => self.menu_down(cx),
            ui_kit::Nav::Tab => {}
        }
    }

    pub(super) fn accept_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        self.sync_capture(cx);
        let Some(row) = menu.rows.get(menu.selected).cloned() else {
            cx.notify();
            return;
        };
        match (menu.kind, row.action) {
            (MenuKind::Slash, MenuAction::Command(notes_core::Command::Table)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                if let Some((start, end, _)) = notes_core::slash_range(&text, caret.start)
                    && let Some(editor) = self.editor.clone()
                {
                    editor.update(cx, |e, cx| {
                        e.replace_range(start..end, "", cx);
                    });
                }
                self.open_table_prompt(window, cx);
            }
            (MenuKind::Slash, MenuAction::Command(notes_core::Command::NoteLink)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                if let Some((start, end, _)) = notes_core::slash_range(&text, caret.start)
                    && let Some(editor) = self.editor.clone()
                {
                    editor.update(cx, |e, cx| {
                        e.replace_range(start..end, "[[", cx);
                    });
                }
            }
            (MenuKind::Slash, MenuAction::Command(command)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                let today = today_label();
                let edit = notes_core::apply_command(&text, caret.start, command, &today);
                self.apply(edit, cx);
            }
            (MenuKind::NoteLink, MenuAction::Note(title)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                if let Some((start, _)) = editor::note_link_query(&text, caret.start) {
                    let end = if text[caret.start..].starts_with("]]") {
                        caret.start + 2
                    } else {
                        caret.start
                    };
                    let new = format!("[[{title}]]");
                    let len = new.len();
                    let edit = notes_core::Edit::new(start..end, new, start + len..start + len);
                    self.apply(Some(edit), cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn on_cancel(&mut self, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(cx);
        } else if self.table_prompt.is_some() {
            self.table_prompt = None;
            cx.notify();
        } else if self.shortcuts {
            self.shortcuts = false;
            cx.notify();
        }
    }

    // ---- table prompt --------------------------------------------------------------------

    pub fn open_table_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = self.theme;
        let rows = cx.new(|cx| TextField::new(theme, cx).with_text("3"));
        let cols = cx.new(|cx| TextField::new(theme, cx).with_text("3"));
        let row_sub = cx.subscribe(&rows, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Submit => this.accept_table(cx),
            TextFieldEvent::Cancel => this.cancel_table(cx),
            _ => {}
        });
        let col_sub = cx.subscribe(&cols, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Submit => this.accept_table(cx),
            TextFieldEvent::Cancel => this.cancel_table(cx),
            _ => {}
        });
        rows.update(cx, |f, cx| f.select_all(cx));
        rows.read(cx).focus(window);
        self.table_prompt = Some(TablePrompt {
            rows,
            cols,
            _subs: vec![row_sub, col_sub],
        });
        self.close_menu(cx);
        cx.notify();
    }

    pub(super) fn accept_table(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.table_prompt.take() else {
            return;
        };
        let rows = prompt
            .rows
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(3);
        let cols = prompt
            .cols
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(3);
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        self.apply(
            Some(notes_core::insert_table(&text, caret.start, rows, cols)),
            cx,
        );
        cx.notify();
    }

    pub(super) fn cancel_table(&mut self, cx: &mut Context<Self>) {
        self.table_prompt = None;
        cx.notify();
    }

    // ---- shortcuts sheet -----------------------------------------------------------------

    /// Opens or closes the Markdown shortcuts sheet (the "?" button and the palette command).
    pub fn toggle_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcuts = !self.shortcuts;
        if self.shortcuts {
            self.close_menu(cx);
        }
        cx.notify();
    }

    /// Types `text` into the open editor (tests and the demo screenshots).
    pub fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert(text, cx));
        }
    }

    /// Inserts a table now (demo screenshots and tests).
    pub fn insert_table_now(&mut self, rows: usize, cols: usize, cx: &mut Context<Self>) {
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        self.apply(
            Some(notes_core::insert_table(&text, caret.start, rows, cols)),
            cx,
        );
    }

    /// Selects `range` and applies bold (demo screenshots and tests). The selection ends over the
    /// formatted word, like the same shortcut in the app.
    pub fn bold_range_now(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.set_selection(range, cx));
        }
        self.bold(cx);
    }

    pub(super) fn toggle_task(&mut self, note: &Path, line: usize, cx: &mut Context<Self>) {
        if let Err(e) = self.model.update(cx, |m, cx| m.toggle_task(note, line, cx)) {
            self.notice = Some(format!("No se pudo marcar la tarea: {e}").into());
            cx.notify();
        }
    }

    pub(super) fn assign_task(
        &mut self,
        note: PathBuf,
        line: usize,
        text: String,
        cx: &mut Context<Self>,
    ) {
        self.model
            .update(cx, |m, cx| m.request_assign_task(note, line, text, cx));
    }

    /// Open tasks of the project's notes, with their note.
    pub(super) fn project_tasks(&self, cx: &gpui::App) -> Vec<(Entry, notes_core::Task)> {
        let model = self.model.read(cx);
        let mut out = Vec::new();
        for entry in model
            .entries()
            .iter()
            .filter(|e| e.scope == NoteScope::Project)
        {
            for task in notes_core::tasks(&entry.note) {
                if !task.done {
                    out.push((entry.clone(), task));
                }
            }
        }
        out
    }

    pub(super) fn entry_title(&self, path: &Path, cx: &gpui::App) -> String {
        let from_model = self
            .model
            .read(cx)
            .entries()
            .iter()
            .find(|e| e.note.path == path)
            .map(|e| e.note.title.clone());
        from_model.unwrap_or_else(|| {
            path.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    }
}
