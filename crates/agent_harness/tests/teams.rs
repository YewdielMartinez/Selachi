#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `selachi-agent team ...` end to end with the real binary and the scripted fake agent (no model).

mod common;

use std::path::Path;
use std::process::{Command, Stdio};

use common::*;
use serde_json::Value;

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
fn init_writes_the_starters_once_and_list_shows_them() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.args(["team", "init"]);
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    for f in [
        "tester",
        "backend",
        "frontend",
        "ciberseguridad",
        "buenas-practicas",
    ] {
        assert!(
            data.join("teams")
                .join("roles")
                .join(format!("{f}.toml"))
                .exists(),
            "{f}"
        );
    }
    assert_eq!(
        std::fs::read_dir(data.join("teams"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().is_file())
            .count(),
        3
    );
    // a second init refuses to overwrite what the user may have edited
    let (code, _, err) = run({
        let mut c = bin(&data);
        c.args(["team", "init"]);
        c
    });
    assert_eq!(code, 1);
    assert!(err.contains("refusing to overwrite"), "{err}");
    let (code, out, _) = run({
        let mut c = bin(&data);
        c.args(["team", "list", "--json", "--cwd"]).arg(dir.path());
        c
    });
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["teams"].as_array().unwrap().len(), 3);
    assert_eq!(v["roles"].as_array().unwrap().len(), 5);
    assert!(v["errors"].as_array().unwrap().is_empty(), "{v}");
    // show and a usage error
    let (code, out, _) = run({
        let mut c = bin(&data);
        c.args(["team", "show", "Cambio con revisión", "--cwd"])
            .arg(dir.path());
        c
    });
    assert_eq!(code, 0);
    assert!(
        out.contains("mode: review") && out.contains("executor: backend"),
        "{out}"
    );
    let (code, _, err) = run({
        let mut c = bin(&data);
        c.args(["team", "run", "x"]);
        c
    });
    assert_eq!(code, 2, "{err}");
}

#[test]
fn dry_run_prints_every_roles_prompt_and_limits_and_runs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let data = dir.path().join("data");
    let (code, _, _) = run({
        let mut c = bin(&data);
        c.args(["team", "init"]);
        c
    });
    assert_eq!(code, 0);
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.env("SELACHI_PARENT_PERMISSION", "accept-edits");
        c.args([
            "team",
            "dry-run",
            "Cambio con revisión",
            "arregla el login",
            "--json",
            "--cwd",
        ])
        .arg(&repo);
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["dry_run"], true);
    let roles = v["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 4);
    assert_eq!(roles[0]["role"], "backend");
    assert_eq!(roles[0]["phase"], "executor");
    let fp = roles[0]["prepared"]["final_prompt"].as_str().unwrap();
    assert!(
        fp.contains("arregla el login") && fp.contains("Eres «Backend»"),
        "{fp}"
    );
    assert_eq!(roles[0]["prepared"]["limits"]["worktree"], true);
    assert_eq!(roles[0]["prepared"]["limits"]["permission"], "accept-edits");
    assert_eq!(roles[1]["prepared"]["limits"]["permission"], "read-only");
    // nothing ran: no run or team record exists
    assert!(
        !data.join("agent-runs").exists()
            || std::fs::read_dir(data.join("agent-runs"))
                .unwrap()
                .next()
                .is_none()
    );
}

#[test]
fn run_sends_the_task_to_every_role_and_prints_the_reports() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("teams").join("roles")).unwrap();
    for n in ["uno", "dos"] {
        std::fs::write(
            data.join("teams").join("roles").join(format!("{n}.toml")),
            format!("name = \"{n}\"\nfocus = \"mira {n}\"\nagent = \"codex\"\n"),
        )
        .unwrap();
    }
    std::fs::write(
        data.join("teams").join("par.toml"),
        "name = \"par\"\nroles = [\"uno\", \"dos\"]\n",
    )
    .unwrap();
    let script = data.join("fake.json");
    std::fs::write(&script, r#"{"reply": "informe listo"}"#).unwrap();
    let (code, out, err) = run({
        let mut c = bin(&data);
        c.env("SELACHI_AGENT_FAKE", &script);
        c.args(["team", "run", "par", "revisa todo", "--cwd"])
            .arg(&repo);
        c
    });
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("== uno [role] · done") && out.contains("== dos [role] · done"),
        "{out}"
    );
    assert_eq!(out.matches("informe listo").count(), 2, "{out}");
    // the id is a registry entry `team status` can read back
    let (code, out2, _) = run({
        let mut c = bin(&data);
        c.args(["team", "status", "--json"]).arg(
            std::fs::read_dir(data.join("agent-runs"))
                .unwrap()
                .filter_map(|e| e.ok())
                .find_map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    n.strip_prefix("team-")
                        .and_then(|r| r.strip_suffix(".json"))
                        .map(str::to_string)
                })
                .unwrap(),
        );
        c
    });
    assert_eq!(code, 0, "{out2}");
    let v: Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(v["status"], "done");
}
