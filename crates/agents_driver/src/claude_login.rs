//! `claude auth login` driven from the app, the way the Claude Code extension does it: the CLI
//! prints an OAuth link, the user signs in in the browser and pastes the code the page shows back
//! (`Paste code here if prompted >`), and the CLI stores the credentials itself.
//!
//! Three pieces, the first two pure: [`LoginScanner`] (CLI output -> [`LoginEvent`]),
//! [`LoginState`] (the dialog's state machine) and [`start_login`] (the child process: hidden
//! window, piped stdin/stdout, killed on cancel, drop or timeout).
//!
//! Tokens never pass through here: the CLI owns `.credentials.json`; the only thing written to its
//! stdin is the one-time code the user typed, and it is never logged.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use parking_lot::Mutex;

use crate::proc;

/// How long the whole login may take before the child is killed.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// What the CLI said or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginEvent {
    /// The sign-in link (always `https://`).
    Url(String),
    /// The CLI waits for the code the browser page shows.
    CodePrompt,
    /// The process ended. `detail`: its last output line (never a link), for the error message.
    Exited {
        success: bool,
        timed_out: bool,
        detail: Option<String>,
    },
}

/// Removes ANSI escape sequences and carriage returns.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for n in chars.by_ref() {
                        if n.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Turns the CLI's output (arriving in arbitrary chunks, the prompt without a trailing newline)
/// into events. The link is emitted once, when a whitespace proves it is complete.
#[derive(Debug, Default)]
pub struct LoginScanner {
    buf: String,
    url_sent: bool,
    last_line: String,
}

const MAX_BUF: usize = 16 * 1024;

impl LoginScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// The last complete, non-empty output line.
    pub fn last_line(&self) -> Option<&str> {
        Some(self.last_line.as_str()).filter(|l| !l.is_empty())
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<LoginEvent> {
        self.buf.push_str(&strip_ansi(chunk));
        if self.buf.len() > MAX_BUF {
            let cut = self.buf.len() - MAX_BUF;
            let at = (cut..self.buf.len())
                .find(|i| self.buf.is_char_boundary(*i))
                .unwrap_or(self.buf.len());
            self.buf.drain(..at);
        }
        self.scan(false)
    }

    /// The stream ended: a link not followed by whitespace is complete now.
    pub fn finish(&mut self) -> Vec<LoginEvent> {
        self.scan(true)
    }

    fn scan(&mut self, eof: bool) -> Vec<LoginEvent> {
        let mut events = Vec::new();
        loop {
            if !self.url_sent {
                if let Some(start) = self.buf.find("https://") {
                    let rest = &self.buf[start..];
                    let end = rest.find(char::is_whitespace);
                    if end.is_none() && !eof {
                        break; // maybe still arriving
                    }
                    let end = end.unwrap_or(rest.len());
                    events.push(LoginEvent::Url(rest[..end].to_string()));
                    self.url_sent = true;
                    self.remember_lines(start + end);
                    continue;
                }
            } else {
                let lower = self.buf.to_lowercase();
                let hit = ["paste code", "enter code", "authorization code", "code here"]
                    .iter()
                    .filter_map(|p| lower.find(p).map(|i| i + p.len()))
                    .min();
                if let Some(end) = hit {
                    events.push(LoginEvent::CodePrompt);
                    self.remember_lines(end);
                    continue;
                }
            }
            break;
        }
        // Complete lines feed `last_line`.
        if let Some(nl) = self.buf.rfind('\n') {
            self.remember_lines(nl + 1);
        }
        events
    }

    /// Drops the first `upto` bytes of the buffer, noting the last non-empty line among them.
    fn remember_lines(&mut self, upto: usize) {
        let upto = upto.min(self.buf.len());
        if let Some(l) = self.buf[..upto]
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty() && !l.contains("http"))
        {
            self.last_line = l.chars().take(160).collect();
        }
        self.buf.drain(..upto);
    }
}

/// Where the login dialog is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LoginPhase {
    #[default]
    Idle,
    /// The CLI started; no link yet.
    WaitingUrl,
    /// The link is known; the user signs in and pastes the code. `prompt`: the CLI asked for it.
    WaitingCode { url: String, prompt: bool },
    /// The code was sent; the CLI is exchanging it.
    Submitting { url: String },
    Done,
    Failed(String),
    Cancelled,
}

/// The dialog's state machine; it only follows events, it does no I/O.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginState {
    pub phase: LoginPhase,
}

impl LoginState {
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            LoginPhase::WaitingUrl | LoginPhase::WaitingCode { .. } | LoginPhase::Submitting { .. }
        )
    }

    pub fn url(&self) -> Option<&str> {
        match &self.phase {
            LoginPhase::WaitingCode { url, .. } | LoginPhase::Submitting { url } => Some(url),
            _ => None,
        }
    }

    /// A new attempt. `false` while one is running.
    pub fn start(&mut self) -> bool {
        if self.is_active() {
            return false;
        }
        self.phase = LoginPhase::WaitingUrl;
        true
    }

    pub fn on_event(&mut self, ev: LoginEvent) {
        let phase = std::mem::take(&mut self.phase);
        self.phase = match (phase, ev) {
            (LoginPhase::WaitingUrl, LoginEvent::Url(url)) => LoginPhase::WaitingCode {
                url,
                prompt: false,
            },
            (LoginPhase::WaitingCode { url, .. }, LoginEvent::CodePrompt)
            | (LoginPhase::Submitting { url }, LoginEvent::CodePrompt) => {
                LoginPhase::WaitingCode { url, prompt: true }
            }
            (p, LoginEvent::Exited { .. }) if !p.is_running() => p,
            (
                _,
                LoginEvent::Exited {
                    success: true, ..
                },
            ) => LoginPhase::Done,
            (
                _,
                LoginEvent::Exited {
                    timed_out: true, ..
                },
            ) => LoginPhase::Failed("Se agotó el tiempo para iniciar sesión.".into()),
            (_, LoginEvent::Exited { detail, .. }) => LoginPhase::Failed(
                detail.unwrap_or_else(|| "No se pudo iniciar sesión.".to_string()),
            ),
            (p, _) => p,
        };
    }

    /// The code was handed to the CLI. `false` when nothing was waiting for it.
    pub fn code_submitted(&mut self) -> bool {
        if let LoginPhase::WaitingCode { url, .. } = &self.phase {
            self.phase = LoginPhase::Submitting { url: url.clone() };
            true
        } else {
            false
        }
    }

    /// The user gave up (the caller kills the process).
    pub fn cancel(&mut self) {
        if self.is_active() {
            self.phase = LoginPhase::Cancelled;
        }
    }
}

impl LoginPhase {
    fn is_running(&self) -> bool {
        matches!(
            self,
            LoginPhase::WaitingUrl | LoginPhase::WaitingCode { .. } | LoginPhase::Submitting { .. }
        )
    }
}

/// What to run.
#[derive(Debug, Clone)]
pub struct LoginSpec {
    pub exe: PathBuf,
    /// The account folder (`CLAUDE_CONFIG_DIR`); `None` = the default `~/.claude`.
    pub config_dir: Option<PathBuf>,
    /// `--console` (API billing) instead of the Claude subscription.
    pub console: bool,
    pub timeout: Duration,
}

/// The running login: send the code, cancel. Dropping it kills the process.
pub struct LoginSession {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pid: u32,
    finished: Arc<AtomicBool>,
}

impl LoginSession {
    /// Writes the code the browser page showed (one line, trimmed). Never logged.
    pub fn send_code(&self, code: &str) -> io::Result<()> {
        let code = code.trim();
        if code.is_empty() || code.contains(['\r', '\n']) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid code"));
        }
        let mut guard = self.stdin.lock();
        let stdin = guard
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "login already ended"))?;
        stdin.write_all(code.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    /// Kills the CLI (and what it spawned).
    pub fn cancel(&self) {
        self.stdin.lock().take();
        if !self.finished.load(Ordering::SeqCst) {
            proc::kill_tree(self.pid);
        }
    }
}

impl Drop for LoginSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Starts `claude auth login` and returns its session and the stream of events (the last one is
/// always [`LoginEvent::Exited`]). Blocking reads live on their own threads; nothing polls.
pub fn start_login(spec: &LoginSpec) -> io::Result<(LoginSession, UnboundedReceiver<LoginEvent>)> {
    let mut cmd = proc::command_for(&spec.exe);
    cmd.args(["auth", "login"]);
    if spec.console {
        cmd.arg("--console");
    }
    let dir = spec.config_dir.as_ref().map(|d| d.to_string_lossy().into_owned());
    proc::apply_env(&mut cmd, &[proc::claude_config_env(dir.as_deref())]);
    cmd.env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = &spec.config_dir {
        std::fs::create_dir_all(d)?;
    }
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let stdin = Arc::new(Mutex::new(child.stdin.take()));
    let (tx, rx) = unbounded();
    let scanner = Arc::new(Mutex::new(LoginScanner::new()));
    let (reader_done_tx, reader_done_rx) = mpsc::channel::<()>();

    fn pump(
        mut pipe: impl Read + Send + 'static,
        scanner: Arc<Mutex<LoginScanner>>,
        tx: UnboundedSender<LoginEvent>,
        done: mpsc::Sender<()>,
    ) {
        std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                for ev in scanner.lock().feed(&text) {
                    let _ = tx.unbounded_send(ev);
                }
            }
            let _ = done.send(());
        });
    }
    if let Some(out) = child.stdout.take() {
        pump(out, scanner.clone(), tx.clone(), reader_done_tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        pump(err, scanner.clone(), tx.clone(), reader_done_tx.clone());
    }
    drop(reader_done_tx);

    let finished = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let (exit_tx, exit_rx) = mpsc::channel::<()>();
    {
        let (finished, timed_out) = (finished.clone(), timed_out.clone());
        let timeout = spec.timeout;
        std::thread::spawn(move || {
            if exit_rx.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                timed_out.store(true, Ordering::SeqCst);
                if !finished.load(Ordering::SeqCst) {
                    proc::kill_tree(pid);
                }
            }
        });
    }
    {
        let (finished, timed_out, stdin) = (finished.clone(), timed_out, stdin.clone());
        std::thread::spawn(move || {
            let status = child.wait();
            finished.store(true, Ordering::SeqCst);
            let _ = exit_tx.send(());
            stdin.lock().take();
            // A browser the CLI opened may have inherited the pipes: do not wait for them forever.
            for _ in 0..2 {
                let _ = reader_done_rx.recv_timeout(Duration::from_millis(500));
            }
            let (mut events, detail) = {
                let mut s = scanner.lock();
                (s.finish(), s.last_line().map(str::to_string))
            };
            for ev in events.drain(..) {
                let _ = tx.unbounded_send(ev);
            }
            let _ = tx.unbounded_send(LoginEvent::Exited {
                success: status.is_ok_and(|s| s.success()),
                timed_out: timed_out.load(Ordering::SeqCst),
                detail,
            });
        });
    }
    Ok((
        LoginSession {
            stdin,
            pid,
            finished,
        },
        rx,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from `claude auth login` (2.1.312), colors off; the prompt has no newline.
    const OUTPUT: &str = "Opening browser to sign in\u{2026}\nIf the browser didn't open, visit: https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&scope=user%3Ainference&code_challenge=abc&code_challenge_method=S256&state=xyz\nPaste code here if prompted > ";

    fn feed_all(chunks: &[&str]) -> Vec<LoginEvent> {
        let mut s = LoginScanner::new();
        let mut out: Vec<_> = chunks.iter().flat_map(|c| s.feed(c)).collect();
        out.extend(s.finish());
        out
    }

    #[test]
    fn the_link_and_the_code_prompt_are_found_in_the_captured_output() {
        let ev = feed_all(&[OUTPUT]);
        assert_eq!(ev.len(), 2);
        assert!(matches!(&ev[0], LoginEvent::Url(u)
            if u.starts_with("https://claude.com/cai/oauth/authorize?code=true")
            && u.ends_with("state=xyz")));
        assert_eq!(ev[1], LoginEvent::CodePrompt);
    }

    #[test]
    fn arbitrary_chunking_gives_the_same_events() {
        let whole = feed_all(&[OUTPUT]);
        for size in [1, 3, 7, 50] {
            let chunks: Vec<String> = OUTPUT
                .chars()
                .collect::<Vec<_>>()
                .chunks(size)
                .map(|c| c.iter().collect())
                .collect();
            let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
            assert_eq!(feed_all(&refs), whole, "chunk size {size}");
        }
    }

    #[test]
    fn ansi_is_ignored_and_a_link_at_eof_is_flushed() {
        let ev = feed_all(&["\u{1b}[1mvisit:\u{1b}[0m https://claude.ai/x?y=1"]);
        assert_eq!(ev, vec![LoginEvent::Url("https://claude.ai/x?y=1".into())]);
        assert!(feed_all(&["nothing to see\nPaste code here > "]).is_empty());
        assert!(feed_all(&["visit http://insecure.example/x \n"]).is_empty());
    }

    #[test]
    fn the_last_line_never_carries_a_link() {
        let mut s = LoginScanner::new();
        s.feed("Login failed: invalid code\nvisit: https://claude.com/a \n");
        assert_eq!(s.last_line(), Some("Login failed: invalid code"));
    }

    fn url() -> LoginEvent {
        LoginEvent::Url("https://claude.com/a".into())
    }
    fn exit(success: bool) -> LoginEvent {
        LoginEvent::Exited {
            success,
            timed_out: false,
            detail: Some("bad".into()),
        }
    }

    #[test]
    fn the_happy_path_goes_idle_url_code_done() {
        let mut s = LoginState::default();
        assert_eq!(s.phase, LoginPhase::Idle);
        assert!(s.start());
        assert!(!s.start(), "no second login while one runs");
        assert_eq!(s.phase, LoginPhase::WaitingUrl);
        assert!(!s.code_submitted(), "no code without a link");
        s.on_event(url());
        assert_eq!(s.url(), Some("https://claude.com/a"));
        s.on_event(LoginEvent::CodePrompt);
        assert_eq!(
            s.phase,
            LoginPhase::WaitingCode {
                url: "https://claude.com/a".into(),
                prompt: true
            }
        );
        assert!(s.code_submitted());
        assert!(matches!(s.phase, LoginPhase::Submitting { .. }));
        s.on_event(exit(true));
        assert_eq!(s.phase, LoginPhase::Done);
        assert!(!s.is_active());
    }

    #[test]
    fn failure_timeout_and_cancel_end_the_login() {
        let mut s = LoginState::default();
        s.start();
        s.on_event(url());
        s.on_event(exit(false));
        assert_eq!(s.phase, LoginPhase::Failed("bad".into()));
        // A retry is allowed after a failure.
        assert!(s.start());
        s.on_event(LoginEvent::Exited {
            success: false,
            timed_out: true,
            detail: None,
        });
        assert!(matches!(&s.phase, LoginPhase::Failed(m) if m.contains("tiempo")));
        // Cancel wins over the exit the kill causes.
        assert!(s.start());
        s.on_event(url());
        s.cancel();
        assert_eq!(s.phase, LoginPhase::Cancelled);
        s.on_event(exit(false));
        assert_eq!(s.phase, LoginPhase::Cancelled);
        // A bad code makes the CLI ask again.
        assert!(s.start());
        s.on_event(url());
        s.code_submitted();
        s.on_event(LoginEvent::CodePrompt);
        assert!(matches!(s.phase, LoginPhase::WaitingCode { prompt: true, .. }));
    }

    #[test]
    fn an_exit_without_ever_showing_a_link_can_still_succeed() {
        // Already signed in / a loopback flow: the CLI finishes by itself.
        let mut s = LoginState::default();
        s.start();
        s.on_event(exit(true));
        assert_eq!(s.phase, LoginPhase::Done);
    }
}
