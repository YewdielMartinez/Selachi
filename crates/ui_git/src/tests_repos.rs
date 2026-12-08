//! The "Repositorios" view over real temporary repositories: sources and the cache, a scan that
//! only runs when the view asks, the throttled focus refresh, "Fetch todos" against a local bare
//! remote, the row events and "Ver historial", and painting with clicks in both layouts.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use git_svc::RepoFilter;
use gpui::{AppContext as _, Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::Theme;

use crate::data::testing::git;
use crate::model::{FOCUS_REFRESH, GitModel, RepoEvent, RepoLoad, RepoSources};
use crate::view::{GitPanel, Tab};

/// A repository with one commit (`a.txt`).
fn make_repo(dir: &Path) {
    std::fs::create_dir_all(dir).expect("mkdir");
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "one\n").expect("write");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "init"]);
}

/// The row key of the view (`root` with forward slashes).
fn key_of(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A visible model whose host root is `root`.
fn model_at(cx: &mut TestAppContext, root: &Path) -> Entity<GitModel> {
    let model = cx.new(|_| GitModel::new());
    let root = root.to_path_buf();
    model.update(cx, |m, cx| {
        m.set_root(Some(root), cx);
        m.set_visible(true, cx);
    });
    cx.run_until_parked();
    model
}

/// Names of the listed repositories, sorted.
fn names(model: &Entity<GitModel>, cx: &mut TestAppContext) -> Vec<String> {
    let mut v: Vec<String> = model.read_with(cx, |m, _| {
        m.repos().rows.iter().map(|r| r.name.clone()).collect()
    });
    v.sort();
    v
}

/// Ahead / behind of the listed repository called `name`.
fn sync_of(model: &Entity<GitModel>, cx: &mut TestAppContext, name: &str) -> (u32, u32) {
    model.read_with(cx, |m, _| {
        m.repos()
            .rows
            .iter()
            .find(|r| r.name == name)
            .map(|r| (r.ahead, r.behind))
            .expect("listed")
    })
}

fn changes_of(model: &Entity<GitModel>, cx: &mut TestAppContext, name: &str) -> usize {
    model.read_with(cx, |m, _| {
        m.repos()
            .rows
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.changes)
            .expect("listed")
    })
}

#[gpui::test]
fn scan_waits_for_the_view_and_lists_projects_and_configured_roots(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let proj = tmp.path().join("proj");
    make_repo(&proj);
    let roots = tmp.path().join("roots");
    make_repo(&roots.join("a").join("inner"));
    let model = model_at(cx, &proj);

    // Nothing is read until the view asks for it.
    assert_eq!(model.read_with(cx, |m, _| m.repos().load), RepoLoad::Idle);
    model.update(cx, |m, cx| {
        m.request_repos_view(
            RepoSources::new(vec![proj.clone()], vec![roots.clone()]),
            30,
            cx,
        )
    });
    assert!(model.update(cx, |m, _| m.take_repos_request()));
    assert!(
        !model.update(cx, |m, _| m.take_repos_request()),
        "once per request"
    );
    assert_eq!(model.read_with(cx, |m, _| m.repos().load), RepoLoad::Idle);

    model.update(cx, |m, cx| m.ensure_repos(cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.repos().load), RepoLoad::Ready);
    assert_eq!(names(&model, cx), ["inner", "proj"]);
}

#[gpui::test]
fn focus_refresh_is_throttled_and_picks_up_changes(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let proj = tmp.path().join("proj");
    make_repo(&proj);
    let model = model_at(cx, &proj);
    model.update(cx, |m, cx| {
        m.request_repos_view(RepoSources::new(vec![proj.clone()], vec![]), 30, cx)
    });
    model.update(cx, |m, cx| m.ensure_repos(cx));
    cx.run_until_parked();
    assert_eq!(changes_of(&model, cx, "proj"), 0);

    std::fs::write(proj.join("new.txt"), "x\n").expect("write");
    // Focus right after a scan: the cache is kept.
    let now = Instant::now();
    model.update(cx, |m, cx| m.on_window_focus_at(now, cx));
    cx.run_until_parked();
    assert_eq!(changes_of(&model, cx, "proj"), 0);

    // Focus once the cache is older than the refresh interval: a new scan.
    let later = now + FOCUS_REFRESH + Duration::from_secs(1);
    model.update(cx, |m, cx| m.on_window_focus_at(later, cx));
    cx.run_until_parked();
    assert_eq!(changes_of(&model, cx, "proj"), 1);
}

#[gpui::test]
fn focus_does_not_scan_before_the_view_was_used(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let proj = tmp.path().join("proj");
    make_repo(&proj);
    let model = model_at(cx, &proj);
    model.update(cx, |m, cx| {
        m.request_repos_view(RepoSources::new(vec![proj.clone()], vec![]), 30, cx)
    });
    let later = Instant::now() + FOCUS_REFRESH + Duration::from_secs(1);
    model.update(cx, |m, cx| m.on_window_focus_at(later, cx));
    cx.run_until_parked();
    assert_eq!(model.read_with(cx, |m, _| m.repos().load), RepoLoad::Idle);
    assert!(model.read_with(cx, |m, _| m.repos().rows.is_empty()));
}

#[gpui::test]
fn fetch_todos_updates_behind_only_after_fetching(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let remote = tmp.path().join("remote.git");
    git(
        tmp.path(),
        &["init", "-q", "-b", "main", "--bare", "remote.git"],
    );
    let remote_s = remote.to_string_lossy().into_owned();
    let local = tmp.path().join("local");
    make_repo(&local);
    git(&local, &["remote", "add", "origin", &remote_s]);
    git(&local, &["push", "-q", "-u", "origin", "main"]);
    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &["clone", "-q", &remote_s, &other.to_string_lossy()],
    );
    std::fs::write(other.join("b.txt"), "b\n").expect("write");
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "remote work"]);
    git(&other, &["push", "-q", "origin", "main"]);

    let model = model_at(cx, &local);
    model.update(cx, |m, cx| {
        m.request_repos_view(RepoSources::new(vec![local.clone()], vec![]), 30, cx)
    });
    model.update(cx, |m, cx| m.ensure_repos(cx));
    cx.run_until_parked();
    assert_eq!(sync_of(&model, cx, "local"), (0, 0), "no implicit fetch");

    model.update(cx, |m, cx| m.fetch_repos(cx));
    cx.run_until_parked();
    assert_eq!(sync_of(&model, cx, "local"), (0, 1));
    assert_eq!(model.read_with(cx, |m, _| m.repos().fetch_failed), 0);
    assert!(!model.read_with(cx, |m, _| m.repos().fetching));
}

#[gpui::test]
fn row_events_reach_the_host_and_history_points_at_the_repo(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let one = tmp.path().join("one");
    let two = tmp.path().join("two");
    make_repo(&one);
    make_repo(&two);
    let model = model_at(cx, &one);
    model.update(cx, |m, cx| {
        m.request_repos_view(
            RepoSources::new(vec![one.clone(), two.clone()], vec![]),
            30,
            cx,
        )
    });
    model.update(cx, |m, cx| m.ensure_repos(cx));
    cx.run_until_parked();

    let seen: Rc<RefCell<Vec<RepoEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    let sub = cx.update(|cx| {
        cx.subscribe(&model, move |_, ev: &RepoEvent, _| {
            sink.borrow_mut().push(ev.clone())
        })
    });
    let event = RepoEvent::RevealInExplorer { path: two.clone() };
    model.update(cx, |m, cx| m.emit_repo_event(event.clone(), cx));
    drop(sub);
    assert_eq!(*seen.borrow(), vec![event]);

    model.update(cx, |m, cx| m.open_repo_history(two.clone(), cx));
    cx.run_until_parked();
    let on_two = model.read_with(cx, |m, _| {
        m.root().is_some_and(|r| crate::data::same_path(r, &two))
    });
    assert!(on_two, "the panel now shows the repository");
}

#[gpui::test]
fn filter_chips_and_history_button_work_in_both_layouts(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let alpha = tmp.path().join("alpha");
    let beta = tmp.path().join("beta");
    // Beta first: alpha is never older, so it is listed first (newest, then by path) and beta sits
    // below it until alpha is filtered out.
    make_repo(&beta);
    make_repo(&alpha);
    std::fs::write(beta.join("dirty.txt"), "x\n").expect("write");

    let model = cx.new(|_| GitModel::new());
    let (m, a) = (model.clone(), alpha.clone());
    let c = ctx(WidthClass::Regular, &alpha);
    let (panel, vcx) = cx.add_window_view(move |_, cx| {
        m.update(cx, |m, cx| m.set_root(Some(a), cx));
        GitPanel::new(c, m, cx)
    });
    let vcx: &mut VisualTestContext = vcx;
    vcx.run_until_parked();
    model.update(vcx, |m, cx| {
        m.request_repos_view(
            RepoSources::new(vec![alpha.clone(), beta.clone()], vec![]),
            30,
            cx,
        )
    });

    for class in [WidthClass::Compact, WidthClass::Regular] {
        panel.update(vcx, |p, cx| p.retarget(ctx(class, &alpha), cx));
        vcx.run_until_parked();
        panel.update(vcx, |p, cx| p.open_explorer(Tab::Repos, cx));
        vcx.run_until_parked();
        assert!(
            bounds(vcx, "git-repos-fetch").is_some(),
            "{class:?}: toolbar"
        );
        assert!(
            bounds(vcx, &format!("repo-row-{}", key_of(&beta))).is_some(),
            "{class:?}: beta is listed"
        );

        // "Con cambios" keeps only beta, which moves up to the first slot. (The test harness keeps
        // the bounds of rows that are no longer painted, so the move is what is checked.)
        let before = bounds(vcx, &format!("repo-row-{}", key_of(&beta)))
            .expect("beta is listed")
            .origin
            .y;
        click(vcx, "git-repos-filter-WithChanges");
        assert_eq!(
            model.read_with(vcx, |m, _| m.repos().filter),
            RepoFilter::WithChanges
        );
        let after = bounds(vcx, &format!("repo-row-{}", key_of(&beta)))
            .expect("beta is still listed")
            .origin
            .y;
        assert!(
            after < before,
            "{class:?}: beta moved up ({before:?} -> {after:?})"
        );
        click(vcx, "git-repos-filter-All");
        vcx.run_until_parked();

        // "Ver historial" on beta points the panel at it and opens the history.
        click(vcx, &format!("repo-history-{}", key_of(&beta)));
        vcx.run_until_parked();
        let on_beta = model.read_with(vcx, |m, _| {
            m.root().is_some_and(|r| crate::data::same_path(r, &beta))
        });
        assert!(on_beta, "{class:?}: root is beta");
        let shown = panel.read_with(vcx, |p, _| match class {
            WidthClass::Compact => p.tab(),
            _ => p.explorer().unwrap_or(Tab::Changes),
        });
        assert_eq!(shown, Tab::History, "{class:?}: history is shown");

        // Back to alpha for the next layout.
        model.update(vcx, |m, cx| m.open_repo_history(alpha.clone(), cx));
        vcx.run_until_parked();
    }
}

/// The bounds of the element with the id `id`. The test leaks the string: `debug_bounds` wants a
/// `'static` selector.
fn bounds(vcx: &mut VisualTestContext, id: &str) -> Option<Bounds<Pixels>> {
    let id: &'static str = Box::leak(id.to_string().into_boxed_str());
    vcx.debug_bounds(id)
}

/// Moves the mouse over the element with `id` and clicks it.
fn click(vcx: &mut VisualTestContext, id: &str) {
    let at = bounds(vcx, id)
        .unwrap_or_else(|| panic!("`{id}` is on screen"))
        .center();
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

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
fn many_repositories_scroll_in_the_repos_view(cx: &mut TestAppContext) {
    use gpui::{ScrollStrategy, px, size};

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut roots = Vec::new();
    for i in 0..16 {
        let dir = tmp.path().join(format!("r{i:02}"));
        make_repo(&dir);
        roots.push(dir);
    }
    let model = cx.new(|_| GitModel::new());
    let (m, first) = (model.clone(), roots[0].clone());
    let c = PanelCtx {
        zone: PanelZone::Right,
        width_class: WidthClass::Regular,
        cwd: Some(first.clone()),
        project_root: Some(first.clone()),
        theme: Theme::dark(),
    };
    let (panel, vcx) = cx.add_window_view(move |_, cx| {
        m.update(cx, |m, cx| m.set_root(Some(first), cx));
        GitPanel::new(c, m, cx)
    });
    let vcx: &mut VisualTestContext = vcx;
    vcx.simulate_resize(size(px(360.0), px(300.0)));
    model.update(vcx, |m, cx| {
        m.request_repos_view(RepoSources::new(roots.clone(), vec![]), 30, cx)
    });
    vcx.run_until_parked();
    panel.update(vcx, |p, cx| p.open_explorer(Tab::Repos, cx));
    vcx.run_until_parked();
    let handle = panel
        .read_with(vcx, |p, _| p.test_list_scroll("repos"))
        .expect("the repository list has a handle");
    let base = handle.0.borrow().base_handle.clone();
    assert!(
        base.max_offset().height > px(0.0),
        "the repository list is taller than its box"
    );
    // "Keyboard selection" of a row further down: the list scrolls to it.
    handle.scroll_to_item(12, ScrollStrategy::Top);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        base.offset().y != px(0.0),
        "scrolling to a row moved the list"
    );
}

// ----- the repository switcher of the project folder ----------------------------------------

/// A folder with two repositories (`api`, `web`) and no repository of its own.
fn two_repo_folder() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    make_repo(&tmp.path().join("api"));
    make_repo(&tmp.path().join("web"));
    tmp
}

fn root_name(model: &Entity<GitModel>, cx: &mut TestAppContext) -> Option<String> {
    model.read_with(cx, |m, _| {
        m.root()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
    })
}

#[gpui::test]
async fn a_folder_with_several_repositories_offers_them_and_follows_the_pick(
    cx: &mut TestAppContext,
) {
    let tmp = two_repo_folder();
    let model = model_at(cx, tmp.path());
    model.update(cx, |m, cx| m.set_visible(true, cx));
    cx.run_until_parked();
    // Not a repository itself: nothing is picked on its own, both are listed.
    assert_eq!(
        model.read_with(cx, |m, _| m.load_state().clone()),
        crate::model::Load::NotARepo
    );
    assert_eq!(model.read_with(cx, |m, _| m.project_repos().len()), 2);

    let web = tmp.path().join("web");
    model.update(cx, |m, cx| m.pick_repo(web.clone(), cx));
    cx.run_until_parked();
    assert_eq!(root_name(&model, cx).as_deref(), Some("web"));

    // The pick survives the host re-sending the same project folder, and comes back after
    // visiting another project.
    model.update(cx, |m, cx| m.set_root(Some(tmp.path().to_path_buf()), cx));
    cx.run_until_parked();
    assert_eq!(root_name(&model, cx).as_deref(), Some("web"));
    let other = tempfile::tempdir().unwrap();
    model.update(cx, |m, cx| m.set_root(Some(other.path().to_path_buf()), cx));
    cx.run_until_parked();
    assert_eq!(root_name(&model, cx), None);
    model.update(cx, |m, cx| m.set_root(Some(tmp.path().to_path_buf()), cx));
    cx.run_until_parked();
    assert_eq!(root_name(&model, cx).as_deref(), Some("web"));
}

#[gpui::test]
async fn a_folder_with_a_single_repository_opens_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    make_repo(&tmp.path().join("only"));
    let model = model_at(cx, tmp.path());
    model.update(cx, |m, cx| m.set_visible(true, cx));
    cx.run_until_parked();
    assert_eq!(root_name(&model, cx).as_deref(), Some("only"));
}

#[gpui::test]
async fn a_repository_lists_its_nested_ones_and_the_host_can_restore_a_pick(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().unwrap();
    make_repo(tmp.path());
    make_repo(&tmp.path().join("vendor-lib"));
    let model = model_at(cx, tmp.path());
    model.update(cx, |m, cx| m.set_visible(true, cx));
    cx.run_until_parked();
    // The outer repository is the panel's own; the nested one is offered.
    assert_eq!(model.read_with(cx, |m, _| m.project_repos().len()), 2);
    assert_eq!(
        root_name(&model, cx),
        tmp.path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    );
    let nested = tmp.path().join("vendor-lib");
    model.update(cx, |m, cx| {
        m.remember_repo(tmp.path().to_path_buf(), nested.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(root_name(&model, cx).as_deref(), Some("vendor-lib"));
}
