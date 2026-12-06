//! App-wide services shared by the shell and the panels: the process tracker behind the
//! `procs` panel and the orphan pill, the `doctor` model, the one `GitModel` of the git panel and
//! the file tree provider whose events the shell drains.
//!
//! **Optional panels are lazy**: a panel that is switched off in `[panels] disabled` gets no
//! service at all (no model, no watcher, no timer) and the provider is not registered. The
//! services of the panels that are on are still created only when the shell starts, and nothing
//! here reads a repository or a directory until a panel is shown (`GitModel` is lazy; the tree
//! builds its listing on first paint).
//!
//! Nothing runs when a panel is off: the shell guards every use with the accessor (`git()`,
//! `procs()`...) and skips the wiring when it is `None`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui::{App, AppContext as _, Entity, Global};
use proc_svc::Tracker;
use store::config::Panels;
use store::config::panel_ids;
use ui_doctor::DoctorModel;
use ui_git::{ExecMode, GitModel};
use ui_notes::NotesModel;
use ui_procs::{ProcsModel, SharedTracker};
use ui_review::AttentionModel;
use ui_usage::UsageModel;
use ui_viewer::{FileTreeProvider, ViewerEvent};

use crate::terminal_view::JobCtx;

/// One shared [`Tracker`]: every tab registers its job here (`ui_procs::open_owner`). It is part
/// of the shell (orphan tracking), not of the `procs` panel, so it always exists.
#[derive(Clone)]
pub struct Services {
    pub tracker: SharedTracker,
    /// The process panel's model; `None` when the panel is off.
    pub procs: Option<Entity<ProcsModel>>,
    /// The doctor model; `None` when the panel is off.
    pub doctor: Option<Entity<DoctorModel>>,
    /// The git panel's model (one for the app; it follows the project root the shell passes).
    pub git: Option<Entity<GitModel>>,
    /// The usage panel's model; the status-bar monitor tells it when a scan ended.
    pub usage: Option<Entity<UsageModel>>,
    /// The notes model (ui_notes): the panel and the palette share it.
    pub notes: Option<Entity<NotesModel>>,
    /// The attention queue (failed / long commands now; agents and chat later).
    pub attention: Option<Entity<AttentionModel>>,
    /// The "files" panel provider (shared: the shell feeds it git markers). Core: always on.
    pub files: FileTreeProvider,
    /// The searchable command history (`history.db`, ECOSISTEMA 5.7). Written on its own
    /// background thread; `None` when the file could not be opened.
    pub history: Option<history_core::HistoryDb>,
    /// The chat hub (`chat.db` + threads). Created by the shell the first time chat is used, so a
    /// session without chat never opens the database.
    pub chat: Rc<RefCell<Option<Entity<ui_chat::ChatHub>>>>,
    /// The subagent map's model (PLAN section 21.2). It holds no watcher and no task until a map view
    /// is shown. Its chat source is filled when the chat hub opens (`agentmap_source`).
    pub agentmap: Option<Entity<ui_agentmap::AgentMapModel>>,
    pub agentmap_source: crate::agentmap_host::LazySource,
    /// Events of the file tree, taken once by the shell.
    pub viewer_events: Rc<RefCell<Option<UnboundedReceiver<ViewerEvent>>>>,
    /// Requests of delegated agents from the approvals pipe, taken once by the shell. `None` in
    /// tests and when the pipe could not be opened.
    pub approvals_rx: Rc<RefCell<Option<UnboundedReceiver<crate::approvals::ServerEvent>>>>,
}

impl Global for Services {}

impl Services {
    /// Every panel on: the tests' default and the starting point when there is no config.
    #[cfg(test)]
    pub fn new(cx: &mut App) -> Self {
        Self::with_panels(&Panels::all_enabled(), cx)
    }

    /// Creates only the services of the panels that are enabled in `panels`. A disabled panel's
    /// model is never constructed (that is where its watchers, timers and entities would come
    /// from): the shell guards the use with the accessor and skips its wiring.
    pub fn with_panels(panels: &Panels, cx: &mut App) -> Self {
        let tracker: SharedTracker = Arc::new(Mutex::new(Tracker::new()));
        let procs = panels
            .enabled(panel_ids::PROCS)
            .then(|| cx.new(|_| ProcsModel::with_tracker(tracker.clone())));
        let doctor = panels
            .enabled(panel_ids::DOCTOR)
            .then(|| cx.new(|_| DoctorModel::new()));
        let git = panels.enabled(panel_ids::GIT).then(|| {
            cx.new(|_| {
                let mut m = GitModel::new();
                // Confirmed sensitive operations run visibly in a terminal (PLAN section 7).
                m.set_exec_mode(ExecMode::Terminal);
                m
            })
        });
        let usage = panels
            .enabled(panel_ids::USAGE)
            .then(|| cx.new(|_| UsageModel::new()));
        if let (Some(usage), Some(path)) = (usage.clone(), crate::usage_monitor::db_path()) {
            usage.update(cx, |m, cx| m.set_db_path(path.clone(), cx));
            // Live limits: only ever read while the panel is open (`[agents.live_limits]`). Tests
            // never ask the providers, with the developer's credentials or not.
            #[cfg(not(test))]
            usage.update(cx, |m, cx| {
                m.set_live_source(Arc::new(ui_usage::OnlineLimits::new(Some(path))), cx)
            });
        }
        let notes = panels
            .enabled(panel_ids::NOTES)
            .then(|| cx.new(|_| NotesModel::new(ui_notes::global_notes_dir())));
        let attention = panels
            .enabled(panel_ids::ATTENTION)
            .then(|| cx.new(|_| AttentionModel::new()));
        let (tx, rx) = unbounded();
        let files = FileTreeProvider::new().on_event(move |ev, _| {
            let _ = tx.unbounded_send(ev.clone());
        });
        let agentmap_source = crate::agentmap_host::LazySource::default();
        let agentmap = panels.enabled(panel_ids::AGENTMAP).then(|| {
            let runs_dir = crate::app_shell::data_dir()
                .map(|d| d.join("agent-runs"))
                .unwrap_or_default();
            let source: std::sync::Arc<dyn ui_agentmap::SessionSource> =
                std::sync::Arc::new(agentmap_source.clone());
            cx.new(|_| ui_agentmap::AgentMapModel::new(source, runs_dir))
        });
        // Command history (ECOSISTEMA 5.7): its own store, opened off the UI thread; it keeps the
        // searches cheap and is shared by the terminal and the history overlay.
        let history = history_core::HistoryDb::open_default().ok();
        Self {
            tracker,
            procs,
            doctor,
            git,
            usage,
            notes,
            attention,
            files,
            agentmap,
            agentmap_source,
            history,
            chat: Rc::new(RefCell::new(None)),
            viewer_events: Rc::new(RefCell::new(Some(rx))),
            approvals_rx: Rc::new(RefCell::new(None)),
        }
    }

    /// The git model when the panel is on.
    pub fn git(&self) -> Option<Entity<GitModel>> {
        self.git.clone()
    }

    /// The process model when the panel is on.
    pub fn procs(&self) -> Option<Entity<ProcsModel>> {
        self.procs.clone()
    }

    /// The usage model when the panel is on.
    pub fn usage(&self) -> Option<Entity<UsageModel>> {
        self.usage.clone()
    }

    /// The notes model when the panel is on.
    pub fn notes(&self) -> Option<Entity<NotesModel>> {
        self.notes.clone()
    }

    /// The attention model when the panel is on.
    pub fn attention(&self) -> Option<Entity<AttentionModel>> {
        self.attention.clone()
    }

    /// The agent map model when the panel is on.
    pub fn agentmap(&self) -> Option<Entity<ui_agentmap::AgentMapModel>> {
        self.agentmap.clone()
    }

    /// The doctor model when the panel is on.
    pub fn doctor(&self) -> Option<Entity<DoctorModel>> {
        self.doctor.clone()
    }

    /// Whether the service of `id` exists. Core services always do; an optional panel's service
    /// exists only when the panel is enabled.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn has_service(&self, id: &str) -> bool {
        match id.trim().to_ascii_lowercase().as_str() {
            panel_ids::PROCS => self.procs.is_some(),
            panel_ids::DOCTOR => self.doctor.is_some(),
            panel_ids::GIT => self.git.is_some(),
            panel_ids::USAGE => self.usage.is_some(),
            panel_ids::NOTES => self.notes.is_some(),
            panel_ids::ATTENTION => self.attention.is_some(),
            panel_ids::AGENTMAP => self.agentmap.is_some(),
            panel_ids::FILES | panel_ids::CHAT | "threads" | panel_ids::SETTINGS => true,
            _ => false,
        }
    }
}

/// Gives a new tab its process job (the `procs` panel groups by it) **before** its shell is
/// spawned, so the shell is born inside it. `None` when the tracker is unavailable: the tab then
/// runs untracked, as before.
pub fn open_tab_job(owner: u64, cwd: Option<&std::path::Path>, cx: &mut App) -> Option<JobCtx> {
    let services = cx.try_global::<Services>().cloned()?;
    let label = cwd.map_or_else(|| "Terminal".to_string(), crate::paths::tab_label);
    let meta = proc_svc::OwnerMeta {
        agent: None,
        label,
        cwd: cwd.map(std::path::Path::to_path_buf),
    };
    match ui_procs::open_owner(
        &services.tracker,
        owner,
        meta,
        proc_svc::JobOptions::default(),
    ) {
        Ok(job) => {
            let handle = job.job_handle as isize;
            log::debug!("tab job: owner {owner} handle {handle:#x}");
            if let Some(procs) = services.procs() {
                procs.update(cx, |m, cx| m.watch_job_events(job.events, cx));
            }
            Some(JobCtx {
                tracker: services.tracker.clone(),
                owner,
                handle,
            })
        }
        Err(e) => {
            log::warn!("could not create the process job of a tab: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn a_disabled_panel_creates_no_service(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let panels = Panels::minimal();
            let services = Services::with_panels(&panels, cx);
            for id in [
                panel_ids::GIT,
                panel_ids::PROCS,
                panel_ids::USAGE,
                panel_ids::NOTES,
                panel_ids::ATTENTION,
                panel_ids::AGENTMAP,
                panel_ids::DOCTOR,
            ] {
                assert!(!services.has_service(id), "{id} must not exist");
            }
            assert!(services.git().is_none());
            assert!(services.procs().is_none());
            // Core services are always there.
            assert!(services.has_service(panel_ids::FILES));
            assert!(services.has_service(panel_ids::CHAT));
            assert!(services.has_service(panel_ids::SETTINGS));

            let all = Services::with_panels(&Panels::all_enabled(), cx);
            assert!(all.has_service(panel_ids::GIT));
            assert!(all.git().is_some());
        });
    }
}
