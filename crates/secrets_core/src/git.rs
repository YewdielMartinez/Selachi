//! Git facts about an env file: is it ignored, is it tracked, and how to add it to `.gitignore`.
//!
//! Runs the real `git` CLI (no window on Windows). A folder that is not a repository reports
//! [`GitIgnore::NoRepo`]; a missing `git` binary does too.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitIgnore {
    /// Not inside a work tree, or git is not installed.
    NoRepo,
    /// A `.gitignore` rule matches the file.
    Ignored,
    /// No rule matches: `git add` would pick the file up.
    NotIgnored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitState {
    pub ignore: GitIgnore,
    /// The index already contains the file (ignoring it is not enough: it must be untracked).
    pub tracked: bool,
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs `git -C dir <args>`; returns the exit code (`None` if killed or not started) and stdout.
fn git(dir: &Path, args: &[&str]) -> Option<(Option<i32>, String)> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    Some((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

/// Git's view of `file` (a name inside `dir`).
pub fn git_state(dir: &Path, file: &str) -> GitState {
    let repo = matches!(
        git(dir, &["rev-parse", "--is-inside-work-tree"]),
        Some((Some(0), _))
    );
    if !repo {
        return GitState {
            ignore: GitIgnore::NoRepo,
            tracked: false,
        };
    }
    // `--no-index`: answer from the rules alone, so a tracked file still shows whether a rule covers it.
    let ignore = match git(dir, &["check-ignore", "-q", "--no-index", "--", file]) {
        Some((Some(0), _)) => GitIgnore::Ignored,
        Some((Some(1), _)) => GitIgnore::NotIgnored,
        _ => GitIgnore::NoRepo,
    };
    let tracked = matches!(
        git(dir, &["ls-files", "--error-unmatch", "--", file]),
        Some((Some(0), _))
    );
    GitState { ignore, tracked }
}

/// The `.gitignore` that governs `dir` and the line that ignores `file` from there: the repo
/// root and the path relative to it (`/config/.env`). `None` outside a repository.
pub fn gitignore_target(dir: &Path, file: &str) -> Option<(std::path::PathBuf, String)> {
    let (code, top) = git(dir, &["rev-parse", "--show-toplevel"])?;
    if code != Some(0) {
        return None;
    }
    let (code, prefix) = git(dir, &["rev-parse", "--show-prefix"])?;
    if code != Some(0) {
        return None;
    }
    let top = top.trim_end_matches(['\r', '\n']);
    let prefix = prefix.trim_end_matches(['\r', '\n']);
    Some((std::path::PathBuf::from(top), format!("/{prefix}{file}")))
}

/// Appends `line` to `<root>/.gitignore` (created if missing). Returns `false` when the exact line
/// is already there; nothing is written then.
pub fn append_gitignore_line(root: &Path, line: &str) -> io::Result<bool> {
    let path = root.join(".gitignore");
    let current = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if current.lines().any(|l| l.trim() == line) {
        return Ok(false);
    }
    let mut next = current;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(line);
    next.push('\n');
    std::fs::write(&path, next)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appending_adds_once_and_keeps_existing_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target/").unwrap();
        assert!(append_gitignore_line(dir.path(), "/.env").unwrap());
        assert!(!append_gitignore_line(dir.path(), "/.env").unwrap());
        let text = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(text, "target/\n/.env\n");
    }

    #[test]
    fn creates_gitignore_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(append_gitignore_line(dir.path(), "/.env.local").unwrap());
        let text = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(text, "/.env.local\n");
    }

    #[test]
    fn folder_outside_a_repo_reports_no_repo() {
        // The temp folder is not inside a work tree, so git must not claim a repository.
        let dir = tempfile::tempdir().unwrap();
        let state = git_state(dir.path(), ".env");
        assert_eq!(state.ignore, GitIgnore::NoRepo);
        assert!(!state.tracked);
        assert!(gitignore_target(dir.path(), ".env").is_none());
    }
}
