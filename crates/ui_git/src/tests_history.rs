//! The history browser and the branch explorer over real temporary repositories: lazy and paged
//! reads without polling, search, the detail of a commit and its inline diff, "abrir en esta
//! versión", branch switching through the confirmation gate, creating a branch from a commit and
//! comparisons, plus painting every state.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use git_svc::{CommitFileStatus, CompareMode};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::Theme;

use crate::data::testing::{git, temp_repo};
use crate::data::{DiffTarget, revision_to_open};
use crate::gate::Gate;
use crate::model::{
    CommitState, CompareState, DiffState, Fetch, GitModel, GitPanelEvent, HistoryEvent, PAGE,
};
use crate::view::{GitPanel, Tab};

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

type Seen<T> = Rc<RefCell<Vec<T>>>;

fn panel_events(
    cx: &mut TestAppContext,
    model: &Entity<GitModel>,
) -> (Seen<GitPanelEvent>, Seen<HistoryEvent>) {
    let a = Rc::new(RefCell::new(Vec::new()));
    let b = Rc::new(RefCell::new(Vec::new()));
    let (sa, sb) = (a.clone(), b.clone());
    let subs = cx.update(|cx| {
        (
            cx.subscribe(model, move |_, ev: &GitPanelEvent, _| {
                sa.borrow_mut().push(ev.clone())
            }),
            cx.subscribe(model, move |_, ev: &HistoryEvent, _| {
                sb.borrow_mut().push(ev.clone())
            }),
        )
    });
    std::mem::forget(subs);
    (a, b)
}

fn commit_empty(dir: &Path, msg: &str) {
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
}

/// `n` more commits after the one `temp_repo` made (`item 0`...).
fn many_commits(dir: &Path, n: usize) {
    for i in 0..n {
        commit_empty(dir, &format!("item {i}"));
    }
}

fn head(dir: &Path) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[gpui::test]
async fn history_is_lazy_paged_and_never_polls(cx: &mut TestAppContext) {
    let dir = temp_repo();
    many_commits(dir.path(), 120);
    let model = visible_model(cx, dir.path());
    // The panel is visible but nobody asked for the history: no `git log` ran.
    assert_eq!(model.read_with(cx, |m, _| m.log_reads()), 0);
    assert_eq!(
        model.read_with(cx, |m, _| m.history().fetch.clone()),
        Fetch::NotLoaded
    );

    model.update(cx, |m, cx| m.ensure_history(cx));
    model.update(cx, |m, cx| m.ensure_history(cx)); // idempotent
    cx.run_until_parked();
    model.read_with(cx, |m, _| {
        let h = m.history();
        assert_eq!(h.fetch, Fetch::Ready);
        assert_eq!(h.entries.len(), PAGE, "one page");
        assert!(h.has_more);
        assert_eq!(h.graph.len(), PAGE, "a graph row per commit");
        assert_eq!(h.entries[0].subject, "item 119");
        assert_eq!(m.log_reads(), 1);
    });

    // Pages of PAGE commits, one at a time, until the end of the 121 commits.
    for _ in 0..3 {
        model.update(cx, |m, cx| m.history_more(cx));
        model.update(cx, |m, cx| m.history_more(cx)); // one in flight at a time
        cx.run_until_parked();
    }
    model.read_with(cx, |m, _| {
        let h = m.history();
        assert_eq!(h.entries.len(), 121, "120 items + the first commit");
        assert!(!h.has_more);
        assert_eq!(h.graph.len(), 121);
        assert_eq!(m.log_reads(), 3);
    });
    // The end was reached: scrolling again reads nothing.
    model.update(cx, |m, cx| m.history_more(cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.log_reads()), 3);

    // Idle: file changes inside the work tree do not touch the log.
    std::fs::write(dir.path().join("a.txt"), "edited\n").unwrap();
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.log_reads()), 3);
}

#[gpui::test]
async fn search_by_message_author_and_path(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    std::fs::write(d.join("src/lib.rs"), "fn changed() {}\n").unwrap();
    git(d, &["commit", "-q", "-am", "fix(parser): lib"]);
    git(
        d,
        &[
            "-c",
            "user.name=Luis Mora",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "docs: readme",
        ],
    );
    let model = visible_model(cx, d);
    model.update(cx, |m, cx| m.ensure_history(cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.history().entries.len()), 3);

    let subjects = |cx: &mut TestAppContext| -> Vec<String> {
        model.read_with(cx, |m, _| {
            m.history()
                .entries
                .iter()
                .map(|e| e.subject.clone())
                .collect()
        })
    };
    model.update(cx, |m, cx| m.set_history_query("PARSER", cx));
    cx.run_until_parked();
    assert_eq!(subjects(cx), ["fix(parser): lib"]);
    assert!(
        model.read_with(cx, |m, _| m.history().graph.is_empty()),
        "no graph for filtered rows"
    );
    model.update(cx, |m, cx| m.set_history_query("@luis", cx));
    cx.run_until_parked();
    assert_eq!(subjects(cx), ["docs: readme"]);
    model.update(cx, |m, cx| m.set_history_query("ruta:src/lib.rs", cx));
    cx.run_until_parked();
    assert_eq!(
        subjects(cx),
        ["fix(parser): lib", "init"],
        "both touched the file"
    );
    // Same text again is a no-op (no new read).
    let reads = model.read_with(cx, |m, _| m.log_reads());
    model.update(cx, |m, cx| m.set_history_query(" ruta:src/lib.rs ", cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.log_reads()), reads);
    // Clearing restores the plain history with its graph.
    model.update(cx, |m, cx| m.set_history_query("", cx));
    cx.run_until_parked();
    model.read_with(cx, |m, _| {
        assert_eq!(m.history().entries.len(), 3);
        assert_eq!(m.history().graph.len(), 3);
    });
}

#[gpui::test]
async fn a_new_commit_refreshes_a_loaded_history_and_hidden_panels_stay_quiet(
    cx: &mut TestAppContext,
) {
    let dir = temp_repo();
    let model = visible_model(cx, dir.path());
    model.update(cx, |m, cx| m.ensure_history(cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.history().entries.len()), 1);

    commit_empty(dir.path(), "outside commit");
    model.update(cx, |m, cx| m.refresh(true, cx));
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |m, _| m.history().entries.len()),
        2,
        "HEAD moved: the loaded history is read again"
    );

    // Hidden: nothing runs, and what was loaded stays for when it comes back.
    model.update(cx, |m, cx| m.set_visible(false, cx));
    let reads = model.read_with(cx, |m, _| m.log_reads());
    commit_empty(dir.path(), "while hidden");
    model.update(cx, |m, cx| {
        m.refresh(true, cx);
        m.ensure_history(cx);
        m.history_more(cx);
    });
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.log_reads()), reads);
    assert_eq!(model.read_with(cx, |m, _| m.history().entries.len()), 2);
    model.update(cx, |m, cx| m.set_visible(true, cx));
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |m, _| m.history().entries.len()),
        3,
        "showing it again takes one fresh read"
    );
}

#[gpui::test]
async fn commit_detail_diff_open_in_version_and_events(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    std::fs::write(d.join("a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
    std::fs::write(d.join("new.rs"), "fn x() {}\n").unwrap();
    git(d, &["add", "-A"]);
    git(
        d,
        &["commit", "-q", "-m", "feat: change", "-m", "Body text."],
    );
    let hash = head(d);
    let first = {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD~1"])
            .current_dir(d)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let model = visible_model(cx, d);
    let (panel_ev, hist_ev) = panel_events(cx, &model);
    model.update(cx, |m, cx| m.ensure_history(cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| m.select_commit(&hash, cx));
    assert!(matches!(
        model.read_with(cx, |m, _| m.history().selected.clone().unwrap().state),
        CommitState::Loading
    ));
    cx.run_until_parked();
    let detail = model.read_with(cx, |m, _| {
        match m.history().selected.clone().unwrap().state {
            CommitState::Ready(d) => d,
            other => panic!("{other:?}"),
        }
    });
    assert_eq!(detail.entry.subject, "feat: change");
    assert_eq!(detail.body, "Body text.");
    assert_eq!(detail.files.len(), 2);
    assert_eq!(detail.totals(), (3, 1));

    // Click a file: the inline diff of that file in that commit, highlighted from that version.
    let a = detail
        .files
        .iter()
        .find(|f| f.path == Path::new("a.txt"))
        .unwrap();
    let target = DiffTarget::commit(&hash, a);
    model.update(cx, |m, cx| m.toggle_diff(target.clone(), cx));
    cx.run_until_parked();
    let preview = model.read_with(cx, |m, _| match &m.diff().unwrap().state {
        DiffState::Ready(p) => p.clone(),
        other => panic!("{other:?}"),
    });
    assert_eq!((preview.added, preview.removed), (2, 1), "{preview:?}");

    // "Abrir archivo en esta versión": a copy of the old file reaches the host as OpenFile.
    model.update(cx, |m, cx| m.open_file(Path::new("a.txt"), None, cx));
    cx.run_until_parked();
    let opened: Vec<PathBuf> = panel_ev
        .borrow()
        .iter()
        .filter_map(|e| match e {
            GitPanelEvent::OpenFile { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(opened.len(), 1, "{:?}", panel_ev.borrow());
    assert!(opened[0].ends_with("a.txt"));
    assert!(
        opened[0].starts_with(crate::data::rev_dir()),
        "a copy, never the work tree file: {:?}",
        opened[0]
    );
    assert_eq!(
        std::fs::read_to_string(&opened[0]).unwrap(),
        "one\nTWO\nthree\nfour\n",
        "the file as it is in that commit"
    );

    // An added file's "old" side does not exist; a deleted file opens from the parent.
    let del = DiffTarget::Commit {
        hash: hash.clone(),
        path: "gone.txt".into(),
        old_path: None,
        status: CommitFileStatus::Deleted,
    };
    assert_eq!(revision_to_open(&del), Some(format!("{hash}^")));

    // "Ampliar" asks the host for a review tab.
    model.update(cx, |m, cx| m.open_diff(Path::new("a.txt"), cx));
    model.update(cx, |m, cx| m.open_commit_review(&first, cx));
    let evs = hist_ev.borrow().clone();
    assert!(matches!(
        &evs[0],
        HistoryEvent::OpenCommitDiff { hash: h, path: Some(p), .. } if *h == hash && p == Path::new("a.txt")
    ));
    assert!(matches!(
        &evs[1],
        HistoryEvent::OpenCommitDiff { hash: h, path: None, .. } if *h == first
    ));

    // The agent gets the commit as context.
    model.update(cx, |m, cx| m.ask_agent(cx));
    assert!(panel_ev.borrow().iter().any(|e| matches!(
        e,
        GitPanelEvent::AskAgent { context_markdown } if context_markdown.contains("commit")
    )));

    // Closing the commit drops its diff.
    model.update(cx, |m, cx| m.close_commit(cx));
    model.read_with(cx, |m, _| {
        assert!(m.history().selected.is_none());
        assert!(m.diff().is_none());
    });
    // A failure shows as such.
    model.update(cx, |m, cx| m.select_commit("deadbeefdeadbeef", cx));
    cx.run_until_parked();
    assert!(matches!(
        model.read_with(cx, |m, _| m.history().selected.clone().unwrap().state),
        CommitState::Failed(_)
    ));
}

fn current_branch(model: &Entity<GitModel>, cx: &mut TestAppContext) -> Option<String> {
    model.read_with(cx, |m, _| m.data().and_then(|d| d.status.branch.clone()))
}

#[gpui::test]
async fn switching_branches_goes_through_the_confirmation_and_the_setting(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    git(d, &["switch", "-q", "-c", "feature/x"]);
    commit_empty(d, "feature work");
    git(d, &["switch", "-q", "main"]);
    let model = visible_model(cx, d);
    model.update(cx, |m, cx| m.ensure_branches(cx));
    cx.run_until_parked();
    let list = model.read_with(cx, |m, _| m.branches().list.clone());
    assert_eq!(
        model.read_with(cx, |m, _| m.branches().fetch.clone()),
        Fetch::Ready
    );
    assert!(list[0].current && list[0].name == "main");
    let feature = list.iter().find(|b| b.name == "feature/x").unwrap().clone();

    // Switching the current branch does nothing.
    model.update(cx, |m, cx| m.switch_to_branch(&list[0], cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.gate().clone()), Gate::Idle);

    // Default: a card first, nothing switched until "Confirmar".
    model.update(cx, |m, cx| m.switch_to_branch(&feature, cx));
    cx.run_until_parked();
    assert!(matches!(
        model.read_with(cx, |m, _| m.gate().clone()),
        Gate::Confirm { .. }
    ));
    assert_eq!(current_branch(&model, cx).as_deref(), Some("main"));
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(current_branch(&model, cx).as_deref(), Some("feature/x"));
    // The branch list followed (current marker moved) without anyone asking.
    let now = model.read_with(cx, |m, _| m.branches().list.clone());
    assert!(now[0].current && now[0].name == "feature/x", "{now:?}");

    // `[git] confirm_sensitive = false`: a plain switch runs without the card.
    model.update(cx, |m, cx| {
        m.set_confirm_sensitive(false);
        m.dismiss(cx);
    });
    let main = now.iter().find(|b| b.name == "main").unwrap().clone();
    model.update(cx, |m, cx| m.switch_to_branch(&main, cx));
    cx.run_until_parked();
    assert_eq!(current_branch(&model, cx).as_deref(), Some("main"));
}

#[gpui::test]
async fn a_remote_branch_is_switched_to_by_its_local_name(cx: &mut TestAppContext) {
    let td = tempfile::tempdir().unwrap();
    let origin = td.path().join("origin.git");
    let work = td.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(
        td.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    git(&work, &["init", "-q", "-b", "main"]);
    std::fs::write(work.join("a"), "a").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "init"]);
    git(
        &work,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["switch", "-q", "-c", "topic"]);
    commit_empty(&work, "topic work");
    git(&work, &["push", "-q", "origin", "topic"]);
    git(&work, &["switch", "-q", "main"]);
    git(&work, &["branch", "-q", "-D", "topic"]);
    git(&work, &["fetch", "-q"]);

    let model = visible_model(cx, &work);
    model.update(cx, |m, cx| {
        m.set_confirm_sensitive(false);
        m.ensure_branches(cx);
    });
    cx.run_until_parked();
    let remote = model
        .read_with(cx, |m, _| m.branches().list.clone())
        .iter()
        .find(|b| b.name == "origin/topic")
        .unwrap()
        .clone();
    assert!(remote.remote);
    model.update(cx, |m, cx| m.switch_to_branch(&remote, cx));
    cx.run_until_parked();
    assert_eq!(current_branch(&model, cx).as_deref(), Some("topic"));
}

#[gpui::test]
async fn create_a_branch_from_a_commit(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    let first = head(d);
    commit_empty(d, "second");
    let model = visible_model(cx, d);
    // Invalid names never reach git.
    model.update(cx, |m, cx| m.create_branch("bad name", Some(&first), cx));
    cx.run_until_parked();
    assert!(model.read_with(cx, |m, _| m.quiet_error().is_some()));
    assert_eq!(current_branch(&model, cx).as_deref(), Some("main"));

    model.update(cx, |m, cx| {
        m.dismiss(cx);
        m.create_branch("hotfix/old", Some(&first), cx);
    });
    cx.run_until_parked();
    // Clean tree: the card is shown (default setting) and then confirmed.
    assert!(matches!(
        model.read_with(cx, |m, _| m.gate().clone()),
        Gate::Confirm { .. }
    ));
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert_eq!(current_branch(&model, cx).as_deref(), Some("hotfix/old"));
    assert_eq!(head(d), first);
}

#[gpui::test]
async fn compare_branches_and_the_working_tree(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    git(d, &["switch", "-q", "-c", "feature"]);
    std::fs::write(d.join("feat.txt"), "f1\nf2\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "feat"]);
    git(d, &["switch", "-q", "main"]);
    std::fs::write(d.join("a.txt"), "edited in the work tree\n").unwrap();
    let model = visible_model(cx, d);
    let (panel_ev, hist_ev) = panel_events(cx, &model);

    model.update(cx, |m, cx| {
        m.compare("main", Some("feature"), CompareMode::MergeBase, cx)
    });
    assert!(matches!(
        model.read_with(cx, |m, _| m.branches().compare.clone().unwrap().state),
        CompareState::Loading
    ));
    cx.run_until_parked();
    let cmp = model.read_with(cx, |m, _| {
        match m.branches().compare.clone().unwrap().state {
            CompareState::Ready(c) => c,
            other => panic!("{other:?}"),
        }
    });
    assert_eq!((cmp.ahead, cmp.behind), (1, 0));
    assert_eq!(cmp.files.len(), 1);
    assert_eq!(cmp.commits_b.len(), 1);

    // A file's diff inline, and the review tab for the whole comparison.
    let t = DiffTarget::compare(
        "main",
        Some("feature"),
        CompareMode::MergeBase,
        &cmp.files[0],
    );
    model.update(cx, |m, cx| m.toggle_diff(t, cx));
    cx.run_until_parked();
    let p = model.read_with(cx, |m, _| match &m.diff().unwrap().state {
        DiffState::Ready(p) => p.clone(),
        other => panic!("{other:?}"),
    });
    assert_eq!((p.added, p.removed), (2, 0));
    model.update(cx, |m, cx| m.open_compare_review(cx));
    assert!(matches!(
        &hist_ev.borrow()[0],
        HistoryEvent::OpenCompareDiff { base, target: Some(t), mode: CompareMode::MergeBase, path: None, .. }
            if base == "main" && t == "feature"
    ));

    // Mode and swap re-run the comparison.
    model.update(cx, |m, cx| m.set_compare_mode(CompareMode::Direct, cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| m.swap_compare(cx));
    cx.run_until_parked();
    model.read_with(cx, |m, _| {
        let c = m.branches().compare.clone().unwrap();
        assert_eq!(
            (c.base.as_str(), c.target.as_deref()),
            ("feature", Some("main"))
        );
        assert_eq!(c.mode, CompareMode::Direct);
        assert!(m.diff().is_none(), "the old comparison's diff is gone");
    });

    // The branch against the working tree: tracked edits and untracked files.
    std::fs::write(d.join("fresh.txt"), "x\n").unwrap();
    model.update(cx, |m, cx| {
        m.compare("feature", None, CompareMode::MergeBase, cx)
    });
    cx.run_until_parked();
    let wt = model.read_with(cx, |m, _| {
        match m.branches().compare.clone().unwrap().state {
            CompareState::Ready(c) => c,
            other => panic!("{other:?}"),
        }
    });
    assert!(
        wt.files
            .iter()
            .any(|f| f.status == CommitFileStatus::Untracked)
    );
    let a = wt
        .files
        .iter()
        .find(|f| f.path == Path::new("a.txt"))
        .unwrap();
    let t = DiffTarget::compare("feature", None, CompareMode::MergeBase, a);
    model.update(cx, |m, cx| m.toggle_diff(t, cx));
    cx.run_until_parked();
    // "Abrir" on a work-tree comparison opens the file itself.
    model.update(cx, |m, cx| m.open_file(Path::new("a.txt"), None, cx));
    cx.run_until_parked();
    assert!(panel_ev.borrow().iter().any(|e| matches!(
        e,
        GitPanelEvent::OpenFile { path, .. } if path == &d.join("a.txt") || path.ends_with("a.txt")
    )));

    model.update(cx, |m, cx| m.close_compare(cx));
    assert!(model.read_with(cx, |m, _| m.branches().compare.is_none()));
    // A bad revision is an error state, not a panic.
    model.update(cx, |m, cx| m.compare("nope", None, CompareMode::Direct, cx));
    cx.run_until_parked();
    assert!(matches!(
        model.read_with(cx, |m, _| m.branches().compare.clone().unwrap().state),
        CompareState::Failed(_)
    ));
}

// ---- painting ---------------------------------------------------------------------------------

fn ctx(class: WidthClass, root: &Path) -> PanelCtx {
    PanelCtx {
        zone: PanelZone::Right,
        width_class: class,
        cwd: Some(root.to_path_buf()),
        project_root: Some(root.to_path_buf()),
        theme: Theme::dark(),
    }
}

#[gpui::test]
async fn every_explorer_state_paints_in_compact_and_regular(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    git(d, &["switch", "-q", "-c", "side"]);
    std::fs::write(d.join("side.txt"), "s\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "side"]);
    git(d, &["switch", "-q", "main"]);
    std::fs::write(d.join("m.txt"), "m\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "main work"]);
    git(d, &["merge", "-q", "--no-ff", "side", "-m", "Merge side"]);
    git(d, &["tag", "v1"]);
    let model = cx.new(|_| GitModel::new());
    let root = d.to_path_buf();
    let (m, c) = (model.clone(), ctx(WidthClass::Compact, &root));
    let (panel, vcx) = cx.add_window_view(move |_, cx| {
        m.update(cx, |m, cx| m.set_root(c.cwd.clone(), cx));
        GitPanel::new(c, m, cx)
    });
    let vcx: &mut VisualTestContext = vcx;
    vcx.run_until_parked();

    for class in [WidthClass::Compact, WidthClass::Regular] {
        panel.update(vcx, |p, cx| p.retarget(ctx(class, &root), cx));
        vcx.run_until_parked();
        for tab in [Tab::History, Tab::Branches] {
            panel.update(vcx, |p, cx| p.open_explorer(tab, cx));
            vcx.run_until_parked();
            vcx.run_until_parked();
        }
        let hash = model.read_with(vcx, |m, _| m.history().entries[0].hash.clone());
        model.update(vcx, |m, cx| m.select_commit(&hash, cx));
        vcx.run_until_parked();
        panel.update(vcx, |p, cx| p.open_explorer(Tab::History, cx));
        vcx.run_until_parked();
        // Open the first file's diff and a branch's actions, then compare.
        let file = model.read_with(vcx, |m, _| {
            match m.history().selected.clone().unwrap().state {
                CommitState::Ready(d) => d.files[0].clone(),
                other => panic!("{other:?}"),
            }
        });
        model.update(vcx, |m, cx| {
            m.toggle_diff(DiffTarget::commit(&hash, &file), cx)
        });
        vcx.run_until_parked();
        panel.update(vcx, |p, cx| p.open_explorer(Tab::Branches, cx));
        model.update(vcx, |m, cx| {
            m.select_branch("side", cx);
            m.compare("main", Some("side"), CompareMode::Direct, cx);
        });
        vcx.run_until_parked();
        model.update(vcx, |m, cx| m.close_compare(cx));
        vcx.run_until_parked();
        panel.update(vcx, |p, cx| p.close_explorer(cx));
        vcx.run_until_parked();
    }
    // The graph has a second lane for the merged branch.
    let cols = model.read_with(vcx, |m, _| crate::graph::columns(&m.history().graph));
    assert!(cols >= 2, "{cols}");
    // The tag shows as a ref on its commit.
    let tagged = model.read_with(vcx, |m, _| {
        m.history().entries.iter().any(|e| {
            e.refs
                .iter()
                .any(|r| r.name == "v1" && r.kind == git_svc::RefKind::Tag)
        })
    });
    assert!(tagged);
}

// ---- entry points: a list of commits, their files and diffs, the palette and the rows ---------

#[gpui::test]
async fn three_commits_list_their_files_diffs_and_the_full_review(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    std::fs::write(d.join("a.txt"), "one\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "feat: add a"]);
    std::fs::write(d.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(d.join("b.txt"), "bee\n").unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "fix: edit a, add b"]);
    git(d, &["rm", "-q", "b.txt"]);
    git(d, &["commit", "-q", "-m", "chore: drop b"]);

    let model = visible_model(cx, d);
    let (_, hist_ev) = panel_events(cx, &model);
    model.update(cx, |m, cx| m.ensure_history(cx));
    cx.run_until_parked();
    // Newest first, the three commits of this test among the history (plus `init`).
    let entries = model.read_with(cx, |m, _| m.history().entries.clone());
    let subjects: Vec<&str> = entries.iter().map(|e| e.subject.as_str()).collect();
    assert_eq!(
        &subjects[..4],
        ["chore: drop b", "fix: edit a, add b", "feat: add a", "init"]
    );

    // The middle commit: its files with their counts, and the diff of one of them.
    let hash = entries[1].hash.clone();
    model.update(cx, |m, cx| m.select_commit(&hash, cx));
    cx.run_until_parked();
    let detail = model.read_with(cx, |m, _| {
        match m.history().selected.clone().unwrap().state {
            CommitState::Ready(d) => d,
            other => panic!("{other:?}"),
        }
    });
    let count = |name: &str| {
        let f = detail
            .files
            .iter()
            .find(|f| f.path == Path::new(name))
            .unwrap_or_else(|| panic!("{name} in {:?}", detail.files));
        (f.added, f.removed)
    };
    assert_eq!(detail.files.len(), 2);
    assert_eq!(count("a.txt"), (1, 0));
    assert_eq!(count("b.txt"), (1, 0));

    let b = detail
        .files
        .iter()
        .find(|f| f.path == Path::new("b.txt"))
        .unwrap();
    model.update(cx, |m, cx| m.toggle_diff(DiffTarget::commit(&hash, b), cx));
    cx.run_until_parked();
    let preview = model.read_with(cx, |m, _| match &m.diff().unwrap().state {
        DiffState::Ready(p) => p.clone(),
        other => panic!("{other:?}"),
    });
    assert_eq!((preview.added, preview.removed), (1, 0), "{preview:?}");

    // "Diff completo": the whole commit goes to a review tab (HistoryEvent, no inline state).
    model.update(cx, |m, cx| m.open_commit_review(&hash, cx));
    cx.run_until_parked();
    assert!(
        hist_ev.borrow().iter().any(|e| matches!(
            e,
            HistoryEvent::OpenCommitDiff { hash: h, path: None, .. } if *h == hash
        )),
        "{:?}",
        hist_ev.borrow()
    );
}

#[gpui::test]
async fn a_history_request_opens_the_browser_of_a_mounted_panel(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let root = dir.path().to_path_buf();
    let model = visible_model(cx, &root);
    let (m, c) = (model.clone(), ctx(WidthClass::Regular, &root));
    let (panel, vcx) = cx.add_window_view(move |_, cx| GitPanel::new(c, m, cx));
    let vcx: &mut VisualTestContext = vcx;
    vcx.run_until_parked();
    assert_eq!(panel.read_with(vcx, |p, _| p.explorer()), None);

    // "Git: ver historial" while the panel is on screen: the browser opens, once.
    model.update(vcx, |m, cx| m.request_history_view(cx));
    vcx.run_until_parked();
    assert_eq!(
        panel.read_with(vcx, |p, _| p.explorer()),
        Some(Tab::History)
    );
    assert!(!model.update(vcx, |m, _| m.take_history_request()));
}

#[gpui::test]
async fn a_click_on_a_commit_in_the_history_opens_its_files(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let root = dir.path().to_path_buf();
    std::fs::write(root.join("a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
    std::fs::write(root.join("new.rs"), "fn x() {}\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "feat: change"]);
    let hash = head(&root);

    let model = visible_model(cx, &root);
    let (m, c) = (model.clone(), ctx(WidthClass::Regular, &root));
    // Wide enough for the two columns (history in the right one); `Regular` is the class.
    let (panel, vcx) = cx.add_window_view(move |_, cx| GitPanel::new(c, m, cx));
    let vcx: &mut VisualTestContext = vcx;
    vcx.run_until_parked();

    // The first row of the history is the newest commit: a click opens the browser on it.
    // Row 0 is the newest commit (`debug_bounds` answers for the last element of a selector).
    let at = vcx
        .debug_bounds("git-history-row-0")
        .expect("the history rows are on screen")
        .center();
    vcx.simulate_mouse_move(at, None, gpui::Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_click(at, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        panel.read_with(vcx, |p, _| p.explorer()),
        Some(Tab::History)
    );
    let detail = model.read_with(vcx, |m, _| {
        match m.history().selected.clone().unwrap().state {
            CommitState::Ready(d) => d,
            other => panic!("{other:?}"),
        }
    });
    assert_eq!(detail.entry.hash, hash);
    let names: Vec<&Path> = detail.files.iter().map(|f| f.path.as_path()).collect();
    assert!(names.contains(&Path::new("a.txt")), "{names:?}");
    assert!(names.contains(&Path::new("new.rs")), "{names:?}");
}

#[gpui::test]
async fn a_commit_goes_to_the_agent_to_explain_review_or_mention(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    std::fs::write(
        d.join("credentials.txt"),
        "aws_access_key_id = \"AKIAIOSFODNN7EXAMPLE\"\n",
    )
    .unwrap();
    git(d, &["add", "-A"]);
    git(
        d,
        &[
            "commit",
            "-q",
            "-m",
            "feat(config): añade credenciales de ejemplo",
            "-m",
            "Usa el ejemplo público de AWS, no una clave real.",
        ],
    );
    let model = visible_model(cx, d);
    let (panel_ev, _) = panel_events(cx, &model);
    model.update(cx, |m, cx| m.ensure_history(cx));
    cx.run_until_parked();
    let (hash, subject) = model.read_with(cx, |m, _| {
        let first = m.history().entries.first().unwrap();
        (first.hash.clone(), first.subject.clone())
    });

    // "Explicar": metadata, message, instruction, patch and no secret.
    model.update(cx, |m, cx| m.explain_commit(&hash, cx));
    cx.run_until_parked();
    let md = panel_ev
        .borrow()
        .iter()
        .find_map(|e| match e {
            GitPanelEvent::AskAgent { context_markdown } => Some(context_markdown.clone()),
            _ => None,
        })
        .expect("AskAgent for the explanation");
    assert!(md.contains("Explicar commit"), "{md}");
    assert!(md.contains(&hash[..8]), "{md}");
    assert!(md.contains("Autor: Tester <t@example.com>"), "{md}");
    assert!(md.contains("Fecha:"), "{md}");
    assert!(
        md.contains("feat(config): añade credenciales de ejemplo"),
        "{md}"
    );
    assert!(md.contains("Usa el ejemplo público de AWS"), "{md}");
    assert!(md.contains("```diff"), "{md}");
    assert!(md.contains("No ejecutes comandos"), "{md}");
    assert!(!md.contains("AKIAIOSFODNN7EXAMPLE"), "secret leaked: {md}");
    assert!(md.contains("oculto"), "the secret is redacted: {md}");

    // "Revisar": same context, review instruction.
    model.update(cx, |m, cx| m.review_commit(&hash, cx));
    cx.run_until_parked();
    let md = panel_ev
        .borrow()
        .iter()
        .rev()
        .find_map(|e| match e {
            GitPanelEvent::AskAgent { context_markdown } => Some(context_markdown.clone()),
            _ => None,
        })
        .expect("AskAgent for the review");
    assert!(md.contains("Revisar commit"), "{md}");
    assert!(md.contains("riesgos de regresión"), "{md}");
    assert!(!md.contains("AKIAIOSFODNN7EXAMPLE"), "secret leaked: {md}");

    // "Mencionar": the host gets hash, subject and root; nothing is sent.
    model.update(cx, |m, cx| m.mention_commit(&hash, &subject, cx));
    let mentioned = panel_ev.borrow().iter().rev().find_map(|e| match e {
        GitPanelEvent::MentionCommit {
            hash: h,
            summary,
            root,
        } => Some((h.clone(), summary.clone(), root.clone())),
        _ => None,
    });
    let (h, summary, root) = mentioned.expect("MentionCommit");
    assert_eq!(h, hash);
    assert_eq!(summary, subject);
    assert_eq!(root.as_path(), d);
}

#[gpui::test]
async fn a_commit_row_opens_its_menu_with_right_click_and_with_the_more_button(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, MouseButton};
    use ui_kit::testing::{bounds_of, click_id};

    let dir = temp_repo();
    let root = dir.path().to_path_buf();
    std::fs::write(root.join("new.rs"), "fn x() {}\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "feat: change"]);
    let hash = head(&root);

    let model = visible_model(cx, &root);
    let (m, c) = (model, ctx(WidthClass::Compact, &root));
    let (panel, vcx) = cx.add_window_view(move |_, cx| GitPanel::new(c, m, cx));
    let vcx: &mut VisualTestContext = vcx;
    vcx.simulate_resize(gpui::size(gpui::px(360.0), gpui::px(400.0)));
    vcx.run_until_parked();
    panel.update(vcx, |p, cx| p.select_tab(Tab::History, cx));
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    let ctx_id = format!("git-commit-ctx-{hash}");
    let item = |name: &str| format!("{ctx_id}-menu-{name}");
    let row =
        bounds_of(vcx, &format!("git-commit-row-{hash}")).expect("the history rows are on screen");

    vcx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    for name in [
        "git-commit-ctx-open",
        "git-commit-ctx-explain",
        "git-commit-ctx-copy",
    ] {
        assert!(
            bounds_of(vcx, &item(name)).is_some(),
            "{name} is in the menu"
        );
    }
    click_id(vcx, &item("git-commit-ctx-copy"));
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(hash.clone()),
        "Copiar hash puts the hash on the clipboard"
    );

    // The "..." button of the same row opens the same menu.
    vcx.simulate_mouse_move(row.center(), None, Modifiers::none());
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    let more = bounds_of(vcx, &format!("commit-{hash}-more")).expect("the ... button is painted");
    vcx.simulate_click(more.center(), Modifiers::none());
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    assert!(bounds_of(vcx, &item("git-commit-ctx-checkout")).is_some());
}

#[gpui::test]
async fn marked_commits_compare_to_each_other(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    let first = head(d);
    commit_empty(d, "second");
    let second = head(d);
    let model = visible_model(cx, d);
    model.update(cx, |m, cx| m.ensure_history(cx));
    cx.run_until_parked();

    model.update(cx, |m, cx| {
        m.toggle_marked(&first, cx);
        m.toggle_marked(&second, cx);
    });
    model.read_with(cx, |m, _| {
        assert_eq!(m.history().marked, vec![first.clone(), second.clone()]);
    });

    model.update(cx, |m, cx| m.compare_marked(cx));
    cx.run_until_parked();
    model.read_with(cx, |m, _| {
        let c = m.branches().compare.clone().expect("a comparison");
        let CompareState::Ready(cmp) = c.state else {
            panic!("not ready: {:?}", c.state);
        };
        assert_eq!((cmp.ahead, cmp.behind), (1, 0));
        assert_eq!(cmp.commits_b.len(), 1);
        assert!(cmp.commits_a.is_empty());
        assert!(m.history().marked.is_empty(), "marks are consumed");
    });
}

#[gpui::test]
async fn compare_a_branch_with_the_current_one(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    git(d, &["switch", "-q", "-c", "feature"]);
    commit_empty(d, "feature work");
    git(d, &["switch", "-q", "main"]);
    let model = visible_model(cx, d);
    model.update(cx, |m, cx| m.ensure_branches(cx));
    cx.run_until_parked();

    model.update(cx, |m, cx| m.compare_branch_with_current("feature", cx));
    cx.run_until_parked();
    model.read_with(cx, |m, _| {
        let c = m.branches().compare.clone().expect("a comparison");
        let CompareState::Ready(cmp) = c.state else {
            panic!("not ready: {:?}", c.state);
        };
        assert_eq!(cmp.base, "main");
        assert_eq!(cmp.target.as_deref(), Some("feature"));
        assert_eq!(cmp.ahead, 1);
    });
}
