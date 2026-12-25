//! A terminal as a [`TabModel`]: the shell lists it as a pill or as a sidebar row, and hosts its
//! [`TerminalView`] in a pane.
//!
//! Status comes from the shell integration: `Working` from the moment a non-empty command line is
//! submitted until OSC 133 `D` arrives, then `Done` (exit code 0 or unknown) or `Error`. The
//! subtitle is the git branch of the working directory, from the tab's own [`GitMonitor`]. The tab
//! owns the PTY session, the monitor and their tasks: closing the tab drops all of it.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription,
    Window,
};
use panel_api::{CloseCheck, Icon, RowStatus, TabEvent, TabIcon, TabModel};
use theme::Theme;

use crate::git_monitor::GitMonitor;
use crate::paths;
use crate::services::Services;
use crate::terminal_view::{TerminalEvent, TerminalView};

/// What a terminal asks of the shell beyond `TabEvent`s (the shell subscribes to the tab entity).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermRequest {
    /// Ctrl+click on a path that exists.
    OpenPath {
        path: PathBuf,
        line: Option<u32>,
        col: Option<u32>,
        is_dir: bool,
    },
    /// "Arreglar con agente": a prompt already redacted, plus how many secrets were hidden.
    AskAgent { markdown: String, redactions: usize },
    /// "Explicar error": the redacted prompt for the chat, plus how many secrets were hidden.
    ExplainError { markdown: String, redactions: usize },
    /// A command ended in a way that deserves the user's attention (failed, long). The shell
    /// decides whether to queue it (not when the user is looking at the tab).
    Attention {
        id: String,
        label: String,
        kind: ui_review::AttentionKind,
    },
    /// A `git push` finished in this terminal: the PR / CI state of the branch may have changed.
    PushFinished,
}

/// Actions a terminal asks of the host that have no [`TermRequest`] yet: revealing a path in the
/// Explorer and sending the selection (or a block) to the chat, to a note or to an agent. The
/// shell subscribes to this event on the tab and decides where each one lands; the terminal stays
/// independent of that wiring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalAction {
    /// Shift+click on a path: show it in the Explorer.
    RevealPath { path: PathBuf },
    /// Put the text in the chat composer as a code block.
    SendToChat { text: String, cwd: Option<PathBuf> },
    /// Add the text to the notes.
    SendToNote { text: String, cwd: Option<PathBuf> },
    /// Open an agent chat that explains the text.
    ExplainWithAgent { text: String, cwd: Option<PathBuf> },
    /// "Mis comandos recientes de este proyecto": the history overlay, on this project.
    RecentCommands,
}

/// Is this the command of a push (`git push`, `git -C x push`, `git push -u origin x`)?
pub fn is_git_push(command: &str) -> bool {
    let mut words = command.split_whitespace();
    if words.next() != Some("git") {
        return false;
    }
    let mut rest = words;
    while let Some(w) = rest.next() {
        match w {
            "-C" | "-c" => {
                rest.next();
            }
            w if w.starts_with('-') => {}
            w => return w == "push",
        }
    }
    false
}

pub struct TerminalTab {
    view: Entity<TerminalView>,
    git: Entity<GitMonitor>,
    status: Option<RowStatus>,
    /// A title the user chose for the tab. Empty (`None`) keeps the automatic one (the folder or
    /// the shell); a title printed by the program never replaces it.
    user_title: Option<String>,
    last_activity: Instant,
    _subs: Vec<Subscription>,
}

/// The title a tab shows: the user's, when there is one, else the automatic one.
pub(crate) fn title_from(user: Option<&str>, auto: SharedString) -> SharedString {
    match user.map(str::trim) {
        Some(t) if !t.is_empty() => SharedString::from(t.to_string()),
        _ => auto,
    }
}

impl TerminalTab {
    /// Starts a shell in `cwd` (`None` = the process directory).
    pub fn new(
        theme: Theme,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The job must exist before the shell is spawned: the shell is born inside it.
        let tab_id = cx.entity_id().as_u64();
        let job = crate::services::open_tab_job(tab_id, cwd.as_deref(), cx);
        Self::with_view(
            cx.new(|cx| TerminalView::new_in_job(theme, cwd, job, Some(tab_id), window, cx)),
            cx,
        )
    }

    /// Like [`TerminalTab::new`], with `env` added to the shell's environment (envkit: the
    /// project's variables).
    pub fn new_with_env(
        theme: Theme,
        cwd: Option<PathBuf>,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tab_id = cx.entity_id().as_u64();
        let job = crate::services::open_tab_job(tab_id, cwd.as_deref(), cx);
        Self::with_view(
            cx.new(|cx| {
                TerminalView::new_in_job_with_env(theme, cwd, job, Some(tab_id), env, window, cx)
            }),
            cx,
        )
    }

    /// A restored tab: the shell starts the first time the tab is painted.
    pub fn new_deferred(
        theme: Theme,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tab_id = cx.entity_id().as_u64();
        let job = crate::services::open_tab_job(tab_id, cwd.as_deref(), cx);
        Self::with_view(
            cx.new(|cx| {
                TerminalView::new_deferred_in_job(theme, cwd, job, Some(tab_id), window, cx)
            }),
            cx,
        )
    }

    fn with_view(view: Entity<TerminalView>, cx: &mut Context<Self>) -> Self {
        let git = cx.new(|_| GitMonitor::new());
        if let Some(dir) = view.read(cx).cwd().map(Path::to_path_buf) {
            git.update(cx, |g, cx| g.set_cwd(dir, cx));
        }
        let subs = vec![
            cx.subscribe(&view, |this, _, event: &TerminalEvent, cx| {
                this.on_terminal_event(event, cx)
            }),
            // The branch changed (or appeared): the subtitle is stale.
            cx.observe(&git, |_, _, cx| {
                cx.emit(TabEvent::SubtitleChanged);
                cx.notify();
            }),
        ];
        Self {
            view,
            git,
            status: None,
            user_title: None,
            last_activity: Instant::now(),
            _subs: subs,
        }
    }

    /// The title without the user's override: the folder, or the shell name when there is none.
    pub fn auto_title(&self, cx: &App) -> SharedString {
        let view = self.view.read(cx);
        match view.cwd() {
            Some(cwd) => paths::tab_label(cwd).into(),
            None => view.shell_name().clone(),
        }
    }

    /// The title the user chose, when it is still in effect.
    pub fn user_title(&self) -> Option<&str> {
        self.user_title.as_deref()
    }

    /// Renames the tab. Empty (or whitespace) clears the override: the title goes back to the
    /// automatic one (the folder or the shell name).
    pub fn set_user_title(&mut self, title: Option<String>, cx: &mut Context<Self>) {
        let title = title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        if self.user_title != title {
            self.user_title = title;
            cx.emit(TabEvent::TitleChanged);
            cx.emit(TabEvent::SubtitleChanged);
            cx.notify();
        }
    }

    /// Types `text` at this terminal's prompt (see `TerminalView::send_text`).
    pub fn input(&self, text: &str, enter: bool, cx: &mut Context<Self>) {
        self.view.update(cx, |v, cx| v.send_text(text, enter, cx));
    }

    /// Like [`TerminalTab::input`], for a command the app submits for an agent, the chat or a
    /// task: the history records the command it starts with `origin`.
    pub fn input_as(
        &self,
        text: &str,
        enter: bool,
        origin: term_core::CommandOrigin,
        cx: &mut Context<Self>,
    ) {
        self.view
            .update(cx, |v, cx| v.send_text_as(text, enter, origin, cx));
    }

    /// `paths` as words of a command of this terminal's shell.
    pub fn quote_paths(&self, paths: &[std::path::PathBuf], cx: &App) -> String {
        let kind = crate::drop::shell_kind(self.view.read(cx).shell_name());
        crate::drop::quote_paths(kind, paths)
    }

    /// Plain text of the output of the newest block (the command running now, or the last one),
    /// capped at `max_bytes`. `None` before the shell starts or while a full-screen app shows.
    pub fn last_block_output(&self, max_bytes: usize, cx: &App) -> Option<String> {
        let session = self.view.read(cx).session.as_ref()?;
        let last = session.blocks().last()?.id;
        session.block_output_text(last, max_bytes)
    }

    /// Id of the newest block, the baseline a task takes before it types its command.
    pub fn last_block_id(&self, cx: &App) -> Option<term_core::BlockId> {
        let session = self.view.read(cx).session.as_ref()?;
        session.blocks().last().map(|b| b.id)
    }

    /// The block `command` started: the first one after `after` that ran that line (a task may
    /// type a `cd` first, which makes a block of its own). One clone of the bounded block list.
    pub fn task_block(
        &self,
        after: Option<term_core::BlockId>,
        command: &str,
        cx: &App,
    ) -> Option<term_core::Block> {
        let session = self.view.read(cx).session.as_ref()?;
        let want = command.trim();
        session.blocks().into_iter().find(|b| {
            after.is_none_or(|a| b.id > a) && b.command.as_deref().is_some_and(|c| c.trim() == want)
        })
    }

    /// Plain text of the output of block `id`, capped at `max_bytes` (`None` while a full-screen
    /// app shows or when the block is gone).
    pub fn block_text(&self, id: term_core::BlockId, max_bytes: usize, cx: &App) -> Option<String> {
        self.view
            .read(cx)
            .session
            .as_ref()?
            .block_output_text(id, max_bytes)
    }

    /// The terminal view, to observe its output (a repaint request = new output or a block change).
    pub fn view(&self) -> &Entity<TerminalView> {
        &self.view
    }

    /// Whether the tab shows a command running now (the status the tab strip draws).
    pub fn is_working(&self) -> bool {
        self.status == Some(RowStatus::Working)
    }

    /// What was typed into a shell that has not started yet (tests).
    #[cfg(test)]
    pub(crate) fn queued_input(&self, cx: &App) -> Vec<u8> {
        self.view.read(cx).queued_input().to_vec()
    }

    /// The tab's git monitor (shared with the status bar while the tab is active).
    pub fn git(&self) -> &Entity<GitMonitor> {
        &self.git
    }

    fn set_status(&mut self, status: Option<RowStatus>, cx: &mut Context<Self>) {
        self.last_activity = Instant::now();
        if self.status != status {
            self.status = status;
            cx.emit(TabEvent::StatusChanged);
            cx.notify();
        }
    }

    /// Queues a finished block in `history_core` (never on the UI thread: `record` only sends it).
    fn record_history(&self, block: &term_core::Block, cx: &mut Context<Self>) {
        let Some(services) = cx.try_global::<Services>() else {
            return;
        };
        let Some(db) = &services.history else {
            return;
        };
        let info = self.git.read(cx).info();
        let project = info
            .map(|i| i.root.display().to_string())
            .or_else(|| block.cwd.as_ref().map(|p| p.display().to_string()));
        let tab = self.title(cx).to_string();
        let Some(row) = history_core::from_block(block, Some(&tab), project.as_deref()) else {
            return;
        };
        if let Err(e) = db.record(row) {
            log::debug!("history_core: no se pudo guardar el comando: {e}");
        }
    }

    fn on_terminal_event(&mut self, event: &TerminalEvent, cx: &mut Context<Self>) {
        match event {
            TerminalEvent::CwdChanged(cwd) => {
                self.git.update(cx, |g, cx| g.set_cwd(cwd.clone(), cx));
                cx.emit(TabEvent::TitleChanged);
                cx.notify();
            }
            TerminalEvent::CommandStarted => self.set_status(Some(RowStatus::Working), cx),
            TerminalEvent::BlockFinished(block) => {
                self.record_history(block, cx);
                if let Some(kind) = attention_kind(block) {
                    let id = format!("block-{}-{}", cx.entity_id().as_u64(), block.id.0);
                    let mut label = self.title(cx).to_string();
                    if let Some(cmd) = block.command.as_deref() {
                        let (clean, _) = term_core::redact(cmd);
                        label = format!("{label} · {}", clean.chars().take(48).collect::<String>());
                    }
                    cx.emit(TermRequest::Attention { id, label, kind });
                }
                if block.command.as_deref().is_some_and(is_git_push) {
                    cx.emit(TermRequest::PushFinished);
                }
                let policy = term_core::LongCommandPolicy::default();
                if term_core::should_notify(block, crate::notify::window_active(), &policy) {
                    crate::notify::long_command_toast(cx.entity_id().as_u64(), block);
                }
            }
            TerminalEvent::RecentCommands => cx.emit(TerminalAction::RecentCommands),
            TerminalEvent::OpenPath {
                path,
                line,
                col,
                is_dir,
            } => cx.emit(TermRequest::OpenPath {
                path: path.clone(),
                line: *line,
                col: *col,
                is_dir: *is_dir,
            }),
            TerminalEvent::RevealPath { path } => {
                cx.emit(TerminalAction::RevealPath { path: path.clone() })
            }
            TerminalEvent::SendToChat { text, cwd } => cx.emit(TerminalAction::SendToChat {
                text: text.clone(),
                cwd: cwd.clone(),
            }),
            TerminalEvent::SendToNote { text, cwd } => cx.emit(TerminalAction::SendToNote {
                text: text.clone(),
                cwd: cwd.clone(),
            }),
            TerminalEvent::ExplainWithAgent { text, cwd } => {
                cx.emit(TerminalAction::ExplainWithAgent {
                    text: text.clone(),
                    cwd: cwd.clone(),
                })
            }
            TerminalEvent::FixWithAgent { block, output } => {
                let branch = self.git.read(cx).info().map(|i| i.branch.clone());
                // Long output: the last lines and the errors of the rest (chat_core::budget).
                let output = chat_core::budget::trim_terminal_output(output).text;
                let ctx = term_core::agent_context(block, &output, branch.as_deref());
                cx.emit(TermRequest::AskAgent {
                    markdown: ctx.to_prompt_markdown(),
                    redactions: ctx.redactions,
                });
            }
            TerminalEvent::ExplainError { block, output } => {
                let info = self.git.read(cx).info().cloned();
                let branch = info.as_ref().map(|i| i.branch.clone());
                // Long output: the last lines and the errors of the rest (chat_core::budget).
                let output = chat_core::budget::trim_terminal_output(output).text;
                let known: Vec<String> = block
                    .cwd
                    .as_deref()
                    .map(secrets_core::project_vars)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(_, value)| value)
                    .collect();
                let ctx =
                    history_core::build_error_context(block, &output, branch.as_deref(), &known);
                cx.emit(TermRequest::ExplainError {
                    markdown: ctx.to_markdown(),
                    redactions: ctx.redactions,
                });
            }
            TerminalEvent::CommandFinished(code) => {
                self.git.update(cx, |g, cx| g.refresh(cx));
                let status = match code {
                    Some(c) if *c != 0 => RowStatus::Error,
                    _ => RowStatus::Done,
                };
                self.set_status(Some(status), cx);
            }
        }
    }
}

/// What a finished block means for the attention queue: a failure, or a long success.
fn attention_kind(block: &term_core::Block) -> Option<ui_review::AttentionKind> {
    match block.state {
        term_core::BlockState::Failed => Some(ui_review::AttentionKind::Failed {
            exit_code: block.exit_code.unwrap_or(-1),
        }),
        term_core::BlockState::Succeeded
            if block
                .duration
                .is_some_and(|d| d >= term_core::LongCommandPolicy::default().min_duration) =>
        {
            Some(ui_review::AttentionKind::LongCommandDone)
        }
        _ => None,
    }
}

impl EventEmitter<TabEvent> for TerminalTab {}
impl EventEmitter<TermRequest> for TerminalTab {}
impl EventEmitter<TerminalAction> for TerminalTab {}

impl TabModel for TerminalTab {
    fn title(&self, cx: &App) -> SharedString {
        title_from(self.user_title.as_deref(), self.auto_title(cx))
    }

    fn icon(&self, _cx: &App) -> TabIcon {
        TabIcon::Kind(Icon::Terminal)
    }

    fn subtitle(&self, cx: &App) -> Option<SharedString> {
        let git = self.git.read(cx);
        if let Some(info) = git.info() {
            return Some(info.branch.clone().into());
        }
        // A renamed tab still shows where it is: the folder becomes the subtitle without a branch.
        self.user_title.as_ref().and_then(|_| {
            self.view
                .read(cx)
                .cwd()
                .map(|cwd| SharedString::from(paths::tab_label(cwd)))
        })
    }

    fn status(&self, _cx: &App) -> Option<RowStatus> {
        self.status
    }

    fn last_activity(&self, _cx: &App) -> Option<Instant> {
        Some(self.last_activity)
    }

    fn cwd(&self, cx: &App) -> Option<PathBuf> {
        self.view.read(cx).cwd().map(Path::to_path_buf)
    }

    fn project_root(&self, cx: &App) -> Option<PathBuf> {
        self.git.read(cx).info().map(|i| i.root.clone())
    }

    fn content(&self, _cx: &App) -> AnyView {
        self.view.clone().into()
    }

    fn can_close(&self, _cx: &App) -> CloseCheck {
        if self.status == Some(RowStatus::Working) {
            CloseCheck::Confirm(
                "Hay un comando en ejecución. Cerrar la pestaña lo terminará.".into(),
            )
        } else {
            CloseCheck::Allow
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        // Drops the PTY session (and with it the shell and its reader threads).
        self.view.update(cx, |v, _| v.shutdown());
    }

    fn focus(&self, window: &mut Window, cx: &App) {
        self.view.read(cx).focus_handle.focus(window);
    }

    fn theme_changed(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.view.update(cx, |v, cx| v.set_theme(theme, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::{is_git_push, title_from};

    #[test]
    fn a_user_title_wins_and_empty_falls_back_to_the_automatic_one() {
        let auto = gpui::SharedString::from("selachi");
        assert_eq!(title_from(Some("build"), auto.clone()).to_string(), "build");
        assert_eq!(title_from(Some("   "), auto.clone()).to_string(), "selachi");
        assert_eq!(title_from(None, auto.clone()).to_string(), "selachi");
        assert_eq!(title_from(Some("  build  "), auto).to_string(), "build");
    }

    #[test]
    fn recognizes_pushes() {
        for yes in [
            "git push",
            "git push -u origin feat",
            "git -C ../repo push",
            "  git   push --force-with-lease",
        ] {
            assert!(is_git_push(yes), "{yes}");
        }
        for no in [
            "git status",
            "git pull",
            "echo git push",
            "gitpush",
            "",
            "git commit -m push",
        ] {
            assert!(!is_git_push(no), "{no}");
        }
    }
}
