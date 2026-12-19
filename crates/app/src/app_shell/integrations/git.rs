//! The git panel, its events, the drafting agent, terminal requests and the operations that write
//! to the git model. Moved out of `integrations.rs`.

use super::*;
use crate::app_shell::chat::Deliver;
use crate::git_monitor::GitInfo;
use crate::hint::HintAction;
use crate::terminal_tab::{TermRequest, TerminalAction};
use ui_git::{GitModel, GitPanelEvent, HistoryEvent, RepoEvent, RepoSources};
use ui_review::{AttentionItem, ReviewSource};
use ui_viewer::GitMark;

/// The file tree re-lists this long after the repository watcher last reported a change: long
/// enough to coalesce a burst of writes (an agent run, a build) into one listing.
const FILES_REFRESH_DEBOUNCE: Duration = Duration::from_millis(300);

/// The file tree's markers for the changed files of a repository (absolute paths).
fn git_marks(info: &GitInfo) -> HashMap<PathBuf, GitMark> {
    let mut out = HashMap::new();
    for f in &info.marks {
        let mark = match f.code {
            'A' | 'C' => GitMark::Added,
            'D' => GitMark::Deleted,
            '?' => GitMark::Untracked,
            '!' => GitMark::Conflict,
            _ => GitMark::Modified,
        };
        // Conflicts come first in the list and must not be overwritten by a later entry.
        out.entry(info.root.join(&f.path)).or_insert(mark);
    }
    out
}

impl AppShell {
    /// `[git] pr_status`: turns the PR / CI integration on (system `gh`) or off.
    pub(in crate::app_shell) fn apply_pr_status(&mut self, cx: &mut Context<Self>) {
        let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) else {
            return;
        };
        let on = self.config.git.pr_status;
        git.update(cx, |g, cx| {
            if on {
                g.enable_pr_status(cx);
            } else {
                g.set_pr_client(None, cx);
            }
        });
    }

    /// `[git] confirm_sensitive`: pushes the setting to the git model (startup and every config
    /// change). Destructive operations keep their confirmation either way.
    pub(in crate::app_shell) fn apply_git_confirm(&mut self, cx: &mut Context<Self>) {
        let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) else {
            return;
        };
        let confirm = self.config.git.confirm_sensitive;
        git.update(cx, |g, _| g.set_confirm_sensitive(confirm));
    }

    /// `RepoPicked`: the pick of a project folder is written to the state database (`meta`, off the
    /// UI thread). The model already keeps it for this session.
    fn save_repo_pick(&self, project: PathBuf, repo: PathBuf, cx: &mut Context<Self>) {
        let Some(db) = self.session.read(cx).db().cloned() else {
            return;
        };
        cx.background_executor()
            .spawn(async move {
                let (project, repo) = (project.to_string_lossy(), repo.to_string_lossy());
                if let Err(e) = db.set_repo_pick(&project, &repo) {
                    log::warn!("could not save the repository pick: {e}");
                }
            })
            .detach();
    }

    /// Startup: the picks of earlier sessions go back into the git model. A repository whose
    /// folder is gone is left out. The folders are checked off the UI thread.
    pub(super) fn restore_repo_picks(&self, git: Entity<GitModel>, cx: &mut Context<Self>) {
        let Some(db) = self.session.read(cx).db().cloned() else {
            return;
        };
        cx.spawn(async move |_, cx| {
            let picks = cx
                .background_executor()
                .spawn(async move {
                    db.repo_picks()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|(_, repo)| PathBuf::from(repo).exists())
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = git.update(cx, |g, cx| {
                for (project, repo) in picks {
                    g.remember_repo(PathBuf::from(project), PathBuf::from(repo), cx);
                }
            });
        })
        .detach();
    }

    /// The window gained focus: the PR / CI state refreshes when it is older than five minutes.
    pub(in crate::app_shell) fn git_window_focus(&mut self, cx: &mut Context<Self>) {
        if let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) {
            git.update(cx, |g, cx| g.on_window_focus(cx));
        }
    }

    /// Points the file tree's `M` / `A` / `?` markers at the active terminal's repository, and
    /// keeps them current while that repository's monitor reports changes.
    pub(in crate::app_shell) fn sync_git_marks(&mut self, cx: &mut Context<Self>) {
        let git = self.active_git(cx);
        // A viewer tab in front keeps the last markers (the tree still shows that project).
        let Some(git) = git else { return };
        self.marks_sub = Some(cx.observe(&git, |this, git, cx| this.feed_git_marks(&git, cx)));
        self.feed_git_marks(&git, cx);
    }

    fn active_git(&self, cx: &App) -> Option<Entity<GitMonitor>> {
        self.active_terminal().map(|t| t.read(cx).git().clone())
    }

    fn feed_git_marks(&mut self, git: &Entity<GitMonitor>, cx: &mut Context<Self>) {
        let Some(info) = git.read(cx).info().cloned() else {
            return;
        };
        let Some(services) = cx.try_global::<Services>().cloned() else {
            return;
        };
        services.files.set_git_status(git_marks(&info), cx);
        // The same watcher that reports git changes sees files appear, change or disappear (an
        // agent run, the terminal, an editor). Re-list the tree after a short debounce so it never
        // goes stale while idle: replacing the task cancels the previous timer.
        self.files_refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILES_REFRESH_DEBOUNCE).await;
            this.update(cx, |_, cx| {
                if let Some(services) = cx.try_global::<Services>().cloned() {
                    services.files.refresh(cx);
                }
            })
            .ok();
        }));
    }

    /// A git operation of the panel ended: the status bar and the tree re-read the repository.
    pub(in crate::app_shell) fn after_git_operation(&mut self, cx: &mut Context<Self>) {
        if let Some(git) = self.active_git(cx) {
            git.update(cx, |g, cx| g.refresh(cx));
        }
        if let Some(services) = cx.try_global::<Services>().cloned() {
            services.files.refresh(cx);
        }
    }

    /// "Ampliar" / "Diff completo" of a commit or comparison: a review tab, with the file selected.
    pub(super) fn on_history_event(
        &mut self,
        event: HistoryEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (source, path) = match event {
            HistoryEvent::OpenCommitDiff { root, hash, path } => {
                (ReviewSource::Commit { root, hash }, path)
            }
            HistoryEvent::OpenCompareDiff {
                root,
                base,
                target,
                mode,
                path,
            } => (
                ReviewSource::Compare {
                    root,
                    base,
                    target,
                    mode,
                },
                path,
            ),
        };
        self.open_review_source(source.clone(), window, cx);
        if let Some(path) = path {
            let tab = self.tabs.iter().find_map(|t| {
                let tab = t.handle.downcast::<ReviewTab>()?;
                (*tab.read(cx).source() == source).then_some(tab)
            });
            if let Some(tab) = tab {
                let path = path.to_string_lossy().replace('\\', "/");
                tab.update(cx, |t, cx| t.reveal_path(&path, cx));
            }
        }
    }

    /// "Git: ver historial": the git panel opens (if it is not already) on its history browser.
    /// «Liberar puerto…»: opens the procs panel on its Puertos list; nothing is terminated until a
    /// row's "Liberar" is confirmed in the panel.
    pub(super) fn open_ports_from_palette(&mut self, cx: &mut Context<Self>) {
        let Some(procs) = cx.try_global::<Services>().and_then(|s| s.procs()) else {
            return;
        };
        procs.update(cx, |m, cx| m.request_ports(cx));
        let id = PanelId::new(ui_procs::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        }
    }

    pub(super) fn open_git_history(&mut self, cx: &mut Context<Self>) {
        let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) else {
            return;
        };
        git.update(cx, |m, cx| m.request_history_view(cx));
        let id = PanelId::new(ui_git::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        }
    }

    /// "Git: repositorios": the panel opens on its list. The sources are the open projects plus the
    /// folders of `[git] repo_roots`; the list itself is read by the panel, only when it is shown.
    pub(super) fn open_git_repos(&mut self, cx: &mut Context<Self>) {
        let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) else {
            return;
        };
        let projects: Vec<PathBuf> = self.spaces.known.iter().map(|k| k.path.clone()).collect();
        let roots = self.config.git.repo_roots.clone();
        let stale_days = self.config.git.repo_stale_days;
        git.update(cx, |m, cx| {
            m.request_repos_view(RepoSources::new(projects, roots), stale_days, cx)
        });
        let id = PanelId::new(ui_git::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        }
    }

    /// A row action of the "Repositorios" view.
    pub(super) fn on_repo_event(
        &mut self,
        event: RepoEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RepoEvent::OpenProject { path } => self.add_project(path, cx),
            RepoEvent::OpenTerminal { path } => self.new_tab_in(path, window, cx),
            RepoEvent::RevealInExplorer { path } => {
                if let Err(e) = ui_viewer::reveal_in_explorer(&path, true) {
                    self.show_hint(Hint::text(format!("No se pudo abrir la carpeta: {e}")), cx);
                }
            }
        }
    }

    pub(super) fn on_git_event(
        &mut self,
        event: GitPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            GitPanelEvent::RunInTerminal { argv, cwd } => {
                self.run_in_terminal(&argv, &cwd, window, cx)
            }
            GitPanelEvent::OpenFile { path, line } => {
                self.open_viewer(path, line, false, None, window, cx)
            }
            GitPanelEvent::OpenDiff { path } => {
                self.open_viewer(path, None, true, None, window, cx)
            }
            GitPanelEvent::AskAgent { context_markdown } => {
                // Backlog A13: nothing leaves the machine without going through the redactor.
                let (clean, hidden) = term_core::redact(&context_markdown);
                // A huge diff is capped (chat_core::budget): the agent can run git diff itself.
                let clean = chat_core::budget::cap_diff(&clean, chat_core::budget::DIFF_MAX_BYTES);
                let cwd = cx
                    .try_global::<Services>()
                    .and_then(|s| s.git())
                    .and_then(|git| git.read(cx).root().map(PathBuf::from));
                self.send_to_agent(clean, hidden, cwd, window, cx);
            }
            GitPanelEvent::RepoPicked { project, path } => self.save_repo_pick(project, path, cx),
            GitPanelEvent::WorktreeSelected { path } => {
                let text = format!("Worktree {}", crate::paths::tab_label(&path));
                self.show_hint(
                    Hint::text(text).with_action("cd aquí", HintAction::Cd(path)),
                    cx,
                );
            }
            // "Mencionar en el chat" from the history: the commit lands in the composer, unsent.
            GitPanelEvent::MentionCommit {
                hash,
                summary,
                root,
            } => {
                let short = hash.get(..7).unwrap_or(&hash);
                let mention = format!("@{short} {summary}");
                self.insert_text_in_chat(&mention, Some(root), window, cx);
            }
            // "Redactar con agente" (6d.1, B3): the only moment tokens are spent. One read-only
            // turn of the user's agent; the answer fills the commit box / PR form.
            ev @ GitPanelEvent::DraftMessage { kind, .. } => {
                let prompt = ev.draft_prompt().unwrap_or_default();
                let GitPanelEvent::DraftMessage { agent, model, .. } = ev else {
                    return;
                };
                self.run_draft(kind, prompt, agent, model, cx);
            }
            GitPanelEvent::DraftAgentsWanted => self.offer_draft_agents(cx),
        }
    }

    /// The sparkle's picker opened: the installed agents and the models each one reported. Lists
    /// that are stale are refreshed in the background; reopening the menu shows them.
    fn offer_draft_agents(&mut self, cx: &mut Context<Self>) {
        let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) else {
            return;
        };
        let Some(hub) = self.chat.read(cx).hub() else {
            self.chat.update(cx, |c, cx| c.ensure(cx));
            return;
        };
        let cwd = git.read(cx).root().map(PathBuf::from);
        let agents: Vec<_> = hub
            .read(cx)
            .agents()
            .iter()
            .filter(|a| a.available)
            .map(|a| a.kind.clone())
            .collect();
        hub.update(cx, |h, cx| {
            for kind in &agents {
                h.ensure_models(kind, cwd.clone(), cx);
            }
        });
        let list = {
            let h = hub.read(cx);
            h.agents()
                .iter()
                .filter(|a| a.available)
                .map(|a| ui_git::DraftAgent {
                    key: draft_agent_key(&a.kind),
                    label: a.label.to_string(),
                    models: ui_chat::models_for(&a.kind, h.models_of(&a.kind))
                        .into_iter()
                        .map(|m| (m.id, m.label))
                        .collect(),
                })
                .collect()
        };
        git.update(cx, |g, cx| g.set_draft_agents(list, cx));
    }

    /// Runs the drafting agent off the UI thread and gives the text (or the reason it failed) back to
    /// the git model.
    fn run_draft(
        &mut self,
        kind: ui_git::DraftKind,
        prompt: String,
        picked: Option<String>,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) else {
            return;
        };
        let fail = |cx: &mut Context<Self>, msg: &str| {
            git.update(cx, |g, cx| g.fail_draft(kind, msg, cx));
        };
        let Some(hub) = self.chat.read(cx).hub() else {
            // The chat database loads in the background the first time chat is used.
            self.chat.update(cx, |c, cx| c.ensure(cx));
            fail(
                cx,
                "El chat se está iniciando; vuelve a pulsar «Redactar con agente» en un momento",
            );
            return;
        };
        let agent = {
            let h = hub.read(cx);
            // The agent picked next to the sparkle, else the one new chats start with, else the
            // first installed one.
            let chosen = picked.as_deref().and_then(|key| {
                h.agents()
                    .iter()
                    .find(|a| a.available && draft_agent_key(&a.kind) == key)
            });
            let chat_agent = h.effective_start().agent;
            chosen
                .or_else(|| {
                    h.agents()
                        .iter()
                        .find(|a| a.available && a.kind == chat_agent)
                })
                .or_else(|| h.agents().iter().find(|a| a.available))
                .or_else(|| h.agents().first())
                .map(|a| a.kind.clone())
        };
        let Some(agent) = agent else {
            fail(cx, "No hay ningún agente instalado para redactar");
            return;
        };
        let root = git
            .read(cx)
            .root()
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        // A model only belongs to the agent it was picked for.
        let model = model.filter(|_| picked.as_deref() == Some(draft_agent_key(&agent).as_str()));
        let job = cx
            .background_executor()
            .spawn(async move { crate::draft_agent::run(agent, model, root, &prompt) });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |_, cx| {
                git.update(cx, |g, cx| match res {
                    Ok(text) => g.set_draft(kind, &text, cx),
                    Err(e) => g.fail_draft(kind, &format!("No se pudo redactar: {e}"), cx),
                });
            })
            .ok();
        })
        .detach();
    }

    /// Types a confirmed git command in the active terminal (or a new one when the active tab is
    /// not a terminal). `-C` targets the panel's worktree without changing the shell's directory.
    fn run_in_terminal(
        &mut self,
        argv: &[String],
        cwd: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active_cwd(cx);
        let line = crate::palette::shell_line(&crate::palette::with_dash_c(argv, cwd, active.as_deref()));
        if self.active_terminal().is_none() {
            self.open_tab(Some(cwd.to_path_buf()), window, cx);
        }
        self.type_in_active(&line, true, cx);
    }

    /// Opens a new terminal running `claude`, with the (already redacted) context copied to the
    /// clipboard: until the chat exists, the user pastes it in.
    pub(super) fn send_to_agent(
        &mut self,
        markdown: String,
        redactions: usize,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(markdown));
        let cwd = cwd.or_else(|| self.active_cwd(cx));
        self.open_tab(cwd, window, cx);
        self.type_in_active_as("claude", true, term_core::CommandOrigin::Agent, cx);
        let secrets = if redactions > 0 {
            format!(" ({})", crate::block_ui::secrets_hint(redactions))
        } else {
            String::new()
        };
        self.show_hint(
            Hint::text(format!(
                "Contexto copiado{secrets} · pégalo en el agente con Ctrl+V"
            )),
            cx,
        );
    }

    pub(in crate::app_shell) fn on_term_request(
        &mut self,
        tab: TabId,
        req: TermRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match req {
            TermRequest::OpenPath {
                path, line, is_dir, ..
            } => {
                if is_dir {
                    if let Some(t) = self
                        .slot(tab)
                        .and_then(|s| s.handle.downcast::<TerminalTab>())
                    {
                        let line = crate::palette::cd_line(&path);
                        t.update(cx, |t, cx| t.input(&line, true, cx));
                    }
                } else {
                    self.open_viewer(path, line.map(|l| l as usize), false, None, window, cx);
                }
            }
            TermRequest::PushFinished => {
                if let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) {
                    git.update(cx, |g, cx| g.notify_push_finished(cx));
                }
            }
            TermRequest::Attention { id, label, kind } => {
                // Nothing to flag when the user is looking at that tab right now.
                if self.active_id() == Some(tab) && notify::window_active() {
                    return;
                }
                let Some(attention) = cx.try_global::<Services>().and_then(|s| s.attention())
                else {
                    return;
                };
                let item = AttentionItem {
                    id: id.into(),
                    owner_label: label.into(),
                    agent: None,
                    kind,
                    since: Instant::now(),
                    focus_target: FocusTarget::new(tab.as_u64().to_string()),
                };
                attention.update(cx, |m, cx| m.upsert(item, cx));
            }
            TermRequest::AskAgent {
                markdown,
                redactions,
            } => {
                let cwd = self.slot(tab).and_then(|s| s.handle.info(cx).cwd);
                self.send_to_agent(markdown, redactions, cwd, window, cx);
            }
            TermRequest::ExplainError {
                markdown,
                redactions,
            } => {
                let info = self.slot(tab).map(|s| s.handle.info(cx));
                let cwd = info.as_ref().and_then(|i| i.cwd.clone());
                let project = info
                    .as_ref()
                    .and_then(|i| i.project_root.clone().or_else(|| i.cwd.clone()));
                let intent = crate::chat_host::ChatIntent::ExplainError {
                    project,
                    markdown: markdown.clone(),
                };
                if self.chat.read(cx).hub().is_some() {
                    self.run_chat_intent(intent, window, cx);
                    self.show_hint(
                        Hint::text("El chat abre el error con la salida recortada"),
                        cx,
                    );
                } else if self.chat.update(cx, |c, cx| c.queue(intent, cx)) {
                    self.show_hint(Hint::text("Abriendo el chat con el error…"), cx);
                } else {
                    self.send_to_agent(markdown, redactions, cwd, window, cx);
                }
            }
        }
    }

    /// A selection or a block of a terminal was sent out: to the chat (as a code block), to a
    /// note, to an agent ("explicar") or to the file tree (a revealed path).
    pub(in crate::app_shell) fn on_terminal_action(
        &mut self,
        action: TerminalAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TerminalAction::RevealPath { path } => self.reveal_in_tree(&path, window, cx),
            TerminalAction::SendToChat { text, cwd } => {
                let block = format!("```\n{text}\n```\n\n");
                self.insert_text_in_chat(&block, cwd, window, cx);
            }
            TerminalAction::SendToNote { text, cwd } => {
                let cwd = cwd
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ".".into());
                self.deliver_text(
                    Deliver::Note(notes_core::NoteSource::terminal(cwd)),
                    &text,
                    None,
                    window,
                    cx,
                );
            }
            TerminalAction::RecentCommands => self.open_history_browser(window, cx),
            TerminalAction::ExplainWithAgent { text, cwd } => {
                let intent = crate::chat_host::ChatIntent::ExplainError {
                    project: cwd,
                    markdown: text,
                };
                self.run_chat_intent(intent, window, cx);
            }
        }
    }
}

/// Stable key of an agent in the sparkle's picker (`claude`, `codex`, `opencode`, the ACP command).
fn draft_agent_key(kind: &agents_driver::AgentKind) -> String {
    match kind {
        agents_driver::AgentKind::Acp { command } => command.clone(),
        agents_driver::AgentKind::ClaudeCode => "claude".into(),
        agents_driver::AgentKind::Codex => "codex".into(),
        agents_driver::AgentKind::OpenCode => "opencode".into(),
    }
}
