//! Pure state of the "Tareas" tab: the output of each task run, its problems and its toggles.
//!
//! Nothing here touches gpui or the disk. Output arrives in arbitrary chunks
//! ([`TaskRun::push_output`]); every completed line goes through the incremental
//! `tasks_svc::ProblemScanner` exactly once, so the cost is proportional to the new output and
//! nothing is ever re-scanned. Stored lines and problems are capped.

use std::collections::VecDeque;
use std::path::PathBuf;

use tasks_svc::{Problem, ProblemScanner};

/// Output lines kept per task (the tab shows the tail).
pub const MAX_LINES: usize = 2000;
/// A line without a newline longer than this is flushed as if it had ended.
const MAX_PARTIAL: usize = 4096;
/// Output lines shown in the panel (the last ones).
pub const SHOWN_LINES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    /// Exit code, when the host knows it.
    Exited(Option<i32>),
}

/// One line of output; `problem` is the index into [`TaskRun::problems`] when it is clickable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutLine {
    pub text: String,
    pub problem: Option<usize>,
}

pub struct TaskRun {
    /// Stable id given by the host (the tab / palette run that owns the task).
    pub key: String,
    pub label: String,
    /// Where the task runs; problem paths are relative to it.
    pub cwd: PathBuf,
    pub status: TaskStatus,
    /// "Reiniciar al guardar". Kept in memory (there is no per-task settings store).
    pub restart_on_save: bool,
    lines: VecDeque<OutLine>,
    partial: String,
    scanner: ProblemScanner,
    /// Times the task was (re)started.
    pub runs: u32,
}

impl TaskRun {
    pub fn new(key: impl Into<String>, label: impl Into<String>, cwd: PathBuf) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            cwd,
            status: TaskStatus::Running,
            restart_on_save: false,
            lines: VecDeque::new(),
            partial: String::new(),
            scanner: ProblemScanner::new(),
            runs: 1,
        }
    }

    /// The task started again: output and problems are cleared, the toggle is kept.
    pub fn restart(&mut self) {
        self.lines.clear();
        self.partial.clear();
        self.scanner.clear();
        self.status = TaskStatus::Running;
        self.runs += 1;
    }

    /// Appends a chunk of output (any split: lines may span chunks).
    pub fn push_output(&mut self, chunk: &str) {
        let mut rest = chunk;
        while let Some(i) = rest.find('\n') {
            self.partial.push_str(&rest[..i]);
            self.finish_line();
            rest = &rest[i + 1..];
        }
        self.partial.push_str(rest);
        while self.partial.len() > MAX_PARTIAL {
            let mut at = MAX_PARTIAL;
            while !self.partial.is_char_boundary(at) {
                at -= 1;
            }
            let tail = self.partial.split_off(at);
            self.finish_line();
            self.partial = tail;
        }
    }

    /// Ends the run; an unterminated last line is flushed.
    pub fn finish(&mut self, code: Option<i32>) {
        if !self.partial.is_empty() {
            self.finish_line();
        }
        self.status = TaskStatus::Exited(code);
    }

    fn finish_line(&mut self) {
        let text = std::mem::take(&mut self.partial);
        let text = text.trim_end_matches('\r').to_string();
        let problem = self.scanner.push_line(&text);
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(OutLine { text, problem });
    }

    pub fn problems(&self) -> &[Problem] {
        self.scanner.problems()
    }

    pub fn error_count(&self) -> usize {
        self.scanner.error_count()
    }

    pub fn warning_count(&self) -> usize {
        self.scanner.warning_count()
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The last `n` lines with their problem marks.
    pub fn tail(&self, n: usize) -> impl Iterator<Item = &OutLine> {
        self.lines.iter().skip(self.lines.len().saturating_sub(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> TaskRun {
        TaskRun::new("t1", "cargo build", PathBuf::from("."))
    }

    #[test]
    fn chunks_split_anywhere_give_the_same_lines() {
        let text = "ok\nsrc/a.c:1:2: error: boom\r\nlast";
        let mut a = run();
        a.push_output(text);
        a.finish(Some(1));
        let mut b = run();
        for ch in text.chars() {
            b.push_output(&ch.to_string());
        }
        b.finish(Some(1));
        let la: Vec<_> = a.tail(10).cloned().collect();
        let lb: Vec<_> = b.tail(10).cloned().collect();
        assert_eq!(la, lb);
        assert_eq!(la.len(), 3);
        assert_eq!(la[1].problem, Some(0));
        assert_eq!(la[1].text, "src/a.c:1:2: error: boom");
        assert_eq!(a.status, TaskStatus::Exited(Some(1)));
        assert_eq!((a.error_count(), a.warning_count()), (1, 0));
    }

    #[test]
    fn unfinished_line_waits_for_its_newline() {
        let mut t = run();
        t.push_output("src/a.c:1:2: err");
        assert_eq!(t.line_count(), 0);
        t.push_output("or: boom\n");
        assert_eq!(t.problems().len(), 1);
    }

    #[test]
    fn lines_are_capped_but_problem_indexes_stay_valid() {
        let mut t = run();
        t.push_output("a.c:1:1: error: first\n");
        for i in 0..(MAX_LINES + 10) {
            t.push_output(&format!("line {i}\n"));
        }
        assert_eq!(t.line_count(), MAX_LINES);
        assert_eq!(
            t.problems().len(),
            1,
            "the problem outlives its output line"
        );
    }

    #[test]
    fn huge_line_without_newline_is_flushed() {
        let mut t = run();
        t.push_output(&"x".repeat(MAX_PARTIAL * 2 + 10));
        assert!(t.line_count() >= 1);
        t.finish(None);
        assert!(t.tail(10).all(|l| l.text.len() <= MAX_PARTIAL));
    }

    #[test]
    fn restart_clears_output_but_keeps_the_toggle() {
        let mut t = run();
        t.restart_on_save = true;
        t.push_output("a.c:1:1: warning: w\n");
        t.finish(Some(0));
        t.restart();
        assert_eq!(t.line_count(), 0);
        assert!(t.problems().is_empty());
        assert_eq!(t.status, TaskStatus::Running);
        assert!(t.restart_on_save);
        assert_eq!(t.runs, 2);
    }

    #[test]
    fn tail_returns_the_last_lines() {
        let mut t = run();
        for i in 0..10 {
            t.push_output(&format!("l{i}\n"));
        }
        let v: Vec<_> = t.tail(3).map(|l| l.text.as_str()).collect();
        assert_eq!(v, ["l7", "l8", "l9"]);
    }
}
