    use super::*;
    use super::args::control_body;
    use super::driver::{answer_response, deny_message_response, permission_response};
    use serde_json::json;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn parse_fixture(name: &str) -> Vec<AgentEvent> {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(path).unwrap();
        let mut p = ClaudeParser::default();
        text.lines().flat_map(|l| p.parse_line(l)).collect()
    }

    #[test]
    fn recorded_basic_session() {
        let ev = parse_fixture("claude_basic.jsonl");
        assert!(
            matches!(&ev[0], AgentEvent::SessionStarted { session_id, model }
            if session_id.starts_with("00000000") && model.as_deref() == Some("claude-haiku-5-5"))
        );
        assert!(ev.contains(&AgentEvent::Text {
            text: "ok".into(),
            delta: false
        }));
        let usage = ev
            .iter()
            .find_map(|e| match e {
                AgentEvent::Usage {
                    input,
                    output,
                    cache_create,
                    cache_read,
                    cost_usd,
                    context_window,
                } => Some((
                    *input,
                    *output,
                    *cache_create,
                    *cache_read,
                    *cost_usd,
                    *context_window,
                )),
                _ => None,
            })
            .expect("usage");
        assert_eq!((usage.0, usage.1, usage.2, usage.3), (2, 4, 52063, 0));
        assert!((usage.4.unwrap() - 0.2084219).abs() < 1e-9);
        assert_eq!(usage.5, Some(1_000_000));
        assert_eq!(ev.last(), Some(&AgentEvent::Status(AgentStatus::Done)));
        let rl = ev.iter().find_map(|e| match e {
            AgentEvent::RateLimits { windows } => Some(windows.clone()),
            _ => None,
        });
        let rl = rl.expect("rate limits");
        assert_eq!(rl[0].name, "five_hour");
        assert!((rl[0].used_percent - 31.0).abs() < 1e-6);
        assert_eq!(rl[0].window_mins, Some(300));
        // hooks / commands_changed produce nothing
        assert_eq!(
            ev.iter()
                .filter(|e| matches!(e, AgentEvent::SessionStarted { .. }))
                .count(),
            1
        );
    }

    /// Hand-written from the documented SDK message shapes (NOT a live recording).
    #[test]
    fn synthetic_tools_stream() {
        let ev = parse_fixture("claude_tools_synthetic.jsonl");
        let texts: Vec<_> = ev
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Text { text, delta } => Some((text.as_str(), *delta)),
                _ => None,
            })
            .collect();
        // two deltas, and the full assistant text is NOT repeated for the streamed message
        assert_eq!(texts, vec![("Hel", true), ("lo", true), ("Done.", false)]);
        assert!(ev.contains(&AgentEvent::Thinking {
            text: "hmm".into(),
            delta: false
        }));
        assert!(ev.iter().any(|e| matches!(e,
            AgentEvent::ToolCall { id, kind: ToolKind::Read, title, .. }
            if id == "toolu_1" && title == "src/main.rs")));
        assert!(ev.contains(&AgentEvent::ToolResult {
            id: "toolu_1".into(),
            ok: true,
            summary: "fn main() {}".into()
        }));
        assert!(ev.contains(&AgentEvent::ToolResult {
            id: "toolu_2".into(),
            ok: false,
            summary: "exit 1".into()
        }));
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::ToolCall { kind: ToolKind::Command, title, .. } if title == "cargo build")));
        assert!(ev.contains(&AgentEvent::Plan {
            tasks: vec![
                ("Write parser".into(), TaskState::Done),
                ("Write tests".into(), TaskState::InProgress),
                ("Ship".into(), TaskState::Pending),
            ]
        }));
        assert!(ev.contains(&AgentEvent::ApprovalRequest {
            id: "req_1".into(),
            tool: "Bash".into(),
            detail: "rm -rf build".into()
        }));
        assert!(ev.contains(&AgentEvent::Status(AgentStatus::WaitingForInput)));
        assert_eq!(
            ev.last(),
            Some(&AgentEvent::Status(AgentStatus::Error("boom".into())))
        );
    }

    #[test]
    fn approval_input_is_remembered_for_the_response() {
        let pending = Pending::default();
        let mut p = ClaudeParser::new(pending.clone(), Arc::default());
        p.parse_line(r#"{"type":"control_request","request_id":"r9","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"a.txt","content":"x"}}}"#);
        assert_eq!(pending.lock()["r9"].input["file_path"], "a.txt");
        assert_eq!(pending.lock()["r9"].tool, "Write");
        p.parse_line(r#"{"type":"control_cancel_request","request_id":"r9"}"#);
        assert!(pending.lock().is_empty());
    }

    #[test]
    fn approve_with_encodes_each_decision() {
        let req = PendingRequest {
            tool: "Bash".into(),
            input: json!({"command":"cargo test"}),
        };
        let r = |d| permission_response("r1", &req, d);
        assert_eq!(
            r(ApprovalDecision::Allow),
            json!({"type":"control_response","response":{"subtype":"success","request_id":"r1",
                "response":{"behavior":"allow","updatedInput":{"command":"cargo test"}}}})
        );
        assert_eq!(
            r(ApprovalDecision::Deny)["response"]["response"],
            json!({"behavior":"deny","message":"Denied by the user"})
        );
        assert_eq!(
            r(ApprovalDecision::Always)["response"]["response"],
            json!({
                "behavior":"allow",
                "updatedInput":{"command":"cargo test"},
                "updatedPermissions":[{"type":"addRules","rules":[{"toolName":"Bash"}],
                    "behavior":"allow","destination":"session"}]
            })
        );
    }

    #[test]
    fn deny_with_message_carries_the_custom_message() {
        let r = deny_message_response("r2", "Cambia el paso 2");
        assert_eq!(r["type"], "control_response");
        assert_eq!(r["response"]["request_id"], "r2");
        assert_eq!(
            r["response"]["response"],
            json!({"behavior":"deny","message":"Cambia el paso 2"})
        );
    }

    #[test]
    fn answer_response_puts_the_answers_in_updated_input() {
        let req = PendingRequest {
            tool: "AskUserQuestion".into(),
            input: json!({"questions":[{"question":"¿Framework?","header":"Stack",
                "options":[{"label":"React","description":""},{"label":"Vue","description":""}],
                "multiSelect":false}]}),
        };
        let r = answer_response("r7", &req, &json!({"¿Framework?": "React"}));
        assert_eq!(r["type"], "control_response");
        assert_eq!(r["response"]["request_id"], "r7");
        assert_eq!(r["response"]["response"]["behavior"], "allow");
        assert_eq!(
            r["response"]["response"]["updatedInput"]["answers"]["¿Framework?"],
            "React"
        );
        assert_eq!(
            r["response"]["response"]["updatedInput"]["questions"][0]["header"],
            "Stack"
        );
        assert!(r["response"]["response"].get("updatedPermissions").is_none());
    }

    #[test]
    fn interrupted_turn_is_done_not_error() {
        let flag = Arc::new(AtomicBool::new(true));
        let mut p = ClaudeParser::new(Pending::default(), flag);
        let ev = p.parse_line(
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":""}"#,
        );
        assert_eq!(ev, vec![AgentEvent::Status(AgentStatus::Done)]);
    }

    #[test]
    fn garbage_lines_are_ignored() {
        let mut p = ClaudeParser::default();
        assert!(p.parse_line("not json").is_empty());
        assert!(p.parse_line("").is_empty());
        assert!(p.parse_line(r#"{"type":"something_new","x":1}"#).is_empty());
    }

    #[test]
    fn args_mapping() {
        let mut cfg = ThreadConfig::new(".");
        cfg.model = Some("haiku".into());
        cfg.resume_session = Some("abc".into());
        cfg.extra_args = vec!["--effort".into(), "low".into()];
        for (mode, flag) in [
            (PermissionMode::Ask, "default"),
            (PermissionMode::AcceptEdits, "acceptEdits"),
            (PermissionMode::ReadOnly, "plan"),
        ] {
            cfg.permission_mode = mode;
            let a = build_args(&cfg);
            let i = a.iter().position(|x| x == "--permission-mode").unwrap();
            assert_eq!(a[i + 1], flag);
            assert!(a
                .windows(2)
                .any(|w| w == ["--permission-prompt-tool", "stdio"]));
            assert!(a.windows(2).any(|w| w == ["--resume", "abc"]));
            assert!(a.windows(2).any(|w| w == ["--model", "haiku"]));
            assert!(a.ends_with(&["--effort".into(), "low".into()]));
        }
        cfg.permission_mode = PermissionMode::Full;
        let a = build_args(&cfg);
        assert!(a.contains(&"--dangerously-skip-permissions".to_string()));
        // `AskUserQuestion` only exists in the session with a prompt tool.
        assert!(a
            .windows(2)
            .any(|w| w == ["--permission-prompt-tool", "stdio"]));
        assert_eq!(a[0], "-p");
    }

    /// Hand-written from the shapes in the CLI's own schema (init fields recorded live, the rest
    /// from the control-request schema in the binary): NOT a live recording.
    #[test]
    fn init_reports_commands_mcp_and_mode() {
        let ev = parse_fixture("claude_commands_synthetic.jsonl");
        let AgentEvent::Commands {
            commands,
            terminal_only,
        } = &ev[1]
        else {
            panic!("{ev:?}")
        };
        assert_eq!(
            terminal_only,
            &vec!["doctor".to_string(), "mcp".to_string()]
        );
        let pdf = commands.iter().find(|c| c.name == "pdf").unwrap();
        assert_eq!(pdf.origin, CommandOrigin::Skill);
        assert_eq!(commands.len(), 5);
        let AgentEvent::McpServers { servers } = &ev[2] else {
            panic!()
        };
        assert_eq!(servers[1].name, "db");
        assert_eq!(servers[1].status, "failed");
        let AgentEvent::Modes { modes, current } = &ev[3] else {
            panic!()
        };
        assert_eq!(current.as_deref(), Some("default"));
        assert_eq!(modes.len(), 3);
        // commands_changed: objects with descriptions and hints
        let AgentEvent::Commands { commands, .. } = &ev[4] else {
            panic!()
        };
        assert_eq!(commands[0].hint.as_deref(), Some("[instructions]"));
        assert_eq!(commands[1].description, "Ship it");
        assert_eq!(
            ev[5],
            AgentEvent::CommandOutput {
                text: "Total cost: $0.01".into()
            }
        );
    }

    #[test]
    fn control_responses_are_matched_to_their_requests() {
        let reqs = Reqs::default();
        let mut p = ClaudeParser::default().with_reqs(reqs.clone());
        for (id, k) in [
            ("a", ReqKind::Context),
            ("b", ReqKind::McpStatus),
            ("c", ReqKind::SetMode),
            ("d", ReqKind::SetMode),
        ] {
            reqs.lock().insert(id.into(), k);
        }
        let r = |id: &str, body: &str| {
            format!(
                r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{body}}}}}"#
            )
        };
        let ev = p.parse_line(&r(
            "a",
            r#"{"totalTokens":52000,"maxTokens":1000000,"categories":[{"name":"Messages","tokens":10},{"name":"System prompt","tokens":9000},{"name":"Free","tokens":0}]}"#,
        ));
        assert_eq!(
            ev,
            vec![AgentEvent::Context(ContextReport {
                used: 52000,
                max: 1_000_000,
                categories: vec![("System prompt".into(), 9000), ("Messages".into(), 10)],
            })]
        );
        let ev = p.parse_line(&r(
            "b",
            r#"{"mcpServers":[{"name":"gh","status":"connected","tools":[{"name":"issues"}]}]}"#,
        ));
        assert!(matches!(&ev[0], AgentEvent::McpServers { servers }
            if servers[0].tools == vec!["issues".to_string()]));
        let ev = p.parse_line(&r("c", r#"{"mode":"plan"}"#));
        assert_eq!(
            ev,
            vec![AgentEvent::Modes {
                modes: vec![],
                current: Some("plan".into())
            }]
        );
        let ev = p.parse_line(
            r#"{"type":"control_response","response":{"subtype":"error","request_id":"d","error":"nope"}}"#,
        );
        assert_eq!(
            ev,
            vec![AgentEvent::ControlFailed {
                what: "mode".into(),
                reason: "nope".into()
            }]
        );
        // unknown ids (an approval answer echo, someone else's request) are ignored
        assert!(p.parse_line(&r("zz", "{}")).is_empty());
    }

    #[test]
    fn control_request_bodies() {
        let (_, b) = control_body(&ControlRequest::McpToggle {
            server: "gh".into(),
            enabled: false,
        });
        assert_eq!(
            b,
            json!({"subtype":"mcp_toggle","serverName":"gh","enabled":false})
        );
        let (_, b) = control_body(&ControlRequest::SetMode("acceptEdits".into()));
        assert_eq!(
            b,
            json!({"subtype":"set_permission_mode","mode":"acceptEdits"})
        );
        assert_eq!(mode_name(PermissionMode::Full), None);
        assert_eq!(mode_name(PermissionMode::ReadOnly), Some("plan"));
    }

    #[test]
    fn tool_kinds() {
        assert_eq!(tool_kind("Grep"), ToolKind::Search);
        assert_eq!(tool_kind("PowerShell"), ToolKind::Command);
        assert_eq!(tool_kind("mcp__x__y"), ToolKind::Other("mcp__x__y".into()));
    }

    /// Live, no model call: the real CLI must accept our full flag set, stay up
    /// while stdin is open, and exit (reporting `Exited`) once `shutdown` closes stdin.
    #[test]
    #[ignore]
    fn claude_live_spawn_and_shutdown_without_model_call() {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let dir = std::env::temp_dir().join("agents_driver_live_claude_idle");
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = ThreadConfig::new(&dir);
        cfg.permission_mode = PermissionMode::Ask;
        let mut d = ClaudeDriver::spawn(&cfg, tx).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(
            d.child.lock().try_wait().unwrap().is_none(),
            "claude exited early (bad flags?)"
        );
        d.shutdown();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut exited = false;
        while Instant::now() < deadline && !exited {
            match rx.try_recv() {
                Ok(AgentEvent::Exited { .. }) => exited = true,
                Ok(_) => {}
                Err(futures::channel::mpsc::TryRecvError::Closed) => break,
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        assert!(exited, "no Exited event");
    }

    /// Live: spends a few cents of the user's subscription. Run with
    /// `cargo test -p agents_driver -- --ignored claude_live`.
    #[test]
    #[ignore]
    fn claude_live_roundtrip() {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let dir = std::env::temp_dir().join("agents_driver_live_claude");
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = ThreadConfig::new(&dir);
        cfg.model = Some("haiku".into());
        cfg.permission_mode = PermissionMode::ReadOnly;
        cfg.extra_args = vec!["--no-session-persistence".into()];
        let mut d = ClaudeDriver::spawn(&cfg, tx).unwrap();
        d.send("Reply with exactly: ok").unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut text = String::new();
        let mut done = false;
        while Instant::now() < deadline && !done {
            match rx.try_recv() {
                Ok(AgentEvent::Text { text: t, .. }) => text.push_str(&t),
                Ok(AgentEvent::Status(AgentStatus::Done)) => done = true,
                Ok(_) => {}
                Err(futures::channel::mpsc::TryRecvError::Closed) => break,
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        d.shutdown();
        assert!(done, "turn did not finish");
        assert!(text.to_lowercase().contains("ok"), "got {text:?}");
    }

    #[test]
    fn effort_becomes_a_flag_only_for_known_levels() {
        let mut cfg = ThreadConfig::new(".");
        assert!(!build_args(&cfg).contains(&"--effort".to_string()));
        cfg.effort = Some("xhigh".into());
        assert!(build_args(&cfg)
            .windows(2)
            .any(|w| w == ["--effort", "xhigh"]));
        cfg.effort = Some("turbo".into());
        assert!(!build_args(&cfg).contains(&"--effort".to_string()));
    }

    /// Hand-written from the documented SDK message shapes (NOT a live recording): a Task call, its
    /// sub-agent's tools (one repeated message id), a nested Agent call and the closing summaries.
    #[test]
    fn subagent_stream_carries_the_parent_tool_use_id() {
        let ev = parse_fixture("claude_subagent_synthetic.jsonl");
        let sub: Vec<(&str, &SubAgentEvent)> = ev
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SubAgent { parent_id, event } => Some((parent_id.as_str(), event)),
                _ => None,
            })
            .collect();
        // the plain events are still there (the transcript keeps its rows)
        assert!(ev.iter().any(|e| matches!(e,
            AgentEvent::ToolCall { id, kind: ToolKind::Task, .. } if id == "toolu_task1")));
        assert!(ev.iter().any(|e| matches!(e,
            AgentEvent::ToolCall { id, .. } if id == "toolu_r1")));
        // the main thread's own Task call is not a sub-agent event
        assert!(!sub.iter().any(|(_, e)| matches!(e,
            SubAgentEvent::ToolCall { id, .. } if id == "toolu_task1")));
        assert!(sub.iter().any(|(p, e)| *p == "toolu_task1"
            && matches!(e, SubAgentEvent::ToolCall { id, name, title, .. }
                if id == "toolu_r1" && name == "Read" && title == "src/parser.rs")));
        // nested: the Agent call is a tool call of task1, and its Bash belongs to task2
        assert!(sub.iter().any(|(p, e)| *p == "toolu_task1"
            && matches!(e, SubAgentEvent::ToolCall { id, kind: ToolKind::Task, .. } if id == "toolu_task2")));
        assert!(sub.iter().any(|(p, e)| *p == "toolu_task2"
            && matches!(e, SubAgentEvent::ToolCall { name, title, .. }
                if name == "Bash" && title == "cargo test")));
        // usage once per message id (s1 has two content blocks)
        let usages = sub
            .iter()
            .filter(|(p, e)| *p == "toolu_task1" && matches!(e, SubAgentEvent::Usage { .. }))
            .count();
        assert_eq!(usages, 2); // s1 once + s2 once
        assert!(sub.iter().any(|(_, e)| matches!(e,
            SubAgentEvent::Text { text } if text == "Voy a leer el archivo.")));
        assert!(sub.iter().any(|(p, e)| *p == "toolu_task1"
            && matches!(e, SubAgentEvent::ToolResult { id, ok: true, .. } if id == "toolu_r1")));
        // the closing summary is addressed to the Task call that finished
        assert!(sub.iter().any(|(p, e)| *p == "toolu_task1"
            && matches!(e, SubAgentEvent::Totals { tokens: Some(5200), duration_ms: Some(12000), tool_uses: Some(3), result: Some(r) }
                if r == "El parser falla en la linea 12.")));
        assert!(sub.iter().any(|(p, e)| *p == "toolu_task2"
            && matches!(e, SubAgentEvent::Totals { tokens: Some(900), .. })));
    }
