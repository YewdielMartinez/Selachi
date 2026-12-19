#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ChatStore::list_plans` over scripted `ExitPlanMode` turns: versions, statuses, scope, query,
//! live threads and threads read back from `chat.db`.

mod common;

use std::time::Duration;

use agents_driver::{AgentEvent, AgentKind, AgentStatus, PermissionMode, ToolKind};
use chat_core::{PlanStatus, PlanSummary, ThreadStatus};
use common::*;

const T: Duration = Duration::from_secs(10);

/// Every prompt makes the agent propose a plan titled with the prompt and ask for approval.
fn plan_factory() -> std::sync::Arc<FakeFactory> {
    FakeFactory::new(|n, text| {
        vec![
            AgentEvent::Status(AgentStatus::Working),
            AgentEvent::ToolCall {
                id: format!("call-{n}"),
                kind: ToolKind::Other("ExitPlanMode".into()),
                title: "ExitPlanMode".into(),
                input_json: serde_json::json!({"plan": format!("Intro\n\n## Plan {text}\n- paso de {text}")}),
            },
            AgentEvent::ApprovalRequest {
                id: format!("plan-{n}"),
                tool: "ExitPlanMode".into(),
                detail: "{}".into(),
            },
            AgentEvent::Status(AgentStatus::WaitingForInput),
        ]
    })
}

fn view(plans: &[PlanSummary]) -> Vec<(String, u32, PlanStatus)> {
    plans
        .iter()
        .map(|p| (p.title.clone(), p.version, p.status))
        .collect()
}

#[test]
fn list_plans_versions_statuses_scope_and_query() {
    let dir = tempfile::tempdir().unwrap();
    let factory = plan_factory();
    let store = store_at(dir.path(), &factory, None);
    let a = store
        .create_thread(chat_core::ThreadSpec::new(
            dir.path(),
            AgentKind::ClaudeCode,
        ))
        .unwrap();
    store.rename_thread(a.id, "Hilo Alfa").unwrap();
    let b = store
        .create_thread(chat_core::ThreadSpec::new(
            dir.path(),
            AgentKind::ClaudeCode,
        ))
        .unwrap();
    store.rename_thread(b.id, "Hilo Beta").unwrap();
    assert!(store.list_plans(None, "").unwrap().is_empty());

    let ra = store.open(a.id).unwrap();
    ra.send("uno", vec![]).unwrap();
    assert!(ra.wait_for(T, |s| s.status == ThreadStatus::WaitingForInput));
    ra.reject_with_message("plan-0", "mas detalle").unwrap();
    assert!(ra.wait_for(T, |s| s.pending_approvals().is_empty()));
    // The agent answers the refusal and finishes the turn.
    factory.push(vec![AgentEvent::Status(AgentStatus::Done)]);
    assert!(ra.wait_for(T, |s| s.status == ThreadStatus::Done));
    ra.send("dos", vec![]).unwrap();
    assert!(ra.wait_for(T, |s| s.pending_approvals().len() == 1));
    ra.accept_plan("plan-1", PermissionMode::AcceptEdits)
        .unwrap();
    assert!(ra.wait_for(T, |s| s.pending_approvals().is_empty()));
    factory.push(vec![AgentEvent::Status(AgentStatus::Done)]);
    assert!(ra.wait_for(T, |s| s.status == ThreadStatus::Done));

    let rb = store.open(b.id).unwrap();
    rb.send("tres", vec![]).unwrap();
    assert!(rb.wait_for(T, |s| s.pending_approvals().len() == 1));

    let check = |store: &chat_core::ChatStore| {
        let all = store.list_plans(None, "").unwrap();
        // Newest first; the refused first plan is superseded by the approved one.
        assert_eq!(
            view(&all),
            vec![
                ("Plan tres".to_string(), 1, PlanStatus::Pending),
                ("Plan dos".to_string(), 2, PlanStatus::Approved),
                ("Plan uno".to_string(), 1, PlanStatus::Superseded),
            ]
        );
        assert_eq!(all[0].thread_title, "Hilo Beta");
        assert_eq!(all[2].thread_id, a.id);
        let here = store.list_plans(Some(a.id), "").unwrap();
        assert_eq!(here.len(), 2);
        assert!(here.iter().all(|p| p.thread_id == a.id));
        // Query: plan text, title and thread title, any case.
        assert_eq!(store.list_plans(None, "PASO DE DOS").unwrap().len(), 1);
        assert_eq!(store.list_plans(None, "hilo beta").unwrap().len(), 1);
        assert_eq!(store.list_plans(Some(a.id), "tres").unwrap().len(), 0);
        assert_eq!(store.list_plans(None, "nada").unwrap().len(), 0);
    };
    // Live threads (the pending plan is not persisted yet), then everything from the database.
    check(&store);
    store.flush().unwrap();
    ra.close();
    rb.close();
    drop((ra, rb));
    store.close_thread(a.id);
    store.close_thread(b.id);
    check(&store);
}
