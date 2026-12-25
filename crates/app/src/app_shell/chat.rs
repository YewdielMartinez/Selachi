//! The chat mode inside the shell (wave 5.8): its tabs and events, the attention queue fed by
//! threads, the "Nueva pestaña" menu and the checkpoint restore prompt.
//!
//! The hub's lifecycle belongs to [`ChatHost`](crate::chat_host::ChatHost): `chat.db` is opened
//! off the UI thread the first time chat is used (a new chat, a restored chat tab, the threads
//! panel); until then a terminal-only session pays nothing. What needs the hub before it is ready
//! is queued there as a [`ChatIntent`] and runs when the host reports `Ready`. Thread updates
//! arrive through the hub's event stream, which is a waker: no timers.

use std::path::PathBuf;
use std::time::Instant;

use chat_core::{ThreadId, ThreadUpdate};
use gpui::{
    AnyElement, Context, Entity, Hsla, IntoElement, SharedString, Window, div, prelude::*, px,
};
use panel_api::{PanelId, TabId};
use theme::Radius;
use ui_chat::copy::CopySettings;
use ui_chat::{ChatEvent, ChatHub, ChatTab};
use ui_kit::{Button, Card, Icon};
use ui_review::{AttentionItem, AttentionKind, FocusTarget, InboxMeta};

use super::{AppShell, ChatHostEvent, RestoreConfirm};
use crate::chat_host::{self, ChatIntent};
use crate::hint::Hint;
use crate::notify;
use crate::services::Services;
use crate::titlebar::TITLEBAR_H;
use crate::viewer_host;

/// `[chat]` as the hub wants it.
pub(crate) fn copy_settings_of(chat: &store::ChatConfig) -> CopySettings {
    CopySettings {
        redact_commands: chat.redact_copy_commands,
        redact_text: chat.redact_copy_text,
    }
}

/// Most warnings listed in the restore prompt.
const MAX_RESTORE_LINES: usize = 8;

/// Where "Enviar a…" delivers the selected text.
pub(super) enum Deliver {
    /// The chat's composer keeps it as a draft (a `@` mention and/or quoted text).
    Chat,
    /// The active terminal: typed at the prompt, **without** Enter.
    Terminal,
    /// A note under the chat's project (or Bandeja without one).
    Note(notes_core::NoteSource),
}

impl AppShell {
    // ------------------------------------------------------------------------------------
    // The hub (owned by `ChatHost`)
    // ------------------------------------------------------------------------------------

    /// What the chat host reports: the hub is ready (or could not open), one of its events, a
    /// thread update, a closed process owner.
    pub(super) fn on_chat_host_event(
        &mut self,
        event: &ChatHostEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ChatHostEvent::Ready => {
                // The threads panel was built with a stand-in while the hub loaded.
                if self
                    .right
                    .as_ref()
                    .is_some_and(|r| r.id.as_str() == ui_chat::THREADS_PANEL_ID)
                {
                    self.right = None;
                }
                self.sync_chat_projects(cx);
                self.sync_chat_active(cx);
                if let Some(hub) = self.chat.read(cx).hub() {
                    // The hub notifies when the list changes (a delegated child appeared): repaint
                    // the sidebar rows that nest them.
                    self._subs
                        .push(cx.observe(&hub, |this, _, cx| this.refresh(cx)));
                }
                self.reload_runs(cx);
                self.agentmap_chat_ready(cx);
                self.apply_copy_settings(cx);
                self.finish_deferred_startup(window, cx);
                for intent in self.chat.update(cx, |c, _| c.take_pending()) {
                    self.run_chat_intent(intent, window, cx);
                }
                self.refresh(cx);
            }
            ChatHostEvent::Failed(e) => {
                self.show_hint(Hint::text(format!("El chat no está disponible: {e}")), cx);
                self.finish_deferred_startup(window, cx);
            }
            ChatHostEvent::Chat(ev) => self.on_chat_event(ev.clone(), window, cx),
            ChatHostEvent::Thread(u) => self.on_thread_update(u, cx),
            ChatHostEvent::OwnerClosed(owner) => {
                self.closed_owners.push(*owner);
                self.prune_closed_owners(cx);
                self.on_thread_procs_closed(*owner, cx);
            }
        }
    }

    // ------------------------------------------------------------------------------------
    // `[processes] auto_stop_on_thread_close`
    // ------------------------------------------------------------------------------------

    /// A chat thread closed: stop what it started, or leave it and say so, per the setting. Only
    /// the thread's own Job Object is touched. Nothing runs until a thread closes.
    fn on_thread_procs_closed(&mut self, owner: u64, cx: &mut Context<Self>) {
        use chat_host::thread_close::{self as tc, OnClose};
        let Some(tracker) = cx.try_global::<Services>().map(|s| s.tracker.clone()) else {
            return;
        };
        let setting = self.config.processes.auto_stop_on_thread_close;
        let delay = match tc::on_close(setting) {
            OnClose::Stop => std::time::Duration::ZERO,
            OnClose::Keep { .. } => tc::KEEP_CHECK_DELAY,
        };
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let outcome = cx
                .background_executor()
                .spawn(async move { tc::apply(&tracker, owner, setting) })
                .await;
            this.update(cx, |shell, cx| {
                shell.thread_procs_outcome(owner, outcome, cx)
            })
            .ok();
        })
        .detach();
    }

    /// The hint's "Detener": stops what the closed thread left running.
    pub(super) fn stop_thread_procs(&mut self, owner: u64, cx: &mut Context<Self>) {
        use chat_host::thread_close as tc;
        let Some(tracker) = cx.try_global::<Services>().map(|s| s.tracker.clone()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { tc::stop(&tracker, owner, &Default::default()) })
                .await;
            this.update(cx, |shell, cx| {
                shell.thread_procs_outcome(owner, outcome, cx)
            })
            .ok();
        })
        .detach();
    }

    fn thread_procs_outcome(
        &mut self,
        owner: u64,
        outcome: chat_host::thread_close::Outcome,
        cx: &mut Context<Self>,
    ) {
        use chat_host::thread_close::{self as tc, Outcome};
        self.prune_closed_owners(cx);
        let Some(text) = tc::notice(&outcome) else {
            return;
        };
        let hint = match outcome {
            Outcome::Left {
                offer_stop: true, ..
            } => Hint::text(text)
                .with_action("Detener", crate::hint::HintAction::StopThreadProcs(owner)),
            _ => Hint::text(text),
        };
        self.show_hint(hint, cx);
    }

    /// A session that waited for the hub (its chat tabs need it) is restored now; so is the folder
    /// the launch asked for.
    fn finish_deferred_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((state, then_open)) = self.session.update(cx, |s, _| s.take_pending_restore())
        else {
            return;
        };
        self.restore_session(state, window, cx);
        if let Some(dir) = then_open {
            self.open_tab(Some(dir), window, cx);
        }
    }

    /// Runs `intent` now when the hub is ready, else queues it (and starts the hub loading).
    pub(super) fn run_chat_intent(
        &mut self,
        intent: ChatIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(hub) = self.chat.read(cx).hub() else {
            // `false`: chat is unavailable (the user was told once); nothing to do.
            self.chat.update(cx, |c, cx| c.queue(intent, cx));
            return;
        };
        match intent {
            ChatIntent::OpenThread(thread) => {
                let handle = hub.update(cx, |h, cx| h.open_thread_tab(thread, cx));
                self.add_handle_tab(handle, window, cx);
            }
            ChatIntent::NewThread(project) => {
                let handle = hub.update(cx, |h, cx| h.new_thread_tab(project, cx));
                self.add_handle_tab(handle, window, cx);
            }
            ChatIntent::ExplainError { project, markdown } => {
                self.new_chat_tab_from_draft(
                    ui_chat::DraftPrefill {
                        project,
                        agent: agents_driver::AgentKind::ClaudeCode,
                        model: None,
                        text: markdown,
                        attachments: Vec::new(),
                    },
                    window,
                    cx,
                );
            }
            ChatIntent::Demo => self.run_chat_demo(hub, window, cx),
            ChatIntent::Link(action) => {
                self.on_link_action(action, window, cx);
            }
        }
    }

    /// The projects the new-thread picker offers: the favorites and recents of the sidebar plus the
    /// project of every open tab. Told to the hub only when they changed.
    pub(super) fn sync_chat_projects(&mut self, cx: &mut Context<Self>) {
        if self.chat.read(cx).hub().is_none() {
            return;
        }
        let mut projects: Vec<PathBuf> = Vec::new();
        let open = self.tabs.iter().filter_map(|t| {
            let i = t.handle.info(cx);
            i.project_root.or(i.cwd)
        });
        for p in open.chain(self.spaces.known.iter().map(|k| k.path.clone())) {
            if !projects
                .iter()
                .any(|q| crate::paths::is_within(q, &p) && crate::paths::is_within(&p, q))
            {
                projects.push(p);
            }
        }
        // A new chat starts in the selected project; without one, in the active tab's.
        let default = match self.dest() {
            crate::projects::Dest::Project(p) => Some(p),
            _ => self.active_info(cx).and_then(|i| i.project_root.or(i.cwd)),
        };
        self.chat
            .update(cx, |c, cx| c.sync_projects(projects, default, cx));
    }

    // ------------------------------------------------------------------------------------
    // "Ocultar secretos al copiar" (`[chat]` in config.toml)
    // ------------------------------------------------------------------------------------

    /// Pushes `[chat]` to the hub: at startup, when the hub opens and on every hot reload.
    pub(super) fn apply_copy_settings(&mut self, cx: &mut Context<Self>) {
        // The Claude accounts: the status bar pill and the composer's picker read them.
        let accounts: Vec<(String, String)> = self
            .config
            .agents
            .claude_accounts
            .iter()
            .map(|a| (a.id.clone(), a.name.clone()))
            .collect();
        let active = self.config.agents.active_account().map(|a| a.id.clone());
        self.status.update(cx, |s, cx| {
            s.set_accounts(accounts, active.unwrap_or_default(), cx)
        });
        let Some(hub) = self.chat.read(cx).hub() else {
            return;
        };
        let settings = copy_settings_of(&self.config.chat);
        // New chats start with `[agents] permission_default` (same hooks: startup, hub ready, reload).
        let permission =
            chat_core::permission_for_new_thread(self.config.agents.permission_default);
        // `[agents.auto_compact]`: automatic compaction per agent (same hooks).
        let auto_compact = self.config.agents.auto_compact.clone();
        // `[agents.models]`: the model picker's pins, default and recents (same hooks).
        let model_prefs = self.config.agents.models.clone();
        // Project memory: the global notes and `[agents] memory_kb`.
        let db = self.session.read(cx).db().cloned();
        let memory = ui_chat::MemorySource {
            global_dir: ui_notes::global_notes_dir(),
            cap_bytes: self.config.agents.memory_kb as usize * 1024,
            project_name: std::sync::Arc::new(move |root| {
                super::eco::project_label(db.as_ref(), root)
            }),
        };
        hub.update(cx, |h, cx| {
            h.set_copy_settings(settings, cx);
            // The whole `[chat]`: the copy toggles and the remembered start configuration.
            h.set_chat_config(&self.config.chat, cx);
            h.set_default_permission(permission);
            h.set_auto_compact(&auto_compact);
            h.set_model_prefs(&model_prefs);
            h.set_memory_source((!cfg!(test)).then_some(memory), cx);
            h.set_claude_accounts(&self.config.agents, cx);
        });
    }

    /// Makes `id` (empty = the default account) the account new Claude chats use, right away and
    /// saved. Chats that already exist keep theirs. The account's shared settings are refreshed
    /// from the default one first when it asks for them.
    pub(super) fn set_active_claude_account(&mut self, id: String, cx: &mut Context<Self>) {
        let agents = &self.config.agents;
        if agents.active_claude_account == id
            || (!id.is_empty() && !agents.claude_accounts.iter().any(|a| a.id == id))
        {
            return;
        }
        let chosen = agents.claude_accounts.iter().find(|a| a.id == id).cloned();
        let mut cfg = (*self.config).clone();
        cfg.agents.active_claude_account = id;
        self.config = std::sync::Arc::new(cfg);
        if let Some(a) = chosen.filter(|a| a.share_settings) {
            self.share_account_settings(&a, cx);
        }
        self.apply_copy_settings(cx);
        self.schedule_save(cx);
        if let Some(settings) = self.settings_view() {
            let cfg = (*self.config).clone();
            settings.update(cx, |v, cx| v.set_config(cfg, cx));
        }
        let name = self
            .config
            .agents
            .active_account()
            .map_or("Predeterminada".to_string(), |a| a.name.clone());
        self.show_hint(Hint::text(format!("Cuenta de Claude: {name}")), cx);
    }

    /// The palette command: the next account (the default one is part of the cycle).
    pub(super) fn cycle_claude_account(&mut self, cx: &mut Context<Self>) {
        if self.config.agents.claude_accounts.is_empty() {
            self.show_hint(
                Hint::text("Añade una cuenta en Ajustes > Agentes para poder cambiar"),
                cx,
            );
            return;
        }
        let next = self.config.agents.next_account_id();
        self.set_active_claude_account(next, cx);
    }

    /// Copies the user's Claude settings into `account`'s folder (off the UI thread).
    fn share_account_settings(&self, account: &store::ClaudeAccount, cx: &mut Context<Self>) {
        let dir = std::path::PathBuf::from(&account.config_dir);
        cx.background_executor()
            .spawn(async move {
                use agents_driver::claude_account::{default_config_dir, share_settings};
                if let Some(Err(e)) = default_config_dir().map(|d| share_settings(&d, &dir)) {
                    log::warn!("could not share Claude settings: {e}");
                }
            })
            .detach();
    }

    /// "Iniciar sesión" of an account (Ajustes > Agentes, `id` empty = the default one): the
    /// account dialog, which drives `claude auth login` and shows the link to open. Before, this
    /// typed `claude` into a terminal tab and left the user to find `/login` inside the TUI.
    pub(super) fn login_claude_account(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let account = self
            .config
            .agents
            .claude_accounts
            .iter()
            .find(|a| a.id == id)
            .cloned();
        if let Some(a) = account.as_ref().filter(|a| a.share_settings) {
            self.share_account_settings(a, cx);
        } else if account.is_none() && !id.is_empty() {
            return;
        }
        self.open_account_dialog(Some(id.to_string()), window, cx);
    }

    /// The model picker changed a pin, the default or the recents of an agent: keep it in the config
    /// and write it back to `config.toml`.
    pub(super) fn save_model_prefs(
        &mut self,
        key: String,
        prefs: store::AgentModelPrefs,
        cx: &mut Context<Self>,
    ) {
        if self.config.agents.models.get(&key) == Some(&prefs) {
            return;
        }
        let mut cfg = (*self.config).clone();
        cfg.agents.models.insert(key, prefs);
        self.config = std::sync::Arc::new(cfg);
        self.schedule_save(cx);
    }

    /// The user flipped a toggle in a chat menu: keep it in the config and write it back to
    /// `config.toml` (the writer edits in place, so comments and key order survive).
    pub(super) fn save_copy_settings(&mut self, s: CopySettings, cx: &mut Context<Self>) {
        // Never rebuild `[chat]` from scratch: that would drop `remember_last`, `default` and
        // `last` (the whole section also holds the chat's remembered start configuration).
        let mut chat = self.config.chat.clone();
        chat.redact_copy_commands = s.redact_commands;
        chat.redact_copy_text = s.redact_text;
        if self.config.chat == chat {
            return;
        }
        let mut cfg = (*self.config).clone();
        cfg.chat = chat;
        self.config = std::sync::Arc::new(cfg);
        self.schedule_save(cx);
        if let Some(settings) = self.settings_view() {
            let cfg = (*self.config).clone();
            settings.update(cx, |v, cx| v.set_config(cfg, cx));
        }
    }

    /// The chat remembered a different start configuration (`remember_last`, `default` or `last`):
    /// keep the whole `[chat]` section and write it back.
    pub(super) fn save_chat_config(&mut self, chat: store::ChatConfig, cx: &mut Context<Self>) {
        if self.config.chat == chat {
            return;
        }
        let mut cfg = (*self.config).clone();
        cfg.chat = chat;
        self.config = std::sync::Arc::new(cfg);
        self.schedule_save(cx);
        if let Some(settings) = self.settings_view() {
            let cfg = (*self.config).clone();
            settings.update(cx, |v, cx| v.set_config(cfg, cx));
        }
    }

    // ------------------------------------------------------------------------------------
    // Chat tabs
    // ------------------------------------------------------------------------------------

    /// Shows a tab model's handle in the main zone (first empty pane, else the focused one).
    pub(super) fn add_handle_tab(
        &mut self,
        handle: panel_api::TabHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TabId {
        let id = handle.id();
        self.push_tab(handle, Vec::new(), cx);
        self.show_new_tab(id, window, cx);
        id
    }

    /// The open chat tab of `thread`.
    fn chat_tab_of(&self, thread: ThreadId, cx: &gpui::App) -> Option<(TabId, Entity<ChatTab>)> {
        self.tabs.iter().find_map(|t| {
            let tab = t.handle.downcast::<ChatTab>()?;
            (tab.read(cx).thread_id() == Some(thread)).then(|| (t.handle.id(), tab))
        })
    }

    /// The chat tab in front, if the active tab is one.
    pub(super) fn active_chat_tab(&self, _cx: &gpui::App) -> Option<Entity<ChatTab>> {
        self.active_id()
            .and_then(|id| self.slot(id))
            .and_then(|s| s.handle.downcast::<ChatTab>())
    }

    /// A thread row was clicked: its tab, opened or brought forward.
    pub(super) fn open_chat_thread(
        &mut self,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.docked_thread(cx) == Some(thread) {
            if let Some(d) = &self.dock {
                d.slot.handle.focus(window, cx);
            }
            return;
        }
        if let Some((id, _)) = self.chat_tab_of(thread, cx) {
            self.select_tab(id, window, cx);
            return;
        }
        self.run_chat_intent(ChatIntent::OpenThread(thread), window, cx);
    }

    /// A restored chat tab. It loads the thread in the background and starts no agent.
    pub(super) fn restore_chat_tab(
        &mut self,
        thread: ThreadId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabId> {
        let hub = self.chat.read(cx).hub()?;
        let handle = hub.update(cx, |h, cx| h.open_thread_tab(thread, cx));
        let id = handle.id();
        self.push_tab(handle, Vec::new(), cx);
        Some(id)
    }

    /// "Nuevo chat": a tab with the "¿Qué construimos?" screen (agent picker inside).
    pub(super) fn new_chat_tab(
        &mut self,
        project: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_chat_intent(ChatIntent::NewThread(project), window, cx);
    }

    /// "Nuevo hilo con este mensaje": a new chat tab whose composer takes the draft (not sent).
    pub(super) fn new_chat_tab_from_draft(
        &mut self,
        draft: ui_chat::DraftPrefill,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = draft.project.clone();
        self.run_chat_intent(ChatIntent::NewThread(project), window, cx);
        if let Some(tab) = self.active_chat_tab(cx) {
            let view = tab.read(cx).view().clone();
            view.update(cx, |v, cx| v.prefill_draft(draft, window, cx));
        }
    }

    /// A usage limit ended a turn: find the agents that can take over (background: live limits and
    /// installed CLIs) and hand the answer to the hub, where the thread's card shows it.
    fn request_limit_options(
        &mut self,
        thread: ThreadId,
        hit: chat_core::LimitHit,
        cx: &mut Context<Self>,
    ) {
        let Some(hub) = self.chat.read(cx).hub() else {
            return;
        };
        let live = self.config.agents.live_limits;
        // Claude's limits are the ones of the account this thread runs on.
        let account = hub.read(cx).store().thread_config_dir(thread);
        let task = cx
            .background_spawn(async move { chat_host::limit_candidates(live, account.as_deref()) });
        cx.spawn(async move |_this, cx| {
            let candidates = task.await;
            let detected_ms = hit.detected_ms;
            let _ = hub.update(cx, |h, cx| {
                let mut alternatives = chat_core::limit::rank_alternatives(&hit.agent, &candidates);
                for alt in &mut alternatives {
                    alt.model = h
                        .model_prefs(&alt.agent)
                        .default_model()
                        .map(str::to_string);
                }
                h.set_limit_options(
                    thread,
                    ui_chat::LimitOptions {
                        detected_ms,
                        alternatives,
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    fn on_chat_event(&mut self, event: ChatEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ChatEvent::OpenThread(id) => self.open_chat_thread(id, window, cx),
            ChatEvent::NewThread { project } => self.new_chat_tab(project, window, cx),
            ChatEvent::NewThreadFromDraft(draft) => self.new_chat_tab_from_draft(draft, window, cx),
            ChatEvent::ThreadStarted { thread, origin } => {
                self.link_task_thread(thread, &origin, cx)
            }
            ChatEvent::OpenInTerminal { command, cwd, .. } => {
                self.open_terminal_running(&command, cwd, window, cx)
            }
            ChatEvent::OpenDiff { path, cwd, .. } => {
                let p = PathBuf::from(&path);
                let abs = if p.is_absolute() { p } else { cwd.join(p) };
                self.open_viewer(abs, None, true, None, window, cx);
            }
            ChatEvent::OpenInApi { text, kind } => self.open_in_api(&text, kind, cx),
            ChatEvent::OpenInDronte { sql, root } => self.dronte_open_in_dronte(sql, root, cx),
            ChatEvent::CheckEntity {
                code,
                language,
                root,
            } => self.dronte_check_entity(code, language, root, cx),
            ChatEvent::CreateTaskWithQuery { sql, root } => {
                let connection = root
                    .as_deref()
                    .and_then(|p| self.dronte.link_for(p))
                    .and_then(|l| l.connection_label.clone());
                self.create_task_with_query(&sql, connection.as_deref(), "", root, cx);
            }
            ChatEvent::CreateTaskFromAttachment { path, root } => {
                self.create_task_from_attachment(path, root, cx)
            }
            ChatEvent::ShowDiagram { table, root } => self.dronte_show_diagram(table, root, cx),
            ChatEvent::RestoreCheckpoint { thread, id } => self.request_restore(thread, id, cx),
            ChatEvent::OpenAgentMap(child) => self.open_agentmap_for_run(child, cx),
            ChatEvent::CopySettingsChanged(s) => self.save_copy_settings(s, cx),
            ChatEvent::ModelPrefsChanged { key, prefs } => self.save_model_prefs(key, prefs, cx),
            ChatEvent::Schedule {
                thread,
                text,
                attachments,
                at_ms,
            } => self.schedule_message(
                store::Destination::Chat {
                    thread_id: thread.0,
                },
                text,
                attachments,
                at_ms,
                cx,
            ),
            ChatEvent::OpenSchedules => self.open_schedule_list(window, cx),
            ChatEvent::OpenTasteSettings => {
                self.open_settings(window, cx);
                if let Some(view) = self.settings_view() {
                    view.update(cx, |v, cx| v.set_section(ui_settings::Section::Taste, cx));
                }
            }
            ChatEvent::LimitReached { thread, hit } => self.request_limit_options(thread, hit, cx),
            ChatEvent::ThreadRemoved(id) => {
                if let Some((tab, _)) = self.chat_tab_of(id, cx) {
                    self.close_tab(tab, window, cx);
                }
                self.chat.update(cx, |c, _| c.set_attention(id, None));
                self.remove_chat_attention(id, cx);
            }
            // A path in a message was clicked: the viewer, or the file explorer / external editor.
            ChatEvent::OpenPath { path, line } => {
                self.open_viewer(
                    PathBuf::from(&path),
                    line.map(|l| l as usize),
                    false,
                    None,
                    window,
                    cx,
                );
            }
            ChatEvent::RevealPath { path } => {
                self.reveal_in_tree(&PathBuf::from(&path), window, cx)
            }
            ChatEvent::OpenExternally { path } => {
                let path = PathBuf::from(&path);
                if let Err(e) =
                    ui_viewer::open_in_shell(ui_viewer::OpenAction::DefaultApp, &path, &self.theme)
                {
                    self.show_hint(Hint::text(e), cx);
                }
            }
            ChatEvent::OpenInEditor { path, line } => {
                self.open_in_external_editor(PathBuf::from(&path), line.map(|l| l as usize), cx);
            }
            ChatEvent::SendToNote { text, root } => self.deliver_text(
                Deliver::Note(notes_core::NoteSource::chat(ui_notes::now_stamp())),
                &text,
                Some(root),
                window,
                cx,
            ),
            ChatEvent::SendToTerminal { text } => {
                self.deliver_text(Deliver::Terminal, &text, None, window, cx)
            }
            ChatEvent::SaveToQuetzal {
                thread,
                message,
                memory,
            } => self.save_to_quetzal(thread, message, memory, cx),
            ChatEvent::CreateTask { thread, text } => {
                self.open_task_dialog(thread, text, window, cx)
            }
            ChatEvent::OpenMemoryNote { path, global } => {
                let scope = if global {
                    ui_notes::NoteScope::Global
                } else {
                    ui_notes::NoteScope::Project
                };
                self.open_note_in_quetzal(path, scope, cx)
            }
            ChatEvent::NewLike { thread } => {
                let Some(hub) = self.chat.read(cx).hub() else {
                    return;
                };
                if let Some(handle) = hub.update(cx, |h, cx| h.new_like_tab(thread, cx)) {
                    self.add_handle_tab(handle, window, cx);
                }
            }
            ChatEvent::ChatConfigChanged(cfg) => self.save_chat_config(cfg, cx),
        }
    }

    /// The one "Enviar a…" of the shell (chat / terminal / nota): every selection and block action
    /// (chat, viewer, terminal, notes) lands here instead of three copied paths.
    pub(super) fn deliver_text(
        &mut self,
        where_to: Deliver,
        text: &str,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match where_to {
            Deliver::Chat => self.insert_text_in_chat(text, root, window, cx),
            Deliver::Terminal => {
                if self.active_terminal().is_none() {
                    let cwd = root.or_else(|| self.active_cwd(cx));
                    self.open_tab(cwd, window, cx);
                }
                self.type_in_active(text, false, cx);
                self.show_hint(Hint::text("Texto pegado en la terminal"), cx);
            }
            Deliver::Note(source) => {
                let Some(notes) = cx.try_global::<Services>().and_then(|s| s.notes()) else {
                    self.show_hint(Hint::text("El panel Notas está desactivado"), cx);
                    return;
                };
                if let Some(root) = root {
                    notes.update(cx, |m, cx| m.set_project_root(Some(root), cx));
                }
                match notes.update(cx, |m, cx| m.append(None, text, source, cx)) {
                    Ok((path, _)) => {
                        let name = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "nota".into());
                        self.show_hint(Hint::text(format!("Guardado en la nota «{name}»")), cx);
                    }
                    Err(e) => self.show_hint(
                        Hint::text(format!("No se pudo guardar en la nota: {e}")),
                        cx,
                    ),
                }
            }
        }
    }

    /// Inserts `text` into the composer of the chat in front (or a new one in `root`), focused,
    /// without sending it. Used for `@` mentions, quotes and "Enviar al chat".
    pub(super) fn insert_text_in_chat(
        &mut self,
        text: &str,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(composer) = self.chat_composer(root, window, cx) else {
            self.show_hint(
                Hint::text("El chat todavía no está disponible; espera un momento"),
                cx,
            );
            return;
        };
        composer.update(cx, |c, cx| {
            let field = c.field().clone();
            field.update(cx, |f, cx| f.insert(text, cx));
        });
        composer.read(cx).focus(window, cx);
    }

    /// The composer of the chat to deliver into: the active tab, else the docked one, else any
    /// open chat tab; with no chat open, a new thread in `root`.
    pub(super) fn chat_composer(
        &mut self,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ui_chat::Composer>> {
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
            Some(tab) => Some(tab),
            None => {
                self.chat.read(cx).hub()?;
                self.run_chat_intent(ChatIntent::NewThread(root), window, cx);
                self.active_chat_tab(cx)
            }
        };
        let target = target?;
        if let Some(id) = self
            .tabs
            .iter()
            .find(|t| t.handle.downcast::<ChatTab>().is_some_and(|x| x == target))
            .map(|t| t.handle.id())
        {
            self.select_tab(id, window, cx);
        }
        let view = target.read(cx).view().clone();
        Some(view.read(cx).composer().clone())
    }

    /// Shows `path` in the file tree (expanding what is needed) and opens the «Archivos» panel.
    pub(super) fn reveal_in_tree(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(files) = cx.try_global::<Services>().map(|s| s.files.clone()) {
            files.reveal(path, cx);
        }
        self.show_panel(PanelId::new(ui_viewer::FILES_PANEL_ID), window, cx);
    }

    /// Opens `path` in the user's external editor (`[git] external_editor`), off the UI thread.
    pub(super) fn open_in_external_editor(
        &mut self,
        path: PathBuf,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) {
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

    /// The chat-terminal bridge ("Abrir en terminal"): a new terminal in `cwd` that runs the
    /// command, so its real output is on screen. A multi-line command is typed without Enter: the
    /// user decides.
    fn open_terminal_running(
        &mut self,
        command: &str,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab(Some(cwd), window, cx);
        self.type_in_active_as(
            command,
            !command.contains('\n'),
            term_core::CommandOrigin::Agent,
            cx,
        );
    }

    // ------------------------------------------------------------------------------------
    // Thread updates: active thread, usage session, attention
    // ------------------------------------------------------------------------------------

    /// The front tab changed or a chat tab got its thread: the hub highlights it and the usage
    /// panel's "Sesión" range follows its agent session.
    pub(super) fn sync_chat_active(&mut self, cx: &mut Context<Self>) {
        let tab = self.active_chat_tab(cx);
        let thread = tab.as_ref().and_then(|t| t.read(cx).thread_id());
        if let Some(hub) = self.chat.read(cx).hub() {
            hub.update(cx, |h, cx| h.set_active_thread(thread, cx));
        }
        let session = tab.and_then(|t| {
            t.read(cx)
                .view()
                .read(cx)
                .runtime()
                .and_then(|rt| rt.record().agent_session_id)
        });
        if let Some(usage) = cx.try_global::<Services>().and_then(|s| s.usage()) {
            usage.update(cx, |m, cx| m.set_session_id(session, cx));
        }
    }

    fn on_thread_update(&mut self, u: &ThreadUpdate, cx: &mut Context<Self>) {
        let active = self
            .active_chat_tab(cx)
            .and_then(|t| t.read(cx).thread_id());
        if active == Some(u.thread_id) && (u.changed.status || u.changed.list) {
            self.sync_chat_active(cx);
        }
        if u.changed.status || u.changed.approvals {
            self.feed_chat_attention(u.thread_id, cx);
        }
        if u.changed.status && u.status == chat_core::ThreadStatus::Done {
            self.offer_complete_task(u.thread_id, cx);
        }
    }

    fn remove_chat_attention(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        if let Some(attention) = cx.try_global::<Services>().and_then(|s| s.attention()) {
            attention.update(cx, |m, cx| m.remove(&format!("chat-{}", thread.0), cx));
        }
    }

    /// Puts the thread in the attention queue while it needs the user (approval, waiting, failed)
    /// and takes it out when it does not. A Windows toast fires once per change when the window
    /// is not focused. Nothing is queued while the user is looking at that very tab.
    fn feed_chat_attention(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        let Some((tab_id, tab)) = self.chat_tab_of(thread, cx) else {
            return;
        };
        let state = tab.read(cx).view().read(cx).runtime().map(|rt| {
            let record = rt.record();
            let (approval, rate_limited, last_line) = rt.with_state(|s| {
                let approval = s
                    .pending_approvals()
                    .first()
                    .map(|a| (a.tool.clone(), a.detail.clone()));
                // A usage window ran out: the thread is not "working" on anything.
                let rate_limited = s.limit.is_some();
                // Last line of the newest assistant text, for the inbox row.
                let last_line = s
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == chat_core::Role::Assistant)
                    .and_then(|m| {
                        m.blocks.iter().rev().find_map(|b| match b {
                            chat_core::Block::Text { text } => text
                                .lines()
                                .rev()
                                .find(|l| !l.trim().is_empty())
                                .map(|l| l.trim().to_string()),
                            _ => None,
                        })
                    });
                (approval, rate_limited, last_line)
            });
            (record, approval, rate_limited, last_line)
        });
        let Some((record, approval, rate_limited, last_line)) = state else {
            return;
        };
        let done_unread = record.status == chat_core::ThreadStatus::Done;
        let Some(kind) =
            chat_host::attention_for_thread(record.status, approval, rate_limited, done_unread)
        else {
            self.chat.update(cx, |c, _| c.set_attention(thread, None));
            self.remove_chat_attention(thread, cx);
            return;
        };
        let looking = self.active_id() == Some(tab_id) && notify::window_active();
        if looking {
            self.chat.update(cx, |c, _| c.set_attention(thread, None));
            self.remove_chat_attention(thread, cx);
            return;
        }
        let changed = self.chat.read(cx).attention_of(thread) != Some(&kind);
        self.chat
            .update(cx, |c, _| c.set_attention(thread, Some(kind.clone())));
        let agent = chat_core::agent_label(&record.agent);
        if let Some(attention) = cx.try_global::<Services>().and_then(|s| s.attention()) {
            let id = format!("chat-{}", thread.0);
            let project = record
                .project_root
                .file_name()
                .map(|n| SharedString::from(n.to_string_lossy().into_owned()));
            let last_line = last_line.map(SharedString::from);
            // Reading the item (Marcar leído) survives later updates of the same attention.
            let unread = attention.read(cx).is_unread(&id);
            let item = AttentionItem {
                id: id.clone().into(),
                owner_label: format!("{} · {}", record.display_title(), agent).into(),
                agent: Some(ui_review::agent_label(&record.agent)),
                kind: kind.clone(),
                since: Instant::now(),
                focus_target: FocusTarget::new(tab_id.as_u64().to_string()),
            };
            attention.update(cx, |m, cx| {
                m.set_meta(
                    &id,
                    InboxMeta {
                        project,
                        last_line,
                        unread,
                    },
                    cx,
                );
                m.upsert(item, cx);
            });
        }
        if changed && !notify::window_active() {
            // What the agent wants to run may carry secrets: through the redactor like the rest.
            let detail = match &kind {
                AttentionKind::Approval { tool, detail } => {
                    term_core::redact(&format!("{tool} {detail}")).0
                }
                _ => record.display_title().to_string(),
            };
            notify::attention_toast(
                tab_id.as_u64(),
                &chat_host::toast_title(&kind, &agent),
                record.display_title(),
                &detail,
            );
        }
    }

    // ------------------------------------------------------------------------------------
    // Inbox quick actions (ui_review::InboxAction)
    // ------------------------------------------------------------------------------------

    /// The thread an inbox item belongs to: chat items use the `chat-<thread id>` id the host
    /// already feeds the queue with.
    fn inbox_thread(id: &str) -> Option<ThreadId> {
        id.strip_prefix("chat-")
            .and_then(|n| n.parse::<i64>().ok())
            .map(ThreadId)
    }

    /// The open `ChatView` of `thread`, when its tab is open.
    fn chat_view_of(
        &self,
        thread: ThreadId,
        cx: &gpui::App,
    ) -> Option<gpui::Entity<ui_chat::ChatView>> {
        self.chat_tab_of(thread, cx)
            .map(|(_, tab)| tab.read(cx).view().clone())
    }

    /// `Aprobar` / `Rechazar` from the inbox: answers the thread's first pending approval with the
    /// same `ApprovalDecision` the chat's own buttons use. The thread update removes the item.
    fn inbox_decide(
        &mut self,
        id: &str,
        decision: chat_core::ApprovalDecision,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = Self::inbox_thread(id) else {
            return;
        };
        let Some(view) = self.chat_view_of(thread, cx) else {
            return;
        };
        view.update(cx, |view, cx| {
            let request = view.runtime().and_then(|rt| {
                rt.with_state(|s| s.pending_approvals().first().map(|a| a.request_id.clone()))
            });
            if let Some(request) = request {
                view.approve(&request, decision, cx);
            }
        });
    }

    /// What the inbox's quick actions ask of the chat: the same APIs its own buttons call.
    pub(super) fn on_inbox_action(
        &mut self,
        action: ui_review::InboxAction,
        cx: &mut Context<Self>,
    ) {
        use ui_review::InboxAction;
        match action {
            InboxAction::Approve(id) => {
                self.inbox_decide(&id, chat_core::ApprovalDecision::Allow, cx)
            }
            InboxAction::Reject(id) => {
                self.inbox_decide(&id, chat_core::ApprovalDecision::Deny, cx)
            }
            InboxAction::Reply { id, text } => {
                let Some(thread) = Self::inbox_thread(&id) else {
                    return;
                };
                if let Some(view) = self.chat_view_of(thread, cx) {
                    view.update(cx, |view, cx| view.send(text, Vec::new(), cx));
                }
            }
            InboxAction::MarkRead(_) => {}
        }
        self.refresh(cx);
    }

    // ------------------------------------------------------------------------------------
    // Scripted demo (screenshots without synthetic key presses)
    // ------------------------------------------------------------------------------------

    /// `SELACHI_DEMO=menu` opens the "Nueva pestaña" menu; `SELACHI_DEMO=chat` (needs
    /// `SELACHI_CHAT_FAKE=1`) creates a thread, sends one message to the scripted agent and opens
    /// its tab. Nothing happens without the variable.
    pub(super) fn run_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match std::env::var("SELACHI_DEMO").as_deref() {
            Ok("menu") => self.open_new_tab_menu(window, cx),
            Ok("chat") if chat_host::fake_requested() => {
                self.run_chat_intent(ChatIntent::Demo, window, cx)
            }
            Ok("history") => self.run_history_demo(window, cx),
            Ok(name) if self.run_tabs_demo(name, window, cx) => {}
            Ok(name) if self.run_projects_demo(name, window, cx) => {}
            Ok(other) => {
                self.run_delegation_demo(other, window, cx);
            }
            _ => {}
        }
    }

    fn run_chat_demo(&mut self, hub: Entity<ChatHub>, window: &mut Window, cx: &mut Context<Self>) {
        let store = hub.read(cx).store().clone();
        let root = std::env::current_dir().unwrap_or_default();
        let job = cx.background_executor().spawn(async move {
            let rec = store
                .create_thread(chat_core::ThreadSpec::new(
                    root,
                    agents_driver::AgentKind::ClaudeCode,
                ))
                .ok()?;
            let rt = store.open(rec.id).ok()?;
            rt.send(
                "Explica cómo se cierran los comentarios en el lexer",
                Vec::new(),
            )
            .ok()?;
            Some(rec.id)
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(id) = job.await {
                this.update_in(cx, |shell, window, cx| {
                    shell.open_chat_thread(id, window, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    // ------------------------------------------------------------------------------------
    // Checkpoint restore (RestoreCheckpoint)
    // ------------------------------------------------------------------------------------

    /// Asks `git_svc` what restoring checkpoint `id` would do (off the UI thread) and shows it for
    /// confirmation. Nothing is touched before the user agrees.
    fn request_restore(&mut self, thread: ThreadId, id: String, cx: &mut Context<Self>) {
        let Some(record) = self
            .chat
            .read(cx)
            .hub()
            .and_then(|h| h.read(cx).thread(thread).cloned())
        else {
            self.show_hint(Hint::text("No se encontró el hilo de ese checkpoint"), cx);
            return;
        };
        let cwd = record.cwd().to_path_buf();
        cx.spawn(async move |this, cx| {
            let (dir, cp) = (cwd.clone(), id.clone());
            let res = cx
                .background_executor()
                .spawn(async move {
                    let repo = git_svc::Repo::discover(&dir)
                        .map_err(|e| e.to_string())?
                        .ok_or("la carpeta del hilo no es un repositorio git")?;
                    repo.preflight_restore(&cp, &git_svc::RestoreMode::All)
                        .map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |shell, cx| match res {
                Ok(pf) if !pf.requires_confirmation => {
                    shell.show_hint(
                        Hint::text("El proyecto ya está en el estado de ese checkpoint"),
                        cx,
                    );
                }
                Ok(pf) => {
                    shell.prompts.restore = Some(RestoreConfirm {
                        id,
                        cwd,
                        warnings: pf.warnings,
                        stat: pf.diff_stat,
                        busy: false,
                    });
                    shell.refresh(cx);
                }
                Err(e) => shell.show_hint(Hint::text(format!("No se puede restaurar: {e}")), cx),
            })
            .ok();
        })
        .detach();
    }

    /// The user confirmed: restores the whole tree (git_svc first takes an "antes de restaurar"
    /// checkpoint, so this can be undone with another restore).
    pub(super) fn confirm_restore(&mut self, cx: &mut Context<Self>) {
        let Some(r) = &mut self.prompts.restore else {
            return;
        };
        if r.busy {
            return;
        }
        r.busy = true;
        let (dir, id) = (r.cwd.clone(), r.id.clone());
        self.refresh(cx);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let repo = git_svc::Repo::discover(&dir)
                        .map_err(|e| e.to_string())?
                        .ok_or("no es un repositorio git")?;
                    repo.restore_checkpoint(&id, git_svc::RestoreMode::All)
                        .map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |shell, cx| {
                shell.prompts.restore = None;
                let text = match res {
                    Ok(rep) => format!(
                        "Checkpoint restaurado: {} archivos recuperados, {} borrados",
                        rep.restored.len(),
                        rep.deleted.len()
                    ),
                    Err(e) => format!("No se pudo restaurar: {e}"),
                };
                shell.show_hint(Hint::text(text), cx);
                shell.after_git_operation(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn restore_overlay(
        &self,
        r: &RestoreConfirm,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let (cancel, go) = (cx.entity(), cx.entity());
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .max_h(px(180.0))
            .overflow_hidden();
        for w in r.warnings.iter().take(MAX_RESTORE_LINES) {
            list = list.child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(w.clone())),
            );
        }
        let more = r.warnings.len().saturating_sub(MAX_RESTORE_LINES);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla { h: 0.0, s: 0.0, l: 0.0, a: 0.4 })
            .child(
                Card::new(&self.theme)
                    .radius(Radius::MD)
                    .p_4()
                    .w(px(460.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(div().text_size(px(ty.ui_size_lg)).text_color(c.text).child("¿Restaurar el checkpoint?"))
                    .child(div().text_size(px(ty.ui_size_md)).text_color(c.muted).child(
                        "Los archivos del proyecto vuelven a ese punto. Antes se guarda un checkpoint \"antes de restaurar\" para poder deshacerlo.",
                    ))
                    .child(list)
                    .children((more > 0).then(|| {
                        div().text_size(px(ty.ui_size_sm)).text_color(c.outline).child(SharedString::from(format!("… y {more} más")))
                    }))
                    .children(r.stat.clone().map(|s| {
                        div()
                            .max_h(px(90.0))
                            .overflow_hidden()
                            .font_family(self.theme.typography.mono_family)
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(s))
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(8.0))
                            .child(Button::ghost("restore-cancel", &self.theme, "Cancelar").on_click(move |_, _, cx| {
                                cancel.update(cx, |s, cx| {
                                    s.prompts.restore = None;
                                    s.refresh(cx);
                                });
                            }))
                            .child(
                                Button::primary("restore-go", &self.theme, if r.busy { "Restaurando…" } else { "Restaurar" })
                                    .on_click(move |_, _, cx| go.update(cx, |s, cx| s.confirm_restore(cx))),
                            ),
                    ),
            )
    }

    // ------------------------------------------------------------------------------------
    // "Nueva pestaña" menu (Ctrl+N): Terminal / Chat
    // ------------------------------------------------------------------------------------

    /// Ctrl+N and the sidebar's "Nueva pestaña": a small menu. Ctrl+Shift+N skips it.
    pub(crate) fn open_new_tab_menu(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.prompts.new_tab_menu = true;
        self.chrome.titlebar.update(cx, |t, cx| t.close_menus(cx));
        self.refresh(cx);
    }

    pub(super) fn close_new_tab_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.prompts.new_tab_menu {
            return;
        }
        self.prompts.new_tab_menu = false;
        if let Some(slot) = self.active_id().and_then(|id| self.slot(id)) {
            slot.handle.focus(window, cx);
        }
        self.refresh(cx);
    }

    fn pick_new_tab(&mut self, chat: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.prompts.new_tab_menu = false;
        if chat {
            let project = self.new_chat_project(cx);
            self.new_chat_tab(project, window, cx);
        } else {
            self.new_tab_here(window, cx);
        }
        self.refresh(cx);
    }
    /// The menu, anchored under the sidebar's "Nueva pestaña" row (or the top-left corner when the
    /// layout has no unified sidebar). `Menu` flips and clamps it inside the window, handles the
    /// keyboard (arrows, type-ahead, Esc) and dismisses on an outside press.
    pub(super) fn new_tab_menu_el(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let _ = window;
        let l = &self.eff.layout;
        let left_w = Self::sidebar_zone_w(l, store::SidebarSide::Left);
        let unified = Self::is_unified(l) && left_w > 0.0;
        let x = Self::rail_w(l) + if left_w > 0.0 { 18.0 } else { 12.0 };
        let y = TITLEBAR_H + if unified { 42.0 } else { 6.0 };
        let (a, b, dismiss) = (cx.entity(), cx.entity(), cx.entity());
        let items = vec![
            // Where the new tab goes: the selected project, or the current folder.
            ui_kit::MenuItem::label(format!("Destino · {}", self.dest().line())),
            ui_kit::MenuItem::action("nt-terminal", "Terminal")
                .icon(Icon::Terminal)
                .shortcut("Ctrl+Shift+N")
                .on_select(move |window, cx| {
                    a.update(cx, |s, cx| s.pick_new_tab(false, window, cx))
                }),
            ui_kit::MenuItem::action("nt-chat", "Chat")
                .icon(Icon::Agents)
                .on_select(move |window, cx| {
                    b.update(cx, |s, cx| s.pick_new_tab(true, window, cx))
                }),
        ];
        div()
            .id("new-tab-menu")
            .absolute()
            .inset_0()
            .child(
                ui_kit::Menu::new("new-tab-menu-list", &self.theme)
                    .open(true)
                    .min_width(250.0)
                    .items(items)
                    .on_dismiss(move |window, cx| {
                        dismiss.update(cx, |s, cx| s.close_new_tab_menu(window, cx));
                    })
                    .trigger(
                        div()
                            .id("new-tab-anchor")
                            .absolute()
                            .left(px(x))
                            .top(px(y))
                            .size(px(1.0)),
                    ),
            )
            .into_any_element()
    }
}
