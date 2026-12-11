//! The model side of the "Tareas" tab: the host feeds task runs and output, the panel reads them
//! and asks for things (open a problem's file, send it to the agent, restart on save); the model
//! answers with [`TaskEvent`]s that the host turns into the real action.
//!
//! # Cost model
//!
//! * Output is parsed incrementally as it arrives (see [`crate::tasks`]); nothing runs while a
//!   task is silent.
//! * "Reiniciar al guardar" off (the default): no watcher, no thread, no task. On: one
//!   `tasks_svc::RestartWatcher` per such task (OS notifications, 300 ms debounce); dropping the
//!   toggle drops the watcher.
//! * File paths of problems are checked on disk only when one is clicked.

use std::collections::HashMap;
use std::path::PathBuf;

use futures::StreamExt;
use gpui::{Context, EventEmitter, Task};
use tasks_svc::{RESTART_DEBOUNCE, RestartWatcher, problem_prompt, resolve_path};

use crate::state::ProcsModel;
use crate::tasks::TaskRun;

/// What the model asks of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskEvent {
    /// Open `path` (it exists) at `line` / `col`: the same route as Ctrl+click in the terminal.
    OpenFile {
        path: PathBuf,
        line: Option<u32>,
        col: Option<u32>,
    },
    /// A clicked problem points at a file that does not exist (relative to the task's cwd).
    FileMissing { file: String },
    /// "Mandar al agente": the prompt (location, message, surrounding output). The host redacts
    /// it and opens the agent chat, like "Arreglar con agente" on a failed block.
    AskAgent { markdown: String, cwd: PathBuf },
    /// A watched file changed: restart the task `key` (then call [`ProcsModel::task_started`]).
    Restart { key: String },
}

impl EventEmitter<TaskEvent> for ProcsModel {}

struct Watch {
    _watcher: RestartWatcher,
    _task: Task<()>,
}

/// All task runs of the tab, the selected one and the live watchers.
#[derive(Default)]
pub(crate) struct TaskBoard {
    pub(crate) runs: Vec<TaskRun>,
    pub(crate) selected: Option<String>,
    watchers: HashMap<String, Watch>,
    /// The "Tareas" sub-view is on screen (set by the panel). The host only reads a task's
    /// terminal output while it is.
    visible: bool,
}

impl TaskBoard {
    pub(crate) fn get(&self, key: &str) -> Option<&TaskRun> {
        self.runs.iter().find(|r| r.key == key)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut TaskRun> {
        self.runs.iter_mut().find(|r| r.key == key)
    }

    pub(crate) fn selected_run(&self) -> Option<&TaskRun> {
        self.selected
            .as_deref()
            .and_then(|k| self.get(k))
            .or_else(|| self.runs.first())
    }
}

impl ProcsModel {
    // ----- reads -------------------------------------------------------------------------

    pub fn task_runs(&self) -> &[TaskRun] {
        &self.tasks.runs
    }

    /// The selected run (the first one when none was picked).
    pub fn selected_task(&self) -> Option<&TaskRun> {
        self.tasks.selected_run()
    }

    /// Whether a file watcher exists for the task (only with "Reiniciar al guardar" on).
    pub fn is_watching(&self, key: &str) -> bool {
        self.tasks.watchers.contains_key(key)
    }

    /// Whether the "Tareas" sub-view is on screen: the host reads a running task's output only
    /// then.
    pub fn tasks_visible(&self) -> bool {
        self.tasks.visible
    }

    /// The panel shows (`true`) or hides the "Tareas" sub-view. Notifies only on a change.
    pub fn set_tasks_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.tasks.visible != visible {
            self.tasks.visible = visible;
            cx.notify();
        }
    }

    // ----- feed (host) -------------------------------------------------------------------

    /// A task started (or started again: the output is cleared, the toggle kept).
    pub fn task_started(&mut self, key: &str, label: &str, cwd: PathBuf, cx: &mut Context<Self>) {
        match self.tasks.get_mut(key) {
            Some(run) => {
                run.restart();
                run.label = label.to_string();
                if run.cwd != cwd {
                    run.cwd = cwd;
                    // The watch follows the cwd.
                    if run.restart_on_save {
                        self.start_watch(key, cx);
                    }
                }
            }
            None => self.tasks.runs.push(TaskRun::new(key, label, cwd)),
        }
        self.tasks.selected = Some(key.to_string());
        cx.notify();
    }

    /// A chunk of the task's output, in any split.
    pub fn task_output(&mut self, key: &str, chunk: &str, cx: &mut Context<Self>) {
        if let Some(run) = self.tasks.get_mut(key) {
            run.push_output(chunk);
            cx.notify();
        }
    }

    pub fn task_finished(&mut self, key: &str, code: Option<i32>, cx: &mut Context<Self>) {
        if let Some(run) = self.tasks.get_mut(key) {
            run.finish(code);
            cx.notify();
        }
    }

    /// The task is gone (its tab closed): its output and its watcher go with it.
    pub fn task_closed(&mut self, key: &str, cx: &mut Context<Self>) {
        self.tasks.watchers.remove(key);
        self.tasks.runs.retain(|r| r.key != key);
        if self.tasks.selected.as_deref() == Some(key) {
            self.tasks.selected = None;
        }
        cx.notify();
    }

    // ----- panel actions -----------------------------------------------------------------

    pub fn select_task(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.tasks.get(key).is_some() {
            self.tasks.selected = Some(key.to_string());
            cx.notify();
        }
    }

    /// "Reiniciar al guardar": on starts the watcher of the task's cwd, off drops it.
    pub fn set_restart_on_save(&mut self, key: &str, on: bool, cx: &mut Context<Self>) {
        let Some(run) = self.tasks.get_mut(key) else {
            return;
        };
        run.restart_on_save = on;
        if on {
            self.start_watch(key, cx);
        } else {
            self.tasks.watchers.remove(key);
        }
        cx.notify();
    }

    fn start_watch(&mut self, key: &str, cx: &mut Context<Self>) {
        self.tasks.watchers.remove(key);
        let Some(run) = self.tasks.get(key) else {
            return;
        };
        let Ok((watcher, mut rx)) = RestartWatcher::start(&run.cwd, RESTART_DEBOUNCE) else {
            // The folder cannot be watched (gone, no permission): the toggle goes back off.
            if let Some(run) = self.tasks.get_mut(key) {
                run.restart_on_save = false;
            }
            return;
        };
        let k = key.to_string();
        let task = cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                if this
                    .update(cx, |m, cx| m.on_restart_signal(&k, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        self.tasks.watchers.insert(
            key.to_string(),
            Watch {
                _watcher: watcher,
                _task: task,
            },
        );
    }

    /// A debounced file change: asks the host to restart the task.
    pub(crate) fn on_restart_signal(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.tasks.get(key).is_some_and(|r| r.restart_on_save) {
            cx.emit(TaskEvent::Restart {
                key: key.to_string(),
            });
        }
    }

    /// Click on a problem (or on its output line): opens its file if it exists. The path is
    /// checked now, with one `stat`; returns whether it was opened.
    pub fn open_problem(&mut self, key: &str, idx: usize, cx: &mut Context<Self>) -> bool {
        let Some(run) = self.tasks.get(key) else {
            return false;
        };
        let Some(p) = run.problems().get(idx) else {
            return false;
        };
        match resolve_path(&run.cwd, &p.file) {
            Some(path) => {
                let (line, col) = (Some(p.line), p.col);
                cx.emit(TaskEvent::OpenFile { path, line, col });
                true
            }
            None => {
                let file = p.file.clone();
                cx.emit(TaskEvent::FileMissing { file });
                false
            }
        }
    }

    /// "Mandar al agente" on a problem.
    pub fn send_problem_to_agent(&mut self, key: &str, idx: usize, cx: &mut Context<Self>) {
        let Some(run) = self.tasks.get(key) else {
            return;
        };
        let Some(p) = run.problems().get(idx) else {
            return;
        };
        let markdown = problem_prompt(&run.label, p);
        let cwd = run.cwd.clone();
        cx.emit(TaskEvent::AskAgent { markdown, cwd });
    }
}
