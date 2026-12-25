#![allow(clippy::unwrap_used, clippy::expect_used)]
//! chat_core end to end with scripted agents: recorded fixtures replayed through a fake driver
//! into `ThreadState`, persistence, worktrees, checkpoints, handoff and deletion. No real model
//! is ever called.

mod common;

use std::sync::Arc;
use std::time::Duration;

use agents_driver::{AgentEvent, AgentKind, AgentStatus, PermissionMode, TaskState, ToolKind};
use chat_core::{
    ApprovalDecision, ApprovalState, Block, ChatDb, ChatError, ChatStore, CostSource, DeleteOptions,
    Role, ThreadFilter, ThreadGroup, ThreadSpec, ThreadStatus, ToolStatus,
};
use common::*;
use serde_json::json;

const T: Duration = Duration::from_secs(10);

fn spec(project: &std::path::Path, agent: AgentKind) -> ThreadSpec {
    ThreadSpec::new(project, agent)
}

fn done_script() -> Arc<FakeFactory> {
    FakeFactory::new(|_, _| {
        vec![
            AgentEvent::Status(AgentStatus::Working),
            AgentEvent::Text {
                text: "ok".into(),
                delta: false,
            },
            AgentEvent::Status(AgentStatus::Done),
        ]
    })
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

#[test]
fn claude_basic_fixture_into_state_hooks_and_db() {
    let dir = tempfile::tempdir().unwrap();
    let events = claude_events("claude_basic.jsonl");
    let factory = FakeFactory::new(move |_, _| events.clone());
    let hooks = Arc::new(FakeHooks::default());
    let store = store_at(dir.path(), &factory, Some(hooks.clone()));
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();

    rt.send("Reply ok", vec![]).unwrap();
    assert!(
        rt.wait_for(T, |s| s.status == ThreadStatus::Done),
        "turn did not finish"
    );

    rt.with_state(|s| {
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[0].role, Role::User);
        let a = &s.messages[1];
        assert_eq!(
            (a.role, a.plain_text().as_str(), a.streaming),
            (Role::Assistant, "ok", false)
        );
        let u = a.usage.unwrap();
        assert_eq!(
            (u.input, u.output, u.cache_create, u.cache_read),
            (2, 4, 52063, 0)
        );
        let c = a.cost.unwrap();
        assert_eq!(c.source, CostSource::Reported);
        assert!((c.usd - 0.2084219).abs() < 1e-9);
        assert!(s.usage.cost_is_exact() && (s.usage.cost_usd() - 0.2084219).abs() < 1e-9);
        assert_eq!(s.usage.tokens(), 2 + 4 + 52063);
        let ctx = s.context.unwrap();
        assert_eq!(ctx.window_tokens, 1_000_000);
        assert!((ctx.percent - 5.2069).abs() < 0.01, "{}", ctx.percent);
        assert!(s
            .rate_limits
            .iter()
            .any(|w| w.name == "five_hour" && w.used_percent == 31.0));
        assert_eq!(
            s.session_id.as_deref(),
            Some("00000000-0000-4000-8000-000000000001")
        );
        assert_eq!(s.model.as_deref(), Some("claude-haiku-5-5"));
    });
    // Title derived from the first message.
    assert_eq!(rt.record().display_title(), "Reply ok");

    // Process ownership: one owner per thread, the agent pid registered under it.
    assert_eq!(hooks.opened.lock().len(), 1);
    assert_eq!(hooks.opened.lock()[0].1.agent, "claude");
    assert_eq!(
        factory.rec.lock().spawns[0].2,
        Some(777),
        "job handle passed to the spawner"
    );
    assert_eq!(*hooks.roots.lock(), vec![(rec.id, 4242)]);

    rt.close();
    assert_eq!(*hooks.closed.lock(), vec![rec.id]);
    assert!(rt.send("again", vec![]).is_err());
    drop(store);

    // Reopen from disk: same conversation, same totals, resume id used on the next send.
    let store = store_at(dir.path(), &factory, None);
    let rt = store.open(rec.id).unwrap();
    rt.with_state(|s| {
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[1].plain_text(), "ok");
        assert!((s.usage.cost_usd() - 0.2084219).abs() < 1e-9);
        assert_eq!(s.status, ThreadStatus::Done);
        assert_eq!(
            s.session_id.as_deref(),
            Some("00000000-0000-4000-8000-000000000001")
        );
    });
    rt.send("second", vec![]).unwrap();
    factory.wait("second spawn", |r| r.spawns.len() == 2);
    assert_eq!(
        factory.rec.lock().spawns[1].1.resume_session.as_deref(),
        Some("00000000-0000-4000-8000-000000000001")
    );
    rt.close();
}

#[test]
fn claude_tools_fixture_groups_plan_and_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let all = claude_events("claude_tools_synthetic.jsonl");
    let wait_idx = all
        .iter()
        .position(|e| matches!(e, AgentEvent::Status(AgentStatus::WaitingForInput)))
        .unwrap();
    let (head, tail) = (all[..=wait_idx].to_vec(), all[wait_idx + 1..].to_vec());
    let factory = FakeFactory::new(move |_, _| head.clone());
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("do things", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::WaitingForInput));

    rt.with_state(|s| {
        // text deltas merged, then the complete text, thinking, tools in order
        let a = s.open_message().expect("turn still open");
        let kinds: Vec<String> = a
            .blocks
            .iter()
            .map(|b| match b {
                Block::Text { text } => format!("text:{text}"),
                Block::Thinking(t) => format!("thinking:{}:{}", t.text, t.collapsed),
                Block::Explored(g) => g.label(),
                Block::Command(r) => format!("command:{}:{:?}", r.title, r.status),
                Block::Tool(r) => format!("tool:{}", r.title),
                Block::Approval(a) => format!("approval:{}:{:?}", a.tool, a.state),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "text:Hello",
                "thinking:hmm:true",
                "text:Done.",
                "Explored · 1 file",
                "command:cargo build:Failed",
                // The checklist tool call is kept (the chat renders it as a task card).
                "tool:TodoWrite",
                "approval:Bash:Pending",
            ]
        );
        // checklist
        let plan = s.plan.as_ref().unwrap();
        assert_eq!(plan.progress(), (1, 3));
        assert_eq!(plan.items[1].state, TaskState::InProgress);
        // approvals
        let pending = s.pending_approvals();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            (pending[0].request_id.as_str(), pending[0].detail.as_str()),
            ("req_1", "rm -rf build")
        );
    });

    // Unknown approvals are rejected; the real one is forwarded with its decision.
    assert!(matches!(
        rt.approve("nope", ApprovalDecision::Allow),
        Err(ChatError::NotFound(_))
    ));
    assert!(matches!(
        rt.reject_with_message("nope", "no"),
        Err(ChatError::NotFound(_))
    ));
    rt.approve("req_1", ApprovalDecision::Always).unwrap();
    factory.wait("approval forwarded", |r| r.approvals.len() == 1);
    assert_eq!(
        factory.rec.lock().approvals[0],
        ("req_1".to_string(), ApprovalDecision::Always)
    );
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working
        && s.pending_approvals().is_empty()));

    // "Always" is remembered: the next request for the same tool is answered without the user.
    factory.push(vec![AgentEvent::ApprovalRequest {
        id: "req_2".into(),
        tool: "Bash".into(),
        detail: "ls".into(),
    }]);
    factory.wait("auto approval", |r| r.approvals.len() == 2);
    assert_eq!(
        factory.rec.lock().approvals[1],
        ("req_2".to_string(), ApprovalDecision::Always)
    );

    // The turn ends with the recorded error.
    factory.push(tail);
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Error));
    rt.with_state(|s| {
        assert_eq!(s.error.as_deref(), Some("boom"));
        let a = s.last_assistant().unwrap();
        let states: Vec<_> = a
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Approval(x) => Some((x.request_id.clone(), x.state)),
                _ => None,
            })
            .collect();
        assert!(states.contains(&("req_1".to_string(), ApprovalState::AlwaysAllowed)));
        // answered "always" for req_2 as well (auto) and the rest is final
        assert!(!states.iter().any(|(_, st)| *st == ApprovalState::Pending));
    });
    rt.close();

    // Persistence: tool runs and approvals landed in the database.
    store.flush().unwrap();
    let db = ChatDb::open(store.db_path()).unwrap();
    let runs = db.load_tool_runs(rec.id).unwrap();
    let kinds: Vec<_> = runs.iter().map(|r| (r.kind.as_str(), r.ok)).collect();
    assert_eq!(
        kinds,
        [
            ("read", Some(true)),
            ("command", Some(false)),
            ("other:TodoWrite", None),
        ]
    );
    let ap = db.load_approvals(rec.id).unwrap();
    assert_eq!(ap[0].request_id, "req_1");
    assert_eq!(ap[0].decision.as_deref(), Some("always"));
    assert!(db
        .load_plan(rec.id)
        .unwrap()
        .unwrap()
        .contains("Write tests"));
}

#[test]
fn codex_fixture_replay() {
    let dir = tempfile::tempdir().unwrap();
    let events = codex_events("codex_basic.jsonl");
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Text { .. })),
        "replay produced no text"
    );
    let factory = FakeFactory::new(move |_, _| events.clone());
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::Codex))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("Reply with exactly: ok", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    rt.with_state(|s| {
        assert_eq!(s.last_assistant().unwrap().plain_text(), "ok");
        assert_eq!((s.usage.input, s.usage.output), (19702, 5));
        let ctx = s.context.unwrap();
        assert_eq!(ctx.window_tokens, 258_400);
        assert!((ctx.percent - 7.627).abs() < 0.01, "{}", ctx.percent);
        assert_eq!(s.rate_limits[0].name, "primary");
        assert_eq!(s.rate_limits[0].used_percent, 12.0);
        assert!(s.session_id.as_deref().unwrap().starts_with("01a1fa88"));
        // Codex reports no cost: never presented as reported
        assert!(s.usage.cost_reported_usd == 0.0);
    });
    rt.close();
}

#[test]
fn opencode_handshake_and_acp_tool_calls_group() {
    let dir = tempfile::tempdir().unwrap();
    let mut events = opencode_handshake_events();
    assert!(
        matches!(&events[0], AgentEvent::SessionStarted { session_id, .. } if session_id.starts_with("ses_e048"))
    );
    let call = |id: &str, kind: &str, title: &str| AgentEvent::ToolCall {
        id: id.into(),
        kind: agents_driver::acp::tool_kind(kind),
        title: title.into(),
        input_json: json!({ "path": "x" }),
    };
    let res = |id: &str| AgentEvent::ToolResult {
        id: id.into(),
        ok: true,
        summary: "done".into(),
    };
    events.extend([
        AgentEvent::Status(AgentStatus::Working),
        call("t1", "other", "list"),
        res("t1"),
        call("t2", "search", "grep foo"),
        res("t2"),
        call("t3", "search", "glob *.rs"),
        res("t3"),
        call("t4", "read", "src/lib.rs"),
        res("t4"),
        call("t5", "execute", "cargo test"),
        AgentEvent::Usage {
            input: 10,
            output: 5,
            cache_create: 0,
            cache_read: 0,
            cost_usd: Some(0.25),
            context_window: Some(200_000),
        },
        AgentEvent::Status(AgentStatus::Done),
    ]);
    let factory = FakeFactory::new(move |_, _| events.clone());
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::OpenCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("explore", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    rt.with_state(|s| {
        let a = s.last_assistant().unwrap();
        let Block::Explored(g) = &a.blocks[0] else {
            panic!("expected an explore group first")
        };
        assert_eq!(g.label(), "Explored · 1 list · 2 searches · 1 file");
        let Block::Command(c) = &a.blocks[1] else {
            panic!("expected a command row")
        };
        // announced but never answered: cancelled when the turn ended
        assert_eq!(
            (c.title.as_str(), c.status),
            ("cargo test", ToolStatus::Cancelled)
        );
        assert_eq!(a.cost.unwrap().source, CostSource::Reported);
        assert_eq!(s.model.as_deref(), Some("opencode/big-pickle"));
    });
    assert_eq!(
        rt.record().agent_session_id.as_deref(),
        Some("ses_e048338a7ffeMneVXo2TD5D85l")
    );
    rt.close();
}

// ---------------------------------------------------------------------------
// Persistence, listing, grouping
// ---------------------------------------------------------------------------

#[test]
fn list_filter_group_rename_archive() {
    let dir = tempfile::tempdir().unwrap();
    let proj_a = dir.path().join("a");
    let proj_b = dir.path().join("b");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();
    // `t_work` stays Working (no Done), `t_done` finishes
    let factory = FakeFactory::new(|_, text| {
        if text.contains("work") {
            vec![AgentEvent::Status(AgentStatus::Working)]
        } else {
            vec![
                AgentEvent::Text {
                    text: "ok".into(),
                    delta: false,
                },
                AgentEvent::Status(AgentStatus::Done),
            ]
        }
    });
    let store = store_at(dir.path(), &factory, None);
    let mut s = spec(&proj_a, AgentKind::ClaudeCode);
    s.title = Some("Trabajo en curso".into());
    let t_work = store.create_thread(s).unwrap();
    let mut s = spec(&proj_a, AgentKind::Codex);
    s.title = Some("Terminado".into());
    let t_done = store.create_thread(s).unwrap();
    let t_other = store
        .create_thread(spec(&proj_b, AgentKind::OpenCode))
        .unwrap();
    assert_eq!(t_other.display_title(), "Nuevo hilo");

    let rw = store.open(t_work.id).unwrap();
    rw.send("work please", vec![]).unwrap();
    assert!(rw.wait_for(T, |s| s.status == ThreadStatus::Working));
    let rd = store.open(t_done.id).unwrap();
    rd.send("finish", vec![]).unwrap();
    assert!(rd.wait_for(T, |s| s.status == ThreadStatus::Done));

    // live statuses overlay the database
    let all = store.list_threads(&ThreadFilter::default()).unwrap();
    assert_eq!(all.len(), 3);
    let groups = store.grouped_threads(&ThreadFilter::default()).unwrap();
    assert_eq!(
        groups.working.iter().map(|t| t.id).collect::<Vec<_>>(),
        [t_work.id]
    );
    assert!(groups.waiting.is_empty());
    assert_eq!(groups.settled.len(), 2);
    assert_eq!(groups.busy_count(), 1);

    let in_a = store
        .list_threads(&ThreadFilter {
            project: Some(proj_a),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(in_a.len(), 2);
    let only_done = store
        .list_threads(&ThreadFilter {
            status: Some(ThreadStatus::Done),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        only_done.iter().map(|t| t.id).collect::<Vec<_>>(),
        [t_done.id]
    );
    let settled = store
        .list_threads(&ThreadFilter {
            group: Some(ThreadGroup::Settled),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(settled.len(), 2);

    // rename + archive
    store.rename_thread(t_other.id, "Otro proyecto").unwrap();
    store.archive_thread(t_done.id, true).unwrap();
    assert_eq!(
        store.list_threads(&ThreadFilter::default()).unwrap().len(),
        2
    );
    let archived = store
        .list_threads(&ThreadFilter {
            archived: chat_core::Archived::Only,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        archived.iter().map(|t| t.id).collect::<Vec<_>>(),
        [t_done.id]
    );
    assert!(rd.is_closed(), "archiving stops the agent");
    assert_eq!(
        store.get_thread(t_other.id).unwrap().unwrap().title,
        "Otro proyecto"
    );

    let by_project =
        chat_core::group_by_project(&store.list_threads(&ThreadFilter::default()).unwrap());
    assert_eq!(by_project.len(), 2);

    // a thread left busy by a dead process is idle after a restart
    store.shutdown();
    drop(store);
    let store = store_at(dir.path(), &factory, None);
    let back = store.get_thread(t_work.id).unwrap().unwrap();
    assert_eq!(back.status, ThreadStatus::Idle);
}

#[test]
fn secrets_are_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let factory = FakeFactory::new(move |_, _| {
        vec![
            AgentEvent::ToolCall {
                id: "c".into(),
                kind: ToolKind::Command,
                title: "env".into(),
                input_json: json!({ "command": format!("echo {secret}") }),
            },
            AgentEvent::Status(AgentStatus::Done),
        ]
    });
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send(format!("my token is {secret}"), vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    rt.with_state(|s| {
        assert!(
            s.messages[0].plain_text().contains(secret),
            "memory keeps the real text"
        )
    });
    rt.close();
    store.flush().unwrap();
    let db = ChatDb::open(store.db_path()).unwrap();
    for m in db.load_messages(rec.id).unwrap() {
        assert!(!m.content_json.contains(secret));
    }
    for r in db.load_tool_runs(rec.id).unwrap() {
        assert!(!r.input_json.contains(secret));
    }
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

#[test]
fn spawn_failure_is_reported_and_recoverable() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    factory
        .fail_spawn
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("hola", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Error));
    rt.with_state(|s| {
        assert!(s.error.as_deref().unwrap().contains("No se encontró"));
        assert_eq!(s.messages.last().unwrap().role, Role::System);
    });
    factory
        .fail_spawn
        .store(false, std::sync::atomic::Ordering::SeqCst);
    rt.send("otra vez", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    rt.close();
}

#[test]
fn interrupt_reaches_the_driver() {
    let dir = tempfile::tempdir().unwrap();
    let factory = FakeFactory::new(|_, _| vec![AgentEvent::Status(AgentStatus::Working)]);
    *factory.on_interrupt.lock() = vec![AgentEvent::Status(AgentStatus::Done)];
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("long task", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working));
    rt.interrupt().unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    assert_eq!(factory.rec.lock().interrupts, 1);
    rt.close();
}

#[test]
fn attachments_are_appended_to_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    let file = dir.path().join("spec.md");
    rt.send("lee esto", vec![file.clone()]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    let sent = factory.sent();
    assert!(sent[0].starts_with("lee esto") && sent[0].contains(&file.display().to_string()));
    rt.with_state(|s| {
        assert_eq!(
            s.messages[0].plain_text(),
            "lee esto",
            "the bubble shows only what the user typed"
        );
        assert_eq!(s.messages[0].attachments, vec![file.clone()]);
    });
    assert!(rt.send("  ", vec![]).is_err());
    rt.close();
}

#[test]
fn next_context_goes_in_front_of_one_prompt_and_stays_out_of_the_bubble() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.set_next_context("<user_preferences>\n- tabs\n</user_preferences>");
    rt.send("hola", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    rt.send("otra", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.messages.len() >= 4 && s.status == ThreadStatus::Done));
    let sent = factory.sent();
    assert_eq!(
        sent[0],
        "<user_preferences>\n- tabs\n</user_preferences>\n\nhola"
    );
    assert_eq!(sent[1], "otra", "the context is used once");
    rt.with_state(|s| assert_eq!(s.messages[0].plain_text(), "hola"));
    rt.close();
}

#[test]
fn updates_are_coalesced() {
    let dir = tempfile::tempdir().unwrap();
    let factory = FakeFactory::new(|_, _| {
        let mut ev = vec![AgentEvent::Status(AgentStatus::Working)];
        ev.extend((0..500).map(|i| AgentEvent::Text {
            text: format!("{i} "),
            delta: true,
        }));
        ev.push(AgentEvent::Status(AgentStatus::Done));
        ev
    });
    let store = store_at(dir.path(), &factory, None);
    let mut rx = store.updates();
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("go", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    rt.close();
    let mut updates = Vec::new();
    while let Ok(u) = rx.try_recv() {
        if u.thread_id == rec.id {
            updates.push(u);
        }
    }
    assert!(!updates.is_empty());
    assert!(
        updates.len() < 25,
        "{} updates for 500 deltas",
        updates.len()
    );
    assert_eq!(updates.last().unwrap().status, ThreadStatus::Done);
}

// ---------------------------------------------------------------------------
// Worktrees, checkpoints, handoff, delete
// ---------------------------------------------------------------------------

#[test]
fn worktree_thread_runs_in_its_own_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "my repo");
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);

    let mut s = spec(&repo, AgentKind::ClaudeCode);
    s.title = Some("Arregla el parser".into());
    s.use_worktree = true;
    let rec = store.create_thread(s.clone()).unwrap();
    let wt = rec.worktree_path.clone().expect("worktree path");
    assert!(wt.is_dir());
    assert!(
        same_dir(
            &wt,
            &dir.path()
                .join("my repo.worktrees")
                .join("arregla-el-parser")
        ),
        "{wt:?}"
    );
    assert!(
        git(&repo, &["branch", "--list", "selachi/arregla-el-parser"])
            .contains("selachi/arregla-el-parser")
    );
    assert_eq!(rec.cwd(), wt.as_path());

    // a second thread with the same title gets another name
    let rec2 = store.create_thread(s).unwrap();
    assert!(rec2.worktree_path.unwrap().ends_with("arregla-el-parser-2"));

    // the agent starts inside the worktree
    let rt = store.open(rec.id).unwrap();
    rt.send("go", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    assert_eq!(factory.rec.lock().spawns[0].1.cwd, wt);
    rt.close();

    // not a repo -> clear error, nothing created
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let mut s = spec(&plain, AgentKind::ClaudeCode);
    s.use_worktree = true;
    assert!(matches!(
        store.create_thread(s),
        Err(ChatError::NotAGitRepo(_))
    ));
    assert_eq!(
        store.list_threads(&ThreadFilter::default()).unwrap().len(),
        2
    );
}

#[test]
fn checkpoint_before_each_turn_in_full_and_accept_edits_only() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);

    let mk = |mode: PermissionMode, flag: bool| {
        let mut s = spec(&repo, AgentKind::ClaudeCode);
        s.permission = mode;
        s.checkpoint_before_turn = flag;
        store.create_thread(s).unwrap()
    };
    let turn = |rec: &chat_core::ThreadRecord, text: &str, n: usize| {
        let rt = store.open(rec.id).unwrap();
        rt.send(text, vec![]).unwrap();
        assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done
            && s.messages.len() == n * 2));
        rt
    };
    let count = || {
        git_svc::Repo::discover(&repo)
            .unwrap()
            .unwrap()
            .checkpoints()
            .unwrap()
            .len()
    };

    // read-only and ask: none; flag off: none
    turn(&mk(PermissionMode::ReadOnly, true), "a", 1);
    turn(&mk(PermissionMode::Ask, true), "a", 1);
    turn(&mk(PermissionMode::Full, false), "a", 1);
    assert_eq!(count(), 0);

    // full: one checkpoint per turn, labelled with the turn number, linked from the user message
    std::fs::write(repo.join("a.txt"), "changed\n").unwrap();
    let rec = mk(PermissionMode::Full, true);
    let rt = turn(&rec, "first", 1);
    assert_eq!(count(), 1);
    let rt2 = turn(&rec, "second", 2);
    assert_eq!(count(), 2);
    let cps = git_svc::Repo::discover(&repo)
        .unwrap()
        .unwrap()
        .checkpoints()
        .unwrap();
    let labels: Vec<_> = cps.iter().map(|c| c.label.as_str()).collect();
    assert!(
        labels.contains(&"antes del turno 1") && labels.contains(&"antes del turno 2"),
        "{labels:?}"
    );
    rt2.with_state(|s| {
        let refs: Vec<_> = s
            .messages
            .iter()
            .filter_map(|m| m.checkpoint.as_ref())
            .map(|c| c.label.clone())
            .collect();
        assert_eq!(refs, ["antes del turno 1", "antes del turno 2"]);
    });
    drop(rt);

    // accept-edits too
    turn(&mk(PermissionMode::AcceptEdits, true), "x", 1);
    assert_eq!(count(), 3);

    // not a git repo: the turn runs, silently without a checkpoint
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let mut s = spec(&plain, AgentKind::ClaudeCode);
    s.permission = PermissionMode::Full;
    s.checkpoint_before_turn = true;
    let r = store.create_thread(s).unwrap();
    turn(&r, "hi", 1);
}

#[test]
fn switching_agent_sends_a_spanish_handoff_and_resumes_on_model_change() {
    let dir = tempfile::tempdir().unwrap();
    let factory = FakeFactory::new(|n, _| {
        if n == 0 {
            vec![
                AgentEvent::SessionStarted {
                    session_id: "sess-1".into(),
                    model: Some("claude-sonnet-5-5".into()),
                },
                AgentEvent::Status(AgentStatus::Working),
                AgentEvent::ToolCall {
                    id: "e1".into(),
                    kind: ToolKind::Edit,
                    title: "src/parser.rs".into(),
                    input_json: json!({ "file_path": "src/parser.rs", "old_string": "a", "new_string": "b" }),
                },
                AgentEvent::ToolResult {
                    id: "e1".into(),
                    ok: true,
                    summary: "edited".into(),
                },
                AgentEvent::Plan {
                    tasks: vec![
                        ("Arreglar parser".into(), TaskState::Done),
                        ("Escribir tests".into(), TaskState::InProgress),
                        ("Publicar".into(), TaskState::Pending),
                    ],
                },
                AgentEvent::Text {
                    text: "listo".into(),
                    delta: false,
                },
                AgentEvent::Status(AgentStatus::Done),
            ]
        } else {
            vec![
                AgentEvent::Status(AgentStatus::Working),
                AgentEvent::Status(AgentStatus::Done),
            ]
        }
    });
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("Arregla el parser", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));

    // preview == what is sent
    let preview = rt
        .handoff_preview(&AgentKind::Codex, Some("gpt-6"))
        .unwrap()
        .unwrap();
    assert!(preview.starts_with(
        "Traspaso de hilo: hasta ahora trabajaba Claude Code; ahora continúas tú (Codex · gpt-6)."
    ));

    rt.switch_agent_or_model(AgentKind::Codex, Some("gpt-6".into()))
        .unwrap();
    factory.wait("handoff delivered", |r| r.sent.len() == 2);
    assert!(
        rt.wait_for(T, |s| s.status == ThreadStatus::Done),
        "handoff turn finished"
    );
    let (spawns, shutdowns) = {
        let r = factory.rec.lock();
        (r.spawns.clone(), r.shutdowns)
    };
    assert_eq!(spawns.len(), 2);
    assert_eq!(spawns[1].0, AgentKind::Codex);
    assert_eq!(spawns[1].1.model.as_deref(), Some("gpt-6"));
    assert_eq!(
        spawns[1].1.resume_session, None,
        "a different agent cannot resume the old session"
    );
    assert_eq!(shutdowns, 1, "the old driver was shut down");
    let handoff = factory.sent()[1].clone();
    assert_eq!(handoff, preview);
    assert!(handoff.contains("> Arregla el parser"));
    assert!(handoff.contains("- src/parser.rs"));
    assert!(
        handoff.contains("- [en curso] Escribir tests")
            && handoff.contains("- [pendiente] Publicar")
    );
    assert!(
        !handoff.contains("] Arreglar parser"),
        "done items are not repeated"
    );

    // metadata persisted, system notes in the conversation, no error from the dying old process
    let r = rt.record();
    assert_eq!(
        (
            r.agent.clone(),
            r.model.as_deref(),
            r.agent_session_id.clone()
        ),
        (AgentKind::Codex, Some("gpt-6"), None)
    );
    rt.with_state(|s| {
        assert_ne!(s.status, ThreadStatus::Error);
        let notes: Vec<String> = s
            .messages
            .iter()
            .filter(|m| m.role == Role::System)
            .map(|m| m.plain_text())
            .collect();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0], "Cambiado a Codex · gpt-6");
        assert!(notes[1].starts_with("Traspaso enviado:"));
    });
    store.flush().unwrap();
    let db_rec = store.get_thread(rec.id).unwrap().unwrap();
    assert_eq!(db_rec.agent, AgentKind::Codex);

    // Same agent, other model: resume the session, no handoff message.
    factory.push(vec![AgentEvent::SessionStarted {
        session_id: "sess-codex".into(),
        model: None,
    }]);
    assert!(rt.wait_for(T, |s| s.session_id.as_deref() == Some("sess-codex")));
    let before = factory.sent().len();
    rt.switch_agent_or_model(AgentKind::Codex, Some("gpt-6-mini".into()))
        .unwrap();
    rt.send("sigue", vec![]).unwrap();
    factory.wait("third spawn", |r| {
        r.spawns.len() == 3 && r.sent.len() == before + 1
    });
    let third = factory.rec.lock().spawns[2].clone();
    assert_eq!(third.1.model.as_deref(), Some("gpt-6-mini"));
    assert_eq!(third.1.resume_session.as_deref(), Some("sess-codex"));
    assert_eq!(factory.sent().last().unwrap(), "sigue");
    rt.close();
}

#[test]
fn delete_preview_and_delete_with_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);

    let mut s = spec(&repo, AgentKind::ClaudeCode);
    s.title = Some("Rama de prueba".into());
    s.use_worktree = true;
    let rec = store.create_thread(s.clone()).unwrap();
    let wt = rec.worktree_path.clone().unwrap();

    // no worktree: nothing to preview
    let plain = store
        .create_thread(spec(&repo, AgentKind::ClaudeCode))
        .unwrap();
    let p = store.delete_preview(plain.id).unwrap();
    assert!(p.worktree.is_none());
    assert_eq!(p.message_count, 0);

    // clean worktree
    let p = store.delete_preview(rec.id).unwrap();
    let w = p.worktree.unwrap();
    assert!(same_dir(&w.path, &wt));
    assert_eq!((w.exists, w.dirty), (true, Some(false)));
    assert_eq!(w.branch.as_deref(), Some("selachi/rama-de-prueba"));

    // dirty worktree: warned, needs force
    std::fs::write(wt.join("new.txt"), "wip\n").unwrap();
    let w = store.delete_preview(rec.id).unwrap().worktree.unwrap();
    assert_eq!(w.dirty, Some(true));
    assert!(w.requires_confirmation);
    assert!(
        w.warnings.iter().any(|m| m.contains("uncommitted")),
        "{:?}",
        w.warnings
    );

    // deleting the thread without the worktree keeps the directory
    let rec_b = store.create_thread(s).unwrap();
    let wt_b = rec_b.worktree_path.clone().unwrap();
    let rep = store
        .delete_thread(rec_b.id, DeleteOptions::default())
        .unwrap();
    assert!(!rep.worktree_removed);
    assert!(wt_b.is_dir());
    assert!(store.get_thread(rec_b.id).unwrap().is_none());

    // removing a dirty worktree without force fails and keeps the thread
    assert!(store
        .delete_thread(
            rec.id,
            DeleteOptions {
                remove_worktree: true,
                force: false
            }
        )
        .is_err());
    assert!(store.get_thread(rec.id).unwrap().is_some());
    assert!(wt.is_dir());

    // with force: worktree gone, branch kept, history deleted
    let rep = store
        .delete_thread(
            rec.id,
            DeleteOptions {
                remove_worktree: true,
                force: true,
            },
        )
        .unwrap();
    assert!(rep.worktree_removed);
    assert_eq!(rep.branch_kept.as_deref(), Some("selachi/rama-de-prueba"));
    assert!(!wt.exists());
    assert!(git(&repo, &["branch", "--list", "selachi/rama-de-prueba"])
        .contains("selachi/rama-de-prueba"));
    assert!(store.get_thread(rec.id).unwrap().is_none());
    assert!(matches!(store.open(rec.id), Err(ChatError::NotFound(_))));
}

// ---------------------------------------------------------------------------
// Delegation lineage (PLAN section 20)
// ---------------------------------------------------------------------------

#[test]
fn delegation_links_children_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);

    let parent = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    assert_eq!(
        store.thread_link(parent.id).unwrap(),
        Some(chat_core::ThreadLink::default())
    );
    assert!(store
        .thread_link(chat_core::ThreadId(9999))
        .unwrap()
        .is_none());

    let mut child_spec = spec(dir.path(), AgentKind::Codex);
    child_spec.link = Some(chat_core::ThreadLink {
        parent_thread_id: Some(parent.id),
        parent_tab: Some("tab-7".into()),
        depth: 1,
        delegated_by: Some("cli".into()),
    });
    let child = store.create_thread(child_spec.clone()).unwrap();
    // A delegation started from a terminal: no parent thread, still delegated.
    child_spec.link = Some(chat_core::ThreadLink {
        parent_thread_id: None,
        parent_tab: None,
        depth: 1,
        delegated_by: Some("mcp".into()),
    });
    let orphan = store.create_thread(child_spec).unwrap();

    let kids = store.children(parent.id).unwrap();
    assert_eq!(
        kids.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![child.id]
    );
    let link = store.thread_link(child.id).unwrap().unwrap();
    assert_eq!(link.parent_thread_id, Some(parent.id));
    assert_eq!(
        (
            link.parent_tab.as_deref(),
            link.depth,
            link.delegated_by.as_deref()
        ),
        (Some("tab-7"), 1, Some("cli"))
    );

    let delegated = store.delegated_threads().unwrap();
    let ids: Vec<_> = delegated.iter().map(|(t, _)| t.id).collect();
    assert!(ids.contains(&child.id) && ids.contains(&orphan.id) && !ids.contains(&parent.id));
    store.flush().unwrap();
    drop(store);

    let store = store_at(dir.path(), &factory, None);
    assert_eq!(store.children(parent.id).unwrap().len(), 1);
    assert_eq!(
        store
            .thread_link(orphan.id)
            .unwrap()
            .unwrap()
            .delegated_by
            .as_deref(),
        Some("mcp")
    );

    // Deleting the parent keeps the child (the link is cleared, the depth stays).
    store
        .delete_thread(parent.id, DeleteOptions::default())
        .unwrap();
    let link = store.thread_link(child.id).unwrap().unwrap();
    assert_eq!((link.parent_thread_id, link.depth), (None, 1));
}

#[test]
fn schema_v3_migrates_an_existing_v2_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    // Build a v2 database by hand (what shipped before the delegation columns).
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads(id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT '', project_root TEXT NOT NULL, \
             worktree_path TEXT, agent_kind TEXT NOT NULL, model TEXT, permission_mode TEXT NOT NULL DEFAULT 'ask', \
             status TEXT NOT NULL DEFAULT 'idle', created INTEGER NOT NULL, updated INTEGER NOT NULL, \
             agent_session_id TEXT, archived INTEGER NOT NULL DEFAULT 0, checkpoint_before_turn INTEGER NOT NULL DEFAULT 0, \
             effort TEXT);\
             INSERT INTO threads(title, project_root, agent_kind, created, updated) VALUES ('viejo', 'C:/p', 'claude', 1, 1);\
             PRAGMA user_version = 2;",
        )
        .unwrap();
        // The remaining v1 tables are created by the migration only for fresh databases, so give the
        // old file the ones the store touches.
        conn.execute_batch(
            "CREATE TABLE messages(id INTEGER PRIMARY KEY, thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE, \
             seq INTEGER NOT NULL, role TEXT NOT NULL, created INTEGER NOT NULL, content_json TEXT NOT NULL, usage_json TEXT, \
             cost_usd REAL, cost_source TEXT, UNIQUE(thread_id, seq));",
        )
        .unwrap();
    }
    let db = ChatDb::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), chat_core::latest_version());
    let t = db.list_threads().unwrap();
    assert_eq!(t.len(), 1);
    let link = db.get_link(t[0].id).unwrap().unwrap();
    assert_eq!(
        (link.parent_thread_id, link.depth, link.delegated_by),
        (None, 0, None)
    );
}

#[test]
fn the_agent_process_of_a_chat_thread_knows_its_thread_permission_and_depth() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);
    let mut sp = spec(dir.path(), AgentKind::ClaudeCode);
    sp.permission = PermissionMode::Full;
    let rec = store.create_thread(sp).unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("hi", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    let env = factory.rec.lock().spawns[0].1.env.clone();
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(
        get("SELACHI_PARENT_THREAD"),
        Some(Some(rec.id.0.to_string()))
    );
    assert_eq!(
        get("SELACHI_PARENT_PERMISSION"),
        Some(Some("accept-edits".into())),
        "full is not delegable"
    );
    assert_eq!(get("SELACHI_DELEGATION_DEPTH"), Some(Some("0".into())));
    assert_eq!(get("SELACHI_PARENT_TAB"), Some(None));
    rt.close();
}

#[test]
fn a_policy_denial_reaches_the_state_and_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let factory = FakeFactory::new(|_, _| {
        vec![
            AgentEvent::Status(AgentStatus::Working),
            AgentEvent::PolicyDenied {
                tool: "bash".into(),
                command: "Remove-Item x".into(),
                reason: "solo lectura: no".into(),
                blocked: false,
            },
            AgentEvent::Status(AgentStatus::Done),
        ]
    });
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("go", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    rt.with_state(|s| {
        assert_eq!(s.policy_denied_total, 1);
        assert_eq!(s.policy_denials[0].command, "Remove-Item x");
    });
    rt.close();
}

// ---------------------------------------------------------------------------
// Commands, MCP, modes and exact context (the agent's own reports)
// ---------------------------------------------------------------------------

#[test]
fn agent_reports_fold_into_info_and_control_requests_reach_the_driver() {
    use agents_driver::{ContextReport, ControlRequest, PermissionMode};
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    // Nothing runs yet: no capability, so the request is refused instead of spawning a process.
    assert!(rt.control(ControlRequest::McpStatus).is_err());
    rt.send("hola", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    assert!(rt.caps().mcp);

    // The real Claude parser turns the synthetic init into the events the state folds.
    factory.push(common::claude_events("claude_commands_synthetic.jsonl"));
    assert!(rt.wait_for(T, |s| s.info.current_mode.is_some()
        && s.messages
            .iter()
            .any(|m| matches!(m.role, chat_core::Role::System))));
    rt.with_state(|s| {
        assert!(
            s.info.commands.iter().any(|c| c.name == "deploy"),
            "commands_changed replaces the list"
        );
        assert_eq!(s.info.mcp.as_ref().unwrap()[1].status, "failed");
        assert_eq!(s.info.current_mode.as_deref(), Some("default"));
        // `/cost` printed something: it is in the transcript as a system message
        assert!(s
            .messages
            .iter()
            .any(|m| matches!(m.role, chat_core::Role::System)));
    });

    // Exact context usage replaces the approximation.
    *factory.on_control.lock() = vec![AgentEvent::Context(ContextReport {
        used: 100_000,
        max: 1_000_000,
        categories: vec![("Messages".into(), 90_000)],
    })];
    rt.control(ControlRequest::ContextUsage).unwrap();
    assert!(rt.wait_for(T, |s| s.info.context.is_some()));
    rt.with_state(|s| {
        let c = s.context.unwrap();
        assert_eq!((c.used_tokens, c.window_tokens), (100_000, 1_000_000));
        assert!((c.percent - 10.0).abs() < 0.01);
    });
    assert_eq!(
        factory.rec.lock().controls,
        vec![ControlRequest::ContextUsage]
    );

    // A permission change on the running session is a control request, not a restart.
    *factory.on_control.lock() = vec![AgentEvent::Modes {
        modes: vec![],
        current: Some("acceptEdits".into()),
    }];
    rt.set_permission_live(PermissionMode::AcceptEdits).unwrap();
    assert!(rt.wait_for(T, |s| s.info.current_mode.as_deref() == Some("acceptEdits")));
    assert_eq!(
        factory.rec.lock().controls.last(),
        Some(&ControlRequest::SetMode("acceptEdits".into()))
    );
    assert_eq!(factory.rec.lock().spawns.len(), 1, "no restart");
    assert_eq!(rt.record().permission, PermissionMode::AcceptEdits);
    // `Full` is a launch flag: that one restarts the agent on the next message.
    rt.set_permission_live(PermissionMode::Full).unwrap();
    rt.send("otra", vec![]).unwrap();
    factory.wait("second spawn", |r| r.spawns.len() == 2);
    rt.close();
}

// ---------------------------------------------------------------------------
// Queue, pinned, archived and export (wave EX2-H)
// ---------------------------------------------------------------------------

/// A script that starts a turn but never ends it on its own (the test pushes `Status`).
fn hanging_script() -> Arc<FakeFactory> {
    FakeFactory::new(|_, text| {
        vec![
            AgentEvent::Status(AgentStatus::Working),
            AgentEvent::Text {
                text: format!("eco: {text}"),
                delta: false,
            },
        ]
    })
}

#[test]
fn messages_sent_while_busy_wait_in_order_and_the_first_goes_after_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let factory = hanging_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();

    rt.send("primero", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working));
    rt.send("segundo", vec![]).unwrap();
    rt.send("tercero", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.queue.len() == 2 && s.messages.len() == 2));
    rt.with_state(|s| {
        assert_eq!(
            s.queue.iter().map(|q| q.text.as_str()).collect::<Vec<_>>(),
            ["segundo", "tercero"]
        );
        // Queued messages do NOT touch the transcript until their turn starts.
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[1].plain_text(), "eco: primero");
    });
    assert_eq!(factory.sent(), ["primero"]);

    factory.push(vec![AgentEvent::Status(AgentStatus::Done)]);
    factory.wait("second delivery", |r| r.sent.len() == 2);
    assert_eq!(factory.sent(), ["primero", "segundo"]);
    assert!(rt.wait_for(T, |s| {
        s.queue.len() == 1
            && s.messages
                .iter()
                .any(|m| m.role == Role::User && m.plain_text() == "segundo")
    }));

    factory.push(vec![AgentEvent::Status(AgentStatus::Done)]);
    factory.wait("third delivery", |r| r.sent.len() == 3);
    assert_eq!(factory.sent(), ["primero", "segundo", "tercero"]);
    assert!(rt.wait_for(T, |s| s.queue.is_empty()));
    rt.close();
}

#[test]
fn a_failed_turn_pauses_the_queue_until_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let factory = hanging_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();

    rt.send("uno", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working));
    rt.send("dos", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.queue.len() == 1));

    factory.push(vec![AgentEvent::Status(AgentStatus::Error("boom".into()))]);
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Error));
    assert!(rt.wait_for(T, |s| s.queue_paused));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        factory.sent(),
        ["uno"],
        "a failed turn does not deliver the queue"
    );
    assert_eq!(rt.queued().len(), 1);

    rt.resume_queue().unwrap();
    factory.wait("delivery after resume", |r| r.sent.len() == 2);
    assert_eq!(factory.sent(), ["uno", "dos"]);
    rt.close();
}

#[test]
fn queued_messages_can_be_edited_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let factory = hanging_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();

    rt.send("turno", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working));
    rt.send("uno", vec![]).unwrap();
    rt.send("dos", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.queue.len() == 2));
    let ids: Vec<i64> = rt.queued().iter().map(|q| q.id).collect();
    rt.edit_queued(ids[0], "uno editado").unwrap();
    rt.remove_queued(ids[1]).unwrap();
    assert_eq!(
        rt.queued()
            .iter()
            .map(|q| q.text.as_str())
            .collect::<Vec<_>>(),
        ["uno editado"]
    );
    assert!(rt.edit_queued(999, "x").is_err());
    assert!(rt.remove_queued(999).is_err());

    factory.push(vec![AgentEvent::Status(AgentStatus::Done)]);
    factory.wait("edited delivery", |r| r.sent.len() == 2);
    assert_eq!(factory.sent(), ["turno", "uno editado"]);
    rt.close();
}

#[test]
fn the_queue_survives_reopening_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let factory = hanging_script();
    let id = {
        let store = store_at(dir.path(), &factory, None);
        let rec = store
            .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
            .unwrap();
        let rt = store.open(rec.id).unwrap();
        rt.send("primero", vec![]).unwrap();
        assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working));
        rt.send("pendiente", vec![]).unwrap();
        assert!(rt.wait_for(T, |s| s.queue.len() == 1));
        store.flush().unwrap();
        rec.id
    };
    let store = store_at(dir.path(), &factory, None);
    let rt = store.open(id).unwrap();
    let q = rt.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].text, "pendiente");
    assert!(q[0].created_ms > 0);
    rt.close();
}

#[test]
fn send_queued_now_interrupts_and_delivers_that_message_first() {
    let dir = tempfile::tempdir().unwrap();
    let factory = hanging_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();

    rt.send("turno", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working));
    rt.send("dos", vec![]).unwrap();
    rt.send("tres", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.queue.len() == 2));
    let three = rt
        .queued()
        .into_iter()
        .find(|q| q.text == "tres")
        .unwrap()
        .id;
    rt.send_queued_now(three).unwrap();
    factory.wait("interrupt for send-now", |r| r.interrupts == 1);

    // The interrupted turn ends: the forced message goes, the rest keeps its order.
    factory.push(vec![AgentEvent::Status(AgentStatus::Error(
        "interrupted".into(),
    ))]);
    factory.wait("forced delivery", |r| r.sent.len() == 2);
    assert_eq!(factory.sent(), ["turno", "tres"]);
    assert!(rt.wait_for(T, |s| s.queue.len() == 1));

    factory.push(vec![AgentEvent::Status(AgentStatus::Done)]);
    factory.wait("remaining delivery", |r| r.sent.len() == 3);
    assert_eq!(factory.sent(), ["turno", "tres", "dos"]);
    rt.close();
}

#[test]
fn pinned_threads_sort_first_archive_unpins_and_archived_can_be_restored_or_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);
    let mut s = spec(dir.path(), AgentKind::ClaudeCode);
    s.title = Some("viejo".into());
    let old = store.create_thread(s).unwrap();
    let mut s = spec(dir.path(), AgentKind::ClaudeCode);
    s.title = Some("nuevo".into());
    let new = store.create_thread(s).unwrap();

    store.pin_thread(old.id, true).unwrap();
    assert!(store.get_thread(old.id).unwrap().unwrap().pinned);
    let listed = store.list_threads(&ThreadFilter::default()).unwrap();
    assert_eq!(
        listed.iter().map(|t| t.id).collect::<Vec<_>>(),
        [old.id, new.id],
        "the pinned thread goes first even when it is older"
    );
    let groups = store.grouped_threads(&ThreadFilter::default()).unwrap();
    assert_eq!(
        groups.pinned.iter().map(|t| t.id).collect::<Vec<_>>(),
        [old.id]
    );

    store.archive_thread(old.id, true).unwrap();
    let rec = store.get_thread(old.id).unwrap().unwrap();
    assert!(rec.archived && !rec.pinned, "archiving unpins");
    assert_eq!(
        store
            .list_threads(&ThreadFilter {
                archived: chat_core::Archived::Only,
                ..Default::default()
            })
            .unwrap()
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        [old.id]
    );

    store.archive_thread(old.id, false).unwrap();
    let rec = store.get_thread(old.id).unwrap().unwrap();
    assert!(!rec.archived && !rec.pinned, "restoring does not pin again");
    assert_eq!(
        store.list_threads(&ThreadFilter::default()).unwrap().len(),
        2
    );

    store
        .delete_thread(new.id, DeleteOptions::default())
        .unwrap();
    assert!(store.get_thread(new.id).unwrap().is_none());
    assert_eq!(
        store
            .list_threads(&ThreadFilter {
                archived: chat_core::Archived::Include,
                ..Default::default()
            })
            .unwrap()
            .len(),
        1,
        "archived threads are deleted for good, not left behind"
    );
}

#[test]
fn export_markdown_json_and_reimport_create_a_new_thread() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("Hola", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));

    let md = rt.export_markdown();
    assert!(md.starts_with("# Hola\n"));
    assert!(md.contains("### Usuario"));
    assert!(md.contains("ok"));
    let pack = rt.export_handoff_pack();
    assert!(pack.starts_with("# Contexto de una conversación previa"));
    assert!(pack.contains("## Objetivo"));
    let json = rt.export_json();
    assert!(json.contains("\"format\": \"selachi-chat/1\""));

    let imported = store.import_json(&json).unwrap();
    assert_eq!(imported.display_title(), "(importado) Hola");
    assert!(!imported.archived);
    let irt = store.open(imported.id).unwrap();
    irt.with_state(|s| {
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[0].plain_text(), "Hola");
        assert_eq!(s.messages[1].plain_text(), "ok");
    });
    rt.close();
    irt.close();
}

#[test]
fn a_claude_thread_spawns_and_resumes_under_its_account_folder() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = store_at(dir.path(), &factory, None);
    let config_of = |i: usize| {
        let env = factory.rec.lock().spawns[i].1.env.clone();
        env.into_iter()
            .find(|(k, _)| k == "CLAUDE_CONFIG_DIR")
            .map(|(_, v)| v)
    };

    let mut work = spec(dir.path(), AgentKind::ClaudeCode);
    work.config_dir = Some("C:/h/.claude-work".into());
    let rec = store.create_thread(work).unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("hi", vec![]).unwrap();
    factory.wait("spawn", |r| r.spawns.len() == 1);
    assert_eq!(config_of(0), Some(Some("C:/h/.claude-work".to_string())));
    rt.close();
    drop(store);

    // After a restart the same folder is used, so `--resume` finds the session.
    let store = store_at(dir.path(), &factory, None);
    let rt = store.open(rec.id).unwrap();
    rt.send("again", vec![]).unwrap();
    factory.wait("respawn", |r| r.spawns.len() == 2);
    assert_eq!(config_of(1), Some(Some("C:/h/.claude-work".to_string())));
    rt.close();

    // The default account removes any inherited variable instead of leaving it alone.
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("hi", vec![]).unwrap();
    factory.wait("default spawn", |r| r.spawns.len() == 3);
    assert_eq!(config_of(2), Some(None));
    rt.close();
}

#[test]
fn switching_account_copies_the_session_and_resumes_under_the_new_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("acct-a"), dir.path().join("acct-b"));
    let proj = a.join("projects").join("C--work");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join("sess-1.jsonl"), "{}\n").unwrap();
    let factory = FakeFactory::new(|_, _| {
        vec![
            AgentEvent::SessionStarted {
                session_id: "sess-1".into(),
                model: None,
            },
            AgentEvent::Status(AgentStatus::Working),
            AgentEvent::Status(AgentStatus::Done),
        ]
    });
    let store = store_at(dir.path(), &factory, None);
    let mut sp = spec(dir.path(), AgentKind::ClaudeCode);
    sp.config_dir = Some(a.to_string_lossy().into_owned());
    let rec = store.create_thread(sp).unwrap();
    let rt = store.open(rec.id).unwrap();
    rt.send("hi", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));

    rt.switch_account(Some(b.to_string_lossy().into_owned()), "Personal".into(), false)
        .unwrap();
    assert!(rt.wait_for(T, |s| s
        .messages
        .iter()
        .any(|m| m.plain_text().contains("Personal"))));
    assert!(b.join("projects/C--work/sess-1.jsonl").is_file());
    assert!(proj.join("sess-1.jsonl").is_file(), "the first account keeps its copy");
    assert_eq!(rt.config_dir(), Some(b.to_string_lossy().into_owned()));

    rt.send("again", vec![]).unwrap();
    factory.wait("respawn", |r| r.spawns.len() == 2);
    let rec = factory.rec.lock();
    assert_eq!(rec.spawns[1].1.resume_session.as_deref(), Some("sess-1"));
    assert!(rec.spawns[1]
        .1
        .env
        .iter()
        .any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.as_deref() == Some(&*b.to_string_lossy())));
}

#[test]
fn the_memory_switch_of_a_thread_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    drop(ChatDb::open(&path).unwrap());
    let id = {
        // A file of the previous version: no column yet, with a row of the older switch.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "INSERT INTO threads(title, project_root, agent_kind, created, updated) VALUES ('t', 'C:/p', 'claude', 1, 1);\
             INSERT INTO thread_prefs(thread_id, auto_compact) VALUES (last_insert_rowid(), 0);\
             ALTER TABLE thread_prefs DROP COLUMN memory_off;\
             PRAGMA user_version = 8;",
        )
        .unwrap();
        drop(conn);
        ChatDb::open(&path).unwrap().list_threads().unwrap()[0].id
    };
    {
        let db = ChatDb::open(&path).unwrap();
        assert!(!db.memory_off(id).unwrap());
        db.set_memory_off(id, true).unwrap();
    }
    let db = ChatDb::open(&path).unwrap();
    assert!(db.memory_off(id).unwrap());
    // the other switch of the row is left alone
    assert!(db.auto_compact_off(id).unwrap());
    db.set_memory_off(id, false).unwrap();
    assert!(!db.memory_off(id).unwrap());
}

/// The app and `selachi-agent` are two processes over one `chat.db`: two stores here.
#[test]
fn a_thread_written_by_another_process_shows_up_while_it_works_and_when_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let factory = FakeFactory::new(|_, _| {
        vec![
            AgentEvent::Status(AgentStatus::Working),
            AgentEvent::Text {
                text: "leyendo".into(),
                delta: false,
            },
        ]
    });
    let runner = ChatStore::builder()
        .path(dir.path().join("chat.db"))
        .factory(Arc::new(FactoryHandle(factory.clone())))
        .keep_busy_status()
        .live_save(Duration::ZERO)
        .open()
        .unwrap();
    let rec = runner
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    runner.flush().unwrap();

    let app = ChatStore::builder()
        .path(dir.path().join("chat.db"))
        .factory(Arc::new(FactoryHandle(done_script())))
        .keep_busy_status()
        .open()
        .unwrap();
    let seen = app.open(rec.id).unwrap();
    assert_eq!(seen.with_state(|s| s.messages.len()), 0);

    // working: the partial answer is already visible
    let rt = runner.open(rec.id).unwrap();
    rt.send("haz los iconos", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| {
        s.messages.last().is_some_and(|m| m.plain_text() == "leyendo")
    }));
    // the save follows the state change on the same pump thread
    let end = std::time::Instant::now() + T;
    loop {
        runner.flush().unwrap();
        app.sync_external(rec.id).unwrap();
        if seen.with_state(|s| s.messages.len()) == 2 || std::time::Instant::now() > end {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        seen.with_state(|s| s.messages.last().map(|m| m.plain_text())),
        Some("leyendo".into())
    );
    let revision = seen.revision();

    // finished: the rest arrives, and a second read finds nothing new
    factory.push(vec![
        AgentEvent::Text {
            text: " y listo".into(),
            delta: true,
        },
        AgentEvent::Status(AgentStatus::Done),
    ]);
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    runner.close_thread(rec.id);
    runner.flush().unwrap();
    assert!(app.sync_external(rec.id).unwrap());
    assert!(seen.revision() > revision);
    assert!(seen.with_state(|s| s
        .messages
        .last()
        .is_some_and(|m| m.plain_text().contains("listo"))));
    assert!(!app.sync_external(rec.id).unwrap());
}

/// A thread that runs in this process owns its state: the database never replaces it.
#[test]
fn syncing_never_touches_a_thread_running_here() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path(), &done_script(), None);
    let rec = store
        .create_thread(spec(dir.path(), AgentKind::ClaudeCode))
        .unwrap();
    assert!(!store.sync_external(rec.id).unwrap(), "not open");
    let rt = store.open(rec.id).unwrap();
    rt.send("hola", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Done));
    assert!(!store.sync_external(rec.id).unwrap());
}

/// The tasks note travels once per new session, ahead of the memory, and only to the agents it
/// answers for. The conversation keeps what the user typed.
#[test]
fn a_session_note_goes_once_to_the_agents_that_have_it() {
    let dir = tempfile::tempdir().unwrap();
    let factory = done_script();
    let store = ChatStore::builder()
        .path(dir.path().join("chat.db"))
        .factory(Arc::new(FactoryHandle(factory.clone())))
        .session_note(Arc::new(|agent: &AgentKind, _: Option<&str>| {
            (*agent == AgentKind::ClaudeCode).then(|| "NOTA".to_string())
        }))
        .open()
        .unwrap();
    let open = |agent| {
        let rec = store.create_thread(spec(dir.path(), agent)).unwrap();
        store.open(rec.id).unwrap()
    };
    let claude = open(AgentKind::ClaudeCode);
    claude.set_session_context(Some("MEMORIA".into()));
    claude.send("hola", vec![]).unwrap();
    factory.wait("first", |r| r.sent.len() == 1);
    assert!(claude.wait_for(T, |s| s.status == ThreadStatus::Done));
    claude.send("otra", vec![]).unwrap();
    factory.wait("second", |r| r.sent.len() == 2);
    assert_eq!(factory.sent(), ["NOTA\n\nMEMORIA\n\nhola", "otra"]);
    assert_eq!(claude.with_state(|s| s.messages[0].plain_text()), "hola");

    let codex = open(AgentKind::Codex);
    codex.send("hola", vec![]).unwrap();
    factory.wait("codex", |r| r.sent.len() == 3);
    assert_eq!(factory.sent()[2], "hola");
}
