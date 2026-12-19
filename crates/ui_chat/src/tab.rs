//! `ChatTab`: the `panel_api::TabModel` of a chat thread. The shell lists it as a pill or as a
//! sidebar row (agent mark, title, model, Working / Waiting / Done, elapsed) and hosts its
//! [`ChatView`] in a pane of the Main zone.
//!
//! Closing the tab stops the thread's agent (the thread stays in the history) after the shell's
//! confirmation when a turn is running.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chat_core::{ChatStore, ThreadId, ThreadRecord, ThreadStatus, ThreadUpdate, UNTITLED, now_ms};
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _, SharedString,
    Subscription, Window,
};
use panel_api::{CloseCheck, TabEvent, TabIcon, TabModel};
use theme::Theme;
use ui_kit::{Icon, RowStatus};

use crate::chat_view::{ChatView, ChatViewEvent};
use crate::columns::ColumnsView;
use crate::compare::{CompareOutcome, CompareView};
use crate::hub::ChatHub;
use crate::options::{agent_name, model_effort_label, model_label};

pub struct ChatTab {
    hub: Entity<ChatHub>,
    view: Entity<ChatView>,
    /// The "Vista en columnas" page shown instead of `view` (2–4 conversations side by side).
    columns: Option<Entity<ColumnsView>>,
    /// The "Comparar agentes" page shown instead of `view` (same prompt sent to several agents).
    compare: Option<Entity<CompareView>>,
    thread: Option<ThreadId>,
    thread_sub: Option<Subscription>,
    /// Opaque tag of a draft started for a task (see [`ChatEvent::ThreadStarted`]).
    origin: Option<String>,
    /// Title proposed for a draft before it has a thread (`new_chat` from Dronte shows it on the
    /// tab until the first message names the thread). Ignored once `record` exists.
    draft_title: Option<String>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<TabEvent> for ChatTab {}

impl ChatTab {
    /// A tab for an existing thread; it loads the thread in the background.
    pub(crate) fn open(
        hub: Entity<ChatHub>,
        theme: Theme,
        store: ChatStore,
        id: ThreadId,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.new(|cx| ChatView::loading(hub.clone(), theme, cx));
        let mut tab = Self::with_view(hub.clone(), view, None, cx);
        tab.listen(id, cx);
        let task = cx.background_spawn(async move { store.open(id) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |tab, cx| {
                tab.view.update(cx, |v, cx| match res {
                    Ok(rt) => v.bind_runtime(rt, cx),
                    Err(e) => v.fail(format!("No se pudo abrir el hilo: {e}"), cx),
                });
                cx.emit(TabEvent::TitleChanged);
                cx.emit(TabEvent::StatusChanged);
                cx.emit(TabEvent::SubtitleChanged);
            });
        })
        .detach();
        tab
    }

    /// A tab with the "¿Qué construimos?" screen (the thread is created on the first message).
    pub(crate) fn draft_with(
        hub: Entity<ChatHub>,
        theme: Theme,
        project: Option<PathBuf>,
        start: crate::options::ChatStart,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.new(|cx| ChatView::draft_with_start(hub.clone(), theme, project, start, cx));
        Self::with_view(hub, view, None, cx)
    }

    /// Like [`Self::draft_with`] with an opaque `origin` tag: when the first message is sent and
    /// the thread exists, the hub emits [`ChatEvent::ThreadStarted`] with it.
    pub(crate) fn tagged_draft_with(
        hub: Entity<ChatHub>,
        theme: Theme,
        project: Option<PathBuf>,
        start: crate::options::ChatStart,
        origin: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.new(|cx| ChatView::draft_with_start(hub.clone(), theme, project, start, cx));
        Self::with_view(hub, view, Some(origin), cx)
    }

    fn with_view(
        hub: Entity<ChatHub>,
        view: Entity<ChatView>,
        origin: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let bound = cx.subscribe(&view, |this, _v, ev: &ChatViewEvent, cx| match ev {
            ChatViewEvent::Bound(id) => {
                let id = *id;
                if this.thread != Some(id) {
                    this.listen(id, cx);
                }
                let me = cx.entity().downgrade();
                this.hub.update(cx, |h, _| h.register_tab(id, me.clone()));
                this.hub.update(cx, |h, _| h.register_active_tab(me));
                if let Some(origin) = this.origin.take() {
                    this.hub
                        .update(cx, |h, cx| h.note_thread_started(id, origin, cx));
                }
                // "Abrir al lado" with no chat open waited for this tab: open it in columns.
                if this.columns.is_none()
                    && let Some(ids) = this.hub.update(cx, |h, _| h.take_pending_columns(id))
                {
                    let (store, theme) = {
                        let h = this.hub.read(cx);
                        (h.store().clone(), h.theme())
                    };
                    this.enter_columns(ids, store, theme, cx);
                }
                cx.emit(TabEvent::TitleChanged);
                cx.emit(TabEvent::StatusChanged);
                cx.emit(TabEvent::SubtitleChanged);
            }
        });
        Self {
            hub,
            view,
            columns: None,
            compare: None,
            thread: None,
            thread_sub: None,
            origin,
            draft_title: None,
            _subs: vec![bound],
        }
    }

    /// Names a draft tab before it has a thread (Dronte's `new_chat` title). The first message
    /// gives the thread its own title as usual.
    pub fn set_draft_title(&mut self, title: String, cx: &mut Context<Self>) {
        let title = title.trim();
        if title.is_empty() || self.thread.is_some() || self.draft_title.as_deref() == Some(title) {
            return;
        }
        self.draft_title = Some(title.to_string());
        cx.emit(TabEvent::TitleChanged);
    }

    fn listen(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.thread = Some(id);
        self.thread_sub = Some(
            cx.subscribe(&self.hub, move |this, _h, u: &ThreadUpdate, cx| {
                if Some(u.thread_id) != this.thread {
                    return;
                }
                if u.changed.status {
                    cx.emit(TabEvent::StatusChanged);
                }
                if u.changed.list {
                    cx.emit(TabEvent::TitleChanged);
                    cx.emit(TabEvent::SubtitleChanged);
                }
            }),
        );
    }

    pub fn view(&self) -> &Entity<ChatView> {
        &self.view
    }

    pub fn thread_id(&self) -> Option<ThreadId> {
        self.thread
    }

    /// The threads the tab shows right now: the columns page's threads, else its own thread.
    pub(crate) fn deck_threads(&self, cx: &App) -> Vec<ThreadId> {
        match &self.columns {
            Some(cols) => cols.read(cx).threads(),
            None => self.thread.into_iter().collect(),
        }
    }

    /// The project of the conversation (the columns page is remembered per project).
    fn project_of(&self, cx: &App) -> Option<PathBuf> {
        self.view
            .read(cx)
            .record()
            .map(|r| r.project_root.clone())
            .or_else(|| {
                self.view
                    .read(cx)
                    .draft_spec()
                    .and_then(|s| s.project.clone())
            })
    }

    /// A columns page says which threads it now shows: remember them for the project.
    pub(crate) fn note_columns_changed(
        &mut self,
        project: Option<PathBuf>,
        ids: Vec<ThreadId>,
        cx: &mut Context<Self>,
    ) {
        let project = project.or_else(|| self.project_of(cx));
        self.hub.update(cx, |h, _| h.set_columns(project, ids));
    }

    /// "Abrir al lado": adds `id` beside this conversation, entering columns mode when needed.
    /// Called from the hub (which also remembers the set), so it never reads the hub here.
    pub(crate) fn open_beside(
        &mut self,
        id: ThreadId,
        store: ChatStore,
        theme: Theme,
        cx: &mut Context<Self>,
    ) {
        if let Some(cols) = self.columns.clone() {
            cols.update(cx, |c, cx| {
                c.add(id, store, theme, false, cx);
            });
            cx.notify();
            return;
        }
        let mut ids: Vec<ThreadId> = Vec::with_capacity(2);
        if let Some(anchor) = self.thread {
            ids.push(anchor);
        }
        if !ids.contains(&id) {
            ids.push(id);
        }
        self.enter_columns(ids, store, theme, cx);
    }

    /// Enters (or replaces) the "Vista en columnas" page for `ids`.
    pub(crate) fn enter_columns(
        &mut self,
        ids: Vec<ThreadId>,
        store: ChatStore,
        theme: Theme,
        cx: &mut Context<Self>,
    ) {
        let project = self.project_of(cx);
        let reuse = self.thread.map(|id| (id, self.view.clone()));
        let tab = cx.entity().downgrade();
        let hub = self.hub.clone();
        let view = cx.new(|cx| {
            ColumnsView::new(hub, theme, store, project, &ids, reuse, tab, true, true, cx)
        });
        if let Some(old) = self.compare.take() {
            old.update(cx, |c, cx| c.release(cx));
        }
        self.columns = Some(view);
        cx.emit(TabEvent::TitleChanged);
        cx.emit(TabEvent::StatusChanged);
        cx.notify();
    }

    /// Shows the "Comparar agentes" page for an already started comparison.
    pub(crate) fn show_compare(
        &mut self,
        project: PathBuf,
        prompt: String,
        outcome: CompareOutcome,
        store: ChatStore,
        theme: Theme,
        cx: &mut Context<Self>,
    ) {
        let tab = cx.entity().downgrade();
        let hub = self.hub.clone();
        let view =
            cx.new(|cx| CompareView::new(hub, theme, store, project, prompt, outcome, tab, cx));
        if let Some(old) = self.columns.take() {
            old.update(cx, |c, cx| c.release(cx));
        }
        self.compare = Some(view);
        cx.emit(TabEvent::TitleChanged);
        cx.emit(TabEvent::StatusChanged);
        cx.notify();
    }

    /// Back to the single conversation: drops whichever page replaced it.
    pub(crate) fn exit_deck(&mut self, cx: &mut Context<Self>) {
        if let Some(cols) = self.columns.take() {
            cols.update(cx, |c, cx| c.release(cx));
        }
        if let Some(cmp) = self.compare.take() {
            cmp.update(cx, |c, cx| c.release(cx));
        }
        cx.emit(TabEvent::TitleChanged);
        cx.emit(TabEvent::StatusChanged);
        cx.notify();
    }

    /// Live metadata: the open runtime's record, else the hub's list entry.
    fn record(&self, cx: &App) -> Option<ThreadRecord> {
        let v = self.view.read(cx);
        v.runtime()
            .map(chat_core::ThreadRuntime::record)
            .or_else(|| {
                self.thread
                    .and_then(|id| self.hub.read(cx).thread(id).cloned())
            })
    }
}

impl TabModel for ChatTab {
    fn title(&self, cx: &App) -> SharedString {
        if self.compare.is_some() {
            return "Comparar agentes".into();
        }
        match self.record(cx) {
            Some(r) => r.display_title().to_string().into(),
            None => self
                .draft_title
                .clone()
                .unwrap_or_else(|| UNTITLED.to_string())
                .into(),
        }
    }

    fn icon(&self, cx: &App) -> TabIcon {
        if self.compare.is_some() {
            return TabIcon::Kind(Icon::Layers);
        }
        if self.columns.is_some() {
            return TabIcon::Kind(Icon::Layout);
        }
        match self.record(cx) {
            Some(r) => TabIcon::Brand(agent_name(&r.agent).into()),
            None => match self.view.read(cx).draft_spec() {
                Some(s) => TabIcon::Brand(agent_name(&s.agent).into()),
                None => TabIcon::Kind(Icon::Agents),
            },
        }
    }

    fn subtitle(&self, cx: &App) -> Option<SharedString> {
        match self.record(cx) {
            Some(r) => Some(
                match model_effort_label(r.model.as_deref(), r.effort.as_deref()) {
                    Some(l) => l.into(),
                    None => chat_core::agent_label(&r.agent).into(),
                },
            ),
            None => self.view.read(cx).draft_spec().map(|s| {
                match model_effort_label(s.model.as_deref(), s.effort.as_deref()) {
                    Some(l) => l.into(),
                    None => model_label(None).into(),
                }
            }),
        }
    }

    fn status(&self, cx: &App) -> Option<RowStatus> {
        match self.record(cx)?.status {
            ThreadStatus::Working => Some(RowStatus::Working),
            ThreadStatus::WaitingForInput => Some(RowStatus::Waiting),
            ThreadStatus::Done => Some(RowStatus::Done),
            ThreadStatus::Error => Some(RowStatus::Error),
            ThreadStatus::Idle => None,
        }
    }

    fn last_activity(&self, cx: &App) -> Option<Instant> {
        let r = self.record(cx)?;
        let age = (now_ms() - r.updated_ms).max(0) as u64;
        Instant::now().checked_sub(Duration::from_millis(age))
    }

    fn cwd(&self, cx: &App) -> Option<PathBuf> {
        match self.record(cx) {
            Some(r) => Some(r.cwd().to_path_buf()),
            None => self
                .view
                .read(cx)
                .draft_spec()
                .and_then(|s| s.project.clone()),
        }
    }

    fn project_root(&self, cx: &App) -> Option<PathBuf> {
        match self.record(cx) {
            Some(r) => Some(r.project_root),
            None => self
                .view
                .read(cx)
                .draft_spec()
                .and_then(|s| s.project.clone()),
        }
    }

    fn tag(&self, cx: &App) -> Option<SharedString> {
        self.record(cx).map(|r| agent_name(&r.agent).into())
    }

    fn content(&self, _cx: &App) -> AnyView {
        if let Some(cmp) = &self.compare {
            return cmp.clone().into();
        }
        if let Some(cols) = &self.columns {
            return cols.clone().into();
        }
        self.view.clone().into()
    }

    fn can_close(&self, cx: &App) -> CloseCheck {
        match self.record(cx) {
            Some(r) if r.status.is_busy() => {
                CloseCheck::Confirm("El agente sigue trabajando; al cerrar la pestaña se detiene (el hilo se conserva).".into())
            }
            _ => CloseCheck::Allow,
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if let Some(cols) = self.columns.take() {
            cols.update(cx, |c, cx| c.release(cx));
        }
        if let Some(cmp) = self.compare.take() {
            cmp.update(cx, |c, cx| c.release(cx));
        }
        self.view.update(cx, |v, _| v.release());
        self.thread_sub = None;
        if let Some(id) = self.thread {
            self.hub.update(cx, |h, _| h.unregister_tab(id));
            let store = self.hub.read(cx).store().clone();
            // Stopping the agent can take a moment (graceful shutdown): not on the UI thread.
            cx.background_spawn(async move { store.close_thread(id) })
                .detach();
        }
    }

    fn focus(&self, window: &mut Window, cx: &App) {
        if let Some(cols) = &self.columns {
            cols.read(cx).focus(window, cx);
        } else if self.compare.is_none() {
            window.focus(&self.view.read(cx).focus_handle(cx));
        }
    }

    fn theme_changed(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.view.update(cx, |v, cx| v.set_theme(theme, cx));
        if let Some(cols) = &self.columns {
            cols.update(cx, |c, cx| c.set_theme(theme, cx));
        }
        if let Some(cmp) = &self.compare {
            cmp.update(cx, |c, cx| c.set_theme(theme, cx));
        }
    }
}
