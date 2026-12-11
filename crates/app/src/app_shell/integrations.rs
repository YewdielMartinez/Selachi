//! What the shell does for the panels and services around it: the git panel, the file tree and
//! viewer tabs, the review tab, terminal requests, the attention queue, the inline hint, the
//! command palette, the settings tab and the first-run wizard.
//!
//! The long halves live in child modules: [`git`] (git panel events, drafts, terminal requests),
//! [`viewer`] (file tree / viewer wiring), [`palette`] (hint, command palette, typing helpers) and
//! [`settings`] (settings tab and the first-run wizard).

use super::*;
use crate::viewer_host;
use ui_git::{GitPanelEvent, HistoryEvent, OpFinished, RepoEvent};
use ui_review::{ReviewEvent, ReviewSource};

mod git;
mod palette;
mod settings;
pub(in crate::app_shell) mod tasks;
mod viewer;

impl AppShell {
    /// What the procs panel's "Tareas" tab asks for. `Restart` goes to [`tasks`], which also
    /// feeds the tab.
    fn on_task_event(
        &mut self,
        event: ui_procs::TaskEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_procs::TaskEvent;
        match event {
            TaskEvent::OpenFile { path, line, .. } => {
                self.open_viewer(path, line.map(|l| l as usize), false, None, window, cx);
            }
            TaskEvent::FileMissing { file } => {
                self.show_hint(Hint::text(format!("No existe el archivo {file}")), cx);
            }
            TaskEvent::AskAgent { markdown, cwd } => {
                // Nothing leaves the machine without going through the redactor.
                let (clean, hidden) = term_core::redact(&markdown);
                self.send_to_agent(clean, hidden, Some(cwd), window, cx);
            }
            TaskEvent::Restart { key } => self.restart_task(&key, window, cx),
        }
    }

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
                .push(cx.observe(&procs, |this, _, cx| {
                    this.prune_closed_owners(cx);
                    this.sync_task_feed(cx);
                }));
            // "Tareas" tab: a problem's file opens in the viewer, "Mandar al agente" opens the chat.
            self._subs.push(cx.subscribe_in(
                &procs,
                window,
                |this, _, ev: &ui_procs::TaskEvent, window, cx| {
                    this.on_task_event(ev.clone(), window, cx)
                },
            ));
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
            // Inbox quick actions: answer the approval, reply to the thread.
            self._subs.push(cx.subscribe_in(
                &attention,
                window,
                |this, _, ev: &ui_review::InboxAction, _window, cx| {
                    this.on_inbox_action(ev.clone(), cx)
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

    pub(super) fn active_terminal(&self) -> Option<Entity<TerminalTab>> {
        self.active_id()
            .and_then(|id| self.slot(id))
            .and_then(|s| s.handle.downcast::<TerminalTab>())
    }
}
