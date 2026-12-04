//! The chat as a dock panel (right / bottom zones) as well as a Main tab.
//!
//! [`ChatPanelProvider`] is the `PanelProvider` the shell registers; its view, [`ChatPanel`], hosts
//! one [`ChatView`] (the same body a [`crate::ChatTab`] shows) that adapts to the width of its
//! zone: the composer collapses its pills to icons below 480 px and the reading column follows
//! the pane. Threads started in a panel are ordinary threads: they appear in the thread list and
//! `ChatEvent`s (open file, diff, terminal...) reach the host through the hub as usual.
//!
//! ```ignore
//! registry.register(ui_chat::ChatPanelProvider::new(hub.clone()));   // PanelProvider "chat"
//! // later, to put a thread in the open panel:
//! panel.update(cx, |p, cx| p.show_thread(thread_id, cx));
//! // or to start a new one in the project of the active tab:
//! panel.update(cx, |p, cx| p.new_draft(Some(project), cx));
//! ```

use std::path::PathBuf;

use chat_core::ThreadId;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Window, div,
};
use panel_api::{PanelCtx, PanelProvider, PanelZone};
use theme::Theme;
use ui_kit::Icon;

use crate::chat_view::{ChatView, ChatViewEvent};
use crate::hub::ChatHub;

/// `PanelProvider::id` of the chat panel.
pub const CHAT_PANEL_ID: &str = "chat";

/// What a hosted chat tells the shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatPanelEvent {
    /// The panel now shows this thread (a draft became a thread, or `show_thread` finished).
    ThreadBound(ThreadId),
}

/// The view of the chat panel: one [`ChatView`] that can be pointed at another thread.
pub struct ChatPanel {
    hub: Entity<ChatHub>,
    theme: Theme,
    view: Entity<ChatView>,
    _sub: Subscription,
}

impl EventEmitter<ChatPanelEvent> for ChatPanel {}

impl ChatPanel {
    /// A panel on the "new chat" screen for `project` (the hub's default project when `None`).
    pub fn new(
        hub: Entity<ChatHub>,
        theme: Theme,
        project: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = Self::draft_view(&hub, theme, project, cx);
        let sub = Self::watch(&view, cx);
        Self {
            hub,
            theme,
            view,
            _sub: sub,
        }
    }

    fn draft_view(
        hub: &Entity<ChatHub>,
        theme: Theme,
        project: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Entity<ChatView> {
        let project = project.or_else(|| hub.read(cx).default_project().map(PathBuf::from));
        let hub = hub.clone();
        cx.new(|cx| ChatView::draft(hub, theme, project, cx))
    }

    fn watch(view: &Entity<ChatView>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(view, |_, _, ev: &ChatViewEvent, cx| match ev {
            ChatViewEvent::Bound(id) => cx.emit(ChatPanelEvent::ThreadBound(*id)),
        })
    }

    fn replace(&mut self, view: Entity<ChatView>, cx: &mut Context<Self>) {
        self._sub = Self::watch(&view, cx);
        // The old body stops listening to the hub right away.
        self.view.update(cx, |v, _| v.release());
        self.view = view;
        cx.notify();
    }

    /// The hosted conversation (its composer, `drop_paths`, `thread_id`...).
    pub fn view(&self) -> &Entity<ChatView> {
        &self.view
    }

    /// The thread shown, `None` on the new-chat screen.
    pub fn thread_id(&self, cx: &App) -> Option<ThreadId> {
        self.view.read(cx).thread_id()
    }

    /// Shows an existing thread (loaded in the background; the old view is released).
    pub fn show_thread(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        if self.thread_id(cx) == Some(id) {
            return;
        }
        let (hub, theme) = (self.hub.clone(), self.theme);
        let view = cx.new(|cx| ChatView::loading(hub, theme, cx));
        let store = self.hub.read(cx).store().clone();
        let task = cx.background_spawn(async move { store.open(id) });
        let weak = view.downgrade();
        cx.spawn(async move |_, cx| {
            let res = task.await;
            let _ = weak.update(cx, |v, cx| match res {
                Ok(rt) => v.bind_runtime(rt, cx),
                Err(e) => v.fail(format!("No se pudo abrir el hilo: {e}"), cx),
            });
        })
        .detach();
        self.replace(view, cx);
    }

    /// Goes back to the new-chat screen, for `project`.
    pub fn new_draft(&mut self, project: Option<PathBuf>, cx: &mut Context<Self>) {
        let view = Self::draft_view(&self.hub, self.theme, project, cx);
        self.replace(view, cx);
    }

    /// Files dropped on the panel (or dragged from the file tree by the shell): mentions and
    /// attachments in its composer.
    pub fn drop_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.view.update(cx, |v, cx| v.drop_paths(paths, cx));
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.view.update(cx, |v, cx| v.set_theme(theme, cx));
    }
}

impl Render for ChatPanel {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .min_w(gpui::px(0.0))
            .child(self.view.clone())
    }
}

/// Registers the chat as a panel: `Right`, `Bottom` and `Main`.
pub struct ChatPanelProvider {
    hub: Entity<ChatHub>,
}

impl ChatPanelProvider {
    pub fn new(hub: Entity<ChatHub>) -> Self {
        Self { hub }
    }
}

impl PanelProvider for ChatPanelProvider {
    fn id(&self) -> panel_api::PanelId {
        panel_api::PanelId::new(CHAT_PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Chat".into()
    }

    fn icon(&self) -> Icon {
        Icon::Agents
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Right, PanelZone::Bottom, PanelZone::Main]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let hub = self.hub.clone();
        let project = ctx.base_dir().map(PathBuf::from);
        cx.new(|cx| ChatPanel::new(hub, ctx.theme, project, cx))
            .into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        match view.clone().downcast::<ChatPanel>() {
            Ok(p) => {
                p.update(cx, |p, cx| p.set_theme(ctx.theme, cx));
                true
            }
            Err(_) => false,
        }
    }
}
