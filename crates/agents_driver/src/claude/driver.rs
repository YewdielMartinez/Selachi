use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::coalesce::{self, Coalescer};
use crate::proc;
use crate::types::*;

use super::args::{build_args, control_body};
use super::user_message_json;
use super::parse::ClaudeParser;
use super::{Pending, PendingRequest, Reqs};

pub struct ClaudeDriver {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pub(super) child: Arc<Mutex<Child>>,
    tx: UnboundedSender<AgentEvent>,
    pending: Pending,
    interrupted: Arc<AtomicBool>,
    reqs: Reqs,
    next_req: AtomicU64,
    pid: u32,
}

impl ClaudeDriver {
    pub fn spawn(cfg: &ThreadConfig, tx: UnboundedSender<AgentEvent>) -> Result<Self> {
        Self::spawn_with(cfg, tx, &SpawnOpts::default())
    }

    /// [`spawn`](Self::spawn) with [`SpawnOpts`] (Job Object membership).
    pub fn spawn_with(
        cfg: &ThreadConfig,
        tx: UnboundedSender<AgentEvent>,
        opts: &SpawnOpts,
    ) -> Result<Self> {
        let exe = proc::resolve_executable("claude")
            .ok_or_else(|| DriverError::NotFound("claude".into()))?;
        let mut cmd = proc::command_for(&exe);
        cmd.args(build_args(cfg))
            .current_dir(&cfg.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        proc::apply_env(&mut cmd, &cfg.env);
        let mut child = proc::spawn_in_job(&mut cmd, opts.job)?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or(DriverError::Closed)?;
        let stderr = child.stderr.take().ok_or(DriverError::Closed)?;

        let pending = Pending::default();
        let interrupted = Arc::new(AtomicBool::new(false));
        let reqs = Reqs::default();
        let child = Arc::new(Mutex::new(child));

        std::thread::Builder::new()
            .name("claude-stderr".into())
            .spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                    log::warn!("claude stderr: {line}");
                }
            })?;

        {
            let tx = tx.clone();
            let child = child.clone();
            let mut parser =
                ClaudeParser::new(pending.clone(), interrupted.clone()).with_reqs(reqs.clone());
            let lines = coalesce::spawn_line_reader("claude-stdout-io", stdout)?;
            std::thread::Builder::new()
                .name("claude-stdout".into())
                .spawn(move || {
                    let mut co = Coalescer::new(tx.clone());
                    if !coalesce::pump(&lines, &mut co, |l| parser.parse_line(l)) {
                        return; // receiver dropped: nobody listens anymore
                    }
                    let code = wait_exit(&child, Duration::from_secs(5));
                    let _ = tx.unbounded_send(AgentEvent::Exited { code });
                })?;
        }

        Ok(Self {
            stdin: Arc::new(Mutex::new(stdin)),
            child,
            tx,
            pending,
            interrupted,
            reqs,
            next_req: AtomicU64::new(1),
            pid,
        })
    }

    fn write_json(&self, v: &Value) -> Result<()> {
        let mut guard = self.stdin.lock();
        let stdin = guard.as_mut().ok_or(DriverError::Closed)?;
        let mut line = v.to_string();
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .map_err(|_| DriverError::Closed)?;
        stdin.flush().map_err(|_| DriverError::Closed)
    }

    fn emit(&self, ev: AgentEvent) {
        let _ = self.tx.unbounded_send(ev);
    }
}

/// The `control_response` line answering a `can_use_tool` request.
///
/// `Always` adds `updatedPermissions`, the Agent SDK's native "always allow": a
/// `PermissionUpdate` `{type:"addRules", rules:[{toolName}], behavior:"allow",
/// destination:"session"}` (types: <https://code.claude.com/docs/en/agent-sdk/typescript>,
/// `PermissionResult` / `PermissionUpdate`; the shipped binary validates this field too). The
/// rule covers the whole tool for the rest of the Claude session (`session` destination: nothing
/// is written to the user's settings files), so Claude stops sending `can_use_tool` for it.
pub(super) fn permission_response(id: &str, req: &PendingRequest, decision: ApprovalDecision) -> Value {
    let body = match decision {
        ApprovalDecision::Deny => json!({ "behavior": "deny", "message": "Denied by the user" }),
        ApprovalDecision::Allow => json!({ "behavior": "allow", "updatedInput": req.input }),
        ApprovalDecision::Always => json!({
            "behavior": "allow",
            "updatedInput": req.input,
            "updatedPermissions": [{
                "type": "addRules",
                "rules": [{ "toolName": req.tool }],
                "behavior": "allow",
                "destination": "session",
            }],
        }),
    };
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": id, "response": body }
    })
}

/// The `control_response` denying a `can_use_tool` request with a custom message for the agent.
pub(super) fn deny_message_response(id: &str, message: &str) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": id,
            "response": { "behavior": "deny", "message": message } }
    })
}

/// The `control_response` answering an `AskUserQuestion`: the SDK contract is `allow` plus
/// `updatedInput` with an `answers` object (question text -> chosen label(s); a `multiSelect`
/// answer joins its labels with `", "`, and "Otra respuesta…" is the user's own text).
pub(super) fn answer_response(id: &str, req: &PendingRequest, answers: &Value) -> Value {
    let mut input = req.input.clone();
    if let Value::Object(map) = &mut input {
        map.insert("answers".into(), answers.clone());
    }
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": id,
            "response": { "behavior": "allow", "updatedInput": input } }
    })
}

fn wait_exit(child: &Mutex<Child>, grace: Duration) -> Option<i32> {
    let deadline = Instant::now() + grace;
    loop {
        {
            let mut c = child.lock();
            if let Ok(Some(st)) = c.try_wait() {
                return st.code();
            }
            if Instant::now() >= deadline {
                let _ = c.kill();
                return c.wait().ok().and_then(|s| s.code());
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl AgentDriver for ClaudeDriver {
    fn send(&mut self, text: &str) -> Result<()> {
        self.interrupted.store(false, Ordering::SeqCst);
        self.write_json(&user_message_json(text))?;
        self.emit(AgentEvent::Status(AgentStatus::Working));
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        self.interrupted.store(true, Ordering::SeqCst);
        let n = self.next_req.fetch_add(1, Ordering::SeqCst);
        self.write_json(&json!({
            "type": "control_request",
            "request_id": format!("selachi-{n}"),
            "request": { "subtype": "interrupt" }
        }))
    }

    fn approve(&mut self, id: &str, allow: bool) -> Result<()> {
        self.approve_with(
            id,
            if allow {
                ApprovalDecision::Allow
            } else {
                ApprovalDecision::Deny
            },
        )
    }

    fn approve_with(&mut self, id: &str, decision: ApprovalDecision) -> Result<()> {
        let req = self
            .pending
            .lock()
            .remove(id)
            .ok_or_else(|| DriverError::Protocol(format!("unknown approval id {id}")))?;
        self.write_json(&permission_response(id, &req, decision))?;
        self.emit(AgentEvent::Status(AgentStatus::Working));
        Ok(())
    }

    fn deny_with_message(&mut self, id: &str, message: &str) -> Result<()> {
        self.pending
            .lock()
            .remove(id)
            .ok_or_else(|| DriverError::Protocol(format!("unknown approval id {id}")))?;
        self.write_json(&deny_message_response(id, message))?;
        self.emit(AgentEvent::Status(AgentStatus::Working));
        Ok(())
    }

    fn answer(&mut self, id: &str, answers: &Value) -> Result<()> {
        let req = self
            .pending
            .lock()
            .remove(id)
            .ok_or_else(|| DriverError::Protocol(format!("unknown question id {id}")))?;
        self.write_json(&answer_response(id, &req, answers))?;
        self.emit(AgentEvent::Status(AgentStatus::Working));
        Ok(())
    }

    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn caps(&self) -> AgentCaps {
        AgentCaps {
            context_usage: true,
            mcp: true,
            live_mode: true,
        }
    }

    fn control(&mut self, req: ControlRequest) -> Result<()> {
        let (kind, body) = control_body(&req);
        let n = self.next_req.fetch_add(1, Ordering::SeqCst);
        let id = format!("selachi-{n}");
        self.reqs.lock().insert(id.clone(), kind);
        let r = self.write_json(&json!({
            "type": "control_request",
            "request_id": id,
            "request": body,
        }));
        if r.is_err() {
            self.reqs.lock().remove(&id);
        }
        r
    }

    fn shutdown(&mut self) {
        // Closing stdin lets `claude -p` finish and exit by itself.
        self.stdin.lock().take();
        let deadline = Instant::now() + Duration::from_millis(1500);
        loop {
            {
                let mut c = self.child.lock();
                if matches!(c.try_wait(), Ok(Some(_))) {
                    return;
                }
                if Instant::now() >= deadline {
                    proc::kill_tree(self.pid);
                    let _ = c.kill();
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ClaudeDriver {
    fn drop(&mut self) {
        self.shutdown();
    }
}
