//! Dronte bridge in the shell: open chats as targets, results to a draft, `new_chat`, the
//! production strip, notifications, focus, project links and the «Abrir en Dronte» action.
//!
//! The pipe threads never touch GPUI: [`DronteBridge`] forwards their requests to the UI task
//! spawned in `AppShell::build` (`on_dronte_job`). Each request is answered on the UI thread
//! (`LinkReply`), which is what the pipe thread waiting on its oneshot receives.

use super::*;
use std::path::Path;

use crate::dronte::{self, DronteJob, PendingProduction};
use agents_driver::AgentKind;
use chat_core::ThreadId;
use dronte_link::{
    Attachment, ContextEnvironment, DronteContext, Environment, FocusContext, LinkReply,
    LinkRequest, NewChatRequest, QueryNotice, Target, UiCall, error_codes,
};
use ui_chat::ChatTab;
use ui_kit::{Button, Dialog};

/// Identifier Dronte uses for a chat: `chat-<thread id>` once the thread exists, `tab-<entity id>`
/// while it is still a draft without a thread.
pub(crate) fn chat_link_id(thread: Option<ThreadId>, tab: TabId) -> String {
    match thread {
        Some(thread) => format!("chat-{}", thread.0),
        None => format!("tab-{}", tab.as_u64()),
    }
}

mod actions;
mod revision12;

/// One open chat tab (main zone or dock), as the bridge sees it.
pub(crate) struct OpenChat {
    pub tab_id: TabId,
    pub tab: Entity<ChatTab>,
    pub id: String,
    pub title: String,
    pub project: Option<PathBuf>,
    pub agent: Option<AgentKind>,
    pub focused: bool,
}

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Wiring: setting, jobs, presence
    // ------------------------------------------------------------------------------------

    /// Applies the «Conexión con Dronte» setting: starts or stops the server pipe, then links the
    /// selected project. Called at startup and whenever the setting (or the config) changes.
    pub(in crate::app_shell) fn apply_dronte_link(&mut self, cx: &mut Context<Self>) {
        let enabled = self.config.dronte.enabled;
        // «Ruta de Dronte»: what the «Base de datos» panel opens with «Abrir Dronte».
        self.dronte.shared.set_exe(crate::dronte::dronte_exe_path(
            self.config.dronte.path.as_deref().unwrap_or_default(),
        ));
        let result = self.dronte.set_enabled(enabled);
        if let Err(error) = result {
            log::warn!("dronte link: could not start the server pipe: {error}");
            self.show_hint(
                Hint::text(format!("No se pudo abrir la conexión con Dronte: {error}")),
                cx,
            );
        }
        let service = self.dronte.service();
        cx.set_global(ui_chat::DronteClient::from_service(service));
        self.refresh_dronte_views(cx);
        if enabled {
            self.dronte_project_changed(cx);
        } else {
            self.refresh_dronte_strip(cx);
        }
    }

    /// One job from the link threads (UI thread, from the task spawned in `build`).
    pub(super) fn on_dronte_job(
        &mut self,
        job: DronteJob,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match job {
            DronteJob::Presence(present) => {
                self.dronte.set_present(present);
                self.refresh_dronte_views(cx);
                if present {
                    // Dronte just said hello: link the selected project if it is not linked yet.
                    self.dronte_project_changed(cx);
                }
            }
            DronteJob::Call(call) => {
                let call = *call;
                self.dronte.note_job();
                let request = call.request().clone();
                match request {
                    LinkRequest::ListTargets => {
                        call.answer(LinkReply::Targets(self.dronte_targets(cx)));
                    }
                    LinkRequest::SendAttachment { target, attachment } => {
                        self.dronte_send_attachment(call, &target, attachment, cx)
                    }
                    LinkRequest::NewChat(request) => {
                        self.dronte_new_chat(call, request, window, cx)
                    }
                    LinkRequest::ContextChanged(context) => {
                        self.dronte_set_context(context, cx);
                        call.answer(LinkReply::ok());
                    }
                    LinkRequest::QueryFinished(notice) => {
                        self.dronte_notify_query(&notice);
                        call.answer(LinkReply::ok());
                    }
                    LinkRequest::Focus { context } => {
                        self.dronte_focus(context, window, cx);
                        call.answer(LinkReply::ok());
                    }
                }
            }
        }
    }

    /// Repaints every open chat (SQL blocks enable «Abrir en Dronte» from the shared flag) and
    /// the shell chrome.
    fn refresh_dronte_views(&mut self, cx: &mut Context<Self>) {
        for slot in self.tabs.iter().chain(self.dock.as_ref().map(|d| &d.slot)) {
            if let Some(tab) = slot.handle.downcast::<ChatTab>() {
                let view = tab.read(cx).view().clone();
                view.update(cx, |_, cx| cx.notify());
            }
        }
        self.refresh(cx);
    }

    // ------------------------------------------------------------------------------------
    // Open chats
    // ------------------------------------------------------------------------------------

    /// Every open chat tab (main zone in strip order, then the docked one), read for the bridge.
    pub(crate) fn dronte_open_chats(&self, cx: &gpui::App) -> Vec<OpenChat> {
        let active = self.active_id();
        let docked = self.dock.as_ref().map(|d| d.slot.handle.id());
        let mut out = Vec::new();
        let slots = self.tabs.iter().chain(self.dock.as_ref().map(|d| &d.slot));
        for slot in slots {
            let Some(tab) = slot.handle.downcast::<ChatTab>() else {
                continue;
            };
            let tab_id = slot.handle.id();
            let info = slot.handle.info(cx);
            let tab_ref = tab.read(cx);
            let thread = tab_ref.thread_id();
            let view = tab_ref.view().read(cx);
            let record = view.record();
            let spec = view.draft_spec();
            let project = info
                .project_root
                .clone()
                .or_else(|| info.cwd.clone())
                .or_else(|| record.map(|r| r.project_root.clone()))
                .or_else(|| spec.and_then(|s| s.project.clone()));
            let agent = record
                .map(|r| r.agent.clone())
                .or_else(|| spec.map(|s| s.agent.clone()));
            let focused = active == Some(tab_id) || docked == Some(tab_id);
            out.push(OpenChat {
                tab_id,
                tab: tab.clone(),
                id: chat_link_id(thread, tab_id),
                title: info.title.to_string(),
                project,
                agent,
                focused,
            });
        }
        out
    }

    /// Answer to `list_targets`: id, title, project name (or empty), agent (or empty), focused.
    pub(crate) fn dronte_targets(&self, cx: &gpui::App) -> Vec<Target> {
        self.dronte_open_chats(cx)
            .into_iter()
            .map(|chat| Target {
                id: chat.id,
                title: chat.title,
                project: chat
                    .project
                    .as_deref()
                    .map(crate::grouping::project_name)
                    .unwrap_or_default(),
                agent: chat
                    .agent
                    .as_ref()
                    .map(ui_chat::agent_name)
                    .unwrap_or_default()
                    .to_string(),
                focused: chat.focused,
            })
            .collect()
    }

    /// The open chat whose link id is `id` (`chat-<thread>` or `tab-<entity>`).
    fn dronte_find_chat(&self, id: &str, cx: &gpui::App) -> Option<(TabId, Entity<ChatTab>)> {
        self.dronte_open_chats(cx)
            .into_iter()
            .find(|chat| chat.id == id)
            .map(|chat| (chat.tab_id, chat.tab))
    }

    fn dronte_tab_visible(&self, id: TabId) -> bool {
        self.active_id() == Some(id) || self.is_docked(id)
    }

    fn dronte_pulse_tab(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        self.dronte.tab_notice.insert(tab_id);
        self.dronte.tab_pulse.insert(tab_id, ui_kit::motion::now());
        self.refresh(cx);
    }

    /// The user opened `tab_id`: its notice (if any) is done.
    pub(super) fn dronte_clear_notice(&mut self, tab_id: TabId) {
        self.dronte.tab_notice.remove(&tab_id);
        self.dronte.tab_pulse.remove(&tab_id);
    }

    /// The production confirmation dialog (mk_ui `Dialog`), empty while nothing waits.
    pub(super) fn dronte_overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(pending) = &self.dronte.pending_production else {
            return Vec::new();
        };
        vec![self.dronte_production_dialog(pending, cx)]
    }

    fn dronte_production_dialog(
        &self,
        pending: &PendingProduction,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let (cancel, accept, dismiss) = (cx.entity(), cx.entity(), cx.entity());
        let summary = format!(
            "Entorno: producción · Motor: {} · {}",
            pending.attachment.engine,
            ui_chat::rows_chip_label(pending.attachment.rows.len()).replace("Dronte · ", "")
        );
        // Debug selectors on thin wrappers so UI tests can click the real mk_ui buttons by id.
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.0))
            .child(div().debug_selector(|| "dronte-cancel".to_string()).child(
                Button::ghost("dronte-cancel-btn", &theme, "Cancelar").on_click(move |_, _, cx| {
                    cancel.update(cx, |shell, cx| shell.resolve_dronte_production(false, cx))
                }),
            ))
            .child(div().debug_selector(|| "dronte-add".to_string()).child(
                Button::primary("dronte-add-btn", &theme, "Añadir").on_click(move |_, _, cx| {
                    accept.update(cx, |shell, cx| shell.resolve_dronte_production(true, cx))
                }),
            ));
        Dialog::new("dronte-production-dialog", &theme)
            .open(true)
            .width(460.0)
            .title("Resultado de producción — ¿añadirlo al borrador?")
            .description(
                "Dronte ejecutó esta consulta en producción. Se guardará como adjunto en el borrador del chat; no se enviará nada.",
            )
            .on_close(move |_, cx| {
                dismiss.update(cx, |shell, cx| shell.resolve_dronte_production(false, cx))
            })
            .child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(summary)),
            )
            .footer(footer)
            .into_any_element()
    }

    pub(crate) fn dronte_set_context(&mut self, context: DronteContext, cx: &mut Context<Self>) {
        self.dronte.context = Some(context);
        self.refresh_dronte_strip(cx);
    }

    /// Thin red strip «Dronte: producción · <alias>» on the chats of linked projects (same alias
    /// as Dronte's context), or on the focused chat when there is no link; removed on
    /// local / testing / unset.
    pub(crate) fn refresh_dronte_strip(&mut self, cx: &mut Context<Self>) {
        let chats = self.dronte_open_chats(cx);
        let production = self
            .dronte
            .context
            .as_ref()
            .filter(|c| c.environment == ContextEnvironment::Production)
            .map(|c| c.connection_label.clone());
        let mut show: HashMap<TabId, String> = HashMap::new();
        if let Some(alias) = production {
            let linked = |chat: &OpenChat| {
                chat.project
                    .as_deref()
                    .and_then(|path| self.dronte.link_for(path))
                    .and_then(|link| link.connection_label.as_deref())
                    == Some(alias.as_str())
            };
            if chats.iter().any(linked) {
                for chat in chats.iter().filter(|c| linked(c)) {
                    show.insert(chat.tab_id, alias.clone());
                }
            } else if let Some(focused) = chats.iter().find(|c| c.focused) {
                show.insert(focused.tab_id, alias);
            }
        }
        for chat in chats {
            let alias = show.get(&chat.tab_id).cloned();
            let composer = chat.tab.read(cx).view().read(cx).composer().clone();
            composer.update(cx, |composer, cx| {
                composer.set_dronte_production(alias.as_deref(), cx)
            });
        }
    }

    fn dronte_notify_query(&self, notice: &QueryNotice) {
        let (title, line1, line2) = dronte::query_finished_notification(notice);
        notify::attention_toast(0, &title, &line1, &line2);
    }

    /// Notes under each linked project in the sidebar («Base de datos: <alias> (Dronte)» or the
    /// env-file hint), by project root.
    pub(crate) fn dronte_project_notes(&self) -> HashMap<PathBuf, SharedString> {
        self.dronte
            .links
            .iter()
            .filter_map(|(root, link)| {
                dronte::project_note(link).map(|note| (root.clone(), SharedString::from(note)))
            })
            .collect()
    }

    /// Test seam: replaces the link's pipes/state without going through the config.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn dronte_bridge_mut(&mut self) -> &mut crate::dronte::DronteBridge {
        &mut self.dronte
    }
}
