use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use parking_lot::Mutex;
use serde_json::Value;

use crate::coalesce::{self, Coalescer};
use crate::opencode;
use crate::proc;
use crate::types::*;

use super::protocol::{split_command, Step};
use super::session::AcpSession;

// ---------------------------------------------------------------------------
// Process driver
// ---------------------------------------------------------------------------

/// How to start an ACP agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Label for thread names / logs.
    pub label: String,
}

impl AcpCommand {
    pub fn new(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        let program = program.into();
        let label = program
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("acp")
            .to_string();
        Self {
            program,
            args,
            env: Vec::new(),
            label,
        }
    }

    /// `opencode acp --cwd <cwd> [extra_args]`.
    pub fn opencode(cfg: &ThreadConfig) -> Result<Self> {
        let exe = opencode::resolve().ok_or_else(|| DriverError::NotFound("opencode".into()))?;
        Ok(Self {
            label: "opencode".into(),
            ..Self::new(exe, opencode::acp_args(cfg))
        })
    }

    /// From a command line (`[AgentKind::Acp]`): program is looked up on PATH (the Antigravity
    /// CLI also in `%LOCALAPPDATA%gyin`), `cfg.extra_args` are appended. For `agy` the
    /// arguments go through [`crate::antigravity::finalize_args`] (`acp`, `--disable-telemetry`,
    /// the skip-permissions flag only in `Full`); its effort is a session option, not a flag.
    pub fn from_command_line(command: &str, cfg: &ThreadConfig) -> Result<Self> {
        let mut parts = split_command(command);
        if parts.is_empty() {
            return Err(DriverError::NotFound("(empty ACP command)".into()));
        }
        let prog = parts.remove(0);
        let agy = is_antigravity(command);
        let exe = proc::resolve_executable(&prog)
            .or_else(|| agy.then(crate::antigravity::resolve).flatten())
            .ok_or(DriverError::NotFound(prog))?;
        if agy {
            let label = "agy".to_string();
            return Ok(Self {
                label,
                ..Self::new(exe, crate::antigravity::finalize_args(parts, cfg))
            });
        }
        parts.extend(cfg.extra_args.iter().cloned());
        Ok(Self::new(exe, parts))
    }
}

pub struct AcpDriver {
    session: Arc<Mutex<AcpSession>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Child>>,
    tx: UnboundedSender<AgentEvent>,
    pid: u32,
}

fn write_all(stdin: &Mutex<Option<ChildStdin>>, msgs: &[Value]) -> Result<()> {
    let mut g = stdin.lock();
    let w = g.as_mut().ok_or(DriverError::Closed)?;
    for m in msgs {
        let mut line = m.to_string();
        line.push('\n');
        w.write_all(line.as_bytes())
            .map_err(|_| DriverError::Closed)?;
    }
    w.flush().map_err(|_| DriverError::Closed)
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

impl AcpDriver {
    /// Start `AgentKind::Acp { command }`.
    pub fn spawn_command_line(
        command: &str,
        cfg: &ThreadConfig,
        tx: UnboundedSender<AgentEvent>,
    ) -> Result<Self> {
        Self::spawn_command_line_with(command, cfg, tx, &SpawnOpts::default())
    }

    /// [`spawn_command_line`](Self::spawn_command_line) with [`SpawnOpts`].
    pub fn spawn_command_line_with(
        command: &str,
        cfg: &ThreadConfig,
        tx: UnboundedSender<AgentEvent>,
        opts: &SpawnOpts,
    ) -> Result<Self> {
        Self::spawn_with(&AcpCommand::from_command_line(command, cfg)?, cfg, tx, opts)
    }

    /// Start `opencode acp`.
    pub fn spawn_opencode(cfg: &ThreadConfig, tx: UnboundedSender<AgentEvent>) -> Result<Self> {
        Self::spawn_opencode_with(cfg, tx, &SpawnOpts::default())
    }

    /// [`spawn_opencode`](Self::spawn_opencode) with [`SpawnOpts`].
    pub fn spawn_opencode_with(
        cfg: &ThreadConfig,
        tx: UnboundedSender<AgentEvent>,
        opts: &SpawnOpts,
    ) -> Result<Self> {
        Self::spawn_with(&AcpCommand::opencode(cfg)?, cfg, tx, opts)
    }

    /// Start any ACP agent process and perform the handshake in the background; events
    /// (`SessionStarted`, ...) arrive on the receiver paired with `tx`.
    pub fn spawn(
        cmd: &AcpCommand,
        cfg: &ThreadConfig,
        tx: UnboundedSender<AgentEvent>,
    ) -> Result<Self> {
        Self::spawn_with(cmd, cfg, tx, &SpawnOpts::default())
    }

    /// [`spawn`](Self::spawn) with [`SpawnOpts`] (Job Object membership).
    pub fn spawn_with(
        cmd: &AcpCommand,
        cfg: &ThreadConfig,
        tx: UnboundedSender<AgentEvent>,
        opts: &SpawnOpts,
    ) -> Result<Self> {
        let mut c = proc::command_for(&cmd.program);
        c.args(&cmd.args)
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&cfg.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        proc::apply_env(&mut c, &cfg.env);
        let mut child = proc::spawn_in_job(&mut c, opts.job)?;
        let pid = child.id();
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let stdout = child.stdout.take().ok_or(DriverError::Closed)?;
        let stderr = child.stderr.take().ok_or(DriverError::Closed)?;
        let child = Arc::new(Mutex::new(child));

        let mut session = AcpSession::new(cfg);
        let first = session.start();
        let session = Arc::new(Mutex::new(session));
        write_all(&stdin, &first)?;

        let label = cmd.label.clone();
        {
            let label = label.clone();
            std::thread::Builder::new()
                .name("acp-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                        log::debug!("{label} stderr: {line}");
                    }
                })?;
        }

        {
            let (session, stdin, child, tx) =
                (session.clone(), stdin.clone(), child.clone(), tx.clone());
            let lines = coalesce::spawn_line_reader("acp-stdout-io", stdout)?;
            std::thread::Builder::new()
                .name("acp-stdout".into())
                .spawn(move || {
                    let mut co = Coalescer::new(tx.clone());
                    let alive = coalesce::pump(&lines, &mut co, |line| {
                        let step = session.lock().on_line(line);
                        if !step.outgoing.is_empty() {
                            if let Err(e) = write_all(&stdin, &step.outgoing) {
                                log::warn!("{label}: write failed: {e}");
                            }
                        }
                        step.events
                    });
                    if !alive {
                        return;
                    }
                    let code = wait_exit(&child, Duration::from_secs(5));
                    let _ = tx.unbounded_send(AgentEvent::Exited { code });
                })?;
        }

        Ok(Self {
            session,
            stdin,
            child,
            tx,
            pid,
        })
    }

    fn apply(&self, step: Step) -> Result<()> {
        if !step.outgoing.is_empty() {
            write_all(&self.stdin, &step.outgoing)?;
        }
        for ev in step.events {
            let _ = self.tx.unbounded_send(ev);
        }
        Ok(())
    }

    /// Approve and ask the agent to remember the grant (`allow_always`), when it offers that.
    pub fn approve_always(&mut self, id: &str) -> Result<()> {
        let step = self.session.lock().approve_with(id, true, true)?;
        self.apply(step)
    }

    /// The ACP session id, once `session/new` returned.
    pub fn session_id(&self) -> Option<String> {
        self.session.lock().session_id().map(str::to_string)
    }
}

impl AgentDriver for AcpDriver {
    fn send(&mut self, text: &str) -> Result<()> {
        let step = self.session.lock().user_message(text);
        self.apply(step)
    }

    fn interrupt(&mut self) -> Result<()> {
        let step = self.session.lock().interrupt()?;
        self.apply(step)
    }

    fn approve(&mut self, id: &str, allow: bool) -> Result<()> {
        let step = self.session.lock().approve(id, allow)?;
        self.apply(step)
    }

    fn approve_with(&mut self, id: &str, decision: ApprovalDecision) -> Result<()> {
        let step = self.session.lock().approve_with(
            id,
            decision.allows(),
            decision == ApprovalDecision::Always,
        )?;
        self.apply(step)
    }

    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn caps(&self) -> AgentCaps {
        AgentCaps {
            context_usage: false,
            mcp: false,
            live_mode: !self.session.lock().modes.is_empty(),
        }
    }

    fn control(&mut self, req: ControlRequest) -> Result<()> {
        match req {
            ControlRequest::SetMode(id) => {
                let step = self.session.lock().set_mode(&id)?;
                self.apply(step)
            }
            _ => Err(DriverError::Unsupported(
                "ACP has no such request (the agent reports usage and commands by itself)".into(),
            )),
        }
    }

    fn shutdown(&mut self) {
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

impl Drop for AcpDriver {
    fn drop(&mut self) {
        self.shutdown();
    }
}
