//! Writing to the shell: typing, clipboard, paths, keys and the context menu. Moved out of
//! `terminal_view.rs`.

use super::*;
use gpui::{ClipboardItem, KeyDownEvent, ScrollWheelEvent};
use term_core::{KeyInput, encode_key};

/// Longest pause between two Ctrl+C that still counts as insisting.
pub(super) const CTRL_C_STREAK: std::time::Duration = std::time::Duration::from_secs(3);

/// The programs the shell `shell` is running: its direct children (validated by start time, so
/// a reused pid is never taken), without the shell itself or console hosts.
fn shell_children(shell: u32) -> Vec<u32> {
    let procs = proc_svc::snapshot_with(proc_svc::SnapshotOptions { cmdline: false });
    let Some(born) = procs
        .iter()
        .find(|p| p.pid == shell)
        .and_then(|p| p.start_time)
    else {
        return Vec::new();
    };
    procs
        .iter()
        .filter(|p| p.ppid == shell && p.pid != shell)
        .filter(|p| p.start_time.is_some_and(|t| t > born))
        .filter(|p| {
            !p.name.eq_ignore_ascii_case("conhost.exe")
                && !p.name.eq_ignore_ascii_case("OpenConsole.exe")
        })
        .map(|p| p.pid)
        .collect()
}

impl TerminalView {
    /// Types `text` at the prompt (newlines become Enter); `enter` presses Enter at the end. Used
    /// by the command palette: run a command, insert a snippet, `cd` into a project.
    pub fn send_text(&mut self, text: &str, enter: bool, cx: &mut Context<Self>) {
        let mut bytes = text.replace("\r\n", "\r").replace('\n', "\r").into_bytes();
        if enter {
            bytes.push(b'\r');
        }
        if self.session.is_none() && (self.pending.is_some() || self.starting) {
            self.queued.extend(bytes);
            return;
        }
        self.send(bytes, cx);
    }

    /// Like [`TerminalView::send_text`], for a command the app submits itself (`enter`): the
    /// block it starts is recorded in the history as `origin`'s. Without Enter the user submits
    /// it, so it stays the user's.
    pub fn send_text_as(
        &mut self,
        text: &str,
        enter: bool,
        origin: term_core::CommandOrigin,
        cx: &mut Context<Self>,
    ) {
        if enter {
            if self.session.is_none() && (self.pending.is_some() || self.starting) {
                self.queued_origin = Some(origin);
            } else if let Some(session) = &self.session {
                session.mark_next_command(origin);
            }
        }
        self.send_text(text, enter, cx);
    }

    /// Bytes typed before the shell started (tests).
    #[cfg(test)]
    pub(crate) fn queued_input(&self) -> &[u8] {
        &self.queued
    }

    /// Files dropped from Explorer: their paths, quoted for this shell and space-separated, typed
    /// at the prompt **without Enter**.
    pub fn insert_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let text = crate::drop::quote_paths(crate::drop::shell_kind(&self.shell_name), paths);
        if !text.is_empty() {
            self.send_text(&text, false, cx);
        }
    }

    /// Writes bytes to the shell and snaps the viewport back to the live bottom.
    pub(super) fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        if let Some(session) = &self.session {
            session.scroll_to_bottom();
            session.write(bytes);
        }
        self.clear_selection(cx);
        if self.display_offset.get() > 0 {
            self.display_offset.set(0);
            cx.notify();
        }
    }

    /// Ctrl+V / Ctrl+Shift+V. Newlines become `\r`, as typed Enter would send.
    /// No bracketed paste yet (term_core does not expose the mode).
    pub(crate) fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        self.send(text.into_bytes(), cx);
    }

    /// Ctrl+Shift+C: copies the selection (nothing happens without one).
    pub(crate) fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Ctrl+C: with a selection it copies and clears it (returns `true`); without one the key is
    /// the program's `^C` (returns `false`, nothing was done).
    fn copy_and_clear(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.selection_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.clear_selection(cx);
        true
    }

    /// "Seleccionar todo": the whole scrollback and screen.
    pub(crate) fn select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.selection_all();
            self.has_selection = true;
            cx.notify();
        }
    }

    /// "Limpiar": drops the selection and asks the shell to clear the screen (`^L`, which PSReadLine
    /// binds to ClearScreen; other shells ignore or redraw).
    pub(crate) fn clear_screen(&mut self, cx: &mut Context<Self>) {
        self.clear_selection(cx);
        self.send(vec![0x0c], cx);
    }

    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let m = ks.modifiers;
        if self.hint.take().is_some() {
            cx.notify();
        }

        // Previous / next command block (Ctrl+Up / Ctrl+Down by default; the shell gets the keys
        // when there are no blocks).
        // The chords are the ones of Teclado (`block.prev` / `block.next`).
        if let Some(dir) = crate::keybindings::block_direction(ks, cx)
            && self.jump_block(dir, cx)
        {
            cx.stop_propagation();
            return;
        }

        // Clipboard shortcuts. Ctrl+V pastes too, like Windows Terminal (`terminal.paste_ctrl_v`;
        // off, the program gets ^V); Ctrl+Shift+V always pastes; Ctrl+Shift+C copies.
        // Shift+Insert pastes and Ctrl+Insert copies, as in every Windows terminal.
        if !m.alt && !m.platform && ks.key == "insert" && (m.shift != m.control) {
            if m.shift {
                self.paste(cx);
            } else {
                self.copy(cx);
            }
            cx.stop_propagation();
            return;
        }
        // Ctrl+C copies when something is selected (and clears it); otherwise it is the program's
        // `^C`. Ctrl+Shift+C always copies.
        if m.control
            && !m.shift
            && !m.alt
            && !m.platform
            && ks.key == "c"
            && self.copy_and_clear(cx)
        {
            cx.stop_propagation();
            return;
        }
        if m.control && !m.shift && !m.alt && !m.platform && ks.key == "c" {
            self.note_ctrl_c(cx);
        }
        if m.control && !m.alt && !m.platform {
            match (ks.key.as_str(), m.shift) {
                ("v", shift) if shift || TermSettings::current(cx).paste_ctrl_v => {
                    self.paste(cx);
                    cx.stop_propagation();
                    return;
                }
                ("c", true) => {
                    self.copy(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // Printable text (also AltGr = Ctrl+Alt) is left to the OS text pipeline: it arrives via
        // `replace_text_in_range` and handles dead keys and IMEs correctly.
        let printable = ks.key.chars().count() == 1 && ks.key_char.is_some();
        if printable && !m.platform && ((!m.control && !m.alt) || (m.control && m.alt)) {
            return;
        }

        let input = KeyInput {
            key: &ks.key,
            key_char: ks.key_char.as_deref(),
            ctrl: m.control,
            alt: m.alt,
            shift: m.shift,
        };
        if let Some(bytes) = encode_key(&input, self.app_cursor.get()) {
            self.send(bytes, cx);
            cx.stop_propagation();
        }
    }

    /// A `^C` is about to go to the program. Some ignore it while they block (`aws login` waiting
    /// for the browser: Python on Windows only sees Ctrl+C between calls), so insisting escalates:
    /// the second one in a row says how to force it, the third terminates what the shell runs
    /// (the shell stays, with its prompt back).
    fn note_ctrl_c(&mut self, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        let (count, last) = self.ctrl_c_streak;
        let count = match last {
            Some(t) if now.duration_since(t) <= CTRL_C_STREAK => count.saturating_add(1),
            _ => 1,
        };
        self.ctrl_c_streak = (count, Some(now));
        if count < 2 {
            return;
        }
        let Some(shell) = self.session.as_ref().and_then(Session::pid) else {
            return;
        };
        let running = shell_children(shell);
        if running.is_empty() {
            return;
        }
        if count == 2 {
            self.hint = Some("¿No se detiene? Pulsa Ctrl+C otra vez para forzar el cierre.".into());
            cx.notify();
            return;
        }
        self.ctrl_c_streak = (0, None);
        self.hint = Some("Programa forzado a cerrar.".into());
        cx.notify();
        cx.background_spawn(async move {
            for pid in running {
                if let Err(e) = proc_svc::terminate_tree(pid, std::time::Duration::ZERO) {
                    log::warn!("terminal: could not force-close {pid}: {e}");
                }
            }
        })
        .detach();
    }

    pub(super) fn on_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line_h = self.metrics(window).height;
        let dy = event.delta.pixel_delta(line_h).y;
        // Positive wheel delta = scroll up into history, which is also session.scroll's sign.
        self.scroll_accum += f32::from(dy) / f32::from(line_h);
        let whole = self.scroll_accum.trunc();
        self.scroll_accum -= whole;
        if whole != 0.0
            && let Some(session) = &self.session
        {
            session.scroll(whole as i32);
            cx.notify();
        }
    }
}

impl TerminalView {
    /// The right-click menu: Copiar/Pegar, send the selection to the chat or a note, explain it
    /// with an agent, Seleccionar todo, Limpiar.
    pub(super) fn context_items(&self, cx: &mut Context<Self>) -> Vec<ui_kit::MenuItem> {
        use ui_kit::{Icon, MenuItem};
        let view = cx.entity();
        let copy = view.clone();
        let paste = view.clone();
        let chat = view.clone();
        let note = view.clone();
        let explain = view.clone();
        let recent = view.clone();
        let all = view.clone();
        let clear = view;
        let selected = self.has_selection && self.selection_text().is_some();
        vec![
            MenuItem::action("term-copy", "Copiar")
                .icon(Icon::Copy)
                .shortcut("Ctrl+Shift+C")
                .disabled(!selected)
                .on_select(move |_, cx| copy.update(cx, |t, cx| t.copy(cx))),
            MenuItem::action("term-paste", "Pegar")
                .shortcut("Ctrl+Shift+V")
                .on_select(move |_, cx| paste.update(cx, |t, cx| t.paste(cx))),
            MenuItem::separator(),
            MenuItem::action("term-send-chat", "Enviar al chat")
                .icon(Icon::Chat)
                .disabled(!selected)
                .on_select(move |_, cx| chat.update(cx, |t, cx| t.send_selection_to_chat(cx))),
            MenuItem::action("term-send-note", "Enviar a nota")
                .icon(Icon::Note)
                .disabled(!selected)
                .on_select(move |_, cx| note.update(cx, |t, cx| t.send_selection_to_note(cx))),
            MenuItem::action("term-explain-agent", "Explicar con agente")
                .icon(Icon::Agents)
                .disabled(!selected)
                .on_select(move |_, cx| {
                    explain.update(cx, |t, cx| t.explain_selection_with_agent(cx))
                }),
            MenuItem::separator(),
            MenuItem::action("term-recent", "Mis comandos recientes de este proyecto")
                .icon(Icon::History)
                .on_select(move |_, cx| {
                    recent.update(cx, |_, cx| cx.emit(TerminalEvent::RecentCommands))
                }),
            MenuItem::separator(),
            MenuItem::action("term-select-all", "Seleccionar todo")
                .on_select(move |_, cx| all.update(cx, |t, cx| t.select_all(cx))),
            MenuItem::action("term-clear", "Limpiar")
                .shortcut("Ctrl+L")
                .on_select(move |_, cx| clear.update(cx, |t, cx| t.clear_screen(cx))),
        ]
    }
}
