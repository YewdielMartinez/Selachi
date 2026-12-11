    use super::*;
    use crate::teams::Scope;
    use std::sync::atomic::AtomicUsize;
    use super::driver::lock;
    use crate::teams::record::TeamStatus;
    use crate::teams::Team;
    use crate::mcp::runs::Spec;
    use crate::mcp::CallState;
    use crate::output::{RunResult, RunStatus};
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    fn role(name: &str, extra: &str) -> Role {
        Role::from_toml(
            &format!(
                "name=\"{name}\"\nrole=\"{}\"\nfocus=\"focus of {name}\"\nagent=\"codex\"\n{extra}",
                name.to_uppercase()
            ),
            Path::new("C:/x/r.toml"),
            Scope::Global,
        )
        .unwrap()
    }

    fn team_of(mode: &str, extra: &str, roles: Vec<Role>, synth: Option<Role>) -> ResolvedTeam {
        let names: Vec<String> = roles.iter().map(|r| format!("\"{}\"", r.name)).collect();
        let synth_line = synth
            .as_ref()
            .map(|s| format!("synthesizer=\"{}\"\n", s.name))
            .unwrap_or_default();
        let team = Team::from_toml(
            &format!(
                "name=\"Eq\"\nmode=\"{mode}\"\nroles=[{}]\n{synth_line}{extra}",
                names.join(",")
            ),
            Path::new("C:/x/t.toml"),
            Scope::Global,
        )
        .unwrap();
        ResolvedTeam {
            team,
            roles,
            synthesizer: synth,
        }
    }

    /// What a scripted role answers: status, report, files changed, billable tokens, delay in ms.
    type Answer = (RunStatus, String, Vec<String>, u64, u64);
    type ScriptFn = dyn Fn(&Spec) -> Answer + Send + Sync;

    /// A runner that answers from a script, records what it was asked and how many ran at once.
    struct Scripted {
        reg: Registry,
        _dir: tempfile::TempDir,
        cap: Permission,
        conc: usize,
        touched: Option<Vec<String>>,
        /// role marker (in the prompt) -> (status, summary, files, billable tokens, delay ms)
        script: Box<ScriptFn>,
        seen: Mutex<Vec<Spec>>,
        now: AtomicUsize,
        peak: AtomicUsize,
        next_id: AtomicUsize,
        diff: Result<String, String>,
    }

    impl Scripted {
        fn new(
            script: impl Fn(&Spec) -> (RunStatus, String, Vec<String>, u64, u64) + Send + Sync + 'static,
        ) -> Scripted {
            let dir = tempfile::tempdir().unwrap();
            Scripted {
                reg: Registry::new(dir.path()),
                _dir: dir,
                cap: Permission::AcceptEdits,
                conc: 8,
                touched: Some(Vec::new()),
                script: Box::new(script),
                seen: Mutex::new(Vec::new()),
                now: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
                next_id: AtomicUsize::new(100),
                diff: Ok("diff --git a/a.rs b/a.rs\n+nuevo\n".into()),
            }
        }
        fn prompts(&self) -> Vec<String> {
            lock(&self.seen).iter().map(|s| s.prompt.clone()).collect()
        }
        fn spec_for(&self, who: &str) -> Spec {
            lock(&self.seen)
                .iter()
                .find(|s| s.prompt.contains(&format!("Eres «{}»", who.to_uppercase())))
                .cloned()
                .unwrap_or_else(|| panic!("no run of {who}: {:?}", self.prompts()))
        }
    }

    impl RoleRunner for Scripted {
        fn run(&self, spec: &Spec, state: &CallState, on_run_id: &dyn Fn(&str)) -> RunResult {
            let n = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(n, Ordering::SeqCst);
            lock(&self.seen).push(spec.clone());
            let id = self.next_id.fetch_add(1, Ordering::SeqCst).to_string();
            on_run_id(&id);
            let (status, summary, files, tokens, delay) = (self.script)(spec);
            let mut waited = 0;
            let mut status = status;
            while waited < delay {
                if state.is_cancelled() {
                    status = RunStatus::Cancelled;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
                waited += 10;
            }
            self.now.fetch_sub(1, Ordering::SeqCst);
            let mut r = RunResult::empty(status);
            r.run_id = Some(id);
            r.summary = summary;
            r.files_changed = files;
            r.usage = crate::output::UsageOut::new(tokens, 0, 0, 0);
            r.reason = (status != RunStatus::Done).then(|| format!("it ended {}", status.as_str()));
            r
        }
        fn diff(&self, _id: &str) -> Result<String, String> {
            self.diff.clone()
        }
        fn touched_files(&self, _cwd: &Path) -> Option<Vec<String>> {
            self.touched.clone()
        }
        fn registry(&self) -> &Registry {
            &self.reg
        }
        fn caller_cap(&self) -> Permission {
            self.cap
        }
        fn max_concurrent(&self) -> usize {
            self.conc
        }
        fn profile_permission(&self, _cwd: &Path, _p: &str) -> Option<Permission> {
            None
        }
    }

    fn request(task: &str) -> TeamRequest {
        TeamRequest {
            task: task.into(),
            cwd: PathBuf::from("C:/proj"),
            launcher: "cli".into(),
            ..TeamRequest::default()
        }
    }

    fn ok(summary: &str) -> (RunStatus, String, Vec<String>, u64, u64) {
        (RunStatus::Done, summary.into(), Vec::new(), 10, 0)
    }

    #[test]
    fn fan_out_sends_the_task_to_every_role_in_parallel_under_the_limit() {
        let r = Scripted::new(|s| {
            (
                RunStatus::Done,
                format!("report {}", s.prompt.len() % 7),
                Vec::new(),
                5,
                120,
            )
        });
        let team = team_of(
            "broadcast",
            "max_concurrent=2\n",
            vec![role("a", ""), role("b", ""), role("c", ""), role("d", "")],
            None,
        );
        let rec = run_team(&r, &team, &request("revisa auth"), &|_| {});
        assert_eq!(rec.status, TeamStatus::Done);
        assert_eq!(rec.entries.len(), 4);
        assert!(rec
            .entries
            .iter()
            .all(|e| e.state == RoleState::Done && e.run_id.is_some()));
        // every role got the task, from its own point of view
        for p in r.prompts() {
            assert!(p.contains("revisa auth") && p.contains("## Tu rol"), "{p}");
        }
        assert!(r.spec_for("c").prompt.contains("focus of c"));
        let peak = r.peak.load(Ordering::SeqCst);
        assert_eq!(peak, 2, "max_concurrent = 2 with 4 roles");
        // the record on disk is the final one
        let disk = r.reg.load_team(&rec.team_run_id).unwrap();
        assert_eq!(disk.status, TeamStatus::Done);
        assert_eq!(disk.tokens_used, 20);
        assert!(rec.synthesis.is_none());
        // [delegation] max_concurrent also limits it
        let mut r2 = Scripted::new(|_| (RunStatus::Done, "x".into(), Vec::new(), 1, 80));
        r2.conc = 1;
        run_team(&r2, &team, &request("t"), &|_| {});
        assert_eq!(r2.peak.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn permissions_never_exceed_the_caller_and_editing_roles_get_a_worktree() {
        let mut r = Scripted::new(|_| ok("x"));
        r.cap = Permission::ReadOnly;
        let team = team_of(
            "broadcast",
            "",
            vec![
                role("edit", "permission=\"accept-edits\"\n"),
                role("read", "permission=\"read-only\"\n"),
                role("plain", ""),
            ],
            None,
        );
        run_team(&r, &team, &request("t"), &|_| {});
        for who in ["edit", "read", "plain"] {
            let s = r.spec_for(who);
            assert_eq!(s.permission.as_deref(), Some("read-only"), "{who}");
            assert!(
                !s.worktree,
                "{who} cannot edit when the caller is read-only"
            );
        }
        // with a caller that may edit, the editing role gets its own worktree and the others not
        let r = Scripted::new(|_| ok("x"));
        run_team(&r, &team, &request("t"), &|_| {});
        assert_eq!(
            r.spec_for("edit").permission.as_deref(),
            Some("accept-edits")
        );
        assert!(r.spec_for("edit").worktree);
        assert!(!r.spec_for("read").worktree);
        assert!(!r.spec_for("plain").worktree);
        // a role with a profile and no permission of its own leaves it to the profile
        let with_profile = team_of(
            "broadcast",
            "",
            vec![Role::from_toml(
                "name=\"p\"\nrole=\"P\"\nfocus=\"f\"\nprofile=\"Tests\"\n",
                Path::new("x.toml"),
                Scope::Global,
            )
            .unwrap()],
            None,
        );
        let r = Scripted::new(|_| ok("x"));
        run_team(&r, &with_profile, &request("t"), &|_| {});
        let s = lock(&r.seen)[0].clone();
        assert_eq!(
            (s.permission, s.profile.as_deref(), s.agent),
            (None, Some("Tests"), None)
        );
    }

    #[test]
    fn review_mode_runs_the_executor_first_and_the_reviewers_get_its_diff() {
        let order = Arc::new(Mutex::new(Vec::<String>::new()));
        let o = order.clone();
        let r = Scripted::new(move |s| {
            let who = s
                .prompt
                .split('«')
                .nth(1)
                .and_then(|x| x.split('»').next())
                .unwrap_or("?")
                .to_string();
            lock(&o).push(who.clone());
            if who == "EXEC" {
                (
                    RunStatus::Done,
                    "cambié a.rs".into(),
                    vec!["a.rs".into()],
                    7,
                    60,
                )
            } else {
                (
                    RunStatus::Done,
                    format!("revisión de {who}"),
                    Vec::new(),
                    3,
                    0,
                )
            }
        });
        let team = team_of(
            "review",
            "executor=\"exec\"\n",
            vec![
                role("rev1", ""),
                role("exec", "permission=\"accept-edits\"\n"),
                role("rev2", ""),
            ],
            None,
        );
        let rec = run_team(&r, &team, &request("arregla el bug"), &|_| {});
        assert_eq!(rec.status, TeamStatus::Done);
        let seen = lock(&order).clone();
        assert_eq!(
            seen[0], "EXEC",
            "the executor runs before any reviewer: {seen:?}"
        );
        assert_eq!(seen.len(), 3);
        // the executor does not get a diff; the reviewers do, with its report
        assert!(!r.spec_for("exec").prompt.contains("```diff"));
        for who in ["rev1", "rev2"] {
            let p = r.spec_for(who).prompt;
            assert!(p.contains("```diff") && p.contains("+nuevo"), "{who}: {p}");
            assert!(
                p.contains("cambié a.rs") && p.contains("hecho por «EXEC»"),
                "{p}"
            );
            assert!(p.contains("arregla el bug"));
            assert!(!r.spec_for(who).worktree);
        }
        assert!(r.spec_for("exec").worktree);
        assert_eq!(rec.entries[0].phase, Phase::Executor);
        assert_eq!(rec.entries[1].phase, Phase::Review);
    }

    #[test]
    fn review_without_a_finished_executor_or_changes_skips_the_reviewers() {
        let team = team_of(
            "review",
            "executor=\"exec\"\n",
            vec![
                role("exec", "permission=\"accept-edits\"\n"),
                role("rev", ""),
            ],
            None,
        );
        // the executor fails
        let r = Scripted::new(|s| {
            if s.prompt.starts_with("Eres «EXEC»") {
                (RunStatus::Error, "boom".into(), Vec::new(), 1, 0)
            } else {
                ok("x")
            }
        });
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert_eq!(rec.entries[1].state, RoleState::Skipped);
        assert!(rec.entries[1]
            .reason
            .as_deref()
            .unwrap()
            .contains("did not finish"));
        assert_eq!(rec.status, TeamStatus::Error);
        assert_eq!(r.prompts().len(), 1);
        // the executor changes nothing
        let r = Scripted::new(|_| ok("nada que cambiar"));
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(rec.entries[1]
            .reason
            .as_deref()
            .unwrap()
            .contains("changed no files"));
        assert_eq!(r.prompts().len(), 1);
        // the diff cannot be read: the reviewers still run, told why
        let mut r = Scripted::new(|s| {
            if s.prompt.starts_with("Eres «EXEC»") {
                (RunStatus::Done, "ok".into(), vec!["a.rs".into()], 1, 0)
            } else {
                ok("rev")
            }
        });
        r.diff = Err("no checkpoint".into());
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(r
            .spec_for("rev")
            .prompt
            .contains("No hay diff disponible: no checkpoint"));
        assert!(rec.notes.iter().any(|n| n.contains("diff is unavailable")));
    }

    #[test]
    fn synthesis_merges_the_reports_by_a_role_or_leaves_them_to_the_orchestrator() {
        let r = Scripted::new(|s| {
            if s.prompt.starts_with("Eres «SINT»") {
                (RunStatus::Done, "informe final".into(), Vec::new(), 4, 0)
            } else if s.prompt.starts_with("Eres «B»") {
                (RunStatus::Error, "".into(), Vec::new(), 1, 0)
            } else {
                ok("hallazgo de A")
            }
        });
        let team = team_of(
            "synthesis",
            "",
            vec![role("a", ""), role("b", "")],
            Some(role("sint", "")),
        );
        let rec = run_team(&r, &team, &request("tarea"), &|_| {});
        // the synthesizer ran last, once, and saw what each role said and who failed
        let p = r.spec_for("sint").prompt;
        assert!(
            p.contains("### A (role)") && p.contains("hallazgo de A"),
            "{p}"
        );
        assert!(
            p.contains("## Roles sin informe") && p.contains("B (error"),
            "{p}"
        );
        assert!(p.contains("Conflictos") && p.contains("Prioridades") && p.contains("Qué aplicar"));
        assert_eq!(r.prompts().len(), 3);
        let syn = rec.synthesis.as_ref().unwrap();
        assert_eq!(
            (syn.by.as_str(), syn.report.as_deref()),
            ("sint", Some("informe final"))
        );
        assert_eq!(rec.entries.last().unwrap().phase, Phase::Synthesis);
        assert_eq!(rec.status, TeamStatus::Partial);
        // without a synthesizer role the orchestrator gets the merged prompt
        let r = Scripted::new(|_| ok("hallazgo"));
        let team = team_of("synthesis", "", vec![role("a", ""), role("b", "")], None);
        let rec = run_team(&r, &team, &request("tarea"), &|_| {});
        let syn = rec.synthesis.unwrap();
        assert_eq!(syn.by, "orchestrator");
        assert!(syn.prompt.unwrap().contains("hallazgo"));
        assert_eq!(r.prompts().len(), 2, "no extra run");
        // when nothing produced a report there is nothing to merge
        let r = Scripted::new(|_| (RunStatus::Error, String::new(), Vec::new(), 0, 0));
        let team = team_of("synthesis", "", vec![role("a", "")], Some(role("sint", "")));
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert_eq!(rec.entries[1].state, RoleState::Skipped);
        assert_eq!(rec.status, TeamStatus::Error);
        assert_eq!(r.prompts().len(), 1);
    }

    #[test]
    fn when_skips_the_roles_whose_files_are_not_touched() {
        let team = team_of(
            "broadcast",
            "",
            vec![
                role("front", "when=[\"**/*.tsx\"]\n"),
                role("back", "when=[\"src/**/*.rs\"]\n"),
                role("any", ""),
            ],
            None,
        );
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = Some(vec!["web/App.tsx".into(), "README.md".into()]);
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        let by = |n: &str| rec.entry(n).unwrap().clone();
        assert_eq!(by("front").state, RoleState::Done);
        assert_eq!(by("back").state, RoleState::Skipped);
        assert!(by("back")
            .reason
            .unwrap()
            .contains("none of the touched files matches"));
        assert_eq!(by("any").state, RoleState::Done);
        assert_eq!(r.prompts().len(), 2);
        assert_eq!(
            rec.status,
            TeamStatus::Done,
            "a skipped role is not a failure"
        );
        // explicit files win over the project's changes
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = Some(vec![]);
        let mut req = request("t");
        req.files = Some(vec!["src/a/b.rs".into()]);
        let rec = run_team(&r, &team, &req, &|_| {});
        assert_eq!(rec.entry("back").unwrap().state, RoleState::Done);
        assert_eq!(rec.entry("front").unwrap().state, RoleState::Skipped);
        // an untouched project skips them all, and says how to run anyway
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = Some(vec![]);
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(rec
            .entry("front")
            .unwrap()
            .reason
            .as_deref()
            .unwrap()
            .contains("--all"));
        // `--all`
        let mut req = request("t");
        req.ignore_when = true;
        let r = Scripted::new(|_| ok("x"));
        let rec = run_team(&r, &team, &req, &|_| {});
        assert!(rec.entries.iter().all(|e| e.state == RoleState::Done));
        // not a git repository: the roles run, with a note
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = None;
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(rec.entries.iter().all(|e| e.state == RoleState::Done));
        assert!(rec
            .notes
            .iter()
            .any(|n| n.contains("touched files are unknown")));
    }

    #[test]
    fn the_team_budget_is_the_sum_of_the_roles() {
        // pure allocation
        assert_eq!(allocate_budget(None, 0, 0, 3, Some(5)).unwrap(), Some(5));
        assert_eq!(allocate_budget(None, 0, 0, 3, None).unwrap(), None);
        assert_eq!(
            allocate_budget(Some(900), 0, 0, 3, None).unwrap(),
            Some(300)
        );
        assert_eq!(
            allocate_budget(Some(900), 0, 0, 3, Some(100)).unwrap(),
            Some(100)
        );
        assert_eq!(
            allocate_budget(Some(900), 0, 0, 3, Some(5000)).unwrap(),
            Some(900)
        );
        assert_eq!(
            allocate_budget(Some(900), 500, 300, 3, None).unwrap(),
            Some(100)
        );
        assert!(allocate_budget(Some(900), 600, 300, 3, None)
            .unwrap_err()
            .contains("spent"));
        // through a run: each role is capped, and what the first ones used is not given again
        let r = Scripted::new(|_| (RunStatus::Done, "x".into(), Vec::new(), 400, 0));
        let team = team_of(
            "broadcast",
            "budget_tokens=1000\nmax_concurrent=1\n",
            vec![role("a", ""), role("b", ""), role("c", ""), role("d", "")],
            None,
        );
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        let caps: Vec<Option<u64>> = rec.entries.iter().map(|e| e.budget_tokens).collect();
        assert_eq!(caps[0], Some(250));
        assert_eq!(lock(&r.seen)[0].budget_tokens, Some(250));
        // 400 tokens each: after three roles 1200 > 1000, the fourth finds nothing left
        assert_eq!(
            rec.entries[3].state,
            RoleState::Skipped,
            "{:?}",
            rec.entries
                .iter()
                .map(|e| (e.state, e.budget_tokens))
                .collect::<Vec<_>>()
        );
        assert!(rec.entries[3]
            .reason
            .as_deref()
            .unwrap()
            .contains("budget is spent"));
        assert_eq!(rec.budget_tokens, Some(1000));
        // a role's own budget is respected, and a request can only lower the team's
        let r = Scripted::new(|_| ok("x"));
        let team = team_of(
            "broadcast",
            "budget_tokens=1000\n",
            vec![role("a", "budget_tokens=50\n"), role("b", "")],
            None,
        );
        let mut req = request("t");
        req.budget_tokens = Some(400);
        let rec = run_team(&r, &team, &req, &|_| {});
        assert_eq!(rec.budget_tokens, Some(400));
        assert_eq!(r.spec_for("a").budget_tokens, Some(50));
        assert_eq!(r.spec_for("b").budget_tokens, Some(200));
    }

    #[test]
    fn cancelling_the_team_cancels_every_running_role_and_starts_no_other() {
        let r = Arc::new(Scripted::new(|_| {
            (RunStatus::Done, "x".into(), Vec::new(), 1, 5000)
        }));
        let team = team_of(
            "broadcast",
            "max_concurrent=2\n",
            vec![role("a", ""), role("b", ""), role("c", ""), role("d", "")],
            None,
        );
        let id_seen = Arc::new(Mutex::new(None::<String>));
        let rr = r.clone();
        let seen = id_seen.clone();
        let started = Instant::now();
        let h = std::thread::scope(|sc| {
            let t = sc.spawn(|| {
                run_team(&*rr, &team, &request("t"), &|id| {
                    *lock(&seen) = Some(id.to_string())
                })
            });
            // wait until two roles run, then cancel through the marker, like `team cancel`
            let until = Instant::now() + Duration::from_secs(5);
            while r.now.load(Ordering::SeqCst) < 2 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            let id = lock(&id_seen).clone().expect("the team id is announced");
            r.reg.request_team_cancel(&id).unwrap();
            t.join().unwrap()
        });
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the roles stopped early"
        );
        assert_eq!(h.status, TeamStatus::Cancelled);
        let states: Vec<RoleState> = h.entries.iter().map(|e| e.state).collect();
        assert_eq!(
            states
                .iter()
                .filter(|s| **s == RoleState::Cancelled)
                .count(),
            4,
            "{states:?}"
        );
        assert_eq!(r.prompts().len(), 2, "the queued roles never started");
        // the marker is cleaned up
        assert!(!r.reg.team_cancel_requested(&h.team_run_id));
    }

    #[test]
    fn role_prompts_state_the_limits_that_are_enforced_and_omit_the_unknown() {
        let team = team_of(
            "broadcast",
            "",
            vec![
                role("a", "timeout=\"20m\"\n"),
                role("b", ""),
            ],
            None,
        );
        let timed = role_prompt(&team.team, &team.roles[0], "t", None, Some(50));
        assert!(timed.contains("## Límites de esta ejecución"), "{timed}");
        assert!(timed.contains("Tiempo máximo: 20 minutos"), "{timed}");
        assert!(timed.contains("Presupuesto de tokens: 50"), "{timed}");
        assert!(timed.contains("deja el trabajo en un estado coherente"), "{timed}");
        let bare = role_prompt(&team.team, &team.roles[1], "t", None, None);
        assert!(!bare.contains("Límites de esta ejecución"), "{bare}");
    }

    #[test]
    fn dry_specs_show_each_roles_prompt_and_limits_without_running() {
        let r = Scripted::new(|_| ok("x"));
        let team = team_of(
            "review",
            "executor=\"exec\"\nbudget_tokens=900\n",
            vec![
                role("exec", "permission=\"accept-edits\"\n"),
                role("rev", ""),
            ],
            Some(role("sint", "")),
        );
        let specs = dry_specs(&r, &team, &request("la tarea"));
        assert_eq!(specs.len(), 3);
        assert!(r.prompts().is_empty(), "nothing ran");
        assert_eq!(specs[0].0.phase, Phase::Executor);
        assert!(specs[0].1.worktree && specs[0].1.prompt.contains("la tarea"));
        assert!(specs[1].1.prompt.contains("cuando termine"));
        assert_eq!(specs[2].0.phase, Phase::Synthesis);
        assert_eq!(specs[0].1.budget_tokens, Some(300));
        // the prompt says the limit the harness enforces for that role
        assert!(
            specs[0].1.prompt.contains("Presupuesto de tokens: 300"),
            "{}",
            specs[0].1.prompt
        );
        assert!(!specs[0].1.prompt.contains("Tiempo máximo"));
        let req = spec_to_request(&specs[0].1);
        assert_eq!(
            (req.permission, req.worktree, req.agent.as_str()),
            (Permission::AcceptEdits, true, "codex")
        );
    }
