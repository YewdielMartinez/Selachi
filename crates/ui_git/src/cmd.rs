//! Typed operations of the panel and the exact `git` argv they run.
//!
//! `git_svc`'s `exec` helpers are crate-private, so the stage / unstage commands (which
//! [`git_svc::GitAction`] does not model) are built here as argv lists and run with
//! [`run_git`], a minimal `std::process` wrapper (no console window, no prompts, no optional
//! locks, `core.quotepath=false`). Everything else goes through [`git_svc::Repo`].

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use git_svc::GitAction;

/// Everything the panel can do to a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitOp {
    /// `git add -- <path>`.
    Stage(PathBuf),
    /// `git restore --staged -- <path>` (`git rm --cached` on an unborn branch).
    Unstage {
        path: PathBuf,
        unborn: bool,
    },
    /// `git add -A`.
    StageAll,
    /// `git restore --staged -- .`.
    UnstageAll {
        unborn: bool,
    },
    /// A typed `git_svc` action: commit, push, pull, fetch.
    Action(GitAction),
    /// `git commit -m <message>` and, when it worked, `git push`.
    CommitAndPush {
        message: String,
    },
    /// `git push --set-upstream origin <branch>`.
    PublishBranch {
        branch: String,
    },
    CreateWorktree {
        name: String,
    },
    RemoveWorktree {
        path: PathBuf,
        force: bool,
    },
    CreateCheckpoint {
        label: String,
    },
    RestoreCheckpoint {
        id: String,
    },
    /// Stage (`unstage = false`) or unstage one hunk of a file's diff: a patch with just that
    /// hunk goes to `git apply --cached [-R]` through stdin. `header` is the hunk as the panel
    /// showed it; a file that changed since is refused.
    StageHunk {
        path: PathBuf,
        index: usize,
        header: String,
        unstage: bool,
    },
    /// `git stash push [--include-untracked] [-m message]`.
    StashSave {
        message: String,
        untracked: bool,
    },
    /// `git stash apply stash@{index}` (`hash` guards against a list that changed).
    StashApply {
        index: usize,
        hash: String,
    },
    /// `git stash pop stash@{index}`.
    StashPop {
        index: usize,
        hash: String,
    },
    /// `git stash drop stash@{index}`: deletes the stash, so it asks first.
    StashDrop {
        index: usize,
        hash: String,
    },
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

/// `git add -- <path>`.
pub fn stage_argv(path: &Path) -> Vec<String> {
    let mut v = argv(&["git", "add", "--"]);
    v.push(path.to_string_lossy().into_owned());
    v
}

/// `git restore --staged -- <path>` (or `git rm --cached` when HEAD does not exist yet).
pub fn unstage_argv(path: &Path, unborn: bool) -> Vec<String> {
    let mut v = if unborn {
        argv(&["git", "rm", "--cached", "-r", "--quiet", "--"])
    } else {
        argv(&["git", "restore", "--staged", "--"])
    };
    v.push(path.to_string_lossy().into_owned());
    v
}

fn stash_argv(verb: &str, index: usize) -> Vec<String> {
    vec![
        "git".to_owned(),
        "stash".to_owned(),
        verb.to_owned(),
        format!("stash@{{{index}}}"),
    ]
}

/// Where the confirmation / result of an operation is painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Under the sync row at the top (push, pull, worktrees).
    Header,
    /// Under the commit box.
    Commit,
    /// In the checkpoints section.
    Checkpoints,
    /// In the stash section.
    Stash,
}

impl GitOp {
    /// Commands that publish, rewrite, delete or overwrite: they never run without an explicit
    /// confirmation (see [`crate::gate::Gate`]).
    pub fn is_sensitive(&self) -> bool {
        match self {
            GitOp::Action(a) => a.is_sensitive(),
            GitOp::CommitAndPush { .. }
            | GitOp::PublishBranch { .. }
            | GitOp::RemoveWorktree { .. }
            | GitOp::RestoreCheckpoint { .. }
            | GitOp::StashDrop { .. } => true,
            GitOp::Stage(_)
            | GitOp::Unstage { .. }
            | GitOp::StageAll
            | GitOp::UnstageAll { .. }
            | GitOp::CreateWorktree { .. }
            | GitOp::CreateCheckpoint { .. }
            | GitOp::StageHunk { .. }
            | GitOp::StashSave { .. }
            | GitOp::StashApply { .. }
            | GitOp::StashPop { .. } => false,
        }
    }

    /// May `[git] confirm_sensitive = false` skip the confirmation card of this operation?
    ///
    /// An allowlist on purpose: only operations that publish or record state without deleting or
    /// overwriting anything. Removing a worktree, restoring a checkpoint, `checkout` (it can
    /// overwrite files) and anything added later (force push, `reset --hard`, discard / clean,
    /// branch delete) keep the card whatever the setting says.
    pub fn may_skip_confirmation(&self) -> bool {
        match self {
            GitOp::Action(a) => matches!(
                a,
                git_svc::GitAction::Commit { .. }
                    | git_svc::GitAction::Push
                    | git_svc::GitAction::Pull
                    | git_svc::GitAction::Switch { .. }
                    | git_svc::GitAction::CreateBranch { .. }
            ),
            GitOp::CommitAndPush { .. } | GitOp::PublishBranch { .. } => true,
            _ => false,
        }
    }

    /// The command lines this operation runs, in order, for display and for running them visibly
    /// in a terminal. Empty for operations that are not a git command line (worktrees,
    /// checkpoints).
    pub fn argv_steps(&self) -> Vec<Vec<String>> {
        match self {
            GitOp::Stage(p) => vec![stage_argv(p)],
            GitOp::Unstage { path, unborn } => vec![unstage_argv(path, *unborn)],
            GitOp::StageAll => vec![GitAction::AddAll.argv()],
            GitOp::UnstageAll { unborn } => vec![unstage_argv(Path::new("."), *unborn)],
            GitOp::Action(a) => vec![a.argv()],
            GitOp::CommitAndPush { message } => {
                vec![
                    GitAction::Commit {
                        message: message.clone(),
                    }
                    .argv(),
                    GitAction::Push.argv(),
                ]
            }
            GitOp::PublishBranch { branch } => {
                vec![argv(&["git", "push", "--set-upstream", "origin", branch])]
            }
            GitOp::StashSave { message, untracked } => {
                let mut v = vec!["git".to_owned()];
                v.extend(git_svc::stash_push_args(Some(message), *untracked));
                vec![v]
            }
            GitOp::StashApply { index, .. } => vec![stash_argv("apply", *index)],
            GitOp::StashPop { index, .. } => vec![stash_argv("pop", *index)],
            GitOp::StashDrop { index, .. } => vec![stash_argv("drop", *index)],
            // The patch goes through stdin: there is no command line to show.
            GitOp::StageHunk { .. }
            | GitOp::CreateWorktree { .. }
            | GitOp::RemoveWorktree { .. }
            | GitOp::CreateCheckpoint { .. }
            | GitOp::RestoreCheckpoint { .. } => Vec::new(),
        }
    }

    /// Short Spanish title ("Commit", "Push"...).
    pub fn title(&self) -> &'static str {
        match self {
            GitOp::Stage(_) | GitOp::StageAll => "Preparar",
            GitOp::Unstage { .. } | GitOp::UnstageAll { .. } => "Quitar de staged",
            GitOp::Action(GitAction::Commit { .. }) => "Commit",
            GitOp::Action(GitAction::Push) => "Push",
            GitOp::Action(GitAction::Pull) => "Pull",
            GitOp::Action(GitAction::Fetch) => "Fetch",
            GitOp::Action(GitAction::Switch { .. }) => "Cambiar de rama",
            GitOp::Action(GitAction::CreateBranch { .. }) => "Crear rama",
            GitOp::Action(GitAction::Checkout { .. }) => "Checkout",
            GitOp::Action(_) => "Git",
            GitOp::CommitAndPush { .. } => "Commit y push",
            GitOp::PublishBranch { .. } => "Publicar rama",
            GitOp::CreateWorktree { .. } => "Nuevo worktree",
            GitOp::RemoveWorktree { .. } => "Eliminar worktree",
            GitOp::CreateCheckpoint { .. } => "Crear checkpoint",
            GitOp::RestoreCheckpoint { .. } => "Restaurar checkpoint",
            GitOp::StageHunk { unstage: false, .. } => "Preparar bloque",
            GitOp::StageHunk { unstage: true, .. } => "Quitar bloque de staged",
            GitOp::StashSave { .. } => "Guardar stash",
            GitOp::StashApply { .. } => "Aplicar stash",
            GitOp::StashPop { .. } => "Aplicar y quitar stash",
            GitOp::StashDrop { .. } => "Eliminar stash",
        }
    }

    /// Where the confirmation / result of this operation is painted.
    pub fn slot(&self) -> Slot {
        match self {
            GitOp::Action(GitAction::Commit { .. }) | GitOp::CommitAndPush { .. } => Slot::Commit,
            GitOp::CreateCheckpoint { .. } | GitOp::RestoreCheckpoint { .. } => Slot::Checkpoints,
            GitOp::StashSave { .. }
            | GitOp::StashApply { .. }
            | GitOp::StashPop { .. }
            | GitOp::StashDrop { .. } => Slot::Stash,
            _ => Slot::Header,
        }
    }

    /// Rejects what can never work (empty message, invalid worktree name). Option-looking paths
    /// are safe because every path goes after `--`.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            GitOp::Action(a) => a.validate().map_err(|e| e.to_string()),
            GitOp::CommitAndPush { message } => GitAction::Commit {
                message: message.clone(),
            }
            .validate()
            .map_err(|e| e.to_string()),
            GitOp::CreateWorktree { name } => {
                git_svc::validate_worktree_name(name).map_err(|e| e.to_string())
            }
            GitOp::PublishBranch { branch }
                if branch.trim().is_empty() || branch.starts_with('-') =>
            {
                Err("nombre de rama no válido".into())
            }
            GitOp::Stage(p) | GitOp::Unstage { path: p, .. } | GitOp::StageHunk { path: p, .. }
                if p.as_os_str().is_empty() =>
            {
                Err("ruta vacía".into())
            }
            _ => Ok(()),
        }
    }
}

/// Commit message from the two fields: `subject` plus an optional body after a blank line.
pub fn commit_message(subject: &str, body: &str) -> String {
    let (s, b) = (subject.trim(), body.trim());
    if b.is_empty() {
        s.to_string()
    } else {
        format!("{s}\n\n{b}")
    }
}

/// Output of [`run_git`].
#[derive(Debug, Clone)]
pub struct GitRun {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl GitRun {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Runs `git <args>` in `cwd` and waits up to `timeout`. No console window, no credential
/// prompts, no optional locks, paths taken literally (`GIT_LITERAL_PATHSPECS`).
pub fn run_git<S: AsRef<OsStr>>(
    cwd: &Path,
    args: &[S],
    timeout: Duration,
) -> Result<GitRun, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("no se pudo ejecutar git: {e}"))?;
    let drain = |mut pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(p) = pipe.as_mut() {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out_t = drain(
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let err_t = drain(
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let deadline = Instant::now() + timeout;
    let mut nap = Duration::from_millis(1);
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(s) => break Some(s),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => {
                std::thread::sleep(nap);
                nap = (nap * 2).min(Duration::from_millis(20));
            }
        }
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    match status {
        Some(s) => Ok(GitRun {
            code: s.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
        }),
        None => Err(format!(
            "git tardó más de {} s y se canceló",
            timeout.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_and_unstage_argv() {
        assert_eq!(
            stage_argv(Path::new("src/a b.rs")),
            ["git", "add", "--", "src/a b.rs"]
        );
        assert_eq!(
            unstage_argv(Path::new("src/a.rs"), false),
            ["git", "restore", "--staged", "--", "src/a.rs"]
        );
        assert_eq!(
            unstage_argv(Path::new("src/a.rs"), true),
            ["git", "rm", "--cached", "-r", "--quiet", "--", "src/a.rs"]
        );
        // A file named like an option is still a path.
        assert_eq!(stage_argv(Path::new("-rf"))[2], "--");
    }

    #[test]
    fn ops_expose_the_exact_argv() {
        assert_eq!(GitOp::StageAll.argv_steps(), [["git", "add", "-A"]]);
        assert_eq!(
            GitOp::UnstageAll { unborn: false }.argv_steps(),
            [["git", "restore", "--staged", "--", "."]]
        );
        let steps = GitOp::CommitAndPush {
            message: "feat: x".into(),
        }
        .argv_steps();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0], ["git", "commit", "-m", "feat: x"]);
        assert_eq!(steps[1], ["git", "push"]);
        assert_eq!(
            GitOp::PublishBranch {
                branch: "dev".into()
            }
            .argv_steps(),
            [["git", "push", "--set-upstream", "origin", "dev"]]
        );
        assert!(
            GitOp::CreateCheckpoint { label: "x".into() }
                .argv_steps()
                .is_empty()
        );
    }

    #[test]
    fn sensitivity_matches_the_service() {
        let commit = GitOp::Action(GitAction::Commit {
            message: "m".into(),
        });
        for op in [
            commit,
            GitOp::Action(GitAction::Push),
            GitOp::Action(GitAction::Pull),
            GitOp::CommitAndPush {
                message: "m".into(),
            },
            GitOp::PublishBranch { branch: "b".into() },
            GitOp::RemoveWorktree {
                path: "x".into(),
                force: false,
            },
            GitOp::RestoreCheckpoint { id: "1".into() },
        ] {
            assert!(op.is_sensitive(), "{op:?}");
        }
        for op in [
            GitOp::Stage("a".into()),
            GitOp::Unstage {
                path: "a".into(),
                unborn: false,
            },
            GitOp::StageAll,
            GitOp::UnstageAll { unborn: false },
            GitOp::Action(GitAction::Fetch),
            GitOp::CreateWorktree { name: "x".into() },
            GitOp::CreateCheckpoint { label: "x".into() },
        ] {
            assert!(!op.is_sensitive(), "{op:?}");
        }
    }

    #[test]
    fn only_non_destructive_operations_may_skip_the_card() {
        let skippable = [
            GitOp::Action(GitAction::Commit {
                message: "m".into(),
            }),
            GitOp::Action(GitAction::Push),
            GitOp::Action(GitAction::Pull),
            GitOp::Action(GitAction::Switch { branch: "b".into() }),
            GitOp::CommitAndPush {
                message: "m".into(),
            },
            GitOp::PublishBranch { branch: "b".into() },
        ];
        for op in &skippable {
            assert!(op.is_sensitive() && op.may_skip_confirmation(), "{op:?}");
        }
        for op in [
            GitOp::RemoveWorktree {
                path: "x".into(),
                force: false,
            },
            GitOp::RestoreCheckpoint { id: "1".into() },
            GitOp::Action(GitAction::Checkout { target: "x".into() }),
        ] {
            assert!(op.is_sensitive() && !op.may_skip_confirmation(), "{op:?}");
        }
        // quiet operations never had a card
        assert!(!GitOp::Stage("a".into()).may_skip_confirmation());
    }

    #[test]
    fn commit_message_joins_subject_and_body() {
        assert_eq!(commit_message(" fix: a ", ""), "fix: a");
        assert_eq!(
            commit_message("fix: a", "  more\ntext "),
            "fix: a\n\nmore\ntext"
        );
    }

    #[test]
    fn validation() {
        assert!(
            GitOp::Action(GitAction::Commit {
                message: "  ".into()
            })
            .validate()
            .is_err()
        );
        assert!(
            GitOp::CommitAndPush {
                message: String::new()
            }
            .validate()
            .is_err()
        );
        assert!(
            GitOp::CreateWorktree { name: "con".into() }
                .validate()
                .is_err()
        );
        assert!(
            GitOp::CreateWorktree {
                name: "feature-x".into()
            }
            .validate()
            .is_ok()
        );
        assert!(
            GitOp::PublishBranch {
                branch: "--force".into()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn hunk_and_stash_ops() {
        let hunk = GitOp::StageHunk {
            path: "src/a.rs".into(),
            index: 1,
            header: "@@ -1 +1 @@".into(),
            unstage: false,
        };
        // The patch goes through stdin: there is no command line, and staging never asks.
        assert!(hunk.argv_steps().is_empty());
        assert!(!hunk.is_sensitive());
        assert_eq!(hunk.title(), "Preparar bloque");
        assert!(hunk.validate().is_ok());
        let empty = GitOp::StageHunk {
            path: "".into(),
            index: 0,
            header: String::new(),
            unstage: true,
        };
        assert!(empty.validate().is_err());
        assert_eq!(empty.title(), "Quitar bloque de staged");

        let save = GitOp::StashSave {
            message: "wip".into(),
            untracked: true,
        };
        assert_eq!(
            save.argv_steps(),
            [["git", "stash", "push", "--include-untracked", "-m", "wip"]]
        );
        let (apply, pop, drop) = (
            GitOp::StashApply {
                index: 2,
                hash: "h".into(),
            },
            GitOp::StashPop {
                index: 2,
                hash: "h".into(),
            },
            GitOp::StashDrop {
                index: 2,
                hash: "h".into(),
            },
        );
        assert_eq!(apply.argv_steps(), [["git", "stash", "apply", "stash@{2}"]]);
        assert_eq!(pop.argv_steps(), [["git", "stash", "pop", "stash@{2}"]]);
        assert_eq!(drop.argv_steps(), [["git", "stash", "drop", "stash@{2}"]]);
        // Only the deletion asks, and never skips the card.
        assert!(!save.is_sensitive() && !apply.is_sensitive() && !pop.is_sensitive());
        assert!(drop.is_sensitive() && !drop.may_skip_confirmation());
        for op in [&save, &apply, &pop, &drop] {
            assert_eq!(op.slot(), Slot::Stash);
        }
    }
}
