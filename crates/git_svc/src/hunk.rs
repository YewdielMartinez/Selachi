//! Hunk-level staging: builds a patch holding a single hunk of a `git diff` and applies it to the
//! index with `git apply --cached` (`-R` to unstage), the patch going through stdin.
//!
//! The builder works on the **raw** diff text and never trims or re-joins lines, so CRLF line
//! endings and the `\ No newline at end of file` marker survive byte for byte. Nothing here runs
//! on its own: the panel calls [`Repo::apply_hunk`] when the user clicks a hunk's button.

use std::path::Path;

use crate::error::{Error, Result};
use crate::exec::{run_git_ok_with, Opts, LOCAL_TIMEOUT};
use crate::repo::Repo;

/// The four numbers of a hunk header, `@@ -old_start,old_len +new_start,new_len @@`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkRange {
    pub old_start: usize,
    pub old_len: usize,
    pub new_start: usize,
    pub new_len: usize,
}

/// Parses a hunk header line (`@@ -12,3 +14 @@ fn x`; a missing length means 1).
pub fn parse_hunk_header(line: &str) -> Option<HunkRange> {
    let rest = line.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |s: &str| -> Option<(usize, usize)> {
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_len) = range(old)?;
    let (new_start, new_len) = range(new)?;
    Some(HunkRange {
        old_start,
        old_len,
        new_start,
        new_len,
    })
}

/// The first file of a diff: everything before its first hunk, and the text of each hunk.
fn split(diff: &str) -> (String, Vec<String>) {
    let mut header = String::new();
    let mut hunks: Vec<String> = Vec::new();
    let mut seen_file = false;
    for line in diff.split_inclusive('\n') {
        // A content line always starts with ' ', '+', '-' or '\', so these two never clash.
        if line.starts_with("diff --git ") {
            if seen_file {
                break;
            }
            seen_file = true;
        }
        if line.starts_with("@@ ") {
            hunks.push(line.to_owned());
        } else if let Some(h) = hunks.last_mut() {
            h.push_str(line);
        } else {
            header.push_str(line);
        }
    }
    (header, hunks)
}

/// Hunks of the first file of `diff`.
pub fn hunk_count(diff: &str) -> usize {
    split(diff).1.len()
}

/// The patch that holds only hunk `index` (0-based) of the first file of `diff`: the file header
/// (`diff --git`, `new file mode`, `---`/`+++`...) plus that hunk, byte for byte. `None` when
/// there is no such hunk (a binary diff has none).
pub fn hunk_patch(diff: &str, index: usize) -> Option<String> {
    let (mut header, mut hunks) = split(diff);
    if index >= hunks.len() {
        return None;
    }
    let hunk = hunks.swap_remove(index);
    header.push_str(&hunk);
    // A hunk cut at EOF without a trailing newline would glue to nothing, but `git apply` wants
    // every line terminated.
    if !header.ends_with('\n') {
        header.push('\n');
    }
    Some(header)
}

impl Repo {
    /// Stages (`unstage = false`) or unstages hunk `index` of `path`'s diff: the unstaged diff
    /// (worktree against index) when staging, the staged one (index against HEAD) when
    /// unstaging. `expect` is the hunk header the user saw; if the file changed meanwhile and
    /// that index now holds another hunk, nothing is applied.
    pub fn apply_hunk(&self, path: &Path, unstage: bool, index: usize, expect: &str) -> Result<()> {
        let diff = self.diff(Some(path), unstage)?;
        let stale = || {
            Error::InvalidArgument(
                "el archivo cambió desde que se mostró el diff; vuelve a abrirlo".into(),
            )
        };
        let patch = hunk_patch(&diff, index).ok_or_else(stale)?;
        let found = patch
            .lines()
            .find(|l| l.starts_with("@@ "))
            .and_then(parse_hunk_header);
        if let Some(want) = parse_hunk_header(expect) {
            if found != Some(want) {
                return Err(stale());
            }
        }
        let mut args = vec!["apply", "--cached", "--whitespace=nowarn"];
        if unstage {
            args.push("-R");
        }
        args.push("-");
        run_git_ok_with(
            &self.root,
            &args,
            &Opts {
                stdin: Some(patch.as_bytes()),
                ..Opts::default()
            },
            LOCAL_TIMEOUT,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const TWO: &str = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,3 @@
 a
-b
+B
 c
@@ -20,2 +20,3 @@ fn x
 t
+u
 v
";

    #[test]
    fn header_numbers() {
        let r = parse_hunk_header("@@ -12,3 +14 @@ fn x").unwrap();
        assert_eq!(
            r,
            HunkRange {
                old_start: 12,
                old_len: 3,
                new_start: 14,
                new_len: 1
            }
        );
        assert!(parse_hunk_header("@@ nope").is_none());
        assert!(parse_hunk_header(" context").is_none());
    }

    #[test]
    fn picks_one_hunk_with_the_file_header() {
        assert_eq!(hunk_count(TWO), 2);
        let first = hunk_patch(TWO, 0).unwrap();
        assert!(first.starts_with("diff --git a/f.txt b/f.txt\nindex 1111111..2222222 100644\n"));
        assert!(first.contains("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"));
        assert!(!first.contains("@@ -20,2"));
        let second = hunk_patch(TWO, 1).unwrap();
        assert!(second.contains("@@ -20,2 +20,3 @@ fn x\n t\n+u\n v\n"));
        assert!(!second.contains("+B"));
        assert!(hunk_patch(TWO, 2).is_none());
    }

    #[test]
    fn only_the_first_file_counts() {
        let two_files = format!(
            "{TWO}diff --git a/g.txt b/g.txt\n--- a/g.txt\n+++ b/g.txt\n@@ -1 +1 @@\n-x\n+y\n"
        );
        assert_eq!(hunk_count(&two_files), 2);
        assert!(!hunk_patch(&two_files, 1).unwrap().contains("g.txt"));
    }

    #[test]
    fn new_file_diff() {
        let d = "diff --git a/n.txt b/n.txt\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n";
        assert_eq!(hunk_count(d), 1);
        assert_eq!(hunk_patch(d, 0).unwrap(), d);
    }

    #[test]
    fn no_newline_marker_stays_with_its_hunk() {
        let d = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n";
        let p = hunk_patch(d, 0).unwrap();
        assert_eq!(p, d);
        assert_eq!(p.matches("\\ No newline at end of file\n").count(), 2);
    }

    #[test]
    fn crlf_is_preserved_byte_for_byte() {
        let d = "diff --git a/f b/f\r\n--- a/f\r\n+++ b/f\r\n@@ -1,2 +1,2 @@\r\n a\r\n-b\r\n+c\r\n@@ -9 +9 @@\r\n-x\r\n+y\r\n";
        // Only the `\n` splits lines: the `\r` stays inside the line it ended.
        let p = hunk_patch(d, 1).unwrap();
        assert!(p.contains("-x\r\n+y\r\n"));
        assert!(!p.contains("+c"));
        assert!(p.starts_with("diff --git a/f b/f\r\n"));
        assert_eq!(hunk_patch(d, 0).unwrap().matches("\r\n").count(), 7);
    }

    #[test]
    fn unterminated_last_line_gets_a_newline() {
        let d = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b";
        assert!(hunk_patch(d, 0).unwrap().ends_with("+b\n"));
    }

    #[test]
    fn binary_diff_has_no_hunks() {
        let d = "diff --git a/i.png b/i.png\nBinary files a/i.png and b/i.png differ\n";
        assert_eq!(hunk_count(d), 0);
        assert!(hunk_patch(d, 0).is_none());
    }

    // ----- against a real repository (temporary, never this one) ---------------------------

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

    fn repo_with(content: &str) -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git(d, &["init", "-q"]);
        git(d, &["config", "core.autocrlf", "false"]);
        std::fs::write(d.join("f.txt"), content).unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "init"]);
        let repo = Repo::discover(d).unwrap().unwrap();
        (dir, repo)
    }

    fn numbered(sep: &str, change: &[usize]) -> String {
        (1..=30)
            .map(|i| {
                if change.contains(&i) {
                    format!("line {i} changed{sep}")
                } else {
                    format!("line {i}{sep}")
                }
            })
            .collect()
    }

    #[test]
    fn stage_and_unstage_one_hunk() {
        let (dir, repo) = repo_with(&numbered("\n", &[]));
        let d = dir.path();
        std::fs::write(d.join("f.txt"), numbered("\n", &[2, 28])).unwrap();
        let p = Path::new("f.txt");
        assert_eq!(hunk_count(&repo.diff(Some(p), false).unwrap()), 2);

        // A header that is not the one at that index is refused.
        assert!(repo.apply_hunk(p, false, 0, "@@ -20,3 +20,3 @@").is_err());

        repo.apply_hunk(p, false, 1, "@@ -25,6 +25,6 @@").unwrap();
        let staged = repo.diff(Some(p), true).unwrap();
        assert!(staged.contains("+line 28 changed") && !staged.contains("line 2 changed"));
        let unstaged = repo.diff(Some(p), false).unwrap();
        assert!(unstaged.contains("+line 2 changed") && !unstaged.contains("line 28 changed"));

        repo.apply_hunk(p, true, 0, "@@ -25,6 +25,6 @@").unwrap();
        assert!(repo.diff(Some(p), true).unwrap().is_empty());
        assert_eq!(hunk_count(&repo.diff(Some(p), false).unwrap()), 2);
    }

    #[test]
    fn crlf_file_keeps_its_line_endings() {
        let (dir, repo) = repo_with(&numbered("\r\n", &[]));
        let d = dir.path();
        std::fs::write(d.join("f.txt"), numbered("\r\n", &[2, 28])).unwrap();
        let p = Path::new("f.txt");
        repo.apply_hunk(p, false, 0, "").unwrap();
        let blob = git(d, &["show", ":f.txt"]);
        assert!(blob.contains("line 2 changed\r\n"));
        assert!(blob.contains("line 28\r\n") && !blob.contains("line 28 changed"));
        assert!(!blob.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn no_newline_at_eof_round_trips() {
        let (dir, repo) = repo_with("a\nb\nc");
        let d = dir.path();
        std::fs::write(d.join("f.txt"), "a\nb\nc changed").unwrap();
        let p = Path::new("f.txt");
        repo.apply_hunk(p, false, 0, "").unwrap();
        assert_eq!(git(d, &["show", ":f.txt"]), "a\nb\nc changed");
        repo.apply_hunk(p, true, 0, "").unwrap();
        assert_eq!(git(d, &["show", ":f.txt"]), "a\nb\nc");
    }

    #[test]
    fn new_file_can_be_unstaged_by_hunk() {
        let (dir, repo) = repo_with("x\n");
        let d = dir.path();
        std::fs::write(d.join("n.txt"), "one\ntwo\n").unwrap();
        git(d, &["add", "n.txt"]);
        let p = Path::new("n.txt");
        repo.apply_hunk(p, true, 0, "@@ -0,0 +1,2 @@").unwrap();
        assert!(git(d, &["status", "--porcelain"]).contains("?? n.txt"));
        // Staging it back by hunk needs a diff, which an untracked file has not: the panel uses
        // the whole-file button there.
        assert!(repo.apply_hunk(p, false, 0, "").is_err());
    }
}
