    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};

    use agents_driver::{AgentKind, PermissionMode};
    use chat_core::{ThreadId, ThreadLink, ThreadRecord, ThreadStatus};
    use ui_kit::{AgentMark, RowStatus};

    use crate::registry::RunInfo;

    pub(crate) fn thread(id: i64, title: &str, agent: AgentKind, link: ThreadLink) -> ThreadRecord {
        ThreadRecord {
            id: ThreadId(id),
            title: title.into(),
            project_root: "C:/p".into(),
            worktree_path: None,
            agent,
            model: Some("m".into()),
            effort: None,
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

    fn child_link(parent: i64) -> ThreadLink {
        ThreadLink {
            parent_thread_id: Some(ThreadId(parent)),
            parent_tab: None,
            depth: 1,
            delegated_by: Some("mcp".into()),
        }
    }

    fn run(id: i64, status: &str, started: i64, finished: Option<i64>) -> RunInfo {
        RunInfo::from_json(&format!(
            r#"{{"run_id":"{id}","agent":"codex","status":"{status}","started_ms":{started}
            {fin},"result":{{"files_changed":["a","b"],"usage":{{"billable":1200}},"cost":{{"usd":0.5}}}}}}"#,
            fin = finished
                .map(|f| format!(r#","finished_ms":{f}"#))
                .unwrap_or_default()
        ))
        .unwrap()
    }

    fn empty_ext() -> &'static HashMap<NodeKey, Vec<ExternalProc>> {
        static EMPTY: std::sync::LazyLock<HashMap<NodeKey, Vec<ExternalProc>>> =
            std::sync::LazyLock::new(HashMap::new);
        &EMPTY
    }

    fn input<'a>(
        threads: &'a [ThreadRecord],
        runs: &'a [RunInfo],
        titles: &'a HashMap<String, String>,
    ) -> ForestInput<'a> {
        ForestInput {
            threads,
            runs,
            wanted: None,
            now_ms: 100_000,
            tab_titles: titles,
            external: empty_ext(),
        }
    }

    #[test]
    fn builds_the_tree_from_links_and_the_registry() {
        let titles = HashMap::new();
        let threads = vec![
            thread(
                1,
                "Orquestador",
                AgentKind::ClaudeCode,
                ThreadLink::default(),
            ),
            thread(2, "Revisa tests", AgentKind::Codex, child_link(1)),
            thread(3, "Docs", AgentKind::OpenCode, child_link(1)),
            thread(4, "Nieto", AgentKind::Codex, child_link(2)),
            thread(9, "Chat normal", AgentKind::Codex, ThreadLink::default()),
        ];
        let runs = vec![
            run(2, "done", 2_000, Some(9_000)),
            run(3, "running", 3_000, None),
        ];
        let f = build_forest(&input(&threads, &runs, &titles));
        assert_eq!(f.roots.len(), 1, "the plain chat is not on the map");
        let root = f.roots[0];
        assert_eq!(f.nodes[root].title, "Orquestador");
        assert_eq!(f.nodes[root].mark, AgentMark::Claude);
        let kids: Vec<_> = f.nodes[root]
            .children
            .iter()
            .map(|c| f.nodes[*c].title.clone())
            .collect();
        assert_eq!(kids, vec!["Revisa tests", "Docs"]);
        let two = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(2))).unwrap()];
        assert_eq!(two.status, NodeStatus::Done);
        assert_eq!(two.tokens, Some(1200));
        assert_eq!(two.files, 2);
        assert_eq!(two.cost_usd, Some(0.5));
        assert_eq!(two.duration_ms(100_000), Some(7_000));
        assert_eq!(two.depth, 1);
        assert_eq!(two.children.len(), 1);
        let three = &f.nodes[f.index_of(&NodeKey::Thread(ThreadId(3))).unwrap()];
        assert_eq!(three.status, NodeStatus::Running);
        assert_eq!(
            three.duration_ms(10_000),
            Some(7_000),
            "running time follows `now`"
        );
        let t = f.totals(root);
        assert_eq!((t.runs, t.running, t.tokens, t.files), (3, 1, 2400, 4));
        assert_eq!(f.default_root(), Some(root));
    }

    #[test]
    fn terminal_tab_parents_and_external_sessions() {
        let mut titles = HashMap::new();
        titles.insert("tab-1".to_string(), "api".to_string());
        let link_tab = ThreadLink {
            parent_thread_id: None,
            parent_tab: Some("tab-1".into()),
            depth: 1,
            delegated_by: Some("cli".into()),
        };
        let link_ext = ThreadLink {
            delegated_by: Some("cli".into()),
            depth: 1,
            ..ThreadLink::default()
        };
        let threads = vec![
            thread(5, "A", AgentKind::Codex, link_tab),
            thread(6, "B", AgentKind::Codex, link_ext),
        ];
        let f = build_forest(&input(&threads, &[], &titles));
        assert_eq!(f.roots.len(), 2);
        let titles: Vec<_> = f.roots.iter().map(|r| f.nodes[*r].title.clone()).collect();
        assert!(titles.contains(&"api".to_string()));
        assert!(titles.contains(&"Sesión externa".to_string()));
    }

    #[test]
    fn missing_pieces_degrade_instead_of_failing() {
        let titles = HashMap::new();
        // a run whose thread is gone, with a parent that does not exist either
        let orphan = RunInfo::from_json(
            r#"{"run_id":"40","parent_thread_id":99,"prompt":"Revisa el módulo de auth\nsegunda línea","status":"running"}"#,
        )
        .unwrap();
        let f = build_forest(&input(&[], &[orphan], &titles));
        assert_eq!(f.roots.len(), 1);
        let root = &f.nodes[f.roots[0]];
        assert_eq!(root.title, "Hilo 99");
        let child = &f.nodes[root.children[0]];
        assert_eq!(child.title, "Revisa el módulo de auth");
        assert_eq!(child.status, NodeStatus::Running);
        assert_eq!(child.tokens, None);
        assert_eq!(child.duration_ms(5), None, "no start time, no duration");
        assert_eq!(child.agent, "");
    }

    #[test]
    fn a_cycle_in_the_links_is_cut() {
        let titles = HashMap::new();
        let threads = vec![
            thread(1, "A", AgentKind::Codex, child_link(2)),
            thread(2, "B", AgentKind::Codex, child_link(1)),
            thread(3, "Self", AgentKind::Codex, child_link(3)),
        ];
        let f = build_forest(&input(&threads, &[], &titles));
        assert!(!f.roots.is_empty());
        for n in 0..f.nodes.len() {
            // every node reaches a root
            let _ = f.root_of(n);
            assert!(f.subtree(f.root_of(n)).len() <= f.nodes.len());
        }
    }

    #[test]
    fn wanted_root_is_shown_even_without_delegations() {
        let titles = HashMap::new();
        let threads = vec![thread(
            1,
            "Solo",
            AgentKind::ClaudeCode,
            ThreadLink::default(),
        )];
        let key = NodeKey::Thread(ThreadId(1));
        let mut inp = input(&threads, &[], &titles);
        inp.wanted = Some(&key);
        let f = build_forest(&inp);
        assert_eq!(f.roots.len(), 1);
        assert_eq!(f.nodes[f.roots[0]].title, "Solo");
        assert!(f.nodes[f.roots[0]].children.is_empty());
        assert_eq!(f.totals(f.roots[0]).runs, 0);
    }

    #[test]
    fn status_transitions() {
        let mut t = thread(2, "x", AgentKind::Codex, child_link(1));
        // registry alone
        assert_eq!(
            derive_status(Some(&run(2, "running", 1, None)), None),
            NodeStatus::Running
        );
        // running + the thread asks for an approval
        t.status = ThreadStatus::WaitingForInput;
        assert_eq!(
            derive_status(Some(&run(2, "running", 1, None)), Some(&t)),
            NodeStatus::Waiting
        );
        // finished states come from the registry whatever the thread says
        for (word, want) in [
            ("done", NodeStatus::Done),
            ("error", NodeStatus::Failed),
            ("cancelled", NodeStatus::Cancelled),
            ("timed_out", NodeStatus::TimedOut),
            ("budget_exceeded", NodeStatus::OverBudget),
            ("interrupted", NodeStatus::Interrupted),
            ("refused", NodeStatus::Refused),
        ] {
            assert_eq!(
                derive_status(Some(&run(2, word, 1, Some(2))), Some(&t)),
                want,
                "{word}"
            );
        }
        // no run: the thread decides
        t.status = ThreadStatus::Working;
        assert_eq!(derive_status(None, Some(&t)), NodeStatus::Running);
        t.status = ThreadStatus::Error;
        assert_eq!(derive_status(None, Some(&t)), NodeStatus::Failed);
        assert_eq!(derive_status(None, None), NodeStatus::Idle);
        // glyphs
        assert_eq!(NodeStatus::Running.glyph(), Some(RowStatus::Working));
        assert_eq!(NodeStatus::TimedOut.glyph(), Some(RowStatus::Error));
        assert_eq!(NodeStatus::Cancelled.glyph(), None);
        assert_eq!(NodeStatus::Interrupted.glyph(), None);
        assert!(NodeStatus::Interrupted.is_terminated());
        assert!(!NodeStatus::Interrupted.is_active());
        assert!(!NodeStatus::Interrupted.is_failure());
        assert!(NodeStatus::Waiting.is_active() && !NodeStatus::Done.is_active());
    }

    #[test]
    fn a_node_moves_from_running_to_done_between_builds() {
        let titles = HashMap::new();
        let threads = vec![
            thread(1, "O", AgentKind::ClaudeCode, ThreadLink::default()),
            thread(2, "C", AgentKind::Codex, child_link(1)),
        ];
        let before = build_forest(&input(&threads, &[run(2, "running", 1_000, None)], &titles));
        assert!(before.has_active(before.roots[0]));
        let after = build_forest(&input(
            &threads,
            &[run(2, "done", 1_000, Some(4_000))],
            &titles,
        ));
        assert!(!after.has_active(after.roots[0]));
        assert_eq!(after.totals(after.roots[0]).running, 0);
    }

    fn sample() -> (Forest, usize) {
        let titles = HashMap::new();
        let threads = vec![
            thread(1, "O", AgentKind::ClaudeCode, ThreadLink::default()),
            thread(2, "A", AgentKind::Codex, child_link(1)),
            thread(3, "B", AgentKind::Codex, child_link(1)),
            thread(4, "A1", AgentKind::Codex, child_link(2)),
        ];
        let runs = vec![
            run(2, "done", 10_000, Some(40_000)),
            run(3, "running", 20_000, None),
            run(4, "done", 15_000, Some(30_000)),
        ];
        let f = build_forest(&input(&threads, &runs, &titles));
        let root = f.roots[0];
        (f, root)
    }

    #[test]
    fn rows_follow_collapse_state() {
        let (f, root) = sample();
        let all = visible_rows(&f, root, &HashSet::new());
        let titles: Vec<_> = all.iter().map(|r| f.nodes[r.node].title.as_str()).collect();
        assert_eq!(titles, vec!["O", "A", "A1", "B"]);
        assert_eq!(all[2].depth, 2);
        let mut collapsed = HashSet::new();
        collapsed.insert(NodeKey::Thread(ThreadId(2)));
        let rows = visible_rows(&f, root, &collapsed);
        assert_eq!(rows.len(), 3);
        assert!(rows[1].collapsed && rows[1].has_children);
    }

    #[test]
    fn graph_places_columns_by_depth_and_centers_parents() {
        let (f, root) = sample();
        let g = graph_layout(&f, root, &HashSet::new());
        assert_eq!(g.cols, 3);
        assert_eq!(g.placed.len(), 4);
        assert_eq!(g.edges.len(), 3);
        let find = |title: &str| {
            *g.placed
                .iter()
                .find(|p| f.nodes[p.node].title == title)
                .unwrap()
        };
        assert_eq!(find("A1").col, 2);
        assert_eq!(find("A1").row, 0.0);
        assert_eq!(find("B").row, 1.0);
        assert_eq!(
            find("A").row,
            0.0,
            "a single child keeps its parent on its row"
        );
        assert_eq!(find("O").row, 0.5, "root between its two children");
        assert_eq!(g.rows, 2.0);
    }

    #[test]
    fn timeline_shows_parallelism() {
        let (f, root) = sample();
        let tl = timeline(&f, root, 50_000);
        assert_eq!(tl.bars.len(), 3);
        assert_eq!(tl.t0, 10_000);
        assert_eq!(tl.t1, 50_000, "the running bar reaches `now`");
        assert_eq!(tl.peak_parallel, 3);
        assert!((tl.frac(30_000) - 0.5).abs() < 1e-6);
        assert!(tl.bars.iter().any(|b| b.active));
        // an empty session
        let empty = timeline(&Forest::default(), 0, 5);
        assert!(empty.bars.is_empty() && empty.span_ms() >= 1);
    }

    #[test]
    fn agent_names_normalize() {
        assert_eq!(agent_id("Claude Code"), "claude");
        assert_eq!(agent_id("gemini (ACP)"), "gemini");
        assert_eq!(agent_id("Antigravity"), "agy");
        assert_eq!(agent_display("codex"), "Codex");
        assert_eq!(agent_display("my-agent"), "my-agent");
    }

    fn ext_proc(
        agent: &str,
        pid: u32,
        started_ms: i64,
        ended_ms: Option<i64>,
        exit_code: Option<i32>,
    ) -> ExternalProc {
        ExternalProc {
            agent: agent.into(),
            pid,
            cmdline_redacted: format!("{agent} -p task-{pid}"),
            cwd: Some(PathBuf::from("C:/repo")),
            model: Some("gemini-3-pro".into()),
            effort: Some("medium".into()),
            started_ms,
            ended_ms,
            exit_code,
            cpu_pct: ended_ms.is_none().then_some(8.5),
            rss_bytes: if ended_ms.is_none() {
                140 * 1024 * 1024
            } else {
                0
            },
        }
    }

    #[test]
    fn forest_attaches_external_nodes_under_thread_and_tab() {
        let mut titles = HashMap::new();
        titles.insert("tab-9".to_string(), "pwsh".to_string());
        // Thread 1 has NO harness delegations, only external agy children.
        let threads = vec![thread(
            1,
            "Sesión Claude",
            AgentKind::ClaudeCode,
            ThreadLink::default(),
        )];
        let mut external: HashMap<NodeKey, Vec<ExternalProc>> = HashMap::new();
        external.insert(
            NodeKey::Thread(ThreadId(1)),
            vec![
                ext_proc("agy", 4100, 10_000, None, None),
                ext_proc("codex", 4101, 12_000, Some(22_000), Some(1)),
            ],
        );
        external.insert(
            NodeKey::Tab("tab-9".into()),
            vec![ext_proc("gemini", 5200, 15_000, Some(20_000), Some(0))],
        );
        let f = build_forest(&ForestInput {
            threads: &threads,
            runs: &[],
            wanted: None,
            now_ms: 30_000,
            tab_titles: &titles,
            external: &external,
        });
        assert_eq!(f.roots.len(), 2);
        let t1_root = f.index_of(&NodeKey::Thread(ThreadId(1))).unwrap();
        assert_eq!(f.nodes[t1_root].children.len(), 2);
        assert!(f.has_active(t1_root));
        assert_eq!(f.default_root(), Some(t1_root));

        let agy_idx = f
            .index_of(&NodeKey::External {
                pid: 4100,
                started_ms: 10_000,
            })
            .unwrap();
        let agy = &f.nodes[agy_idx];
        assert!(agy.is_external());
        assert_eq!(agy.mark, AgentMark::Antigravity);
        assert_eq!(agy.status, NodeStatus::Running);
        assert_eq!(agy.depth, 1);
        assert_eq!(agy.duration_ms(30_000), Some(20_000));

        let codex_idx = f
            .index_of(&NodeKey::External {
                pid: 4101,
                started_ms: 12_000,
            })
            .unwrap();
        assert_eq!(f.nodes[codex_idx].status, NodeStatus::Failed);

        let totals = f.totals(t1_root);
        assert_eq!(totals.runs, 0);
        assert_eq!(totals.external, 2);
        assert_eq!(totals.running, 1);
        assert_eq!(totals.failed, 1);

        // Tree, graph, and timeline all include external nodes.
        let rows = visible_rows(&f, t1_root, &HashSet::new());
        assert_eq!(rows.len(), 3);
        let graph = graph_layout(&f, t1_root, &HashSet::new());
        assert_eq!(graph.placed.len(), 3);
        assert_eq!(graph.edges.len(), 2);
        let tl = timeline(&f, t1_root, 30_000);
        assert_eq!(tl.bars.len(), 2);
        assert_eq!(tl.peak_parallel, 2);
    }

    #[test]
    fn external_nodes_are_capped_at_200_evicting_oldest_finished_first() {
        let mut procs = Vec::new();
        // 150 finished + 80 running = 230 total -> must keep all 80 running + 120 newest finished.
        for i in 0..150u32 {
            procs.push(ext_proc(
                "agy",
                1000 + i,
                i64::from(i) * 100,
                Some(i64::from(i) * 100 + 50),
                Some(0),
            ));
        }
        for i in 0..80u32 {
            procs.push(ext_proc("agy", 5000 + i, 50_000 + i64::from(i), None, None));
        }
        let mut external = HashMap::new();
        external.insert(NodeKey::Tab("t".into()), procs);
        let titles = HashMap::new();
        let f = build_forest(&ForestInput {
            threads: &[],
            runs: &[],
            wanted: None,
            now_ms: 100_000,
            tab_titles: &titles,
            external: &external,
        });
        let root = f.index_of(&NodeKey::Tab("t".into())).unwrap();
        assert_eq!(f.nodes[root].children.len(), MAX_EXTERNAL_PER_SESSION);
        let running_count = f.nodes[root]
            .children
            .iter()
            .filter(|c| f.nodes[**c].status == NodeStatus::Running)
            .count();
        assert_eq!(running_count, 80, "all running processes must be preserved");
        // Oldest finished (pid 1000..1030) were evicted; pid 1030..1150 remain.
        assert!(
            f.index_of(&NodeKey::External {
                pid: 1000,
                started_ms: 0
            })
            .is_none()
        );
        assert!(
            f.index_of(&NodeKey::External {
                pid: 1149,
                started_ms: 14_900
            })
            .is_some()
        );
    }

    #[test]
    fn a_process_folder_resolves_to_the_deepest_project_that_contains_it() {
        let roots = vec![
            PathBuf::from(r"C:\Work\App"),
            PathBuf::from(r"C:\Work\App\tools"),
            PathBuf::from(r"C:\Work\Other"),
        ];
        let at = |p: &str| resolve_project(Some(Path::new(p)), &roots);
        // inside a project (case-insensitive, either slash)
        assert_eq!(
            at(r"c:\work\app\src\ui"),
            Some(PathBuf::from(r"C:\Work\App"))
        );
        assert_eq!(at("C:/Work/App"), Some(PathBuf::from(r"C:\Work\App")));
        // the deepest of two nested projects wins
        assert_eq!(
            at(r"C:\Work\App\tools\gen"),
            Some(PathBuf::from(r"C:\Work\App\tools"))
        );
        // a sibling that only shares the prefix is not inside it
        assert_eq!(
            at(r"C:\Work\Application"),
            Some(PathBuf::from(r"C:\Work\Application"))
        );
        // outside every project: its own folder; without a folder: nothing
        assert_eq!(at(r"D:\x"), Some(PathBuf::from(r"D:\x")));
        assert_eq!(resolve_project(None, &roots), None);
    }

    #[test]
    fn terminal_tabs_take_the_project_they_live_in() {
        let titles = HashMap::new();
        let mut external = HashMap::new();
        external.insert(
            NodeKey::Tab("7".into()),
            vec![ext_proc("agy", 4100, 10_000, None, None)],
        );
        let mut f = build_forest(&ForestInput {
            threads: &[],
            runs: &[],
            wanted: None,
            now_ms: 30_000,
            tab_titles: &titles,
            external: &external,
        });
        let tab = f.index_of(&NodeKey::Tab("7".into())).unwrap();
        assert_eq!(f.nodes[tab].project, None);
        let mut projects = HashMap::new();
        projects.insert("7".to_string(), PathBuf::from(r"C:\Work\App"));
        f.apply_tab_projects(&projects);
        assert_eq!(f.nodes[tab].project, Some(PathBuf::from(r"C:\Work\App")));
    }
