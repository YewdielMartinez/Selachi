#![allow(clippy::unwrap_used, clippy::expect_used)]
//! History, commit detail, branches and comparisons over real temporary repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use git_svc::{CommitFileStatus, CompareMode, GitAction, LogQuery, RefKind, Repo};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "protocol.file.allow=always",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Ana Rios"]);
    git(dir, &["config", "user.email", "ana@example.com"]);
    git(dir, &["config", "core.autocrlf", "false"]);
}

fn commit(dir: &Path, name: &str, content: &str, msg: &str) -> String {
    let p = dir.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

fn repo() -> (TempDir, Repo) {
    let td = tempfile::tempdir().unwrap();
    init(td.path());
    let r = Repo::discover(td.path()).unwrap().unwrap();
    (td, r)
}

#[test]
fn log_pages_refs_and_search() {
    let (td, r) = repo();
    let d = td.path();
    assert!(
        r.log_page(&LogQuery::default()).unwrap().is_empty(),
        "unborn"
    );
    for i in 0..7 {
        commit(
            d,
            &format!("f{i}.txt"),
            &format!("{i}\n"),
            &format!("feat: item {i}"),
        );
    }
    git(d, &["tag", "v1"]);
    git(
        d,
        &[
            "-c",
            "user.name=Luis Mora",
            "-c",
            "user.email=luis@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "fix(parser): empty input",
        ],
    );
    commit(d, "src/lib.rs", "x\n", "docs: Readme");

    let first = r
        .log_page(&LogQuery {
            limit: 3,
            ..LogQuery::default()
        })
        .unwrap();
    assert_eq!(first.len(), 3);
    assert_eq!(first[0].subject, "docs: Readme");
    assert_eq!(first[0].refs[0].name, "main");
    assert!(first[0].refs[0].current && first[0].refs[0].kind == RefKind::Local);
    assert_eq!(first[0].parents.len(), 1);
    let second = r
        .log_page(&LogQuery {
            skip: 3,
            limit: 3,
            ..LogQuery::default()
        })
        .unwrap();
    assert_eq!(second.len(), 3);
    assert!(first
        .iter()
        .all(|a| second.iter().all(|b| a.hash != b.hash)));
    let all = r
        .log_page(&LogQuery {
            limit: 100,
            ..LogQuery::default()
        })
        .unwrap();
    assert_eq!(all.len(), 9);
    let v1 = all.iter().find(|e| e.subject == "feat: item 6").unwrap();
    assert!(v1
        .refs
        .iter()
        .any(|l| l.name == "v1" && l.kind == RefKind::Tag));
    assert!(all.last().unwrap().parents.is_empty(), "root commit");

    // Search: message (case-insensitive), author, path, and the combination.
    let by_msg = r.log_page(&LogQuery::parse_search("PARSER")).unwrap();
    assert_eq!(by_msg.len(), 1);
    let by_author = r.log_page(&LogQuery::parse_search("@luis")).unwrap();
    assert_eq!(by_author.len(), 1);
    assert_eq!(by_author[0].author, "Luis Mora");
    let by_path = r
        .log_page(&LogQuery::parse_search("ruta:src/lib.rs"))
        .unwrap();
    assert_eq!(by_path.len(), 1);
    assert_eq!(by_path[0].subject, "docs: Readme");
    let none = r.log_page(&LogQuery::parse_search("@luis docs")).unwrap();
    assert!(none.is_empty(), "author AND message");
    // A message with regex characters is taken literally.
    assert!(
        r.log_page(&LogQuery::parse_search("fix(parser"))
            .unwrap()
            .len()
            == 1
    );
    // A revision that looks like an option is refused.
    assert!(r
        .log_page(&LogQuery {
            rev: Some("--output=x".into()),
            ..LogQuery::default()
        })
        .is_err());
}

#[test]
fn commit_detail_message_and_files() {
    let (td, r) = repo();
    let d = td.path();
    let root = commit(d, "a.txt", "one\ntwo\nthree\n", "chore: init");
    fs::write(d.join("blob.bin"), [0u8, 1, 2, 0, 3]).unwrap();
    fs::write(d.join("gone.txt"), "bye\n").unwrap();
    fs::write(
        d.join("keep.rs"),
        "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n",
    )
    .unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "chore: more files"]);

    fs::write(d.join("a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
    fs::remove_file(d.join("gone.txt")).unwrap();
    git(d, &["mv", "keep.rs", "renamed.rs"]);
    fs::write(d.join("new.txt"), "hello\n").unwrap();
    git(d, &["add", "-A"]);
    git(
        d,
        &[
            "commit",
            "-q",
            "-m",
            "feat: big change",
            "-m",
            "Body paragraph one.\n\nSecond paragraph.",
        ],
    );
    let head = git(d, &["rev-parse", "HEAD"]).trim().to_string();

    let det = r.commit_detail(&head).unwrap();
    assert_eq!(det.entry.subject, "feat: big change");
    assert_eq!(det.body, "Body paragraph one.\n\nSecond paragraph.");
    assert_eq!(det.entry.author, "Ana Rios");
    assert_eq!(det.committer, "Ana Rios");
    assert!(det.author_date.len() >= 19, "{}", det.author_date);
    let by: std::collections::HashMap<_, _> = det
        .files
        .iter()
        .map(|f| (f.path.to_string_lossy().to_string(), f))
        .collect();
    assert_eq!(by["a.txt"].status, CommitFileStatus::Modified);
    assert_eq!((by["a.txt"].added, by["a.txt"].removed), (2, 1));
    assert_eq!(by["gone.txt"].status, CommitFileStatus::Deleted);
    assert_eq!(by["gone.txt"].removed, 1);
    assert_eq!(by["new.txt"].status, CommitFileStatus::Added);
    assert_eq!(by["renamed.rs"].status, CommitFileStatus::Renamed);
    assert_eq!(
        by["renamed.rs"].old_path.as_deref(),
        Some(Path::new("keep.rs"))
    );
    assert_eq!(det.totals(), (3, 2));

    // A binary file reports no counts.
    let bin = r.commit_detail(&det.entry.parents[0]).unwrap();
    let b = bin
        .files
        .iter()
        .find(|f| f.path == Path::new("blob.bin"))
        .unwrap();
    assert!(b.binary);

    // The root commit lists its files as added (empty tree on the old side).
    let first = r.commit_detail(&root).unwrap();
    assert_eq!(first.files.len(), 1);
    assert_eq!(first.files[0].status, CommitFileStatus::Added);
    assert_eq!(first.files[0].added, 3);
    assert!(r.commit_detail("nope-not-a-rev").is_err());

    // Per-file diffs of that commit, including the rename.
    let a = r.commit_diff(&head, by["a.txt"]).unwrap();
    assert!(
        a.contains("-two") && a.contains("+TWO") && a.contains("+four"),
        "{a}"
    );
    assert!(!a.contains("hello"), "only the requested file");
    let ren = r.commit_diff(&head, by["renamed.rs"]).unwrap();
    assert!(ren.contains("rename from keep.rs"), "{ren}");
    let root_diff = r.commit_diff(&root, &first.files[0]).unwrap();
    assert!(root_diff.contains("+one"), "{root_diff}");
}

#[test]
fn merge_commit_is_listed_against_its_first_parent() {
    let (td, r) = repo();
    let d = td.path();
    commit(d, "base.txt", "b\n", "base");
    git(d, &["switch", "-q", "-c", "side"]);
    commit(d, "side.txt", "s\n", "side work");
    git(d, &["switch", "-q", "main"]);
    commit(d, "main.txt", "m\n", "main work");
    git(d, &["merge", "-q", "--no-ff", "side", "-m", "Merge side"]);
    let det = r.commit_detail("HEAD").unwrap();
    assert!(det.entry.is_merge());
    let names: Vec<_> = det
        .files
        .iter()
        .map(|f| f.path.to_string_lossy().to_string())
        .collect();
    assert_eq!(names, ["side.txt"], "what the merge brought into main");
}

#[test]
fn file_at_and_materialize() {
    let (td, r) = repo();
    let d = td.path();
    let v1 = commit(d, "src/lib.rs", "v1\n", "one");
    commit(d, "src/lib.rs", "v2\n", "two");
    assert_eq!(r.file_at(&v1, Path::new("src/lib.rs")).unwrap(), b"v1\n");
    assert_eq!(
        r.file_at("HEAD", Path::new("src\\lib.rs")).unwrap(),
        b"v2\n"
    );
    assert!(r.file_at(&v1, Path::new("missing.rs")).is_err());

    let base = td
        .path()
        .join("..")
        .join(format!("selachi-rev-test-{}", std::process::id()));
    let p: PathBuf = r
        .materialize_at(&v1, Path::new("src/lib.rs"), &base)
        .unwrap();
    assert!(p.ends_with("src/lib.rs"));
    assert_eq!(fs::read_to_string(&p).unwrap(), "v1\n");
    // Reused: a second call returns the same path.
    assert_eq!(
        r.materialize_at(&v1, Path::new("src/lib.rs"), &base)
            .unwrap(),
        p
    );
    // The copy lives under the given folder.
    let q = r
        .materialize_at(&v1, Path::new("src/lib.rs"), &base)
        .unwrap();
    assert!(q.starts_with(&base));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn branches_with_ahead_behind_and_remotes() {
    let td = tempfile::tempdir().unwrap();
    let origin = td.path().join("origin.git");
    let main = td.path().join("main");
    let other = td.path().join("other");
    fs::create_dir_all(&main).unwrap();
    git(
        td.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    init(&main);
    commit(&main, "a.txt", "a\n", "one");
    git(
        &main,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&main, &["push", "-q", "-u", "origin", "main"]);
    // The remote gets one more commit (behind 1), we get two (ahead 2).
    git(
        td.path(),
        &["clone", "-q", origin.to_str().unwrap(), "other"],
    );
    git(&other, &["config", "user.name", "O"]);
    git(&other, &["config", "user.email", "o@example.com"]);
    commit(&other, "o.txt", "o\n", "remote commit");
    git(&other, &["push", "-q", "origin", "main"]);
    commit(&main, "b.txt", "b\n", "two");
    commit(&main, "c.txt", "c\n", "three");
    git(&main, &["fetch", "-q"]);
    git(&main, &["switch", "-q", "-c", "feature/x"]);
    commit(&main, "x.txt", "x\n", "feature work");
    git(&main, &["switch", "-q", "main"]);

    let r = Repo::discover(&main).unwrap().unwrap();
    let list = r.branches().unwrap();
    let find = |n: &str| list.iter().find(|b| b.name == n).unwrap();
    let m = find("main");
    assert!(m.current && !m.remote);
    assert_eq!((m.ahead, m.behind), (2, 1));
    assert_eq!(m.upstream.as_deref(), Some("origin/main"));
    assert_eq!(m.subject, "three");
    let f = find("feature/x");
    assert!(!f.current && f.upstream.is_none());
    let rm = find("origin/main");
    assert!(rm.remote && !rm.current);
    assert_eq!(rm.switch_name(), "main");
    assert!(
        !list.iter().any(|b| b.name.ends_with("/HEAD")),
        "origin/HEAD is a pointer, not a branch"
    );
    assert!(list[0].current, "the current branch comes first");
    assert!(
        list.iter().position(|b| !b.remote).unwrap() < list.iter().position(|b| b.remote).unwrap()
    );
}

#[test]
fn compare_branches_both_modes_and_working_tree() {
    let (td, r) = repo();
    let d = td.path();
    commit(d, "base.txt", "base\n", "base");
    git(d, &["switch", "-q", "-c", "feature"]);
    commit(d, "feat.txt", "f1\nf2\n", "feat 1");
    commit(d, "base.txt", "base\nmore\n", "feat 2");
    git(d, &["switch", "-q", "main"]);
    commit(d, "main_only.txt", "m\n", "main moves on");

    // Pull-request view: what `feature` changed since it left main.
    let c = r
        .compare("main", Some("feature"), CompareMode::MergeBase)
        .unwrap();
    assert_eq!((c.ahead, c.behind), (2, 1));
    let names: Vec<_> = c
        .files
        .iter()
        .map(|f| f.path.to_string_lossy().to_string())
        .collect();
    assert_eq!(names, ["base.txt", "feat.txt"]);
    assert_eq!(c.totals(), (3, 0));
    assert_eq!(c.commits_b.len(), 2);
    assert_eq!(c.commits_a.len(), 1, "only main's new commit");
    assert_eq!(c.files_total, 2);
    assert!(c.merge_base.is_some());
    let diff = r
        .compare_diff("main", Some("feature"), CompareMode::MergeBase, &c.files[0])
        .unwrap();
    assert!(diff.contains("+more"), "{diff}");

    // Direct view: main_only.txt shows up as removed on the way to feature.
    let direct = r
        .compare("main", Some("feature"), CompareMode::Direct)
        .unwrap();
    let dn: Vec<_> = direct
        .files
        .iter()
        .map(|f| f.path.to_string_lossy().to_string())
        .collect();
    assert_eq!(dn, ["base.txt", "feat.txt", "main_only.txt"]);
    assert_eq!(
        direct
            .files
            .iter()
            .find(|f| f.path == Path::new("main_only.txt"))
            .unwrap()
            .status,
        CommitFileStatus::Deleted
    );

    // Against the working tree: tracked edits (staged or not) and untracked files.
    fs::write(d.join("main_only.txt"), "m\nedited\n").unwrap();
    fs::write(d.join("fresh.txt"), "a\nb\nc\n").unwrap();
    fs::write(d.join("blob.bin"), [0u8, 1, 0]).unwrap();
    let wt = r.compare("feature", None, CompareMode::MergeBase).unwrap();
    let by: std::collections::HashMap<_, _> = wt
        .files
        .iter()
        .map(|f| (f.path.to_string_lossy().to_string(), f))
        .collect();
    assert_eq!(by["fresh.txt"].status, CommitFileStatus::Untracked);
    assert_eq!(by["fresh.txt"].added, 3);
    assert!(by["blob.bin"].binary);
    assert_eq!(
        by["main_only.txt"].status,
        CommitFileStatus::Added,
        "feature has no such file"
    );
    assert!(wt
        .files
        .iter()
        .any(|f| f.path == Path::new("feat.txt") && f.status == CommitFileStatus::Deleted));
    let wd = r
        .compare_diff("feature", None, CompareMode::MergeBase, by["main_only.txt"])
        .unwrap();
    assert!(wd.contains("+edited"), "{wd}");

    assert!(r.compare("--bad", None, CompareMode::Direct).is_err());
    assert!(r
        .compare("nope", Some("main"), CompareMode::Direct)
        .is_err());
}

#[test]
fn create_branch_action() {
    let (td, r) = repo();
    let d = td.path();
    let first = commit(d, "a.txt", "a\n", "one");
    commit(d, "a.txt", "b\n", "two");

    let a = GitAction::CreateBranch {
        name: "topic/new".into(),
        start: Some(first.clone()),
    };
    assert_eq!(
        a.argv(),
        ["git", "switch", "-c", "topic/new", first.as_str()]
    );
    assert!(a.is_sensitive());
    // Clean tree: no confirmation needed; a dirty one asks when starting elsewhere than HEAD.
    assert!(!r.preflight(&a).unwrap().requires_confirmation);
    fs::write(d.join("a.txt"), "dirty\n").unwrap();
    assert!(r.preflight(&a).unwrap().requires_confirmation);
    fs::write(d.join("a.txt"), "b\n").unwrap();

    let out = r.run(&a).unwrap();
    assert!(out.success(), "{out:?}");
    assert_eq!(r.status().unwrap().branch.as_deref(), Some("topic/new"));
    assert_eq!(r.resolve("HEAD").unwrap(), first);

    for bad in ["", "-x", "a b", "a..b", "x.lock", "a~1", "/x"] {
        assert!(
            GitAction::CreateBranch {
                name: bad.into(),
                start: None
            }
            .validate()
            .is_err(),
            "{bad:?}"
        );
    }
    assert!(r.is_valid_branch_name("ok/name"));
    assert!(!r.is_valid_branch_name("bad name"));
    // Already exists: git's own error comes back in the output, not as a panic.
    let again = r
        .run(&GitAction::CreateBranch {
            name: "main".into(),
            start: None,
        })
        .unwrap();
    assert!(!again.success());
}
