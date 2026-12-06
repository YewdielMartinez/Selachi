#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Continuing a delegated run with another agent without losing its context (EX1-B):
//! the deterministic handoff, `selachi-agent continue`, the `continued_from` link and the refusal
//! to take over a run that is still in flight. The runs use the scripted fake agent, so no model,
//! CLI or network is involved.

mod common;

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use agent_harness::{
    ContinueRequest, DelegationConfig, Permission, Registry, RunRequest, RunStatus,
};
use common::*;
use serde_json::Value;

fn bin(data_dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_selachi-agent"));
    c.env("SELACHI_DATA_DIR", data_dir)
        .env("SELACHI_TEST", "1")
        .env("SELACHI_PARENT_PERMISSION", "accept-edits")
        .env_remove("SELACHI_DELEGATION_DEPTH")
        .env_remove("SELACHI_PARENT_THREAD")
        .env_remove("SELACHI_PARENT_TAB")
        .stdin(std::process::Stdio::null());
    c
}

fn run(mut c: Command) -> (i32, String, String) {
    let o: Output = c.output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn script(path: &Path, json: Value) {
    std::fs::write(path, json.to_string()).unwrap();
}

#[test]
fn continue_builds_the_handoff_and_links_the_new_run() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let repo = init_repo(dir.path(), "proj");
    let first = dir.path().join("first.json");
    script(
        &first,
        serde_json::json!({
            "reply": "Primera parte hecha; falta terminar el test de b.rs",
            "write": {"src/b.rs": "pub fn b() {}\n"},
            "usage": [10, 5]
        }),
    );

    let (code, out, err) = run({
        let mut c = bin(&data);
        c.env("SELACHI_AGENT_FAKE", &first).args([
            "run",
            "claude",
            "--cwd",
            repo.to_str().unwrap(),
            "--permission",
            "accept-edits",
            "--model",
            "haiku",
            "--json",
            "Arregla el parser y añade tests",
        ]);
        c
    });
    assert_eq!(code, 0, "stdout: {out}\nstderr: {err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let first_id = v["run_id"].as_str().unwrap().to_string();
    assert_eq!(v["status"], "done");

    let second = dir.path().join("second.json");
    script(
        &second,
        serde_json::json!({"reply": "Continuado y terminado", "usage": [8, 4]}),
    );
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.env("SELACHI_AGENT_FAKE", &second).args([
            "continue",
            &first_id,
            "--agent",
            "opencode",
            "--model",
            "deepseek-chat",
            "--prompt",
            "termina los tests y ejecútalos",
            "--json",
        ]);
        c
    });
    assert_eq!(code, 0, "stdout: {out}\nstderr: {err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let second_id = v["run_id"].as_str().unwrap().to_string();
    assert_ne!(second_id, first_id);

    let reg = Registry::new(&data);
    let rec = reg.load(&second_id).unwrap();
    assert_eq!(rec.continued_from.as_deref(), Some(first_id.as_str()));
    assert_eq!(rec.agent, "opencode");
    assert_eq!(rec.model.as_deref(), Some("deepseek-chat"));
    assert_eq!(rec.permission, "accept-edits");
    let prompt = rec.final_prompt.as_deref().unwrap();
    for needle in [
        "Traspaso de ejecución",
        "Tarea original:",
        "Arregla el parser y añade tests",
        "claude · haiku",
        "Estado: terminado",
        "Primera parte hecha; falta terminar el test de b.rs",
        "src/b.rs",
        "En qué se quedó:",
        "Continúa desde aquí; no repitas lo ya hecho.",
        "Instrucción adicional del usuario:",
        "termina los tests y ejecútalos",
    ] {
        assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
    }
    // the original record is untouched
    assert_eq!(reg.load(&first_id).unwrap().continued_from, None);
}

#[test]
fn an_old_record_without_continued_from_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let repo = init_repo(dir.path(), "proj");
    let fake = dir.path().join("fake.json");
    script(&fake, serde_json::json!({"reply": "ok"}));
    let (code, out, _) = run({
        let mut c = bin(&data);
        c.env("SELACHI_AGENT_FAKE", &fake).args([
            "run",
            "codex",
            "--cwd",
            repo.to_str().unwrap(),
            "--json",
            "una tarea",
        ]);
        c
    });
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let id = v["run_id"].as_str().unwrap().to_string();

    // Rewrite the record as a pre-EX1-B one: no `continued_from` key at all.
    let reg = Registry::new(&data);
    let rec = reg.load(&id).unwrap();
    let mut json = serde_json::to_value(&rec).unwrap();
    json.as_object_mut().unwrap().remove("continued_from");
    let path = reg.dir().join(format!("{id}.json"));
    std::fs::write(&path, serde_json::to_vec_pretty(&json).unwrap()).unwrap();

    let loaded = reg.load(&id).unwrap();
    assert_eq!(loaded.continued_from, None);
    assert_eq!(loaded.run_id, id);
}

#[test]
fn continuing_a_run_in_flight_needs_cancel_previous() {
    let s = setup(|_, _, _| vec![working()]);
    let repo = init_repo(s.dir.path(), "proj");
    let cfg = DelegationConfig {
        timeout_secs: 30,
        ..DelegationConfig::default()
    };
    let h = s.harness(caller(Permission::AcceptEdits), cfg);
    let reg = h.registry().clone();

    let mut req = RunRequest::new("codex", "una tarea larga", &repo);
    req.permission = Permission::AcceptEdits;
    req.permission_explicit = true;
    req.timeout = Some(Duration::from_secs(30));

    std::thread::scope(|scope| {
        let handle = scope.spawn(|| h.run(req));
        wait_until("the run record to say running", || {
            reg.list().iter().any(|r| r.status == RunStatus::Running)
        });
        let id = reg
            .list()
            .into_iter()
            .find(|r| r.status == RunStatus::Running)
            .unwrap()
            .run_id;

        let err = h.continue_run(ContinueRequest::new(&id)).unwrap_err();
        assert!(
            err.contains("still in progress") && err.contains("--cancel-previous"),
            "{err}"
        );

        h.cancel(&id).unwrap();
        let result = handle.join().unwrap();
        assert_eq!(result.status, RunStatus::Cancelled);
    });
}
