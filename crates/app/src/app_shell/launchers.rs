//! The shell's side of the launcher panel (`ui_launcher`): a launcher runs in a terminal tab of its
//! own folder, titled with its name, and keeps that tab for stop / restart / run again.
//!
//! The command is typed at the shell prompt (the tab stays open when it ends, so its output stays
//! readable). Stopping is Ctrl+C; restarting is Ctrl+C and, once the tab reports the command
//! finished, the command again (after 10 s without that: Ctrl+C once more, then the command).
//! Whether a launcher is running is what its tab reports (a command started and not finished),
//! copied into the shared [`ui_launcher::Launchers`] each time the shell refreshes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use gpui::{Context, Window};
use panel_api::{RowStatus, TabId};
use ui_launcher::{
    Launcher, LauncherAction, LaunchersGlobal, PanelRequest, RestartStep, RestartWait, RunState,
};

use super::AppShell;
use crate::terminal_tab::TerminalTab;

const LAUNCHER_PANEL: &str = ui_launcher::PANEL_ID;

/// Ctrl+C as the terminal receives it.
const CTRL_C: &str = "\x03";

/// How often a restart looks at whether its command ended.
const RESTART_POLL: Duration = Duration::from_millis(100);

/// How often a starting launcher's output is read for the local URL it announces.
const URL_POLL: Duration = Duration::from_millis(500);

/// How long after starting the output is watched: servers announce their URL right away, and
/// nothing is read afterwards (no idle cost while a server keeps running).
const URL_WATCH: Duration = Duration::from_secs(60);

/// How much of the output is read each time (the URL is near the top of a server's output).
const URL_OUTPUT_CAP: usize = 16 * 1024;

impl AppShell {
    /// A button of the launcher panel.
    pub(crate) fn launcher_action(
        &mut self,
        action: LauncherAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            LauncherAction::Run(l) => self.launcher_run(l, false, window, cx),
            LauncherAction::Restart(l) => self.launcher_run(l, true, window, cx),
            LauncherAction::Stop(id) => {
                if let Some((_, tab)) = self.launcher_tab(id, cx) {
                    tab.update(cx, |t, cx| t.input(CTRL_C, false, cx));
                }
            }
        }
    }

    /// The tab a launcher runs in, when it still exists.
    fn launcher_tab(
        &self,
        id: u64,
        cx: &mut Context<Self>,
    ) -> Option<(TabId, gpui::Entity<TerminalTab>)> {
        let model = cx.try_global::<LaunchersGlobal>()?.0.clone();
        let tab = model.read(cx).tab(id)?;
        let tab_id = self.tab_ids().into_iter().find(|t| t.as_u64() == tab)?;
        let entity = self.slot(tab_id)?.handle.downcast::<TerminalTab>()?;
        Some((tab_id, entity))
    }

    fn launcher_run(
        &mut self,
        l: Launcher,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = cx.try_global::<LaunchersGlobal>().map(|g| g.0.clone()) else {
            return;
        };
        let state = model.read(cx).state(l.id);
        let (tab_id, tab, restarting) = match self.launcher_tab(l.id, cx) {
            Some((tab_id, tab)) => {
                self.select_tab_in_walk(tab_id, window, cx);
                if state == RunState::Running && !restart {
                    return;
                }
                // Still running: interrupt it and type the command once the tab says it ended.
                let restarting = state == RunState::Running;
                if restarting {
                    tab.update(cx, |t, cx| t.input(CTRL_C, false, cx));
                }
                (tab_id, tab, restarting)
            }
            None => {
                let cwd = l
                    .resolved_cwd()
                    .filter(|c| c.is_dir())
                    .or_else(|| self.new_terminal_cwd(cx))
                    .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from));
                let Some(cwd) = cwd else { return };
                self.open_env_tab(cwd, l.env.clone(), window, cx);
                let Some(tab) = self.active_terminal() else {
                    return;
                };
                let Some(tab_id) = self.active_id() else {
                    return;
                };
                tab.update(cx, |t, cx| t.set_user_title(Some(l.name.clone()), cx));
                (tab_id, tab, false)
            }
        };
        let (id, tab_no) = (l.id, tab_id.as_u64());
        let command = l.command.clone();
        let type_it = move |tab: &gpui::Entity<TerminalTab>, cx: &mut gpui::App| {
            tab.update(cx, |t, cx| {
                t.input_as(&command, true, term_core::CommandOrigin::Task, cx)
            });
        };
        if !restarting {
            model.update(cx, |m, cx| m.started(id, tab_no, cx));
            type_it(&tab, cx);
            Self::watch_launcher_url(id, &tab, cx);
            return;
        }
        let weak = tab.downgrade();
        cx.spawn(async move |_, cx| {
            let mut wait = RestartWait::default();
            loop {
                cx.background_executor().timer(RESTART_POLL).await;
                let Some(tab) = weak.upgrade() else { return };
                // Not running any more (ended, or its tab went away) = finished.
                let finished = cx
                    .update(|cx| model.read(cx).state(id) != RunState::Running)
                    .unwrap_or(true);
                match wait.poll(RESTART_POLL, finished) {
                    RestartStep::Wait => {}
                    RestartStep::CtrlC => {
                        cx.update(|cx| tab.update(cx, |t, cx| t.input(CTRL_C, false, cx)))
                            .ok();
                    }
                    RestartStep::Type => {
                        cx.update(|cx| {
                            model.update(cx, |m, cx| m.started(id, tab_no, cx));
                            type_it(&tab, cx);
                            Self::watch_launcher_url(id, &tab, cx);
                        })
                        .ok();
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// «Ejecutar lanzador…»: the palette opens narrowed to the launchers of the active project
    /// and the global ones.
    pub(super) fn open_launcher_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = cx.try_global::<LaunchersGlobal>().map(|g| g.0.clone()) else {
            return;
        };
        let info = self.active_info(cx);
        let root = info
            .as_ref()
            .and_then(|i| i.project_root.clone().or_else(|| i.cwd.clone()));
        let entries = crate::palette::launcher_entries(model.read(cx).items(), root.as_deref());
        if entries.is_empty() {
            self.show_hint(
                crate::hint::Hint::text(
                    "No hay lanzadores todavía: créalos en el panel Lanzadores",
                ),
                cx,
            );
            return;
        }
        crate::palette::set_launcher_entries(entries);
        self.refresh_palette_actions(cx);
        let ctx = ui_palette::OpenContext {
            cwd: info.as_ref().and_then(|i| i.cwd.clone()),
            project_root: info.and_then(|i| i.project_root),
            tabs: self.infos(cx),
            active_tab: self.active_id(),
            initial: ">Lanzador: ".into(),
        };
        self.palette.update(cx, |p, cx| p.toggle(ctx, window, cx));
    }

    /// A «Lanzador: …» entry of the palette was picked.
    pub(super) fn run_launcher_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = cx.try_global::<LaunchersGlobal>().map(|g| g.0.clone()) else {
            return;
        };
        let launcher = id
            .parse::<u64>()
            .ok()
            .and_then(|id| model.read(cx).get(id).cloned());
        match launcher {
            Some(l) => self.launcher_run(l, false, window, cx),
            None => log::warn!("launcher: el lanzador {id} ya no existe"),
        }
    }

    /// The sidebar's "+" of a project: the panel opens on it with its add form.
    pub(crate) fn launcher_add(
        &mut self,
        project: PathBuf,
        form: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = cx.try_global::<LaunchersGlobal>().map(|g| g.0.clone()) else {
            return;
        };
        model.update(cx, |m, cx| {
            m.request_panel(PanelRequest { project, form }, cx)
        });
        self.show_panel(panel_api::PanelId::new(LAUNCHER_PANEL), window, cx);
    }

    /// Reads the output of a launcher that just started until it announces its local URL (or a
    /// port clash), it stops running, or [`URL_WATCH`] passes.
    fn watch_launcher_url(id: u64, tab: &gpui::Entity<TerminalTab>, cx: &mut gpui::App) {
        let Some(model) = cx.try_global::<LaunchersGlobal>().map(|g| g.0.clone()) else {
            return;
        };
        let weak = tab.downgrade();
        cx.spawn(async move |cx| {
            let mut waited = Duration::ZERO;
            while waited < URL_WATCH {
                cx.background_executor().timer(URL_POLL).await;
                waited += URL_POLL;
                let Some(tab) = weak.upgrade() else { return };
                let done = cx
                    .update(|cx| {
                        let m = model.read(cx);
                        if m.url(id).is_some() || m.conflict(id).is_some() {
                            return true;
                        }
                        if let Some(text) = tab.read(cx).last_block_output(URL_OUTPUT_CAP, cx) {
                            model.update(cx, |m, cx| m.note_output(id, &text, cx));
                        }
                        let m = model.read(cx);
                        m.url(id).is_some() || m.state(id) != RunState::Running
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }
            }
        })
        .detach();
    }

    /// Brings the launchers' run states in line with their tabs (a command started or ended, a
    /// tab closed). Called by [`AppShell::refresh`]; cheap when no launcher has a tab.
    pub(super) fn sync_launchers(&mut self, cx: &mut Context<Self>) {
        let Some(model) = cx.try_global::<LaunchersGlobal>().map(|g| g.0.clone()) else {
            return;
        };
        if !model.read(cx).any_run() {
            return;
        }
        let live: HashMap<u64, bool> = self
            .tabs
            .iter()
            .map(|t| {
                let info = t.handle.info(cx);
                (info.id.as_u64(), info.status == Some(RowStatus::Working))
            })
            .collect();
        model.update(cx, |m, cx| m.sync(|tab| live.get(&tab).copied(), cx));
    }
}
