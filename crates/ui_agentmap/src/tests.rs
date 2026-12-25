//! Model and view tests: building the map from links + registry, partial data, no work while
//! hidden, push-driven reloads, and the inspector's events. No real agent, no real chat db.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_driver::{AgentKind, PermissionMode};
use chat_core::{Changed, ThreadId, ThreadLink, ThreadRecord, ThreadStatus, ThreadUpdate};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use panel_api::{PanelCtx, PanelRegistry, PanelZone, WidthClass};
use theme::Theme;
use ui_kit::testing;

use crate::activity::{
    ActivityEvent, ActivityFilter, ActivityKind, CommandStatus, ExternalChild, LiveHint,
};
use crate::events::AgentMapEvent;
use crate::inspector::{
    EXTERNAL_EXPLANATION, available, external_facts, external_facts_with_meta, limit_rows,
};
use crate::model::{AgentMapModel, CHAT_DEBOUNCE, InspectorTab, PromptSource};
use crate::registry::ApprovalEntry;
use crate::source::SessionSource;
use crate::tree::{
    ExternalMeta, ExternalProc, MAX_EXTERNAL_PER_SESSION, NodeKey, NodeKind, NodeStatus,
};
use crate::view::{AgentMapPanelProvider, AgentMapView, MapMode, PANEL_ID};

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

fn record(id: i64, title: &str, agent: AgentKind, link: ThreadLink) -> ThreadRecord {
    ThreadRecord {
        id: ThreadId(id),
        title: title.into(),
        project_root: "C:/p".into(),
        worktree_path: None,
        agent,
        model: Some("gpt-5".into()),
        effort: Some("high".into()),
        permission: PermissionMode::ReadOnly,
        status: ThreadStatus::Done,
        created_ms: 1_000 * id,
        updated_ms: 1_000 * id + 500,
        agent_session_id: None,
        archived: false,
        pinned: false,
        checkpoint_before_turn: false,
        link,
    }
}

fn child_of(parent: i64) -> ThreadLink {
    ThreadLink {
        parent_thread_id: Some(ThreadId(parent)),
        parent_tab: None,
        depth: 1,
        delegated_by: Some("mcp".into()),
    }
}

/// [`record`] in another project folder.
fn record_in(
    id: i64,
    title: &str,
    agent: AgentKind,
    link: ThreadLink,
    project: &str,
) -> ThreadRecord {
    let mut r = record(id, title, agent, link);
    r.project_root = project.into();
    r
}

#[derive(Default)]
struct FakeSource {
    threads: Mutex<Vec<ThreadRecord>>,
    first: Mutex<HashMap<i64, String>>,
    approvals: Mutex<HashMap<i64, Vec<ApprovalEntry>>>,
    reads: AtomicUsize,
    live: Mutex<Option<UnboundedReceiver<ThreadUpdate>>>,
    /// What the chat says each thread did (source A of the activity feed).
    acts: Mutex<HashMap<i64, Vec<ActivityEvent>>>,
    act_reads: AtomicUsize,
    hint_reads: AtomicUsize,
    /// The Claude sub-agents each thread has (memory-only state of the chat).
    subs: Mutex<HashMap<i64, Vec<chat_core::SubAgentNode>>>,
}

impl SessionSource for FakeSource {
    fn threads(&self) -> Vec<ThreadRecord> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.threads.lock().unwrap().clone()
    }

    fn first_user_message(&self, id: ThreadId) -> Option<String> {
        self.first.lock().unwrap().get(&id.0).cloned()
    }

    fn approvals(&self, id: ThreadId) -> Vec<ApprovalEntry> {
        self.approvals
            .lock()
            .unwrap()
            .get(&id.0)
            .cloned()
            .unwrap_or_default()
    }

    fn activity(&self, id: ThreadId, _active: bool) -> Vec<ActivityEvent> {
        self.act_reads.fetch_add(1, Ordering::SeqCst);
        self.acts
            .lock()
            .unwrap()
            .get(&id.0)
            .cloned()
            .unwrap_or_default()
    }

    fn live_hint(&self, _id: ThreadId) -> LiveHint {
        self.hint_reads.fetch_add(1, Ordering::SeqCst);
        LiveHint::None
    }

    fn subagents(&self, id: ThreadId) -> Vec<chat_core::SubAgentNode> {
        self.subs.lock().unwrap().get(&id.0).cloned().unwrap_or_default()
    }

    fn updates(&self) -> Option<UnboundedReceiver<ThreadUpdate>> {
        self.live.lock().unwrap().take()
    }
}

fn write_run(dir: &Path, id: i64, json: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(format!("{id}.json")), json).unwrap();
}

struct Rig {
    source: Arc<FakeSource>,
    dir: tempfile::TempDir,
    updates: UnboundedSender<ThreadUpdate>,
}

impl Rig {
    fn runs(&self) -> PathBuf {
        self.dir.path().join("agent-runs")
    }
}

/// An orchestrator (1) with two delegations: 2 done with a worktree and changes, 3 running.
fn rig() -> Rig {
    let (tx, rx) = unbounded();
    let source = Arc::new(FakeSource::default());
    *source.threads.lock().unwrap() = vec![
        record(
            1,
            "Orquestador",
            AgentKind::ClaudeCode,
            ThreadLink::default(),
        ),
        record(2, "Revisa tests", AgentKind::Codex, child_of(1)),
        record(3, "Docs", AgentKind::OpenCode, child_of(1)),
    ];
    *source.live.lock().unwrap() = Some(rx);
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("agent-runs");
    write_run(
        &runs,
        2,
        r#"{"run_id":"2","thread_id":2,"agent":"codex","model":"gpt-5","permission":"read-only",
        "worktree_path":"C:/p.wt/tests","started_ms":2000,"finished_ms":9000,"status":"done",
        "parent_thread_id":1,"depth":1,"launcher":"mcp","profile":"Tests",
        "final_prompt":"Revisa los tests. token=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
        "effective_limits":{"permission":"read-only","timeout_secs":900,"budget_tokens":200000},
        "result":{"summary":"Todo bien","files_changed":["a.rs","b.rs"],
          "diff_stat":{"files":2,"insertions":8,"deletions":2,"text":" a.rs | 6 +++---\n b.rs | 4 ++--"},
          "usage":{"billable":4500},"cost":{"usd":0.12,"exact":false}}}"#,
    );
    write_run(
        &runs,
        3,
        r#"{"run_id":"3","thread_id":3,"agent":"opencode","started_ms":3000,"status":"running","parent_thread_id":1}"#,
    );
    Rig {
        source,
        dir,
        updates: tx,
    }
}

fn model(cx: &mut TestAppContext, rig: &Rig) -> Entity<AgentMapModel> {
    let source: Arc<dyn SessionSource> = rig.source.clone();
    let runs = rig.runs();
    cx.new(|_| AgentMapModel::new(source, runs))
}

fn settle(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.run_until_parked();
}

/// Waits (real time) for a condition that depends on the OS file watcher.
fn wait_until(cx: &mut TestAppContext, mut cond: impl FnMut(&mut TestAppContext) -> bool) -> bool {
    cx.executor().allow_parking();
    for _ in 0..200 {
        cx.run_until_parked();
        if cond(cx) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn builds(cx: &mut TestAppContext, m: &Entity<AgentMapModel>) -> usize {
    cx.read_entity(m, |m, _| m.builds())
}

fn events(cx: &mut TestAppContext, m: &Entity<AgentMapModel>) -> Rc<RefCell<Vec<AgentMapEvent>>> {
    let log = Rc::new(RefCell::new(Vec::new()));
    let sink = log.clone();
    cx.update(|app| {
        app.subscribe(m, move |_, ev: &AgentMapEvent, _| {
            sink.borrow_mut().push(ev.clone())
        })
        .detach();
    });
    log
}

fn ctx(width: WidthClass) -> PanelCtx {
    PanelCtx::new(PanelZone::Main, width, Theme::dark())
}

fn open_view<'a>(
    cx: &'a mut TestAppContext,
    m: &Entity<AgentMapModel>,
) -> (Entity<AgentMapView>, &'a mut VisualTestContext) {
    let m = m.clone();
    testing::open_window(cx, move |_, cx| {
        AgentMapView::new(ctx(WidthClass::Regular), m, cx)
    })
}

/// The graph measures its viewport while painting and fits on the next frame: draw that frame.
fn show_graph(view: &Entity<AgentMapView>, vcx: &mut VisualTestContext) {
    view.update(vcx, |v, cx| v.set_mode(MapMode::Graph, cx));
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

// ---------------------------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn the_model_builds_the_tree_from_links_and_the_registry(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.is_loaded());
        let f = m.forest();
        assert_eq!(f.roots.len(), 1);
        let root = m.root_index().unwrap();
        assert_eq!(f.nodes[root].title, "Orquestador");
        assert_eq!(f.nodes[root].children.len(), 2);
        let two = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(2))).unwrap()];
        assert_eq!(two.status, NodeStatus::Done);
        assert_eq!(two.files, 2);
        assert_eq!(two.tokens, Some(4500));
        assert_eq!(two.profile.as_deref(), Some("Tests"));
        let three = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(3))).unwrap()];
        assert_eq!(three.status, NodeStatus::Running);
        assert_eq!(f.totals(root).running, 1);
    });
}

#[gpui::test]
fn the_map_follows_the_project_of_the_active_tab(cx: &mut TestAppContext) {
    let (tx, rx) = unbounded();
    let source = Arc::new(FakeSource::default());
    *source.threads.lock().unwrap() = vec![
        record_in(
            1,
            "Orquestador p1",
            AgentKind::ClaudeCode,
            ThreadLink::default(),
            "C:/p1",
        ),
        record_in(2, "Hijo p1", AgentKind::Codex, child_of(1), "C:/p1"),
        record_in(
            3,
            "Orquestador p2",
            AgentKind::ClaudeCode,
            ThreadLink::default(),
            "C:/p2",
        ),
        record_in(4, "Hijo p2", AgentKind::Codex, child_of(3), "C:/p2"),
    ];
    *source.live.lock().unwrap() = Some(rx);
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig {
        source,
        dir,
        updates: tx,
    };
    write_run(
        &rig.runs(),
        2,
        r#"{"run_id":"2","thread_id":2,"agent":"codex","status":"done","started_ms":2000,"finished_ms":3000,"parent_thread_id":1}"#,
    );
    write_run(
        &rig.runs(),
        4,
        r#"{"run_id":"4","thread_id":4,"agent":"codex","status":"running","started_ms":4000,"parent_thread_id":3}"#,
    );

    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);

    // the active tab is in C:/p1: only that project, and the p2 agents are counted as elsewhere
    m.update(cx, |m, cx| {
        m.set_active_project(Some(PathBuf::from("C:/p1")), cx)
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let roots = m.visible_roots();
        assert_eq!(roots.len(), 1);
        assert_eq!(m.forest().nodes[roots[0]].title, "Orquestador p1");
        assert_eq!(
            m.root_index(),
            m.forest().index_of(&NodeKey::Thread(ThreadId(1)))
        );
        assert_eq!(m.root_choices().len(), 1);
        assert_eq!(m.active_project(), Some(std::path::Path::new("C:/p1")));
    });

    // switching the active tab to C:/p2 moves the filter (event, no timer)
    m.update(cx, |m, cx| {
        m.set_active_project(Some(PathBuf::from("C:/p2")), cx)
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let roots = m.visible_roots();
        assert_eq!(roots.len(), 1);
        assert_eq!(m.forest().nodes[roots[0]].title, "Orquestador p2");
        assert_eq!(
            m.root_index(),
            m.forest().index_of(&NodeKey::Thread(ThreadId(3)))
        );
    });

    // «Todos los proyectos» brings both sessions back
    m.update(cx, |m, cx| m.update_prefs(|p| p.all_projects = true, cx));
    cx.read_entity(&m, |m, _| {
        assert_eq!(m.visible_roots().len(), 2);
        assert!(m.project_filter().is_none());
        // and the choice is remembered
        assert!(crate::prefs::MapPrefs::from_json(&m.prefs().to_json()).all_projects);
    });

    // an active tab without a project means "Sin proyecto": nothing here belongs to it
    m.update(cx, |m, cx| {
        m.update_prefs(|p| p.all_projects = false, cx);
        m.set_active_project(None, cx);
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.visible_roots().is_empty());
        assert_eq!(m.root_index(), None);
        assert_eq!(m.project_filter().unwrap().label, "Sin proyecto");
    });
}

#[gpui::test]
fn partial_and_corrupt_registry_files_do_not_break_the_map(cx: &mut TestAppContext) {
    let rig = rig();
    // a half-written record, junk, a cancel marker and a record whose thread does not exist
    write_run(&rig.runs(), 4, r#"{"run_id":"4"}"#);
    write_run(&rig.runs(), 5, "{not json");
    std::fs::write(rig.runs().join("3.cancel"), "cancel").unwrap();
    write_run(
        &rig.runs(),
        77,
        r#"{"run_id":"77","parent_thread_id":1,"agent":"gemini","prompt":"Investiga el bug","status":"error","started_ms":"7000"}"#,
    );
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let f = m.forest();
        let root = m.root_index().unwrap();
        // 2, 3, 4 and 77 hang from the orchestrator (4 has no parent: its own orphan root)
        let seventy = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(77))).unwrap()];
        assert_eq!(seventy.title, "Investiga el bug");
        assert_eq!(seventy.status, NodeStatus::Failed);
        assert_eq!(seventy.agent, "gemini");
        assert!(f.index_of(&NodeKey::Thread(ThreadId(4))).is_some());
        assert!(f.nodes[root].children.len() >= 3);
    });
}

#[gpui::test]
fn nothing_runs_while_the_map_is_hidden(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let sample_ext = ExternalProc {
        agent: "agy".into(),
        pid: 4242,
        cmdline_redacted: "agy -p check --effort medium".into(),
        cwd: Some(PathBuf::from("C:/p")),
        model: Some("gemini-3-pro".into()),
        effort: Some("medium".into()),
        started_ms: 4_000,
        ended_ms: None,
        exit_code: None,
        cpu_pct: Some(5.0),
        rss_bytes: 120 * 1024 * 1024,
    };
    // never attached: refresh, set_root, open_run and set_external do zero background work
    m.update(cx, |m, cx| {
        m.refresh(cx);
        m.set_root(Some(NodeKey::Thread(ThreadId(1))), cx);
        m.open_run(ThreadId(2), cx);
        m.set_external_at(
            NodeKey::Thread(ThreadId(1)),
            vec![sample_ext.clone()],
            4_500,
            cx,
        );
    });
    settle(cx);
    assert_eq!(rig.source.reads.load(Ordering::SeqCst), 0);
    assert_eq!(builds(cx, &m), 0);
    assert!(!cx.read_entity(&m, |m, _| m.is_watching()));
    assert!(!cx.read_entity(&m, |m, _| m.is_visible()));

    // shown: one load and the listeners (and the external proc appears in the built forest)
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    assert_eq!(rig.source.reads.load(Ordering::SeqCst), 1);
    assert!(cx.read_entity(&m, |m, _| m.is_watching()));
    assert!(cx.read_entity(&m, |m, _| m.is_visible()));
    cx.read_entity(&m, |m, _| {
        assert!(m.forest().index_of(&sample_ext.key()).is_some());
    });

    // hidden again: no watcher, and changes on disk, chat or external snapshots cost nothing
    m.update(cx, |m, cx| m.detach(cx));
    settle(cx);
    assert!(!cx.read_entity(&m, |m, _| m.is_watching()));
    assert!(!cx.read_entity(&m, |m, _| m.is_visible()));
    write_run(&rig.runs(), 9, r#"{"run_id":"9","parent_thread_id":1}"#);
    let _ = rig.updates.unbounded_send(ThreadUpdate {
        thread_id: ThreadId(3),
        revision: 1,
        status: ThreadStatus::Done,
        changed: Changed {
            status: true,
            ..Changed::default()
        },
    });
    m.update(cx, |m, cx| {
        m.set_external_at(NodeKey::Thread(ThreadId(1)), vec![], 9_000, cx);
    });
    cx.executor().advance_clock(CHAT_DEBOUNCE * 2);
    std::thread::sleep(Duration::from_millis(400));
    settle(cx);
    assert_eq!(
        rig.source.reads.load(Ordering::SeqCst),
        1,
        "no reload while hidden"
    );
    assert_eq!(builds(cx, &m), 1);
}

#[gpui::test]
fn a_registry_write_reloads_without_polling(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    assert_eq!(builds(cx, &m), 1);
    // the harness finishes run 3
    write_run(
        &rig.runs(),
        3,
        r#"{"run_id":"3","thread_id":3,"agent":"opencode","started_ms":3000,"finished_ms":8000,
        "status":"done","parent_thread_id":1,"result":{"files_changed":["x"]}}"#,
    );
    let m2 = m.clone();
    assert!(
        wait_until(cx, move |cx| builds(cx, &m2) >= 2),
        "the DirWatcher did not wake the model"
    );
    cx.read_entity(&m, |m, _| {
        let f = m.forest();
        let three = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(3))).unwrap()];
        assert_eq!(three.status, NodeStatus::Done);
        assert_eq!(three.files, 1);
    });
}

#[gpui::test]
fn only_relevant_chat_updates_reload(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    assert_eq!(builds(cx, &m), 1);
    let update = |thread: i64, changed: Changed| ThreadUpdate {
        thread_id: ThreadId(thread),
        revision: 1,
        status: ThreadStatus::Working,
        changed,
    };
    // streaming text of a known thread, and a status change of a thread the map does not know
    let _ = rig.updates.unbounded_send(update(
        3,
        Changed {
            messages: true,
            ..Changed::default()
        },
    ));
    let _ = rig.updates.unbounded_send(update(
        500,
        Changed {
            status: true,
            ..Changed::default()
        },
    ));
    settle(cx);
    cx.executor().advance_clock(CHAT_DEBOUNCE * 2);
    settle(cx);
    assert_eq!(builds(cx, &m), 1);
    // an approval of a delegated child: one (debounced) reload even for a burst
    for _ in 0..5 {
        let _ = rig.updates.unbounded_send(update(
            3,
            Changed {
                approvals: true,
                status: true,
                ..Changed::default()
            },
        ));
    }
    settle(cx);
    cx.executor().advance_clock(CHAT_DEBOUNCE * 2);
    settle(cx);
    assert_eq!(builds(cx, &m), 2);
}

#[gpui::test]
fn open_run_focuses_the_session_and_selects_the_node(cx: &mut TestAppContext) {
    let rig = rig();
    // a second, unrelated orchestrator
    rig.source.threads.lock().unwrap().extend([
        record(10, "Otro", AgentKind::Codex, ThreadLink::default()),
        record(11, "Hijo de otro", AgentKind::Codex, child_of(10)),
    ]);
    let m = model(cx, &rig);
    // asked before the first load: resolved when the forest arrives
    m.update(cx, |m, cx| {
        m.attach(cx);
        m.open_run(ThreadId(11), cx);
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let f = m.forest();
        assert_eq!(f.roots.len(), 2);
        assert_eq!(f.nodes[m.root_index().unwrap()].title, "Otro");
        assert_eq!(m.selected(), Some(&NodeKey::Thread(ThreadId(11))));
    });
    // and set_root picks the other one
    m.update(cx, |m, cx| {
        m.set_root(Some(NodeKey::Thread(ThreadId(1))), cx)
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert_eq!(
            m.forest().nodes[m.root_index().unwrap()].title,
            "Orquestador"
        );
    });
}

#[gpui::test]
fn the_prompt_is_redacted_and_comes_from_the_registry_first(cx: &mut TestAppContext) {
    let rig = rig();
    rig.source
        .first
        .lock()
        .unwrap()
        .insert(3, "Escribe la documentación del módulo".into());
    rig.source.approvals.lock().unwrap().insert(
        3,
        vec![ApprovalEntry {
            tool: "Bash".into(),
            detail: "cargo test".into(),
            decision: "allowed".into(),
            at_ms: Some(5),
        }],
    );
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    m.update(cx, |m, cx| {
        m.select(Some(NodeKey::Thread(ThreadId(2))), cx);
        m.select(Some(NodeKey::Thread(ThreadId(3))), cx);
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let d2 = m.detail(&NodeKey::Thread(ThreadId(2))).unwrap();
        let p = d2.prompt.as_ref().unwrap();
        assert_eq!(p.source, PromptSource::Registry);
        assert!(p.text.starts_with("Revisa los tests"));
        assert!(
            !p.text.contains("sk-ant-api03"),
            "secret leaked: {}",
            p.text
        );
        assert!(p.redacted >= 1);
        // no final_prompt: the child's first user message
        let d3 = m.detail(&NodeKey::Thread(ThreadId(3))).unwrap();
        assert_eq!(d3.prompt.as_ref().unwrap().source, PromptSource::Thread);
        assert_eq!(d3.approvals.len(), 1);
    });
}

#[gpui::test]
fn dropping_the_last_view_detaches_the_model(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let view = {
        let m2 = m.clone();
        cx.new(move |cx| AgentMapView::new(ctx(WidthClass::Regular), m2, cx))
    };
    settle(cx);
    assert_eq!(cx.read_entity(&m, |m, _| m.viewers()), 1);
    assert!(cx.read_entity(&m, |m, _| m.is_watching()));
    drop(view);
    cx.update(|_| {});
    settle(cx);
    assert_eq!(cx.read_entity(&m, |m, _| m.viewers()), 0);
    assert!(!cx.read_entity(&m, |m, _| m.is_watching()));
}

// ---------------------------------------------------------------------------------------------
// View + inspector
// ---------------------------------------------------------------------------------------------

#[gpui::test]
fn clicking_a_row_opens_the_inspector_and_actions_emit_events(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let log = events(cx, &m);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    testing::click_id(vcx, "agentmap-row-2");
    assert_eq!(
        view.read_with(vcx, |v, cx| v.selected(cx)),
        Some(NodeKey::Thread(ThreadId(2)))
    );
    vcx.run_until_parked();

    // finished with changes: diff, worktree, apply and duplicate are offered; cancel is not
    testing::click_id(vcx, "agentmap-act-diff");
    testing::click_id(vcx, "agentmap-act-worktree");
    testing::click_id(vcx, "agentmap-act-apply");
    testing::click_id(vcx, "agentmap-act-thread");
    testing::click_id(vcx, "agentmap-act-profile");
    assert!(testing::bounds_of(vcx, "agentmap-act-cancel").is_none());
    assert_eq!(
        *log.borrow(),
        vec![
            AgentMapEvent::OpenDiff("2".into()),
            AgentMapEvent::OpenWorktree("C:/p.wt/tests".into()),
            AgentMapEvent::ApplyChanges("2".into()),
            AgentMapEvent::OpenThread(ThreadId(2)),
            AgentMapEvent::DuplicateAsProfile("2".into()),
        ]
    );
}

#[gpui::test]
fn right_click_on_a_tree_row_opens_its_menu_and_its_actions_emit_events(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let log = events(cx, &m);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    let row = testing::bounds_of(vcx, "agentmap-row-2").expect("row painted");
    vcx.simulate_mouse_down(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    assert!(testing::bounds_of(vcx, "agentmap-ctx-2-menu-detail").is_some());
    testing::click_id(vcx, "agentmap-ctx-2-menu-thread");
    vcx.run_until_parked();
    assert_eq!(*log.borrow(), vec![AgentMapEvent::OpenThread(ThreadId(2))]);
    // "Ver detalle" selects the node like a click
    let row = testing::bounds_of(vcx, "agentmap-row-2").expect("row painted");
    vcx.simulate_mouse_down(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    testing::click_id(vcx, "agentmap-ctx-2-menu-detail");
    assert_eq!(
        view.read_with(vcx, |v, cx| v.selected(cx)),
        Some(NodeKey::Thread(ThreadId(2)))
    );
}

#[gpui::test]
fn the_node_and_the_inspector_show_the_model_and_the_duration(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let (_view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();

    // the tree row: the model chip and the live/final duration
    gpui::text_probe::start();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let tree: Vec<String> = gpui::text_probe::take()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert!(tree.iter().any(|t| t == "gpt-5 · alto"), "{tree:?}");
    assert!(
        tree.iter().any(|t| t == "7 s"),
        "run 2 lasted 7 s: {tree:?}"
    );

    // the inspector: model, start, end and duration (plus tokens)
    testing::click_id(vcx, "agentmap-row-2");
    vcx.run_until_parked();
    gpui::text_probe::start();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let inspector: Vec<String> = gpui::text_probe::take()
        .into_iter()
        .map(|t| t.text)
        .collect();
    for label in ["Modelo", "Inicio", "Fin", "Duración", "Tokens"] {
        assert!(
            inspector.iter().any(|t| t == label),
            "missing {label}: {inspector:?}"
        );
    }
    assert!(
        inspector.iter().any(|t| t == "gpt-5 · alto"),
        "{inspector:?}"
    );
    assert!(inspector.iter().any(|t| t == "7 s"), "{inspector:?}");
}

#[gpui::test]
fn cancel_and_retry_ask_for_confirmation_first(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let log = events(cx, &m);
    let (_view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();

    // the running child can be cancelled, not retried
    testing::click_id(vcx, "agentmap-row-3");
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-act-retry").is_none());
    testing::click_id(vcx, "agentmap-act-cancel");
    assert!(log.borrow().is_empty(), "asking is not cancelling");
    testing::click_id(vcx, "agentmap-confirm-cancel-back");
    assert!(log.borrow().is_empty());
    testing::click_id(vcx, "agentmap-act-cancel");
    testing::click_id(vcx, "agentmap-confirm-cancel");
    assert_eq!(*log.borrow(), vec![AgentMapEvent::Cancel("3".into())]);

    // the finished one can be retried, with another agent
    testing::click_id(vcx, "agentmap-row-2");
    vcx.run_until_parked();
    testing::click_id(vcx, "agentmap-act-retry");
    testing::click_id(vcx, "agentmap-retry-pick-gemini");
    assert_eq!(log.borrow().len(), 1, "nothing before the confirmation");
    testing::click_id(vcx, "agentmap-confirm-retry");
    assert_eq!(
        log.borrow()[1],
        AgentMapEvent::Retry {
            run_id: "2".into(),
            agent: "gemini".into(),
            model: None
        }
    );
    // the same agent keeps its model
    testing::click_id(vcx, "agentmap-act-retry");
    testing::click_id(vcx, "agentmap-confirm-retry");
    assert_eq!(
        log.borrow()[2],
        AgentMapEvent::Retry {
            run_id: "2".into(),
            agent: "codex".into(),
            model: Some("gpt-5".into())
        }
    );
}

#[gpui::test]
fn the_three_views_render_and_select(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-row-2").is_some());
    show_graph(&view, vcx);
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-node-2").is_some());
    testing::click_id(vcx, "agentmap-node-3");
    assert_eq!(
        view.read_with(vcx, |v, cx| v.selected(cx)),
        Some(NodeKey::Thread(ThreadId(3)))
    );
    view.update(vcx, |v, cx| v.set_mode(MapMode::Timeline, cx));
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-bar-2").is_some());
    testing::click_id(vcx, "agentmap-bar-2");
    assert_eq!(
        view.read_with(vcx, |v, cx| v.selected(cx)),
        Some(NodeKey::Thread(ThreadId(2)))
    );
    // close the inspector
    testing::click_id(vcx, "agentmap-close");
    assert_eq!(view.read_with(vcx, |v, cx| v.selected(cx)), None);
}

#[gpui::test]
fn the_panel_provider_registers_and_builds(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let mut registry = PanelRegistry::default();
    registry.register(AgentMapPanelProvider::new(m.clone()));
    let provider = registry.get(&PanelId::new(PANEL_ID)).unwrap();
    assert_eq!(provider.id().as_str(), PANEL_ID);
    assert_eq!(
        provider.allowed_zones(),
        &[PanelZone::Main, PanelZone::Right]
    );
    assert_eq!(registry.for_zone(PanelZone::Right).len(), 1);
    assert!(registry.for_zone(PanelZone::Sidebar).is_empty());
    let (_root, vcx) = testing::open_window(cx, |_, _| gpui::Empty);
    vcx.update(|window, app| {
        let view = provider.build(ctx(WidthClass::Compact), window, app);
        assert!(provider.context_changed(&view, &ctx(WidthClass::Regular), window, app));
        assert_eq!(m.read(app).viewers(), 1);
    });
    vcx.run_until_parked();
}

use panel_api::PanelId;

// ---------------------------------------------------------------------------------------------
// Pure inspector helpers
// ---------------------------------------------------------------------------------------------

#[test]
fn actions_follow_the_state_of_the_node() {
    use crate::registry::RunInfo;
    use crate::tree::{ForestInput, build_forest};
    let threads = vec![
        record(1, "O", AgentKind::ClaudeCode, ThreadLink::default()),
        record(2, "C", AgentKind::Codex, child_of(1)),
    ];
    let run = |status: &str, extra: &str| {
        RunInfo::from_json(&format!(
            r#"{{"run_id":"2","agent":"codex","status":"{status}","worktree_path":"C:/w",
            "started_ms":1,"result":{{"files_changed":["a"]}}{extra}}}"#
        ))
        .unwrap()
    };
    let titles = HashMap::new();
    let external = HashMap::new();
    let nodes_for = |r: RunInfo| {
        let runs = [r];
        let f = build_forest(&ForestInput {
            threads: &threads,
            runs: &runs,
            wanted: None,
            now_ms: 10,
            tab_titles: &titles,
            external: &external,
        });
        let i = f.index_of(&NodeKey::Thread(ThreadId(2))).unwrap();
        (f.nodes[i].clone(), f.nodes[f.roots[0]].clone())
    };
    let (done, root) = nodes_for(run("done", ""));
    let a = available(&done);
    assert!(a.apply && a.diff && a.worktree && a.retry && a.duplicate && a.open_thread);
    assert!(!a.cancel);
    // the orchestrator itself offers nothing destructive
    let r = available(&root);
    assert!(!r.cancel && !r.retry && !r.apply && !r.duplicate);

    let (running, _) = nodes_for(run("running", ""));
    let a = available(&running);
    assert!(a.cancel && !a.retry && !a.apply);

    let (applied, _) = nodes_for(run("done", r#","applied_ms":99"#));
    assert!(!available(&applied).apply, "already applied");

    let (failed, _) = nodes_for(run("error", ""));
    assert!(!available(&failed).apply && available(&failed).retry);
}

#[test]
fn limits_are_translated_or_deduced() {
    use crate::registry::RunInfo;
    use crate::tree::{ForestInput, build_forest};
    let threads = vec![record(2, "C", AgentKind::Codex, child_of(1))];
    let titles = HashMap::new();
    let external = HashMap::new();
    let forest = |r: RunInfo| {
        let runs = [r];
        let f = build_forest(&ForestInput {
            threads: &threads,
            runs: &runs,
            wanted: None,
            now_ms: 10,
            tab_titles: &titles,
            external: &external,
        });
        f.nodes[f.index_of(&NodeKey::Thread(ThreadId(2))).unwrap()].clone()
    };
    let recorded = forest(
        RunInfo::from_json(
            r#"{"run_id":"2","effective_limits":{"permission":"accept-edits","timeout_secs":900,
            "budget_tokens":0,"depth":1,"extra_flag":"x"}}"#,
        )
        .unwrap(),
    );
    let rows = limit_rows(&recorded);
    let find = |l: &str| rows.iter().find(|(k, _)| k == l).map(|(_, v)| v.as_str());
    assert_eq!(find("Permiso"), Some("Aceptar ediciones"));
    assert_eq!(find("Tiempo máximo"), Some("15 min"));
    assert_eq!(find("Presupuesto de tokens"), Some("sin límite"));
    assert_eq!(find("Profundidad"), Some("1"));
    assert_eq!(find("Extra flag"), Some("x"));
    // without the field: deduced from what the run says
    let deduced = forest(
        RunInfo::from_json(
            r#"{"run_id":"2","permission":"read-only","started_ms":1000,"deadline_ms":61000}"#,
        )
        .unwrap(),
    );
    let rows = limit_rows(&deduced);
    assert!(rows.contains(&("Permiso".to_string(), "Solo lectura".to_string())));
    assert!(rows.contains(&("Tiempo máximo".to_string(), "1 min".to_string())));

    // the approval mode and the commands approved on their own come from the harness record's `limits`
    let approved = forest(
        RunInfo::from_json(
            r#"{"run_id":"2","permission":"ask","limits":{"approvals":"auto","auto_approved":12,"blocked":1}}"#,
        )
        .unwrap(),
    );
    let run = approved.run.as_ref().unwrap();
    assert_eq!(run.approval_mode.as_deref(), Some("auto"));
    assert_eq!((run.auto_approved, run.blocked), (Some(12), Some(1)));
    assert!(limit_rows(&approved).contains(&(
        "Aprobación de comandos".to_string(),
        "No preguntar".to_string()
    )));
    // an older record has none of it
    assert!(
        !limit_rows(&deduced)
            .iter()
            .any(|(k, _)| k == "Aprobación de comandos")
    );
    assert_eq!(crate::fmt::auto_approved(12), "12 comandos aprobados solos");
    assert_eq!(crate::fmt::auto_approved(1), "1 comando aprobado solo");
}

// ---------------------------------------------------------------------------------------------
// External (non-harness) agent processes
// ---------------------------------------------------------------------------------------------

fn make_ext(pid: u32, started_ms: i64, cmd: &str) -> ExternalProc {
    ExternalProc {
        agent: "agy".into(),
        pid,
        cmdline_redacted: cmd.into(),
        cwd: Some(PathBuf::from("C:/p")),
        model: Some("gemini-3-pro".into()),
        effort: Some("medium".into()),
        started_ms,
        ended_ms: None,
        exit_code: None,
        cpu_pct: Some(12.4),
        rss_bytes: 180 * 1024 * 1024,
    }
}

#[gpui::test]
fn external_procs_stay_after_exit_redact_secrets_cap_at_200_and_prune_with_parent(
    cx: &mut TestAppContext,
) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    let parent = NodeKey::Thread(ThreadId(1));

    // Feed a running external agy containing a secret in its command line.
    let ext = make_ext(
        7777,
        5_000,
        "agy -p check --token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
    );
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), vec![ext.clone()], 6_000, cx);
    });
    settle(cx);
    let b1 = builds(cx, &m);
    cx.read_entity(&m, |m, _| {
        let f = m.forest();
        let idx = f.index_of(&ext.key()).expect("external node in forest");
        let n = &f.nodes[idx];
        assert!(matches!(n.kind, NodeKind::External(_)));
        assert_eq!(n.status, NodeStatus::Running);
        let e = n.external().unwrap();
        assert!(!e.cmdline_redacted.contains("sk-ant-api03"));
        assert!(m.profile_seed(&ext.key()).is_none());
    });

    // Feeding the exact same snapshot does not trigger a redundant rebuild.
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), vec![ext.clone()], 7_000, cx);
    });
    settle(cx);
    assert_eq!(builds(cx, &m), b1, "unchanged snapshot must not rebuild");

    // Process disappears from live snapshot: marked finished and retained under parent.
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), vec![], 15_000, cx);
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let f = m.forest();
        let n = &f.nodes[f.index_of(&ext.key()).expect("finished node retained")];
        assert_eq!(n.status, NodeStatus::Done);
        assert_eq!(n.finished_ms, Some(15_000));
        let e = n.external().unwrap();
        assert_eq!(e.rss_bytes, 0);
        assert_eq!(e.cpu_pct, None);
    });

    // Cap at 200 per session.
    let many: Vec<ExternalProc> = (0..220u32)
        .map(|i| make_ext(8000 + i, 20_000 + i64::from(i), "agy -p work"))
        .collect();
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), many, 25_000, cx);
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert_eq!(m.external_procs(&parent).len(), MAX_EXTERNAL_PER_SESSION);
    });

    // When the parent thread disappears from the chat store, its external nodes are pruned.
    rig.source
        .threads
        .lock()
        .unwrap()
        .retain(|t| t.id != ThreadId(1));
    m.update(cx, |m, cx| m.refresh(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.external_procs(&parent).is_empty());
    });
}

#[gpui::test]
fn cleanup_terminated_includes_interrupted_runs(cx: &mut TestAppContext) {
    let rig = rig();
    // The registry reconciled child 3 to `interrupted`: «Limpiar terminados» must hide it too.
    write_run(
        &rig.runs(),
        3,
        r#"{"run_id":"3","thread_id":3,"agent":"opencode","started_ms":3000,
        "finished_ms":4000,"status":"interrupted","parent_thread_id":1,
        "result":{"status":"interrupted","summary":"el proceso ya no existe",
          "reason":"el proceso ya no existe","files_changed":[],
          "diff_stat":{"files":0,"insertions":0,"deletions":0,"text":""},
          "usage":{"input":0,"output":0,"cache_create":0,"cache_read":0,"total":0,"billable":0},
          "cost":{"usd":0.0,"exact":false,"source":"none"},"worktree_path":null}}"#,
    );
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    let key = NodeKey::Thread(ThreadId(3));
    cx.read_entity(&m, |m, _| {
        let idx = m.forest().index_of(&key).expect("child 3 is in the map");
        assert_eq!(m.forest().nodes[idx].status, NodeStatus::Interrupted);
        assert!(m.forest().nodes[idx].status.is_terminated());
    });
    m.update(cx, |m, cx| m.cleanup_terminated(cx));
    cx.read_entity(&m, |m, _| {
        assert!(m.session().cleaned.contains(&key));
    });
}

#[gpui::test]
fn cleanup_terminated_and_show_terminated_operate_on_the_session(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    let parent = NodeKey::Thread(ThreadId(1));

    // feed a running external agy, then an empty snapshot: it ends
    let ext = make_ext(7777, 5_000, "agy -p check");
    let key = ext.key();
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), vec![ext.clone()], 6_000, cx)
    });
    settle(cx);
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), vec![], 100_000, cx)
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let idx = m.forest().index_of(&key).unwrap();
        assert!(m.forest().nodes[idx].status.is_terminated());
        assert!(!m.session().show_terminated);
        assert!(!m.session().cleaned.contains(&key));
    });

    // «Limpiar terminados» marks it (and only it: the running child 3 is untouched)
    m.update(cx, |m, cx| m.cleanup_terminated(cx));
    cx.read_entity(&m, |m, _| {
        assert!(m.session().cleaned.contains(&key));
        assert!(!m.session().cleaned.contains(&NodeKey::Thread(ThreadId(3))));
    });

    // «Mostrar terminados» is a session toggle, off by default
    m.update(cx, |m, cx| m.set_show_terminated(true, cx));
    cx.read_entity(&m, |m, _| assert!(m.session().show_terminated));
    m.update(cx, |m, cx| m.set_show_terminated(false, cx));
    cx.read_entity(&m, |m, _| assert!(!m.session().show_terminated));
}

#[gpui::test]
fn one_timer_waits_for_the_next_expiration_and_none_runs_when_nothing_is_due(
    cx: &mut TestAppContext,
) {
    let rig = rig();
    let m = model(cx, &rig);
    // hidden map: nothing is scheduled
    cx.read_entity(&m, |m, _| assert!(!m.cleanup_timer_armed()));
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    // the registry's finished run is long past its grace and the rest is running: nothing is due
    cx.read_entity(&m, |m, _| assert!(!m.cleanup_timer_armed()));

    // an external agent that ended just now: one timer, due a grace (2 min by default) later
    let parent = NodeKey::Thread(ThreadId(1));
    let now = store::now_ms();
    let ext = make_ext(8888, now - 20_000, "opencode run x");
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), vec![ext.clone()], now - 10_000, cx)
    });
    settle(cx);
    m.update(cx, |m, cx| {
        m.set_external_at(parent.clone(), vec![], now, cx)
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.cleanup_timer_armed());
        assert_eq!(m.next_cleanup_due(now), Some(now + 120_000));
    });

    // «nunca», «mostrar terminados» and «limpiar terminados» all leave nothing to wait for
    m.update(cx, |m, cx| {
        m.update_prefs(|p| p.cleanup_grace_min = None, cx)
    });
    cx.read_entity(&m, |m, _| assert!(!m.cleanup_timer_armed()));
    m.update(cx, |m, cx| {
        m.update_prefs(|p| p.cleanup_grace_min = Some(2), cx)
    });
    cx.read_entity(&m, |m, _| assert!(m.cleanup_timer_armed()));
    m.update(cx, |m, cx| m.set_show_terminated(true, cx));
    cx.read_entity(&m, |m, _| assert!(!m.cleanup_timer_armed()));
    m.update(cx, |m, cx| m.set_show_terminated(false, cx));
    cx.read_entity(&m, |m, _| assert!(m.cleanup_timer_armed()));
    // a map that goes away drops the timer
    m.update(cx, |m, cx| m.detach(cx));
    cx.read_entity(&m, |m, _| assert!(!m.cleanup_timer_armed()));
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| assert!(m.cleanup_timer_armed()));
    m.update(cx, |m, cx| m.cleanup_terminated(cx));
    cx.read_entity(&m, |m, _| assert!(!m.cleanup_timer_armed()));
}

#[gpui::test]
fn the_live_clock_only_ticks_while_something_runs_and_the_map_is_open(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    // hidden map: no clock despite the running run in the registry
    cx.read_entity(&m, |m, _| {
        assert!(!m.has_running());
        assert!(!m.live_timer_armed());
    });
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.has_running());
        assert!(m.live_timer_armed(), "the running child needs a clock");
    });

    // the last run ends: the next reload leaves nothing in flight and drops the timer
    write_run(
        &rig.runs(),
        3,
        r#"{"run_id":"3","thread_id":3,"agent":"opencode",
            "model":"opencode-go/deepseek-v4.1-flash","started_ms":3000,"finished_ms":5000,
            "status":"done","parent_thread_id":1}"#,
    );
    m.update(cx, |m, cx| m.refresh(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(!m.has_running());
        assert!(!m.live_timer_armed(), "nothing runs: no frames at rest");
    });

    // a new external process in flight re-arms it
    let now = store::now_ms();
    let ext = make_ext(
        7777,
        now,
        "opencode run -m opencode-go/deepseek-v4.1-flash x",
    );
    m.update(cx, |m, cx| {
        m.set_external_at(NodeKey::Thread(ThreadId(1)), vec![ext.clone()], now, cx)
    });
    settle(cx);
    cx.read_entity(&m, |m, _| assert!(m.live_timer_armed()));

    // hiding the map drops it, even though the process is still running
    m.update(cx, |m, cx| m.detach(cx));
    cx.read_entity(&m, |m, _| assert!(!m.live_timer_armed()));
}

#[gpui::test]
fn sessions_split_by_project_and_the_toolbar_cleans_finished_agents(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    // a terminal tab of ANOTHER project that ran an opencode, which has already ended
    let mut ext = make_ext(4321, 4_000, "opencode run \"revisa\"");
    ext.agent = "opencode".into();
    let tab = NodeKey::Tab("t9".into());
    m.update(vcx, |m, cx| {
        m.set_tab_projects(
            HashMap::from([("t9".to_string(), PathBuf::from("C:/otro"))]),
            cx,
        );
        m.update_prefs(|p| p.all_sessions = true, cx);
        m.set_external_at(tab.clone(), vec![ext.clone()], 8_000, cx);
    });
    vcx.run_until_parked();
    m.update(vcx, |m, cx| {
        m.set_external_at(tab.clone(), vec![], 9_000, cx)
    });
    vcx.run_until_parked();

    // the tree: one header per project, the opencode listed under its own
    let ext_row = "agentmap-row-ext-4321-4000";
    assert!(testing::bounds_of(vcx, "agentmap-group-g:project:c:/p").is_some());
    assert!(testing::bounds_of(vcx, "agentmap-group-g:project:c:/otro").is_some());
    // it ended in 1970 (the test clock): already past the grace, so the cleanup hid it
    assert!(testing::bounds_of(vcx, ext_row).is_none());

    // «Mostrar terminados» brings it back
    testing::click_id(vcx, "agentmap-show-terminated");
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, ext_row).is_some());
    assert!(m.read_with(vcx, |m, _| m.session().show_terminated));
    testing::click_id(vcx, "agentmap-show-terminated");
    assert!(!m.read_with(vcx, |m, _| m.session().show_terminated));

    // «Limpiar terminados» is a button of the toolbar (the model decides what goes)
    testing::click_id(vcx, "agentmap-cleanup");
    assert!(m.read_with(vcx, |m, _| m.session().cleaned.contains(&ext.key())));

    // clicking a project header folds it (and the choice is a preference)
    testing::click_id(vcx, "agentmap-group-g:project:c:/otro");
    vcx.run_until_parked();
    assert!(m.read_with(vcx, |m, _| m.prefs().is_collapsed("g:project:c:/otro")));
    assert!(testing::bounds_of(vcx, "agentmap-group-g:project:c:/otro").is_some());

    // the graph shows the same headers as strips
    show_graph(&view, vcx);
    assert!(testing::bounds_of(vcx, "agentmap-group-g:project:c:/p").is_some());
    assert!(testing::bounds_of(vcx, "agentmap-group-g:project:c:/otro").is_some());
}

#[gpui::test]
fn an_empty_project_offers_every_project_and_the_toggle_is_remembered(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let (_view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| {
        m.set_active_project(Some(PathBuf::from("C:/otro")), cx)
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // no agent in C:/otro: the empty state says where we are and offers the other project
    assert!(m.read_with(vcx, |m, _| m.visible_roots().is_empty()));
    assert!(m.read_with(vcx, |m, _| m.project_filter().is_some()));
    assert!(testing::bounds_of(vcx, "agentmap-show-all-projects").is_some());

    testing::click_id(vcx, "agentmap-show-all-projects");
    vcx.run_until_parked();
    assert!(m.read_with(vcx, |m, _| m.prefs().all_projects));
    assert!(m.read_with(vcx, |m, _| m.project_filter().is_none()));
    assert_eq!(m.read_with(vcx, |m, _| m.visible_roots().len()), 1);

    // the toolbar pill switches back to «Este proyecto» (and the choice is a preference)
    testing::click_id(vcx, "agentmap-projects");
    vcx.run_until_parked();
    assert!(!m.read_with(vcx, |m, _| m.prefs().all_projects));
    assert!(m.read_with(vcx, |m, _| m.project_filter().is_some()));
    assert!(m.read_with(vcx, |m, _| m.visible_roots().is_empty()));
    assert!(
        !crate::prefs::MapPrefs::from_json(&m.read_with(vcx, |m, _| m.prefs().to_json()))
            .all_projects
    );
}

#[gpui::test]
fn external_node_renders_in_all_views_and_inspector_emits_events(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let log = events(cx, &m);
    let (view, vcx) = open_view(cx, &m);
    let ext = make_ext(4321, 4_000, "agy -p \"revisa auth\" --effort medium");
    let ext_key = ext.key();
    m.update(vcx, |m, cx| {
        m.set_external_at(NodeKey::Thread(ThreadId(1)), vec![ext.clone()], 8_000, cx);
    });
    vcx.run_until_parked();

    // Renders in Tree, Graph, and Timeline.
    assert!(testing::bounds_of(vcx, "agentmap-row-ext-4321-4000").is_some());
    show_graph(&view, vcx);
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-node-ext-4321-4000").is_some());
    view.update(vcx, |v, cx| v.set_mode(MapMode::Timeline, cx));
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-bar-ext-4321-4000").is_some());

    // Select the external node and open its inspector.
    testing::click_id(vcx, "agentmap-bar-ext-4321-4000");
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| v.selected(cx)), Some(ext_key));

    // No Retry, Apply, Cancel, or Duplicate for external nodes.
    assert!(testing::bounds_of(vcx, "agentmap-act-retry").is_none());
    assert!(testing::bounds_of(vcx, "agentmap-act-apply").is_none());
    assert!(testing::bounds_of(vcx, "agentmap-act-cancel").is_none());
    assert!(testing::bounds_of(vcx, "agentmap-act-profile").is_none());

    // OpenInProcesses and CopyCommand emit immediately.
    testing::click_id(vcx, "agentmap-act-processes");
    testing::click_id(vcx, "agentmap-act-copy-cmd");
    assert_eq!(
        *log.borrow(),
        vec![
            AgentMapEvent::OpenInProcesses(4321),
            AgentMapEvent::CopyCommand("agy -p \"revisa auth\" --effort medium".into()),
        ]
    );

    // StopExternal requires inline confirmation first.
    testing::click_id(vcx, "agentmap-act-stop-external");
    assert_eq!(
        log.borrow().len(),
        2,
        "must ask confirmation before stopping"
    );
    testing::click_id(vcx, "agentmap-confirm-stop-external-back");
    assert_eq!(log.borrow().len(), 2);
    testing::click_id(vcx, "agentmap-act-stop-external");
    testing::click_id(vcx, "agentmap-confirm-stop-external");
    assert_eq!(log.borrow()[2], AgentMapEvent::StopExternal(4321));
}

#[test]
fn external_inspector_facts_and_available_actions() {
    use crate::tree::{ForestInput, build_forest};

    let mut running_ext = make_ext(9001, 10_000, "agy -p check --effort medium");
    running_ext.cpu_pct = Some(3.44);
    let mut exited_ext = make_ext(9002, 10_000, "");
    exited_ext.ended_ms = Some(75_000);
    exited_ext.exit_code = Some(2);
    exited_ext.cpu_pct = None;
    exited_ext.rss_bytes = 0;

    let mut external = HashMap::new();
    external.insert(
        NodeKey::Tab("t1".into()),
        vec![running_ext.clone(), exited_ext.clone()],
    );
    let titles = HashMap::new();
    let f = build_forest(&ForestInput {
        threads: &[],
        runs: &[],
        wanted: None,
        now_ms: 40_000,
        tab_titles: &titles,
        external: &external,
    });

    let run_node = &f.nodes[f.index_of(&running_ext.key()).unwrap()];
    let av = available(run_node);
    assert!(av.stop_external && av.open_in_processes && av.copy_command);
    assert!(!av.retry && !av.apply && !av.cancel && !av.diff && !av.open_thread && !av.duplicate);

    let facts = external_facts(run_node, 40_000);
    let find = |k: &str| facts.iter().find(|(l, _)| l == k).map(|(_, v)| v.as_str());
    assert_eq!(find("Agente"), Some("Antigravity"));
    assert_eq!(find("Modelo"), Some("gemini-3-pro · medio"));
    assert_eq!(find("PID"), Some("9001"));
    assert_eq!(find("Estado"), Some("En marcha"));
    assert_eq!(find("Duración"), Some("30 s"));
    assert_eq!(find("CPU"), Some("3,4%"));
    assert_eq!(find("RAM"), Some("180 MB"));
    assert_eq!(find("Carpeta"), Some("C:/p"));
    assert_eq!(
        EXTERNAL_EXPLANATION,
        "Lanzado fuera de Selachi: sin prompt, límites ni diff. Usa run_agent del MCP selachi para verlos."
    );

    let done_node = &f.nodes[f.index_of(&exited_ext.key()).unwrap()];
    let av_done = available(done_node);
    assert!(!av_done.stop_external, "finished process cannot be stopped");
    assert!(!av_done.copy_command, "empty cmdline cannot be copied");
    assert!(av_done.open_in_processes);
    let done_facts = external_facts(done_node, 90_000);
    let find_done = |k: &str| {
        done_facts
            .iter()
            .find(|(l, _)| l == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(find_done("Estado"), Some("Falló (código 2)"));
    assert_eq!(find_done("Duración"), Some("1 min 05 s"));
    assert!(
        find_done("Inicio").is_some(),
        "the inspector shows the start"
    );
    assert!(find_done("Fin").is_some(), "the inspector shows the end");
    assert_eq!(find_done("CPU"), None);
    assert_eq!(find_done("RAM"), None);
}

// ---------------------------------------------------------------------------------------------
// Live activity (9A)
// ---------------------------------------------------------------------------------------------

fn write_events(dir: &Path, id: i64, text: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(format!("{id}.events.jsonl")), text).unwrap();
}

fn append_events(dir: &Path, id: i64, text: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{id}.events.jsonl")))
        .unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

const RUNNING_LOG: &str = concat!(
    r#"{"t":100,"type":"message_delta","text":"Voy a probar."}"#,
    "\n",
    r#"{"t":200,"type":"tool_start","id":"c1","kind":"command","command":"cargo test -p store"}"#,
    "\n",
    r#"{"t":900,"type":"tool_end","id":"c1","exit_code":0,"duration_ms":700,"output_tail":"ok"}"#,
    "\n",
    r#"{"t":1000,"type":"tool_start","id":"c2","kind":"command","command":"cargo clippy"}"#,
    "\n",
);

fn feed_len(cx: &mut TestAppContext, m: &Entity<AgentMapModel>, id: i64) -> usize {
    cx.read_entity(m, |m, _| {
        m.activity_feed(&NodeKey::Thread(ThreadId(id)))
            .map_or(0, |f| f.events.len())
    })
}

fn acts(rig: &Rig) -> usize {
    rig.source.act_reads.load(Ordering::SeqCst)
}

#[gpui::test]
fn running_nodes_show_a_live_status_line_and_finished_ones_do_not(cx: &mut TestAppContext) {
    let rig = rig();
    write_events(&rig.runs(), 3, RUNNING_LOG);
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert_eq!(
            m.live_line(&NodeKey::Thread(ThreadId(3))),
            Some("ejecutando `cargo clippy`"),
            "the command that started and did not end"
        );
        assert_eq!(
            m.live_line(&NodeKey::Thread(ThreadId(2))),
            None,
            "done: no line"
        );
        assert!(m.has_live_lines());
    });
    // reading the line did not read any feed
    assert_eq!(acts(&rig), 0);
}

#[gpui::test]
fn the_activity_tab_reads_only_the_selected_node_and_only_on_that_tab(cx: &mut TestAppContext) {
    let rig = rig();
    write_events(&rig.runs(), 3, RUNNING_LOG);
    write_events(
        &rig.runs(),
        2,
        r#"{"t":5,"type":"message_delta","text":"hecho"}"#,
    );
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);

    // inspector open on the Summary tab: the feed is not read
    m.update(cx, |m, cx| m.select(Some(NodeKey::Thread(ThreadId(3))), cx));
    settle(cx);
    assert_eq!(acts(&rig), 0);
    assert_eq!(feed_len(cx, &m, 3), 0);

    // Activity tab: the feed of node 3 (log commands + messages) appears, and only that one
    m.update(cx, |m, cx| m.set_inspector_tab(InspectorTab::Activity, cx));
    settle(cx);
    assert!(acts(&rig) >= 1);
    assert_eq!(feed_len(cx, &m, 3), 3, "message + two commands");
    assert_eq!(feed_len(cx, &m, 2), 0);

    // another node: the feed of 3 is dropped, 2's is read
    m.update(cx, |m, cx| m.select(Some(NodeKey::Thread(ThreadId(2))), cx));
    settle(cx);
    assert_eq!(feed_len(cx, &m, 3), 0);
    assert_eq!(feed_len(cx, &m, 2), 1);

    // back to Summary: nothing is watched and appends cost nothing
    m.update(cx, |m, cx| m.set_inspector_tab(InspectorTab::Summary, cx));
    settle(cx);
    let (reads, passes) = (acts(&rig), cx.read_entity(&m, |m, _| m.passes()));
    append_events(
        &rig.runs(),
        2,
        "{\"t\":6,\"type\":\"message_delta\",\"text\":\"mas\"}\n",
    );
    std::thread::sleep(Duration::from_millis(400));
    settle(cx);
    assert_eq!(acts(&rig), reads);
    assert_eq!(feed_len(cx, &m, 2), 0);
    let _ = passes;
}

#[gpui::test]
fn nothing_activity_related_runs_while_the_map_is_hidden(cx: &mut TestAppContext) {
    let rig = rig();
    write_events(&rig.runs(), 3, RUNNING_LOG);
    let m = model(cx, &rig);
    // hidden: selecting, switching tabs, feeding children and chat updates do no work at all
    m.update(cx, |m, cx| {
        m.select(Some(NodeKey::Thread(ThreadId(3))), cx);
        m.set_inspector_tab(InspectorTab::Activity, cx);
        m.set_external_children_at(
            NodeKey::External {
                pid: 1,
                started_ms: 1,
            },
            vec![],
            0,
            cx,
        );
    });
    let _ = rig.updates.unbounded_send(ThreadUpdate {
        thread_id: ThreadId(3),
        revision: 1,
        status: ThreadStatus::Working,
        changed: Changed {
            messages: true,
            ..Changed::default()
        },
    });
    append_events(
        &rig.runs(),
        3,
        "{\"t\":2000,\"type\":\"message_delta\",\"text\":\"x\"}\n",
    );
    cx.executor().advance_clock(Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(300));
    settle(cx);
    assert_eq!(cx.read_entity(&m, |m, _| m.passes()), 0);
    assert_eq!(acts(&rig), 0);
    assert_eq!(rig.source.hint_reads.load(Ordering::SeqCst), 0);

    // shown on the Activity tab of the selected node: it reads
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    assert!(cx.read_entity(&m, |m, _| m.passes()) >= 1);
    assert!(acts(&rig) >= 1);
    assert!(feed_len(cx, &m, 3) >= 3);

    // hidden again: everything is released, and later appends / updates cost nothing
    m.update(cx, |m, cx| m.detach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.activity_feed(&NodeKey::Thread(ThreadId(3))).is_none());
        assert!(m.live_line(&NodeKey::Thread(ThreadId(3))).is_none());
        assert!(!m.is_watching());
    });
    let (passes, reads) = (cx.read_entity(&m, |m, _| m.passes()), acts(&rig));
    append_events(
        &rig.runs(),
        3,
        "{\"t\":3000,\"type\":\"message_delta\",\"text\":\"y\"}\n",
    );
    let _ = rig.updates.unbounded_send(ThreadUpdate {
        thread_id: ThreadId(3),
        revision: 2,
        status: ThreadStatus::Working,
        changed: Changed {
            messages: true,
            approvals: true,
            ..Changed::default()
        },
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(300));
    settle(cx);
    assert_eq!(cx.read_entity(&m, |m, _| m.passes()), passes);
    assert_eq!(acts(&rig), reads);
}

#[gpui::test]
fn an_events_log_append_updates_the_feed_without_polling(cx: &mut TestAppContext) {
    let rig = rig();
    write_events(&rig.runs(), 3, RUNNING_LOG);
    let m = model(cx, &rig);
    m.update(cx, |m, cx| {
        m.select(Some(NodeKey::Thread(ThreadId(3))), cx);
        m.set_inspector_tab(InspectorTab::Activity, cx);
        m.attach(cx);
    });
    settle(cx);
    assert_eq!(feed_len(cx, &m, 3), 3);
    let builds_before = builds(cx, &m);

    // the harness finishes the second command and writes half of the next line
    append_events(
        &rig.runs(),
        3,
        "{\"t\":1500,\"type\":\"tool_end\",\"id\":\"c2\",\"exit_code\":1,\"output_tail\":\"warning\"}\n{\"t\":1600,\"type\":\"file_edit\",\"pa",
    );
    let m2 = m.clone();
    assert!(
        wait_until(cx, move |cx| {
            cx.read_entity(&m2, |m, _| {
                m.activity_feed(&NodeKey::Thread(ThreadId(3))).is_some_and(|f| {
                    f.events.iter().any(|e| {
                        matches!(&e.kind, ActivityKind::Command(c) if c.status == CommandStatus::Failed)
                    })
                })
            })
        }),
        "the DirWatcher did not wake the activity feed"
    );
    assert_eq!(feed_len(cx, &m, 3), 3, "the half line waits");
    assert_eq!(
        builds(cx, &m),
        builds_before,
        "a log append does not reload the forest"
    );
    // the rest of the line arrives
    append_events(&rig.runs(), 3, "th\":\"src/a.rs\",\"added\":4}\n");
    let m3 = m.clone();
    assert!(wait_until(cx, move |cx| feed_len(cx, &m3, 3) == 4));
}

#[gpui::test]
fn chat_events_and_the_log_merge_in_the_feed(cx: &mut TestAppContext) {
    let rig = rig();
    rig.source.acts.lock().unwrap().insert(
        3,
        vec![ActivityEvent::new(
            "m:1.0",
            3_050,
            ActivityKind::Message {
                text: "texto del chat".into(),
                streaming: false,
            },
        )],
    );
    write_events(&rig.runs(), 3, RUNNING_LOG);
    let m = model(cx, &rig);
    m.update(cx, |m, cx| {
        m.select(Some(NodeKey::Thread(ThreadId(3))), cx);
        m.set_inspector_tab(InspectorTab::Activity, cx);
        m.attach(cx);
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let f = m.activity_feed(&NodeKey::Thread(ThreadId(3))).unwrap();
        // chat message preferred over the log's delta; the log's commands are added
        assert_eq!(f.events.len(), 3);
        assert!(matches!(&f.events[0].kind, ActivityKind::Message { text, .. } if text == "texto del chat"));
        assert!(f.active);
    });
}

#[gpui::test]
fn a_chat_update_of_a_running_thread_refreshes_the_feed(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| {
        m.select(Some(NodeKey::Thread(ThreadId(3))), cx);
        m.set_inspector_tab(InspectorTab::Activity, cx);
        m.attach(cx);
    });
    settle(cx);
    assert_eq!(feed_len(cx, &m, 3), 0);
    rig.source.acts.lock().unwrap().insert(
        3,
        vec![ActivityEvent::new(
            "m:1.0",
            3_050,
            ActivityKind::Message {
                text: "streaming".into(),
                streaming: true,
            },
        )],
    );
    let _ = rig.updates.unbounded_send(ThreadUpdate {
        thread_id: ThreadId(3),
        revision: 3,
        status: ThreadStatus::Working,
        changed: Changed {
            messages: true,
            ..Changed::default()
        },
    });
    cx.executor().advance_clock(crate::ACTIVITY_DEBOUNCE * 2);
    settle(cx);
    assert_eq!(feed_len(cx, &m, 3), 1);
    // a thread the map does not follow (done node 2) is ignored
    let before = cx.read_entity(&m, |m, _| m.passes());
    let _ = rig.updates.unbounded_send(ThreadUpdate {
        thread_id: ThreadId(2),
        revision: 3,
        status: ThreadStatus::Done,
        changed: Changed {
            messages: true,
            ..Changed::default()
        },
    });
    cx.executor().advance_clock(crate::ACTIVITY_DEBOUNCE * 2);
    settle(cx);
    assert_eq!(cx.read_entity(&m, |m, _| m.passes()), before);
}

fn kid(pid: u32, started: i64, ended: Option<i64>, code: Option<i32>, cmd: &str) -> ExternalChild {
    ExternalChild {
        pid,
        cmdline_redacted: cmd.into(),
        started_ms: started,
        ended_ms: ended,
        exit_code: code,
        cpu_pct: ended.is_none().then_some(20.0),
        rss_bytes: if ended.is_none() { 80 << 20 } else { 0 },
    }
}

#[gpui::test]
fn external_agents_show_their_child_processes_as_commands(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let ext = ExternalProc {
        agent: "agy".into(),
        pid: 4242,
        cmdline_redacted: "agy -p check".into(),
        cwd: None,
        model: None,
        effort: None,
        started_ms: 4_000,
        ended_ms: None,
        exit_code: None,
        cpu_pct: Some(5.0),
        rss_bytes: 1 << 20,
    };
    let key = ext.key();
    // hidden: children are not stored
    m.update(cx, |m, cx| {
        m.set_external_children_at(
            key.clone(),
            vec![kid(1, 5_000, None, None, "cargo build")],
            6_000,
            cx,
        )
    });
    assert!(cx.read_entity(&m, |m, _| m.external_children(&key).is_empty()));

    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    m.update(cx, |m, cx| {
        m.set_external_at(NodeKey::Thread(ThreadId(1)), vec![ext.clone()], 4_500, cx);
    });
    settle(cx);
    m.update(cx, |m, cx| {
        m.select(Some(key.clone()), cx);
        m.set_inspector_tab(InspectorTab::Activity, cx);
        m.set_external_children_at(
            key.clone(),
            vec![
                kid(
                    11,
                    5_000,
                    None,
                    None,
                    "cargo build --token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
                ),
                kid(10, 4_100, Some(4_900), Some(0), "git status"),
            ],
            6_000,
            cx,
        );
    });
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let f = m.activity_feed(&key).expect("feed of the external node");
        assert!(f.external);
        assert_eq!(f.events.len(), 2);
        let line = m.live_line(&key).unwrap();
        assert!(line.starts_with("ejecutando `cargo build"), "{line}");
        assert!(!line.contains("abcdefghijklmnopqrstuvwxyz0123456789"));
        assert!(matches!(&f.events[1].kind, ActivityKind::Command(c) if c.status == CommandStatus::Running && c.cpu_pct == Some(20.0)));
    });
    // the Prompt tab does not exist for external nodes
    m.update(cx, |m, cx| m.set_inspector_tab(InspectorTab::Prompt, cx));
    assert_eq!(
        cx.read_entity(&m, |m, _| m.inspector_tab()),
        InspectorTab::Activity
    );
    // a process that vanished is marked finished and kept
    m.update(cx, |m, cx| {
        m.set_external_children_at(
            key.clone(),
            vec![kid(10, 4_100, Some(4_900), Some(0), "git status")],
            9_000,
            cx,
        )
    });
    cx.read_entity(&m, |m, _| {
        let kids = m.external_children(&key);
        assert!(kids.iter().all(|c| !c.is_running()));
        assert_eq!(m.live_line(&key), None);
    });
}

#[gpui::test]
fn the_activity_tab_renders_filters_and_expands_rows(cx: &mut TestAppContext) {
    let rig = rig();
    write_events(
        &rig.runs(),
        3,
        &format!(
            "{RUNNING_LOG}{}{}",
            "{\"t\":1100,\"type\":\"file_edit\",\"path\":\"src/a.rs\",\"added\":4,\"removed\":1}\n",
            "{\"t\":1200,\"type\":\"approval\",\"request\":\"r\",\"decision\":\"blocked\",\"reason\":\"lista\",\"command\":\"rm -rf x\"}\n",
        ),
    );
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| {
        m.select(Some(NodeKey::Thread(ThreadId(3))), cx);
        m.set_inspector_tab(InspectorTab::Activity, cx);
    });
    vcx.run_until_parked();
    // rows: message, 2 commands, file, approval
    assert_eq!(view.read_with(vcx, |v, _| v.act.shown_len()), 5);
    let feed = testing::bounds_of(vcx, "agentmap-activity-feed").expect("the feed is painted");
    assert!(
        f32::from(feed.size.height) > 100.0,
        "the rows need room to show: {feed:?}"
    );

    view.update(vcx, |v, cx| {
        v.set_activity_filter(ActivityFilter::Commands, cx)
    });
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.act.shown_len()),
        3,
        "2 commands + the approval"
    );
    view.update(vcx, |v, cx| {
        v.set_activity_filter(ActivityFilter::Files, cx)
    });
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, _| v.act.shown_len()), 1);
    view.update(vcx, |v, cx| {
        v.set_activity_filter(ActivityFilter::Messages, cx)
    });
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, _| v.act.shown_len()), 1);

    // the other tabs still render their content
    for tab in [InspectorTab::Prompt, InspectorTab::Summary] {
        view.update(vcx, |v, cx| v.set_inspector_tab(tab, cx));
        vcx.run_until_parked();
    }
    assert!(
        testing::bounds_of(vcx, "agentmap-act-cancel").is_some(),
        "actions live in Resumen"
    );
    assert_eq!(
        view.read_with(vcx, |v, cx| v.inspector_tab(cx)),
        InspectorTab::Summary
    );
}

#[gpui::test]
fn external_usage_lands_on_the_node_survives_reloads_and_is_not_kept_hidden(
    cx: &mut TestAppContext,
) {
    let rig = rig();
    let m = model(cx, &rig);
    let ext = ExternalProc {
        agent: "codex".into(),
        pid: 777,
        cmdline_redacted: "codex exec x".into(),
        cwd: None,
        model: None,
        effort: None,
        started_ms: 4_000,
        ended_ms: None,
        exit_code: None,
        cpu_pct: None,
        rss_bytes: 1 << 20,
    };
    let key = ext.key();
    // hidden: nothing is stored
    m.update(cx, |m, cx| {
        m.set_external_usage(key.clone(), Some((1_000, Some(0.5))), cx)
    });
    assert_eq!(cx.read_entity(&m, |m, _| m.external_usage(&key)), None);

    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    m.update(cx, |m, cx| {
        m.set_external_at(NodeKey::Thread(ThreadId(1)), vec![ext.clone()], 4_500, cx);
    });
    settle(cx);
    m.update(cx, |m, cx| {
        m.set_external_usage(key.clone(), Some((12_345, Some(0.42))), cx)
    });
    let node = |cx: &mut TestAppContext| {
        cx.read_entity(&m, |m, _| {
            let f = m.forest();
            let n = &f.nodes[f.index_of(&key).unwrap()];
            (n.tokens, n.cost_usd)
        })
    };
    assert_eq!(node(cx), (Some(12_345), Some(0.42)));
    // a reload rebuilds the forest: the usage is applied again
    m.update(cx, |m, cx| m.refresh(cx));
    settle(cx);
    assert_eq!(node(cx), (Some(12_345), Some(0.42)));
    // tokens without a price: no cost
    m.update(cx, |m, cx| {
        m.set_external_usage(key.clone(), Some((5, None)), cx)
    });
    assert_eq!(node(cx), (Some(5), None));
    m.update(cx, |m, cx| m.set_external_usage(key.clone(), None, cx));
    assert_eq!(node(cx), (None, None));
    // the last view going away drops everything
    m.update(cx, |m, cx| {
        m.set_external_usage(key.clone(), Some((1, None)), cx);
        m.detach(cx);
    });
    assert_eq!(cx.read_entity(&m, |m, _| m.external_usage(&key)), None);
}

#[gpui::test]
fn external_meta_renames_the_node_shows_the_last_step_and_the_log(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let ext = ExternalProc {
        agent: "opencode".into(),
        pid: 4242,
        cmdline_redacted: "opencode run --dir C:/p".into(),
        cwd: Some(PathBuf::from("C:/p")),
        model: Some("opencode-go/deepseek-v4.1-flash".into()),
        effort: None,
        started_ms: 4_000,
        ended_ms: None,
        exit_code: None,
        cpu_pct: Some(3.0),
        rss_bytes: 90 << 20,
    };
    let key = ext.key();
    let meta = ExternalMeta {
        title: Some("EX4-T".into()),
        last_step: Some("bash: cargo test -p proc_svc".into()),
        log_path: Some(PathBuf::from("C:/logs/ex4t.log")),
        parent_title: Some("Orquestador".into()),
        session_id: None,
    };
    // hidden: nothing is stored
    m.update(cx, |m, cx| {
        m.set_external_meta(key.clone(), meta.clone(), cx)
    });
    assert!(cx.read_entity(&m, |m, _| m.external_meta(&key).is_none()));

    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    m.update(cx, |m, cx| {
        m.set_external_at(NodeKey::Thread(ThreadId(1)), vec![ext.clone()], 4_500, cx)
    });
    settle(cx);
    m.update(cx, |m, cx| {
        m.set_external_meta(key.clone(), meta.clone(), cx)
    });

    let (title, live, node) = cx.read_entity(&m, |m, _| {
        let f = m.forest();
        let n = &f.nodes[f.index_of(&key).unwrap()];
        (
            n.title.clone(),
            m.live_line(&key).map(str::to_string),
            n.clone(),
        )
    });
    assert_eq!(title, "EX4-T", "the title from the session names the node");
    assert_eq!(
        live.as_deref(),
        Some("bash: cargo test -p proc_svc"),
        "the running external agent shows its last step"
    );

    // the inspector lists the last step, the parent session and the log
    let facts = external_facts_with_meta(&node, &meta, 10_000);
    let value = |label: &str| {
        facts
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(value("Último paso"), Some("bash: cargo test -p proc_svc"));
    assert_eq!(value("Sesión padre"), Some("Orquestador"));
    assert_eq!(value("Log"), Some("C:/logs/ex4t.log"));

    // a fresh reload keeps the title and the meta (the host refeeds it); detaching drops it
    m.update(cx, |m, cx| m.refresh(cx));
    settle(cx);
    assert_eq!(
        cx.read_entity(&m, |m, _| m.external_meta(&key).cloned()),
        Some(meta)
    );
    m.update(cx, |m, cx| m.detach(cx));
    assert!(cx.read_entity(&m, |m, _| m.external_meta(&key).is_none()));
}

#[gpui::test]
fn external_history_never_ends_the_live_processes_of_the_parent(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    let live = make_ext(4242, 4_000, "opencode run --dir C:/p");
    m.update(cx, |m, cx| {
        m.set_external_at(NodeKey::Thread(ThreadId(1)), vec![live.clone()], 4_500, cx)
    });
    settle(cx);
    let hist = ExternalProc {
        agent: "opencode".into(),
        pid: 0,
        cmdline_redacted: "opencode run --title EX4-N".into(),
        cwd: Some(PathBuf::from("C:/p")),
        model: None,
        effort: None,
        started_ms: 1_000,
        ended_ms: Some(2_000),
        exit_code: None,
        cpu_pct: None,
        rss_bytes: 0,
    };
    // Feeding history must not mark the running process as finished (a separate `set_external`
    // with only history rows would).
    m.update(cx, |m, cx| {
        m.set_external_history(NodeKey::Thread(ThreadId(1)), vec![hist.clone()], cx)
    });
    settle(cx);
    let state = cx.read_entity(&m, |m, _| {
        let f = m.forest();
        let live = &f.nodes[f.index_of(&live.key()).unwrap()];
        (
            live.status,
            live.finished_ms,
            f.index_of(&hist.key()).is_some(),
        )
    });
    assert_eq!(state.0, NodeStatus::Running);
    assert_eq!(state.1, None);
    assert!(state.2, "the finished session is on the map");

    // An empty history drops the finished session and keeps the live one.
    m.update(cx, |m, cx| {
        m.set_external_history(NodeKey::Thread(ThreadId(1)), Vec::new(), cx)
    });
    settle(cx);
    let state = cx.read_entity(&m, |m, _| {
        let f = m.forest();
        (
            f.index_of(&live.key()).map(|i| f.nodes[i].status),
            f.index_of(&hist.key()).is_some(),
        )
    });
    assert_eq!(state.0, Some(NodeStatus::Running));
    assert!(!state.1);
}

/// The three lines of a graph card (title, model, meta) are each fully inside the card and never
/// overlap: with gpui's default 1.618 line height they used to add up to more than the card.
#[gpui::test]
fn graph_card_lines_do_not_overlap(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    show_graph(&view, vcx);
    vcx.run_until_parked();
    gpui::text_probe::start();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let texts = gpui::text_probe::take();
    for id in ["agentmap-node-2", "agentmap-node-3"] {
        let card = testing::bounds_of(vcx, id).expect("card");
        let mut lines: Vec<_> = texts
            .iter()
            .filter(|t| {
                t.bounds.top() >= card.top() - gpui::px(0.5)
                    && t.bounds.top() < card.bottom()
                    && t.bounds.left() >= card.left()
                    && t.bounds.left() < card.right()
                    && !t.text.is_empty()
            })
            .collect();
        lines.sort_by(|a, b| f32::from(a.bounds.top()).total_cmp(&f32::from(b.bounds.top())));
        assert!(lines.len() >= 2, "{id}: {} text lines", lines.len());
        for t in &lines {
            assert!(
                t.bounds.bottom() <= card.bottom() + gpui::px(0.5)
                    && t.bounds.right() <= card.right() + gpui::px(0.5),
                "{id}: `{}` {:?} leaves the card {card:?}",
                t.text,
                t.bounds
            );
            assert_eq!(t.rows, 1, "{id}: `{}` wrapped", t.text);
        }
        for w in lines.windows(2) {
            let same_row =
                (f32::from(w[0].bounds.top()) - f32::from(w[1].bounds.top())).abs() < 4.0;
            if same_row {
                // the chip and the metrics share a row: side by side, never over each other
                let (l, r) = if w[0].bounds.left() <= w[1].bounds.left() {
                    (w[0], w[1])
                } else {
                    (w[1], w[0])
                };
                assert!(
                    l.bounds.right() <= r.bounds.left() + gpui::px(0.5),
                    "{id}: `{}` overlaps `{}`",
                    l.text,
                    r.text
                );
            } else {
                assert!(
                    w[0].bounds.bottom() <= w[1].bounds.top() + gpui::px(0.5),
                    "{id}: `{}` overlaps `{}`",
                    w[0].text,
                    w[1].text
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Ola 11: titles, organization, remembered folds, placement, graph navigation
// ---------------------------------------------------------------------------------------------

/// Is the node a line of the list the view shows now? (The debug bounds of a frame are never
/// cleared, so absence is read from the rows, presence also from the painted frame.)
fn listed(view: &Entity<AgentMapView>, vcx: &mut VisualTestContext, id: i64) -> bool {
    view.read_with(vcx, |v, cx| {
        let shown = v.shown(cx);
        shown
            .rows()
            .iter()
            .filter_map(crate::organize::ListRow::node)
            .any(|n| shown.forest.nodes[n].key == NodeKey::Thread(ThreadId(id)))
    })
}

use crate::prefs::{GroupBy, Placement as MapPlacement, SortBy, StatusFilter};

#[gpui::test]
fn a_delegation_is_named_after_its_task_not_after_the_raw_prompt(cx: &mut TestAppContext) {
    let rig = rig();
    rig.source.threads.lock().unwrap().push(record(
        4,
        "agy: Repo: C:\\Users\\vent",
        AgentKind::Acp {
            command: "agy acp".into(),
        },
        child_of(1),
    ));
    write_run(
        &rig.runs(),
        4,
        r#"{"run_id":"4","thread_id":4,"agent":"agy","started_ms":4000,"status":"running","parent_thread_id":1,
        "prompt":"Repo: C:\\Users\\venta\\Desktop\\Terminal\nHARD RULES\n- No edites\n\nRevisa la migración de sesiones. Cita líneas."}"#,
    );
    let m = model(cx, &rig);
    let (_view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    m.read_with(vcx, |m, _| {
        let f = m.forest();
        let n = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(4))).unwrap()];
        assert_eq!(n.title, "Revisa la migración de sesiones");
        // the profile is the second choice when the prompt says nothing usable
        let two = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(2))).unwrap()];
        assert_eq!(two.title, "Tests");
    });
}

#[gpui::test]
fn folds_filters_and_groups_are_remembered_and_applied(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let changes: Rc<RefCell<Vec<String>>> = Rc::default();
    {
        let c = changes.clone();
        cx.update(|cx| {
            cx.subscribe(&m, move |_, ev: &crate::model::PrefsChanged, _| {
                c.borrow_mut().push(ev.0.clone())
            })
            .detach();
        });
    }
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    assert!(listed(&view, vcx, 2));

    // fold the orchestrator: its delegations leave the list, and the choice is announced
    view.update(vcx, |v, cx| {
        v.toggle_node(&NodeKey::Thread(ThreadId(1)), cx)
    });
    vcx.run_until_parked();
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(!listed(&view, vcx, 2));
    assert!(listed(&view, vcx, 1));
    let json = changes.borrow().last().cloned().expect("prefs announced");

    // a new run of the app: the model gets the saved JSON back and the fold is still there
    let m2 = model(cx, &rig);
    let (v2, vcx) = open_view(cx, &m2);
    m2.update(vcx, |m, cx| {
        m.set_prefs_json(&json, cx);
        m.refresh(cx);
    });
    vcx.run_until_parked();
    assert!(listed(&v2, vcx, 1));
    assert!(!listed(&v2, vcx, 2));
    m2.update(vcx, |m, cx| {
        m.update_prefs(
            |p| {
                p.toggle_collapsed("n:t:1");
            },
            cx,
        )
    });
    vcx.run_until_parked();
    assert!(listed(&v2, vcx, 2));

    // status filter: only what is running
    m2.update(vcx, |m, cx| {
        m.update_prefs(|p| p.filter = StatusFilter::Running, cx)
    });
    vcx.run_until_parked();
    assert!(!listed(&v2, vcx, 2));
    assert!(listed(&v2, vcx, 3));
    // search narrows it further, and clearing brings everything back
    m2.update(vcx, |m, cx| {
        m.update_prefs(|p| p.filter = StatusFilter::All, cx);
        m.update_session(|s| s.query = "opencode".into(), cx)
    });
    vcx.run_until_parked();
    assert!(!listed(&v2, vcx, 2));
    assert!(listed(&v2, vcx, 3));
    m2.update(vcx, |m, cx| m.update_session(|s| s.query.clear(), cx));

    // group by agent: a header per agent that folds its rows
    m2.update(vcx, |m, cx| {
        m.update_prefs(
            |p| {
                p.group = GroupBy::Agent;
                p.sort = SortBy::Recent;
            },
            cx,
        )
    });
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-group-g:agent:codex").is_some());
    testing::click_id(vcx, "agentmap-group-g:agent:codex");
    assert!(!listed(&v2, vcx, 2), "folded group");
    assert!(listed(&v2, vcx, 3));
}

#[gpui::test]
fn nothing_matching_shows_a_way_out_and_a_hidden_view_listens_to_nothing(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    m.update(vcx, |m, cx| {
        m.update_session(|s| s.query = "zzzz".into(), cx)
    });
    vcx.run_until_parked();
    assert!(!listed(&view, vcx, 2));
    assert!(testing::bounds_of(vcx, "agentmap-clear").is_some());
    testing::click_id(vcx, "agentmap-clear");
    assert!(listed(&view, vcx, 2));

    // a view hosted by a tab that is not in front detaches; coming back attaches again
    assert!(m.read_with(vcx, |m, _| m.is_watching()));
    view.update(vcx, |v, cx| v.set_active(false, cx));
    assert!(!m.read_with(vcx, |m, _| m.is_watching() || m.is_visible()));
    view.update(vcx, |v, cx| v.set_active(true, cx));
    assert!(m.read_with(vcx, |m, _| m.is_visible()));
}

#[gpui::test]
fn the_placement_button_asks_the_host_to_move_the_map(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let seen = events(cx, &m);
    let (_view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    // the test view lives in the main zone: it offers to dock itself
    testing::click_id(vcx, "agentmap-place");
    assert_eq!(seen.borrow().last(), Some(&AgentMapEvent::DockRight));
    m.update(vcx, |m, cx| {
        m.update_prefs(|p| p.placement = MapPlacement::Tab, cx)
    });
    assert_eq!(
        m.read_with(vcx, |m, _| m.prefs().placement),
        MapPlacement::Tab
    );
}

#[gpui::test]
fn the_graph_zooms_pans_and_moves_between_nodes_with_the_keyboard(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    show_graph(&view, vcx);
    // small map in a big window: fitted, not magnified
    let cam = view.read_with(vcx, |v, _| v.cam);
    assert!(cam.fit && (cam.zoom - 1.0).abs() < 1e-6);
    // `+` zooms (and stops following the content), `0` fits again
    view.update(vcx, |v, cx| assert!(v.graph_key("+", cx)));
    let z = view.read_with(vcx, |v, _| v.cam);
    assert!(z.zoom > 1.0 && !z.fit);
    view.update(vcx, |v, cx| assert!(v.graph_key("0", cx)));
    assert!(view.read_with(vcx, |v, _| v.cam.fit));
    // arrows: from the orchestrator to its first delegation and down to the next one
    view.update(vcx, |v, cx| {
        v.select(Some(NodeKey::Thread(ThreadId(1))), cx)
    });
    view.update(vcx, |v, cx| assert!(v.graph_key("right", cx)));
    assert_eq!(
        view.read_with(vcx, |v, cx| v.selected(cx)),
        Some(NodeKey::Thread(ThreadId(2)))
    );
    view.update(vcx, |v, cx| {
        v.graph_key("down", cx);
    });
    assert_eq!(
        view.read_with(vcx, |v, cx| v.selected(cx)),
        Some(NodeKey::Thread(ThreadId(3)))
    );
    view.update(vcx, |v, cx| {
        v.graph_key("left", cx);
    });
    assert_eq!(
        view.read_with(vcx, |v, cx| v.selected(cx)),
        Some(NodeKey::Thread(ThreadId(1)))
    );
}

// ---------------------------------------------------------------------------------------------
// Zero frames at rest
// ---------------------------------------------------------------------------------------------

/// The map asks for no animation frame once drawn, in every mode, and the "redraw if the panel
/// width changed" probe converges: after the first frames the width the blocks were laid out with
/// is the real one, so the probe has nothing left to ask for (it never oscillates). "At rest" is a
/// map with nothing in flight: a running node has the single low-frequency clock (see
/// [`the_live_clock_only_ticks_while_something_runs_and_the_map_is_open`]).
#[gpui::test]
fn the_open_map_requests_no_frames_at_rest(cx: &mut TestAppContext) {
    use ui_kit::motion::testing::{FrameProbe, assert_idle, freeze_clock, render_frame};
    // the mode switch eases its indicator: freeze the clock so `settle` can finish it
    let _clock = freeze_clock();
    let rig = rig();
    // finish the one running child: no live clock, nothing to animate
    write_run(
        &rig.runs(),
        3,
        r#"{"run_id":"3","thread_id":3,"agent":"opencode","started_ms":3000,
            "finished_ms":5000,"status":"done","parent_thread_id":1}"#,
    );
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(!m.has_running(), "the fixture must be at rest");
        assert!(!m.live_timer_armed(), "no live clock at rest");
        assert!(!m.cleanup_timer_armed(), "no cleanup at rest");
    });
    let (view, vcx) = open_view(cx, &m);
    for mode in [MapMode::Tree, MapMode::Graph, MapMode::Timeline] {
        view.update(vcx, |v, cx| v.set_mode(mode, cx));
        vcx.run_until_parked();
        // let the mode-switch motion finish (the clock is frozen: settle advances it)
        ui_kit::motion::testing::settle(vcx);
        // the width of the first frames is a fallback: let the probes converge
        for _ in 0..4 {
            render_frame(vcx);
        }
        assert!(
            view.read_with(vcx, |v, _| v.layout_settled()),
            "{mode:?}: the redraw probe did not converge"
        );
        let probe = FrameProbe::start();
        for _ in 0..6 {
            render_frame(vcx);
            assert!(
                view.read_with(vcx, |v, _| v.layout_settled()),
                "{mode:?}: the layout width moved at rest"
            );
        }
        probe.assert_none("agent map at rest");
        assert_idle(vcx);
    }
}

#[gpui::test]
fn continuation_model_choices_come_from_the_host(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    cx.update(|cx| {
        m.update(cx, |m, cx| {
            let mut map: HashMap<String, Vec<(String, String)>> = HashMap::new();
            map.insert("codex".into(), vec![("gpt-5".into(), "GPT-5".into())]);
            m.set_model_choices(map, cx);
        });
    });
    cx.read_entity(&m, |m, _| {
        assert_eq!(
            m.model_choices("codex"),
            &[("gpt-5".to_string(), "GPT-5".to_string())]
        );
        assert!(m.model_choices("claude").is_empty());
    });
}

// ---------------------------------------------------------------------------------------------
// Scroll with many subagents
// ---------------------------------------------------------------------------------------------

/// One orchestrator with `n` finished delegations: enough rows to overflow any panel.
fn rig_many(n: i64) -> Rig {
    let (tx, rx) = unbounded();
    let source = Arc::new(FakeSource::default());
    let mut threads = vec![record(
        1,
        "Orquestador",
        AgentKind::ClaudeCode,
        ThreadLink::default(),
    )];
    for i in 0..n {
        let mut r = record(
            10 + i,
            &format!("Subagente {}", i + 1),
            AgentKind::Codex,
            child_of(1),
        );
        r.status = ThreadStatus::Working;
        threads.push(r);
    }
    *source.threads.lock().unwrap() = threads;
    *source.live.lock().unwrap() = Some(rx);
    let dir = tempfile::tempdir().unwrap();
    for i in 0..n {
        let id = 10 + i;
        write_run(
            &dir.path().join("agent-runs"),
            id,
            &format!(
                r#"{{"run_id":"{id}","thread_id":{id},"agent":"codex","model":"gpt-5",
                "started_ms":{},"status":"running","parent_thread_id":1,"depth":1}}"#,
                1_000 + i
            ),
        );
    }
    Rig {
        source,
        dir,
        updates: tx,
    }
}

fn wheel(vcx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, lines: f32) {
    vcx.simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.0), gpui::px(lines * 20.0))),
        ..Default::default()
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

fn pump(vcx: &mut VisualTestContext) {
    for _ in 0..3 {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }
}

#[gpui::test]
fn the_tree_scrolls_with_the_wheel_through_many_subagents(cx: &mut TestAppContext) {
    let rig = rig_many(40);
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    pump(vcx);
    let at = testing::bounds_of(vcx, "agentmap-row-1")
        .expect("the tree is on screen")
        .center();
    assert!(
        testing::bounds_of(vcx, "agentmap-row-49").is_none(),
        "the last subagent does not fit in the first frame"
    );
    for _ in 0..40 {
        wheel(vcx, at, -5.0);
    }
    let offset = view.read_with(vcx, |v, _| {
        f32::from(v.tree_scroll.0.borrow().base_handle.offset().y)
    });
    assert!(offset < -1.0, "the tree did not scroll (offset {offset})");
    assert!(
        testing::bounds_of(vcx, "agentmap-row-49").is_some(),
        "the last subagent is still out of view after scrolling"
    );
}

#[gpui::test]
fn the_timeline_scrolls_with_the_wheel_through_many_subagents(cx: &mut TestAppContext) {
    let rig = rig_many(40);
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    view.update(vcx, |v, cx| v.set_mode(MapMode::Timeline, cx));
    pump(vcx);
    let at = testing::bounds_of(vcx, "agentmap-bar-10")
        .expect("the timeline is on screen")
        .center();
    assert!(
        testing::bounds_of(vcx, "agentmap-bar-49").is_none(),
        "the last bar does not fit in the first frame"
    );
    for _ in 0..40 {
        wheel(vcx, at, -5.0);
    }
    let offset = view.read_with(vcx, |v, _| {
        f32::from(v.timeline_scroll.0.borrow().base_handle.offset().y)
    });
    assert!(
        offset < -1.0,
        "the timeline did not scroll (offset {offset})"
    );
    assert!(
        testing::bounds_of(vcx, "agentmap-bar-49").is_some(),
        "the last bar is still out of view after scrolling"
    );
    let focus = view.read_with(vcx, |v, _| v.timeline_focus.clone());
    vcx.update(|window, _| window.focus(&focus));
    testing::press(vcx, "pageup");
    pump(vcx);
    let after_up = view.read_with(vcx, |v, _| {
        f32::from(v.timeline_scroll.0.borrow().base_handle.offset().y)
    });
    assert!(
        after_up > offset,
        "PageUp did not bring the timeline back up ({offset} -> {after_up})"
    );
}

#[gpui::test]
fn the_inspector_scrolls_with_the_wheel_and_keeps_its_bar(cx: &mut TestAppContext) {
    let rig = rig();
    // Enough approvals to overflow the inspector column by a lot.
    let mut approvals = Vec::new();
    for i in 0..80 {
        approvals.push(ApprovalEntry {
            tool: "Bash".into(),
            detail: format!("cargo test -p auth --lib -- --nocapture (paso {i})"),
            decision: "allowed".into(),
            at_ms: Some(2_500 + i as i64),
        });
    }
    rig.source.approvals.lock().unwrap().insert(2, approvals);
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.set_show_terminated(true, cx));
    view.update(vcx, |v, cx| {
        v.select(Some(NodeKey::Thread(ThreadId(2))), cx)
    });
    m.update(vcx, |m, cx| m.refresh(cx));
    let loaded = {
        vcx.executor().allow_parking();
        let mut loaded = false;
        for _ in 0..400 {
            vcx.run_until_parked();
            if m.read_with(vcx, |m, _| {
                m.detail(&NodeKey::Thread(ThreadId(2))).is_some()
            }) {
                loaded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        loaded
    };
    assert!(loaded, "the inspector never read the detail of the run");
    pump(vcx);
    let at = testing::bounds_of(vcx, "agentmap-inspector-summary")
        .expect("the inspector summary is on screen")
        .center();
    for _ in 0..10 {
        wheel(vcx, at, -5.0);
    }
    let offset = view.read_with(vcx, |v, _| f32::from(v.inspector_scroll.offset().y));
    assert!(
        offset < -1.0,
        "the inspector did not scroll (offset {offset})"
    );
    let focus = view.read_with(vcx, |v, _| v.inspector_focus.clone());
    vcx.update(|window, _| window.focus(&focus));
    testing::press(vcx, "pageup");
    pump(vcx);
    let after_up = view.read_with(vcx, |v, _| f32::from(v.inspector_scroll.offset().y));
    assert!(
        after_up > offset,
        "PageUp did not bring the inspector back up ({offset} -> {after_up})"
    );
}

#[gpui::test]
fn the_activity_feed_scrolls_with_the_wheel(cx: &mut TestAppContext) {
    let rig = rig();
    let mut log = String::new();
    for i in 0..120 {
        log.push_str(&format!(
            "{{\"t\":{},\"type\":\"file_edit\",\"path\":\"src/file{i}.rs\",\"added\":1,\"removed\":0}}\n",
            2_000 + i
        ));
    }
    write_events(&rig.runs(), 3, &log);
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| {
        m.select(Some(NodeKey::Thread(ThreadId(3))), cx);
        m.set_inspector_tab(InspectorTab::Activity, cx);
    });
    vcx.executor().allow_parking();
    let mut loaded = false;
    for _ in 0..400 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| v.act.shown_len()) >= 100 {
            loaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(loaded, "the activity feed never loaded the fixture");
    pump(vcx);
    let at = testing::bounds_of(vcx, "agentmap-activity-feed")
        .expect("the activity feed is on screen")
        .center();
    for _ in 0..10 {
        wheel(vcx, at, 5.0);
    }
    assert!(
        view.read_with(vcx, |v, _| v.act.scrolled),
        "the activity feed did not scroll up"
    );
}

#[gpui::test]
fn page_keys_move_the_tree_selection_and_keep_it_visible(cx: &mut TestAppContext) {
    let rig = rig_many(40);
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    pump(vcx);
    testing::click_id(vcx, "agentmap-row-1");
    let focus = view.read_with(vcx, |v, _| v.tree_focus.clone());
    vcx.update(|window, _| window.focus(&focus));
    testing::press(vcx, "pagedown");
    pump(vcx);
    let selected = view
        .read_with(vcx, |v, cx| v.selected(cx))
        .expect("PageDown selects a node");
    let id = match selected {
        NodeKey::Thread(id) => id.0,
        other => panic!("unexpected selection {other:?}"),
    };
    let row = format!("agentmap-row-{id}");
    assert!(
        testing::bounds_of(vcx, &row).is_some(),
        "the node selected with PageDown must stay on screen"
    );
    let after_down = view.read_with(vcx, |v, _| {
        f32::from(v.tree_scroll.0.borrow().base_handle.offset().y)
    });
    assert!(after_down < -1.0, "PageDown did not scroll the tree");
    testing::press(vcx, "pageup");
    pump(vcx);
    let after_up = view.read_with(vcx, |v, _| {
        f32::from(v.tree_scroll.0.borrow().base_handle.offset().y)
    });
    assert!(
        after_up > after_down,
        "PageUp did not bring the view back up ({after_down} -> {after_up})"
    );
}

#[gpui::test]
fn the_plan_board_lists_plans_and_renders_a_card_detail(cx: &mut TestAppContext) {
    let rig = rig();
    let plans_dir = rig.runs().join("plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    std::fs::write(
        plans_dir.join("plan-test.json"),
        r#"{
          "version": 1,
          "id": "plan-test",
          "name": "Login con JWT",
          "goal": "Agregar login con JWT al API",
          "project": "C:/p",
          "status": "running",
          "created_at": "2026-12-07T15:30:12Z",
          "budget_tokens": 100000,
          "used_tokens": 4000,
          "cost_usd": 0.2,
          "tasks": [
            {
              "id": "diseno",
              "profile": "Arquitecto",
              "agent": "claude",
              "model": "opus",
              "goal": "Diseña la interfaz",
              "state": "done",
              "attempts": [{
                "run_id": "2", "status": "ok", "tokens": 2000, "cost_usd": 0.1,
                "checks": [{"cmd": "cargo check", "ok": true, "exit_code": 0,
                            "secs": 1.5, "output_tail": "ok"}]
              }],
              "summary": "Tipos definidos",
              "lessons": ["Reusar el módulo auth"]
            },
            {
              "id": "api",
              "profile": "Backend",
              "agent": "codex",
              "goal": "Implementa el endpoint",
              "depends": ["diseno"],
              "state": "pending",
              "attempts": []
            }
          ],
          "diff_stat": {"files": 1, "added": 5, "removed": 0}
        }"#,
    )
    .unwrap();

    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.plans_loaded());
        assert_eq!(m.plans().len(), 1);
        assert_eq!(m.plans()[0].name, "Login con JWT");
    });

    let (view, vcx) = open_view(cx, &m);
    view.update(vcx, |v, cx| v.set_mode(MapMode::Plans, cx));
    vcx.run_until_parked();
    for _ in 0..3 {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }
    view.update(vcx, |v, cx| {
        v.selected_task = Some("diseno".to_string());
        cx.notify();
    });
    for _ in 0..3 {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }
    // the empty folder takes the explanatory state, not the board
    assert!(
        testing::bounds_of(vcx, "agentmap-plan-board").is_some(),
        "the plan board must be on screen"
    );
}

// ---------------------------------------------------------------------------------------------
// Claude sub-agents
// ---------------------------------------------------------------------------------------------

/// A thread with one running sub-agent that is reading a file.
fn running_subagents() -> Vec<chat_core::SubAgentNode> {
    let mut s = chat_core::SubAgents::default();
    s.task_call(
        "toolu_a",
        &serde_json::json!({"description": "Revisar el parser", "prompt": "Lee src/parser.rs",
            "subagent_type": "Explore", "model": "sonnet"}),
        None,
        store::now_ms() - 5_000,
    );
    s.apply(
        "toolu_a",
        agents_driver::SubAgentEvent::ToolCall {
            id: "r1".into(),
            kind: agents_driver::ToolKind::Read,
            name: "Read".into(),
            title: "src/parser.rs".into(),
            input_json: serde_json::json!({}),
        },
        store::now_ms() - 4_000,
    );
    s.nodes().to_vec()
}

#[gpui::test]
fn claude_subagents_appear_under_their_chat_and_follow_its_updates(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    let key = NodeKey::SubAgent {
        thread: ThreadId(1),
        id: "toolu_a".into(),
    };
    cx.read_entity(&m, |m, _| assert!(m.forest().index_of(&key).is_none()));

    // the chat spawns a sub-agent and says so in its update stream
    rig.source.subs.lock().unwrap().insert(1, running_subagents());
    let _ = rig.updates.unbounded_send(ThreadUpdate {
        thread_id: ThreadId(1),
        revision: 1,
        status: ThreadStatus::Working,
        changed: Changed {
            subagents: true,
            ..Changed::default()
        },
    });
    settle(cx);
    cx.executor().advance_clock(CHAT_DEBOUNCE * 2);
    settle(cx);
    cx.read_entity(&m, |m, _| {
        let f = m.forest();
        let ix = f.index_of(&key).expect("sub-agent node");
        let root = f.index_of(&NodeKey::Thread(ThreadId(1))).unwrap();
        assert_eq!(f.nodes[ix].parent, Some(root));
        assert_eq!(f.nodes[ix].title, "Revisar el parser");
        // the row says what it is doing, and the live clock runs (it has something to move)
        assert_eq!(m.live_text(&key).as_deref(), Some("Leyendo src/parser.rs"));
        assert!(m.has_live_lines());
        assert!(m.live_timer_armed());
    });

    // it ends: no line, and (the other runs aside) the clock has nothing of it to move
    let mut done = running_subagents();
    let mut s = chat_core::SubAgents::default();
    s.task_call("toolu_a", &serde_json::json!({"description": "Revisar el parser"}), None, 0);
    s.task_result("toolu_a", true, "listo", 10);
    done.clear();
    done.extend(s.nodes().iter().cloned());
    rig.source.subs.lock().unwrap().insert(1, done);
    m.update(cx, |m, cx| m.refresh(cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert_eq!(m.live_text(&key), None);
        let ix = m.forest().index_of(&key).unwrap();
        assert!(!m.forest().nodes[ix].status.is_active());
    });
}

#[gpui::test]
fn the_subagent_inspector_paints_and_the_prompt_is_collapsible(cx: &mut TestAppContext) {
    let rig = rig();
    rig.source.subs.lock().unwrap().insert(1, running_subagents());
    let m = model(cx, &rig);
    let (view, vcx) = open_view(cx, &m);
    m.update(vcx, |m, cx| m.refresh(cx));
    vcx.run_until_parked();
    let key = NodeKey::SubAgent {
        thread: ThreadId(1),
        id: "toolu_a".into(),
    };
    assert!(testing::bounds_of(vcx, "agentmap-row-sub-1-toolu_a").is_some(), "row painted");
    view.update(vcx, |v, cx| v.select(Some(key), cx));
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-subagent-body").is_some());
    // the prompt starts collapsed and opens with its button
    assert!(testing::bounds_of(vcx, "agentmap-subagent-prompt-text").is_none());
    view.update(vcx, |v, cx| {
        v.sub_prompt_open = true;
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "agentmap-subagent-prompt-text").is_some());
}

fn session_row(started_ms: i64, ended_ms: Option<i64>) -> ExternalProc {
    ExternalProc {
        agent: "opencode".into(),
        pid: 0,
        cmdline_redacted: String::new(),
        cwd: Some(PathBuf::from("C:/p")),
        model: None,
        effort: None,
        started_ms,
        ended_ms,
        exit_code: None,
        cpu_pct: None,
        rss_bytes: 0,
    }
}

#[gpui::test]
fn a_running_session_without_a_process_stays_live_and_cannot_be_stopped(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    let parent = NodeKey::Thread(ThreadId(1));
    let session = session_row(4_000, None);
    let proc = make_ext(4242, 5_000, "opencode run x");
    m.update(cx, |m, cx| {
        m.set_external_history(parent.clone(), vec![session.clone()], cx);
        m.set_external_at(parent.clone(), vec![proc.clone()], 5_500, cx);
        // the next process sample no longer has the process
        m.set_external_at(parent.clone(), Vec::new(), 6_000, cx);
    });
    settle(cx);
    let node = cx.read_entity(&m, |m, _| {
        let f = m.forest();
        f.nodes[f.index_of(&session.key()).expect("on the map")].clone()
    });
    assert_eq!(node.status, NodeStatus::Running);
    let av = available(&node);
    assert!(!av.stop_external && !av.open_in_processes);

    m.update(cx, |m, cx| m.remove_external(&parent, &proc.key(), cx));
    settle(cx);
    cx.read_entity(&m, |m, _| {
        assert!(m.forest().index_of(&proc.key()).is_none());
        assert!(m.forest().index_of(&session.key()).is_some());
    });
}

#[gpui::test]
fn the_activity_of_a_session_node_is_what_the_host_read(cx: &mut TestAppContext) {
    let rig = rig();
    let m = model(cx, &rig);
    m.update(cx, |m, cx| m.attach(cx));
    settle(cx);
    let session = session_row(4_000, None);
    let key = session.key();
    m.update(cx, |m, cx| {
        m.set_external_history(NodeKey::Thread(ThreadId(1)), vec![session], cx)
    });
    settle(cx);
    let meta = ExternalMeta {
        title: Some("oc-tarea".into()),
        session_id: Some("ses_1".into()),
        ..ExternalMeta::default()
    };
    m.update(cx, |m, cx| {
        m.set_external_meta(key.clone(), meta, cx);
        m.select(Some(key.clone()), cx);
    });
    assert_eq!(
        cx.read_entity(&m, |m, _| m.watched_session()),
        None,
        "only the Activity tab reads the session"
    );
    m.update(cx, |m, cx| m.set_inspector_tab(InspectorTab::Activity, cx));
    assert_eq!(
        cx.read_entity(&m, |m, _| m.watched_session()),
        Some((key.clone(), "ses_1".to_string()))
    );
    assert!(!cx.read_entity(&m, |m, _| m.activity_loaded(&key)));

    let events = vec![
        ActivityEvent::new(
            "p",
            1,
            ActivityKind::Prompt {
                text: "el encargo".into(),
            },
        ),
        ActivityEvent::new(
            "t",
            2,
            ActivityKind::Message {
                text: "listo".into(),
                streaming: false,
            },
        ),
    ];
    m.update(cx, |m, cx| {
        m.set_external_activity(key.clone(), events.clone(), cx)
    });
    let feed = cx
        .read_entity(&m, |m, _| m.activity_feed(&key))
        .expect("a feed");
    assert!(cx.read_entity(&m, |m, _| m.activity_loaded(&key)));
    assert_eq!(feed.events.len(), 2);
    assert!(feed.active && !feed.external);
    assert_eq!(feed.visible(ActivityFilter::Messages).len(), 2);

    // a reload of the forest keeps it
    m.update(cx, |m, cx| m.refresh(cx));
    settle(cx);
    assert_eq!(
        cx.read_entity(&m, |m, _| m.activity_feed(&key).map(|f| f.events.len())),
        Some(2)
    );
    m.update(cx, |m, cx| m.detach(cx));
    assert_eq!(cx.read_entity(&m, |m, _| m.watched_session()), None);
}
