//! `git stash`: list, save (with an optional message and untracked files), apply, pop and drop.
//!
//! Nothing runs by itself: the panel lists stashes when the user opens or refreshes its stash
//! section and runs the rest on a click. Apply / pop / drop name the stash by index **and** hash,
//! so a list that changed behind the panel's back (another terminal) is refused instead of
//! touching the wrong stash.

use std::time::Duration;

use crate::error::{Error, Result};
use crate::exec::{run_git, run_git_ok, LOCAL_TIMEOUT};
use crate::repo::Repo;

/// Saving or applying touches the working tree: more time than a read.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// `%gd` (selector), `%H`, `%ct` and `%gs` (subject), separated by `\x1f`.
const LIST_FORMAT: &str = "--format=%gd%x1f%H%x1f%ct%x1f%gs";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StashEntry {
    /// Position in the list (`stash@{index}`), 0 = newest.
    pub index: usize,
    /// Full commit hash of the stash.
    pub hash: String,
    /// Branch it was made on (empty when git did not say).
    pub branch: String,
    /// What the user wrote, or git's `WIP on ...` line when nothing was written.
    pub message: String,
    /// Unix seconds.
    pub time: Option<i64>,
}

impl StashEntry {
    /// `stash@{n}`.
    pub fn name(&self) -> String {
        format!("stash@{{{}}}", self.index)
    }
}

/// Parses `git stash list --format=%gd%x1f%H%x1f%ct%x1f%gs`. Lines that do not parse are skipped.
pub fn parse_stash_list(text: &str) -> Vec<StashEntry> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split('\x1f');
            let (sel, hash, time, subject) = (f.next()?, f.next()?, f.next()?, f.next()?);
            let index = sel
                .strip_prefix("stash@{")?
                .strip_suffix('}')?
                .parse()
                .ok()?;
            let (branch, message) = split_subject(subject);
            Some(StashEntry {
                index,
                hash: hash.to_owned(),
                branch,
                message,
                time: time.trim().parse().ok(),
            })
        })
        .collect()
}

/// `On main: my text` / `WIP on main: abc1234 subject` to `(main, "my text")` /
/// `(main, "WIP: abc1234 subject")`.
fn split_subject(subject: &str) -> (String, String) {
    let (wip, rest) = match subject.strip_prefix("WIP on ") {
        Some(r) => (true, r),
        None => match subject.strip_prefix("On ") {
            Some(r) => (false, r),
            None => return (String::new(), subject.to_owned()),
        },
    };
    match rest.split_once(": ") {
        Some((branch, msg)) if wip => (branch.to_owned(), format!("WIP: {msg}")),
        Some((branch, msg)) => (branch.to_owned(), msg.to_owned()),
        None => (String::new(), subject.to_owned()),
    }
}

/// The argv of `git stash push` for `message` / `include_untracked` (without the leading `git`).
pub fn stash_push_args(message: Option<&str>, include_untracked: bool) -> Vec<String> {
    let mut a = vec!["stash".to_owned(), "push".to_owned()];
    if include_untracked {
        a.push("--include-untracked".into());
    }
    if let Some(m) = message.map(str::trim).filter(|m| !m.is_empty()) {
        a.push("-m".into());
        a.push(m.to_owned());
    }
    a
}

impl Repo {
    /// The stashes, newest first.
    pub fn stash_list(&self) -> Result<Vec<StashEntry>> {
        let raw = run_git_ok(&self.root, &["stash", "list", LIST_FORMAT])?;
        Ok(parse_stash_list(&raw.stdout_string()))
    }

    fn stash_top(&self) -> Option<String> {
        let raw = run_git(
            &self.root,
            &["rev-parse", "-q", "--verify", "refs/stash"],
            LOCAL_TIMEOUT,
        )
        .ok()?;
        raw.success().then(|| raw.stdout_string().trim().to_owned())
    }

    /// `git stash push [--include-untracked] [-m message]`. `Ok(true)` when a stash was made,
    /// `Ok(false)` when there was nothing to save.
    pub fn stash_save(&self, message: Option<&str>, include_untracked: bool) -> Result<bool> {
        let before = self.stash_top();
        let args = stash_push_args(message, include_untracked);
        let raw = run_git(&self.root, &args, WRITE_TIMEOUT)?;
        if !raw.success() {
            return Err(Error::Git {
                args: args.join(" "),
                code: raw.code,
                stderr: raw.stderr_string(),
            });
        }
        Ok(self.stash_top() != before)
    }

    /// Refuses when `stash@{index}` is not the stash `hash` any more.
    fn check_stash(&self, index: usize, hash: &str) -> Result<()> {
        let name = format!("stash@{{{index}}}");
        let raw = run_git(
            &self.root,
            &["rev-parse", "-q", "--verify", &name],
            LOCAL_TIMEOUT,
        )?;
        if raw.success() && raw.stdout_string().trim() == hash {
            Ok(())
        } else {
            Err(Error::InvalidArgument(
                "la lista de stashes cambió; actualízala e inténtalo de nuevo".into(),
            ))
        }
    }

    fn stash_run(&self, verb: &str, index: usize, hash: &str) -> Result<String> {
        self.check_stash(index, hash)?;
        let name = format!("stash@{{{index}}}");
        let raw = run_git(&self.root, &["stash", verb, &name], WRITE_TIMEOUT)?;
        // A conflicting apply / pop exits 1 with the conflict listed on stdout; keep it all.
        if raw.success() {
            let (out, err) = (raw.stdout_string(), raw.stderr_string());
            Ok(if err.is_empty() {
                out.trim().to_owned()
            } else {
                err
            })
        } else {
            let detail = if raw.stderr_string().is_empty() {
                raw.stdout_string().trim().to_owned()
            } else {
                raw.stderr_string()
            };
            Err(Error::Git {
                args: format!("stash {verb} {name}"),
                code: raw.code,
                stderr: detail,
            })
        }
    }

    /// `git stash apply stash@{index}`: the stash stays in the list.
    pub fn stash_apply(&self, index: usize, hash: &str) -> Result<String> {
        self.stash_run("apply", index, hash)
    }

    /// `git stash pop stash@{index}`: applies it and drops it (kept when the apply conflicts).
    pub fn stash_pop(&self, index: usize, hash: &str) -> Result<String> {
        self.stash_run("pop", index, hash)
    }

    /// `git stash drop stash@{index}`. The stash commit stays reachable for a while through
    /// `git fsck --unreachable`, but this is a deletion: the panel asks first.
    pub fn stash_drop(&self, index: usize, hash: &str) -> Result<String> {
        self.stash_run("drop", index, hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn parses_the_list() {
        let text = "stash@{0}\x1faaaa\x1f1700000100\x1fOn main: probando algo\n\
                    stash@{1}\x1fbbbb\x1f1700000000\x1fWIP on feat/x: 1a2b3c4 subject here\n\
                    stash@{2}\x1fcccc\x1f1700000000\x1fcustom subject\n\
                    garbage\n";
        let l = parse_stash_list(text);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].index, 0);
        assert_eq!(l[0].hash, "aaaa");
        assert_eq!(l[0].branch, "main");
        assert_eq!(l[0].message, "probando algo");
        assert_eq!(l[0].time, Some(1_700_000_100));
        assert_eq!(l[0].name(), "stash@{0}");
        assert_eq!(l[1].branch, "feat/x");
        assert_eq!(l[1].message, "WIP: 1a2b3c4 subject here");
        assert_eq!(l[2].branch, "");
        assert_eq!(l[2].message, "custom subject");
        assert!(parse_stash_list("").is_empty());
    }

    #[test]
    fn push_argv() {
        assert_eq!(stash_push_args(None, false), ["stash", "push"]);
        assert_eq!(
            stash_push_args(Some("  hola  "), true),
            ["stash", "push", "--include-untracked", "-m", "hola"]
        );
        assert_eq!(stash_push_args(Some("   "), false), ["stash", "push"]);
        // A message that looks like an option is the value of -m, not a flag.
        assert_eq!(
            stash_push_args(Some("--all"), false),
            ["stash", "push", "-m", "--all"]
        );
    }

    // ----- against a temporary repository (never this one) ---------------------------------

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn repo() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git(d, &["init", "-q", "-b", "main"]);
        git(d, &["config", "user.name", "t"]);
        git(d, &["config", "user.email", "t@t"]);
        git(d, &["config", "core.autocrlf", "false"]);
        std::fs::write(d.join("a.txt"), "one\n").unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "init"]);
        let r = Repo::discover(d).unwrap().unwrap();
        (dir, r)
    }

    #[test]
    fn save_list_apply_pop_drop() {
        let (dir, r) = repo();
        let d = dir.path();
        assert!(r.stash_list().unwrap().is_empty());
        // Nothing to save.
        assert!(!r.stash_save(Some("vacío"), false).unwrap());

        std::fs::write(d.join("a.txt"), "two\n").unwrap();
        assert!(r.stash_save(Some("primero"), false).unwrap());
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "one\n");
        let l = r.stash_list().unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].message, "primero");
        assert_eq!(l[0].branch, "main");
        assert!(l[0].time.is_some());

        // Apply keeps it, pop removes it.
        r.stash_apply(0, &l[0].hash).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "two\n");
        assert_eq!(r.stash_list().unwrap().len(), 1);
        git(d, &["checkout", "--", "a.txt"]);
        r.stash_pop(0, &l[0].hash).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "two\n");
        assert!(r.stash_list().unwrap().is_empty());

        // Drop, and a stale hash is refused.
        assert!(r.stash_save(None, false).unwrap());
        let l = r.stash_list().unwrap();
        assert!(l[0].message.starts_with("WIP: "));
        assert!(r
            .stash_drop(0, "0000000000000000000000000000000000000000")
            .is_err());
        assert_eq!(r.stash_list().unwrap().len(), 1);
        r.stash_drop(0, &l[0].hash).unwrap();
        assert!(r.stash_list().unwrap().is_empty());
    }

    #[test]
    fn untracked_files_only_with_the_toggle() {
        let (dir, r) = repo();
        let d = dir.path();
        std::fs::write(d.join("new.txt"), "hi\n").unwrap();
        // Untracked alone is not stashed by default.
        assert!(!r.stash_save(None, false).unwrap());
        assert!(d.join("new.txt").exists());
        assert!(r.stash_save(Some("con nuevos"), true).unwrap());
        assert!(!d.join("new.txt").exists());
        let l = r.stash_list().unwrap();
        r.stash_pop(0, &l[0].hash).unwrap();
        assert!(d.join("new.txt").exists());
    }

    #[test]
    fn conflicting_pop_keeps_the_stash_and_reports() {
        let (dir, r) = repo();
        let d = dir.path();
        std::fs::write(d.join("a.txt"), "stashed\n").unwrap();
        assert!(r.stash_save(None, false).unwrap());
        std::fs::write(d.join("a.txt"), "other\n").unwrap();
        git(d, &["commit", "-qam", "other"]);
        let l = r.stash_list().unwrap();
        let e = r.stash_pop(0, &l[0].hash).unwrap_err();
        assert!(matches!(e, Error::Git { .. }), "{e}");
        assert_eq!(r.stash_list().unwrap().len(), 1);
    }
}
