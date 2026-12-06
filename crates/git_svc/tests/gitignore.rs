//! `.gitignore` helpers against real temporary repositories under `C:/tmp/ex-git-K`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use git_svc::gitignore::{self, GitignoreMode};

fn git(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("spawn git");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn ok_git(dir: &Path, args: &[&str]) -> String {
    let (ok, out, err) = git(dir, args);
    assert!(ok, "git {args:?} failed: {err}");
    out
}

/// A throwaway repository under `C:/tmp/ex-git-K` (unique per test and process).
struct TempRepo {
    dir: PathBuf,
}

impl TempRepo {
    fn new(name: &str) -> Self {
        let base = Path::new("C:/tmp/ex-git-K");
        fs::create_dir_all(base).unwrap();
        let dir = base.join(format!("{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        ok_git(&dir, &["init", "-q", "-b", "main"]);
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn commit(repo: &TempRepo, rel: &str, text: &str) {
    let path = repo.path().join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
    ok_git(repo.path(), &["add", rel]);
    ok_git(repo.path(), &["commit", "-q", "-m", "fixture"]);
}

#[test]
fn adds_a_file_pattern_creates_the_file_and_does_not_duplicate() {
    let repo = TempRepo::new("file");
    let file = repo.path().join("src/main.rs");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "fn main() {}\n").unwrap();

    assert!(gitignore::add(repo.path(), &file, GitignoreMode::File).unwrap());
    assert_eq!(
        fs::read_to_string(repo.path().join(".gitignore")).unwrap(),
        "/src/main.rs\n"
    );
    assert!(
        !gitignore::add(repo.path(), &file, GitignoreMode::File).unwrap(),
        "the same line is not written twice"
    );
    assert_eq!(
        fs::read_to_string(repo.path().join(".gitignore")).unwrap(),
        "/src/main.rs\n"
    );

    // A relative path works too.
    assert!(!gitignore::add(repo.path(), Path::new("src/main.rs"), GitignoreMode::File).unwrap());
}

#[test]
fn folder_and_extension_patterns_preserve_crlf_and_add_the_missing_newline() {
    let repo = TempRepo::new("eol");
    fs::write(repo.path().join(".gitignore"), "target/\r\n/otra").unwrap();
    let folder = repo.path().join("build");
    fs::create_dir_all(&folder).unwrap();
    let log = repo.path().join("a.log");
    fs::write(&log, "x").unwrap();

    assert!(gitignore::add(repo.path(), &folder, GitignoreMode::Folder).unwrap());
    assert!(gitignore::add(repo.path(), &log, GitignoreMode::Extension).unwrap());
    assert_eq!(
        fs::read_to_string(repo.path().join(".gitignore")).unwrap(),
        "target/\r\n/otra\r\n/build/\r\n*.log\r\n"
    );
}

#[test]
fn lf_files_keep_lf_and_gain_a_final_newline_when_missing() {
    let repo = TempRepo::new("lf");
    fs::write(repo.path().join(".gitignore"), "target/\n/otra").unwrap();
    let file = repo.path().join("x.log");
    fs::write(&file, "x").unwrap();
    assert!(gitignore::add(repo.path(), &file, GitignoreMode::Extension).unwrap());
    assert_eq!(
        fs::read_to_string(repo.path().join(".gitignore")).unwrap(),
        "target/\n/otra\n*.log\n"
    );
}

#[test]
fn a_path_without_extension_or_outside_the_repo_is_rejected() {
    let repo = TempRepo::new("invalid");
    let file = repo.path().join("Makefile");
    fs::write(&file, "all:\n").unwrap();
    assert!(gitignore::add(repo.path(), &file, GitignoreMode::Extension).is_err());

    let outside = Path::new("C:/tmp/ex-git-K/definitely-outside.txt");
    assert!(gitignore::add(repo.path(), outside, GitignoreMode::File).is_err());
}

#[test]
fn check_ignore_and_untrack_keep_the_file_on_disk() {
    let repo = TempRepo::new("untrack");
    commit(&repo, "tracked.txt", "contenido\n");
    let tracked = repo.path().join("tracked.txt");
    assert!(gitignore::is_tracked(repo.path(), &tracked).unwrap());
    assert!(!gitignore::is_ignored(repo.path(), &tracked).unwrap());

    // Ignore an untracked file: `git check-ignore` reports it.
    let ignored = repo.path().join("debug.log");
    fs::write(&ignored, "log\n").unwrap();
    gitignore::add(repo.path(), &ignored, GitignoreMode::File).unwrap();
    assert!(gitignore::is_ignored(repo.path(), &ignored).unwrap());

    // Stop tracking the committed file: it stays on disk and leaves the index.
    gitignore::untrack(repo.path(), &tracked).unwrap();
    assert!(tracked.exists(), "untrack never deletes the file");
    assert!(!gitignore::is_tracked(repo.path(), &tracked).unwrap());
    let status = ok_git(repo.path(), &["status", "--porcelain"]);
    assert!(
        status.lines().any(|l| l.contains("tracked.txt")),
        "it now shows as untracked: {status}"
    );
}
