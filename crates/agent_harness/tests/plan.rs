#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The plan engine and `selachi-agent plan ...` end to end: validation, the dependency order, the
//! read-only parallelism, the scope and check verifications, retries, the budget, draft -> start,
//! cancellation, the record shape, and apply with the real scripted fake agent (no model).

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_harness::mcp::runs::Spec;
use agent_harness::mcp::CallState;
use agent_harness::output::{RunResult, RunStatus, UsageOut};
use agent_harness::plan::engine::{run_plan, PlanRunner};
use agent_harness::plan::record::{self, AttemptStatus, PlanRecord, PlanStatus, TaskState};
use agent_harness::plan::{Plan, PlanFile, ProfileView};
use agent_harness::policy::Permission;
use agent_harness::registry::Registry;
use common::*;
use serde_json::Value;

// ---------------------------------------------------------------------------
// A scripted PlanRunner (no process, no model)
// ---------------------------------------------------------------------------

/// What one scripted run answers: status, report, files changed, billable tokens.
type Answer = (RunStatus, String, Vec<String>, u64);
type ScriptFn = Box<dyn Fn(&Spec, usize) -> Answer + Send + Sync>;

struct Scripted {
    reg: Registry,
    _dir: tempfile::TempDir,
    profiles: HashMap<String, ProfileView>,
    script: ScriptFn,
    now: AtomicUsize,
    peak: AtomicUsize,
    next_id: AtomicUsize,
    log: Mutex<Vec<String>>,
    delay_ms: u64,
    profile_worktree: bool,
}

impl Scripted {
    fn new(
        profiles: Vec<(&str, Permission)>,
        script: impl Fn(&Spec, usize) -> Answer + Send + Sync + 'static,
    ) -> Scripted {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::new(dir.path());
        Scripted {
            reg,
            _dir: dir,
            profiles: profiles
                .into_iter()
                .map(|(name, permission)| {
                    (
                        name.to_string(),
                        ProfileView {
                            agent: "codex".into(),
                            model: None,
                            permission,
                            worktree: false,
                            write_scope: Vec::new(),
                            checks: Vec::new(),
                            memory: false,
                        },
                    )
                })
                .collect(),
            script: Box::new(script),
            now: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            next_id: AtomicUsize::new(1000),
            log: Mutex::new(Vec::new()),
            delay_ms: 0,
            profile_worktree: false,
        }
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    fn plans_dir(&self) -> PathBuf {
        record::plans_dir(&self.reg)
    }
}

/// The task id, which the tests use as the task goal.
fn who(spec: &Spec) -> String {
    spec.prompt
        .split("## Tu tarea\n")
        .nth(1)
        .and_then(|s| s.lines().next())
        .unwrap_or("?")
        .trim()
        .to_string()
}

impl PlanRunner for Scripted {
    fn run(&self, spec: &Spec, state: &CallState, on_run_id: &dyn Fn(&str)) -> RunResult {
        let n = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(n, Ordering::SeqCst);
        let id = self.next_id.fetch_add(1, Ordering::SeqCst).to_string();
        on_run_id(&id);
        let name = who(spec);
        self.log.lock().unwrap().push(format!("start:{name}"));
        let (status, summary, files, tokens) = (self.script)(spec, id.parse().unwrap_or(0));
        let mut waited = 0;
        let mut status = status;
        while waited < self.delay_ms {
            if state.is_cancelled() {
                status = RunStatus::Cancelled;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            waited += 10;
        }
        self.now.fetch_sub(1, Ordering::SeqCst);
        self.log.lock().unwrap().push(format!("done:{name}"));
        let mut r = RunResult::empty(status);
        r.run_id = Some(id);
        r.summary = summary;
        r.files_changed = files;
        r.usage = UsageOut::new(tokens, 0, 0, 0);
        r.reason = (status != RunStatus::Done).then(|| format!("ended {}", status.as_str()));
        r
    }

    fn registry(&self) -> &Registry {
        &self.reg
    }

    fn caller_cap(&self) -> Permission {
        Permission::AcceptEdits
    }

    fn max_concurrent(&self) -> usize {
        8
    }

    fn profile(&self, _project: &Path, name: &str) -> Option<ProfileView> {
        let mut p = self.profiles.get(name).cloned()?;
        p.worktree = self.profile_worktree;
        Some(p)
    }
}

fn ok(summary: &str) -> Answer {
    (RunStatus::Done, summary.into(), Vec::new(), 5)
}

fn plan_of(text: &str, profile_ok: &dyn Fn(&str) -> bool) -> Plan {
    PlanFile::parse_toml(
        &format!("name=\"Plan de prueba\"\ngoal=\"probar el motor\"\n{text}"),
        Path::new("plan.toml"),
    )
    .unwrap()
    .validate(Path::new("plan.toml"), profile_ok)
    .unwrap()
}

fn rec_for(plan: &Plan, project: &Path, profiles: &[(&str, Permission)]) -> PlanRecord {
    let views: HashMap<&str, Permission> = profiles.iter().copied().collect();
    PlanRecord::from_plan(
        plan,
        project,
        "plan-20260101-000000-a1b2".into(),
        Some(PathBuf::from("plan.toml")),
        &|name| {
            views.get(name).map(|&permission| ProfileView {
                agent: "codex".into(),
                model: None,
                permission,
                worktree: false,
                write_scope: Vec::new(),
                checks: Vec::new(),
                memory: false,
            })
        },
    )
}

fn profile_table() -> Vec<(&'static str, Permission)> {
    vec![
        ("Arquitecto", Permission::ReadOnly),
        ("Backend", Permission::AcceptEdits),
        ("Tester", Permission::ReadOnly),
    ]
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

#[test]
fn validation_reports_cycles_missing_dependencies_duplicates_and_profiles() {
    let cycle = PlanFile::parse_toml(
        "name=\"P\"\ngoal=\"g\"\n[[task]]\nid=\"a\"\nprofile=\"P\"\ngoal=\"x\"\ndepends=[\"b\"]\n[[task]]\nid=\"b\"\nprofile=\"P\"\ngoal=\"y\"\ndepends=[\"a\"]\n",
        Path::new("p.toml"),
    )
    .unwrap();
    let e = cycle.validate(Path::new("p.toml"), &|_| true).unwrap_err();
    assert!(e.problems.join("; ").contains("a -> b -> a"), "{e}");

    let missing = PlanFile::parse_toml(
        "name=\"P\"\ngoal=\"g\"\n[[task]]\nid=\"a\"\nprofile=\"P\"\ngoal=\"x\"\ndepends=[\"nope\"]\n",
        Path::new("p.toml"),
    )
    .unwrap();
    let e = missing
        .validate(Path::new("p.toml"), &|_| true)
        .unwrap_err();
    assert!(e.problems.join("; ").contains("depends on \"nope\""), "{e}");

    let dup = PlanFile::parse_toml(
        "name=\"P\"\ngoal=\"g\"\n[[task]]\nid=\"a\"\nprofile=\"P\"\ngoal=\"x\"\n[[task]]\nid=\"a\"\nprofile=\"P\"\ngoal=\"y\"\n",
        Path::new("p.toml"),
    )
    .unwrap();
    let e = dup.validate(Path::new("p.toml"), &|_| true).unwrap_err();
    assert!(e.problems.join("; ").contains("repeated"), "{e}");

    let no_profile = PlanFile::parse_toml(
        "name=\"P\"\ngoal=\"g\"\n[[task]]\nid=\"a\"\nprofile=\"Fantasma\"\ngoal=\"x\"\n",
        Path::new("p.toml"),
    )
    .unwrap();
    let e = no_profile
        .validate(Path::new("p.toml"), &|n| n != "Fantasma")
        .unwrap_err();
    assert!(e.problems.join("; ").contains("does not exist"), "{e}");
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

#[test]
fn dependency_order_and_read_only_tasks_in_parallel() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"
[[task]]
id = "a"
profile = "Arquitecto"
goal = "a"

[[task]]
id = "b"
profile = "Arquitecto"
goal = "b"

[[task]]
id = "w"
profile = "Backend"
goal = "w"
depends = ["a", "b"]
scope = ["**"]

[[task]]
id = "t"
profile = "Tester"
goal = "t"
depends = ["w"]
"#,
        &|_| true,
    );
    let mut runner = Scripted::new(profile_table(), |spec, _| {
        ok(&format!("listo {}", who(spec)))
    });
    runner.delay_ms = 120;
    let rec = rec_for(&plan, &repo, &profile_table());
    let out = run_plan(&runner, &plan, rec);
    assert_eq!(out.status, PlanStatus::Done, "{}", out.to_text());
    assert!(out.tasks.iter().all(|t| t.state == TaskState::Done));
    // both read-only tasks ran at once; the writing one waited for them and ran alone
    assert_eq!(runner.peak(), 2, "a and b in parallel");
    let log = runner.log();
    let pos = |s: &str| {
        log.iter()
            .position(|x| x == s)
            .unwrap_or_else(|| panic!("{s} in {log:?}"))
    };
    assert!(
        pos("start:w") > pos("done:a") && pos("start:w") > pos("done:b"),
        "{log:?}"
    );
    assert!(pos("start:t") > pos("done:w"), "{log:?}");
    // the record on disk is the final one
    let disk = record::load(&runner.plans_dir(), &out.id).unwrap();
    assert_eq!(disk.status, PlanStatus::Done);
    assert_eq!(disk.tasks.len(), 4);
    assert!(disk.worktree.as_ref().is_some_and(|w| w.is_dir()));
    assert!(disk
        .branch
        .as_deref()
        .unwrap_or("")
        .starts_with("selachi/plan-"));
}

#[test]
fn a_scope_violation_fails_and_a_retry_can_fix_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"max_retries = 1
[[task]]
id = "w"
profile = "Backend"
goal = "w"
scope = ["src/**"]
"#,
        &|_| true,
    );
    let c = Arc::new(AtomicUsize::new(0));
    let runner = Scripted::new(profile_table(), move |spec, _| {
        let n = c.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 {
            (
                RunStatus::Done,
                "toqué README".into(),
                vec!["README.md".into()],
                5,
            )
        } else {
            ok(&format!("listo {}", who(spec)))
        }
    });
    let out = run_plan(&runner, &plan, rec_for(&plan, &repo, &profile_table()));
    assert_eq!(out.status, PlanStatus::Done, "{}", out.to_text());
    let t = &out.tasks[0];
    assert_eq!(t.state, TaskState::Done);
    assert_eq!(t.attempts.len(), 2);
    assert_eq!(
        t.attempts[0].scope_violations,
        ["README.md"],
        "the first attempt is recorded with its violation"
    );
}

#[test]
fn no_retries_means_the_task_fails_and_its_dependents_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"max_retries = 0
[[task]]
id = "w"
profile = "Backend"
goal = "w"
scope = ["src/**"]

[[task]]
id = "after"
profile = "Tester"
goal = "after"
depends = ["w"]
"#,
        &|_| true,
    );
    let runner = Scripted::new(profile_table(), |_, _| {
        (
            RunStatus::Done,
            "toqué README".into(),
            vec!["README.md".into()],
            5,
        )
    });
    let out = run_plan(&runner, &plan, rec_for(&plan, &repo, &profile_table()));
    assert_eq!(out.status, PlanStatus::Failed, "{}", out.to_text());
    assert_eq!(out.tasks[0].state, TaskState::Failed);
    assert!(out.tasks[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("README.md"));
    assert_eq!(out.tasks[1].state, TaskState::Skipped);
    assert!(out.tasks[1].reason.as_deref().unwrap().contains("w"));
    assert_eq!(
        runner
            .log()
            .iter()
            .filter(|l| l.starts_with("start:"))
            .count(),
        1
    );
}

#[test]
fn a_failing_check_retries_and_then_fails_the_task() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"max_retries = 1
[[task]]
id = "a"
profile = "Tester"
goal = "a"
checks = ["exit /b 1"]

[[task]]
id = "b"
profile = "Tester"
goal = "b"
depends = ["a"]
"#,
        &|_| true,
    );
    let runner = Scripted::new(profile_table(), |_, _| ok("hecho"));
    let out = run_plan(&runner, &plan, rec_for(&plan, &repo, &profile_table()));
    assert_eq!(out.status, PlanStatus::Failed, "{}", out.to_text());
    let t = &out.tasks[0];
    assert_eq!(t.state, TaskState::Failed);
    assert_eq!(t.attempts.len(), 2, "one retry");
    assert!(!t.attempts[0].checks[0].ok);
    assert_eq!(t.attempts[0].checks[0].exit_code, Some(1));
    assert_eq!(t.attempts[1].checks.len(), 1);
    assert!(!t.attempts[1].checks[0].ok);
    assert_eq!(
        out.tasks[1].state,
        TaskState::Skipped,
        "the dependent waits for nothing"
    );
}

#[test]
fn the_budget_stops_the_next_task() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"budget_tokens = 5
[[task]]
id = "a"
profile = "Tester"
goal = "a"

[[task]]
id = "b"
profile = "Tester"
goal = "b"
depends = ["a"]
"#,
        &|_| true,
    );
    let runner = Scripted::new(profile_table(), |_, _| {
        (RunStatus::Done, "gasté".into(), Vec::new(), 10)
    });
    let out = run_plan(&runner, &plan, rec_for(&plan, &repo, &profile_table()));
    assert_eq!(out.status, PlanStatus::Failed, "{}", out.to_text());
    assert_eq!(out.tasks[0].state, TaskState::Done);
    assert_eq!(out.tasks[1].state, TaskState::Failed);
    assert!(out.tasks[1]
        .reason
        .as_deref()
        .unwrap()
        .contains("presupuesto agotado"));
    assert!(out.used_tokens >= 10);
    assert_eq!(
        runner
            .log()
            .iter()
            .filter(|l| l.starts_with("start:"))
            .count(),
        1,
        "the second task never started"
    );
}

#[test]
fn cancel_stops_the_running_task_and_marks_the_plan_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"[[task]]
id = "a"
profile = "Tester"
goal = "a"
"#,
        &|_| true,
    );
    let mut runner = Scripted::new(profile_table(), |_, _| ok("hecho"));
    runner.delay_ms = 5_000;
    let runner = Arc::new(runner);
    let rec = rec_for(&plan, &repo, &profile_table());
    let dir_plans = record::plans_dir(runner.registry());
    let id = rec.id.clone();
    let handle = std::thread::spawn(move || run_plan(runner.as_ref(), &plan, rec));
    // wait until the task really started (its run id is in the record)
    wait_until("the task to start", || {
        record::load(&dir_plans, &id).ok().is_some_and(|r| {
            r.tasks[0]
                .attempts
                .first()
                .is_some_and(|a| a.run_id.is_some())
        })
    });
    record::request_cancel(&dir_plans, &id).unwrap();
    let out = handle.join().unwrap();
    assert_eq!(out.status, PlanStatus::Cancelled, "{}", out.to_text());
    assert_eq!(out.tasks[0].state, TaskState::Cancelled);
    assert_eq!(
        out.tasks[0].attempts[0].status,
        Some(AttemptStatus::Cancelled)
    );
}

#[test]
fn a_profile_with_its_own_worktree_runs_in_the_plan_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"[[task]]
id = "a"
profile = "Backend"
goal = "a"
"#,
        &|_| true,
    );
    let mut runner = Scripted::new(profile_table(), |_, _| ok("x"));
    runner.profile_worktree = true;
    let out = run_plan(&runner, &plan, rec_for(&plan, &repo, &profile_table()));
    assert_eq!(out.status, PlanStatus::Done, "{}", out.to_text());
    assert!(
        !runner.log().is_empty(),
        "the task ran (the child reuses the plan worktree)"
    );
}

#[test]
fn the_record_has_the_documented_fields() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let plan = plan_of(
        r#"budget_tokens = 1000
[[task]]
id = "a"
profile = "Tester"
goal = "a"
accept = ["los tests pasan"]
"#,
        &|_| true,
    );
    let runner = Scripted::new(profile_table(), |_, _| ok("informe"));
    let out = run_plan(&runner, &plan, rec_for(&plan, &repo, &profile_table()));
    let path = runner.plans_dir().join(format!("{}.json", out.id));
    let text = std::fs::read_to_string(&path).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["version"], 1);
    for k in [
        "id",
        "name",
        "goal",
        "project",
        "worktree",
        "branch",
        "status",
        "created_at",
        "started_at",
        "ended_at",
        "budget_tokens",
        "used_tokens",
        "cost_usd",
        "tasks",
        "final_checks",
        "diff_stat",
    ] {
        assert!(v.get(k).is_some(), "missing {k} in {v}");
    }
    assert_eq!(v["status"], "done");
    assert_eq!(v["tasks"][0]["id"], "a");
    assert_eq!(v["tasks"][0]["profile"], "Tester");
    assert_eq!(v["tasks"][0]["state"], "done");
    assert_eq!(v["tasks"][0]["attempts"][0]["status"], "ok");
    assert!(v["tasks"][0]["attempts"][0]["run_id"].is_string());
    assert_eq!(v["diff_stat"]["files"], 1, "the plan log is the only file");
}

// ---------------------------------------------------------------------------
// CLI end to end with the scripted fake agent
// ---------------------------------------------------------------------------

fn bin(data: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_selachi-agent"));
    c.env("SELACHI_DATA_DIR", data)
        .env("SELACHI_TEST", "1")
        .env_remove("SELACHI_PARENT_PERMISSION")
        .env_remove("SELACHI_DELEGATION_DEPTH")
        .env_remove("SELACHI_PARENT_THREAD")
        .env_remove("SELACHI_PARENT_TAB")
        .env_remove("SELACHI_CHANNEL")
        .env_remove("SELACHI_AGENT_FAKE")
        .stdin(Stdio::null());
    c
}

fn run(mut c: Command) -> (i32, String, String) {
    let o = c.output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

#[test]
fn draft_then_start_then_status_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("agents")).unwrap();
    std::fs::write(
        data.join("agents").join("dev.toml"),
        "name = \"Dev\"\ndescription = \"escribe\"\nagent = \"codex\"\npermission = \"accept-edits\"\nworktree = false\n",
    )
    .unwrap();
    let plans = repo.join(".selachi").join("plans");
    std::fs::create_dir_all(&plans).unwrap();
    let plan_file = plans.join("login.toml");
    std::fs::write(
        &plan_file,
        "name = \"Login\"\ngoal = \"agregar login\"\n[[task]]\nid = \"dev\"\nprofile = \"Dev\"\ngoal = \"escribe out.txt\"\nscope = [\"out.txt\"]\n",
    )
    .unwrap();
    let fake = data.join("fake.json");
    std::fs::write(
        &fake,
        r#"{"reply":"listo","write":{"out.txt":"hola\n"},"usage":[10,5]}"#,
    )
    .unwrap();

    // 1. run without --start: validates and leaves a draft
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.args(["plan", "run", "--json"])
            .arg(&plan_file)
            .arg("--cwd")
            .arg(&repo);
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(v["status"], "draft");
    assert_eq!(v["tasks"][0]["state"], "pending");

    // 2. start it with the scripted agent (the caller may edit)
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.env("SELACHI_PARENT_PERMISSION", "accept-edits")
            .env("SELACHI_AGENT_FAKE", &fake);
        c.args(["plan", "start", &id, "--json"]);
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["status"], "done", "{out}{err}");
    assert_eq!(v["tasks"][0]["state"], "done");
    assert_eq!(v["tasks"][0]["attempts"][0]["status"], "ok");
    let worktree = PathBuf::from(v["worktree"].as_str().unwrap());
    assert!(worktree.is_dir());
    assert_eq!(
        std::fs::read_to_string(worktree.join("out.txt")).unwrap(),
        "hola\n"
    );
    // the project itself is untouched until apply
    assert!(!repo.join("out.txt").exists());

    // 3. the record is the documented JSON
    let rec_path = data
        .join("agent-runs")
        .join("plans")
        .join(format!("{id}.json"));
    let rec: PlanRecord =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    assert_eq!(rec.status, PlanStatus::Done);
    assert_eq!(rec.tasks[0].profile, "Dev");
    assert!(rec.tasks[0].attempts[0].run_id.is_some());

    // 4. apply is dry-run by default in the JSON plan and then applies with --yes
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.args(["plan", "apply", &id, "--dry-run", "--json"]);
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["path"] == "out.txt"));
    assert!(!repo.join("out.txt").exists());

    let (code, out, err) = run({
        let mut c = bin(&data);
        c.args(["plan", "apply", &id, "--yes", "--json"]);
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        std::fs::read_to_string(repo.join("out.txt")).unwrap(),
        "hola\n"
    );

    // 5. status and list read the same record
    let (code, out, _) = run({
        let mut c = bin(&data);
        c.args(["plan", "status", &id, "--json"]);
        c
    });
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["status"],
        "done"
    );
    let (code, out, _) = run({
        let mut c = bin(&data);
        c.args(["plan", "list", "--json"]);
        c
    });
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["plans"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn validate_prints_the_order_and_rejects_a_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("agents")).unwrap();
    std::fs::write(
        data.join("agents").join("dev.toml"),
        "name = \"Dev\"\nagent = \"codex\"\n",
    )
    .unwrap();
    let file = dir.path().join("p.toml");
    std::fs::write(
        &file,
        "name = \"P\"\ngoal = \"g\"\n[[task]]\nid = \"b\"\nprofile = \"Dev\"\ngoal = \"b\"\ndepends = [\"a\"]\n[[task]]\nid = \"a\"\nprofile = \"Dev\"\ngoal = \"a\"\n",
    )
    .unwrap();
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.args(["plan", "validate", "--json"])
            .arg(&file)
            .arg("--cwd")
            .arg(dir.path());
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["order"], serde_json::json!(["a", "b"]));

    std::fs::write(
        &file,
        "name = \"P\"\ngoal = \"g\"\n[[task]]\nid = \"a\"\nprofile = \"Dev\"\ngoal = \"a\"\ndepends = [\"b\"]\n[[task]]\nid = \"b\"\nprofile = \"Dev\"\ngoal = \"b\"\ndepends = [\"a\"]\n",
    )
    .unwrap();
    let (code, _, err) = run({
        let mut c = bin(&data);
        c.args(["plan", "validate"])
            .arg(&file)
            .arg("--cwd")
            .arg(dir.path());
        c
    });
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("a -> b -> a"), "{err}");
}
