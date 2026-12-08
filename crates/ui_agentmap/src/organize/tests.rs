    use std::collections::{HashMap, HashSet};
    use std::path::Path;

    use agents_driver::{AgentKind, PermissionMode};
    use chat_core::{ThreadId, ThreadLink, ThreadRecord, ThreadStatus};

    use super::*;
    use crate::prefs::{GroupBy, MapPrefs, SortBy, StatusFilter};
    use crate::registry::RunInfo;
    use crate::tree::{Forest, ForestInput, NodeKey, ProjectFilter, build_forest};

    fn no_cleaned() -> &'static std::collections::HashSet<NodeKey> {
        static EMPTY: std::sync::LazyLock<std::collections::HashSet<NodeKey>> =
            std::sync::LazyLock::new(std::collections::HashSet::new);
        &EMPTY
    }

    fn thread(
        id: i64,
        title: &str,
        agent: AgentKind,
        parent: Option<i64>,
        project: &str,
    ) -> ThreadRecord {
        ThreadRecord {
            id: ThreadId(id),
            title: title.into(),
            project_root: project.into(),
            worktree_path: None,
            agent,
            model: Some("m".into()),
            effort: None,
            permission: PermissionMode::ReadOnly,
            status: ThreadStatus::Done,
            created_ms: 1_000 * id,
            updated_ms: 1_000 * id,
            agent_session_id: None,
            archived: false,
            pinned: false,
            checkpoint_before_turn: false,
            link: ThreadLink {
                parent_thread_id: parent.map(ThreadId),
                parent_tab: None,
                depth: u32::from(parent.is_some()),
                delegated_by: parent.map(|_| "mcp".into()),
            },
        }
    }

    fn run(
        id: i64,
        agent: &str,
        status: &str,
        started: i64,
        finished: Option<i64>,
        prompt: &str,
    ) -> RunInfo {
        RunInfo::from_json(&format!(
            r#"{{"run_id":"{id}","agent":"{agent}","status":"{status}","started_ms":{started},"prompt":"{prompt}"{fin}}}"#,
            fin = finished
                .map(|f| format!(r#","finished_ms":{f}"#))
                .unwrap_or_default()
        ))
        .unwrap()
    }

    /// 1 orchestrator (codex) -> 2 done (codex, p1), 3 running (agy, p1), 4 failed (agy, p2),
    /// 5 cancelled (codex, p2); 6 is a second orchestrator with 7 (claude, done).
    fn forest() -> Forest {
        let threads = vec![
            thread(1, "Orquestador", AgentKind::ClaudeCode, None, "C:/p1"),
            thread(2, "t2", AgentKind::Codex, Some(1), "C:/p1"),
            thread(
                3,
                "t3",
                AgentKind::Acp {
                    command: "agy acp".into(),
                },
                Some(1),
                "C:/p1",
            ),
            thread(
                4,
                "t4",
                AgentKind::Acp {
                    command: "agy acp".into(),
                },
                Some(1),
                "C:/p2",
            ),
            thread(5, "t5", AgentKind::Codex, Some(1), "C:/p2"),
            thread(6, "Otro orquestador", AgentKind::ClaudeCode, None, "C:/p3"),
            thread(7, "t7", AgentKind::ClaudeCode, Some(6), "C:/p3"),
        ];
        let runs = vec![
            run(
                2,
                "codex",
                "done",
                10_000,
                Some(70_000),
                "Revisa los tests de auth",
            ),
            run(3, "agy", "running", 20_000, None, "Documenta los endpoints"),
            run(4, "agy", "error", 30_000, Some(35_000), "Corrige el lint"),
            run(
                5,
                "codex",
                "cancelled",
                40_000,
                Some(41_000),
                "Prueba con Playwright",
            ),
            run(
                7,
                "claude",
                "done",
                50_000,
                Some(60_000),
                "Revisa la migración",
            ),
        ];
        let titles = HashMap::new();
        let ext = HashMap::new();
        build_forest(&ForestInput {
            threads: &threads,
            runs: &runs,
            wanted: None,
            now_ms: 100_000,
            tab_titles: &titles,
            external: &ext,
        })
    }

    fn q(filter: StatusFilter, text: &str) -> Query<'_> {
        Query {
            filter,
            text,
            hide_older_ms: None,
            grace_ms: None,
            show_terminated: false,
            cleaned: no_cleaned(),
            selected: None,
            now_ms: 100_000,
            project: None,
        }
    }

    fn titles(f: &Forest, rows: &[ListRow]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                ListRow::Group(g) => format!("[{}:{}]", g.label, g.count),
                ListRow::Node(n) => format!("{}{}", "-".repeat(n.depth), f.nodes[n.node].title),
            })
            .collect()
    }

    fn root_of(f: &Forest, id: i64) -> usize {
        f.index_of(&NodeKey::Thread(ThreadId(id))).unwrap()
    }

    #[test]
    fn the_tree_lists_the_root_and_its_delegations_in_start_order() {
        let f = forest();
        let prefs = MapPrefs::default();
        let rows = list_rows(
            &f,
            Scope::Root(root_of(&f, 1)),
            &prefs,
            &q(StatusFilter::All, ""),
        );
        assert_eq!(
            titles(&f, &rows),
            vec![
                "Orquestador",
                "-Revisa los tests de auth",
                "-Documenta los endpoints",
                "-Corrige el lint",
                "-Prueba con Playwright"
            ]
        );
    }

    #[test]
    fn sorting_by_recent_and_by_duration() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let mut prefs = MapPrefs {
            sort: SortBy::Recent,
            ..MapPrefs::default()
        };
        let rows = list_rows(&f, root, &prefs, &q(StatusFilter::All, ""));
        assert_eq!(
            titles(&f, &rows)[1..],
            [
                "-Prueba con Playwright",
                "-Corrige el lint",
                "-Documenta los endpoints",
                "-Revisa los tests de auth"
            ]
        );
        prefs.sort = SortBy::Duration;
        let rows = list_rows(&f, root, &prefs, &q(StatusFilter::All, ""));
        // running (80 s so far) beats done (60 s), failed (5 s) and cancelled (1 s)
        assert_eq!(
            titles(&f, &rows)[1..],
            [
                "-Documenta los endpoints",
                "-Revisa los tests de auth",
                "-Corrige el lint",
                "-Prueba con Playwright"
            ]
        );
    }

    #[test]
    fn status_filters_keep_the_path_to_the_matches() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let prefs = MapPrefs::default();
        let rows = list_rows(&f, root, &prefs, &q(StatusFilter::Running, ""));
        assert_eq!(
            titles(&f, &rows),
            vec!["Orquestador", "-Documenta los endpoints"]
        );
        let rows = list_rows(&f, root, &prefs, &q(StatusFilter::Failed, ""));
        assert_eq!(titles(&f, &rows), vec!["Orquestador", "-Corrige el lint"]);
        let rows = list_rows(&f, root, &prefs, &q(StatusFilter::Done, ""));
        assert_eq!(
            titles(&f, &rows),
            vec![
                "Orquestador",
                "-Revisa los tests de auth",
                "-Prueba con Playwright"
            ]
        );
        // nothing external here: no rows at all (the view shows «Sin resultados»)
        assert!(list_rows(&f, root, &prefs, &q(StatusFilter::External, "")).is_empty());
        let counts = filter_counts(&f, root);
        assert_eq!(counts, [4, 1, 1, 2, 0]);
    }

    #[test]
    fn search_matches_title_agent_model_project_and_prompt() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let prefs = MapPrefs::default();
        let hit = |text: &str| -> Vec<String> {
            let rows = list_rows(&f, root, &prefs, &q(StatusFilter::All, text));
            titles(&f, &rows).into_iter().skip(1).collect()
        };
        assert_eq!(hit("lint"), vec!["-Corrige el lint"]);
        assert_eq!(
            hit("ANTIGRAVITY"),
            vec!["-Documenta los endpoints", "-Corrige el lint"]
        );
        assert_eq!(
            hit("p2"),
            vec!["-Corrige el lint", "-Prueba con Playwright"]
        );
        assert_eq!(hit("tests auth"), vec!["-Revisa los tests de auth"]);
        assert!(hit("zzz").is_empty());
        // terms combine with AND
        assert_eq!(hit("agy lint"), vec!["-Corrige el lint"]);
    }

    #[test]
    fn hide_older_drops_only_finished_runs_that_ended_long_ago() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let prefs = MapPrefs::default();
        let query = Query {
            filter: StatusFilter::All,
            text: "",
            hide_older_ms: Some(40_000),
            grace_ms: None,
            show_terminated: false,
            cleaned: no_cleaned(),
            selected: None,
            now_ms: 100_000,
            project: None,
        };
        let rows = list_rows(&f, root, &prefs, &query);
        // the running one stays whatever its age; 2 ended 30 s ago, 4 65 s ago, 5 59 s ago
        assert_eq!(
            titles(&f, &rows),
            vec![
                "Orquestador",
                "-Revisa los tests de auth",
                "-Documenta los endpoints"
            ]
        );
    }

    #[test]
    fn collapsed_nodes_hide_children_unless_searching() {
        let f = forest();
        let r = root_of(&f, 1);
        let mut prefs = MapPrefs::default();
        prefs.toggle_collapsed(&node_collapse_id(&f.nodes[r].key));
        let rows = list_rows(&f, Scope::Root(r), &prefs, &q(StatusFilter::All, ""));
        assert_eq!(titles(&f, &rows), vec!["Orquestador"]);
        match &rows[0] {
            ListRow::Node(n) => assert!(n.collapsed && n.has_children),
            other => panic!("{other:?}"),
        }
        let rows = list_rows(&f, Scope::Root(r), &prefs, &q(StatusFilter::All, "lint"));
        assert_eq!(
            titles(&f, &rows).len(),
            2,
            "a search expands what it matches"
        );
    }

    #[test]
    fn all_sessions_stack_the_orchestrators_grouped_by_project() {
        let f = forest();
        let rows = list_rows(
            &f,
            Scope::All,
            &MapPrefs::default(),
            &q(StatusFilter::All, ""),
        );
        let t = titles(&f, &rows);
        assert!(t.contains(&"Orquestador".to_string()), "{t:?}");
        assert!(t.contains(&"Otro orquestador".to_string()), "{t:?}");
        // the two sessions live in different projects: one collapsible header each
        assert!(t.contains(&"[p1:4]".to_string()), "{t:?}");
        assert!(t.contains(&"[p3:1]".to_string()), "{t:?}");
        assert_eq!(t.len(), 9);
        // a filter hides the sessions without a match (and their project header)
        let rows = list_rows(
            &f,
            Scope::All,
            &MapPrefs::default(),
            &q(StatusFilter::Running, ""),
        );
        assert_eq!(
            titles(&f, &rows),
            vec!["[p1:1]", "Orquestador", "-Documenta los endpoints"]
        );
        assert_eq!(scope_totals(&f, Scope::All).runs, 5);
    }

    #[test]
    fn project_headers_fold_and_are_remembered() {
        let f = forest();
        let mut prefs = MapPrefs::default();
        prefs.toggle_collapsed(&group_collapse_id("project", "c:/p1"));
        let rows = list_rows(&f, Scope::All, &prefs, &q(StatusFilter::All, ""));
        let t = titles(&f, &rows);
        // p1 folded: its sessions and delegations are gone, the header stays
        assert!(t.contains(&"[p1:4]".to_string()), "{t:?}");
        assert!(!t.contains(&"Orquestador".to_string()), "{t:?}");
        assert!(t.contains(&"[p3:1]".to_string()), "{t:?}");
        assert!(t.contains(&"Otro orquestador".to_string()), "{t:?}");
        let back = MapPrefs::from_json(&prefs.to_json());
        assert!(back.is_collapsed(&group_collapse_id("project", "c:/p1")));
    }

    #[test]
    fn the_project_filter_keeps_only_the_agents_of_the_active_project() {
        let f = forest();
        let p1 = ProjectFilter::new(Some(Path::new("C:/p1")));
        let mut query = q(StatusFilter::All, "");
        query.project = Some(p1.clone());
        let rows = list_rows(&f, Scope::All, &MapPrefs::default(), &query);
        let t = titles(&f, &rows);
        // the p1 orchestrator and its two p1 delegations; the p2 children and the p3 session are
        // out even though they hang from the same tree
        assert!(t.contains(&"Orquestador".to_string()), "{t:?}");
        assert!(
            t.contains(&"-Revisa los tests de auth".to_string()),
            "{t:?}"
        );
        assert!(t.contains(&"-Documenta los endpoints".to_string()), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("lint")), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("Playwright")), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("Otro orquestador")), "{t:?}");

        // the chips count what the filter shows
        assert_eq!(filter_counts_in(&f, Scope::All, Some(&p1)), [2, 1, 0, 1, 0]);
        // and the empty state can offer the agents of the other projects
        assert_eq!(other_project_count(&f, &p1), 3);
        // «Todos los proyectos» counts everything again
        assert_eq!(filter_counts_in(&f, Scope::All, None), [5, 1, 1, 3, 0]);
        assert_eq!(other_project_count(&f, &p1), 3);

        // «Sin proyecto» keeps only the agents without a project folder (none in this fixture)
        let none = ProjectFilter::new(None);
        assert_eq!(filter_counts_in(&f, Scope::All, Some(&none)), [0; 5]);
        assert_eq!(other_project_count(&f, &none), 5);
    }

    #[test]
    fn grouping_by_agent_status_and_project() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let all = q(StatusFilter::All, "");
        let mut prefs = MapPrefs {
            group: GroupBy::Agent,
            ..MapPrefs::default()
        };
        // the running agy group goes first, then by name
        let rows = list_rows(&f, root, &prefs, &all);
        assert_eq!(
            titles(&f, &rows),
            vec![
                "[Antigravity:2]",
                "-Documenta los endpoints",
                "-Corrige el lint",
                "[Codex:2]",
                "-Revisa los tests de auth",
                "-Prueba con Playwright"
            ]
        );
        prefs.group = GroupBy::Status;
        let rows = list_rows(&f, root, &prefs, &all);
        assert_eq!(
            titles(&f, &rows)
                .into_iter()
                .filter(|t| t.starts_with('['))
                .collect::<Vec<_>>(),
            vec![
                "[En marcha:1]",
                "[Fallidos:1]",
                "[Terminados:1]",
                "[Cancelados:1]"
            ]
        );
        prefs.group = GroupBy::Project;
        let rows = list_rows(&f, root, &prefs, &all);
        assert_eq!(
            titles(&f, &rows)
                .into_iter()
                .filter(|t| t.starts_with('['))
                .collect::<Vec<_>>(),
            vec!["[p1:2]", "[p2:2]"]
        );
    }

    #[test]
    fn a_collapsed_group_hides_its_rows_and_remembers_it() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let mut prefs = MapPrefs {
            group: GroupBy::Agent,
            ..MapPrefs::default()
        };
        prefs.toggle_collapsed(&group_collapse_id("agent", "codex"));
        let rows = list_rows(&f, root, &prefs, &q(StatusFilter::All, ""));
        let t = titles(&f, &rows);
        assert!(t.contains(&"[Codex:2]".to_string()));
        assert!(!t.contains(&"-Revisa los tests de auth".to_string()));
        match rows.iter().find_map(|r| match r {
            ListRow::Group(g) if g.label == "Codex" => Some(g),
            _ => None,
        }) {
            Some(g) => assert!(g.collapsed && g.count == 2),
            None => panic!("no codex group"),
        }
        // the choice survives a round trip of the preferences
        let back = MapPrefs::from_json(&prefs.to_json());
        assert!(back.is_collapsed(&group_collapse_id("agent", "codex")));
    }

    #[test]
    fn the_timeline_has_a_lane_per_agent() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let mut prefs = MapPrefs::default();
        let (tl, rows) = timeline_lanes(&f, root, &prefs, &q(StatusFilter::All, ""));
        assert_eq!(tl.bars.len(), 4);
        let lanes: Vec<&GroupHeader> = rows
            .iter()
            .filter_map(|r| match r {
                LaneRow::Lane(g) => Some(g),
                LaneRow::Bar(_) => None,
            })
            .collect();
        assert_eq!(lanes.len(), 2);
        assert_eq!(
            (lanes[0].label.as_str(), lanes[0].running),
            ("Antigravity", 1)
        );
        assert_eq!(rows.len(), 2 + 4);
        // collapsing a lane keeps the axis but drops its bars
        prefs.toggle_collapsed(&group_collapse_id("lane", "agy"));
        let (tl2, rows2) = timeline_lanes(&f, root, &prefs, &q(StatusFilter::All, ""));
        assert_eq!(tl2, tl);
        assert_eq!(rows2.len(), 2 + 2);
    }

    #[test]
    fn keyboard_navigation_moves_between_parent_children_and_siblings() {
        let f = forest();
        let r = root_of(&f, 1);
        let layout =
            crate::tree::graph_layout_of(&f, &[r], &|_| false, None, SortBy::Start, 100_000);
        let key = |id: i64| NodeKey::Thread(ThreadId(id));
        let id_of = |n: usize| f.nodes[n].key.clone();
        // from the root: right goes to the first child (2), down/up do nothing
        assert_eq!(
            nav_target(&f, &layout, Some(&key(1)), Dir::Right).map(id_of),
            Some(key(2))
        );
        assert_eq!(nav_target(&f, &layout, Some(&key(1)), Dir::Down), None);
        // siblings in the column
        assert_eq!(
            nav_target(&f, &layout, Some(&key(2)), Dir::Down).map(id_of),
            Some(key(3))
        );
        assert_eq!(
            nav_target(&f, &layout, Some(&key(3)), Dir::Up).map(id_of),
            Some(key(2))
        );
        assert_eq!(nav_target(&f, &layout, Some(&key(2)), Dir::Up), None);
        // back to the parent
        assert_eq!(
            nav_target(&f, &layout, Some(&key(4)), Dir::Left).map(id_of),
            Some(key(1))
        );
        // from nothing: the first node
        assert_eq!(
            nav_target(&f, &layout, None, Dir::Down).map(id_of),
            Some(key(1))
        );
    }

    fn qc<'a>(
        grace: Option<i64>,
        show: bool,
        cleaned: &'a HashSet<NodeKey>,
        selected: Option<&'a NodeKey>,
    ) -> Query<'a> {
        Query {
            filter: StatusFilter::All,
            text: "",
            hide_older_ms: None,
            grace_ms: grace,
            show_terminated: show,
            cleaned,
            selected,
            now_ms: 100_000,
            project: None,
        }
    }

    #[test]
    fn the_cleanup_hides_finished_agents_after_the_grace() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let prefs = MapPrefs::default();
        let rows = list_rows(
            &f,
            root,
            &prefs,
            &qc(Some(40_000), false, no_cleaned(), None),
        );
        // finished 65 s and 59 s ago are hidden; done 30 s ago and the running one stay
        assert_eq!(
            titles(&f, &rows),
            vec![
                "Orquestador",
                "-Revisa los tests de auth",
                "-Documenta los endpoints"
            ]
        );
        // no grace: nothing is hidden
        let rows = list_rows(&f, root, &prefs, &qc(None, false, no_cleaned(), None));
        assert_eq!(titles(&f, &rows).len(), 5);
        // the root (an orchestrator) is never hidden even when everything else is
        let cleaned: HashSet<NodeKey> = f
            .nodes
            .iter()
            .filter(|n| !n.is_root() && n.status.is_terminated())
            .map(|n| n.key.clone())
            .collect();
        let rows = list_rows(&f, root, &prefs, &qc(Some(0), false, &cleaned, None));
        assert_eq!(
            titles(&f, &rows),
            vec!["Orquestador", "-Documenta los endpoints"]
        );
    }

    #[test]
    fn the_cleanup_keeps_the_selected_node_and_pending_changes() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let prefs = MapPrefs::default();
        // the selected node stays even though it finished 65 s ago (past a 40 s grace)
        let t4 = NodeKey::Thread(ThreadId(4));
        let rows = list_rows(
            &f,
            root,
            &prefs,
            &qc(Some(40_000), false, no_cleaned(), Some(&t4)),
        );
        assert!(titles(&f, &rows).contains(&"-Corrige el lint".to_string()));

        // a run with unapplied changes stays too
        let threads = vec![
            thread(1, "O", AgentKind::ClaudeCode, None, "C:/p1"),
            thread(9, "t9", AgentKind::Codex, Some(1), "C:/p1"),
        ];
        let run9 = RunInfo::from_json(
            r#"{"run_id":"9","thread_id":9,"agent":"codex","status":"done","started_ms":10,"finished_ms":20,"parent_thread_id":1,"result":{"files_changed":["a.rs"]}}"#,
        )
        .unwrap();
        let ext = HashMap::new();
        let f2 = build_forest(&ForestInput {
            threads: &threads,
            runs: &[run9],
            wanted: None,
            now_ms: 100_000,
            tab_titles: &HashMap::new(),
            external: &ext,
        });
        let r = f2.index_of(&NodeKey::Thread(ThreadId(1))).unwrap();
        let rows = list_rows(
            &f2,
            Scope::Root(r),
            &prefs,
            &qc(Some(40_000), false, no_cleaned(), None),
        );
        let kept = rows.iter().any(|row| {
            row.node()
                .is_some_and(|n| f2.nodes[n].key == NodeKey::Thread(ThreadId(9)))
        });
        assert!(kept, "unapplied changes keep the run: {rows:#?}");
    }

    #[test]
    fn show_terminated_reveals_what_the_cleanup_hid() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let prefs = MapPrefs::default();
        let cleaned: HashSet<NodeKey> = f
            .nodes
            .iter()
            .filter(|n| !n.is_root() && n.status.is_terminated())
            .map(|n| n.key.clone())
            .collect();
        let hidden = list_rows(&f, root, &prefs, &qc(Some(0), false, &cleaned, None));
        assert_eq!(titles(&f, &hidden).len(), 2);
        // «Mostrar terminados» brings them all back
        let shown = list_rows(&f, root, &prefs, &qc(Some(0), true, &cleaned, None));
        assert_eq!(titles(&f, &shown).len(), 5);
    }

    #[test]
    fn a_finished_parent_with_a_live_child_is_not_cleaned() {
        // 1 orchestrator -> 2 (done, old) -> 8 (running): hiding 2 would hide the live 8 too
        let threads = vec![
            thread(1, "O", AgentKind::ClaudeCode, None, "C:/p1"),
            thread(2, "t2", AgentKind::Codex, Some(1), "C:/p1"),
            thread(8, "t8", AgentKind::Codex, Some(2), "C:/p1"),
            thread(9, "t9", AgentKind::Codex, Some(1), "C:/p1"),
        ];
        let runs = vec![
            run(2, "codex", "done", 1_000, Some(2_000), "padre"),
            run(8, "codex", "running", 3_000, None, "hijo vivo"),
            run(9, "codex", "done", 1_000, Some(2_000), "suelto"),
        ];
        let (tabs, ext) = (HashMap::new(), HashMap::new());
        let f = build_forest(&ForestInput {
            threads: &threads,
            runs: &runs,
            wanted: None,
            now_ms: 100_000,
            tab_titles: &tabs,
            external: &ext,
        });
        let root = Scope::Root(root_of(&f, 1));
        let rows = list_rows(
            &f,
            root,
            &MapPrefs::default(),
            &qc(Some(1_000), false, no_cleaned(), None),
        );
        let t = titles(&f, &rows);
        assert!(t.iter().any(|x| x.ends_with("Padre")), "{t:?}");
        assert!(t.iter().any(|x| x.ends_with("Hijo vivo")), "{t:?}");
        assert!(!t.iter().any(|x| x.ends_with("Suelto")), "{t:?}");
    }

    #[test]
    fn asking_for_terminados_or_fallidos_shows_them_despite_the_cleanup() {
        let f = forest();
        let root = Scope::Root(root_of(&f, 1));
        let mut query = qc(Some(1_000), false, no_cleaned(), None);
        query.filter = StatusFilter::Done;
        let rows = list_rows(&f, root, &MapPrefs::default(), &query);
        assert!(titles(&f, &rows).contains(&"-Revisa los tests de auth".to_string()));
        query.filter = StatusFilter::Failed;
        let rows = list_rows(&f, root, &MapPrefs::default(), &query);
        assert!(titles(&f, &rows).contains(&"-Corrige el lint".to_string()));
    }

    #[test]
    fn project_sections_split_the_sessions_and_the_graph_gets_a_strip_each() {
        let f = forest();
        let prefs = MapPrefs::default();
        let sections = project_sections(&f, &f.roots, None, &prefs, false).unwrap();
        let labels: Vec<&str> = sections.iter().map(|(h, _)| h.label.as_str()).collect();
        assert_eq!(labels.len(), 2);
        assert!(
            labels.contains(&"p1") && labels.contains(&"p3"),
            "{labels:?}"
        );
        // searching gives a flat list
        assert!(project_sections(&f, &f.roots, None, &prefs, true).is_none());
        // one project only: no sections
        let one = [root_of(&f, 1)];
        assert!(project_sections(&f, &one, None, &prefs, false).is_none());

        let layout = crate::tree::graph_layout_sections(
            &f,
            &sections,
            &|_| false,
            None,
            SortBy::Start,
            100_000,
        );
        assert_eq!(layout.bands.len(), 2);
        assert!(layout.bands[0].row == 0.0 && layout.bands[1].row > layout.bands[0].row);
        // cards start below their project's strip
        assert!(layout.placed[0].row >= crate::tree::BAND_ROWS);

        // a folded project keeps its strip and loses its cards
        let mut folded = MapPrefs::default();
        folded.toggle_collapsed(&group_collapse_id("project", "c:/p1"));
        let sections = project_sections(&f, &f.roots, None, &folded, false).unwrap();
        let layout = crate::tree::graph_layout_sections(
            &f,
            &sections,
            &|_| false,
            None,
            SortBy::Start,
            100_000,
        );
        assert_eq!(layout.bands.len(), 2);
        let p3 = f.root_of(root_of(&f, 6));
        assert!(!layout.placed.is_empty());
        assert!(layout.placed.iter().all(|p| f.root_of(p.node) == p3));
    }

    #[test]
    fn terminals_without_a_project_group_under_sin_proyecto_last() {
        let titles_map = HashMap::new();
        let threads = vec![
            thread(1, "O", AgentKind::ClaudeCode, None, "C:/zeta"),
            thread(2, "t2", AgentKind::Codex, Some(1), "C:/zeta"),
        ];
        let runs = vec![run(2, "codex", "done", 1_000, Some(2_000), "x")];
        let mut ext = HashMap::new();
        ext.insert(
            NodeKey::Tab("3".into()),
            vec![crate::tree::ExternalProc {
                agent: "opencode".into(),
                pid: 77,
                cmdline_redacted: "opencode run x".into(),
                cwd: None,
                model: None,
                effort: None,
                started_ms: 10_000,
                ended_ms: None,
                exit_code: None,
                cpu_pct: None,
                rss_bytes: 0,
            }],
        );
        let f = build_forest(&ForestInput {
            threads: &threads,
            runs: &runs,
            wanted: None,
            now_ms: 100_000,
            tab_titles: &titles_map,
            external: &ext,
        });
        let groups = project_groups(&f, &f.roots);
        let labels: Vec<&str> = groups.iter().map(|(_, l, _)| l.as_str()).collect();
        assert_eq!(labels, ["zeta", "Sin proyecto"]);
    }
