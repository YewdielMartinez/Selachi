//! Hunk-level staging and the stash section through the model, over temporary repositories.
//! Nothing here touches the repository of the project.

use git_svc::StashEntry;
use gpui::{AppContext as _, Entity, TestAppContext};

use crate::cmd::GitOp;
use crate::data::DiffTarget;
use crate::data::testing::{git, temp_repo};
use crate::diffview::DiffRow;
use crate::gate::Gate;
use crate::model::{DiffState, GitModel, StashView};
use crate::sections::Section;

fn lines(changed: &[usize]) -> String {
    (1..=30)
        .map(|i| {
            if changed.contains(&i) {
                format!("line {i} changed\n")
            } else {
                format!("line {i}\n")
            }
        })
        .collect()
}

fn visible_model(cx: &mut TestAppContext, dir: &std::path::Path) -> Entity<GitModel> {
    let model = cx.new(|_| GitModel::new());
    let dir = dir.to_path_buf();
    model.update(cx, |m, cx| {
        m.set_root(Some(dir), cx);
        m.set_visible(true, cx);
    });
    cx.run_until_parked();
    model
}

fn hunk_headers(cx: &TestAppContext, model: &Entity<GitModel>) -> Vec<String> {
    model.read_with(cx, |m, _| match m.diff().map(|d| &d.state) {
        Some(DiffState::Ready(p)) => p
            .rows
            .iter()
            .filter_map(|r| match r {
                DiffRow::Hunk(h) => Some(h.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    })
}

fn counts(cx: &TestAppContext, model: &Entity<GitModel>) -> (usize, usize) {
    model.read_with(cx, |m, _| {
        let st = &m.data().unwrap().status;
        (st.staged.len(), st.unstaged.len())
    })
}

#[gpui::test]
async fn stage_and_unstage_one_hunk_of_the_open_diff(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    std::fs::write(d.join("big.txt"), lines(&[])).unwrap();
    git(d, &["add", "big.txt"]);
    git(d, &["commit", "-q", "-m", "big"]);
    std::fs::write(d.join("big.txt"), lines(&[2, 28])).unwrap();
    let model = visible_model(cx, d);

    let unstaged = DiffTarget::Working {
        section: Section::Changes,
        path: "big.txt".into(),
    };
    model.update(cx, |m, cx| m.toggle_diff(unstaged, cx));
    cx.run_until_parked();
    let headers = hunk_headers(cx, &model);
    assert_eq!(headers.len(), 2, "{headers:?}");

    // The second hunk goes to the index alone.
    let op = GitOp::StageHunk {
        path: "big.txt".into(),
        index: 1,
        header: headers[1].clone(),
        unstage: false,
    };
    model.update(cx, |m, cx| m.request(op, cx));
    cx.run_until_parked();
    assert_eq!(
        counts(cx, &model),
        (1, 1),
        "the file is in both sections now"
    );
    assert_eq!(model.read_with(cx, |m, _| m.gate().clone()), Gate::Idle);
    assert_eq!(
        hunk_headers(cx, &model).len(),
        1,
        "the open diff shows the hunk that is left"
    );
    let staged = git_out(d, &["diff", "--cached"]);
    assert!(staged.contains("+line 28 changed") && !staged.contains("line 2 changed"));

    // And back out of the index from the staged diff.
    let staged_target = DiffTarget::Working {
        section: Section::Staged,
        path: "big.txt".into(),
    };
    model.update(cx, |m, cx| m.toggle_diff(staged_target, cx));
    cx.run_until_parked();
    let h = hunk_headers(cx, &model);
    assert_eq!(h.len(), 1);
    let op = GitOp::StageHunk {
        path: "big.txt".into(),
        index: 0,
        header: h[0].clone(),
        unstage: true,
    };
    model.update(cx, |m, cx| m.request(op, cx));
    cx.run_until_parked();
    assert_eq!(counts(cx, &model), (0, 1));
    assert!(git_out(d, &["diff", "--cached"]).is_empty());
}

#[gpui::test]
async fn a_hunk_of_a_changed_file_is_refused(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    std::fs::write(d.join("big.txt"), lines(&[])).unwrap();
    git(d, &["add", "big.txt"]);
    git(d, &["commit", "-q", "-m", "big"]);
    std::fs::write(d.join("big.txt"), lines(&[2, 28])).unwrap();
    let model = visible_model(cx, d);
    // The header the user saw does not match what is at that index now.
    let op = GitOp::StageHunk {
        path: "big.txt".into(),
        index: 0,
        header: "@@ -10,3 +10,3 @@".into(),
        unstage: false,
    };
    model.update(cx, |m, cx| m.request(op, cx));
    cx.run_until_parked();
    assert_eq!(counts(cx, &model), (0, 1), "nothing was staged");
    let shown = model.read_with(cx, |m, _| {
        matches!(m.gate(), Gate::Done { outcome, .. } if !outcome.ok && outcome.summary.contains("cambió"))
            || m.quiet_error().is_some_and(|e| e.contains("cambió"))
    });
    assert!(shown);
}

#[gpui::test]
async fn read_only_blocks_hunk_staging(cx: &mut TestAppContext) {
    let dir = temp_repo();
    std::fs::write(dir.path().join("a.txt"), "one\nTWO\nthree\n").unwrap();
    let model = visible_model(cx, dir.path());
    model.update(cx, |m, cx| m.set_read_only(true, cx));
    let op = GitOp::StageHunk {
        path: "a.txt".into(),
        index: 0,
        header: String::new(),
        unstage: false,
    };
    model.update(cx, |m, cx| m.request(op, cx));
    cx.run_until_parked();
    assert_eq!(counts(cx, &model), (0, 1));
}

/// A file's text with LF endings (the machine's `core.autocrlf` may have made it CRLF).
fn read(dir: &std::path::Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name))
        .unwrap()
        .replace("\r\n", "\n")
}

fn git_out(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stashes(cx: &TestAppContext, model: &Entity<GitModel>) -> Vec<StashEntry> {
    model.read_with(cx, |m, _| match m.stash_view() {
        StashView::Ready(l) => l.to_vec(),
        _ => Vec::new(),
    })
}

#[gpui::test]
async fn the_stash_list_is_read_only_when_asked(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let model = visible_model(cx, dir.path());
    model.read_with(cx, |m, _| {
        assert_eq!(m.stash_view(), &StashView::Idle);
        assert_eq!(
            m.stash_reads(),
            0,
            "opening the panel does not list stashes"
        );
    });
    model.update(cx, |m, cx| m.ensure_stashes(cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| m.ensure_stashes(cx));
    cx.run_until_parked();
    model.read_with(cx, |m, _| {
        assert_eq!(m.stash_reads(), 1, "ensure is idempotent");
        assert!(matches!(m.stash_view(), StashView::Ready(l) if l.is_empty()));
    });
    model.update(cx, |m, cx| m.load_stashes(cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.stash_reads()), 2);
}

#[gpui::test]
async fn save_apply_pop_and_drop_with_confirmation(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    let model = visible_model(cx, d);
    model.update(cx, |m, cx| m.ensure_stashes(cx));
    cx.run_until_parked();

    // Save (with message and untracked): the tree is clean afterwards and the list refreshed.
    std::fs::write(d.join("a.txt"), "changed\n").unwrap();
    std::fs::write(d.join("new.txt"), "new\n").unwrap();
    model.update(cx, |m, cx| m.stash_save("  mi stash ", true, cx));
    cx.run_until_parked();
    let list = stashes(cx, &model);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].message, "mi stash");
    assert!(!d.join("new.txt").exists());
    assert_eq!(read(d, "a.txt"), "one\ntwo\nthree\n");

    // Apply keeps it in the list.
    let e = list[0].clone();
    model.update(cx, |m, cx| m.stash_apply(&e, false, cx));
    cx.run_until_parked();
    assert_eq!(stashes(cx, &model).len(), 1);
    assert_eq!(read(d, "a.txt"), "changed\n");
    git(d, &["stash", "--include-untracked", "-m", "otra"]);

    // Pop removes it. (`git stash` above is the test's own temp repo.)
    model.update(cx, |m, cx| m.load_stashes(cx));
    cx.run_until_parked();
    let list = stashes(cx, &model);
    assert_eq!(list.len(), 2);
    let top = list[0].clone();
    model.update(cx, |m, cx| m.stash_apply(&top, true, cx));
    cx.run_until_parked();
    assert_eq!(stashes(cx, &model).len(), 1);

    // Drop asks first: nothing is deleted until "Confirmar".
    let last = stashes(cx, &model)[0].clone();
    model.update(cx, |m, cx| m.stash_drop(&last, cx));
    cx.run_until_parked();
    assert!(model.read_with(
        cx,
        |m, _| matches!(m.gate(), Gate::Confirm { op, .. } if matches!(op, GitOp::StashDrop { .. }))
    ));
    assert_eq!(git_out(d, &["stash", "list"]).lines().count(), 1);
    // Cancel keeps it.
    model.update(cx, |m, cx| m.dismiss(cx));
    cx.run_until_parked();
    assert_eq!(git_out(d, &["stash", "list"]).lines().count(), 1);
    // Confirm deletes it and the list refreshes.
    model.update(cx, |m, cx| m.stash_drop(&last, cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| m.confirm(cx));
    cx.run_until_parked();
    assert!(git_out(d, &["stash", "list"]).is_empty());
    assert!(stashes(cx, &model).is_empty());
    assert!(model.read_with(cx, |m, _| matches!(m.stash_view(), StashView::Ready(_))));
}

#[gpui::test]
async fn a_stale_stash_is_refused(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let d = dir.path();
    std::fs::write(d.join("a.txt"), "changed\n").unwrap();
    git(d, &["stash", "-m", "first"]);
    let model = visible_model(cx, d);
    model.update(cx, |m, cx| m.ensure_stashes(cx));
    cx.run_until_parked();
    let first = stashes(cx, &model)[0].clone();
    // Another terminal pushes a new stash: index 0 is no longer `first`.
    std::fs::write(d.join("a.txt"), "again\n").unwrap();
    git(d, &["stash", "-m", "second"]);
    model.update(cx, |m, cx| m.stash_apply(&first, true, cx));
    cx.run_until_parked();
    assert_eq!(
        git_out(d, &["stash", "list"]).lines().count(),
        2,
        "nothing popped"
    );
    assert_eq!(read(d, "a.txt"), "one\ntwo\nthree\n");
}

#[gpui::test]
async fn read_only_blocks_stash_operations(cx: &mut TestAppContext) {
    let dir = temp_repo();
    std::fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
    let model = visible_model(cx, dir.path());
    model.update(cx, |m, cx| m.set_read_only(true, cx));
    model.update(cx, |m, cx| m.stash_save("x", false, cx));
    cx.run_until_parked();
    assert!(git_out(dir.path(), &["stash", "list"]).is_empty());
}

#[gpui::test]
async fn the_panel_paints_the_stash_section_in_every_layout(cx: &mut TestAppContext) {
    use crate::view::{GitPanel, Tab};
    use panel_api::{PanelCtx, PanelZone, WidthClass};

    let dir = temp_repo();
    let d = dir.path().to_path_buf();
    std::fs::write(d.join("a.txt"), "changed\n").unwrap();
    git(&d, &["stash", "-m", "uno"]);
    let ctx = {
        move |class| PanelCtx {
            zone: PanelZone::Right,
            width_class: class,
            cwd: Some(d.clone()),
            project_root: Some(d.clone()),
            theme: theme::Theme::dark(),
        }
    };
    let model = cx.new(|_| GitModel::new());
    let (m, c) = (model.clone(), ctx(WidthClass::Regular));
    let (panel, vcx) = ui_kit::testing::open_window(cx, move |_, cx| {
        m.update(cx, |m, cx| m.set_root(c.cwd.clone(), cx));
        GitPanel::new(c, m, cx)
    });
    vcx.run_until_parked();
    assert_eq!(
        model.read_with(vcx, |m, _| m.stash_reads()),
        0,
        "collapsed: nothing listed"
    );
    panel.update(vcx, |p, cx| p.toggle_stash(cx));
    vcx.run_until_parked();
    assert_eq!(model.read_with(vcx, |m, _| m.stash_reads()), 1);
    assert!(model.read_with(
        vcx,
        |m, _| matches!(m.stash_view(), StashView::Ready(l) if l.len() == 1)
    ));
    panel.update(vcx, |p, cx| p.toggle_stash_form(cx));
    for class in [WidthClass::Compact, WidthClass::Regular] {
        panel.update(vcx, |p, cx| p.retarget(ctx(class), cx));
        for tab in Tab::ALL {
            panel.update(vcx, |p, cx| p.select_tab(tab, cx));
            vcx.run_until_parked();
        }
    }
    assert_eq!(
        model.read_with(vcx, |m, _| m.stash_reads()),
        1,
        "painting does not list again"
    );
}
