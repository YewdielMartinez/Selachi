//! The two verifications the plan engine runs by itself (it does not trust the agent's report):
//!
//! * **scope**: the files a writing task changed must match the task's `scope` (or, when the task
//!   says nothing, its profile's `write_scope`); an empty scope means no limit;
//! * **checks**: the shell commands of the profile and the task, run in the plan worktree with
//!   `cmd /C`, no window, a 10-minute timeout each, the output capped and redacted.
//!
//! The first failing check fails the task; its output is what the retry prompt shows the agent.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::output::cap_chars;
use crate::teams::glob;

use super::record::CheckResult;

/// Longest a check may run.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Longest output tail kept (characters).
pub const MAX_OUTPUT_CHARS: usize = 4_000;
/// Wake-up interval of the wait loop.
const POLL: Duration = Duration::from_millis(50);

/// The files of `files` (project-relative) that do NOT match any of `scope`. An empty scope has no
/// limit and returns nothing.
pub fn scope_violations(scope: &[String], files: &[String]) -> Vec<String> {
    if scope.is_empty() {
        return Vec::new();
    }
    files
        .iter()
        .filter(|f| !scope.iter().any(|p| glob::matches(p, f)))
        .cloned()
        .collect()
}

fn read_all(mut r: impl Read + Send + 'static, sink: std::sync::Arc<std::sync::Mutex<String>>) {
    let mut buf = String::new();
    let _ = r.read_to_string(&mut buf);
    if let Ok(mut s) = sink.lock() {
        s.push_str(&buf);
    }
}

/// Run one check in `dir`. Never panics; a check that cannot even start is a failure with the error as
/// its output.
pub fn run_check(dir: &Path, cmd: &str) -> CheckResult {
    let started = Instant::now();
    let mut command = Command::new("cmd");
    command
        .arg("/C")
        .arg(cmd)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    agents_driver::proc::hide_window(&mut command);
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            return CheckResult {
                cmd: cmd.to_string(),
                ok: false,
                exit_code: None,
                secs: started.elapsed().as_secs_f64(),
                output_tail: format!("cannot run the check: {e}"),
            }
        }
    };
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let err = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let (o, e) = (out.clone(), err.clone());
    let out_thread = child
        .stdout
        .take()
        .map(|h| std::thread::spawn(move || read_all(h, o)));
    let err_thread = child
        .stderr
        .take()
        .map(|h| std::thread::spawn(move || read_all(h, e)));

    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        if started.elapsed() >= CHECK_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            timed_out = true;
            break None;
        }
        std::thread::sleep(POLL);
    };
    if let Some(t) = out_thread {
        let _ = t.join();
    }
    if let Some(t) = err_thread {
        let _ = t.join();
    }
    let stdout = out.lock().map(|s| s.clone()).unwrap_or_default();
    let stderr = err.lock().map(|s| s.clone()).unwrap_or_default();
    let mut text = stdout;
    if !stderr.trim().is_empty() {
        if !text.ends_with('\n') && !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    let text = cap_chars(&store::redact(text.trim_end()).text, MAX_OUTPUT_CHARS);
    let exit_code = status.as_ref().and_then(|s| s.code());
    let ok = status.as_ref().is_some_and(|s| s.success()) && !timed_out;
    let output_tail = if timed_out {
        format!(
            "{text}\n[the check did not finish within {} s and was stopped]",
            CHECK_TIMEOUT.as_secs()
        )
    } else {
        text
    };
    CheckResult {
        cmd: cmd.to_string(),
        ok,
        exit_code,
        secs: started.elapsed().as_secs_f64(),
        output_tail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_is_a_glob_list() {
        let scope = vec!["crates/api/**".to_string(), "tests/*.rs".to_string()];
        let files = vec![
            "crates/api/src/lib.rs".to_string(),
            "tests/a.rs".to_string(),
            "crates/other/src/lib.rs".to_string(),
            "README.md".to_string(),
        ];
        assert_eq!(
            scope_violations(&scope, &files),
            ["crates/other/src/lib.rs", "README.md"]
        );
        assert!(
            scope_violations(&[], &files).is_empty(),
            "no scope = no limit"
        );
    }

    #[test]
    fn a_check_reports_its_exit_code_and_output() {
        let dir = tempfile::tempdir().unwrap();
        let ok = run_check(dir.path(), "echo hola");
        assert!(ok.ok, "{ok:?}");
        assert_eq!(ok.exit_code, Some(0));
        assert!(ok.output_tail.contains("hola"), "{ok:?}");
        let bad = run_check(dir.path(), "exit /b 3");
        assert!(!bad.ok);
        assert_eq!(bad.exit_code, Some(3));
    }
}
