//! Selachi's side of the Dronte bridge inside the app: [`DronteBridge`] (the state the shell
//! owns) and, in [`files`], the pure helpers (attachment Markdown, notification texts). The GPUI
//! wiring lives in `app_shell/dronte.rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use dronte_link::{
    Attachment, DronteContext, LinkConfig, LinkError, LinkReply, LinkService, ProjectLink, UiCall,
};
use futures::channel::mpsc::UnboundedSender;
use panel_api::TabId;
use ui_dronte::DronteShared;

mod files;
pub(crate) use files::{
    dronte_exe_path, link_error_message, parse_agent, parse_attachment_query, project_note,
    query_finished_notification, write_attachment_file, write_diagram_file, write_sql_note,
};

pub(crate) const ATTACHMENT_ACK: &str = "adjunto recibido en el borrador";

/// Jobs the link threads hand to the UI task (through an unbounded channel, no polling).
pub(crate) enum DronteJob {
    /// A Dronte request waiting for the UI thread (it must answer within `ui_timeout`).
    Call(Box<UiCall>),
    /// `dronte_present` changed.
    Presence(bool),
}

/// A production result waiting for the user to confirm it (mk_ui dialog).
pub(crate) struct PendingProduction {
    pub attachment: Attachment,
    /// Tab that will receive the attachment (`tab-<id>` or `chat-<thread>`).
    pub tab: TabId,
    /// The request waiting on the pipe thread; answered when the user decides.
    pub call: UiCall,
    /// Reply sent when the user accepts and the attachment is in the draft.
    pub accepted: LinkReply,
}

/// State of the Dronte link owned by the shell.
pub(crate) struct DronteBridge {
    config: LinkConfig,
    service: Option<Arc<LinkService>>,
    enabled: bool,
    present: bool,
    present_flag: Arc<AtomicBool>,
    ui_tx: UnboundedSender<DronteJob>,
    /// Last `context_changed` received from Dronte.
    pub(crate) context: Option<DronteContext>,
    /// `ProjectLink` by project folder, from the answer to `project_opened`.
    pub(crate) links: HashMap<PathBuf, ProjectLink>,
    /// Project last sent with `project_opened` (not repeated while it is the same).
    pub(crate) project_sent: Option<PathBuf>,
    /// Production result waiting for the confirm dialog.
    pub(crate) pending_production: Option<PendingProduction>,
    /// Tabs that should pulse softly once (one-shot motion-kit ring) and until when.
    pub(crate) tab_pulse: HashMap<TabId, Instant>,
    /// Tabs with a pending notice (cleared when the user opens the tab).
    pub(crate) tab_notice: HashSet<TabId>,
    /// Requests handled on the UI thread (tests assert nothing arrives while Dronte is absent).
    #[cfg(test)]
    pub(crate) jobs_seen: usize,
    /// Live state the «Base de datos» panel reads (service, presence, linked connection, exe).
    pub(crate) shared: DronteShared,
}

impl DronteBridge {
    pub(crate) fn new(
        config: LinkConfig,
        ui_tx: UnboundedSender<DronteJob>,
        present_flag: Arc<AtomicBool>,
        shared: DronteShared,
    ) -> Self {
        Self {
            config,
            service: None,
            enabled: false,
            present: false,
            present_flag,
            ui_tx,
            context: None,
            links: HashMap::new(),
            project_sent: None,
            pending_production: None,
            tab_pulse: HashMap::new(),
            tab_notice: HashSet::new(),
            #[cfg(test)]
            jobs_seen: 0,
            shared,
        }
    }

    /// Tests point the link at unique pipe names (never the user's pipes).
    #[cfg(test)]
    pub(crate) fn set_config(&mut self, config: LinkConfig) {
        self.config = config;
    }

    /// Starts or stops the server pipe with the «Conexión con Dronte» setting. Idempotent.
    pub(crate) fn set_enabled(&mut self, enabled: bool) -> Result<(), LinkError> {
        if enabled == self.enabled && self.service.is_some() == enabled {
            return Ok(());
        }
        if !enabled {
            self.stop();
            return Ok(());
        }
        let service = Arc::new(LinkService::start(self.config.clone())?);
        if let Some(mut calls) = service.take_calls() {
            let tx = self.ui_tx.clone();
            let _ = std::thread::Builder::new()
                .name("selachi-dronte-calls".into())
                .spawn(move || {
                    use futures::StreamExt as _;
                    while let Some(call) = futures::executor::block_on(calls.next()) {
                        if tx.unbounded_send(DronteJob::Call(Box::new(call))).is_err() {
                            break;
                        }
                    }
                });
        }
        let mut presence = service.presence_changes();
        let tx = self.ui_tx.clone();
        let _ = std::thread::Builder::new()
            .name("selachi-dronte-presence".into())
            .spawn(move || {
                use futures::StreamExt as _;
                while let Some(present) = futures::executor::block_on(presence.next()) {
                    if tx.unbounded_send(DronteJob::Presence(present)).is_err() {
                        break;
                    }
                }
            });
        self.service = Some(service.clone());
        self.shared.set_service(Some(service));
        self.enabled = true;
        self.pending_production = None;
        Ok(())
    }

    /// Stops the link: closes the server, cancels open connections and forgets the state.
    pub(crate) fn stop(&mut self) {
        if let Some(service) = self.service.take() {
            service.stop();
        }
        self.shared.set_service(None);
        self.enabled = false;
        self.set_present(false);
        self.pending_production = None;
        self.project_sent = None;
        self.context = None;
        self.links.clear();
    }

    /// The running service (cheap clone), if the link is on.
    pub(crate) fn service(&self) -> Option<Arc<LinkService>> {
        self.service.clone()
    }

    /// Last `dronte_present` mirrored for the UI (asserted by the window tests).
    #[cfg(test)]
    pub(crate) fn present(&self) -> bool {
        self.present
    }

    /// Updates the mirrored presence (also the shared flag SQL blocks read and the panel).
    pub(crate) fn set_present(&mut self, present: bool) {
        self.present = present;
        self.present_flag.store(present, Ordering::SeqCst);
        self.shared.set_present(present);
    }

    #[cfg(test)]
    pub(crate) fn note_job(&mut self) {
        self.jobs_seen += 1;
    }

    #[cfg(not(test))]
    pub(crate) fn note_job(&mut self) {}

    /// The link stored for `path` (compared with [`crate::paths::same_path`]).
    pub(crate) fn link_for(&self, path: &Path) -> Option<&ProjectLink> {
        self.links
            .iter()
            .find(|(root, _)| crate::paths::same_path(root, path))
            .map(|(_, link)| link)
    }
}

/// Pipe names for the current Windows user (`\\.\pipe\selachi-bridge-<usuario>` and
/// `\\.\pipe\dronte-bridge-<usuario>`), exactly as `docs/puente.md` defines them.
pub(crate) fn link_config() -> LinkConfig {
    LinkConfig {
        version: env!("CARGO_PKG_VERSION").into(),
        ..LinkConfig::for_current_user()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_config_uses_the_selachi_and_dronte_pipes_for_the_user() {
        let config = link_config();
        assert!(config.server_pipe.starts_with(r"\\.\pipe\selachi-bridge-"));
        assert!(config.dronte_pipe.starts_with(r"\\.\pipe\dronte-bridge-"));
        assert_eq!(config.app, "selachi");
        assert_eq!(config.version, env!("CARGO_PKG_VERSION"));
    }
}
