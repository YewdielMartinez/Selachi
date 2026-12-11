//! Feeds the procs panel's "Tareas" tab from the terminal a palette task runs in.
//!
//! # Design (pull, no per-byte work)
//!
//! Nothing is added to the PTY path. A tracked task observes its terminal view, which already
//! repaints on output and on block changes, and *pulls* the text of its block from the grid when
//! that is useful:
//!
//! * the block finished: the whole output is read once and `task_finished` gets the exit code
//!   (OSC 133);
//! * the block still runs and the "Tareas" sub-view is on screen: the output is read at most every
//!   [`PULL_EVERY`] (4 Hz; a trailing one-shot timer catches the last burst) and only the lines not
//!   fed yet go to `task_output`;
//! * the block runs and the sub-view is hidden: the observer returns before reading anything
//!   (a flag check). Showing the sub-view catches up with one pull.
//!
//! Terminals that run no task have no observer, and nothing here runs while no task is tracked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{Entity, Subscription, Task};
use term_core::{BlockId, BlockState};

use super::*;
use crate::terminal_tab::TerminalTab;

/// Ctrl+C as the terminal receives it.
const CTRL_C: &str = "\x03";

/// Least time between two reads of a running task's output.
const PULL_EVERY: Duration = Duration::from_millis(250);

/// How often a restart looks at whether the interrupted command ended, and for how long.
const RESTART_POLL: Duration = Duration::from_millis(100);
const RESTART_WAIT: Duration = Duration::from_secs(2);

/// Most output read from a block at once (the middle is cut beyond it).
const OUTPUT_CAP: usize = 1 << 20;

/// A task the shell follows: where it runs and how much of its output the tab already has.
struct Track {
    tab: u64,
    label: String,
    line: String,
    cwd: PathBuf,
    /// The newest block before the command was typed: the task's block comes after it.
    after: Option<BlockId>,
    /// Lines of the block already given to the model.
    fed: usize,
    /// Output length at the last read (a line that has not grown since is complete).
    last_len: usize,
    last_pull: Option<Instant>,
    /// Trailing read of the throttle.
    pending: Option<Task<()>>,
    /// Observation of the terminal; `None` once the task ended (the track stays for restarts).
    sub: Option<Subscription>,
}

#[derive(Default)]
pub(in crate::app_shell) struct TaskFeed {
    tracks: HashMap<String, Track>,
    /// The "Tareas" sub-view was on screen the last time the model changed.
    was_visible: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pull {
    /// The terminal repainted or the sub-view appeared.
    Observed,
    /// The throttle's trailing timer.
    Timer,
    /// The terminal is closing: read what is left and end the task.
    Closing,
}

fn task_key(line: &str, cwd: &std::path::Path) -> String {
    format!("{}|{line}", cwd.display())
}

/// The lines of `text` the model has not seen, given `fed` lines already given (updated).
/// The last line may still be growing, so it is held back unless `flush`. Returns the chunk and
/// whether a line was held back. A text with fewer lines than `fed` (the scrollback was trimmed)
/// only lowers the counter.
fn new_lines(text: &str, fed: &mut usize, flush: bool) -> (Option<String>, bool) {
    if text.is_empty() {
        return (None, false);
    }
    let total = text.split('\n').count();
    let ready = if flush { total } else { total - 1 };
    if ready < *fed {
        *fed = ready;
        return (None, false);
    }
    let held = ready < total;
    if ready == *fed {
        return (None, held);
    }
    let mut chunk = text
        .split('\n')
        .skip(*fed)
        .take(ready - *fed)
        .collect::<Vec<_>>()
        .join("\n");
    chunk.push('\n');
    *fed = ready;
    (Some(chunk), held)
}

impl AppShell {
    /// A palette task: types it like a command, then follows it in the "Tareas" tab.
    pub(in crate::app_shell) fn run_task(
        &mut self,
        label: String,
        line: String,
        cwd: Option<PathBuf>,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_tab {
            self.open_tab(cwd.clone(), window, cx);
        } else if let Some(dir) = cwd
            .clone()
            .filter(|d| Some(d) != self.active_cwd(cx).as_ref())
        {
            self.type_in_active(&crate::palette::cd_line(&dir), true, cx);
        }
        let (Some(tab), Some(id)) = (self.active_terminal(), self.active_id()) else {
            return;
        };
        let cwd = cwd
            .or_else(|| self.active_cwd(cx))
            .unwrap_or_else(|| PathBuf::from("."));
        // The baseline goes before the command so the block it starts is found after it.
        self.start_task(&label, &line, cwd, id.as_u64(), &tab, cx);
        tab.update(cx, |t, cx| t.input(&line, true, cx));
    }

    /// Registers the task in the model and observes its terminal.
    fn start_task(
        &mut self,
        label: &str,
        line: &str,
        cwd: PathBuf,
        tab_id: u64,
        tab: &Entity<TerminalTab>,
        cx: &mut Context<Self>,
    ) {
        let Some(procs) = cx.try_global::<Services>().and_then(|s| s.procs()) else {
            return;
        };
        let key = task_key(line, &cwd);
        let after = tab.read(cx).last_block_id(cx);
        let view = tab.read(cx).view().clone();
        let k = key.clone();
        let sub = cx.observe(&view, move |this, _, cx| {
            this.pull_task(&k, Pull::Observed, cx)
        });
        let visible = procs.read(cx).tasks_visible();
        let feed = &mut self.tasks.feed;
        feed.was_visible = visible;
        feed.tracks.insert(
            key.clone(),
            Track {
                tab: tab_id,
                label: label.to_string(),
                line: line.to_string(),
                cwd: cwd.clone(),
                after,
                fed: 0,
                last_len: 0,
                last_pull: None,
                pending: None,
                sub: Some(sub),
            },
        );
        procs.update(cx, |m, cx| m.task_started(&key, label, cwd, cx));
    }

    fn task_tab(&self, tab: u64) -> Option<Entity<TerminalTab>> {
        let id = self.tab_ids().into_iter().find(|t| t.as_u64() == tab)?;
        self.slot(id)?.handle.downcast::<TerminalTab>()
    }

    /// Reads the new output of task `key`'s block and gives it to the model (see the module
    /// docs for when it does anything).
    fn pull_task(&mut self, key: &str, mode: Pull, cx: &mut Context<Self>) {
        let Some(tab_id) = self
            .tasks
            .feed
            .tracks
            .get(key)
            .filter(|t| t.sub.is_some())
            .map(|t| t.tab)
        else {
            return;
        };
        let tab = self.task_tab(tab_id);
        let Some(track) = self.tasks.feed.tracks.get_mut(key) else {
            return;
        };
        if mode == Pull::Timer
            && let Some(t) = track.pending.take()
        {
            t.detach(); // this very task: let it finish
        }
        let Some(procs) = cx.try_global::<Services>().and_then(|s| s.procs()) else {
            return;
        };
        let Some(tab) = tab else {
            return self.end_task(key, None, cx);
        };
        let visible = procs.read(cx).tasks_visible();
        let working = tab.read(cx).is_working();
        // Hidden and running: nothing to do, nothing read.
        if working && !visible && mode != Pull::Closing {
            return;
        }
        if mode == Pull::Observed
            && visible
            && let Some(last) = track.last_pull
            && last.elapsed() < PULL_EVERY
        {
            if track.pending.is_none() {
                let k = key.to_string();
                track.pending = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PULL_EVERY).await;
                    this.update(cx, |shell, cx| shell.pull_task(&k, Pull::Timer, cx))
                        .ok();
                }));
            }
            return;
        }
        let Some(block) = tab.read(cx).task_block(track.after, &track.line, cx) else {
            // The command did not start yet (or the shell has no blocks).
            if mode == Pull::Closing {
                self.end_task(key, None, cx);
            }
            return;
        };
        let finished = block.state != BlockState::Running;
        if !finished && !visible && mode != Pull::Closing {
            return;
        }
        let text = tab.read(cx).block_text(block.id, OUTPUT_CAP, cx);
        let Some(track) = self.tasks.feed.tracks.get_mut(key) else {
            return;
        };
        let mut held = false;
        if let Some(text) = text {
            let flush = finished || mode == Pull::Closing || text.len() == track.last_len;
            track.last_len = text.len();
            let (chunk, was_held) = new_lines(&text, &mut track.fed, flush);
            held = was_held;
            if let Some(chunk) = chunk {
                procs.update(cx, |m, cx| m.task_output(key, &chunk, cx));
            }
        }
        let Some(track) = self.tasks.feed.tracks.get_mut(key) else {
            return;
        };
        track.last_pull = Some(Instant::now());
        if finished || mode == Pull::Closing {
            let code = finished.then_some(block.exit_code).flatten();
            self.end_task(key, code, cx);
        } else if held && track.pending.is_none() {
            // A held-back last line is flushed by one more read if it does not grow.
            let k = key.to_string();
            track.pending = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PULL_EVERY).await;
                this.update(cx, |shell, cx| shell.pull_task(&k, Pull::Timer, cx))
                    .ok();
            }));
        }
    }

    /// The task ended (finished, or its terminal went away): the tab says so and the observation
    /// stops. The track stays so "Reiniciar" can run it again.
    fn end_task(&mut self, key: &str, code: Option<i32>, cx: &mut Context<Self>) {
        if let Some(track) = self.tasks.feed.tracks.get_mut(key) {
            track.sub = None;
            track.pending = None;
        }
        if let Some(procs) = cx.try_global::<Services>().and_then(|s| s.procs()) {
            procs.update(cx, |m, cx| m.task_finished(key, code, cx));
        }
    }

    /// The model changed: when "Tareas" just came on screen, running tasks catch up with one read.
    pub(in crate::app_shell) fn sync_task_feed(&mut self, cx: &mut Context<Self>) {
        if self.tasks.feed.tracks.is_empty() {
            return;
        }
        let Some(procs) = cx.try_global::<Services>().and_then(|s| s.procs()) else {
            return;
        };
        let visible = procs.read(cx).tasks_visible();
        let shown = visible && !self.tasks.feed.was_visible;
        self.tasks.feed.was_visible = visible;
        if shown {
            let keys: Vec<String> = self
                .tasks
                .feed
                .tracks
                .iter()
                .filter(|(_, t)| t.sub.is_some())
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                self.pull_task(&key, Pull::Timer, cx);
            }
        }
    }

    /// A terminal is about to close: its tasks read what is left and end.
    pub(in crate::app_shell) fn tasks_of_closing_tab(&mut self, tab: u64, cx: &mut Context<Self>) {
        if self.tasks.feed.tracks.is_empty() {
            return;
        }
        let keys: Vec<String> = self
            .tasks
            .feed
            .tracks
            .iter()
            .filter(|(_, t)| t.tab == tab && t.sub.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            self.pull_task(&key, Pull::Closing, cx);
        }
    }

    /// `TaskEvent::Restart`: interrupts the command in its terminal, waits for it to end (2 s at
    /// most), types it again and starts the task over. A closed terminal means a new tab.
    pub(in crate::app_shell) fn restart_task(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(track) = self.tasks.feed.tracks.get_mut(key) else {
            return;
        };
        // The interrupted run must not feed the new one.
        track.sub = None;
        track.pending = None;
        let (tab_id, label, line, cwd) = (
            track.tab,
            track.label.clone(),
            track.line.clone(),
            track.cwd.clone(),
        );
        let Some(tab) = self.task_tab(tab_id) else {
            return self.run_task(label, line, Some(cwd), true, window, cx);
        };
        if !tab.read(cx).is_working() {
            return self.rerun_task(&label, &line, cwd, tab_id, &tab, cx);
        }
        tab.update(cx, |t, cx| t.input(CTRL_C, false, cx));
        cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            let mut second_ctrl_c = false;
            while waited < RESTART_WAIT {
                cx.background_executor().timer(RESTART_POLL).await;
                waited += RESTART_POLL;
                let Ok(still) = this.update(cx, |shell, cx| {
                    shell
                        .task_tab(tab_id)
                        .map(|t| t.read(cx).is_working())
                        .unwrap_or(false)
                }) else {
                    return;
                };
                if !still {
                    break;
                }
                if !second_ctrl_c && waited >= RESTART_WAIT / 2 {
                    second_ctrl_c = true;
                    this.update(cx, |shell, cx| {
                        if let Some(t) = shell.task_tab(tab_id) {
                            t.update(cx, |t, cx| t.input(CTRL_C, false, cx));
                        }
                    })
                    .ok();
                }
            }
            this.update(cx, |shell, cx| match shell.task_tab(tab_id) {
                // Still running after two Ctrl+C: typing now would feed the line to that
                // process's stdin, so the restart is dropped instead.
                Some(tab) if tab.read(cx).is_working() => {
                    log::warn!("tarea: no terminó tras Ctrl+C, reinicio cancelado")
                }
                Some(tab) => shell.rerun_task(&label, &line, cwd, tab_id, &tab, cx),
                None => log::debug!("tarea: su terminal se cerró durante el reinicio"),
            })
            .ok();
        })
        .detach();
    }

    fn rerun_task(
        &mut self,
        label: &str,
        line: &str,
        cwd: PathBuf,
        tab_id: u64,
        tab: &Entity<TerminalTab>,
        cx: &mut Context<Self>,
    ) {
        self.start_task(label, line, cwd, tab_id, tab, cx);
        tab.update(cx, |t, cx| t.input(line, true, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::new_lines;

    #[test]
    fn running_output_holds_back_the_last_line_until_it_stops_growing() {
        let mut fed = 0;
        let (chunk, held) = new_lines("a\nb\nc", &mut fed, false);
        assert_eq!((chunk.as_deref(), held, fed), (Some("a\nb\n"), true, 2));
        // Same text again: nothing new, still held.
        assert_eq!(new_lines("a\nb\nc", &mut fed, false), (None, true));
        // Not growing: flushed.
        let (chunk, held) = new_lines("a\nb\nc", &mut fed, true);
        assert_eq!((chunk.as_deref(), held, fed), (Some("c\n"), false, 3));
    }

    #[test]
    fn only_the_lines_after_the_fed_ones_are_returned() {
        let mut fed = 1;
        let (chunk, _) = new_lines("a\nb\nc\nd", &mut fed, true);
        assert_eq!(chunk.as_deref(), Some("b\nc\nd\n"));
        assert_eq!(fed, 4);
        assert_eq!(new_lines("a\nb\nc\nd", &mut fed, true), (None, false));
    }

    #[test]
    fn a_shrunk_output_lowers_the_counter_and_feeds_nothing() {
        let mut fed = 10;
        assert_eq!(new_lines("x\ny\nz", &mut fed, false), (None, false));
        assert_eq!(fed, 2);
        assert_eq!(new_lines("", &mut fed, true), (None, false));
    }
}
