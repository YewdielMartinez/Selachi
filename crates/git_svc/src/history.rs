//! Browsing history: paged `git log` with filters, a commit's detail (full message, files with
//! status and `+/-`), per-file diffs of a commit, branches with ahead / behind, and comparisons
//! (branch vs branch, branch vs working tree). Everything goes through the real `git` CLI and is
//! blocking: call it from a background executor.
//!
//! Revisions coming from a UI are validated ([`check_rev`]): never empty, never starting with `-`,
//! no whitespace or control characters. Paths always go after `--`.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::exec::{run_git, run_git_ok, LOCAL_TIMEOUT};
use crate::repo::Repo;

/// Records of a commit list: `hash, short, parents, author, email, unix time, refs, subject`.
const LOG_FORMAT: &str = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%D%x1f%s%x1e";
/// Commits listed per side by a comparison (the side may have more: see `Comparison::ahead` /
/// `behind` for the full counts).
pub const COMPARE_COMMITS: usize = 500;
/// Files listed by a comparison; a larger change set is truncated (see `Comparison::files_total`).
pub const COMPARE_FILES: usize = 2000;
/// Untracked files listed by "branch vs working tree".
const MAX_UNTRACKED: usize = 200;
/// Untracked files bigger than this are listed without line counts.
const MAX_COUNTED_BYTES: u64 = 1_000_000;
/// Largest file `Repo::file_at` returns.
pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

/// Rejects what git would read as an option or what is not a revision at all.
pub fn check_rev(rev: &str) -> Result<&str> {
    let r = rev.trim();
    if r.is_empty() || r.starts_with('-') || r.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Error::InvalidArgument(format!("{rev:?} is not a revision")));
    }
    Ok(r)
}

/// Kind of a name pointing at a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefKind {
    Local,
    Remote,
    Tag,
    /// A detached `HEAD`.
    Head,
}

/// A branch or tag shown next to a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefLabel {
    /// Short name (`main`, `origin/main`, `v1.0`, `HEAD`).
    pub name: String,
    pub kind: RefKind,
    /// `HEAD` points at this branch.
    pub current: bool,
}

/// Parses the `%D` decoration of `--decorate=full` (`HEAD -> refs/heads/main, tag: refs/tags/v1`).
pub fn parse_refs(s: &str) -> Vec<RefLabel> {
    let mut out = Vec::new();
    for raw in s.split(", ") {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        if raw == "HEAD" {
            out.push(RefLabel {
                name: "HEAD".into(),
                kind: RefKind::Head,
                current: true,
            });
            continue;
        }
        let (current, raw) = match raw.strip_prefix("HEAD -> ") {
            Some(r) => (true, r),
            None => (false, raw),
        };
        let label = if let Some(t) = raw.strip_prefix("tag: ") {
            RefLabel {
                name: t.strip_prefix("refs/tags/").unwrap_or(t).to_string(),
                kind: RefKind::Tag,
                current,
            }
        } else if let Some(b) = raw.strip_prefix("refs/heads/") {
            RefLabel {
                name: b.to_string(),
                kind: RefKind::Local,
                current,
            }
        } else if let Some(r) = raw.strip_prefix("refs/remotes/") {
            // `origin/HEAD` is a pointer, not a branch.
            if r.ends_with("/HEAD") {
                continue;
            }
            RefLabel {
                name: r.to_string(),
                kind: RefKind::Remote,
                current,
            }
        } else {
            // Internal refs (checkpoints, stash...) are not shown.
            continue;
        };
        out.push(label);
    }
    out
}

/// One commit of the history list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Author date, seconds since the Unix epoch.
    pub timestamp: i64,
    pub subject: String,
    pub refs: Vec<RefLabel>,
}

impl LogEntry {
    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }
}

/// Parses the output of `git log` with [`LOG_FORMAT`].
pub fn parse_log_entries(text: &str) -> Result<Vec<LogEntry>> {
    let mut out = Vec::new();
    for rec in text.split('\u{1e}') {
        let rec = rec.trim_matches(|c| c == '\n' || c == '\r');
        if rec.is_empty() {
            continue;
        }
        let mut f = rec.splitn(8, '\u{1f}');
        let (
            Some(hash),
            Some(short),
            Some(parents),
            Some(author),
            Some(email),
            Some(ts),
            Some(refs),
        ) = (
            f.next(),
            f.next(),
            f.next(),
            f.next(),
            f.next(),
            f.next(),
            f.next(),
        )
        else {
            return Err(Error::Parse(format!("bad log record: {rec:?}")));
        };
        out.push(LogEntry {
            hash: hash.to_owned(),
            short_hash: short.to_owned(),
            parents: parents.split_whitespace().map(str::to_owned).collect(),
            author: author.to_owned(),
            email: email.to_owned(),
            timestamp: ts.parse().unwrap_or(0),
            subject: f.next().unwrap_or("").to_owned(),
            refs: parse_refs(refs),
        });
    }
    Ok(out)
}

/// What [`Repo::log_page`] lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogQuery {
    pub skip: usize,
    pub limit: usize,
    /// Start from this revision instead of `HEAD`.
    pub rev: Option<String>,
    /// Every branch, tag and remote (`--all`) instead of one revision.
    pub all: bool,
    /// Case-insensitive text in the commit message.
    pub message: Option<String>,
    /// Case-insensitive text in the author name or email.
    pub author: Option<String>,
    /// Only commits touching this path.
    pub path: Option<String>,
}

impl Default for LogQuery {
    fn default() -> Self {
        Self {
            skip: 0,
            limit: 100,
            rev: None,
            all: false,
            message: None,
            author: None,
            path: None,
        }
    }
}

impl LogQuery {
    /// No search filter: the list is the plain history (a graph can be drawn from it).
    pub fn is_plain(&self) -> bool {
        self.message.is_none() && self.author.is_none() && self.path.is_none()
    }

    /// The query for text typed in a search box: `@name` filters by author, `ruta:file` /
    /// `path:file` by path and anything else by message; the parts combine. A bare 7-40 hex string
    /// that is not a word is also looked up in the message (the full hash search is the UI's).
    pub fn parse_search(text: &str) -> Self {
        let mut q = LogQuery::default();
        let mut words: Vec<&str> = Vec::new();
        for tok in text.split_whitespace() {
            if let Some(a) = tok.strip_prefix('@').filter(|a| !a.is_empty()) {
                q.author = Some(a.to_string());
            } else if let Some(p) = tok
                .strip_prefix("ruta:")
                .or_else(|| tok.strip_prefix("path:"))
                .filter(|p| !p.is_empty())
            {
                q.path = Some(p.replace('\\', "/"));
            } else {
                words.push(tok);
            }
        }
        if !words.is_empty() {
            q.message = Some(words.join(" "));
        }
        q
    }
}

/// How a file changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    /// Not tracked yet (only in "branch vs working tree").
    Untracked,
}

impl CommitFileStatus {
    pub const fn letter(self) -> char {
        match self {
            Self::Added => 'A',
            Self::Modified => 'M',
            Self::Deleted => 'D',
            Self::Renamed => 'R',
            Self::Copied => 'C',
            Self::TypeChanged => 'T',
            Self::Untracked => 'U',
        }
    }
}

/// One file of a commit or a comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitFile {
    /// Path on the new side, relative to the repository root.
    pub path: PathBuf,
    /// Path on the old side for a rename or copy.
    pub old_path: Option<PathBuf>,
    pub status: CommitFileStatus,
    pub added: u32,
    pub removed: u32,
    /// Binary: there are no line counts.
    pub binary: bool,
}

impl CommitFile {
    fn new(path: PathBuf, old_path: Option<PathBuf>, status: CommitFileStatus) -> Self {
        Self {
            path,
            old_path,
            status,
            added: 0,
            removed: 0,
            binary: false,
        }
    }
}

/// Parses `git diff --name-status -z` (`M\0path\0`, `R100\0old\0new\0`).
pub fn parse_name_status(bytes: &[u8]) -> Vec<CommitFile> {
    let text = String::from_utf8_lossy(bytes);
    let mut it = text.split('\0').filter(|s| !s.is_empty());
    let mut out = Vec::new();
    while let Some(code) = it.next() {
        let first = code.chars().next().unwrap_or('M');
        let status = match first {
            'A' => CommitFileStatus::Added,
            'D' => CommitFileStatus::Deleted,
            'R' => CommitFileStatus::Renamed,
            'C' => CommitFileStatus::Copied,
            'T' => CommitFileStatus::TypeChanged,
            _ => CommitFileStatus::Modified,
        };
        if matches!(status, CommitFileStatus::Renamed | CommitFileStatus::Copied) {
            let (Some(old), Some(new)) = (it.next(), it.next()) else {
                break;
            };
            out.push(CommitFile::new(
                PathBuf::from(new),
                Some(PathBuf::from(old)),
                status,
            ));
        } else {
            let Some(p) = it.next() else { break };
            out.push(CommitFile::new(PathBuf::from(p), None, status));
        }
    }
    out
}

/// `+N -M` of a path (`None` counts = binary).
type NumstatEntry = (PathBuf, Option<(u32, u32)>);

/// Lines added / removed across the paths of a `git diff --numstat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkingTreeStat {
    /// Paths with changes.
    pub files: u32,
    /// Lines added.
    pub added: u32,
    /// Lines removed.
    pub removed: u32,
    /// Paths without line counts (binary files).
    pub binary: u32,
}

impl WorkingTreeStat {
    pub fn is_empty(&self) -> bool {
        self.files == 0
    }
}

/// Totals of a `git diff --numstat -z` buffer. Pure (the status bar reuses it for tests).
pub fn summarize_numstat(bytes: &[u8]) -> WorkingTreeStat {
    let mut s = WorkingTreeStat::default();
    for (_path, counts) in parse_numstat_z(bytes) {
        s.files += 1;
        match counts {
            Some((a, d)) => {
                s.added += a;
                s.removed += d;
            }
            None => s.binary += 1,
        }
    }
    s
}

/// Parses `git diff --numstat -z` (`1\t2\tpath\0`, renames `1\t2\t\0old\0new\0`).
pub fn parse_numstat_z(bytes: &[u8]) -> Vec<NumstatEntry> {
    let text = String::from_utf8_lossy(bytes);
    let mut it = text.split('\0');
    let mut out = Vec::new();
    while let Some(rec) = it.next() {
        if rec.is_empty() {
            continue;
        }
        let mut f = rec.splitn(3, '\t');
        let (Some(a), Some(d), Some(path)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let counts = match (a.parse::<u32>(), d.parse::<u32>()) {
            (Ok(a), Ok(d)) => Some((a, d)),
            _ => None,
        };
        let path = if path.is_empty() {
            // Rename / copy: the next two records are the old and the new path.
            let (_old, Some(new)) = (it.next(), it.next()) else {
                break;
            };
            new
        } else {
            path
        };
        out.push((PathBuf::from(path), counts));
    }
    out
}

fn merge_counts(files: &mut [CommitFile], counts: Vec<NumstatEntry>) {
    for (path, c) in counts {
        if let Some(f) = files.iter_mut().find(|f| f.path == path) {
            match c {
                Some((a, d)) => {
                    f.added = a;
                    f.removed = d;
                }
                None => f.binary = true,
            }
        }
    }
}

/// A commit in full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitDetail {
    pub entry: LogEntry,
    pub committer: String,
    pub committer_email: String,
    pub commit_time: i64,
    /// Author date in the author's own time zone (`2026-12-01 14:03:22 -0500`).
    pub author_date: String,
    /// Everything after the subject (blank line removed), empty for a one-line message.
    pub body: String,
    /// Files against the first parent (or an empty tree for a root commit).
    pub files: Vec<CommitFile>,
}

impl CommitDetail {
    pub fn totals(&self) -> (u32, u32) {
        self.files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.added, d + f.removed))
    }
}

/// A local or remote branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    /// `main`, or `origin/main` for a remote one.
    pub name: String,
    pub remote: bool,
    pub current: bool,
    /// Upstream of a local branch (`origin/main`).
    pub upstream: Option<String>,
    /// Commits the branch has that its upstream does not.
    pub ahead: u32,
    /// Commits its upstream has that the branch does not.
    pub behind: u32,
    /// The upstream no longer exists.
    pub gone: bool,
    pub hash: String,
    pub short_hash: String,
    pub subject: String,
    pub timestamp: i64,
}

impl Branch {
    /// The name `git switch` takes: the branch itself, or a remote one without its remote
    /// (git creates the tracking branch).
    pub fn switch_name(&self) -> &str {
        if self.remote {
            self.name.split_once('/').map_or(&self.name, |(_, b)| b)
        } else {
            &self.name
        }
    }
}

fn parse_track(s: &str) -> (u32, u32, bool) {
    let s = s.trim().trim_start_matches('[').trim_end_matches(']');
    if s == "gone" {
        return (0, 0, true);
    }
    let (mut ahead, mut behind) = (0, 0);
    for part in s.split(',') {
        let part = part.trim();
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind, false)
}

/// Parses `git for-each-ref` with the format of [`Repo::branches`].
pub fn parse_branches(text: &str) -> Vec<Branch> {
    let mut out = Vec::new();
    for rec in text.split('\u{1e}') {
        let rec = rec.trim_matches(|c| c == '\n' || c == '\r');
        if rec.is_empty() {
            continue;
        }
        let f: Vec<&str> = rec.splitn(9, '\u{1f}').collect();
        if f.len() < 9 {
            continue;
        }
        let (full, head) = (f[0], f[1].trim());
        let (name, remote) = if let Some(n) = full.strip_prefix("refs/heads/") {
            (n, false)
        } else if let Some(n) = full.strip_prefix("refs/remotes/") {
            if n.ends_with("/HEAD") {
                continue;
            }
            (n, true)
        } else {
            continue;
        };
        let (ahead, behind, gone) = parse_track(f[3]);
        out.push(Branch {
            name: name.to_string(),
            remote,
            current: head == "*",
            upstream: Some(f[2].to_string()).filter(|u| !u.is_empty()),
            ahead,
            behind,
            gone,
            hash: f[4].to_string(),
            short_hash: f[5].to_string(),
            timestamp: f[6].parse().unwrap_or(0),
            subject: f[7].to_string(),
        });
    }
    out
}

/// What a comparison diffs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompareMode {
    /// What `target` changed since it left `base` (`base...target`, like a pull request).
    #[default]
    MergeBase,
    /// The two tips as they are (`base target`).
    Direct,
}

/// The result of comparing two revisions, or a revision and the working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub base: String,
    /// `None` = the working tree.
    pub target: Option<String>,
    pub mode: CompareMode,
    pub merge_base: Option<String>,
    /// Commits `target` has that `base` does not (`commits_b`).
    pub ahead: u32,
    /// Commits `base` has that `target` does not (`commits_a`).
    pub behind: u32,
    /// Files that differ, up to [`COMPARE_FILES`].
    pub files: Vec<CommitFile>,
    /// How many files differ in total (may exceed `files.len()`).
    pub files_total: usize,
    /// Unique commits of `base` (`target..base`, up to [`COMPARE_COMMITS`]).
    pub commits_a: Vec<LogEntry>,
    /// Unique commits of `target`, or of `HEAD` for the working tree (`base..target`, up to
    /// [`COMPARE_COMMITS`]).
    pub commits_b: Vec<LogEntry>,
}

impl Comparison {
    pub fn totals(&self) -> (u32, u32) {
        self.files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.added, d + f.removed))
    }
}

impl Repo {
    /// `git log` page by page. Empty for an unborn branch.
    pub fn log_page(&self, q: &LogQuery) -> Result<Vec<LogEntry>> {
        let mut args: Vec<String> = vec![
            "log".into(),
            "--no-color".into(),
            "--decorate=full".into(),
            LOG_FORMAT.into(),
            format!("--max-count={}", q.limit.max(1)),
        ];
        if q.skip > 0 {
            args.push(format!("--skip={}", q.skip));
        }
        if let Some(m) = q.message.as_deref().filter(|m| !m.trim().is_empty()) {
            args.push("-i".into());
            args.push("--fixed-strings".into());
            args.push(format!("--grep={m}"));
        }
        if let Some(a) = q.author.as_deref().filter(|a| !a.trim().is_empty()) {
            args.push("-i".into());
            args.push(format!("--author={a}"));
        }
        if q.all {
            args.push("--all".into());
            // Branches interleave by date otherwise and the graph zig-zags: parents after children.
            args.push("--topo-order".into());
        } else {
            match q.rev.as_deref() {
                Some(r) => args.push(check_rev(r)?.to_string()),
                None => {
                    if !self.has_head() {
                        return Ok(Vec::new());
                    }
                    args.push("HEAD".into());
                }
            }
        }
        if let Some(p) = q.path.as_deref().filter(|p| !p.is_empty()) {
            args.push("--".into());
            args.push(p.to_string());
        }
        let raw = run_git_ok(&self.root, &args)?;
        parse_log_entries(&raw.stdout_string())
    }

    /// The full hash `rev` points at.
    pub fn resolve(&self, rev: &str) -> Result<String> {
        let rev = check_rev(rev)?;
        let spec = format!("{rev}^{{commit}}");
        let raw = run_git_ok(&self.root, &["rev-parse", "--verify", "-q", &spec])?;
        Ok(raw.stdout_string().trim().to_owned())
    }

    /// Message, author and the files of one commit.
    pub fn commit_detail(&self, rev: &str) -> Result<CommitDetail> {
        let rev = check_rev(rev)?;
        let fmt = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%D%x1f%s%x1f%cn%x1f%ce%x1f%ct%x1f%ai%x1f%b";
        let raw = run_git_ok(
            &self.root,
            &["show", "-s", "--no-color", "--decorate=full", fmt, rev],
        )?;
        let text = raw.stdout_string();
        let mut f = text.splitn(13, '\u{1f}');
        let mut next = || f.next().unwrap_or("");
        let (hash, short, parents, author, email, ts, refs, subject) = (
            next(),
            next(),
            next(),
            next(),
            next(),
            next(),
            next(),
            next(),
        );
        let (committer, cemail, cts, adate, body) = (next(), next(), next(), next(), next());
        if hash.trim().is_empty() {
            return Err(Error::Parse(format!("no such commit: {rev}")));
        }
        let entry = LogEntry {
            hash: hash.trim().to_owned(),
            short_hash: short.to_owned(),
            parents: parents.split_whitespace().map(str::to_owned).collect(),
            author: author.to_owned(),
            email: email.to_owned(),
            timestamp: ts.parse().unwrap_or(0),
            subject: subject.to_owned(),
            refs: parse_refs(refs),
        };
        let files = self.commit_files(&entry)?;
        Ok(CommitDetail {
            committer: committer.to_owned(),
            committer_email: cemail.to_owned(),
            commit_time: cts.trim().parse().unwrap_or(entry.timestamp),
            author_date: adate.trim().to_owned(),
            body: body.trim().to_owned(),
            files,
            entry,
        })
    }

    /// The tree arguments of `git diff-tree` for a commit: against its first parent, or
    /// `--root` for the first commit.
    fn commit_tree_args(entry: &LogEntry) -> Vec<String> {
        match entry.parents.first() {
            Some(p) => vec![p.clone(), entry.hash.clone()],
            None => vec!["--root".into(), entry.hash.clone()],
        }
    }

    fn commit_files(&self, entry: &LogEntry) -> Result<Vec<CommitFile>> {
        let trees = Self::commit_tree_args(entry);
        let mut ns: Vec<String> = [
            "diff-tree",
            "-r",
            "-M",
            "-z",
            "--no-commit-id",
            "--name-status",
        ]
        .map(String::from)
        .into();
        ns.extend(trees.iter().cloned());
        let mut files = parse_name_status(&run_git_ok(&self.root, &ns)?.stdout);
        let mut num: Vec<String> = ["diff-tree", "-r", "-M", "-z", "--no-commit-id", "--numstat"]
            .map(String::from)
            .into();
        num.extend(trees);
        merge_counts(
            &mut files,
            parse_numstat_z(&run_git_ok(&self.root, &num)?.stdout),
        );
        files.sort_by_cached_key(|f| f.path.to_string_lossy().to_lowercase());
        Ok(files)
    }

    /// Unified diff of one file of a commit (both names of a rename are given so git pairs them).
    pub fn commit_diff(&self, rev: &str, file: &CommitFile) -> Result<String> {
        let entry = self
            .log_page(&LogQuery {
                rev: Some(check_rev(rev)?.to_string()),
                limit: 1,
                ..LogQuery::default()
            })?
            .into_iter()
            .next()
            .ok_or_else(|| Error::Parse(format!("no such commit: {rev}")))?;
        let mut args: Vec<String> = [
            "diff-tree",
            "-r",
            "-p",
            "-M",
            "--no-color",
            "--no-ext-diff",
            "--no-commit-id",
        ]
        .map(String::from)
        .into();
        args.extend(Self::commit_tree_args(&entry));
        args.push("--".into());
        args.extend(path_specs(file));
        Ok(run_git_ok(&self.root, &args)?.stdout_string())
    }

    /// The whole patch of one commit against its first parent (`git show --patch`). Merge commits
    /// are diffed against the first parent too, so a merge never comes back empty.
    pub fn commit_patch(&self, rev: &str) -> Result<String> {
        let rev = check_rev(rev)?;
        let raw = run_git_ok(
            &self.root,
            &[
                "show",
                "--no-color",
                "--no-ext-diff",
                "--format=",
                "--patch",
                "--first-parent",
                "-m",
                rev,
            ],
        )?;
        Ok(raw.stdout_string())
    }

    /// The content of `path` at `rev` (`git cat-file blob rev:path`).
    pub fn file_at(&self, rev: &str, path: &Path) -> Result<Vec<u8>> {
        let rev = check_rev(rev)?;
        let spec = format!("{rev}:{}", path.to_string_lossy().replace('\\', "/"));
        let raw = run_git_ok(&self.root, &["cat-file", "blob", &spec])?;
        if raw.stdout.len() > MAX_FILE_BYTES {
            return Err(Error::InvalidArgument(format!(
                "{} is too large to open at a revision",
                path.display()
            )));
        }
        Ok(raw.stdout)
    }

    /// Writes `path` as it was at `rev` under `base_dir/<hash>/<path>` and returns that path, so a
    /// viewer can open it like any file (and highlight it by its extension). The folder is named
    /// by the commit hash, so the copy is reused and never goes stale. Folders untouched for
    /// three days are removed first.
    pub fn materialize_at(&self, rev: &str, path: &Path, base_dir: &Path) -> Result<PathBuf> {
        let hash = self.resolve(rev)?;
        let rel: PathBuf = path
            .components()
            .filter(|c| matches!(c, std::path::Component::Normal(_)))
            .collect();
        if rel.as_os_str().is_empty() {
            return Err(Error::InvalidArgument("empty path".into()));
        }
        let dest = base_dir.join(&hash[..hash.len().min(16)]).join(&rel);
        if !dest.is_file() {
            let bytes = self.file_at(&hash, path)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, bytes)?;
        }
        prune_old(base_dir, std::time::Duration::from_secs(3 * 86_400));
        Ok(dest)
    }

    /// Local and remote branches, with ahead / behind of each local one against its upstream.
    pub fn branches(&self) -> Result<Vec<Branch>> {
        let fmt = "--format=%(refname)%1f%(HEAD)%1f%(upstream:short)%1f%(upstream:track)%1f%(objectname)%1f%(objectname:short)%1f%(committerdate:unix)%1f%(contents:subject)%1f%1e";
        let raw = run_git_ok(
            &self.root,
            &["for-each-ref", fmt, "refs/heads", "refs/remotes"],
        )?;
        let mut list = parse_branches(&raw.stdout_string());
        // Current first, then locals, then remotes; most recent first inside each group.
        list.sort_by(|a, b| {
            b.current
                .cmp(&a.current)
                .then(a.remote.cmp(&b.remote))
                .then(b.timestamp.cmp(&a.timestamp))
                .then(a.name.cmp(&b.name))
        });
        Ok(list)
    }

    /// Tags, most recent first, for a reference picker.
    pub fn tags(&self) -> Result<Vec<RefLabel>> {
        let fmt = "--format=%(refname:short)%1e";
        let raw = run_git_ok(
            &self.root,
            &["for-each-ref", "--sort=-creatordate", fmt, "refs/tags"],
        )?;
        Ok(raw
            .stdout_string()
            .split('\u{1e}')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|name| RefLabel {
                name: name.to_string(),
                kind: RefKind::Tag,
                current: false,
            })
            .collect())
    }

    /// Compares `base` with `target` (`None` = the working tree).
    pub fn compare(
        &self,
        base: &str,
        target: Option<&str>,
        mode: CompareMode,
    ) -> Result<Comparison> {
        let base = check_rev(base)?.to_string();
        let target = target
            .map(|t| check_rev(t).map(str::to_owned))
            .transpose()?;
        let tip = target.clone().unwrap_or_else(|| "HEAD".to_string());
        let merge_base = run_git(&self.root, &["merge-base", &base, &tip], LOCAL_TIMEOUT)
            .ok()
            .filter(|r| r.success())
            .map(|r| r.stdout_string().trim().to_owned())
            .filter(|s| !s.is_empty());
        let range = format!("{base}...{tip}");
        let counts = run_git_ok(&self.root, &["rev-list", "--left-right", "--count", &range])?
            .stdout_string();
        let mut n = counts
            .split_whitespace()
            .map(|t| t.parse::<u32>().unwrap_or(0));
        let (behind, ahead) = (n.next().unwrap_or(0), n.next().unwrap_or(0));

        let mut files = self.compare_files(&base, target.as_deref(), mode)?;
        if target.is_none() {
            files.extend(self.untracked_files(&files));
        }
        files.sort_by_cached_key(|f| f.path.to_string_lossy().to_lowercase());
        let files_total = files.len();
        files.truncate(COMPARE_FILES);

        let commits_b = self
            .log_page(&LogQuery {
                limit: COMPARE_COMMITS,
                rev: Some(format!("{base}..{tip}")),
                ..LogQuery::default()
            })
            .unwrap_or_default();
        let commits_a = self
            .log_page(&LogQuery {
                limit: COMPARE_COMMITS,
                rev: Some(format!("{tip}..{base}")),
                ..LogQuery::default()
            })
            .unwrap_or_default();
        Ok(Comparison {
            base,
            target,
            mode,
            merge_base,
            ahead,
            behind,
            files,
            files_total,
            commits_a,
            commits_b,
        })
    }

    fn compare_args(base: &str, target: Option<&str>, mode: CompareMode) -> Vec<String> {
        match (target, mode) {
            (Some(t), CompareMode::MergeBase) => vec![format!("{base}...{t}")],
            (Some(t), CompareMode::Direct) => vec![base.to_string(), t.to_string()],
            (None, _) => vec![base.to_string()],
        }
    }

    fn compare_files(
        &self,
        base: &str,
        target: Option<&str>,
        mode: CompareMode,
    ) -> Result<Vec<CommitFile>> {
        let spec = Self::compare_args(base, target, mode);
        let run = |flag: &str| -> Result<Vec<u8>> {
            let mut a: Vec<String> = ["diff", "-M", "-z", "--no-color", "--no-ext-diff", flag]
                .map(String::from)
                .into();
            a.extend(spec.iter().cloned());
            a.push("--".into());
            Ok(run_git_ok(&self.root, &a)?.stdout)
        };
        let mut files = parse_name_status(&run("--name-status")?);
        merge_counts(&mut files, parse_numstat_z(&run("--numstat")?));
        Ok(files)
    }

    fn untracked_files(&self, known: &[CommitFile]) -> Vec<CommitFile> {
        let Ok(raw) = run_git(
            &self.root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            LOCAL_TIMEOUT,
        ) else {
            return Vec::new();
        };
        String::from_utf8_lossy(&raw.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
            .filter(|p| !known.iter().any(|f| f.path == Path::new(p)))
            .take(MAX_UNTRACKED)
            .map(|p| {
                let mut f = CommitFile::new(PathBuf::from(p), None, CommitFileStatus::Untracked);
                match count_lines(&self.root.join(p)) {
                    Some(n) => f.added = n,
                    None => f.binary = true,
                }
                f
            })
            .collect()
    }

    /// Unified diff of one file of a comparison.
    pub fn compare_diff(
        &self,
        base: &str,
        target: Option<&str>,
        mode: CompareMode,
        file: &CommitFile,
    ) -> Result<String> {
        let base = check_rev(base)?;
        let target = target.map(check_rev).transpose()?;
        let mut args: Vec<String> = ["diff", "-M", "--no-color", "--no-ext-diff"]
            .map(String::from)
            .into();
        args.extend(Self::compare_args(base, target, mode));
        args.push("--".into());
        args.extend(path_specs(file));
        Ok(run_git_ok(&self.root, &args)?.stdout_string())
    }

    /// `git switch -c <name> [start]` is the one operation of this module that writes; it lives in
    /// [`crate::GitAction::CreateBranch`]. This validates the name the same way.
    pub fn is_valid_branch_name(&self, name: &str) -> bool {
        let n = name.trim();
        !n.is_empty()
            && !n.starts_with('-')
            && run_git(
                &self.root,
                &["check-ref-format", "--branch", n],
                LOCAL_TIMEOUT,
            )
            .map(|r| r.success())
            .unwrap_or(false)
    }
}

/// Compares two refs. `three_dot` uses the merge base (`a...b`, like a pull request); otherwise the
/// two tips are diffed directly (`a b`).
pub fn compare_refs(repo: &Repo, a: &str, b: &str, three_dot: bool) -> Result<Comparison> {
    let mode = if three_dot {
        CompareMode::MergeBase
    } else {
        CompareMode::Direct
    };
    repo.compare(a, Some(b), mode)
}

/// Unified diff of `path` between the merge-base of `a` and `b` and `b` (the three-dot span, like
/// [`compare_refs`] with `three_dot = true`).
pub fn file_diff_between(repo: &Repo, a: &str, b: &str, path: &Path) -> Result<String> {
    let file = CommitFile::new(path.to_path_buf(), None, CommitFileStatus::Modified);
    repo.compare_diff(a, Some(b), CompareMode::MergeBase, &file)
}

/// Both names of a rename / copy, else the path.
fn path_specs(file: &CommitFile) -> Vec<String> {
    let s = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let mut v = vec![s(&file.path)];
    if let Some(o) = &file.old_path {
        v.push(s(o));
    }
    v
}

/// Lines of a text file; `None` for a binary or an unreadable / huge one.
fn count_lines(path: &Path) -> Option<u32> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_COUNTED_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    let n = bytes.iter().filter(|b| **b == b'\n').count() as u32;
    Some(n + u32::from(bytes.last().is_some_and(|b| *b != b'\n')))
}

fn prune_old(dir: &Path, max_age: std::time::Duration) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for e in rd.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > max_age);
        if old && e.path().is_dir() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decorations() {
        let r = parse_refs(
            "HEAD -> refs/heads/main, tag: refs/tags/v1.0, refs/remotes/origin/main, refs/remotes/origin/HEAD, refs/selachi/checkpoints/1-a",
        );
        let names: Vec<_> = r
            .iter()
            .map(|l| (l.name.as_str(), l.kind, l.current))
            .collect();
        assert_eq!(
            names,
            [
                ("main", RefKind::Local, true),
                ("v1.0", RefKind::Tag, false),
                ("origin/main", RefKind::Remote, false),
            ]
        );
        assert_eq!(parse_refs("HEAD")[0].kind, RefKind::Head);
        assert!(parse_refs("").is_empty());
    }

    #[test]
    fn log_records() {
        let s = "aaa\u{1f}a\u{1f}p1 p2\u{1f}Ann\u{1f}a@x\u{1f}1700000000\u{1f}HEAD -> refs/heads/main\u{1f}feat: x\u{1e}\nbbb\u{1f}b\u{1f}\u{1f}Zoe\u{1f}z@x\u{1f}1\u{1f}\u{1f}\u{1e}\n";
        let e = parse_log_entries(s).unwrap();
        assert_eq!(e.len(), 2);
        assert!(e[0].is_merge());
        assert_eq!(e[0].parents, ["p1", "p2"]);
        assert_eq!(e[0].refs[0].name, "main");
        assert!(e[1].parents.is_empty());
        assert_eq!(e[1].subject, "");
        assert!(parse_log_entries("bad\u{1e}").is_err());
    }

    #[test]
    fn name_status_and_numstat() {
        let files = parse_name_status(b"M\0a.rs\0R100\0old.rs\0new.rs\0D\0gone\0A\0n\0");
        assert_eq!(files.len(), 4);
        assert_eq!(files[1].status, CommitFileStatus::Renamed);
        assert_eq!(files[1].old_path.as_deref(), Some(Path::new("old.rs")));
        let counts = parse_numstat_z(b"1\t2\ta.rs\0-\t-\tn\0");
        assert_eq!(counts[0], (PathBuf::from("a.rs"), Some((1, 2))));
        assert_eq!(counts[1], (PathBuf::from("n"), None));
        let renamed = parse_numstat_z(b"3\t0\t\0old.rs\0new.rs\0");
        assert_eq!(renamed, vec![(PathBuf::from("new.rs"), Some((3, 0)))]);
    }

    #[test]
    fn track_strings() {
        assert_eq!(parse_track("[ahead 1, behind 2]"), (1, 2, false));
        assert_eq!(parse_track("[behind 4]"), (0, 4, false));
        assert_eq!(parse_track("[ahead 3]"), (3, 0, false));
        assert_eq!(parse_track("[gone]"), (0, 0, true));
        assert_eq!(parse_track(""), (0, 0, false));
    }

    #[test]
    fn search_syntax() {
        let q = LogQuery::parse_search("fix parser @ana ruta:src/lib.rs");
        assert_eq!(q.message.as_deref(), Some("fix parser"));
        assert_eq!(q.author.as_deref(), Some("ana"));
        assert_eq!(q.path.as_deref(), Some("src/lib.rs"));
        assert!(!q.is_plain());
        assert!(LogQuery::parse_search("   ").is_plain());
        assert_eq!(LogQuery::parse_search("@").author, None);
    }

    #[test]
    fn revs_are_validated() {
        assert!(check_rev("main").is_ok());
        assert!(check_rev("--output=x").is_err());
        assert!(check_rev("a b").is_err());
        assert!(check_rev(" ").is_err());
    }

    #[test]
    fn remote_branch_switch_name() {
        let b = |name: &str, remote| Branch {
            name: name.into(),
            remote,
            current: false,
            upstream: None,
            ahead: 0,
            behind: 0,
            gone: false,
            hash: String::new(),
            short_hash: String::new(),
            subject: String::new(),
            timestamp: 0,
        };
        assert_eq!(b("origin/feat/x", true).switch_name(), "feat/x");
        assert_eq!(b("feat/x", false).switch_name(), "feat/x");
    }

    // ----- comparisons against a real temporary repository ---------------------------------

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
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
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn commit(dir: &Path, msg: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", msg]);
    }

    fn new_repo(dir: &Path) {
        git(dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        commit(dir, "init");
    }

    fn open(dir: &Path) -> Repo {
        Repo::discover(dir).unwrap().expect("a repository")
    }

    fn letters(c: &Comparison) -> Vec<(String, char)> {
        let mut v: Vec<_> = c
            .files
            .iter()
            .map(|f| {
                (
                    f.path.to_string_lossy().replace('\\', "/"),
                    f.status.letter(),
                )
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    fn compare_three_dot_vs_two_dot_and_commits_per_side() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        new_repo(d);
        git(d, &["switch", "-q", "-c", "feature"]);
        std::fs::write(d.join("feat.txt"), "feature\n").unwrap();
        commit(d, "feat work");
        git(d, &["switch", "-q", "main"]);
        std::fs::write(d.join("main.txt"), "main\n").unwrap();
        commit(d, "main work");
        let repo = open(d);

        let mb = compare_refs(&repo, "main", "feature", true).unwrap();
        assert_eq!((mb.ahead, mb.behind), (1, 1), "one commit each way");
        assert_eq!(mb.commits_b.len(), 1);
        assert_eq!(mb.commits_b[0].subject, "feat work");
        assert_eq!(mb.commits_a.len(), 1);
        assert_eq!(mb.commits_a[0].subject, "main work");
        assert_eq!(mb.files_total, 1);
        assert_eq!(
            mb.files[0].path.to_string_lossy().replace('\\', "/"),
            "feat.txt",
            "from the merge base only the feature side changed"
        );

        let direct = compare_refs(&repo, "main", "feature", false).unwrap();
        let paths: Vec<String> = direct
            .files
            .iter()
            .map(|f| f.path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(paths.contains(&"feat.txt".to_string()));
        assert!(
            paths.contains(&"main.txt".to_string()),
            "the direct diff also sees main's file missing on feature: {paths:?}"
        );
    }

    #[test]
    fn compare_reports_added_modified_deleted_and_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git(d, &["init", "-q"]);
        for (name, body) in [
            ("keep.txt", "keep\n"),
            ("mod.txt", "old\n"),
            ("del.txt", "bye\n"),
            ("old.txt", "move me\n"),
        ] {
            std::fs::write(d.join(name), body).unwrap();
        }
        commit(d, "base");
        git(d, &["switch", "-q", "-c", "feature"]);
        std::fs::write(d.join("new.txt"), "new\n").unwrap();
        std::fs::write(d.join("mod.txt"), "new body\n").unwrap();
        std::fs::remove_file(d.join("del.txt")).unwrap();
        git(d, &["mv", "old.txt", "renamed.txt"]);
        commit(d, "change kinds");

        let cmp = compare_refs(&open(d), "main", "feature", true).unwrap();
        assert_eq!(
            letters(&cmp),
            vec![
                ("del.txt".to_string(), 'D'),
                ("mod.txt".to_string(), 'M'),
                ("new.txt".to_string(), 'A'),
                ("renamed.txt".to_string(), 'R'),
            ]
        );
    }

    #[test]
    fn file_diff_between_uses_the_three_dot_span() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        new_repo(d);
        git(d, &["switch", "-q", "-c", "feature"]);
        std::fs::write(d.join("feat.txt"), "feature\n").unwrap();
        commit(d, "feat work");
        git(d, &["switch", "-q", "main"]);

        let repo = open(d);
        let diff = file_diff_between(&repo, "main", "feature", Path::new("feat.txt")).unwrap();
        assert!(diff.contains("+feature"), "{diff}");
        assert!(diff.contains("feat.txt"));
    }

    #[test]
    fn tags_lists_local_tags() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        new_repo(d);
        git(d, &["tag", "v1.0"]);
        git(d, &["tag", "-a", "v2.0", "-m", "release"]);
        let tags = open(d).tags().unwrap();
        let names: Vec<_> = tags.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"v1.0"));
        assert!(names.contains(&"v2.0"));
        assert!(tags.iter().all(|t| t.kind == RefKind::Tag && !t.current));
    }
}
