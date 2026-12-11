use super::*;

use agents_driver::{AgentEvent, AgentStatus, RateWindow, ToolKind};
use agents_svc::PricingTable;
use serde_json::{json, Value};
use std::sync::Arc;

use crate::limit::LimitWindow;
use crate::model::CostSource;
use agents_driver::TaskState;

fn st(agent: AgentKind, model: Option<&str>) -> ThreadState {
    ThreadState::new(
        ThreadId(1),
        agent,
        model.map(str::to_string),
        Arc::new(PricingTable::embedded()),
        CostPolicy::default(),
    )
}

fn call(id: &str, kind: ToolKind, title: &str) -> AgentEvent {
    AgentEvent::ToolCall {
        id: id.into(),
        kind,
        title: title.into(),
        input_json: json!({}),
    }
}

#[test]
fn explore_group_label_and_thinking_does_not_break_it() {
    let mut s = st(AgentKind::ClaudeCode, None);
    s.apply(call("a", ToolKind::Other("LS".into()), "src"), 1);
    s.apply(
        AgentEvent::Thinking {
            text: "hm".into(),
            delta: false,
        },
        2,
    );
    s.apply(call("b", ToolKind::Search, "foo"), 3);
    s.apply(call("c", ToolKind::Search, "bar"), 4);
    s.apply(call("d", ToolKind::Read, "a.rs"), 5);
    let m = &s.messages[0];
    // one group + one thinking block
    assert_eq!(m.blocks.len(), 2);
    let Block::Explored(g) = &m.blocks[0] else {
        panic!()
    };
    assert_eq!(g.label(), "Explored · 1 list · 2 searches · 1 file");
    assert_eq!(g.runs.len(), 4);
}

#[test]
fn text_breaks_groups_and_commands_are_rows() {
    let mut s = st(AgentKind::ClaudeCode, None);
    s.apply(call("a", ToolKind::Read, "a"), 1);
    s.apply(
        AgentEvent::Text {
            text: "x".into(),
            delta: false,
        },
        2,
    );
    s.apply(call("b", ToolKind::Read, "b"), 3);
    s.apply(call("c", ToolKind::Command, "ls"), 4);
    s.apply(
        AgentEvent::ToolResult {
            id: "c".into(),
            ok: false,
            summary: "boom".into(),
        },
        1004,
    );
    let kinds: Vec<&str> = s.messages[0]
        .blocks
        .iter()
        .map(|b| match b {
            Block::Explored(_) => "explored",
            Block::Text { .. } => "text",
            Block::Command(_) => "command",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["explored", "text", "explored", "command"]);
    let Block::Command(r) = &s.messages[0].blocks[3] else {
        panic!()
    };
    assert_eq!(
        (r.status, r.duration_ms()),
        (ToolStatus::Failed, Some(1000))
    );
}

#[test]
fn list_detection_via_acp_other_title() {
    assert_eq!(
        classify(&ToolKind::Other("other".into()), "list /src"),
        ToolClass::List
    );
    assert_eq!(
        classify(&ToolKind::Other("other".into()), "frobnicate"),
        ToolClass::Other
    );
    assert_eq!(
        classify(&ToolKind::Other("fs/list_dir".into()), ""),
        ToolClass::List
    );
}

#[test]
fn deltas_append_and_complete_text_is_a_new_block() {
    let mut s = st(AgentKind::ClaudeCode, None);
    for t in ["Hel", "lo"] {
        s.apply(
            AgentEvent::Text {
                text: t.into(),
                delta: true,
            },
            1,
        );
    }
    s.apply(
        AgentEvent::Text {
            text: "Done.".into(),
            delta: false,
        },
        2,
    );
    s.apply(
        AgentEvent::Text {
            text: "more".into(),
            delta: true,
        },
        3,
    );
    let texts: Vec<_> = s.messages[0]
        .blocks
        .iter()
        .map(|b| match b {
            Block::Text { text } => text.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(texts, ["Hello", "Done.", "more"]);
    assert!(s.messages[0].streaming);
}

#[test]
fn finalize_persists_once_and_cancels_running_tools() {
    let mut s = st(AgentKind::ClaudeCode, None);
    let fx = s.apply(call("a", ToolKind::Command, "sleep 9"), 1);
    assert!(fx.persist.is_empty(), "nothing persisted while streaming");
    s.apply(
        AgentEvent::ApprovalRequest {
            id: "r".into(),
            tool: "Bash".into(),
            detail: "rm".into(),
        },
        2,
    );
    assert_eq!(s.pending_approvals().len(), 1);
    let fx = s.apply(AgentEvent::Status(AgentStatus::Done), 3);
    let writes = fx
        .persist
        .iter()
        .filter(|p| matches!(p, Persist::Message(_)))
        .count();
    assert_eq!(writes, 1);
    let Block::Command(r) = &s.messages[0].blocks[0] else {
        panic!()
    };
    assert_eq!(r.status, ToolStatus::Cancelled);
    assert!(s.pending_approvals().is_empty());
    let Block::Approval(a) = &s.messages[0].blocks[1] else {
        panic!()
    };
    assert_eq!(a.state, ApprovalState::Expired);
}

#[test]
fn plan_progress() {
    let mut s = st(AgentKind::ClaudeCode, None);
    s.apply(
        AgentEvent::Plan {
            tasks: vec![
                ("a".into(), TaskState::Pending),
                ("b".into(), TaskState::Pending),
            ],
        },
        1,
    );
    assert_eq!(s.plan.as_ref().unwrap().label(), "0/2");
    s.apply(
        AgentEvent::Plan {
            tasks: vec![
                ("a".into(), TaskState::Done),
                ("b".into(), TaskState::InProgress),
            ],
        },
        2,
    );
    assert_eq!(s.plan.as_ref().unwrap().progress(), (1, 2));
    assert_eq!(s.plan.as_ref().unwrap().open_items().count(), 1);
}

#[test]
fn claude_cost_is_cumulative_per_process() {
    let mut s = st(AgentKind::ClaudeCode, Some("claude-sonnet-5-5"));
    let usage = |c| AgentEvent::Usage {
        input: 1,
        output: 1,
        cache_create: 0,
        cache_read: 0,
        cost_usd: Some(c),
        context_window: Some(1000),
    };
    let text = || AgentEvent::Text {
        text: "x".into(),
        delta: false,
    };
    s.apply(text(), 0);
    s.apply(usage(0.2), 1);
    s.apply(AgentEvent::Status(AgentStatus::Done), 2);
    s.apply(text(), 2);
    s.apply(usage(0.5), 3);
    s.apply(AgentEvent::Status(AgentStatus::Done), 4);
    let costs: Vec<f64> = s
        .messages
        .iter()
        .filter_map(|m| m.cost)
        .map(|c| c.usd)
        .collect();
    assert_eq!(costs.len(), 2);
    assert!((costs[0] - 0.2).abs() < 1e-9 && (costs[1] - 0.3).abs() < 1e-9);
    assert!((s.usage.cost_usd() - 0.5).abs() < 1e-9 && s.usage.cost_is_exact());
    // process restart: baseline back to zero
    s.driver_restarted();
    s.apply(text(), 4);
    s.apply(usage(0.1), 5);
    assert!((s.usage.cost_usd() - 0.6).abs() < 1e-9);
}

#[test]
fn estimated_cost_when_not_reported_and_none_for_unknown_models() {
    let mut s = st(AgentKind::ClaudeCode, Some("claude-opus-5-5"));
    s.apply(
        AgentEvent::Usage {
            input: 1_000_000,
            output: 0,
            cache_create: 0,
            cache_read: 0,
            cost_usd: None,
            context_window: None,
        },
        1,
    );
    let c = s.messages[0].cost.unwrap();
    assert_eq!(c.source, CostSource::Estimated);
    assert!(c.usd > 0.0);
    let mut s = st(
        AgentKind::Acp {
            command: "x".into(),
        },
        Some("whatever"),
    );
    s.apply(
        AgentEvent::Usage {
            input: 10,
            output: 0,
            cache_create: 0,
            cache_read: 0,
            cost_usd: None,
            context_window: None,
        },
        1,
    );
    assert!(s.messages[0].cost.is_none());
    assert_eq!(s.usage.tokens(), 10);
}

#[test]
fn context_percent_needs_a_window() {
    let mut s = st(AgentKind::Codex, None);
    s.apply(
        AgentEvent::Usage {
            input: 100,
            output: 0,
            cache_create: 0,
            cache_read: 0,
            cost_usd: None,
            context_window: None,
        },
        1,
    );
    assert!(s.context.is_none());
    s.apply(
        AgentEvent::Usage {
            input: 200,
            output: 50,
            cache_create: 0,
            cache_read: 50,
            cost_usd: None,
            context_window: Some(1000),
        },
        2,
    );
    let c = s.context.unwrap();
    assert_eq!(c.used_tokens, 300);
    assert!((c.percent - 30.0).abs() < 1e-3);
}

#[test]
fn tool_input_is_capped_at_4kb() {
    let big = json!({ "file_path": "a.rs", "content": "x".repeat(50_000) });
    let t = truncate_input(&big);
    assert!(t.to_string().len() <= MAX_TOOL_INPUT_BYTES);
    assert_eq!(t["file_path"], "a.rs");
    let many: Vec<String> = (0..2000).map(|i| format!("item-{i}")).collect();
    let t = truncate_input(&json!(many));
    assert!(t.to_string().len() <= MAX_TOOL_INPUT_BYTES);
    assert_eq!(t["_truncated"], true);
}

#[test]
fn exited_mid_turn_is_an_error_and_persists_partial_message() {
    let mut s = st(AgentKind::ClaudeCode, None);
    s.apply(AgentEvent::Status(AgentStatus::Working), 1);
    s.apply(
        AgentEvent::Text {
            text: "partial".into(),
            delta: true,
        },
        2,
    );
    let fx = s.apply(AgentEvent::Exited { code: Some(1) }, 3);
    assert_eq!(s.status, ThreadStatus::Error);
    assert!(s.error.as_deref().unwrap().contains("código 1"));
    assert!(fx.persist.iter().any(|p| matches!(p, Persist::Message(_))));
}

#[test]
fn rate_limits_merge_by_name() {
    let mut s = st(AgentKind::ClaudeCode, None);
    let w = |n: &str, p: f64| RateWindow {
        name: n.into(),
        used_percent: p,
        window_mins: None,
        resets_at: None,
    };
    s.apply(
        AgentEvent::RateLimits {
            windows: vec![w("five_hour", 10.0), w("seven_day", 5.0)],
        },
        1,
    );
    s.apply(
        AgentEvent::RateLimits {
            windows: vec![w("five_hour", 20.0)],
        },
        2,
    );
    assert_eq!(s.rate_limits.len(), 2);
    assert_eq!(s.rate_limits[0].used_percent, 20.0);
}

#[test]
fn a_limit_error_is_noted_and_a_new_turn_clears_it() {
    let mut s = st(AgentKind::ClaudeCode, None);
    s.begin_user_message("refactoriza el parser", vec![], None, 1);
    s.apply(AgentEvent::Status(AgentStatus::Working), 2);
    s.apply(
        AgentEvent::Status(AgentStatus::Error(
            "Claude AI usage limit reached|1796500000".into(),
        )),
        3,
    );
    let hit = s.limit.clone().expect("the limit is noted");
    assert_eq!(hit.agent, AgentKind::ClaudeCode);
    assert_eq!(hit.resets_at_ms, Some(1_796_500_000_000));
    assert_eq!(hit.detected_ms, 3);
    assert_eq!(s.status, ThreadStatus::Error);
    // Another error with the same window keeps the first detection (the host's key).
    s.apply(AgentEvent::Status(AgentStatus::Error("usage limit reached".into())), 9);
    assert_eq!(s.limit.as_ref().map(|h| h.detected_ms), Some(3));
    // The window the CLI reported fills in the window the text did not name.
    s.apply(
        AgentEvent::RateLimits {
            windows: vec![RateWindow {
                name: "seven_day".into(),
                used_percent: 100.0,
                window_mins: Some(10_080),
                resets_at: Some(1_796_900_000),
            }],
        },
        10,
    );
    let merged = s.limit.clone().expect("still the same limit");
    assert_eq!(merged.window, LimitWindow::Weekly);
    assert_eq!(merged.detected_ms, 3);
    assert_eq!(merged.resets_at_ms, Some(1_796_500_000_000), "the first reset is kept");
    s.begin_user_message("sigue", vec![], None, 10);
    assert!(s.limit.is_none());
}

#[test]
fn an_ordinary_error_is_not_a_limit() {
    let mut s = st(AgentKind::Codex, None);
    s.apply(AgentEvent::Status(AgentStatus::Error("connection reset".into())), 1);
    assert!(s.limit.is_none());
    assert_eq!(s.error.as_deref(), Some("connection reset"));
}

#[test]
fn a_window_at_100_percent_is_a_limit_and_leaving_the_agent_clears_it() {
    let mut s = st(AgentKind::Codex, None);
    let w = |n: &str, p: f64| RateWindow {
        name: n.into(),
        used_percent: p,
        window_mins: Some(10_080),
        resets_at: Some(1_796_900_000),
    };
    s.apply(AgentEvent::RateLimits { windows: vec![w("secondary", 60.0)] }, 1);
    assert!(s.limit.is_none(), "60 % is not a limit");
    s.apply(AgentEvent::RateLimits { windows: vec![w("secondary", 100.0)] }, 2);
    let hit = s.limit.clone().expect("100 % is a limit");
    assert_eq!(hit.agent, AgentKind::Codex);
    assert_eq!(hit.resets_at_ms, Some(1_796_900_000_000));
    s.apply(AgentEvent::RateLimits { windows: vec![w("secondary", 100.0)] }, 3);
    assert_eq!(s.limit.as_ref().map(|h| h.detected_ms), Some(2), "same window, same hit");
    s.set_agent(AgentKind::OpenCode, None, false);
    assert!(s.limit.is_none());
}

#[test]
fn secrets_are_redacted_in_persisted_records_but_not_in_memory() {
    let mut s = st(AgentKind::ClaudeCode, None);
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    s.apply(
        AgentEvent::ToolCall {
            id: "a".into(),
            kind: ToolKind::Command,
            title: format!("curl -H 'Authorization: Bearer {secret}'"),
            input_json: json!({ "command": format!("echo {secret}") }),
        },
        1,
    );
    let w = message_write(&s.messages[0]);
    assert!(!w.content_json.contains(secret));
    assert!(!w.tool_runs[0].input_json.contains(secret));
    let Block::Command(r) = &s.messages[0].blocks[0] else {
        panic!()
    };
    assert!(r.title.contains(secret));
}

#[test]
fn touched_paths_from_claude_and_codex_shapes() {
    let mut r = ToolRun {
        id: "a".into(),
        kind: ToolKind::Edit,
        class: ToolClass::Edit,
        title: "a.rs".into(),
        input: json!({ "file_path": "src/a.rs", "old_string": "x" }),
        status: ToolStatus::Ok,
        summary: None,
        started_ms: 0,
        finished_ms: None,
    };
    assert_eq!(touched_paths(&r), ["src/a.rs"]);
    r.input = json!([{ "path": "b.rs", "kind": "update" }, { "path": "c.rs" }]);
    assert_eq!(touched_paths(&r), ["b.rs", "c.rs"]);
    r.input = Value::Null;
    r.title = "d.rs, e.rs".into();
    assert_eq!(touched_paths(&r), ["d.rs", "e.rs"]);
}

#[test]
fn a_policy_denial_is_a_denied_row_and_is_counted() {
    let mut s = st(
        AgentKind::Acp {
            command: "agy acp".into(),
        },
        None,
    );
    s.apply(AgentEvent::Status(AgentStatus::Working), 1);
    let fx = s.apply(
        AgentEvent::PolicyDenied {
            tool: "bash".into(),
            command: "Remove-Item x".into(),
            reason: "solo lectura: no".into(),
            blocked: false,
        },
        2,
    );
    assert_eq!(s.policy_denied_total, 1);
    assert_eq!(s.policy_denials.len(), 1);
    assert_eq!(s.policy_denials[0].command, "Remove-Item x");
    let a = s.open_message().unwrap();
    let Block::Approval(row) = &a.blocks[0] else {
        panic!("{:?}", a.blocks)
    };
    assert_eq!(row.state, ApprovalState::Denied);
    assert!(row.detail.contains("Remove-Item x") && row.detail.contains("solo lectura"));
    assert!(
        s.pending_approvals().is_empty(),
        "a refusal is not waiting for anybody"
    );
    assert!(fx
        .persist
        .iter()
        .any(|p| matches!(p, Persist::Approval(w) if w.decision.as_deref() == Some("denied"))));
    assert!(fx.changed.messages);
    // the second one gets its own row id
    s.apply(
        AgentEvent::PolicyDenied {
            tool: "bash".into(),
            command: "rm y".into(),
            reason: "solo lectura: no".into(),
            blocked: true,
        },
        3,
    );
    assert_eq!(s.policy_denied_total, 2);
    let ids: Vec<&str> = s
        .open_message()
        .unwrap()
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Approval(a) => Some(a.request_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(s.policy_denials[1].blocked);
}

#[test]
fn denials_and_stop_reason_belong_to_the_turn() {
    let mut s = st(
        AgentKind::Acp {
            command: "agy acp".into(),
        },
        None,
    );
    s.apply(AgentEvent::Status(AgentStatus::Working), 1);
    s.apply(
        AgentEvent::PolicyDenied {
            tool: "bash".into(),
            command: "x".into(),
            reason: "solo lectura".into(),
            blocked: false,
        },
        2,
    );
    s.apply(
        AgentEvent::TurnEnded {
            stop_reason: "max_tokens".into(),
        },
        3,
    );
    s.apply(AgentEvent::Status(AgentStatus::Done), 4);
    assert_eq!(s.stop_reason.as_deref(), Some("max_tokens"));
    assert_eq!(s.policy_denied_total, 1);
    s.begin_user_message("again", Vec::new(), None, 5);
    assert_eq!(s.stop_reason, None);
    assert_eq!(s.policy_denied_total, 0);
    assert!(s.policy_denials.is_empty());
}

#[test]
fn only_the_last_denials_are_kept_but_all_are_counted() {
    let mut s = st(
        AgentKind::Acp {
            command: "agy acp".into(),
        },
        None,
    );
    for i in 0..(MAX_POLICY_DENIALS + 10) {
        s.apply(
            AgentEvent::PolicyDenied {
                tool: "bash".into(),
                command: format!("cmd {i}"),
                reason: "solo lectura".into(),
                blocked: false,
            },
            i as i64,
        );
    }
    assert_eq!(s.policy_denied_total as usize, MAX_POLICY_DENIALS + 10);
    assert_eq!(s.policy_denials.len(), MAX_POLICY_DENIALS);
    assert_eq!(
        s.policy_denials.last().unwrap().command,
        format!("cmd {}", MAX_POLICY_DENIALS + 9)
    );
}

#[test]
fn truncate_from_drops_later_messages_recomputes_usage_and_asks_for_a_seed() {
    let mut s = st(AgentKind::ClaudeCode, Some("opus"));
    for turn in 0..2 {
        s.begin_user_message(&format!("turno {turn}"), vec![], None, turn * 10);
        s.apply(
            AgentEvent::Text {
                text: format!("respuesta {turn}"),
                delta: false,
            },
            turn * 10 + 1,
        );
        s.apply(
            AgentEvent::Usage {
                input: 100,
                output: 10,
                cache_create: 0,
                cache_read: 0,
                cost_usd: Some(0.25),
                context_window: None,
            },
            turn * 10 + 2,
        );
        s.apply(AgentEvent::Status(AgentStatus::Done), turn * 10 + 3);
    }
    assert_eq!(s.messages.len(), 4);
    assert_eq!(s.usage.input, 200);
    assert_eq!(s.turn_count(), 2);

    let fx = s.truncate_from(2);
    assert_eq!(s.messages.len(), 2, "keeps the messages before the user turn");
    assert_eq!(s.usage.input, 100, "totals are recomputed");
    assert_eq!(s.turn_count(), 1);
    assert!(s.session_id.is_none());
    assert!(s.reseed_pending, "a seed is owed to the fresh session");
    assert_eq!(s.status, ThreadStatus::Idle);
    assert!(fx.persist.iter().any(|p| matches!(p, Persist::Truncate(2))));
    assert!(fx.persist.iter().any(|p| matches!(p, Persist::Reseed(true))));

    let fx = s.truncate_from(0);
    assert!(s.messages.is_empty());
    assert!(!s.reseed_pending, "nothing left to seed");
    assert!(fx.persist.iter().any(|p| matches!(p, Persist::Reseed(false))));
}
