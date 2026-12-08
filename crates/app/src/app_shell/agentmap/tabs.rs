//! Opening the map (dock or tab), where it goes, its visibility and the project/tab context it is
//! fed. Moved out of `agentmap.rs`.

use super::*;
use chat_core::ThreadId;
use gpui::Window;
use ui_agentmap::MapPlacement;
use crate::splits::pane_count;

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Entry points
    // ------------------------------------------------------------------------------------

    /// Docks the map on the right (or opens it as an overlay when the window is narrow) and makes
    /// sure the chat database is opening: the map reads the threads from it.
    ///
    /// Where it opens is the user's last choice (`placement` of the map's preferences): the right
    /// dock, or a tab of the main zone.
    pub(in crate::app_shell) fn show_agentmap(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.ensure(cx));
        self.sync_agentmap_context(cx);
        self.sync_agentmap_models(cx);
        if self.agentmap_placement(cx) == MapPlacement::Tab {
            self.show_agentmap_tab_soon(cx);
            return;
        }
        if !self.right_panel_active(&panel_id()) {
            self.toggle_right_panel(panel_id(), cx);
        }
    }

    /// Feeds the "Continuar con otro" selector with the models known for each agent: Claude's
    /// fixed catalogue plus the cache the chat model picker fills. Read off the UI thread; no
    /// process is started here.
    fn sync_agentmap_models(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let task = cx.background_spawn(async move {
            let cached = store::paths::app_data_dir()
                .map(|dir| agents_driver::catalog::load(&dir))
                .ok();
            let mut choices: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for (id, _) in ui_agentmap::RETRY_AGENTS {
                let list = if id == "claude" {
                    ui_chat::claude_catalog()
                        .into_iter()
                        .map(|m| (m.id, m.label))
                        .collect()
                } else {
                    cached
                        .as_ref()
                        .and_then(|c| c.get(id))
                        .map(|a| {
                            a.models
                                .iter()
                                .map(|m| (m.id.clone(), m.label.clone()))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                choices.insert(id.to_string(), list);
            }
            choices
        });
        cx.spawn(async move |_this, cx| {
            let choices = task.await;
            let _ = model.update(cx, |m, cx| m.set_model_choices(choices, cx));
        })
        .detach();
    }

    fn agentmap_placement(&self, cx: &gpui::App) -> MapPlacement {
        self.agentmap_model(cx)
            .map_or(MapPlacement::Dock, |m| m.read(cx).prefs().placement)
    }

    /// The tab that hosts the map, if there is one.
    pub(super) fn agentmap_tab_id(&self) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| {
                t.handle
                    .downcast::<crate::agentmap_tab::AgentMapTab>()
                    .is_some()
            })
            .map(|t| t.handle.id())
    }

    /// Opening a tab needs the window; most entry points of the map do not have it at hand, so the
    /// tab is opened right after (the same turn of the event loop).
    fn show_agentmap_tab_soon(&mut self, cx: &mut Context<Self>) {
        let handle = self.host.window;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(handle, |_, window, cx| {
                this.update(cx, |s, cx| s.open_agentmap_tab(window, cx))
                    .ok();
            });
        })
        .detach();
    }

    /// Brings the map tab forward, creating it the first time.
    pub(in crate::app_shell) fn open_agentmap_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.agentmap_tab_id() {
            self.select_tab(id, window, cx);
            return;
        }
        let class = self.main_class();
        let ctx = self.main_ctx(class, cx);
        let Some(provider) = cx
            .try_global::<panel_api::PanelRegistry>()
            .and_then(|r| r.get(&panel_id()))
        else {
            return;
        };
        let content = provider.build(ctx, window, cx);
        let Ok(view) = content.clone().downcast::<ui_agentmap::AgentMapView>() else {
            return;
        };
        let entity = cx.new(|_| crate::agentmap_tab::AgentMapTab::new(view, content));
        let handle = panel_api::TabHandle::new(entity);
        let id = handle.id();
        self.push_tab(handle, Vec::new(), cx);
        self.show_new_tab(id, window, cx);
    }

    /// The map only listens while it is on screen: a map tab that is not in a visible pane detaches.
    pub(in crate::app_shell) fn sync_agentmap_tab_visibility(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.agentmap_tab_id() else {
            return;
        };
        let visible = self
            .splits
            .panes
            .panes()
            .iter()
            .take(pane_count(self.eff.layout.splits))
            .any(|p| *p == Some(id));
        if let Some(tab) = self
            .slot(id)
            .and_then(|s| s.handle.downcast::<crate::agentmap_tab::AgentMapTab>())
        {
            tab.update(cx, |t, cx| t.set_visible(visible, cx));
        }
        // and the feed of agents launched outside Selachi follows (it runs only while a view is on screen)
        self.sync_agentmap_feed(cx);
    }

    /// «Abrir en pestaña»: the map leaves the dock for a tab and stays there next time.
    pub(in crate::app_shell) fn agentmap_to_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.agentmap_model(cx) {
            m.update(cx, |m, cx| {
                m.update_prefs(|p| p.placement = MapPlacement::Tab, cx)
            });
        }
        if self.right_panel_active(&panel_id()) {
            self.toggle_right_panel(panel_id(), cx);
        }
        self.open_agentmap_tab(window, cx);
    }

    /// «Acoplar a la derecha»: the tab closes and the map goes back to the dock.
    pub(super) fn agentmap_to_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.agentmap_model(cx) {
            m.update(cx, |m, cx| {
                m.update_prefs(|p| p.placement = MapPlacement::Dock, cx)
            });
        }
        if let Some(id) = self.agentmap_tab_id() {
            self.close_tab(id, window, cx);
        }
        if !self.right_panel_active(&panel_id()) {
            self.toggle_right_panel(panel_id(), cx);
        }
    }

    /// "Ver en el mapa" of a "Delegó en…" row: the map on the session of that delegated thread,
    /// with its inspector open.
    /// (The row «Lanzó agy fuera de Selachi» of a parent thread sends its own id: that is not a run, so
    /// the map opens on that session.)
    pub(in crate::app_shell) fn open_agentmap_for_run(&mut self, child: ThreadId, cx: &mut Context<Self>) {
        let is_run = self
            .chat
            .read(cx)
            .hub()
            .is_some_and(|h| h.read(cx).delegation_run(child).is_some());
        if !is_run
            && self
                .agentmap_feed
                .seen
                .contains_key(&NodeKey::Thread(child))
        {
            self.set_agentmap_root(Some(NodeKey::Thread(child)), cx);
            return;
        }
        if let Some(model) = self.agentmap_model(cx) {
            model.update(cx, |m, cx| m.open_run(child, cx));
        }
        self.show_agentmap(cx);
    }

    /// The sidebar's map icon of a parent tab: the map on that tab's session.
    pub(in crate::app_shell) fn open_agentmap_for_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let thread = self
            .slot(tab)
            .and_then(|s| s.handle.downcast::<ui_chat::ChatTab>())
            .and_then(|t| t.read(cx).thread_id());
        let key = thread.map_or_else(|| tab_key(tab), NodeKey::Thread);
        self.set_agentmap_root(Some(key), cx);
    }

    /// The palette's "Mapa de subagentes": the session of the tab in front (the automatic choice
    /// when that tab has no session of its own).
    pub(in crate::app_shell) fn open_agentmap_from_palette(&mut self, cx: &mut Context<Self>) {
        let key = self.active_id().map(|id| {
            self.slot(id)
                .and_then(|s| s.handle.downcast::<ui_chat::ChatTab>())
                .and_then(|t| t.read(cx).thread_id())
                .map_or_else(|| tab_key(id), NodeKey::Thread)
        });
        self.set_agentmap_root(key, cx);
    }

    /// «Limpiar terminados del mapa de subagentes» (palette + toolbar): hides every finished
    /// subagent right away. The registry and the events are untouched.
    pub(in crate::app_shell) fn agentmap_cleanup(&mut self, cx: &mut Context<Self>) {
        if let Some(model) = self.agentmap_model(cx) {
            model.update(cx, |m, cx| m.cleanup_terminated(cx));
        }
    }

    pub(in crate::app_shell) fn set_agentmap_root(&mut self, key: Option<NodeKey>, cx: &mut Context<Self>) {
        if let Some(model) = self.agentmap_model(cx) {
            model.update(cx, |m, cx| m.set_root(key, cx));
        }
        self.show_agentmap(cx);
    }

    /// Feeds the map the project of the active tab (the root of its project; `None` = "Sin
    /// proyecto"). The map filters to it by default. Event-driven: called when the active tab or
    /// its project changes. A map tab does not replace the project of the tab it was opened from.
    fn sync_agentmap_project(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        if self.agentmap_tab_id().is_some() && self.agentmap_tab_id() == self.active_id() {
            return;
        }
        let project = self.active_info(cx).and_then(|i| i.project_root.or(i.cwd));
        model.update(cx, |m, cx| m.set_active_project(project, cx));
    }

    /// Feeds the map the names of the terminal tabs (so a terminal parent reads "api" and not an
    /// opaque id). Only while a map view is on screen: with the map closed this costs one read.
    pub(in crate::app_shell) fn sync_agentmap_context(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        // The project filter follows the active tab even when the map is closed: opening it must
        // already be on the right project.
        self.sync_agentmap_project(cx);
        if model.read(cx).viewers() == 0 && !self.right_panel_active(&panel_id()) {
            return;
        }
        let infos = self.infos(cx);
        let titles = titles_of(&infos);
        let projects = projects_of(&infos);
        model.update(cx, |m, cx| {
            m.set_tab_titles(titles, cx);
            m.set_tab_projects(projects, cx);
        });
    }

    /// The chat database just opened: the map can read threads and listen to them.
    pub(in crate::app_shell) fn agentmap_chat_ready(&mut self, cx: &mut Context<Self>) {
        let (Some(services), Some(hub)) = (
            cx.try_global::<Services>().cloned(),
            self.chat.read(cx).hub(),
        ) else {
            return;
        };
        let store = hub.read(cx).store().clone();
        services
            .agentmap_source
            .set(ui_agentmap::ChatStoreSource::new(store));
        if let Some(agentmap) = services.agentmap() {
            agentmap.update(cx, |m, cx| m.source_ready(cx));
        }
    }
}
