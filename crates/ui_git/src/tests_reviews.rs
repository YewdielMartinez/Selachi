//! PR review comments through the model and the panel, with a fake `gh` (a `.cmd` shim in a temp
//! dir). The real `gh` never runs and nothing is sent to an agent: the tests play the host.
#![cfg(windows)]

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use git_svc::GhClient;
use gpui::{AppContext as _, Entity, TestAppContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::Theme;

use crate::data::testing::temp_repo;
use crate::model::{GitModel, GitPanelEvent, ReviewsView};
use crate::view::{GitPanel, Tab};

const SHIM: &str = r#"@echo off
echo %*>>"%~dp0calls.log"
if "%1"=="auth" exit /b 0
if "%1 %2"=="pr list" goto prlist
if "%1 %2"=="pr checks" goto checks
if "%1 %2"=="pr view" goto prview
if "%1"=="api" goto api
exit /b 2
:prlist
type "%~dp0pr_list.json"
exit /b 0
:checks
type "%~dp0checks.json"
exit /b 1
:prview
if exist "%~dp0view_fails" exit /b 1
type "%~dp0pr_view.json"
exit /b 0
:api
if exist "%~dp0api_fails" exit /b 1
type "%~dp0inline.json"
exit /b 0
"#;

const PR_JSON: &str = r#"[{"headRefName":"main","isDraft":false,"mergeable":"MERGEABLE","number":12,"reviewDecision":"CHANGES_REQUESTED","state":"OPEN","title":"feat(ci): estado de PR en el panel","url":"https://github.com/acme/selachi/pull/12"}]"#;

struct Shim {
    dir: tempfile::TempDir,
}

impl Shim {
    fn new() -> Shim {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::write(p.join("gh.cmd"), SHIM).unwrap();
        std::fs::write(p.join("pr_list.json"), PR_JSON).unwrap();
        std::fs::write(
            p.join("checks.json"),
            include_str!("../../git_svc/tests/fixtures/checks_green.json"),
        )
        .unwrap();
        std::fs::write(
            p.join("pr_view.json"),
            include_str!("../../git_svc/tests/fixtures/pr_view_reviews.json"),
        )
        .unwrap();
        std::fs::write(
            p.join("inline.json"),
            include_str!("../../git_svc/tests/fixtures/pr_inline_comments.json"),
        )
        .unwrap();
        Shim { dir }
    }

    fn client(&self) -> GhClient {
        GhClient::with_program(self.dir.path().join("gh.cmd"))
    }

    fn count(&self, needle: &str) -> usize {
        std::fs::read_to_string(self.dir.path().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(needle))
            .count()
    }

    fn touch(&self, name: &str) {
        std::fs::write(self.dir.path().join(name), "").unwrap();
    }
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

fn model_with_gh(cx: &mut TestAppContext, dir: &Path, shim: &Shim) -> Entity<GitModel> {
    let model = cx.new(|_| GitModel::new());
    let (d, client) = (dir.to_path_buf(), shim.client());
    model.update(cx, |m, cx| {
        m.set_pr_client(Some(client), cx);
        m.set_root(Some(d), cx);
        m.set_visible(true, cx);
    });
    cx.run_until_parked();
    model
}

fn view(cx: &TestAppContext, model: &Entity<GitModel>) -> ReviewsView {
    model.read_with(cx, |m, _| m.reviews_view(12).clone())
}

#[gpui::test]
async fn comments_are_read_only_when_the_block_asks(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let shim = Shim::new();
    let model = model_with_gh(cx, dir.path(), &shim);
    assert_eq!(view(cx, &model), ReviewsView::Idle);
    assert_eq!(
        shim.count("pr view"),
        0,
        "the PR query alone does not fetch comments"
    );

    // A refresh before the comments were ever shown does not fetch them either.
    model.update(cx, |m, cx| m.refresh_pr_now(cx));
    cx.run_until_parked();
    assert_eq!(shim.count("pr view"), 0);

    model.update(cx, |m, cx| m.ensure_reviews(cx));
    cx.run_until_parked();
    let ReviewsView::Ready(r) = view(cx, &model) else {
        panic!("{:?}", view(cx, &model));
    };
    assert_eq!((r.discussion.len(), r.inline.len()), (4, 5));
    assert_eq!(shim.count("pr view"), 1);
    assert_eq!(shim.count("api --paginate"), 1);

    // Expanding again is free; "Actualizar" asks again.
    model.update(cx, |m, cx| m.ensure_reviews(cx));
    cx.run_until_parked();
    assert_eq!(shim.count("pr view"), 1);
    model.update(cx, |m, cx| m.refresh_pr_now(cx));
    cx.run_until_parked();
    assert_eq!(shim.count("pr view"), 2);
    assert!(matches!(view(cx, &model), ReviewsView::Ready(_)));
    assert_eq!(model.read_with(cx, |m, _| m.reviews_queries()), 2);

    // Idle again: no further gh processes.
    cx.run_until_parked();
    assert_eq!(shim.count("pr view"), 2);
}

#[gpui::test]
async fn a_failed_query_says_so_and_does_not_retry_by_itself(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let shim = Shim::new();
    shim.touch("view_fails");
    shim.touch("api_fails");
    let model = model_with_gh(cx, dir.path(), &shim);
    model.update(cx, |m, cx| m.ensure_reviews(cx));
    cx.run_until_parked();
    assert_eq!(view(cx, &model), ReviewsView::Failed);
    model.update(cx, |m, cx| m.ensure_reviews(cx));
    cx.run_until_parked();
    assert_eq!(shim.count("pr view"), 1);

    // One query working is enough to show something.
    std::fs::remove_file(shim.dir.path().join("api_fails")).unwrap();
    model.update(cx, |m, cx| m.refresh_pr_now(cx));
    cx.run_until_parked();
    let ReviewsView::Ready(r) = view(cx, &model) else {
        panic!("{:?}", view(cx, &model));
    };
    assert!(!r.discussion_known && r.inline_known);
    assert_eq!(r.inline.len(), 5);
}

#[gpui::test]
async fn send_to_agent_and_open_reuse_the_existing_events(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let shim = Shim::new();
    let model = model_with_gh(cx, dir.path(), &shim);
    let seen = events(cx, &model);
    // Nothing is emitted before the comments are loaded.
    model.update(cx, |m, cx| m.send_inline_comment_to_agent(12, cx));
    assert!(seen.borrow().is_empty());

    model.update(cx, |m, cx| m.ensure_reviews(cx));
    cx.run_until_parked();
    model.update(cx, |m, cx| {
        // Comment 12 (src/lib.rs:42) has a reply, 13.
        m.send_inline_comment_to_agent(12, cx);
        m.send_discussion_to_agent(1, cx);
        m.open_review_location("src/lib.rs", Some(42), cx);
        m.send_inline_comment_to_agent(999, cx);
        m.send_discussion_to_agent(99, cx);
    });
    let got = seen.borrow().clone();
    assert_eq!(got.len(), 3, "{got:?}");
    let GitPanelEvent::AskAgent { context_markdown } = &got[0] else {
        panic!("{:?}", got[0]);
    };
    assert!(
        context_markdown.contains("`src/lib.rs:42`"),
        "{context_markdown}"
    );
    assert!(context_markdown.contains("> Esto puede ser None."));
    assert!(context_markdown.contains("Respuesta de @alice"));
    assert!(context_markdown.contains("Atiende este comentario"));
    let GitPanelEvent::AskAgent { context_markdown } = &got[1] else {
        panic!("{:?}", got[1]);
    };
    assert!(
        context_markdown.contains("@bob") && context_markdown.contains("Falta manejar el error")
    );
    assert!(
        matches!(&got[2], GitPanelEvent::OpenFile { path, line: Some(42) }
            if path.ends_with("lib.rs") && path.starts_with(dir.path()))
    );
}

fn ctx(class: WidthClass, dir: &Path) -> PanelCtx {
    PanelCtx {
        zone: PanelZone::Right,
        width_class: class,
        cwd: Some(dir.to_path_buf()),
        project_root: Some(dir.to_path_buf()),
        theme: Theme::dark(),
    }
}

#[gpui::test]
async fn painting_the_pr_block_loads_the_comments_once(cx: &mut TestAppContext) {
    let dir = temp_repo();
    let shim = Shim::new();
    let model = cx.new(|_| GitModel::new());
    let (m, c, client) = (
        model.clone(),
        ctx(WidthClass::Compact, dir.path()),
        shim.client(),
    );
    let (panel, vcx) = ui_kit::testing::open_window(cx, move |_, cx| {
        m.update(cx, |m, cx| {
            m.set_pr_client(Some(client), cx);
            m.set_root(c.cwd.clone(), cx);
        });
        GitPanel::new(c, m, cx)
    });
    vcx.run_until_parked();
    // The Changes tab does not paint the PR block: no comment query.
    assert_eq!(shim.count("pr view"), 0);
    panel.update(vcx, |p, cx| p.select_tab(Tab::Pr, cx));
    vcx.run_until_parked();
    assert_eq!(shim.count("pr view"), 1);
    assert!(matches!(
        model.read_with(vcx, |m, _| m.reviews_view(12).clone()),
        ReviewsView::Ready(_)
    ));
    // Painting again (every layout) asks nothing more.
    for class in [WidthClass::Compact, WidthClass::Regular] {
        panel.update(vcx, |p, cx| p.retarget(ctx(class, dir.path()), cx));
        for tab in Tab::ALL {
            panel.update(vcx, |p, cx| p.select_tab(tab, cx));
            vcx.run_until_parked();
        }
    }
    assert_eq!(shim.count("pr view"), 1);
}
