//! What the shell does for the panels and services around it: the git panel, the file tree and
//! viewer tabs, the review tab, terminal requests, the attention queue, the inline hint, the
//! command palette, the settings tab and the first-run wizard.

use super::chat::Deliver;
use super::*;
use crate::git_monitor::GitInfo;
use crate::hint::HintAction;
use crate::settings_tab::SettingsTab;
use crate::terminal_tab::{TermRequest, TerminalAction};
use crate::viewer_host;
use ui_git::{GitModel, GitPanelEvent, HistoryEvent, OpFinished, RepoEvent, RepoSources};
use ui_review::{AttentionItem, ReviewEvent, ReviewSource};
use ui_search::SearchProvider as ProjectSearchProvider;
use ui_viewer::{GitMark, ViewerConfig};

/// The `search` panel provider, kept alive so every «Buscar en el proyecto» goes to the same panel
/// (and so a `SearchText` can seed its query before the first build).
struct SearchUi {
    provider: ProjectSearchProvider,
}

impl gpui::Global for SearchUi {}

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
    pub(super) fn settings_view(&self) -> Option<Entity<ui_settings::SettingsView>> {
        self.modes.settings.as_ref().map(|(v, _)| v.clone())
    }

    pub(super) fn onboarding_view(&self) -> Option<Entity<ui_onboarding::OnboardingView>> {
        self.modes.onboarding.as_ref().map(|(v, _)| v.clone())
    }

    /// Wires the git panel, the file tree and the grammar plugins to the shell. Nothing here reads
    /// a repository or a folder: the panels do that when they are first shown.
    pub(super) fn mount_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.init_panels_picker(window, cx);
        self.mount_notes(window, cx);
        let Some(services) = cx.try_global::<Services>().cloned() else {
            return;
        };
        // Closed tabs keep their job until it is empty (orphans); the process model notifies on job
        // events, which is when to check. Only when the procs panel is on.
        if let Some(procs) = services.procs() {
            self._subs
                .push(cx.observe(&procs, |this, _, cx| this.prune_closed_owners(cx)));
        }
        // Git panel: its events and the end of its operations (only when the panel is on).
        if let Some(git) = services.git() {
            self._subs.push(cx.subscribe_in(
                &git,
                window,
                |this, _, ev: &GitPanelEvent, window, cx| {
                    this.on_git_event(ev.clone(), window, cx);
                },
            ));
            self._subs.push(
                cx.subscribe_in(&git, window, |this, _, _: &OpFinished, _, cx| {
                    this.after_git_operation(cx);
                }),
            );
            self.restore_repo_picks(git.clone(), cx);
            // History: a commit or comparison diff opens in a review tab.
            self._subs.push(cx.subscribe_in(
                &git,
                window,
                |this, _, ev: &HistoryEvent, window, cx| {
                    this.on_history_event(ev.clone(), window, cx);
                },
            ));
            // "Repositorios": the row actions of the list are host work (projects, terminals,
            // explorer).
            self._subs.push(cx.subscribe_in(
                &git,
                window,
                |this, _, ev: &RepoEvent, window, cx| {
                    this.on_repo_event(ev.clone(), window, cx);
                },
            ));
        }
        // Attention queue: a click on an item brings its tab forward.
        if let Some(attention) = services.attention() {
            self._subs.push(cx.subscribe_in(
                &attention,
                window,
                |this, _, ev: &AttentionEvent, window, cx| match ev {
                    AttentionEvent::Jump(target) => this.focus_attention_target(target, window, cx),
                    AttentionEvent::Dismiss(_) | AttentionEvent::Changed { .. } => this.refresh(cx),
                },
            ));
            // Status bar badge: shows the count, opens the attention panel.
            let weak = cx.weak_entity();
            self.status.update(cx, |s, cx| {
                s.set_attention(
                    attention,
                    move |_, cx| {
                        weak.update(cx, |shell, cx| {
                            shell.toggle_right_panel(
                                PanelId::new(ui_review::ATTENTION_PANEL_ID),
                                cx,
                            );
                        })
                        .ok();
                    },
                    cx,
                );
            });
        }
        // PR / CI of the current branch (backlog B1): the pill follows the git model; the model
        // only talks to `gh` once it is enabled, and never in the background.
        if let Some(git) = services.git() {
            self.status.update(cx, |s, cx| s.set_pr_model(git, cx));
        }
        self.apply_pr_status(cx);
        self.apply_git_confirm(cx);
        // File tree: events come through a channel because the provider is built before the shell.
        if let Some(mut rx) = services.viewer_events.borrow_mut().take() {
            self.tasks.viewer = Some(cx.spawn_in(window, async move |this, cx| {
                while let Some(ev) = rx.next().await {
                    if this
                        .update_in(cx, |shell, window, cx| {
                            shell.on_viewer_event(ev, window, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        // Grammar plugins: scanned off the UI thread; documents opened before it ends are plain.
        self.tasks.grammar = Some(cx.spawn(async move |this, cx| {
            let ids = cx
                .background_executor()
                .spawn(async { viewer_host::init_grammars() })
                .await;
            this.update(cx, |shell, cx| {
                shell.grammars = ids;
                shell.update_doctor_stats(cx);
            })
            .ok();
        }));
        self.sync_git_marks(cx);
    }

    // ------------------------------------------------------------------------------------
    // Git panel, file viewer, terminal requests
    // ------------------------------------------------------------------------------------

    /// `[git] pr_status`: turns the PR / CI integration on (system `gh`) or off.
    pub(super) fn apply_pr_status(&mut self, cx: &mut Context<Self>) {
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
    pub(super) fn apply_git_confirm(&mut self, cx: &mut Context<Self>) {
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
    fn restore_repo_picks(&self, git: Entity<GitModel>, cx: &mut Context<Self>) {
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
    pub(super) fn git_window_focus(&mut self, cx: &mut Context<Self>) {
        if let Some(git) = cx.try_global::<Services>().and_then(|s| s.git()) {
            git.update(cx, |g, cx| g.on_window_focus(cx));
        }
    }

    /// The user is looking at the active tab: whatever it had in the attention queue is seen.
    pub(super) fn clear_attention_of_active(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active_id() else { return };
        if let Some(attention) = cx.try_global::<Services>().and_then(|s| s.attention()) {
            let target = FocusTarget::new(id.as_u64().to_string());
            attention.update(cx, |m, cx| m.remove_target(&target, cx));
        }
    }

    fn focus_attention_target(
        &mut self,
        target: &FocusTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.activate_window();
        if let Some(id) = self
            .tab_ids()
            .into_iter()
            .find(|id| id.as_u64().to_string() == target.0.as_ref())
        {
            self.select_tab(id, window, cx);
        }
    }

    /// Ctrl+Shift+A: jump to the next thing that needs attention.
    pub(super) fn next_attention(&mut self, cx: &mut Context<Self>) {
        if let Some(attention) = cx.try_global::<Services>().and_then(|s| s.attention()) {
            attention.update(cx, |m, cx| {
                m.jump_next(cx);
            });
        }
    }

    /// Opens a review tab (diff with line notes) of the active tab's project, or brings the one
    /// that already shows it forward.
    pub(super) fn open_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.active_info(cx);
        let Some(root) = info
            .as_ref()
            .and_then(|i| i.project_root.clone().or_else(|| i.cwd.clone()))
        else {
            self.show_hint(Hint::text("No hay un proyecto abierto que revisar"), cx);
            return;
        };
        self.open_review_source(ReviewSource::Worktree { root }, window, cx);
    }

    /// Opens a review tab of `source` (or brings the one that already shows it forward). The
    /// subagent map uses it with `SinceCheckpoint` over a run's worktree.
    pub(super) fn open_review_source(
        &mut self,
        source: ReviewSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.tabs.iter().find_map(|t| {
            let tab = t.handle.downcast::<ReviewTab>()?;
            (*tab.read(cx).source() == source).then(|| t.handle.id())
        });
        if let Some(id) = existing {
            self.select_tab(id, window, cx);
            return;
        }
        let theme = self.theme;
        let entity = cx.new(|cx| ReviewTab::new(source, theme, cx));
        let handle = TabHandle::new(entity.clone());
        let tab_id = handle.id();
        let events = cx.subscribe_in(
            &entity,
            window,
            move |this, tab, ev: &ReviewEvent, window, cx| match ev {
                ReviewEvent::SendToAgent { markdown, notes } => {
                    // The notes go through the redactor like any other context sent to an agent.
                    let (clean, hidden) = term_core::redact(markdown);
                    let cwd = tab.read(cx).source().root().to_path_buf();
                    let ids: Vec<_> = notes.iter().map(|n| n.id).collect();
                    this.send_to_agent(clean, hidden, Some(cwd), window, cx);
                    let view = tab.read(cx).view().clone();
                    view.update(cx, |v, cx| v.mark_sent(&ids, cx));
                }
                ReviewEvent::NotesChanged { .. } => {}
            },
        );
        self.push_tab(handle, vec![events], cx);
        self.show_new_tab(tab_id, window, cx);
    }

    /// Points the file tree's `M` / `A` / `?` markers at the active terminal's repository, and
    /// keeps them current while that repository's monitor reports changes.
    pub(super) fn sync_git_marks(&mut self, cx: &mut Context<Self>) {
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
    pub(super) fn after_git_operation(&mut self, cx: &mut Context<Self>) {
        if let Some(git) = self.active_git(cx) {
            git.update(cx, |g, cx| g.refresh(cx));
        }
        if let Some(services) = cx.try_global::<Services>().cloned() {
            services.files.refresh(cx);
        }
    }

    /// "Ampliar" / "Diff completo" of a commit or comparison: a review tab, with the file selected.
    fn on_history_event(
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
    fn on_repo_event(&mut self, event: RepoEvent, window: &mut Window, cx: &mut Context<Self>) {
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

    fn on_git_event(&mut self, event: GitPanelEvent, window: &mut Window, cx: &mut Context<Self>) {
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
                self.run_draft(kind, prompt, cx);
            }
        }
    }

    /// Runs the drafting agent off the UI thread and gives the text (or the reason it failed) back to
    /// the git model.
    fn run_draft(&mut self, kind: ui_git::DraftKind, prompt: String, cx: &mut Context<Self>) {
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
        let (store, agent) = {
            let h = hub.read(cx);
            let agent = h
                .agents()
                .iter()
                .find(|a| a.available)
                .or_else(|| h.agents().first())
                .map(|a| a.kind.clone());
            (h.store().clone(), agent)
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
        let job = cx
            .background_executor()
            .spawn(async move { crate::draft_agent::run(&store, agent, root, &prompt) });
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
        let line = palette::shell_line(&palette::with_dash_c(argv, cwd, active.as_deref()));
        if self.active_terminal().is_none() {
            self.open_tab(Some(cwd.to_path_buf()), window, cx);
        }
        self.type_in_active(&line, true, cx);
    }

    pub(super) fn active_terminal(&self) -> Option<Entity<TerminalTab>> {
        self.active_id()
            .and_then(|id| self.slot(id))
            .and_then(|s| s.handle.downcast::<TerminalTab>())
    }

    /// Opens a new terminal running `claude`, with the (already redacted) context copied to the
    /// clipboard: until the chat exists, the user pastes it in.
    fn send_to_agent(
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

    pub(super) fn on_term_request(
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
                        let line = palette::cd_line(&path);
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
    pub(super) fn on_terminal_action(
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

    fn on_viewer_event(&mut self, event: ViewerEvent, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn send_path_to_agent(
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
    pub(super) fn open_viewer(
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
    pub(super) fn open_viewer_as(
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
    pub(super) fn viewer_drop_zone(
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

    // ------------------------------------------------------------------------------------
    // Inline hint
    // ------------------------------------------------------------------------------------

    /// Shows `hint` above the status bar for a few seconds (replacing the previous one).
    pub(super) fn show_hint(&mut self, hint: Hint, cx: &mut Context<Self>) {
        self.prompts.hint = Some(hint);
        // Replacing the task restarts the one-shot timer.
        self.prompts.hint_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HINT_FOR).await;
            this.update(cx, |shell, cx| {
                shell.prompts.hint = None;
                shell.prompts.hint_task = None;
                shell.refresh(cx);
            })
            .ok();
        }));
        self.refresh(cx);
    }

    pub(super) fn dismiss_hint(&mut self, cx: &mut Context<Self>) {
        if self.prompts.hint.take().is_some() {
            self.prompts.hint_task = None;
            self.refresh(cx);
        }
    }

    pub(super) fn run_hint_action(
        &mut self,
        action: HintAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            HintAction::Cd(dir) => self.type_in_active(&palette::cd_line(&dir), true, cx),
            HintAction::StopThreadProcs(owner) => self.stop_thread_procs(owner, cx),
            HintAction::OpenSchedules => self.open_schedule_list(window, cx),
            HintAction::SendExpiredSchedules => self.send_expired_schedules(cx),
            HintAction::DiscardExpiredSchedules => self.discard_expired_schedules(cx),
            HintAction::CompleteTask { note, line } => self.complete_note_task(note, line, cx),
        }
        self.dismiss_hint(cx);
    }

    // ------------------------------------------------------------------------------------
    // Command palette
    // ------------------------------------------------------------------------------------

    pub(super) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.active_info(cx);
        let ctx = ui_palette::OpenContext {
            cwd: info.as_ref().and_then(|i| i.cwd.clone()),
            project_root: info.and_then(|i| i.project_root),
            tabs: self.infos(cx),
            active_tab: self.active_id(),
            initial: String::new(),
        };
        self.palette.update(cx, |p, cx| p.toggle(ctx, window, cx));
    }

    /// Types `text` in the active terminal.
    pub(super) fn type_in_active(&mut self, text: &str, enter: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_terminal() {
            tab.update(cx, |t, cx| t.input(text, enter, cx));
        }
    }

    /// Like [`Self::type_in_active`], for a command an agent, the chat or a task submits: with
    /// `enter`, the command it starts is recorded in the history as `origin`'s, not the user's.
    pub(super) fn type_in_active_as(
        &mut self,
        text: &str,
        enter: bool,
        origin: term_core::CommandOrigin,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_terminal() {
            tab.update(cx, |t, cx| t.input_as(text, enter, origin, cx));
        }
    }

    /// "Entorno: revisar .env": shows the environment panel (opens the right panel if it is not shown).
    pub(super) fn open_env_panel(&mut self, cx: &mut Context<Self>) {
        let id = PanelId::new(ui_env::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        }
    }

    /// "API: ejecutar petición…": runs the request under the active viewer's line (or the first
    /// request of an `.http` / `.rest` file shown as source) in the API Runner panel.
    pub(super) fn open_http_from_palette(&mut self, cx: &mut Context<Self>) {
        let viewer = self
            .active_id()
            .and_then(|tab| self.slot(tab))
            .and_then(|s| s.handle.downcast::<ViewerTab>());
        let Some(viewer) = viewer else {
            self.show_hint(Hint::text("La pestaña activa no es un archivo"), cx);
            return;
        };
        let (path, line) = {
            let tab = viewer.read(cx);
            let path = tab.path().to_path_buf();
            let line = tab.viewer().read(cx).top_line();
            (path, line)
        };
        if !ui_http::is_http_path(&path) {
            self.show_hint(Hint::text("El archivo activo no es .http ni .rest"), cx);
            return;
        }
        ui_http::launch(cx, path, line);
        let id = PanelId::new(ui_http::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        } else {
            // Already on screen: repaint it so its next render picks up the pending run.
            self.refresh(cx);
        }
    }

    /// "Probar en API" on a chat code block: the block is parsed (`curl` or `.http`) and loaded in
    /// the API Runner as an in-memory draft, ready for "Ejecutar". Nothing is written or sent.
    pub(super) fn open_in_api(
        &mut self,
        text: &str,
        kind: ui_chat::ApiRequestKind,
        cx: &mut Context<Self>,
    ) {
        let http_block = matches!(kind, ui_chat::ApiRequestKind::Http);
        if !ui_http::load_scratch_text(cx, text, http_block) {
            self.show_hint(Hint::text("No se pudo leer la petición del bloque"), cx);
            return;
        }
        let id = PanelId::new(ui_http::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        } else {
            // Already on screen: repaint it so its next render picks up the draft.
            self.refresh(cx);
        }
    }

    /// "Buscar en el proyecto" (palette, Ctrl+Shift+F, or `ViewerEvent::SearchText`): shows the
    /// `search` panel and, when `text` is not empty, puts it in its query box. The provider is
    /// registered lazily the first time so the panel exists even though `main.rs` predates it.
    pub(crate) fn open_project_search(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.try_global::<PanelRegistry>().is_none() {
            self.show_hint(Hint::text("Los paneles no están montados todavía"), cx);
            return;
        }
        let provider = match cx.try_global::<SearchUi>() {
            Some(ui) => ui.provider.clone(),
            None => {
                let (tx, mut rx) = futures::channel::mpsc::unbounded();
                let provider = ProjectSearchProvider::new().on_event(move |ev, _| {
                    let _ = tx.unbounded_send(ev.clone());
                });
                cx.update_global::<PanelRegistry, _>(|registry, _| {
                    registry.register(provider.clone());
                });
                cx.set_global(SearchUi {
                    provider: provider.clone(),
                });
                // The panel's events (open a file at a line, mention in the chat) go through the
                // same handler the tree and the viewer use.
                cx.spawn_in(window, async move |this, cx| {
                    while let Some(ev) = rx.next().await {
                        if this
                            .update_in(cx, |shell, window, cx| {
                                shell.on_viewer_event(ev, window, cx)
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                provider
            }
        };
        if !text.trim().is_empty() {
            provider.set_query(text, cx);
        }
        self.show_panel(PanelId::new(ui_viewer::SEARCH_PANEL_ID), window, cx);
    }

    /// Handles what the palette picked (it emits and closes; focus is already back on the terminal).
    pub(super) fn on_palette(
        &mut self,
        event: ui_palette::PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_palette::PaletteEvent as E;
        match event {
            E::RunCommand { line, cwd, new_tab } => {
                if new_tab {
                    self.open_tab(cwd, window, cx);
                } else if let Some(dir) = cwd.filter(|d| Some(d) != self.active_cwd(cx).as_ref()) {
                    self.type_in_active(&palette::cd_line(&dir), true, cx);
                }
                self.type_in_active(&line, true, cx);
            }
            E::InsertText(text) => self.type_in_active(&text, false, cx),
            E::OpenPath { path, new_tab } => {
                if new_tab {
                    self.open_tab(Some(path), window, cx);
                } else {
                    self.type_in_active(&palette::cd_line(&path), true, cx);
                }
            }
            E::FocusTab(id) => self.select_tab(id, window, cx),
            E::ApplyPreset(preset) => {
                let mut layout = self.config.layout.clone();
                layout.select_preset(preset);
                self.set_layout_config(layout, true, cx);
            }
            E::GitAction(action) => {
                // The command is typed where the user can see it. Sensitive ones (commit, push,
                // pull, switch...) are left at the prompt without Enter: pressing it is the
                // confirmation.
                let line = palette::shell_line(&action.argv());
                let sensitive = action.is_sensitive();
                self.type_in_active(&line, !sensitive, cx);
            }
            E::Action(id) => self.run_action(id.as_ref(), window, cx),
            E::Closed => {
                // File mode (Ctrl+P) took the `>` scope over: put the host actions, git commands
                // and presets back so every later palette opening is normal again.
                self.restore_palette_sources_if_file_mode(cx);
                // The palette closes right after an action that opened a menu or a dialog: those
                // keep the focus they just took. The same goes for a panel: "Panel: …" focuses its
                // zone, and stealing it back to the terminal would undo that.
                if self.projects.overlay_open()
                    || self.prompts.new_tab_menu
                    || self.current_zone(window, cx) == Zone::Right
                {
                    return;
                }
                // Focus went back to what had it; make sure that is the terminal.
                if let Some(slot) = self.active_id().and_then(|id| self.slot(id)) {
                    slot.handle.focus(window, cx);
                }
            }
        }
    }

    /// "Archivo activo: …" from the palette: the file of the active viewer tab, through the shell.
    fn run_active_file_action(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(action) = ui_viewer::OpenAction::ALL
            .into_iter()
            .find(|a| id == format!("{}{}", action_id::FILE_PREFIX, a.id()))
        else {
            return;
        };
        let viewer = self
            .active_id()
            .and_then(|tab| self.slot(tab))
            .and_then(|s| s.handle.downcast::<ViewerTab>());
        let Some(viewer) = viewer else {
            self.show_hint(Hint::text("La pestaña activa no es un archivo"), cx);
            return;
        };
        let (path, theme) = {
            let tab = viewer.read(cx);
            (tab.path().to_path_buf(), tab.viewer().read(cx).theme())
        };
        if let Err(message) = ui_viewer::open_in_shell(action, &path, &theme) {
            self.show_hint(Hint::text(message), cx);
        }
    }

    fn run_action(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            action_id::TAB_NEW => self.open_new_tab_menu(window, cx),
            action_id::TAB_NEW_TERMINAL => self.new_tab_here(window, cx),
            action_id::CHAT_NEW => {
                let project = self.new_chat_project(cx);
                self.new_chat_tab(project, window, cx);
            }
            action_id::PROJECT_ADD => self.open_add_project_menu(None, window, cx),
            action_id::TAB_CLOSE => {
                if let Some(t) = self.active_id() {
                    self.request_close(t, window, cx);
                }
            }
            action_id::TAB_NEXT | action_id::TAB_PREV => {
                // From the palette nobody holds Ctrl: one step, then the walk is over.
                let dir = if id == action_id::TAB_NEXT { 1 } else { -1 };
                self.mru_step(dir, window, cx);
                self.end_mru_walk();
            }
            action_id::TAB_ORDER_NEXT => self.cycle_tab(1, window, cx),
            action_id::TAB_ORDER_PREV => self.cycle_tab(-1, window, cx),
            action_id::TAB_PIN => self.pin_active(cx),
            action_id::TAB_CLOSE_OTHERS => {
                self.close_scope_of_active(crate::tab_state::CloseScope::Others, window, cx)
            }
            action_id::TAB_CLOSE_RIGHT => {
                self.close_scope_of_active(crate::tab_state::CloseScope::Right, window, cx)
            }
            action_id::TAB_CLOSE_PROJECT => {
                self.close_scope_of_active(crate::tab_state::CloseScope::Project, window, cx)
            }
            action_id::TAB_LIST => self.show_all_tabs(window, cx),
            action_id::TAB_RENAME => self.begin_rename_active(window, cx),
            action_id::CHAT_DOCK_RIGHT => self.dock_active_chat(dock::DockPlace::Right, window, cx),
            action_id::CHAT_DOCK_BOTTOM => {
                self.dock_active_chat(dock::DockPlace::Bottom, window, cx)
            }
            action_id::CHAT_UNDOCK => self.undock_chat(true, window, cx),
            action_id::LAYOUT_TOGGLE => {
                if self.config.panel_enabled(panel_ids::LAYOUT) {
                    self.toggle_layout_panel(window, cx);
                }
            }
            action_id::THEME_TOGGLE => self.toggle_theme(&ToggleTheme, window, cx),
            id if id.starts_with(action_id::FILE_PREFIX) => self.run_active_file_action(id, cx),
            action_id::FULLSCREEN => window.toggle_fullscreen(),
            action_id::REVIEW_OPEN => {
                if self.config.panel_enabled(panel_ids::REVIEW) {
                    self.open_review(window, cx);
                }
            }
            action_id::ATTENTION_NEXT => {
                if self.config.panel_enabled(panel_ids::ATTENTION) {
                    self.next_attention(cx);
                }
            }
            action_id::SETTINGS_OPEN => self.open_settings(window, cx),
            action_id::CLAUDE_ACCOUNT_NEXT => self.cycle_claude_account(cx),
            action_id::SIDEBAR_TOGGLE => self.toggle_sidebar_collapsed(cx),
            action_id::AGENTMAP_OPEN => {
                if self.config.panel_enabled(panel_ids::AGENTMAP) {
                    self.open_agentmap_from_palette(cx);
                }
            }
            action_id::AGENTMAP_CLEANUP => {
                if self.config.panel_enabled(panel_ids::AGENTMAP) {
                    self.agentmap_cleanup(cx);
                }
            }
            action_id::TEAM_SEND => self.ask_team_picker(window, cx),
            action_id::SCHEDULE_TERMINAL => self.open_schedule_terminal(window, cx),
            action_id::SCHEDULE_LIST => self.open_schedule_list(window, cx),
            action_id::HISTORY_OPEN | action_id::TERMINAL_RECENT => {
                self.open_history_browser(window, cx)
            }
            action_id::GIT_HISTORY => {
                if self.config.panel_enabled(panel_ids::GIT) {
                    self.open_git_history(cx);
                }
            }
            action_id::GIT_REPOS => {
                if self.config.panel_enabled(panel_ids::GIT) {
                    self.open_git_repos(cx);
                }
            }
            action_id::PORT_FREE => {
                if self.config.panel_enabled(panel_ids::PROCS) {
                    self.open_ports_from_palette(cx);
                }
            }
            action_id::ENV_REVIEW => {
                if self.config.panel_enabled(panel_ids::ENV) {
                    self.open_env_panel(cx);
                }
            }
            action_id::LAUNCHER_OPEN => {
                if self.config.panel_enabled(panel_ids::LAUNCHER) {
                    self.show_panel(PanelId::new(panel_ids::LAUNCHER), window, cx);
                }
            }
            action_id::LAUNCHER_PICK => {
                if self.config.panel_enabled(panel_ids::LAUNCHER) {
                    self.open_launcher_picker(window, cx);
                }
            }
            action_id::HTTP_RUN => self.open_http_from_palette(cx),
            action_id::SEARCH_PROJECT => {
                self.open_project_search(String::new(), window, cx);
            }
            other => {
                if other == ui_notes::ACTION_QUICK {
                    self.quick_note(cx);
                } else if let Some(text) = other.strip_prefix(ui_notes::CAPTURE_PREFIX) {
                    self.capture_note(text, cx);
                } else if let Some(team) = other.strip_prefix(super::teams::TEAM_RUN_PREFIX) {
                    self.send_to_team(team.to_string(), cx);
                } else if let Some(id) = other.strip_prefix(action_id::LAUNCHER_RUN_PREFIX) {
                    self.run_launcher_by_id(id, window, cx);
                } else if let Some(panel) = other.strip_prefix(action_id::PANEL_PREFIX) {
                    // From the palette a panel is *shown*: if it is already open it is focused,
                    // never toggled closed.
                    self.show_panel(PanelId::new(panel), window, cx);
                } else if let Some(target) = other.strip_prefix(action_id::QUICK_OPEN_PREFIX) {
                    // Quick open (Ctrl+P): Enter opens the file in the viewer, Ctrl+Enter in the
                    // external editor. One line: the rest lives in `app_shell::quick_open`.
                    self.open_quick_open_target(target, window, cx);
                } else {
                    log::warn!("unknown palette action {other}");
                }
            }
        }
    }

    // ------------------------------------------------------------------------------------
    // Settings and the first-run wizard
    // ------------------------------------------------------------------------------------

    /// Opens the settings tab (creating the view the first time), or brings it forward.
    /// "Administrar cuentas…" of the status bar pill: Ajustes on the Agentes page.
    pub(super) fn manage_claude_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
        if let Some(view) = self.settings_view() {
            view.update(cx, |v, cx| v.set_section(ui_settings::Section::Agents, cx));
        }
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modes.onboarding.is_some() {
            return;
        }
        let existing = self
            .tabs
            .iter()
            .find(|t| t.handle.downcast::<SettingsTab>().is_some())
            .map(|t| t.handle.id());
        if let Some(id) = existing {
            self.select_tab(id, window, cx);
            return;
        }
        let view = self.ensure_settings(window, cx);
        // The settings live in the main zone: they get that zone's real width class.
        let class = self.main_class();
        self.host.main_class = class;
        let ctx = self.main_ctx(class, cx);
        let Some(provider) = cx
            .try_global::<PanelRegistry>()
            .and_then(|r| r.get(&PanelId::new(ui_settings::PANEL_ID)))
        else {
            return;
        };
        let content = provider.build(ctx, window, cx);
        let entity = cx.new(|_| SettingsTab::new(view, content));
        let handle = TabHandle::new(entity);
        let id = handle.id();
        self.push_tab(handle, Vec::new(), cx);
        self.show_new_tab(id, window, cx);
    }

    /// Mounts the settings: its view, the `settings` panel provider and the event wiring.
    pub(super) fn ensure_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ui_settings::SettingsView> {
        if let Some(v) = self.settings_view() {
            return v;
        }
        let path = store::paths::config_path().unwrap_or_default();
        let mut options = ui_settings::SettingsOptions::new(path, env!("CARGO_PKG_VERSION"));
        // "Registrar en Claude Code / Antigravity" points the MCP clients at the CLI next to us.
        options.agent_exe = crate::cli::agent_exe().ok().filter(|p| p.is_file());
        let view = ui_settings::settings_view((*self.config).clone(), self.theme, options, cx);
        let status = self.update_status_for_settings(cx);
        view.update(cx, |s, cx| s.set_update_status(status, cx));
        // the starter roles and teams of Agentes -> Equipos, as the harness renders them
        view.update(cx, |s, cx| {
            s.set_team_starters(super::teams::team_starters(), cx)
        });
        let provider = ui_settings::SettingsPanelProvider::new(view.clone());
        cx.update_global::<PanelRegistry, _>(|registry, _| registry.register(provider));
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, ev: &ui_settings::SettingsEvent, window, cx| {
                this.on_settings_event(ev.clone(), window, cx);
            },
        );
        self.modes.settings = Some((view.clone(), sub));
        view
    }

    fn on_settings_event(
        &mut self,
        event: ui_settings::SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_settings::SettingsEvent as E;
        match event {
            E::ConfigChanged(config) => self.adopt_config(config, cx),
            E::OpenLayoutPanel => {
                if self.layout_panel.is_none() {
                    self.toggle_layout_panel(window, cx);
                }
            }
            E::RerunOnboarding => self.start_onboarding(window, cx),
            E::LoginClaudeAccount { id } => self.login_claude_account(&id, window, cx),
            E::PluginInstalled { id, restart } => {
                let tail = if restart {
                    " (se activa al reiniciar)"
                } else {
                    ""
                };
                self.show_hint(Hint::text(format!("Plugin {id} instalado{tail}")), cx);
            }
            E::PluginRemoved { id, restart } => {
                let tail = if restart {
                    " (se quita al reiniciar)"
                } else {
                    ""
                };
                self.show_hint(Hint::text(format!("Plugin {id} quitado{tail}")), cx);
            }
            E::SaveFailed(msg) => self.show_hint(
                Hint::text(format!("No se pudo guardar config.toml: {msg}")),
                cx,
            ),
            E::CheckUpdates => self.check_updates_now(cx),
            E::InstallUpdate => self.install_update_now(cx),
            E::RestartRequested => self.restart_now(cx),
            E::OpenFile(path) => self.open_viewer_as(path, None, false, None, true, window, cx),
            E::InstallProfiles { pack } => self.install_profile_pack(pack, cx),
            E::Saved | E::InstallGrammar { .. } => {}
        }
    }

    /// Ajustes › Perfiles › «Instalar perfiles…»: the starters of `pack` that are missing from the
    /// global profiles folder (an existing file is never overwritten), off the UI thread.
    fn install_profile_pack(&mut self, pack: String, cx: &mut Context<Self>) {
        use agent_harness::profiles::templates::{Pack, install_missing};
        let Some(dir) = super::delegation::data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let pack = Pack::parse(&pack)?;
            install_missing(&store::paths::agent_profiles_dir_in(&dir), pack)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| {
                let text = match res {
                    Ok(0) => "Esos perfiles ya estaban instalados".to_string(),
                    Ok(n) => format!(
                        "{n} perfil{} instalado{}",
                        if n == 1 { "" } else { "es" },
                        if n == 1 { "" } else { "s" }
                    ),
                    Err(e) => format!("No se pudieron instalar los perfiles: {e}"),
                };
                if let Some(view) = shell.modes.settings.as_ref().map(|(v, _)| v.clone()) {
                    view.update(cx, |s, cx| s.reload_profiles(cx));
                }
                shell.show_hint(Hint::text(text), cx);
            })
            .ok();
        })
        .detach();
    }

    /// "Reiniciar ahora" (Ajustes › Complementos › Paneles): close and start Selachi again so the
    /// registry and the services match the new `[panels] disabled`. The child waits briefly for
    /// this process to release the single-instance pipe.
    fn restart_now(&mut self, cx: &mut Context<Self>) {
        match std::env::current_exe() {
            Ok(exe) => {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    if let Err(e) = std::process::Command::new(&exe).spawn() {
                        log::warn!("could not restart Selachi: {e}");
                    }
                });
                cx.quit();
            }
            Err(e) => self.show_hint(Hint::text(format!("No se pudo reiniciar Selachi: {e}")), cx),
        }
    }

    /// Shows the wizard instead of the shell (first run, or "Volver a configurar").
    pub(super) fn start_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modes.onboarding.is_some() {
            return;
        }
        let db = self.session.read(cx).db().cloned();
        let view = ui_onboarding::onboarding((*self.config).clone(), db, self.theme, cx);
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, ev: &ui_onboarding::OnboardingEvent, window, cx| {
                this.on_onboarding_event(ev.clone(), window, cx);
            },
        );
        view.read(cx).focus(window);
        self.modes.onboarding = Some((view, sub));
        self.refresh(cx);
    }

    fn on_onboarding_event(
        &mut self,
        event: ui_onboarding::OnboardingEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_onboarding::OnboardingEvent as E;
        match event {
            E::Finished { config, .. } => {
                self.end_onboarding(window, cx);
                // The wizard already saved config.toml; adopt it ("Sistema" follows the OS).
                self.adopt_config(Arc::new(config.clone()), cx);
                self.set_theme(theme_for(&config, cx.window_appearance()), cx);
                if let Some(settings) = self.settings_view() {
                    settings.update(cx, |s, cx| s.set_config(config, cx));
                }
                self.load_known_projects(cx);
            }
            E::Skipped => self.end_onboarding(window, cx),
            E::OpenLoginTerminal { command, .. } => {
                let cwd = self.active_cwd(cx);
                self.open_tab(cwd, window, cx);
                self.type_in_active(&command, true, cx);
            }
            // A live preview: the window follows the choice, the config is untouched.
            E::ThemePreview(mode) => self.set_theme(themed(mode, &self.config), cx),
        }
    }

    fn end_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modes.onboarding = None;
        if let Some(slot) = self.active_id().and_then(|id| self.slot(id)) {
            slot.handle.focus(window, cx);
        }
        self.refresh(cx);
    }
}
