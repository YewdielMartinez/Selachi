//! What is running, and the shared state the panel and the app talk through.
//!
//! [`Runs`] is the pure part: which terminal tab belongs to which launcher, and the state each one
//! is in, derived from what the tabs report (is it still open, is a command running in it).
//! [`Launchers`] is the gpui entity that holds the saved list and the runs; the app shell is its
//! only writer of run state (`started`, `sync`), the panel its only writer of the list.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{App, AppContext as _, Context, Entity, Global};

use crate::model::{Launcher, LauncherFile};
use crate::ports::{self, PortInUse};

/// Where a launcher stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// No tab of its own.
    Stopped,
    /// Its command is running in its tab.
    Running,
    /// Its tab is still open but the command ended (or was stopped): the output stays readable.
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    tab: u64,
    state: RunState,
    /// The command was just typed and the tab has not reported it as started yet: it counts as
    /// running, so a slow shell start does not flash "ended".
    armed: bool,
    /// The first local URL its output announced (cleared on a restart).
    url: Option<String>,
    /// A bind failed because the port was taken (cleared when a URL is announced).
    conflict: Option<PortInUse>,
}

/// Launcher id -> its tab.
#[derive(Clone, Debug, Default)]
pub struct Runs {
    runs: HashMap<u64, Run>,
}

impl Runs {
    pub fn state(&self, id: u64) -> RunState {
        self.runs.get(&id).map_or(RunState::Stopped, |r| r.state)
    }

    pub fn tab(&self, id: u64) -> Option<u64> {
        self.runs.get(&id).map(|r| r.tab)
    }

    /// The local URL its output announced, once.
    pub fn url(&self, id: u64) -> Option<&str> {
        self.runs.get(&id)?.url.as_deref()
    }

    /// The port clash its output announced, once.
    pub fn conflict(&self, id: u64) -> Option<PortInUse> {
        self.runs.get(&id)?.conflict
    }

    /// `id` was just started (or restarted) in `tab`.
    pub fn started(&mut self, id: u64, tab: u64) {
        self.runs.insert(
            id,
            Run {
                tab,
                state: RunState::Running,
                armed: true,
                url: None,
                conflict: None,
            },
        );
    }

    /// Reads a block of `id`'s output: the first local URL it announced is kept (a later URL of
    /// the same run is ignored), and a port clash is noted. Returns whether the run changed.
    pub fn note_output(&mut self, id: u64, text: &str) -> bool {
        let Some(run) = self.runs.get_mut(&id) else {
            return false;
        };
        let Some(signal) = ports::scan(text) else {
            return false;
        };
        match signal {
            ports::Signal::Url(url) => {
                let mut changed = false;
                if run.url.is_none() {
                    run.url = Some(url);
                    changed = true;
                }
                if run.conflict.take().is_some() {
                    changed = true;
                }
                changed
            }
            ports::Signal::PortInUse(conflict) => {
                if run.conflict == Some(conflict) {
                    return false;
                }
                run.conflict = Some(conflict);
                true
            }
        }
    }

    /// Forgets `id` (its launcher was deleted).
    pub fn forget(&mut self, id: u64) {
        self.runs.remove(&id);
    }

    /// Brings every run in line with its tab. `tab_running(tab)` is `None` when the tab is gone,
    /// else whether a command is running in it. Returns whether anything changed.
    pub fn sync(&mut self, tab_running: impl Fn(u64) -> Option<bool>) -> bool {
        let before = self.runs.clone();
        self.runs.retain(|_, run| match tab_running(run.tab) {
            None => false,
            Some(true) => {
                run.state = RunState::Running;
                run.armed = false;
                true
            }
            Some(false) => {
                run.state = if run.armed {
                    RunState::Running
                } else {
                    RunState::Idle
                };
                true
            }
        });
        self.runs != before
    }
}

/// How long a restart waits for the command to end after Ctrl+C before it sends Ctrl+C again.
pub const RESTART_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the second Ctrl+C gets before the command is typed anyway.
pub const RESTART_GRACE: Duration = Duration::from_secs(1);

/// What a restart does at a poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartStep {
    /// Keep waiting.
    Wait,
    /// The command did not end in time: Ctrl+C again.
    CtrlC,
    /// Type the command now.
    Type,
}

/// The wait of a restart: Ctrl+C was just sent and the command is typed again once the tab
/// reports it finished. If it does not within [`RESTART_TIMEOUT`], Ctrl+C is sent once more and,
/// after [`RESTART_GRACE`], the command is typed anyway. Pure: the host feeds it the time that
/// passed and what the tab reports.
#[derive(Clone, Copy, Debug, Default)]
pub struct RestartWait {
    elapsed: Duration,
    resent: bool,
}

impl RestartWait {
    /// `dt` passed since the last poll; `finished` is whether the tab no longer runs the command.
    pub fn poll(&mut self, dt: Duration, finished: bool) -> RestartStep {
        if finished {
            return RestartStep::Type;
        }
        self.elapsed += dt;
        if !self.resent {
            if self.elapsed >= RESTART_TIMEOUT {
                self.resent = true;
                return RestartStep::CtrlC;
            }
        } else if self.elapsed >= RESTART_TIMEOUT + RESTART_GRACE {
            return RestartStep::Type;
        }
        RestartStep::Wait
    }
}

/// What the panel asks of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LauncherAction {
    /// Run it (a new tab, or the one it already has: shown, and the command typed again when it
    /// ended).
    Run(Launcher),
    /// Ctrl+C in its tab. The tab stays open.
    Stop(u64),
    /// Ctrl+C, then the command again in the same tab.
    Restart(Launcher),
}

/// How the panel reaches the app.
pub type HostFn = Rc<dyn Fn(LauncherAction, &mut App)>;

/// The saved list plus the runs, shared by the panel and the app shell.
pub struct Launchers {
    file: LauncherFile,
    runs: Runs,
    /// Someone (the sidebar) wants the panel on a project; the panel takes it.
    request: Option<PanelRequest>,
}

/// «Show the panel on this project» (and open its add form).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelRequest {
    pub project: PathBuf,
    pub form: bool,
}

impl Launchers {
    pub fn new(file: LauncherFile) -> Self {
        Self {
            file,
            runs: Runs::default(),
            request: None,
        }
    }

    /// Asks the panel to show `project` (with its add form when `form`).
    pub fn request_panel(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        self.request = Some(request);
        cx.notify();
    }

    /// The pending request, once.
    pub fn take_request(&mut self) -> Option<PanelRequest> {
        self.request.take()
    }

    pub fn items(&self) -> &[Launcher] {
        self.file.items()
    }

    pub fn get(&self, id: u64) -> Option<&Launcher> {
        self.file.get(id)
    }

    pub fn state(&self, id: u64) -> RunState {
        self.runs.state(id)
    }

    pub fn tab(&self, id: u64) -> Option<u64> {
        self.runs.tab(id)
    }

    /// The URL its running server announced, once.
    pub fn url(&self, id: u64) -> Option<&str> {
        self.runs.url(id)
    }

    /// The port clash it reported, once.
    pub fn conflict(&self, id: u64) -> Option<PortInUse> {
        self.runs.conflict(id)
    }

    /// Feeds a block of `id`'s output to the run (see [`Runs::note_output`]).
    pub fn note_output(&mut self, id: u64, text: &str, cx: &mut Context<Self>) -> bool {
        if self.runs.note_output(id, text) {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Whether any launcher has a tab (the shell skips syncing otherwise).
    pub fn any_run(&self) -> bool {
        self.file
            .items()
            .iter()
            .any(|l| self.runs.tab(l.id).is_some())
    }

    pub fn upsert(&mut self, launcher: Launcher, cx: &mut Context<Self>) -> io::Result<u64> {
        let id = self.file.upsert(launcher);
        cx.notify();
        id
    }

    pub fn remove(&mut self, id: u64, cx: &mut Context<Self>) -> io::Result<()> {
        self.runs.forget(id);
        let res = self.file.remove(id);
        cx.notify();
        res
    }

    pub fn started(&mut self, id: u64, tab: u64, cx: &mut Context<Self>) {
        self.runs.started(id, tab);
        cx.notify();
    }

    pub fn sync(&mut self, tab_running: impl Fn(u64) -> Option<bool>, cx: &mut Context<Self>) {
        if self.runs.sync(tab_running) {
            cx.notify();
        }
    }
}

/// The app's one [`Launchers`].
pub struct LaunchersGlobal(pub Entity<Launchers>);

impl Global for LaunchersGlobal {}

/// Creates the shared list from `launchers.json` and registers it as a global.
pub fn install(cx: &mut App) -> Entity<Launchers> {
    let model = cx.new(|_| Launchers::new(LauncherFile::open_default()));
    cx.set_global(LaunchersGlobal(model.clone()));
    model
}
