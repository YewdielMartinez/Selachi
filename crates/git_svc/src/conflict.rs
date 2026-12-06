//! Merge / rebase / cherry-pick state and conflict resolution.
//!
//! The operation in progress is detected from the git dir (`git rev-parse --git-dir`, so linked
//! worktrees work). A conflicted file is parsed into its blocks, each with the two sides (and the
//! diff3 base when present); [`resolve`] rewrites one block preserving the file's line endings and
//! [`Repo::mark_resolved`] stages it. Everything here is local and does not run any prompts.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::exec::{run_git, run_git_ok, run_git_ok_with, Opts, LOCAL_TIMEOUT};
use crate::repo::Repo;

/// The operation that left the repository with conflicts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictOperation {
    Merge,
    Rebase,
    /// `git rebase` in its `am` back end (`rebase-apply/`).
    RebaseApply,
    CherryPick,
}

/// A merge / rebase / cherry-pick in progress. `ours` is what git calls ours (HEAD, or the branch
/// being rebased onto) and `theirs` the incoming side (the merged branch, the replayed commit...).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationState {
    pub kind: ConflictOperation,
    pub ours: Option<String>,
    pub theirs: Option<String>,
}

/// What to put where a block was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Ours,
    Theirs,
    /// Ours then theirs.
    Both,
    /// Theirs then ours.
    TheirsThenOurs,
    /// Verbatim text (its `\n` are converted to the file's line ending).
    Custom(String),
}

/// One conflict block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictBlock {
    /// Ours, as it appears in the file (line endings included).
    pub ours: String,
    /// The diff3 base, when the file was written with `merge.conflictStyle = diff3` / `zdiff3`.
    pub base: Option<String>,
    pub theirs: String,
    pub ours_label: String,
    pub base_label: Option<String>,
    pub theirs_label: String,
    /// 0-based line range of the block, start marker through end marker (end exclusive).
    pub lines: Range<usize>,
    /// Byte range of the block in the file (markers included).
    pub bytes: Range<usize>,
}

impl ConflictBlock {
    /// The text `choice` replaces this block with. `eol` is the file's line ending.
    pub fn render(&self, choice: &Choice, eol: &str) -> String {
        match choice {
            Choice::Ours => self.ours.clone(),
            Choice::Theirs => self.theirs.clone(),
            Choice::Both => join_sides(&self.ours, &self.theirs, eol),
            Choice::TheirsThenOurs => join_sides(&self.theirs, &self.ours, eol),
            Choice::Custom(text) => {
                let mut out = normalize_eol(text, eol);
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push_str(eol);
                }
                out
            }
        }
    }
}

struct Line<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn lines_of(text: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    for part in text.split_inclusive('\n') {
        let end = start + part.len();
        out.push(Line {
            start,
            end,
            text: part,
        });
        start = end;
    }
    if start < text.len() {
        out.push(Line {
            start,
            end: text.len(),
            text: &text[start..],
        });
    }
    out
}

/// The label of a conflict marker line (`<<<<<<< HEAD` -> `HEAD`), or `None` when the line is not
/// that marker. A line with anything but the seven characters and an optional label is content.
fn marker(line: &str, ch: char) -> Option<&str> {
    let mut end = line.len();
    while end > 0 && (line.as_bytes()[end - 1] == b'\n' || line.as_bytes()[end - 1] == b'\r') {
        end -= 1;
    }
    let text = &line[..end];
    if text.len() < 7 || !text.as_bytes()[..7].iter().all(|b| *b == ch as u8) {
        return None;
    }
    let rest = &text[7..];
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix(' ').map(str::trim)
    }
}

fn eol_of(text: &str) -> &'static str {
    match text.find('\n') {
        Some(i) if i > 0 && text.as_bytes()[i - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

fn normalize_eol(text: &str, eol: &str) -> String {
    let mut out = text.replace("\r\n", "\n");
    if eol != "\n" {
        out = out.replace('\n', eol);
    }
    out
}

fn join_sides(first: &str, second: &str, eol: &str) -> String {
    if first.is_empty() {
        return second.to_owned();
    }
    if second.is_empty() {
        return first.to_owned();
    }
    let mut out = String::with_capacity(first.len() + second.len() + eol.len());
    out.push_str(first);
    if !first.ends_with('\n') {
        out.push_str(eol);
    }
    out.push_str(second);
    out
}

/// Parses the conflict blocks of a file. A bare `<<<<<<<` without `=======`/`>>>>>>>`, or a stray
/// `=======`, is file content and produces no block.
pub fn parse_conflicts(text: &str) -> Vec<ConflictBlock> {
    let lines = lines_of(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(ours_label) = marker(lines[i].text, '<') else {
            i += 1;
            continue;
        };
        let start = i;
        let mut base_marker: Option<usize> = None;
        let mut separator: Option<usize> = None;
        let mut j = i + 1;
        while j < lines.len() {
            if marker(lines[j].text, '|').is_some() {
                base_marker.get_or_insert(j);
                j += 1;
                continue;
            }
            if marker(lines[j].text, '=').is_some() {
                separator = Some(j);
                break;
            }
            if marker(lines[j].text, '>').is_some() || marker(lines[j].text, '<').is_some() {
                break;
            }
            j += 1;
        }
        let Some(separator) = separator else {
            i = start + 1;
            continue;
        };
        let mut end_marker: Option<(usize, &str)> = None;
        let mut k = separator + 1;
        while k < lines.len() {
            if let Some(label) = marker(lines[k].text, '>') {
                end_marker = Some((k, label));
                break;
            }
            k += 1;
        }
        let Some((end, theirs_label)) = end_marker else {
            i = start + 1;
            continue;
        };
        let join =
            |range: Range<usize>| -> String { range.map(|n| lines[n].text).collect::<String>() };
        let ours_end = base_marker.unwrap_or(separator);
        out.push(ConflictBlock {
            ours: join(start + 1..ours_end),
            base: base_marker.map(|b| join(b + 1..separator)),
            theirs: join(separator + 1..end),
            ours_label: ours_label.to_owned(),
            base_label: base_marker
                .and_then(|b| marker(lines[b].text, '|'))
                .map(str::to_owned),
            theirs_label: theirs_label.to_owned(),
            lines: start..end + 1,
            bytes: lines[start].start..lines[end].end,
        });
        i = end + 1;
    }
    out
}

/// Rewrites block `block_idx` of `text`. The rest of the file, and the chosen side's line endings,
/// are kept byte for byte.
pub fn resolve_text(text: &str, block_idx: usize, choice: &Choice) -> Result<String> {
    let blocks = parse_conflicts(text);
    let Some(block) = blocks.get(block_idx) else {
        return Err(Error::InvalidArgument(format!(
            "no conflict block {block_idx} ({} found)",
            blocks.len()
        )));
    };
    let chosen = block.render(choice, eol_of(text));
    let mut out = String::with_capacity(text.len() + chosen.len());
    out.push_str(&text[..block.bytes.start]);
    out.push_str(&chosen);
    out.push_str(&text[block.bytes.end..]);
    Ok(out)
}

fn read_text(path: &Path) -> Result<String> {
    let raw = std::fs::read(path)?;
    String::from_utf8(raw)
        .map_err(|_| Error::Parse(format!("{} is not valid UTF-8", path.display())))
}

/// Resolves one block of `path` in place and returns how many blocks remain.
pub fn resolve(path: &Path, block_idx: usize, choice: &Choice) -> Result<usize> {
    let text = read_text(path)?;
    let out = resolve_text(&text, block_idx, choice)?;
    std::fs::write(path, out.as_bytes())?;
    Ok(parse_conflicts(&out).len())
}

fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn head_branch(git_dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_owned)
}

fn short(hash: &str) -> String {
    hash.chars().take(8).collect()
}

fn parse_merge_subject(line: &str) -> (Option<String>, Option<String>) {
    let rest = ["Merge remote-tracking branch '", "Merge branch '"]
        .into_iter()
        .find_map(|prefix| line.strip_prefix(prefix));
    let Some(rest) = rest else {
        return (None, None);
    };
    let Some((theirs, tail)) = rest.split_once('\'') else {
        return (None, None);
    };
    let ours = tail
        .rsplit_once(" into ")
        .map(|(_, o)| o.trim().to_owned())
        .filter(|o| !o.is_empty());
    (ours, (!theirs.is_empty()).then(|| theirs.to_owned()))
}

/// Detects a merge / rebase / cherry-pick in progress in `git_dir` (the directory printed by
/// `git rev-parse --absolute-git-dir`, so linked worktrees are handled).
pub fn operation_state(git_dir: &Path) -> Option<OperationState> {
    for (dir, kind) in [
        (git_dir.join("rebase-merge"), ConflictOperation::Rebase),
        (git_dir.join("rebase-apply"), ConflictOperation::RebaseApply),
    ] {
        if dir.is_dir() {
            let branch = read_trim(&dir.join("head-name")).map(|name| {
                name.strip_prefix("refs/heads/")
                    .unwrap_or(name.as_str())
                    .to_owned()
            });
            let onto = read_trim(&dir.join("onto")).map(|h| short(&h));
            return Some(OperationState {
                kind,
                ours: onto,
                theirs: branch,
            });
        }
    }
    if git_dir.join("CHERRY_PICK_HEAD").exists() {
        return Some(OperationState {
            kind: ConflictOperation::CherryPick,
            ours: head_branch(git_dir),
            theirs: read_trim(&git_dir.join("CHERRY_PICK_HEAD")).map(|h| short(&h)),
        });
    }
    if git_dir.join("MERGE_HEAD").exists() {
        let (ours, theirs) = read_trim(&git_dir.join("MERGE_MSG"))
            .as_deref()
            .and_then(|msg| msg.lines().next())
            .map_or((None, None), parse_merge_subject);
        return Some(OperationState {
            kind: ConflictOperation::Merge,
            ours: ours.or_else(|| head_branch(git_dir)),
            theirs,
        });
    }
    None
}

impl Repo {
    /// The git dir as git resolves it right now (`--absolute-git-dir`), falling back to the one
    /// found on discovery. Linked worktrees have their own directory.
    fn resolved_git_dir(&self) -> PathBuf {
        run_git(
            &self.root,
            &["rev-parse", "--absolute-git-dir"],
            LOCAL_TIMEOUT,
        )
        .ok()
        .filter(crate::exec::Raw::success)
        .map(|raw| PathBuf::from(raw.stdout_string().trim()))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| self.git_dir.clone())
    }

    /// The merge / rebase / cherry-pick in progress, if any.
    pub fn conflict_operation(&self) -> Result<Option<OperationState>> {
        Ok(operation_state(&self.resolved_git_dir()))
    }

    /// The text of a conflicted file (relative to the repository root).
    pub fn conflict_text(&self, path: &Path) -> Result<String> {
        read_text(&self.root.join(path))
    }

    /// The blocks of a conflicted file (relative to the repository root).
    pub fn conflict_blocks(&self, path: &Path) -> Result<Vec<ConflictBlock>> {
        Ok(parse_conflicts(&self.conflict_text(path)?))
    }

    /// Resolves one block of `path` in place; returns how many blocks remain.
    pub fn resolve_conflict(
        &self,
        path: &Path,
        block_idx: usize,
        choice: &Choice,
    ) -> Result<usize> {
        resolve(&self.root.join(path), block_idx, choice)
    }

    /// `git add` of the resolved file (marks it as resolved for the operation).
    pub fn mark_resolved(&self, path: &Path) -> Result<()> {
        let rel = path.to_string_lossy().replace('\\', "/");
        run_git_ok(&self.root, &["add", "--", &rel])?;
        Ok(())
    }

    /// `git merge|rebase|am|cherry-pick --continue` for the operation in progress. The editor is
    /// replaced by `true`, so no window opens and the default message is accepted.
    pub fn continue_conflict(&self) -> Result<()> {
        let state = self
            .conflict_operation()?
            .ok_or_else(|| Error::InvalidArgument("no hay una operación en curso".into()))?;
        let args: &[&str] = match state.kind {
            // `merge --continue` is `commit` with the prepared message: `--no-edit` keeps the
            // editor closed even where GIT_EDITOR cannot be resolved.
            ConflictOperation::Merge => &["commit", "--no-edit"],
            ConflictOperation::Rebase => &["rebase", "--continue"],
            ConflictOperation::RebaseApply => &["am", "--continue"],
            ConflictOperation::CherryPick => &["cherry-pick", "--continue"],
        };
        run_git_ok_with(
            &self.root,
            args,
            &Opts {
                envs: vec![("GIT_EDITOR", "true".into())],
                stdin: None,
            },
            LOCAL_TIMEOUT,
        )?;
        Ok(())
    }

    /// `git merge|rebase|am|cherry-pick --abort` for the operation in progress.
    pub fn abort_conflict(&self) -> Result<()> {
        let state = self
            .conflict_operation()?
            .ok_or_else(|| Error::InvalidArgument("no hay una operación en curso".into()))?;
        let args: &[&str] = match state.kind {
            ConflictOperation::Merge => &["merge", "--abort"],
            ConflictOperation::Rebase => &["rebase", "--abort"],
            ConflictOperation::RebaseApply => &["am", "--abort"],
            ConflictOperation::CherryPick => &["cherry-pick", "--abort"],
        };
        run_git_ok(&self.root, args)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_simple_block_with_crlf() {
        let text =
            "before\r\n<<<<<<< HEAD\r\nmine\r\n=======\r\ntheirs\r\n>>>>>>> feature\r\nafter\r\n";
        let blocks = parse_conflicts(text);
        assert_eq!(blocks.len(), 1);
        let b = &blocks[0];
        assert_eq!(b.ours_label, "HEAD");
        assert_eq!(b.theirs_label, "feature");
        assert_eq!(b.ours, "mine\r\n");
        assert_eq!(b.theirs, "theirs\r\n");
        assert!(b.base.is_none());
        assert_eq!(b.lines, 1..6);
    }

    #[test]
    fn parses_diff3_base_and_several_blocks() {
        let text =
            "<<<<<<< HEAD\nours 1\n||||||| base\nbase 1\n=======\ntheirs 1\n>>>>>>> feature\n\
                    middle\n\
                    <<<<<<< HEAD\nours 2\n=======\ntheirs 2\n>>>>>>> feature\n";
        let blocks = parse_conflicts(text);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].base.as_deref(), Some("base 1\n"));
        assert_eq!(blocks[0].base_label.as_deref(), Some("base"));
        assert_eq!(blocks[1].ours, "ours 2\n");
        // Resolving the first keeps the second intact.
        let out = resolve_text(text, 0, &Choice::Ours).unwrap();
        assert!(out.contains("ours 1\n"));
        assert!(!out.contains("theirs 1"));
        assert!(out.contains("<<<<<<< HEAD\nours 2\n"));
        let remaining = parse_conflicts(&out);
        assert_eq!(remaining.len(), 1);
        let out = resolve_text(&out, 0, &Choice::Theirs).unwrap();
        assert_eq!(out, "ours 1\nmiddle\ntheirs 2\n");
    }

    #[test]
    fn a_lone_separator_or_unclosed_marker_is_not_a_conflict() {
        assert!(parse_conflicts("a\n=======\nb\n").is_empty());
        assert!(parse_conflicts("a\n<<<<<<< HEAD\nmine\n").is_empty());
        assert!(parse_conflicts("a\n<<<<<<< HEAD\nmine\n=======\ntheirs\n").is_empty());
        // A marker-looking line with text before it is content.
        assert!(parse_conflicts("x <<<<<<< HEAD\n=======\n>>>>>>> y\n").is_empty());
    }

    #[test]
    fn choices_preserve_the_file_eol() {
        let text = "<<<<<<< HEAD\r\nmine\r\n=======\r\ntheirs\r\n>>>>>>> feature\r\n";
        assert_eq!(resolve_text(text, 0, &Choice::Ours).unwrap(), "mine\r\n");
        assert_eq!(
            resolve_text(text, 0, &Choice::Both).unwrap(),
            "mine\r\ntheirs\r\n"
        );
        assert_eq!(
            resolve_text(text, 0, &Choice::TheirsThenOurs).unwrap(),
            "theirs\r\nmine\r\n"
        );
        // Custom text gets the file's line endings and a final one.
        assert_eq!(
            resolve_text(text, 0, &Choice::Custom("a\nb".into())).unwrap(),
            "a\r\nb\r\n"
        );
    }

    #[test]
    fn labels_need_the_exact_marker() {
        assert_eq!(marker("<<<<<<< HEAD\n", '<'), Some("HEAD"));
        assert_eq!(marker(">>>>>>> feature/x\n", '>'), Some("feature/x"));
        assert_eq!(marker("=======\n", '='), Some(""));
        assert_eq!(marker("========\n", '='), None, "eight equals is content");
        assert_eq!(marker("<<< HEAD\n", '<'), None);
        assert_eq!(marker("x=======\n", '='), None);
    }

    #[test]
    fn operation_markers_are_in_priority_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("rebase-merge")).unwrap();
        std::fs::write(
            dir.path().join("rebase-merge/head-name"),
            "refs/heads/feat\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("rebase-merge/onto"), "0123456789abcdef\n").unwrap();
        std::fs::write(dir.path().join("MERGE_HEAD"), "deadbeef\n").unwrap();
        let state = operation_state(dir.path()).unwrap();
        assert_eq!(state.kind, ConflictOperation::Rebase);
        assert_eq!(state.theirs.as_deref(), Some("feat"));
        assert_eq!(state.ours.as_deref(), Some("01234567"));
    }

    #[test]
    fn merge_subject_names_both_sides() {
        assert_eq!(
            parse_merge_subject("Merge branch 'feature/x' into main"),
            (Some("main".into()), Some("feature/x".into()))
        );
        assert_eq!(
            parse_merge_subject("Merge remote-tracking branch 'origin/main' into dev"),
            (Some("dev".into()), Some("origin/main".into()))
        );
        assert_eq!(
            parse_merge_subject("Merge branch 'feature' of https://x/y into main"),
            (Some("main".into()), Some("feature".into()))
        );
    }
}
