#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::fs;
use std::path::Path;
use std::process::Command;

use git_svc::{Choice, ConflictOperation, Repo};

fn git(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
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
        .output()
        .expect("spawn git")
        .status
        .success()
}

fn commit(dir: &Path, msg: &str) {
    assert!(git(dir, &["add", "-A"]));
    assert!(git(dir, &["commit", "-q", "-m", msg]));
}

/// A repository stopped in a merge conflict on `f.txt`.
fn conflicted_repo() -> (tempfile::TempDir, Repo) {
    let td = tempfile::tempdir().unwrap();
    let d = td.path();
    assert!(git(d, &["init", "-q", "-b", "main"]));
    assert!(git(d, &["config", "core.autocrlf", "false"]));
    assert!(git(d, &["config", "core.eol", "lf"]));
    fs::write(d.join("f.txt"), "one\nbase\nthree\n").unwrap();
    commit(d, "base");
    assert!(git(d, &["switch", "-q", "-c", "feature"]));
    fs::write(d.join("f.txt"), "one\ntheirs\nthree\n").unwrap();
    commit(d, "feature side");
    assert!(git(d, &["switch", "-q", "main"]));
    fs::write(d.join("f.txt"), "one\nours\nthree\n").unwrap();
    commit(d, "main side");
    assert!(!git(d, &["merge", "--no-edit", "feature"]), "must conflict");
    let repo = Repo::discover(d).unwrap().unwrap();
    (td, repo)
}

#[test]
fn resolves_marks_and_continues_a_real_merge() {
    let (td, repo) = conflicted_repo();
    let d = td.path();
    let st = repo.status().unwrap();
    assert_eq!(st.conflicted, vec![std::path::PathBuf::from("f.txt")]);

    let operation = repo
        .conflict_operation()
        .unwrap()
        .expect("merge in progress");
    assert_eq!(operation.kind, ConflictOperation::Merge);
    assert_eq!(operation.ours.as_deref(), Some("main"));
    assert_eq!(operation.theirs.as_deref(), Some("feature"));

    let blocks = repo.conflict_blocks(Path::new("f.txt")).unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].ours, "ours\n");
    assert_eq!(blocks[0].theirs, "theirs\n");
    assert_eq!(blocks[0].ours_label, "HEAD");
    assert_eq!(blocks[0].theirs_label, "feature");

    let remaining = repo
        .resolve_conflict(Path::new("f.txt"), 0, &Choice::Ours)
        .unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(
        fs::read_to_string(d.join("f.txt")).unwrap(),
        "one\nours\nthree\n"
    );

    repo.mark_resolved(Path::new("f.txt")).unwrap();
    // Picking "ours" leaves the file exactly as HEAD, so `git add` clears the unmerged entry
    // without leaving a staged change; the merge is still in progress.
    let st = repo.status().unwrap();
    assert!(st.conflicted.is_empty());

    repo.continue_conflict().unwrap();
    assert!(repo.conflict_operation().unwrap().is_none());
    let st = repo.status().unwrap();
    assert!(st.is_clean());
    assert_eq!(st.branch.as_deref(), Some("main"));
    assert_eq!(
        fs::read_to_string(d.join("f.txt")).unwrap(),
        "one\nours\nthree\n"
    );
}

#[test]
fn abort_restores_the_work_tree() {
    let (td, repo) = conflicted_repo();
    let d = td.path();
    repo.abort_conflict().unwrap();
    assert!(repo.conflict_operation().unwrap().is_none());
    assert!(repo.status().unwrap().conflicted.is_empty());
    assert_eq!(
        fs::read_to_string(d.join("f.txt")).unwrap(),
        "one\nours\nthree\n"
    );
}
