//! Starting team runs for the MCP server: one `selachi-agent team run --json` **child process per
//! request**, for the same reasons as [`super::runs`] (each team coordinator and each role run get the
//! environment of their own run; a crash or a kill cannot take the server down). The coordinator in turn
//! starts one `selachi-agent run` per role.

use std::collections::VecDeque;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::policy::ENV_CHANNEL;
use crate::registry::Registry;
use crate::teams::cli::TEAM_ID_MARKER;
use crate::teams::record::{TeamRecord, TeamStatus};

use super::runs::agent_exe;
use super::CallState;

const ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(120);
const CANCEL_GRACE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);

/// What `run_team` asked for (already validated).
#[derive(Debug, Clone)]
pub struct TeamSpec {
    pub team: String,
    pub task: String,
    pub cwd: PathBuf,
    pub files: Option<Vec<String>>,
    pub all: bool,
    pub budget_tokens: Option<u64>,
    pub background: bool,
}

pub enum TeamStarted {
    /// The team ended (or could not start) before this call returned.
    Finished(Box<TeamRecord>),
    /// `async`: in flight; poll with `team_status`.
    Background { team_run_id: String },
}

/// Command-line arguments of the child (`--flag=value` and `--` keep a hostile value from being a flag).
pub fn child_args(spec: &TeamSpec) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "team".into(),
        "run".into(),
        "--json".into(),
        "--announce-team-id".into(),
        format!("--cwd={}", spec.cwd.display()),
    ];
    if let Some(f) = &spec.files {
        a.push(format!("--files={}", f.join(",")));
    }
    if spec.all {
        a.push("--all".into());
    }
    if let Some(b) = spec.budget_tokens {
        a.push(format!("--budget-tokens={b}"));
    }
    a.push("--".into());
    a.push(spec.team.clone());
    // the task travels on stdin
    a.push("-".into());
    a
}

#[derive(Default)]
struct Announce {
    id: Mutex<Option<String>>,
    cv: Condvar,
}

/// Run (or start) the team. Blocks until it ends unless `spec.background`.
pub fn start(
    spec: &TeamSpec,
    state: &CallState,
    registry: &Registry,
) -> Result<TeamStarted, String> {
    let exe = agent_exe()?;
    let mut cmd = Command::new(&exe);
    cmd.args(child_args(spec))
        .env(ENV_CHANNEL, "mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    agents_driver::proc::hide_window(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    let pid = child.id();
    if let Some(mut stdin) = child.stdin.take() {
        let task = spec.task.clone();
        std::thread::spawn(move || {
            let _ = stdin.write_all(task.as_bytes());
        });
    }
    let announce = Arc::new(Announce::default());
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    if let Some(err) = child.stderr.take() {
        let (announce, tail) = (announce.clone(), tail.clone());
        std::thread::spawn(move || {
            for raw in std::io::BufReader::new(err).split(b'\n') {
                let Ok(raw) = raw else { break };
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches('\r');
                if let Some(id) = line.strip_prefix(TEAM_ID_MARKER) {
                    *announce.id.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(id.trim().to_string());
                    announce.cv.notify_all();
                } else {
                    let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                    if t.len() >= 20 {
                        t.pop_front();
                    }
                    t.push_back(line.to_string());
                }
            }
        });
    }
    let stdout = child.stdout.take();
    let out_thread = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(mut o) = stdout {
            let _ = o.read_to_end(&mut s);
        }
        String::from_utf8_lossy(&s).into_owned()
    });

    let started = Instant::now();
    let mut cancel_at: Option<Instant> = None;
    let mut announced: Option<String> = None;
    loop {
        if announced.is_none() {
            announced = announce
                .id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for the team coordinator: {e}")),
        }
        if spec.background {
            if let Some(id) = &announced {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(TeamStarted::Background {
                    team_run_id: id.clone(),
                });
            }
            if started.elapsed() > ANNOUNCE_TIMEOUT {
                let _ = proc_svc::terminate_tree(pid, Duration::from_millis(500));
                return Err("the team did not start within 120 s; it was stopped".into());
            }
        }
        if state.is_cancelled() {
            match (&announced, cancel_at) {
                (Some(id), None) => {
                    let _ = registry.request_team_cancel(id);
                    cancel_at = Some(Instant::now() + CANCEL_GRACE);
                }
                (None, None) => {
                    let _ = proc_svc::terminate_tree(pid, Duration::from_millis(500));
                    cancel_at = Some(Instant::now() + CANCEL_GRACE);
                }
                (_, Some(deadline)) if Instant::now() > deadline => {
                    let _ = proc_svc::terminate_tree(pid, Duration::from_millis(500));
                }
                _ => {}
            }
        }
        std::thread::sleep(POLL);
    }
    let code = child.wait().ok().and_then(|s| s.code());
    let stdout = out_thread.join().unwrap_or_default();
    let stderr_tail = tail
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    match serde_json::from_str::<TeamRecord>(stdout.trim()) {
        Ok(r) => Ok(TeamStarted::Finished(Box::new(r))),
        Err(_) => {
            // the coordinator may have saved a record even if it could not print it
            if let Some(id) = &announced {
                if let Ok(r) = registry.load_team(id) {
                    return Ok(TeamStarted::Finished(Box::new(r)));
                }
            }
            Err(format!(
                "the team coordinator exited{} without a result{}",
                code.map(|c| format!(" with code {c}")).unwrap_or_default(),
                if stderr_tail.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", stderr_tail.trim())
                }
            ))
        }
    }
}

/// `true` when the team ended without finishing every role well.
pub fn is_failure(s: TeamStatus) -> bool {
    !matches!(s, TeamStatus::Done | TeamStatus::Running)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_args_are_flag_injection_proof() {
        let spec = TeamSpec {
            team: "--json".into(),
            task: "x".into(),
            cwd: PathBuf::from("C:/my project"),
            files: Some(vec!["a.rs".into(), "b.tsx".into()]),
            all: true,
            budget_tokens: Some(500),
            background: false,
        };
        let a = child_args(&spec);
        assert_eq!(&a[..2], ["team", "run"]);
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(
            &a[dd + 1..],
            ["--json", "-"],
            "the team name and the task marker come after `--`"
        );
        assert!(a.contains(&"--cwd=C:/my project".to_string()));
        assert!(a.contains(&"--files=a.rs,b.tsx".to_string()));
        assert!(a.contains(&"--all".to_string()));
        assert!(a.contains(&"--budget-tokens=500".to_string()));
    }
}
