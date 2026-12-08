    use super::*;
    use std::path::{Path, PathBuf};
    use super::protocol::{ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND, ERR_NOT_FOUND};
    use crate::types::*;
    use serde_json::{json, Value};

    fn fixture(name: &str) -> Vec<Value> {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
    }

    fn cfg() -> ThreadConfig {
        ThreadConfig::new(std::env::temp_dir())
    }

    /// Drive a session through the initialize + session/new responses.
    fn ready(cfg: &ThreadConfig) -> (AcpSession, Vec<AgentEvent>) {
        let mut sess = AcpSession::new(cfg);
        let first = sess.start();
        assert_eq!(first[0]["method"], "initialize");
        let mut events = Vec::new();
        let init = sess.on_message(&json!({"jsonrpc":"2.0","id":0,"result":{
            "protocolVersion":1,
            "agentCapabilities":{"loadSession":true,"sessionCapabilities":{"resume":{}}},
            "authMethods":[{"id":"login"}]
        }}));
        assert_eq!(init.outgoing[0]["method"], "session/new");
        let opened = sess.on_message(&json!({"jsonrpc":"2.0","id":1,"result":{"sessionId":"s1"}}));
        events.extend(opened.events);
        (sess, events)
    }

    fn update(sess: &mut AcpSession, u: Value) -> Step {
        sess.on_message(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":u}}))
    }

    #[test]
    fn split_command_handles_quotes() {
        assert_eq!(
            split_command(r#""C:\Program Files\x\g.exe" --acp  -v"#),
            vec![r"C:\Program Files\x\g.exe", "--acp", "-v"]
        );
        assert_eq!(
            split_command("gemini --experimental-acp"),
            vec!["gemini", "--experimental-acp"]
        );
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn kind_mapping() {
        assert_eq!(tool_kind("read"), ToolKind::Read);
        assert_eq!(tool_kind("search"), ToolKind::Search);
        assert_eq!(tool_kind("delete"), ToolKind::Edit);
        assert_eq!(tool_kind("execute"), ToolKind::Command);
        assert_eq!(tool_kind("fetch"), ToolKind::Web);
        assert_eq!(tool_kind("think"), ToolKind::Other("think".into()));
    }

    #[test]
    fn handshake_advertises_capabilities_and_opens_session() {
        let mut sess = AcpSession::new(&cfg());
        let first = sess.start();
        let p = &first[0]["params"];
        assert_eq!(p["protocolVersion"], 1);
        assert_eq!(p["clientCapabilities"]["fs"]["readTextFile"], true);
        assert_eq!(p["clientCapabilities"]["fs"]["writeTextFile"], true);
        assert_eq!(p["clientCapabilities"]["terminal"], false);
        let (_, ev) = ready(&cfg());
        assert_eq!(
            ev,
            vec![AgentEvent::SessionStarted {
                session_id: "s1".into(),
                model: None
            }]
        );
    }

    #[test]
    fn recorded_opencode_handshake() {
        let msgs = fixture("opencode_acp_handshake.jsonl");
        let mut sess = AcpSession::new(&cfg());
        sess.start();
        let a = sess.on_message(&msgs[0]);
        assert_eq!(a.outgoing[0]["method"], "session/new");
        let b = sess.on_message(&msgs[1]);
        assert_eq!(
            b.events[0],
            AgentEvent::SessionStarted {
                session_id: "ses_e048338a7ffeMneVXo2TD5D85l".into(),
                model: Some("opencode/big-pickle".into())
            }
        );
        assert!(matches!(&b.events[1], AgentEvent::Models { models, .. } if models.len() == 2));
        assert!(matches!(&b.events[2], AgentEvent::Modes { modes, current }
            if modes.len() == 2 && current.as_deref() == Some("build")));
        assert_eq!(b.events.len(), 3);
        assert_eq!(sess.session_id(), Some("ses_e048338a7ffeMneVXo2TD5D85l"));
        assert_eq!(sess.modes, vec!["build", "plan"]);
        assert!(sess.has_model_option && sess.has_models && sess.has_mode_option);
    }

    #[test]
    fn model_and_read_only_mode_are_set_sequentially_before_first_prompt() {
        let mut c = cfg();
        c.model = Some("anthropic/claude-sonnet-5-5".into());
        c.permission_mode = PermissionMode::ReadOnly;
        let mut sess = AcpSession::new(&c);
        sess.start();
        sess.on_message(&json!({"id":0,"result":{"agentCapabilities":{}}}));
        let user = sess.user_message("hi"); // before ready: queued
        assert!(user.outgoing.is_empty());
        let opened = sess.on_message(&json!({"id":1,"result":{
            "sessionId":"s1",
            "configOptions":[{"id":"model","currentValue":"opencode/x"},{"id":"mode","currentValue":"build"}],
            "modes":{"availableModes":[{"id":"build"},{"id":"plan"}],"currentModeId":"build"}
        }}));
        assert_eq!(opened.outgoing.len(), 1, "one setup request at a time");
        assert_eq!(opened.outgoing[0]["method"], "session/set_config_option");
        assert_eq!(opened.outgoing[0]["params"]["configId"], "model");
        assert_eq!(
            opened.outgoing[0]["params"]["value"],
            "anthropic/claude-sonnet-5-5"
        );
        let id = opened.outgoing[0]["id"].clone();
        let after_model = sess.on_message(&json!({"id":id,"result":{}}));
        assert_eq!(after_model.outgoing[0]["params"]["configId"], "mode");
        assert_eq!(after_model.outgoing[0]["params"]["value"], "plan");
        let id = after_model.outgoing[0]["id"].clone();
        let after_mode =
            sess.on_message(&json!({"id":id,"error":{"code":-32602,"message":"nope"}}));
        // a failing setup request does not block the thread: the queued prompt goes out
        assert_eq!(after_mode.outgoing[0]["method"], "session/prompt");
        assert_eq!(after_mode.outgoing[0]["params"]["prompt"][0]["text"], "hi");
    }

    #[test]
    fn set_model_fallback_without_config_options() {
        let mut c = cfg();
        c.model = Some("m2".into());
        let mut sess = AcpSession::new(&c);
        sess.start();
        sess.on_message(&json!({"id":0,"result":{}}));
        let opened = sess.on_message(&json!({"id":1,"result":{"sessionId":"s","models":{"currentModelId":"m1","availableModels":[]}}}));
        assert_eq!(opened.outgoing[0]["method"], "session/set_model");
        assert_eq!(opened.outgoing[0]["params"]["modelId"], "m2");
    }

    #[test]
    fn streaming_updates_map_to_events() {
        let (mut sess, _) = ready(&cfg());
        let sent = sess.user_message("go");
        assert_eq!(sent.events, vec![AgentEvent::Status(AgentStatus::Working)]);
        assert_eq!(sent.outgoing[0]["method"], "session/prompt");
        let thought = update(
            &mut sess,
            json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"hm"}}),
        );
        assert_eq!(
            thought.events,
            vec![AgentEvent::Thinking {
                text: "hm".into(),
                delta: true
            }]
        );
        let msg = update(
            &mut sess,
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hel"}}),
        );
        assert_eq!(
            msg.events,
            vec![AgentEvent::Text {
                text: "Hel".into(),
                delta: true
            }]
        );
        let user = update(
            &mut sess,
            json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"echo"}}),
        );
        assert!(user.events.is_empty());
        let plan = update(
            &mut sess,
            json!({"sessionUpdate":"plan","entries":[
            {"content":"a","priority":"high","status":"completed"},
            {"content":"b","priority":"low","status":"in_progress"},
            {"content":"c","priority":"low","status":"pending"}]}),
        );
        assert_eq!(
            plan.events,
            vec![AgentEvent::Plan {
                tasks: vec![
                    ("a".into(), TaskState::Done),
                    ("b".into(), TaskState::InProgress),
                    ("c".into(), TaskState::Pending)
                ]
            }]
        );
    }

    #[test]
    fn tool_call_lifecycle() {
        let (mut sess, _) = ready(&cfg());
        let c = update(
            &mut sess,
            json!({"sessionUpdate":"tool_call","toolCallId":"t1","title":"bash","kind":"execute","status":"pending","rawInput":{"command":"ls"}}),
        );
        assert_eq!(
            c.events,
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                kind: ToolKind::Command,
                title: "bash".into(),
                input_json: json!({"command":"ls"})
            }]
        );
        let run = update(
            &mut sess,
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"in_progress"}),
        );
        assert!(run.events.is_empty());
        let done = update(
            &mut sess,
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed",
            "content":[{"type":"content","content":{"type":"text","text":"a.txt\nb.txt"}}]}),
        );
        assert_eq!(
            done.events,
            vec![AgentEvent::ToolResult {
                id: "t1".into(),
                ok: true,
                summary: "a.txt\nb.txt".into()
            }]
        );
        let dup = update(
            &mut sess,
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed"}),
        );
        assert!(dup.events.is_empty(), "result only once");
        // update without a prior announcement synthesizes the call, then fails it
        let orphan = update(
            &mut sess,
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t2","status":"failed","kind":"read","title":"read","rawOutput":{"error":"boom"}}),
        );
        assert!(
            matches!(&orphan.events[0], AgentEvent::ToolCall { id, kind: ToolKind::Read, .. } if id == "t2")
        );
        assert_eq!(
            orphan.events[1],
            AgentEvent::ToolResult {
                id: "t2".into(),
                ok: false,
                summary: "boom".into()
            }
        );
    }

    #[test]
    fn prompt_response_emits_usage_with_cost_delta_and_done() {
        let (mut sess, _) = ready(&cfg());
        let sent = sess.user_message("go");
        let pid = sent.outgoing[0]["id"].clone();
        update(
            &mut sess,
            json!({"sessionUpdate":"usage_update","used":100,"size":200000,"cost":{"amount":0.25,"currency":"USD"}}),
        );
        let done = sess.on_message(&json!({"id":pid,"result":{"stopReason":"end_turn","usage":{
            "totalTokens":50,"inputTokens":10,"outputTokens":20,"thoughtTokens":5,"cachedReadTokens":7,"cachedWriteTokens":3}}}));
        assert_eq!(
            done.events,
            vec![
                AgentEvent::Usage {
                    input: 10,
                    output: 25,
                    cache_create: 3,
                    cache_read: 7,
                    cost_usd: Some(0.25),
                    context_window: Some(200000)
                },
                AgentEvent::Status(AgentStatus::Done),
            ]
        );
        // second turn: cumulative 0.40 -> increment 0.15
        let sent = sess.user_message("again");
        let pid = sent.outgoing[0]["id"].clone();
        update(
            &mut sess,
            json!({"sessionUpdate":"usage_update","used":1,"size":200000,"cost":{"amount":0.40,"currency":"USD"}}),
        );
        let done = sess.on_message(&json!({"id":pid,"result":{"stopReason":"end_turn"}}));
        match &done.events[0] {
            AgentEvent::Usage {
                cost_usd: Some(c),
                input: 0,
                ..
            } => assert!((c - 0.15).abs() < 1e-9),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn non_usd_cost_is_ignored_and_refusal_is_error() {
        let (mut sess, _) = ready(&cfg());
        let sent = sess.user_message("go");
        let pid = sent.outgoing[0]["id"].clone();
        update(
            &mut sess,
            json!({"sessionUpdate":"usage_update","used":1,"size":2,"cost":{"amount":9.0,"currency":"EUR"}}),
        );
        let done = sess.on_message(&json!({"id":pid,"result":{"stopReason":"refusal"}}));
        assert!(matches!(
            &done.events[..],
            [AgentEvent::Status(AgentStatus::Error(_))]
        ));
    }

    #[test]
    fn messages_sent_while_busy_are_queued_in_order() {
        let (mut sess, _) = ready(&cfg());
        let first = sess.user_message("one");
        let pid = first.outgoing[0]["id"].clone();
        let second = sess.user_message("two");
        assert!(second.outgoing.is_empty());
        let done = sess.on_message(&json!({"id":pid,"result":{"stopReason":"end_turn"}}));
        assert_eq!(done.outgoing[0]["params"]["prompt"][0]["text"], "two");
        assert!(
            !done.events.contains(&AgentEvent::Status(AgentStatus::Done)),
            "still working on the queued message"
        );
    }

    fn perm_request(id: i64, kind: &str) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{
            "sessionId":"s1",
            "toolCall":{"toolCallId":"t1","title":"bash","kind":kind,"rawInput":{"command":"rm -rf x"}},
            "options":[
                {"optionId":"once","kind":"allow_once","name":"Allow once"},
                {"optionId":"always","kind":"allow_always","name":"Always"},
                {"optionId":"reject","kind":"reject_once","name":"Reject"}]}})
    }

    #[test]
    fn permission_round_trip() {
        let (mut sess, _) = ready(&cfg());
        let req = sess.on_message(&perm_request(7, "execute"));
        assert!(req.outgoing.is_empty());
        let AgentEvent::ApprovalRequest { id, tool, detail } = &req.events[0] else {
            panic!("{:?}", req.events)
        };
        assert_eq!(tool, "bash");
        assert_eq!(detail, "bash: rm -rf x");
        assert_eq!(
            req.events[1],
            AgentEvent::Status(AgentStatus::WaitingForInput)
        );
        let ans = sess.approve(id, true).unwrap();
        assert_eq!(ans.outgoing[0]["id"], 7);
        assert_eq!(
            ans.outgoing[0]["result"]["outcome"],
            json!({"outcome":"selected","optionId":"once"})
        );
        assert!(sess.approve(id, true).is_err(), "answered once");

        let req = sess.on_message(&perm_request(8, "execute"));
        let AgentEvent::ApprovalRequest { id, .. } = &req.events[0] else {
            panic!()
        };
        let ans = sess.approve(id, false).unwrap();
        assert_eq!(ans.outgoing[0]["result"]["outcome"]["optionId"], "reject");

        let req = sess.on_message(&perm_request(9, "execute"));
        let AgentEvent::ApprovalRequest { id, .. } = &req.events[0] else {
            panic!()
        };
        let ans = sess.approve_with(id, true, true).unwrap();
        assert_eq!(ans.outgoing[0]["result"]["outcome"]["optionId"], "always");
    }

    #[test]
    fn permission_without_matching_option_is_cancelled() {
        let (mut sess, _) = ready(&cfg());
        let mut r = perm_request(3, "execute");
        r["params"]["options"] = json!([{"optionId":"o","kind":"allow_once"}]);
        let req = sess.on_message(&r);
        let AgentEvent::ApprovalRequest { id, .. } = &req.events[0] else {
            panic!()
        };
        let ans = sess.approve(id, false).unwrap();
        assert_eq!(
            ans.outgoing[0]["result"]["outcome"],
            json!({"outcome":"cancelled"})
        );
    }

    #[test]
    fn permission_modes_auto_answer() {
        for (mode, kind, expect) in [
            (PermissionMode::Full, "execute", Some("once")),
            (PermissionMode::AcceptEdits, "edit", Some("once")),
            (PermissionMode::AcceptEdits, "execute", None),
            (PermissionMode::ReadOnly, "edit", Some("reject")),
            (PermissionMode::ReadOnly, "execute", Some("reject")),
            (PermissionMode::ReadOnly, "read", None),
            (PermissionMode::Ask, "edit", None),
        ] {
            let mut c = cfg();
            c.permission_mode = mode;
            let (mut sess, _) = ready(&c);
            let req = sess.on_message(&perm_request(1, kind));
            match expect {
                Some(opt) => {
                    // an automatic refusal is never silent
                    let refused = opt == "reject";
                    assert_eq!(
                        req.events
                            .iter()
                            .filter(|e| matches!(e, AgentEvent::PolicyDenied { .. }))
                            .count(),
                        usize::from(refused),
                        "{mode:?}/{kind}: {:?}",
                        req.events
                    );
                    assert_eq!(req.events.len(), usize::from(refused), "{mode:?}/{kind}");
                    assert_eq!(
                        req.outgoing[0]["result"]["outcome"]["optionId"], opt,
                        "{mode:?}/{kind}"
                    );
                }
                None => assert!(
                    matches!(req.events[0], AgentEvent::ApprovalRequest { .. }),
                    "{mode:?}/{kind}"
                ),
            }
        }
    }

    fn perm_cmd(id: i64, kind: &str, command: &str) -> Value {
        let mut r = perm_request(id, kind);
        r["params"]["toolCall"]["rawInput"] = json!({ "command": command });
        r
    }

    fn read_only() -> ThreadConfig {
        let mut c = cfg();
        c.permission_mode = PermissionMode::ReadOnly;
        c
    }

    fn chosen(step: &Step) -> Option<String> {
        step.outgoing
            .first()
            .and_then(|m| m["result"]["outcome"]["optionId"].as_str())
            .map(str::to_string)
    }

    fn denied(step: &Step) -> Vec<(String, String, String, bool)> {
        step.events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::PolicyDenied {
                    tool,
                    command,
                    reason,
                    blocked,
                } => Some((tool.clone(), command.clone(), reason.clone(), *blocked)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn read_only_runs_inspection_commands_without_asking() {
        let (mut sess, _) = ready(&read_only());
        for (n, cmd) in [
            "Get-ChildItem -Recurse -File | Select-Object -First 5",
            "rg -n \"fn main\" crates",
            "git log --oneline -n 10",
            "Get-Content Cargo.toml -TotalCount 20",
        ]
        .into_iter()
        .enumerate()
        {
            let step = sess.on_message(&perm_cmd(10 + n as i64, "execute", cmd));
            assert!(step.events.is_empty(), "{cmd}: {:?}", step.events);
            assert_eq!(chosen(&step).as_deref(), Some("once"), "{cmd}");
        }
    }

    #[test]
    fn read_only_refusal_of_a_command_is_visible() {
        let (mut sess, _) = ready(&read_only());
        let step = sess.on_message(&perm_cmd(7, "execute", "Remove-Item -Recurse src"));
        assert_eq!(chosen(&step).as_deref(), Some("reject"));
        let d = denied(&step);
        assert_eq!(d.len(), 1, "{:?}", step.events);
        let (tool, command, reason, blocked) = &d[0];
        assert_eq!(tool, "bash");
        assert_eq!(command, "Remove-Item -Recurse src");
        assert!(reason.starts_with("solo lectura"), "{reason}");
        assert!(!blocked);
        // a redirection hides inside an otherwise harmless command
        let step = sess.on_message(&perm_cmd(8, "execute", "Get-ChildItem > out.txt"));
        assert_eq!(chosen(&step).as_deref(), Some("reject"));
        assert_eq!(denied(&step).len(), 1);
    }

    #[test]
    fn read_only_credential_files_are_hard_blocked() {
        let (mut sess, _) = ready(&read_only());
        let step = sess.on_message(&perm_cmd(7, "execute", "Get-Content .env"));
        assert_eq!(chosen(&step).as_deref(), Some("reject"));
        let d = denied(&step);
        assert_eq!(d.len(), 1);
        assert!(d[0].3, "blocked: {:?}", d[0]);
        assert!(d[0].2.starts_with("solo lectura"), "{}", d[0].2);
    }

    #[test]
    fn read_only_reads_the_command_from_the_title_when_there_is_no_raw_input() {
        let (mut sess, _) = ready(&read_only());
        let mut r = perm_request(3, "execute");
        r["params"]["toolCall"] =
            json!({"toolCallId":"t","title":"git status -s","kind":"execute"});
        let step = sess.on_message(&r);
        assert_eq!(chosen(&step).as_deref(), Some("once"));
        // a title the agent cut short is not the command that will run
        let mut r = perm_request(4, "execute");
        r["params"]["toolCall"] =
            json!({"toolCallId":"t","title":"git log --format=abcdefghijkl…","kind":"execute"});
        let step = sess.on_message(&r);
        assert_eq!(chosen(&step).as_deref(), Some("reject"));
        assert_eq!(denied(&step).len(), 1);
        // a raw input that is not text (argv) cannot be checked: it wins over a harmless title
        let mut r = perm_request(5, "execute");
        r["params"]["toolCall"] = json!({"toolCallId":"t","title":"git status","kind":"execute",
            "rawInput":{"command":["rm","-rf","x"]}});
        let step = sess.on_message(&r);
        assert_eq!(chosen(&step).as_deref(), Some("reject"));
        // raw input and title disagree: the raw input is what runs
        let mut r = perm_request(6, "execute");
        r["params"]["toolCall"] = json!({"toolCallId":"t","title":"git status","kind":"execute",
            "rawInput":{"command":"Remove-Item x"}});
        let step = sess.on_message(&r);
        assert_eq!(chosen(&step).as_deref(), Some("reject"));
    }

    #[test]
    fn read_only_edit_requests_and_writes_are_refused_visibly() {
        let (mut sess, _) = ready(&read_only());
        let step = sess.on_message(&perm_request(2, "edit"));
        assert_eq!(chosen(&step).as_deref(), Some("reject"));
        let d = denied(&step);
        assert_eq!(d.len(), 1, "{:?}", step.events);
        assert!(d[0].2.starts_with("solo lectura"));
        let path = std::env::temp_dir().join("x.txt");
        let step = sess.on_message(
            &json!({"jsonrpc":"2.0","id":9,"method":"fs/write_text_file",
            "params":{"sessionId":"s1","path":path,"content":"x"}}),
        );
        assert!(step.outgoing[0].get("error").is_some());
        let d = denied(&step);
        assert_eq!(d.len(), 1, "{:?}", step.events);
        assert_eq!(d[0].0, "write_text_file");
        assert!(d[0].2.starts_with("solo lectura"));
    }

    #[test]
    fn a_reject_without_a_reject_option_still_says_what_happened() {
        let (mut sess, _) = ready(&read_only());
        let mut r = perm_cmd(3, "execute", "Remove-Item x");
        r["params"]["options"] = json!([{"optionId":"o","kind":"allow_once"}]);
        let step = sess.on_message(&r);
        assert_eq!(
            step.outgoing[0]["result"]["outcome"],
            json!({"outcome":"cancelled"})
        );
        assert_eq!(denied(&step).len(), 1);
    }

    #[test]
    fn unusual_stop_reasons_are_reported_before_done() {
        for reason in ["max_tokens", "max_turn_requests", "cancelled"] {
            let (mut sess, _) = ready(&cfg());
            sess.user_message("go");
            let done = sess.on_message(&json!({"id":2,"result":{"stopReason":reason}}));
            assert_eq!(
                done.events,
                vec![
                    AgentEvent::TurnEnded {
                        stop_reason: reason.into()
                    },
                    AgentEvent::Status(AgentStatus::Done)
                ],
                "{reason}"
            );
        }
        // a normal end says nothing extra
        let (mut sess, _) = ready(&cfg());
        sess.user_message("go");
        let done = sess.on_message(&json!({"id":2,"result":{"stopReason":"end_turn"}}));
        assert_eq!(done.events, vec![AgentEvent::Status(AgentStatus::Done)]);
    }

    #[test]
    fn interrupt_cancels_turn_and_open_requests() {
        let (mut sess, _) = ready(&cfg());
        sess.user_message("go");
        sess.on_message(&perm_request(5, "execute"));
        sess.user_message("queued");
        let step = sess.interrupt().unwrap();
        assert!(step
            .outgoing
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("session/cancel")));
        let cancelled = step.outgoing.iter().find(|m| m["id"] == 5).unwrap();
        assert_eq!(
            cancelled["result"]["outcome"],
            json!({"outcome":"cancelled"})
        );
        // the agent ends the prompt with `cancelled`; the dropped queue is not dispatched
        let done = sess.on_message(&json!({"id":2,"result":{"stopReason":"cancelled"}}));
        assert!(done.outgoing.is_empty());
        assert_eq!(done.events, vec![AgentEvent::Status(AgentStatus::Done)]);
    }

    #[test]
    fn idle_interrupt_sends_nothing() {
        let (mut sess, _) = ready(&cfg());
        assert!(sess.interrupt().unwrap().outgoing.is_empty());
    }

    #[test]
    fn auth_required_is_reported() {
        let mut sess = AcpSession::new(&cfg());
        sess.start();
        sess.on_message(&json!({"id":0,"result":{"authMethods":[{"id":"opencode-login"}]}}));
        let r = sess.on_message(
            &json!({"id":1,"error":{"code":-32000,"message":"Authentication required"}}),
        );
        match &r.events[0] {
            AgentEvent::Status(AgentStatus::Error(m)) => {
                assert!(m.contains("opencode-login"), "{m}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn resume_prefers_resume_then_load_then_new() {
        let mut c = cfg();
        c.resume_session = Some("old".into());
        // resume capability
        let mut sess = AcpSession::new(&c);
        sess.start();
        let r = sess.on_message(&json!({"id":0,"result":{"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"resume":{}}}}}));
        assert_eq!(r.outgoing[0]["method"], "session/resume");
        assert_eq!(r.outgoing[0]["params"]["sessionId"], "old");
        // load only: replayed history is swallowed until the response
        let mut sess = AcpSession::new(&c);
        sess.start();
        let r =
            sess.on_message(&json!({"id":0,"result":{"agentCapabilities":{"loadSession":true}}}));
        assert_eq!(r.outgoing[0]["method"], "session/load");
        let replay = update(
            &mut sess,
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old"}}),
        );
        assert!(replay.events.is_empty());
        let opened = sess.on_message(&json!({"id":1,"result":{}}));
        assert_eq!(
            opened.events[0],
            AgentEvent::SessionStarted {
                session_id: "old".into(),
                model: None
            }
        );
        // neither
        let mut sess = AcpSession::new(&c);
        sess.start();
        let r = sess.on_message(&json!({"id":0,"result":{}}));
        assert_eq!(r.outgoing[0]["method"], "session/new");
    }

    #[test]
    fn unknown_agent_requests_get_method_not_found() {
        let (mut sess, _) = ready(&cfg());
        let r = sess
            .on_message(&json!({"jsonrpc":"2.0","id":"x1","method":"terminal/create","params":{}}));
        assert_eq!(r.outgoing[0]["id"], "x1");
        assert_eq!(r.outgoing[0]["error"]["code"], ERR_METHOD_NOT_FOUND);
    }

    // -- fs ------------------------------------------------------------------

    fn workspace(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agents_driver_acp_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        dir
    }

    #[test]
    fn fs_read_is_confined_to_cwd() {
        let ws = workspace("read");
        std::fs::write(ws.join("a.txt"), "l1\nl2\nl3\n").unwrap();
        let outside = std::env::temp_dir().join("agents_driver_acp_read_outside.txt");
        std::fs::write(&outside, "secret").unwrap();
        let (mut sess, _) = ready(&ThreadConfig::new(&ws));
        let ask = |sess: &mut AcpSession, params: Value| {
            sess.on_message(
                &json!({"jsonrpc":"2.0","id":99,"method":"fs/read_text_file","params":params}),
            )
            .outgoing
            .remove(0)
        };
        let ok = ask(&mut sess, json!({"sessionId":"s1","path":ws.join("a.txt")}));
        assert_eq!(ok["result"]["content"], "l1\nl2\nl3\n");
        let slice = ask(
            &mut sess,
            json!({"sessionId":"s1","path":ws.join("a.txt"),"line":2,"limit":1}),
        );
        assert_eq!(slice["result"]["content"], "l2\n");
        let out = ask(&mut sess, json!({"sessionId":"s1","path":outside}));
        assert_eq!(out["error"]["code"], ERR_INVALID_PARAMS);
        let dotdot = ask(
            &mut sess,
            json!({"sessionId":"s1","path":ws.join("sub").join("..").join("..").join("agents_driver_acp_read_outside.txt")}),
        );
        assert!(dotdot.get("error").is_some(), "{dotdot}");
        let rel = ask(&mut sess, json!({"sessionId":"s1","path":"a.txt"}));
        assert_eq!(rel["error"]["code"], ERR_INVALID_PARAMS);
        let missing = ask(
            &mut sess,
            json!({"sessionId":"s1","path":ws.join("nope.txt")}),
        );
        assert_eq!(missing["error"]["code"], ERR_NOT_FOUND);
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_file(outside);
    }

    #[test]
    fn fs_write_needs_approval_unless_pre_approved_or_full() {
        let ws = workspace("write");
        let target = ws.join("out.txt");
        let write_req = |id: i64, path: &Path, content: &str| json!({"jsonrpc":"2.0","id":id,"method":"fs/write_text_file","params":{"sessionId":"s1","path":path,"content":content}});
        // 1. surfaced as ApprovalRequest, written only after approve(true)
        let (mut sess, _) = ready(&ThreadConfig::new(&ws));
        let r = sess.on_message(&write_req(20, &target, "hello"));
        assert!(r.outgoing.is_empty());
        let AgentEvent::ApprovalRequest { id, tool, .. } = &r.events[0] else {
            panic!("{:?}", r.events)
        };
        assert_eq!(tool, "write_text_file");
        assert!(!target.exists());
        let ans = sess.approve(id, true).unwrap();
        assert_eq!(ans.outgoing[0]["id"], 20);
        assert!(ans.outgoing[0].get("error").is_none());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello");
        // 2. denied
        let r = sess.on_message(&write_req(21, &ws.join("denied.txt"), "x"));
        let AgentEvent::ApprovalRequest { id, .. } = &r.events[0] else {
            panic!()
        };
        let ans = sess.approve(id, false).unwrap();
        assert!(ans.outgoing[0].get("error").is_some());
        assert!(!ws.join("denied.txt").exists());
        // 3. outside cwd: rejected outright, no prompt
        let outside = std::env::temp_dir().join("agents_driver_acp_write_outside.txt");
        let r = sess.on_message(&write_req(22, &outside, "x"));
        assert!(r.events.is_empty());
        assert_eq!(r.outgoing[0]["error"]["code"], ERR_INVALID_PARAMS);
        assert!(!outside.exists());
        // 4. a path approved via session/request_permission is written without a second prompt
        let mut p = perm_request(30, "edit");
        p["params"]["toolCall"]["rawInput"] = json!({"filepath": ws.join("sub").join("e.txt")});
        let r = sess.on_message(&p);
        let AgentEvent::ApprovalRequest { id, .. } = &r.events[0] else {
            panic!()
        };
        sess.approve(id, true).unwrap();
        let r = sess.on_message(&write_req(31, &ws.join("sub").join("e.txt"), "edited"));
        assert!(r.events.is_empty());
        assert!(r.outgoing[0].get("error").is_none());
        assert_eq!(
            std::fs::read_to_string(ws.join("sub").join("e.txt")).unwrap(),
            "edited"
        );
        // 5. Full mode writes straight away; ReadOnly refuses
        let mut c = ThreadConfig::new(&ws);
        c.permission_mode = PermissionMode::Full;
        let (mut full, _) = ready(&c);
        let r = full.on_message(&write_req(40, &ws.join("full.txt"), "f"));
        assert!(r.events.is_empty() && ws.join("full.txt").exists());
        c.permission_mode = PermissionMode::ReadOnly;
        let (mut ro, _) = ready(&c);
        let r = ro.on_message(&write_req(41, &ws.join("ro.txt"), "f"));
        assert!(r.outgoing[0].get("error").is_some() && !ws.join("ro.txt").exists());
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn session_new_models_are_listed_and_effort_support_is_per_agent() {
        let line = include_str!("../../tests/fixtures/opencode_acp_handshake.jsonl")
            .lines()
            .nth(1)
            .unwrap();
        let v: Value = serde_json::from_str(line).unwrap();
        let models = parse_models(&v["result"]);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "opencode/big-pickle");
        assert_eq!(models[0].label, "OpenCode/Big Pickle");
        // The `model` config option alone is enough.
        let only_opt = serde_json::json!({"configOptions":[{"id":"model","options":[{"value":"m1","name":"M One"}]}]});
        assert_eq!(parse_models(&only_opt)[0].label, "M One");
        assert!(parse_models(&serde_json::json!({})).is_empty());

        assert!(crate::is_antigravity(r#""C:\Users\x\AppData\agy.exe" acp"#));
        assert!(crate::is_antigravity("agy"));
        assert!(!crate::is_antigravity("gemini --acp"));
        assert!(crate::supports_effort(&AgentKind::ClaudeCode));
        assert!(crate::supports_effort(&AgentKind::Codex));
        assert!(!crate::supports_effort(&AgentKind::OpenCode));
        assert!(!crate::supports_effort(&AgentKind::Acp {
            command: "gemini --acp".into()
        }));
    }

    // -- Antigravity (agy) ----------------------------------------------------

    /// Replay the recorded `agy acp` handshake for `cfg`; returns the events of `session/new`
    /// and every setup request the client sent afterwards, in order.
    fn agy_replay(cfg: &ThreadConfig) -> (AcpSession, Vec<AgentEvent>, Vec<(String, Value)>) {
        let msgs = fixture("antigravity_acp_handshake.jsonl");
        let mut sess = AcpSession::new(cfg);
        sess.start();
        let a = sess.on_message(&msgs[0]);
        assert_eq!(a.outgoing[0]["method"], "session/new");
        let mut step = sess.on_message(&msgs[1]);
        let events = std::mem::take(&mut step.events);
        let mut sent = Vec::new();
        while let Some(m) = step.outgoing.pop() {
            sent.push((
                m["method"].as_str().unwrap().to_string(),
                m["params"].clone(),
            ));
            step = sess.on_message(&json!({"jsonrpc":"2.0","id":m["id"],"result":{}}));
        }
        // the notifications that follow only report commands, modes and context, nothing else
        for m in &msgs[2..] {
            assert!(sess.on_message(m).events.iter().all(|e| matches!(
                e,
                AgentEvent::Commands { .. } | AgentEvent::Modes { .. } | AgentEvent::Context(_)
            )));
        }
        (sess, events, sent)
    }

    #[test]
    fn recorded_antigravity_handshake_lists_models_with_efforts() {
        let (sess, ev, sent) = agy_replay(&cfg());
        assert!(sent.is_empty(), "defaults need no setup request: {sent:?}");
        assert_eq!(
            sess.session_id(),
            Some("00000000-0000-4000-8000-000000000001")
        );
        assert_eq!(sess.modes, vec!["default", "accept-edits", "auto", "plan"]);
        assert_eq!(
            sess.auth_methods,
            vec![
                "oauth-personal",
                "oauth-business",
                "gemini-api-key",
                "agent-platform"
            ]
        );
        assert!(sess.can_load && sess.can_resume);
        assert_eq!(sess.context_size, Some(1_048_576));
        assert_eq!(
            ev[0],
            AgentEvent::SessionStarted {
                session_id: "00000000-0000-4000-8000-000000000001".into(),
                model: Some("gemini-4-neon".into())
            }
        );
        let AgentEvent::Models { models, current } = &ev[1] else {
            panic!("no Models: {ev:?}")
        };
        assert_eq!(current.as_deref(), Some("gemini-4-neon"));
        assert_eq!(models.len(), 9);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].label, "Gemini 4 Neon");
        assert_eq!(models[0].efforts, ["low", "medium", "high", "xhigh"]);
        assert_eq!(models[0].default_effort.as_deref(), Some("high"));
        let opus = models.iter().find(|m| m.id == "claude-opus-5-5").unwrap();
        assert_eq!(
            opus.efforts,
            ["low", "medium", "high"],
            "only the variants the agent lists"
        );
        assert_eq!(opus.default_effort.as_deref(), Some("high"));
        let oss = models
            .iter()
            .find(|m| m.id == "gpt-oss-120b-medium")
            .unwrap();
        assert!(oss.efforts.is_empty());
        let orch = models
            .iter()
            .find(|m| m.id == "gemini-pro-orchestrator-neon")
            .unwrap();
        assert!(orch.efforts.is_empty());
    }

    #[test]
    fn antigravity_model_effort_and_modes_are_session_options() {
        // `<base>-<effort>` (the `agy models` spelling) splits into model + thinking level
        let mut c = cfg();
        c.model = Some("claude-opus-5-5-medium".into());
        let (_, _, sent) = agy_replay(&c);
        let calls: Vec<_> = sent
            .iter()
            .map(|(m, p)| {
                (
                    m.as_str(),
                    p["configId"].as_str().unwrap(),
                    p["value"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            calls,
            [
                ("session/set_config_option", "model", "claude-opus-5-5"),
                ("session/set_config_option", "thought_level", "medium")
            ]
        );
        // explicit effort wins over the suffix; `max` maps to the agent's top level
        c.effort = Some("max".into());
        let (_, _, sent) = agy_replay(&c);
        assert_eq!(
            sent[1].1["value"], "high",
            "opus lists no `xhigh` variant, so `max` stops at `high`"
        );
        c.model = Some("gemini-4-argon".into());
        let (_, _, sent) = agy_replay(&c);
        assert_eq!(
            sent[1].1["value"], "high",
            "argon lists low/medium/high only"
        );
        c.model = Some("gemini-4-hydrogen".into());
        let (_, _, sent) = agy_replay(&c);
        assert_eq!(sent[1].1["value"], "xhigh", "hydrogen has an xhigh variant");
        // no model change: only the thinking level is set (`high` is already current -> nothing)
        c.model = None;
        c.effort = Some("high".into());
        assert!(agy_replay(&c).2.is_empty());
        c.effort = Some("low".into());
        assert_eq!(agy_replay(&c).2[0].1["value"], "low");
    }

    #[test]
    fn antigravity_permission_modes_map_to_agent_modes() {
        let calls = |mode| {
            let mut c = cfg();
            c.permission_mode = mode;
            agy_replay(&c)
                .2
                .iter()
                .map(|(m, p)| {
                    (
                        m.clone(),
                        p["configId"].as_str().unwrap_or("").to_string(),
                        p["value"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let set = |v: &str| {
            vec![(
                "session/set_config_option".to_string(),
                "mode".to_string(),
                v.to_string(),
            )]
        };
        assert_eq!(calls(PermissionMode::Ask), vec![]);
        assert_eq!(calls(PermissionMode::Full), vec![]);
        assert_eq!(calls(PermissionMode::AcceptEdits), set("accept-edits"));
        assert_eq!(calls(PermissionMode::ReadOnly), set("plan"));
    }

    #[test]
    fn antigravity_effort_is_not_a_cli_flag() {
        // `agy acp` rejects --effort (verified), so the command line never carries it.
        let Some(exe) = crate::antigravity::resolve() else {
            return;
        };
        let mut c = cfg();
        c.effort = Some("high".into());
        let line = crate::antigravity::acp_command_line(&exe, None, &[]);
        let cmd = AcpCommand::from_command_line(&line, &c).unwrap();
        assert_eq!(cmd.args, ["acp", "--disable-telemetry"]);
        assert_eq!(cmd.label, "agy");
    }
