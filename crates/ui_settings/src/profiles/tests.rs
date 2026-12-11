    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    #[test]
    fn every_effort_has_a_spanish_label() {
        let labels: Vec<&str> = EFFORTS.iter().map(|e| effort_label(e)).collect();
        assert_eq!(labels, ["Bajo", "Medio", "Alto", "Muy alto", "Máximo"]);
        assert_eq!(effort_label("otro"), "otro");
    }

    fn full() -> Profile {
        Profile {
            name: "Revisor \"estricto\" \\ ñ".into(),
            description: "Línea 1".into(),
            agent: "acp:gemini --acp".into(),
            model: Some("opus".into()),
            effort: Some("high".into()),
            permission: "ask".into(),
            worktree: true,
            timeout: Some(900),
            budget_tokens: Some(200_000),
            instructions: "Primera línea.\n\n\"\"\"comillas\"\"\" y \\ barra\n\tcon tab\nfin"
                .into(),
            allowed_tools: vec!["Read".into(), "Grep".into()],
            denied_tools: vec!["Bash".into()],
            approvals: Some("allowlist".into()),
            allowed_commands: vec!["cargo *".into(), "git diff *".into()],
            context_files: vec!["docs/PLAN.md".into(), "src/a b.rs".into()],
            output_format: "json".into(),
            output_schema: Some("schemas/out.json".into()),
            category: Some("especializado".into()),
            write_scope: vec!["crates/api/**".into(), "tests/**".into()],
            checks: vec!["cargo check --workspace".into()],
            memory: true,
            wait_for_background: Some(false),
            agent_preamble: Some(false),
        }
    }

    #[test]
    fn toml_round_trips_every_field() {
        let p = full();
        let text = to_toml(&p);
        assert!(text.contains("instructions = \"\"\""), "{text}");
        let back = from_toml(&text).unwrap();
        assert_eq!(
            back,
            Profile {
                instructions: p.instructions.clone(),
                ..p
            }
        );
    }

    #[test]
    fn approvals_and_allowed_commands_are_validated_and_clamped() {
        let ok = Profile {
            name: "A".into(),
            approvals: Some("allowlist".into()),
            allowed_commands: vec!["cargo *".into(), "git diff *".into()],
            ..Profile::default()
        };
        assert!(validate(&ok, &[]).is_empty());
        let bad_mode = Profile {
            approvals: Some("yolo".into()),
            ..ok.clone()
        };
        assert!(
            validate(&bad_mode, &[])
                .iter()
                .any(|i| i.field == "approvals")
        );
        for cmd in [
            "cargo test; rm x",
            "rg a | b",
            "x > y",
            "a && b",
            "`id`",
            "$(id)",
            "",
            "*",
        ] {
            let p = Profile {
                allowed_commands: vec![cmd.into()],
                ..ok.clone()
            };
            assert!(
                validate(&p, &[])
                    .iter()
                    .any(|i| i.field == "allowed_commands"),
                "{cmd:?}"
            );
        }
        // the file keys are known to the strict reader, a typo is not
        assert!(
            from_toml(
                "name = \"x\"
approvals = \"auto\"
allowed_commands = [\"cargo *\"]"
            )
            .is_ok()
        );
        assert!(
            from_toml(
                "name = \"x\"
allow_commands = []"
            )
            .is_err()
        );

        // a profile can only lower Delegación's mode
        let limits = |a: &str| Limits {
            approvals: a.into(),
            ..Limits::default()
        };
        let with = |a: Option<&str>| Profile {
            approvals: a.map(str::to_string),
            ..ok.clone()
        };
        assert_eq!(effective(&with(None), &limits("auto")).approvals, "auto");
        assert_eq!(
            effective(&with(Some("ask")), &limits("auto")).approvals,
            "ask"
        );
        let e = effective(&with(Some("auto")), &limits("ask"));
        assert_eq!(e.approvals, "ask");
        assert!(
            e.notes.iter().any(|n| n.contains("La aprobación se baja")),
            "{:?}",
            e.notes
        );
        let e = effective(
            &Profile {
                allowed_commands: Vec::new(),
                ..with(Some("allowlist"))
            },
            &limits("allowlist"),
        );
        assert!(
            e.notes
                .iter()
                .any(|n| n.contains("Sin comandos permitidos"))
        );
        // an unknown stored value is the careful one
        assert_eq!(
            Limits::from_delegation(&::store::config::Delegation {
                approvals: "???".into(),
                ..Default::default()
            })
            .approvals,
            "ask"
        );
    }

    #[test]
    fn a_minimal_profile_round_trips_and_defaults_apply() {
        let p = Profile {
            name: "Mínimo".into(),
            ..Profile::default()
        };
        let text = to_toml(&p);
        assert!(!text.contains("model"), "{text}");
        assert_eq!(from_toml(&text).unwrap(), p);
        let d = from_toml("name = \"x\"").unwrap();
        assert_eq!(
            (
                d.agent.as_str(),
                d.permission.as_str(),
                d.output_format.as_str()
            ),
            ("claude", "read-only", "text")
        );
    }

    #[test]
    fn reading_normalizes_and_is_strict_with_types() {
        let p = from_toml(
            "name = \"x\"
permission = \"READ_ONLY\"
timeout = \"15m\"",
        )
        .unwrap();
        assert_eq!(p.permission, "read-only");
        assert_eq!(p.timeout, Some(900));
        assert!(from_toml("name = 3").unwrap_err().contains("name"));
        assert!(from_toml("name = \"x\"\nallowed_tools = \"Read\"").is_err());
        assert!(from_toml("name = \"x\"\ntimeout = -5").is_err());
        assert!(from_toml("name = [").unwrap_err().contains("TOML"));
        assert_eq!(parse_duration_text("2h"), Some(7200));
        assert_eq!(parse_duration_text("abc"), None);
    }

    #[test]
    fn claude_agents_convert_explicitly_and_read_only() {
        let md = "---\nname: code-reviewer\ndescription: Reviews code\ntools: Read, Grep, Glob\nmodel: sonnet\n---\nYou are a reviewer.\nBe brief.\n";
        let p = from_claude_md(md, "fallback").unwrap();
        assert_eq!(p.name, "code-reviewer");
        assert_eq!(p.agent, "claude");
        assert_eq!(p.permission, "read-only");
        assert_eq!(p.allowed_tools, vec!["Read", "Grep", "Glob"]);
        assert_eq!(p.model.as_deref(), Some("sonnet"));
        assert!(p.instructions.starts_with("You are a reviewer."));
        assert!(from_claude_md("sin frontmatter", "x").is_err());
    }

    #[test]
    fn slugs_are_safe_file_names() {
        assert_eq!(slug("Revisor de seguridad"), "revisor-de-seguridad");
        assert_eq!(slug("  Docs / API: v2 "), "docs-api-v2");
        assert_eq!(slug("ñandú"), "nandu");
        assert_eq!(slug("***"), "perfil");
    }

    #[test]
    fn validation_reports_each_field() {
        let ok = Profile {
            name: "Bien".into(),
            ..Profile::default()
        };
        assert!(validate(&ok, &[]).is_empty());
        let fields = |p: &Profile, taken: &[String]| -> Vec<&'static str> {
            validate(p, taken).into_iter().map(|i| i.field).collect()
        };
        assert_eq!(fields(&Profile::default(), &[]), vec!["name"]);
        assert_eq!(
            fields(&ok, &["bien".to_string()]),
            vec!["name"],
            "duplicate, case-insensitive"
        );
        let bad = Profile {
            name: "a/b".into(),
            agent: "nope".into(),
            effort: Some("extreme".into()),
            permission: "full".into(),
            timeout: Some(3),
            budget_tokens: Some(0),
            output_format: "xml".into(),
            allowed_tools: vec!["Bash".into()],
            denied_tools: vec!["bash".into()],
            context_files: vec!["../secrets.txt".into()],
            instructions: "x".repeat(MAX_INSTRUCTIONS + 1),
            ..Profile::default()
        };
        let got = fields(&bad, &[]);
        for f in [
            "name",
            "agent",
            "effort",
            "permission",
            "timeout",
            "budget_tokens",
            "output_format",
            "denied_tools",
            "context_files",
            "instructions",
        ] {
            assert!(got.contains(&f), "missing {f} in {got:?}");
        }
        assert!(
            validate(
                &Profile {
                    agent: "acp:".into(),
                    name: "x".into(),
                    ..Profile::default()
                },
                &[]
            )
            .iter()
            .any(|i| i.field == "agent")
        );
    }

    #[test]
    fn context_paths_stay_inside_the_project() {
        for bad in [
            "/etc/passwd",
            "C:\\Windows\\x",
            "..\\x",
            "a/../../b",
            "//srv/share",
            "",
        ] {
            assert!(context_path_error(bad).is_some(), "{bad}");
        }
        assert!(context_path_error("docs/PLAN.md").is_none());
        let root = Path::new("C:\\Users\\me\\proj");
        assert_eq!(
            normalize_context_path("C:\\Users\\me\\proj\\src\\a.rs", Some(root)).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(
            normalize_context_path("C:\\Users\\me\\other\\a.rs", Some(root)),
            None
        );
        assert_eq!(
            normalize_context_path("src\\a.rs", Some(root)).as_deref(),
            Some("src/a.rs")
        );
    }

    #[test]
    fn permission_is_clamped_to_delegation_max() {
        assert_eq!(
            clamp_permission("accept-edits", "ask"),
            ("ask".into(), true)
        );
        assert_eq!(
            clamp_permission("ask", "accept_edits"),
            ("ask".into(), false)
        );
        assert_eq!(
            clamp_permission("read-only", "read_only"),
            ("read-only".into(), false)
        );
        // full can never be delegated, whatever the max says
        assert_eq!(
            clamp_permission("full", "accept-edits"),
            ("accept-edits".into(), false)
        );
        assert_eq!(normalize_permission("full"), "accept-edits");
        assert_eq!(normalize_permission("???"), "read-only");
    }

    #[test]
    fn the_dry_run_applies_the_minimum_of_profile_and_delegation() {
        let limits = Limits {
            max_permission: "ask".into(),
            timeout_secs: 600,
            max_depth: 1,
            daily_token_budget: 0,
            approvals: "ask".into(),
        };
        let p = Profile {
            name: "x".into(),
            permission: "accept-edits".into(),
            timeout: Some(3600),
            ..Profile::default()
        };
        let e = effective(&p, &limits);
        assert_eq!(e.permission, "ask");
        assert!(e.clamped && e.timeout_clamped);
        assert_eq!(e.timeout_secs, 600);
        assert!(!e.worktree_forced, "ask does not need a worktree");
        assert!(e.notes.len() >= 2);
        // accept-edits within the limits runs in a worktree, forced when the profile did not ask
        let open = Limits {
            max_permission: "accept-edits".into(),
            ..limits
        };
        let e = effective(&p, &open);
        assert!(e.worktree && e.worktree_forced && !e.clamped);
        // no timeout in the profile: the Delegación default
        let e = effective(
            &Profile {
                name: "x".into(),
                ..Profile::default()
            },
            &open,
        );
        assert_eq!(e.timeout_secs, 600);
        assert!(!e.timeout_clamped);
    }

    #[test]
    fn the_final_prompt_follows_the_harness_layout_and_redacts() {
        let p = Profile {
            name: "x".into(),
            agent: "codex".into(),
            instructions: "Sé breve. Clave: sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789"
                .into(),
            allowed_tools: vec!["Read".into()],
            denied_tools: vec!["Bash".into()],
            context_files: vec!["a.md".into(), "falta.md".into()],
            output_format: "json".into(),
            ..Profile::default()
        };
        let files = vec![
            ContextFile {
                path: "a.md".into(),
                bytes: Some(2048),
                preview: Some("contenido de a\n".into()),
            },
            ContextFile {
                path: "falta.md".into(),
                bytes: None,
                preview: None,
            },
        ];
        let out = final_prompt(&p, "Revisa auth", &files);
        assert!(
            out.starts_with("=== SELACHI PROFILE: x ===\nSé breve."),
            "{out}"
        );
        assert!(out.contains("=== END SELACHI PROFILE ==="));
        assert!(
            out.contains("=== CONTEXT FILE: a.md ===\ncontenido de a\n=== END CONTEXT FILE ===")
        );
        assert!(out.contains("=== CONTEXT FILE: falta.md ===\n[no existe"));
        assert!(out.contains("=== OUTPUT FORMAT ===\nReply with ONLY one valid JSON document"));
        // codex cannot enforce the tool lists: advisory block; claude gets none
        assert!(out.contains("=== TOOL POLICY (advisory) ===") && out.contains("Avoid: Bash."));
        let claude = Profile {
            agent: "claude".into(),
            ..p
        };
        assert!(!final_prompt(&claude, "t", &[]).contains("TOOL POLICY"));
        assert!(out.trim_end().ends_with("=== TASK ===\nRevisa auth"));
        assert!(!out.contains("sk-ant-api03"), "{out}");
        // nothing else to add: only the optional problem-report request wraps the task
        let bare = final_prompt(&Profile::default(), "solo la tarea", &[]);
        assert!(bare.contains(PROBLEMS_BLOCK), "{bare}");
        assert!(bare.ends_with("=== TASK ===
solo la tarea"), "{bare}");
    }

    #[test]
    fn unknown_keys_are_rejected_like_the_harness_does() {
        let err = from_toml("name = \"x\"\nunknwon = 1").unwrap_err();
        assert!(err.contains("unknwon"), "{err}");
        // output_schema survives a round trip
        let p = Profile {
            name: "J".into(),
            output_format: "json".into(),
            output_schema: Some("schemas/out.json".into()),
            ..Profile::default()
        };
        assert_eq!(from_toml(&to_toml(&p)).unwrap(), p);
        assert!(
            validate(
                &Profile {
                    output_schema: Some("a.json".into()),
                    ..p.clone()
                },
                &[]
            )
            .is_empty()
        );
        let bad = Profile {
            output_format: "text".into(),
            ..p
        };
        assert!(
            validate(&bad, &[])
                .iter()
                .any(|i| i.field == "output_schema")
        );
        let globs = Profile {
            name: "G".into(),
            context_files: vec!["src/*.rs".into()],
            allowed_tools: vec!["-x".into()],
            ..Profile::default()
        };
        let got: Vec<_> = validate(&globs, &[]).into_iter().map(|i| i.field).collect();
        assert!(got.contains(&"context_files") && got.contains(&"allowed_tools"));
    }

    #[test]
    fn templates_are_valid_distinct_and_never_above_accept_edits() {
        let t = templates();
        assert_eq!(t.len(), 4);
        let names: BTreeSet<_> = t.iter().map(|p| p.name.clone()).collect();
        assert_eq!(names.len(), 4);
        for p in &t {
            assert!(
                validate(p, &[]).is_empty(),
                "{}: {:?}",
                p.name,
                validate(p, &[])
            );
            assert_ne!(p.permission, "full");
            if p.permission == "accept-edits" {
                assert!(p.worktree, "{} edits only in a worktree", p.name);
            }
            assert_eq!(from_toml(&to_toml(p)).unwrap(), *p);
        }
    }

    #[test]
    fn disk_round_trip_scan_and_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let agents = dir.path().join("agents");
        let path = write_profile(&agents, &full()).unwrap();
        assert!(path.ends_with("revisor-estricto-n.toml"), "{path:?}");
        std::fs::write(agents.join("roto.toml"), "name = [").unwrap();
        std::fs::write(agents.join("nota.txt"), "x").unwrap();
        let found = scan_dir(&agents, Scope::Global);
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|e| {
            e.profile
                .as_ref()
                .is_ok_and(|p| p.agent.starts_with("acp:"))
        }));
        assert!(found.iter().any(|e| e.profile.is_err()));
        assert!(scan_dir(&dir.path().join("none"), Scope::Project).is_empty());
        assert!(!agents.join("revisor-estricto-n.toml.tmp").exists());
    }

    #[test]
    fn project_root_and_file_listing_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("README.md"), "x").unwrap();
        std::fs::write(root.join("src/a.rs"), "x").unwrap();
        std::fs::write(root.join("target/junk.o"), "x").unwrap();
        std::fs::write(root.join(".hidden"), "x").unwrap();
        assert_eq!(find_project_root(&root.join("src/deep")), root);
        let files = project_files(root, 100);
        assert_eq!(files, vec!["README.md", "src/a.rs"]);
        assert_eq!(project_files(root, 1).len(), 1);
        let cf = context_files(
            &Profile {
                context_files: vec!["README.md".into(), "../x".into(), "no.md".into()],
                ..Profile::default()
            },
            Some(root),
        );
        assert_eq!(cf[0].bytes, Some(1));
        assert_eq!(cf[1].bytes, None);
        assert_eq!(cf[2].bytes, None);
    }
