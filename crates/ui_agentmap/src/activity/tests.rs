    use super::*;
    use serde_json::Value;

    use chat_core::{
        ApprovalRow, ApprovalState, Block, Message, Role, ThinkingBlock, ToolClass, ToolRun,
        ToolStatus,
    };
    use crate::events_log::LogEvent;
    use crate::tree::NodeStatus;

    fn run(id: &str, class: ToolClass, input: Value, status: ToolStatus, t: i64) -> ToolRun {
        ToolRun {
            id: id.into(),
            kind: match class {
                ToolClass::Command => agents_driver::ToolKind::Command,
                _ => agents_driver::ToolKind::Edit,
            },
            class,
            title: format!("tool {id}"),
            input,
            status,
            summary: None,
            started_ms: t,
            finished_ms: (status != ToolStatus::Running).then_some(t + 1500),
        }
    }

    fn msg(seq: u32, t: i64, blocks: Vec<Block>, streaming: bool) -> Message {
        Message {
            seq,
            role: Role::Assistant,
            created_ms: t,
            blocks,
            usage: None,
            cost: None,
            attachments: vec![],
            checkpoint: None,
            streaming,
        }
    }

    fn user(seq: u32) -> Message {
        Message {
            role: Role::User,
            ..msg(
                seq,
                0,
                vec![Block::Text {
                    text: "haz algo".into(),
                }],
                false,
            )
        }
    }

    const T0: i64 = 1_800_000_000_000;

    fn log(lines: &str) -> Vec<LogEvent> {
        crate::events_log::parse_text(lines)
    }

    #[test]
    fn chat_rows_become_events_in_order() {
        let mut cmd = run(
            "c1",
            ToolClass::Command,
            serde_json::json!({"command": "cargo test -p store"}),
            ToolStatus::Ok,
            T0 + 1_000,
        );
        cmd.summary = Some("test result: ok".into());
        let edit = run(
            "e1",
            ToolClass::Edit,
            serde_json::json!({"file_path": "src/lib.rs", "old_string": "a\nb", "new_string": "a\nb\nc\nd"}),
            ToolStatus::Ok,
            T0 + 2_000,
        );
        let messages = vec![
            user(0),
            msg(
                1,
                T0,
                vec![
                    Block::Thinking(ThinkingBlock {
                        text: "hmm".into(),
                        collapsed: true,
                    }),
                    Block::Text {
                        text: "Voy a probar.".into(),
                    },
                    Block::Command(cmd),
                    Block::Tool(edit),
                    Block::Approval(ApprovalRow {
                        request_id: "r1".into(),
                        tool: "Bash".into(),
                        detail: "git push".into(),
                        state: ApprovalState::Denied,
                        received_ms: T0 + 3_000,
                        decided_ms: Some(T0 + 4_000),
                    }),
                    Block::Text {
                        text: "Listo.".into(),
                    },
                ],
                true,
            ),
        ];
        let ev = chat_events(&messages, true);
        let kinds: Vec<&str> = ev
            .iter()
            .map(|e| match &e.kind {
                ActivityKind::Message { .. } => "msg",
                ActivityKind::Prompt { .. } => "prompt",
                ActivityKind::Command(_) => "cmd",
                ActivityKind::File { .. } => "file",
                ActivityKind::Approval { .. } => "appr",
            })
            .collect();
        assert_eq!(kinds, ["msg", "cmd", "file", "appr", "msg"]);
        assert!(matches!(
            &ev[0].kind,
            ActivityKind::Message {
                streaming: false,
                ..
            }
        ));
        assert!(
            matches!(&ev[4].kind, ActivityKind::Message { text, streaming: true } if text == "Listo.")
        );
        let ActivityKind::Command(c) = &ev[1].kind else {
            panic!()
        };
        assert_eq!(c.command, "cargo test -p store");
        assert_eq!(c.status, CommandStatus::Ok);
        assert_eq!(c.duration_ms, Some(1_500));
        assert_eq!(c.output, "test result: ok");
        assert!(
            matches!(&ev[2].kind, ActivityKind::File { path, added: Some(4), removed: Some(2) } if path == "src/lib.rs")
        );
        assert!(
            matches!(&ev[3].kind, ActivityKind::Approval { outcome: ApprovalOutcome::Denied, subject, .. } if subject == "Bash · git push")
        );
    }

    #[test]
    fn a_command_that_never_reported_is_interrupted_when_the_thread_is_idle() {
        let r = run(
            "c",
            ToolClass::Command,
            serde_json::json!({"command":"sleep 9"}),
            ToolStatus::Running,
            T0,
        );
        let m = vec![msg(1, T0, vec![Block::Command(r)], false)];
        let running = chat_events(&m, true);
        let stopped = chat_events(&m, false);
        assert!(
            matches!(&running[0].kind, ActivityKind::Command(c) if c.status == CommandStatus::Running)
        );
        assert!(
            matches!(&stopped[0].kind, ActivityKind::Command(c) if c.status == CommandStatus::Cancelled)
        );
    }

    #[test]
    fn the_log_folds_into_messages_commands_files_and_approvals() {
        let l = log(&format!(
            r#"{{"t":{a},"type":"message_delta","text":"Voy "}}
{{"t":{b},"type":"message_delta","text":"a probar."}}
{{"t":{c},"type":"tool_start","id":"c1","kind":"command","command":"cargo test"}}
{{"t":{d},"type":"approval","request":"r1","decision":"pending","command":"cargo test"}}
{{"t":{e},"type":"approval","request":"r1","decision":"auto","mode":"allowlist","reason":"en la lista"}}
{{"t":{f},"type":"tool_end","id":"c1","exit_code":101,"duration_ms":3000,"output_tail":"error[E0308]"}}
{{"t":{g},"type":"file_edit","path":"src/a.rs","added":3,"removed":1}}
{{"t":{h},"type":"message_delta","text":"Arreglado"}}
"#,
            a = T0,
            b = T0 + 100,
            c = T0 + 200,
            d = T0 + 300,
            e = T0 + 400,
            f = T0 + 3_200,
            g = T0 + 3_300,
            h = T0 + 3_400
        ));
        let ev = log_events(&l, Some(T0), true);
        assert_eq!(ev.len(), 5, "{ev:#?}");
        assert!(
            matches!(&ev[0].kind, ActivityKind::Message { text, streaming: false } if text == "Voy a probar.")
        );
        let ActivityKind::Command(c) = &ev[1].kind else {
            panic!()
        };
        assert_eq!(
            (c.status, c.exit_code, c.duration_ms),
            (CommandStatus::Failed, Some(101), Some(3000))
        );
        assert_eq!(c.output, "error[E0308]");
        // the approval is one row: asked, then decided
        assert!(
            matches!(&ev[2].kind, ActivityKind::Approval { outcome: ApprovalOutcome::Auto, mode: Some(m), reason: Some(r), subject }
            if m == "allowlist" && r == "en la lista" && subject == "cargo test")
        );
        assert!(matches!(
            &ev[3].kind,
            ActivityKind::File {
                added: Some(3),
                removed: Some(1),
                ..
            }
        ));
        assert!(
            matches!(
                &ev[4].kind,
                ActivityKind::Message {
                    streaming: true,
                    ..
                }
            ),
            "the last message is streaming"
        );
        // not active: nothing streams
        let done = log_events(&l, Some(T0), false);
        assert!(matches!(
            &done[4].kind,
            ActivityKind::Message {
                streaming: false,
                ..
            }
        ));
    }

    #[test]
    fn relative_times_are_anchored_to_the_run_start_and_unknown_ones_keep_order() {
        let l = log(r#"{"t":500,"type":"message_delta","text":"a"}
{"type":"tool_start","id":"x","kind":"command","command":"ls"}
"#);
        let ev = log_events(&l, Some(T0), true);
        assert_eq!(ev[0].t_ms, T0 + 500);
        assert_eq!(ev[1].t_ms, T0 + 500, "no t: the previous one");
    }

    #[test]
    fn a_command_open_when_the_run_ended_is_interrupted() {
        let l =
            log(r#"{"t":1,"type":"tool_start","id":"x","kind":"command","command":"sleep 99"}"#);
        let ev = log_events(&l, Some(T0), false);
        assert!(
            matches!(&ev[0].kind, ActivityKind::Command(c) if c.status == CommandStatus::Cancelled)
        );
    }

    fn chat_cmd(id: &str, t: i64, status: CommandStatus) -> ActivityEvent {
        ActivityEvent::new(
            format!("c:{id}"),
            t,
            ActivityKind::Command(CommandEntry {
                command: "cargo test".into(),
                status,
                exit_code: None,
                duration_ms: None,
                output: String::new(),
                pid: None,
                cpu_pct: None,
                rss_bytes: None,
            }),
        )
    }

    #[test]
    fn the_merge_prefers_chat_messages_and_completes_commands_from_the_log() {
        let chat = vec![
            ActivityEvent::new(
                "m:1.0",
                T0,
                ActivityKind::Message {
                    text: "del chat".into(),
                    streaming: false,
                },
            ),
            chat_cmd("c1", T0 + 10, CommandStatus::Running),
        ];
        let l = log_events(
            &log(&format!(
                r#"{{"t":{a},"type":"message_delta","text":"del log"}}
{{"t":{b},"type":"tool_start","id":"c1","kind":"command","command":"cargo test -p store"}}
{{"t":{c},"type":"tool_end","id":"c1","exit_code":0,"duration_ms":900,"output_tail":"ok"}}
{{"t":{d},"type":"tool_start","id":"c2","kind":"command","command":"git status"}}
"#,
                a = T0 + 5,
                b = T0 + 10,
                c = T0 + 20,
                d = T0 + 30
            )),
            Some(T0),
            true,
        );
        let feed = build_feed(chat, l, true);
        assert_eq!(feed.events.len(), 3, "{:#?}", feed.events);
        assert!(
            matches!(&feed.events[0].kind, ActivityKind::Message { text, .. } if text == "del chat")
        );
        let ActivityKind::Command(c1) = &feed.events[1].kind else {
            panic!()
        };
        assert_eq!(c1.status, CommandStatus::Ok);
        assert_eq!(c1.command, "cargo test -p store");
        assert_eq!(c1.exit_code, Some(0));
        assert_eq!(c1.output, "ok");
        assert!(
            matches!(&feed.events[2].kind, ActivityKind::Command(c) if c.status == CommandStatus::Running && c.command == "git status")
        );
    }

    #[test]
    fn without_chat_messages_the_log_ones_are_used_and_files_prefer_the_log() {
        let chat = vec![
            ActivityEvent::new(
                "f:e1",
                T0,
                ActivityKind::File {
                    path: "a.rs".into(),
                    added: None,
                    removed: None,
                },
            ),
            ActivityEvent::new(
                "a:r0",
                T0,
                ActivityKind::Approval {
                    subject: "x".into(),
                    outcome: ApprovalOutcome::Requested,
                    mode: None,
                    reason: None,
                },
            ),
        ];
        let l = log_events(
            &log(&format!(
                r#"{{"t":{a},"type":"message_delta","text":"hola"}}
{{"t":{b},"type":"file_edit","path":"a.rs","added":2,"removed":0}}
"#,
                a = T0 + 1,
                b = T0 + 2
            )),
            Some(T0),
            false,
        );
        let feed = build_feed(chat, l, false);
        let files: Vec<_> = feed
            .events
            .iter()
            .filter(|e| matches!(e.kind, ActivityKind::File { .. }))
            .collect();
        assert_eq!(files.len(), 1);
        assert!(matches!(
            &files[0].kind,
            ActivityKind::File { added: Some(2), .. }
        ));
        assert!(
            feed.events
                .iter()
                .any(|e| matches!(&e.kind, ActivityKind::Message { text, .. } if text == "hola"))
        );
        // no approvals in the log: the chat's stay
        assert!(
            feed.events
                .iter()
                .any(|e| matches!(e.kind, ActivityKind::Approval { .. }))
        );
    }

    #[test]
    fn the_feed_is_capped_to_the_newest_events_and_secrets_are_redacted() {
        let mut chat: Vec<ActivityEvent> = (0..MAX_EVENTS as i64 + 40)
            .map(|i| chat_cmd(&format!("c{i}"), T0 + i, CommandStatus::Ok))
            .collect();
        if let ActivityKind::Command(c) = &mut chat[MAX_EVENTS + 39].kind {
            c.output = "token=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789\nlinea".into();
        }
        let feed = build_feed(chat, vec![], false);
        assert_eq!(feed.events.len(), MAX_EVENTS);
        assert_eq!(feed.dropped, 40);
        assert_eq!(
            feed.events[0].id, "c:c40",
            "the oldest ones are the ones dropped"
        );
        let ActivityKind::Command(c) = &feed.events.last().unwrap().kind else {
            panic!()
        };
        assert!(
            !c.output.contains("abcdefghijklmnopqrstuvwxyz0123456789"),
            "{}",
            c.output
        );
        assert!(feed.events.iter().all(|e| e.sig != 0));
    }

    #[test]
    fn command_output_keeps_the_last_lines_only() {
        let mut e = chat_cmd("c", T0, CommandStatus::Ok);
        if let ActivityKind::Command(c) = &mut e.kind {
            c.output = (0..100)
                .map(|i| format!("l{i}"))
                .collect::<Vec<_>>()
                .join("\n");
        }
        let feed = build_feed(vec![e], vec![], false);
        let ActivityKind::Command(c) = &feed.events[0].kind else {
            panic!()
        };
        assert_eq!(c.output.lines().count(), OUTPUT_MAX_LINES);
        assert!(c.output.ends_with("l99"));
    }

    #[test]
    fn filters_show_the_right_kinds() {
        let feed = build_feed(
            vec![
                ActivityEvent::new(
                    "m",
                    T0,
                    ActivityKind::Message {
                        text: "x".into(),
                        streaming: false,
                    },
                ),
                chat_cmd("c", T0 + 1, CommandStatus::Ok),
                ActivityEvent::new(
                    "f",
                    T0 + 2,
                    ActivityKind::File {
                        path: "a".into(),
                        added: None,
                        removed: None,
                    },
                ),
                ActivityEvent::new(
                    "a",
                    T0 + 3,
                    ActivityKind::Approval {
                        subject: "s".into(),
                        outcome: ApprovalOutcome::Allowed,
                        mode: None,
                        reason: None,
                    },
                ),
            ],
            vec![],
            false,
        );
        assert_eq!(feed.visible(ActivityFilter::All), vec![0, 1, 2, 3]);
        assert_eq!(feed.visible(ActivityFilter::Messages), vec![0]);
        assert_eq!(
            feed.visible(ActivityFilter::Commands),
            vec![1, 3],
            "approvals ride with commands"
        );
        assert_eq!(feed.visible(ActivityFilter::Files), vec![2]);
        assert_eq!(feed.counts(), [4, 1, 2, 1]);
    }

    #[test]
    fn approval_words_map_to_outcomes() {
        use ApprovalOutcome::*;
        for (w, o) in [
            ("allowed", Allowed),
            ("Approved", Allowed),
            ("always_profile", Always),
            ("always_run", Always),
            ("auto", Auto),
            ("auto-approved", Auto),
            ("blocked", Blocked),
            ("denied", Denied),
            ("expired", Expired),
            ("pending", Requested),
            ("???", Requested),
        ] {
            assert_eq!(ApprovalOutcome::parse(Some(w)), o, "{w}");
        }
        assert_eq!(ApprovalOutcome::parse(None), Requested);
    }

    #[test]
    fn the_live_line_follows_the_log_and_the_hint() {
        let mut t = LiveTrack::default();
        assert_eq!(live_line(NodeStatus::Running, &t, &LiveHint::None), None);
        assert_eq!(
            live_line(NodeStatus::Done, &t, &LiveHint::Writing),
            None,
            "only running nodes"
        );
        for ev in log(r#"{"type":"message_delta","text":"a"}
{"type":"tool_start","id":"c1","kind":"command","command":"cargo test -p store"}
"#)
        {
            t.apply(&ev);
        }
        assert_eq!(
            live_line(NodeStatus::Running, &t, &LiveHint::None).as_deref(),
            Some("ejecutando `cargo test -p store`")
        );
        t.apply(&LogEvent::ToolEnd {
            t: 1,
            id: "c1".into(),
            exit_code: Some(0),
            ok: None,
            duration_ms: None,
            output_tail: None,
        });
        assert_eq!(
            live_line(NodeStatus::Running, &t, &LiveHint::None),
            None,
            "thinking between tools says nothing"
        );
        t.apply(&LogEvent::MessageDelta {
            t: 2,
            text: "x".into(),
        });
        assert_eq!(
            live_line(NodeStatus::Running, &t, &LiveHint::None).as_deref(),
            Some("escribiendo…")
        );
        assert_eq!(
            live_line(
                NodeStatus::Running,
                &LiveTrack::default(),
                &LiveHint::Thinking
            )
            .as_deref(),
            Some("pensando…")
        );
        assert_eq!(
            live_line(
                NodeStatus::Running,
                &LiveTrack::default(),
                &LiveHint::Command("ls -la".into())
            )
            .as_deref(),
            Some("ejecutando `ls -la`")
        );
        // waiting
        t.apply(&LogEvent::Approval {
            t: 3,
            request: "r".into(),
            decision: None,
            mode: None,
            reason: None,
            subject: Some("git push".into()),
        });
        assert_eq!(
            live_line(NodeStatus::Waiting, &t, &LiveHint::None).as_deref(),
            Some("esperando aprobación · `git push`")
        );
        t.apply(&LogEvent::Approval {
            t: 4,
            request: "r".into(),
            decision: Some("allowed".into()),
            mode: None,
            reason: None,
            subject: None,
        });
        assert_eq!(
            live_line(NodeStatus::Waiting, &t, &LiveHint::None).as_deref(),
            Some("esperando aprobación")
        );
    }

    #[test]
    fn the_hint_comes_from_the_newest_streaming_message() {
        let cmd = run(
            "c",
            ToolClass::Command,
            serde_json::json!({"command":"npm test"}),
            ToolStatus::Running,
            T0,
        );
        assert_eq!(
            live_hint(&[msg(1, T0, vec![Block::Command(cmd)], true)]),
            LiveHint::Command("npm test".into())
        );
        assert_eq!(
            live_hint(&[msg(
                1,
                T0,
                vec![Block::Text {
                    text: "hola".into()
                }],
                true
            )]),
            LiveHint::Writing
        );
        assert_eq!(
            live_hint(&[msg(
                1,
                T0,
                vec![Block::Text {
                    text: "hola".into()
                }],
                false
            )]),
            LiveHint::None,
            "a finished message says nothing"
        );
        assert_eq!(live_hint(&[user(0)]), LiveHint::None);
    }

    fn child(pid: u32, start: i64, end: Option<i64>, code: Option<i32>) -> ExternalChild {
        ExternalChild {
            pid,
            cmdline_redacted: format!(
                "cargo test --token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789 {pid}"
            ),
            started_ms: start,
            ended_ms: end,
            exit_code: code,
            cpu_pct: Some(12.0),
            rss_bytes: 50 << 20,
        }
    }

    #[test]
    fn external_children_are_commands_in_progress() {
        let kids = vec![
            child(10, T0, Some(T0 + 4_000), Some(0)),
            child(11, T0 + 5_000, None, None),
            child(12, T0 + 1, Some(T0 + 2), Some(2)),
        ];
        let feed = external_feed(&kids, T0 + 9_000, true);
        assert!(feed.external && feed.active);
        assert_eq!(feed.events.len(), 3);
        let by_pid = |pid: u32| {
            feed.events
                .iter()
                .find_map(|e| match &e.kind {
                    ActivityKind::Command(c) if c.pid == Some(pid) => Some(c.clone()),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(by_pid(10).status, CommandStatus::Ok);
        assert_eq!(by_pid(10).duration_ms, Some(4_000));
        let live = by_pid(11);
        assert_eq!(live.status, CommandStatus::Running);
        assert_eq!(live.duration_ms, Some(4_000), "runs until now");
        assert_eq!(live.rss_bytes, Some(50 << 20));
        assert_eq!(live.cpu_pct, Some(12.0));
        assert!(
            !live
                .command
                .contains("abcdefghijklmnopqrstuvwxyz0123456789"),
            "redacted: {}",
            live.command
        );
        assert_eq!(by_pid(12).status, CommandStatus::Failed);
        assert_eq!(by_pid(12).cpu_pct, None, "finished processes show no CPU");
        let line = external_live_line(&kids).unwrap();
        assert!(line.starts_with("ejecutando `cargo test"), "{line}");
        assert_eq!(external_live_line(&kids[..1]), None);
    }

    #[test]
    fn diff_keys_splices_the_smallest_range() {
        assert_eq!(diff_keys(&[1, 2, 3], &[1, 2, 3]), None);
        assert_eq!(
            diff_keys(&[1, 2, 3], &[1, 2, 3, 4, 5]),
            Some((3..3, 2)),
            "append"
        );
        assert_eq!(
            diff_keys(&[1, 2, 3], &[1, 9, 3]),
            Some((1..2, 1)),
            "one row changed"
        );
        assert_eq!(diff_keys(&[], &[1, 2]), Some((0..0, 2)));
        assert_eq!(diff_keys(&[1, 2], &[]), Some((0..2, 0)));
        assert_eq!(
            diff_keys(&[1, 2, 3, 4], &[1, 4]),
            Some((1..3, 0)),
            "removed in the middle"
        );
    }

    #[test]
    fn text_helpers() {
        assert_eq!(last_lines("a\nb\nc\nd\n", 2), ("c\nd".to_string(), true));
        assert_eq!(last_lines("a\nb", 3), ("a\nb".to_string(), false));
        assert!(needs_collapse("1\n2\n3\n4"));
        assert!(!needs_collapse("corto"));
        assert!(needs_collapse(&"x".repeat(400)));
        assert_eq!(short("  \nprimera línea\nsegunda", 40), "primera línea");
        assert_eq!(short("abcdefghij", 5), "abcd…");
    }

    #[test]
    fn generic_tool_calls_become_rows_with_their_arguments_and_result() {
        let l = log(&format!(
            r#"{{"t":{a},"type":"tool_start","id":"w1","kind":"other","title":"WebSearch"}}
{{"t":{b},"type":"tool_input","id":"w1","args":"{{\"query\":\"rust\"}}"}}
{{"t":{c},"type":"tool_end","id":"w1","ok":true,"duration_ms":900,"output_tail":"3 resultados"}}
{{"t":{d},"type":"tool_start","id":"e1","kind":"edit","path":"a.rs","title":"a.rs"}}
{{"t":{e},"type":"tool_end","id":"e1","ok":true,"duration_ms":5}}
"#,
            a = T0,
            b = T0 + 10,
            c = T0 + 900,
            d = T0 + 1_000,
            e = T0 + 1_005
        ));
        let ev = log_events(&l, Some(T0), true);
        // the edit has its own `file_edit` row (not in this log): only the generic tool shows here
        assert_eq!(ev.len(), 1, "{ev:#?}");
        let ActivityKind::Command(c) = &ev[0].kind else {
            panic!()
        };
        assert_eq!(c.command, r#"WebSearch  {"query":"rust"}"#);
        assert_eq!((c.status, c.duration_ms), (CommandStatus::Ok, Some(900)));
        assert_eq!(c.output, "3 resultados");
    }
