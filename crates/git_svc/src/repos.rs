//! Many repositories at once: find them under a set of folders, summarize each one (branch,
//! changed files, ahead / behind its upstream, last commit) and filter the list.
//!
//! Everything here is read-only and runs on the caller's thread (the UI calls it on the background
//! executor). Ahead / behind come from the last fetch: nothing here talks to a remote. Only
//! [`Repo::fetch_all`](crate::Repo::fetch_all), which the user asks for explicitly, does.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::repo::Repo;

/// Levels below a configured folder that are searched for repositories.
pub const DEFAULT_SCAN_DEPTH: usize = 2;

/// Folder names never entered while scanning (dependency and build output trees).
const SKIPPED_DIRS: &[&str] = &["node_modules", "target"];

/// A folder to search. `depth` 0 = only the folder itself, `DEFAULT_SCAN_DEPTH` = its repositories
/// up to two levels down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRoot {
    pub path: PathBuf,
    pub depth: usize,
}

/// One repository of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSummary {
    /// Working tree root.
    pub root: PathBuf,
    /// Last component of `root`.
    pub name: String,
    /// `None` when HEAD is detached or the branch is unborn.
    pub branch: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    /// Commits the branch has and its upstream does not (as of the last fetch).
    pub ahead: u32,
    /// Commits the upstream has and the branch does not (as of the last fetch).
    pub behind: u32,
    /// Distinct paths that are staged, modified, untracked or conflicted.
    pub changes: usize,
    /// Committer time of HEAD, Unix seconds. `None` when there are no commits.
    pub last_commit: Option<i64>,
}

/// The filters of the list. Each one is a single choice; `All` shows everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepoFilter {
    #[default]
    All,
    /// At least one changed path.
    WithChanges,
    /// Ahead of or behind the upstream.
    Diverged,
    /// No commit in `stale_days` days (or no commit at all).
    Stale,
}

impl RepoFilter {
    pub const ALL: [RepoFilter; 4] = [
        RepoFilter::All,
        RepoFilter::WithChanges,
        RepoFilter::Diverged,
        RepoFilter::Stale,
    ];

    /// Whether `r` passes the filter. `now` is Unix seconds.
    pub fn matches(self, r: &RepoSummary, now: i64, stale_days: u32) -> bool {
        match self {
            RepoFilter::All => true,
            RepoFilter::WithChanges => r.changes > 0,
            RepoFilter::Diverged => r.ahead > 0 || r.behind > 0,
            RepoFilter::Stale => {
                let cutoff = now - i64::from(stale_days) * 86_400;
                r.last_commit.is_none_or(|t| t < cutoff)
            }
        }
    }
}

/// Whether `dir` is a repository root (a `.git` directory, or a file for worktrees and submodules).
fn is_repo_dir(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// Every repository under the given roots, sorted and without duplicates. A root that is itself a
/// repository counts. Scanning never enters a repository, skips hidden folders, `node_modules` and
/// `target`, and does not follow symbolic links. Unreadable folders are skipped silently.
pub fn scan_roots(roots: &[ScanRoot]) -> Vec<PathBuf> {
    let mut found = BTreeSet::new();
    for root in roots {
        let mut pending = vec![(root.path.clone(), 0usize)];
        while let Some((dir, level)) = pending.pop() {
            if is_repo_dir(&dir) {
                found.insert(dir);
                continue;
            }
            if level >= root.depth {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                // `DirEntry::file_type` does not follow symlinks.
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                pending.push((entry.path(), level + 1));
            }
        }
    }
    found.into_iter().collect()
}

/// The repositories a project folder offers to the git panel: the repository containing `dir`
/// (first, when there is one) and every repository below it up to [`DEFAULT_SCAN_DEPTH`] levels,
/// nested ones and submodules included. This is what lets a plain folder holding several repositories
/// (`work/api`, `work/web`) or a repository with nested ones be handled. Sorted after the first
/// entry, no duplicates; `node_modules`, `target` and hidden folders are not entered.
pub fn project_repos(dir: &Path) -> Vec<PathBuf> {
    let own = Repo::discover(dir).ok().flatten().map(|r| r.root);
    let mut found: BTreeSet<PathBuf> = BTreeSet::new();
    // Below `dir` (even when `dir` is itself a repository, which `scan_roots` would not enter).
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_ref()) {
                continue;
            }
            found.extend(scan_roots(&[ScanRoot {
                path: entry.path(),
                depth: DEFAULT_SCAN_DEPTH - 1,
            }]));
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(own) = own {
        found.remove(&own);
        out.push(own);
    }
    out.extend(found);
    out
}

/// The summary of the repository containing `path`. `Ok(None)` when `path` is not in a work tree.
pub fn summarize(path: &Path) -> Result<Option<RepoSummary>> {
    let Some(repo) = Repo::discover(path)? else {
        return Ok(None);
    };
    let last_commit = repo.last_commit_time()?;
    let st = repo.status()?;
    let changes = {
        let mut paths: BTreeSet<&Path> = BTreeSet::new();
        for c in st.staged.iter().chain(st.unstaged.iter()) {
            paths.insert(c.path.as_path());
        }
        paths.extend(st.untracked.iter().map(PathBuf::as_path));
        paths.extend(st.conflicted.iter().map(PathBuf::as_path));
        paths.len()
    };
    let name = repo
        .root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo.root.to_string_lossy().into_owned());
    Ok(Some(RepoSummary {
        name,
        changes,
        branch: st.branch,
        detached: st.detached,
        upstream: st.upstream,
        ahead: st.ahead,
        behind: st.behind,
        last_commit,
        root: repo.root,
    }))
}

/// Scans the roots and summarizes every repository found. Repositories that cannot be read (a
/// broken `.git`, for instance) are left out. The result is sorted by last activity, newest first;
/// repositories without commits come last.
pub fn list_repos(roots: &[ScanRoot]) -> Vec<RepoSummary> {
    let mut out: Vec<RepoSummary> = scan_roots(roots)
        .iter()
        .filter_map(|p| summarize(p).ok().flatten())
        .collect();
    out.sort_by(|a, b| {
        b.last_commit
            .cmp(&a.last_commit)
            .then_with(|| a.root.cmp(&b.root))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Runs git in `dir` with a fixed identity; `envs` can set the commit dates.
    fn git(dir: &Path, args: &[&str], envs: &[(&str, &str)]) {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .envs(envs.iter().copied())
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository with one commit made at `date` (an ISO 8601 string understood by git).
    fn repo_at(dir: &Path, date: &str) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"], &[]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(dir, &["add", "-A"], &[]);
        let envs = [("GIT_AUTHOR_DATE", date), ("GIT_COMMITTER_DATE", date)];
        git(dir, &["commit", "-q", "-m", "init"], &envs);
    }

    fn summary(dir: &Path) -> RepoSummary {
        summarize(dir).unwrap().expect("a repository")
    }

    #[test]
    fn scan_finds_roots_nested_repos_up_to_depth_two() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        repo_at(&base.join("top"), "2025-01-01T00:00:00Z");
        repo_at(&base.join("group").join("inner"), "2025-01-01T00:00:00Z");
        repo_at(&base.join("a").join("deep"), "2025-01-01T00:00:00Z");
        // Three levels down: out of reach.
        repo_at(
            &base.join("x").join("y").join("too-deep"),
            "2025-01-01T00:00:00Z",
        );
        let found = scan_roots(&[ScanRoot {
            path: base.to_path_buf(),
            depth: DEFAULT_SCAN_DEPTH,
        }]);
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"top".to_string()));
        assert!(names.contains(&"inner".to_string()));
        assert!(names.contains(&"deep".to_string()));
        assert!(!names.contains(&"too-deep".to_string()));
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn project_repos_lists_sibling_and_nested_repositories() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        // A plain folder with two repositories: both are offered, none is "the" repository.
        repo_at(&base.join("api"), "2025-01-01T00:00:00Z");
        repo_at(&base.join("web"), "2025-01-01T00:00:00Z");
        repo_at(&base.join("node_modules").join("pkg"), "2025-01-01T00:00:00Z");
        let found = project_repos(base);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].ends_with("api") && found[1].ends_with("web"));
        // A repository with a nested one: itself first, then the nested one.
        repo_at(&base.join("api").join("tools").join("cli"), "2025-01-01T00:00:00Z");
        let found = project_repos(&base.join("api"));
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].ends_with("api") && found[1].ends_with("cli"));
        // From a subfolder of a repository: the repository still comes first.
        let found = project_repos(&base.join("api").join("tools"));
        assert!(found[0].ends_with("api"), "{found:?}");
        assert!(project_repos(&base.join("missing")).is_empty());
    }

    #[test]
    fn scan_skips_dependency_and_hidden_folders_and_does_not_enter_repos() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        repo_at(
            &base.join("node_modules").join("pkg"),
            "2025-01-01T00:00:00Z",
        );
        repo_at(&base.join("target").join("dep"), "2025-01-01T00:00:00Z");
        repo_at(&base.join(".hidden").join("h"), "2025-01-01T00:00:00Z");
        repo_at(&base.join("outer"), "2025-01-01T00:00:00Z");
        // A repository inside a repository is not listed separately.
        repo_at(&base.join("outer").join("nested"), "2025-01-01T00:00:00Z");
        let found = scan_roots(&[ScanRoot {
            path: base.to_path_buf(),
            depth: DEFAULT_SCAN_DEPTH,
        }]);
        assert_eq!(found, vec![base.join("outer")]);
    }

    #[test]
    fn depth_zero_only_checks_the_folder_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        repo_at(&base.join("child"), "2025-01-01T00:00:00Z");
        assert!(scan_roots(&[ScanRoot {
            path: base.to_path_buf(),
            depth: 0,
        }])
        .is_empty());
        let found = scan_roots(&[ScanRoot {
            path: base.join("child"),
            depth: 0,
        }]);
        assert_eq!(found, vec![base.join("child")]);
    }

    #[test]
    fn scan_of_a_missing_root_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let found = scan_roots(&[ScanRoot {
            path: tmp.path().join("nope"),
            depth: DEFAULT_SCAN_DEPTH,
        }]);
        assert!(found.is_empty());
    }

    #[test]
    fn summary_counts_distinct_changed_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("r");
        repo_at(&dir, "2025-01-01T00:00:00Z");
        // Staged and then modified again: one path, not two.
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        git(&dir, &["add", "a.txt"], &[]);
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        std::fs::write(dir.join("new.txt"), "x\n").unwrap();
        let s = summary(&dir);
        assert_eq!(s.changes, 2);
        assert_eq!(s.name, "r");
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert!(!s.detached);
        assert_eq!(s.upstream, None);
        assert_eq!((s.ahead, s.behind), (0, 0));
        assert_eq!(s.last_commit, Some(1_735_689_600));
    }

    #[test]
    fn clean_repo_has_no_changes_and_detached_head_is_flagged() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("clean");
        repo_at(&dir, "2025-01-01T00:00:00Z");
        assert_eq!(summary(&dir).changes, 0);
        git(&dir, &["checkout", "-q", "--detach"], &[]);
        let s = summary(&dir);
        assert!(s.detached);
        assert_eq!(s.branch, None);
    }

    #[test]
    fn ahead_and_behind_follow_the_last_fetch_only() {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("remote.git");
        git(tmp.path(), &["init", "-q", "--bare", "remote.git"], &[]);
        let local = tmp.path().join("local");
        repo_at(&local, "2025-01-01T00:00:00Z");
        let remote_str = remote.to_string_lossy().into_owned();
        git(&local, &["remote", "add", "origin", &remote_str], &[]);
        git(&local, &["push", "-q", "-u", "origin", "main"], &[]);
        let s = summary(&local);
        assert_eq!(s.upstream.as_deref(), Some("origin/main"));
        assert_eq!((s.ahead, s.behind), (0, 0));

        // A second clone pushes a commit: the first one is now behind, but only after a fetch.
        let other = tmp.path().join("other");
        git(
            tmp.path(),
            &["clone", "-q", &remote_str, &other.to_string_lossy()],
            &[],
        );
        std::fs::write(other.join("b.txt"), "b\n").unwrap();
        git(&other, &["add", "-A"], &[]);
        git(&other, &["commit", "-q", "-m", "remote work"], &[]);
        git(&other, &["push", "-q", "origin", "main"], &[]);
        assert_eq!(summary(&local).behind, 0, "no implicit fetch");

        Repo::discover(&local)
            .unwrap()
            .unwrap()
            .fetch_all()
            .unwrap();
        let s = summary(&local);
        assert_eq!((s.ahead, s.behind), (0, 1));

        // A local commit makes it diverge.
        std::fs::write(local.join("c.txt"), "c\n").unwrap();
        git(&local, &["add", "-A"], &[]);
        git(&local, &["commit", "-q", "-m", "local work"], &[]);
        let s = summary(&local);
        assert_eq!((s.ahead, s.behind), (1, 1));
    }

    #[test]
    fn fetch_all_reports_a_broken_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("local");
        repo_at(&local, "2025-01-01T00:00:00Z");
        git(
            &local,
            &["remote", "add", "origin", "Z:/no/such/remote"],
            &[],
        );
        assert!(Repo::discover(&local)
            .unwrap()
            .unwrap()
            .fetch_all()
            .is_err());
    }

    #[test]
    fn unborn_repo_has_no_last_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("empty");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"], &[]);
        let s = summary(&dir);
        assert_eq!(s.last_commit, None);
        // An unborn branch still has its name in `git status`.
        assert_eq!(s.branch.as_deref(), Some("main"));
    }

    #[test]
    fn filters_select_the_right_repos() {
        let now = 1_765_000_000;
        let day = 86_400;
        let base = RepoSummary {
            root: PathBuf::from("r"),
            name: "r".into(),
            branch: Some("main".into()),
            detached: false,
            upstream: None,
            ahead: 0,
            behind: 0,
            changes: 0,
            last_commit: Some(now - day),
        };
        let dirty = RepoSummary {
            changes: 3,
            ..base.clone()
        };
        let ahead = RepoSummary {
            ahead: 2,
            ..base.clone()
        };
        let behind = RepoSummary {
            behind: 1,
            ..base.clone()
        };
        let old = RepoSummary {
            last_commit: Some(now - 40 * day),
            ..base.clone()
        };
        let never = RepoSummary {
            last_commit: None,
            ..base.clone()
        };
        let f = RepoFilter::WithChanges;
        assert!(f.matches(&dirty, now, 30));
        assert!(!f.matches(&base, now, 30));
        let f = RepoFilter::Diverged;
        assert!(f.matches(&ahead, now, 30) && f.matches(&behind, now, 30));
        assert!(!f.matches(&base, now, 30));
        let f = RepoFilter::Stale;
        assert!(f.matches(&old, now, 30) && f.matches(&never, now, 30));
        assert!(!f.matches(&base, now, 30));
        // The threshold is the parameter.
        assert!(RepoFilter::Stale.matches(&base, now, 0));
        assert!(RepoFilter::All.matches(&never, now, 30));
    }

    #[test]
    fn list_is_sorted_by_last_activity_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        repo_at(&base.join("old"), "2020-01-01T00:00:00Z");
        repo_at(&base.join("new"), "2025-06-01T00:00:00Z");
        let list = list_repos(&[ScanRoot {
            path: base.to_path_buf(),
            depth: 1,
        }]);
        let names: Vec<&str> = list.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["new", "old"]);
    }
}
