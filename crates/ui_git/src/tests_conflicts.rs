//! The conflict resolution view over a real repository: opening, the agent context, resolving a
//! block, marking the file as resolved and continuing / aborting the operation.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};

use crate::Choice;
use crate::model::{ConflictState, GitModel, GitPanelEvent};

fn git_try(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs")
        .status
        .success()
}

fn git(dir: &Path, args: &[&str]) {
    assert!(git_try(dir, args), "git {args:?} failed");
}

/// A repository in a real merge conflict on `src/f.txt`.
fn conflicted_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    git(d, &["config", "core.autocrlf", "false"]);
    git(d, &["config", "core.eol", "lf"]);
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::write(d.join("src/f.txt"), "one\nbase\nthree\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    git(d, &["switch", "-q", "-c", "feature"]);
    std::fs::write(d.join("src/f.txt"), "one\ntheirs\nthree\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "feature side"]);
    git(d, &["switch", "-q", "main"]);
    std::fs::write(d.join("src/f.txt"), "one\nours\nthree\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "main side"]);
    assert!(
        !git_try(d, &["merge", "--no-edit", "feature"]),
        "the merge must conflict"
    );
    dir
}

fn visible_model(cx: &mut TestAppContext, dir: &Path) -> Entity<GitModel> {
    let model = cx.new(|_| GitModel::new());
    let dir = dir.to_path_buf();
    model.update(cx, |m, cx| {
        m.set_root(Some(dir), cx);
        m.set_visible(true, cx);
    });
    cx.run_until_parked();
    model
}

fn events(cx: &mut TestAppContext, model: &Entity<GitModel>) -> Rc<RefCell<Vec<GitPanelEvent>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    let sub = cx.update(|cx| {
        cx.subscribe(model, move |_, ev: &GitPanelEvent, _| {
            sink.borrow_mut().push(ev.clone())
        })
    });
    std::mem::forget(sub);
    seen
}

fn open(model: &Entity<GitModel>, cx: &mut TestAppContext) -> ConflictState {
    model.update(cx, |m, cx| m.open_conflict(PathBuf::from("src/f.txt"), cx));
    cx.run_until_parked();
    model
        .read_with(cx, |m, _| m.conflict().cloned())
        .expect("conflict view")
}

#[gpui::test]
async fn the_view_reads_the_merge_and_sends_a_block_to_the_agent(cx: &mut TestAppContext) {
    let dir = conflicted_repo();
    let model = visible_model(cx, dir.path());
    let seen = events(cx, &model);
    let view = open(&model, cx);
    assert!(!view.loading);
    assert_eq!(view.path, PathBuf::from("src/f.txt"));
    assert_eq!(view.blocks.len(), 1);
    assert_eq!(view.blocks[0].ours, "ours\n");
    assert_eq!(view.blocks[0].theirs, "theirs\n");
    assert_eq!(
        view.operation.as_ref().unwrap().kind,
        crate::ConflictOperation::Merge
    );
    assert_eq!(
        view.operation_label(),
        "Merge en curso: feature → main",
        "{view:?}"
    );

    // "Resolver con agente": the block, both branch names and the context.
    model.update(cx, |m, cx| m.resolve_with_agent(0, cx));
    let markdown = seen
        .borrow()
        .iter()
        .find_map(|e| match e {
            GitPanelEvent::AskAgent { context_markdown } => Some(context_markdown.clone()),
            _ => None,
        })
        .expect("AskAgent");
    assert!(markdown.contains("Conflicto en `src/f.txt`"), "{markdown}");
    assert!(markdown.contains("Lado mío (main)"), "{markdown}");
    assert!(markdown.contains("Lado suyo (feature)"), "{markdown}");
    assert!(markdown.contains("Contexto (20 líneas"), "{markdown}");
    assert!(markdown.contains("ours"), "{markdown}");
    assert!(markdown.contains("theirs"), "{markdown}");
}

#[gpui::test]
async fn resolving_marking_and_continuing_finishes_the_merge(cx: &mut TestAppContext) {
    let dir = conflicted_repo();
    let model = visible_model(cx, dir.path());
    let _ = open(&model, cx);

    model.update(cx, |m, cx| m.resolve_block(0, Choice::Ours, cx));
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/f.txt")).unwrap(),
        "one\nours\nthree\n"
    );
    let view = model.read_with(cx, |m, _| m.conflict().cloned().unwrap());
    assert!(view.blocks.is_empty(), "{view:?}");
    assert!(!view.resolved);

    model.update(cx, |m, cx| m.mark_resolved(cx));
    cx.run_until_parked();
    let view = model.read_with(cx, |m, _| m.conflict().cloned().unwrap());
    assert!(view.resolved, "{view:?}");
    let status = model.read_with(cx, |m, _| m.data().unwrap().status.clone());
    assert!(status.conflicted.is_empty());

    // "Continuar": the merge completes and the view closes.
    model.update(cx, |m, cx| m.continue_conflict(cx));
    cx.run_until_parked();
    assert!(model.read_with(cx, |m, _| m.conflict().is_none()));
    cx.run_until_parked();
    let status = model.read_with(cx, |m, _| m.data().unwrap().status.clone());
    assert!(status.is_clean(), "{status:?}");
    assert_eq!(status.branch.as_deref(), Some("main"));
}

#[gpui::test]
async fn abort_from_the_view_restores_the_tree(cx: &mut TestAppContext) {
    let dir = conflicted_repo();
    let model = visible_model(cx, dir.path());
    let _ = open(&model, cx);
    model.update(cx, |m, cx| m.abort_conflict(cx));
    cx.run_until_parked();
    assert!(model.read_with(cx, |m, _| m.conflict().is_none()));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/f.txt")).unwrap(),
        "one\nours\nthree\n"
    );
    cx.run_until_parked();
    let status = model.read_with(cx, |m, _| m.data().unwrap().status.clone());
    assert!(status.conflicted.is_empty());
}

#[gpui::test]
async fn marking_before_resolving_is_refused(cx: &mut TestAppContext) {
    let dir = conflicted_repo();
    let model = visible_model(cx, dir.path());
    let _ = open(&model, cx);
    model.update(cx, |m, cx| m.mark_resolved(cx));
    cx.run_until_parked();
    let view = model.read_with(cx, |m, _| m.conflict().cloned().unwrap());
    assert!(!view.resolved);
    assert!(view.error.as_deref().unwrap().contains("bloques"));
    let status = model.read_with(cx, |m, _| m.data().unwrap().status.clone());
    assert_eq!(status.conflicted.len(), 1);
}
