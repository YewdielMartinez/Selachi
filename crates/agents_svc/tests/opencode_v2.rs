//! OpenCode 2.x sessions (`session_v2` / `session_message` / `session_part`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use agents_svc::{EntryKind, ToolState, session_activity, sessions_in_projects};
use rusqlite::{Connection, params};

const V2: &str = r#"
    CREATE TABLE session_v2(
        id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT, model TEXT,
        cost REAL DEFAULT 0, tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
        tokens_reasoning INTEGER DEFAULT 0, time_created INTEGER, time_updated INTEGER
    );
    CREATE TABLE session_message(
        id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
        time_created INTEGER, time_updated INTEGER, data TEXT
    );
    CREATE UNIQUE INDEX m_seq ON session_message(session_id, seq);
    CREATE TABLE session_part(
        message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT,
        time_created INTEGER, time_updated INTEGER, data TEXT,
        PRIMARY KEY(message_id, ordinal)
    );
    CREATE INDEX p_session ON session_part(session_id, message_id, ordinal);
"#;

const V1: &str = r#"
    CREATE TABLE session(
        id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT,
        time_created INTEGER, time_updated INTEGER, cost REAL DEFAULT 0,
        tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
        tokens_reasoning INTEGER DEFAULT 0, model TEXT
    );
    CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
    CREATE TABLE part(id TEXT PRIMARY KEY, session_id TEXT, time_updated INTEGER, data TEXT);
"#;

fn db(schema: &str) -> (tempfile::TempDir, PathBuf, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(schema).unwrap();
    (dir, path, conn)
}

fn session(c: &Connection, id: &str, title: Option<&str>, updated: i64) {
    c.execute(
        "INSERT INTO session_v2(id,directory,title,model,time_created,time_updated,
             tokens_input,tokens_output,tokens_reasoning)
         VALUES(?1,'C:/work/proj',?2,'{\"id\":\"m1\",\"providerID\":\"prov\"}',1000,?3,10,20,5)",
        params![id, title, updated],
    )
    .unwrap();
}

fn message(c: &Connection, sid: &str, seq: i64, kind: &str, data: &str) {
    c.execute(
        "INSERT INTO session_message VALUES(?1,?2,?3,?4,?5,?5,?6)",
        params![format!("{sid}-{seq:04}"), sid, kind, seq, 1000 + seq, data],
    )
    .unwrap();
}

fn part(c: &Connection, sid: &str, seq: i64, ordinal: i64, kind: &str, data: &str) {
    c.execute(
        "INSERT INTO session_part VALUES(?1,?2,?3,?4,?5,?5,?6)",
        params![
            format!("{sid}-{seq:04}"),
            sid,
            ordinal,
            kind,
            1000 + seq,
            data
        ],
    )
    .unwrap();
}

fn roots() -> Vec<PathBuf> {
    vec![PathBuf::from("C:/work/proj")]
}

fn shell(command: &str, status: &str, output: &str) -> String {
    serde_json::json!({"type":"tool","name":"shell","state":{"status":status,
        "input":{"command":command},"content":[{"type":"text","text":output}]}})
    .to_string()
}

#[test]
fn a_v2_session_is_read_with_its_model_tokens_and_last_step() {
    let (_d, path, c) = db(V2);
    session(&c, "ses_a", Some("oc-task"), 5000);
    message(&c, "ses_a", 1, "user", r#"{"text":"haz algo"}"#);
    message(&c, "ses_a", 2, "assistant", r#"{"finish":"tool-calls"}"#);
    part(
        &c,
        "ses_a",
        2,
        0,
        "tool",
        &shell("cargo test", "completed", "ok"),
    );
    let s = sessions_in_projects(&path, &roots(), 0);
    assert_eq!(s.len(), 1, "{s:#?}");
    assert_eq!(s[0].title, "oc-task");
    assert_eq!(s[0].model.as_deref(), Some("prov/m1"));
    assert_eq!(s[0].tokens, 35);
    assert_eq!(s[0].finish.as_deref(), Some("tool-calls"));
    assert_eq!(s[0].last_step.as_deref(), Some("shell: cargo test"));
    assert!(!s[0].finished);
}

#[test]
fn finished_means_the_last_message_is_idle() {
    let (_d, path, c) = db(V2);
    session(&c, "ses_a", None, 5000);
    message(&c, "ses_a", 1, "assistant", r#"{"finish":"stop"}"#);
    assert!(!sessions_in_projects(&path, &roots(), 0)[0].finished);
    message(&c, "ses_a", 2, "idle", r#"{"outcome":"succeeded"}"#);
    let s = sessions_in_projects(&path, &roots(), 0);
    assert!(s[0].finished);
    assert_eq!(s[0].title, "ses_a", "a NULL title falls back to the id");
    // a background result arrives: it is working again
    message(&c, "ses_a", 3, "synthetic", r#"{"text":"fin"}"#);
    assert!(!sessions_in_projects(&path, &roots(), 0)[0].finished);
}

#[test]
fn the_last_update_follows_messages_and_parts() {
    let (_d, path, c) = db(V2);
    session(&c, "ses_a", None, 1000);
    message(&c, "ses_a", 7000, "assistant", "{}");
    part(&c, "ses_a", 7000, 0, "text", r#"{"text":"x"}"#);
    c.execute("UPDATE session_part SET time_updated = 9999", [])
        .unwrap();
    let s = sessions_in_projects(&path, &roots(), 5000);
    assert_eq!(s.len(), 1, "a stale session row does not hide new work");
    assert_eq!(s[0].updated_ms, 9999);
}

#[test]
fn old_and_new_tables_are_merged_and_v2_wins() {
    let (_d, path, c) = db(&format!("{V1}{V2}"));
    for (id, title) in [("ses_a", "viejo"), ("ses_b", "solo-viejo")] {
        c.execute(
            "INSERT INTO session(id,directory,title,time_created,time_updated)
             VALUES(?1,'C:/work/proj',?2,1,2000)",
            params![id, title],
        )
        .unwrap();
    }
    session(&c, "ses_a", Some("nuevo"), 5000);
    let s = sessions_in_projects(&path, &roots(), 0);
    let titles: Vec<&str> = s.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["nuevo", "solo-viejo"]);
}

#[test]
fn missing_tables_and_broken_json_give_empty_values() {
    let (_d, path, c) = db(V2);
    session(&c, "ses_a", Some("t"), 5000);
    c.execute("UPDATE session_v2 SET model = '{roto'", [])
        .unwrap();
    message(&c, "ses_a", 1, "user", "{roto");
    message(&c, "ses_a", 2, "assistant", "{roto");
    part(&c, "ses_a", 2, 0, "tool", "{roto");
    let s = sessions_in_projects(&path, &roots(), 0);
    assert_eq!((s.len(), &s[0].last_step, &s[0].finish), (1, &None, &None));
    assert!(session_activity(&path, "ses_a").is_empty());
    c.execute_batch("DROP TABLE session_part; DROP TABLE session_message;")
        .unwrap();
    assert_eq!(sessions_in_projects(&path, &roots(), 0).len(), 1);
    assert!(session_activity(&path, "ses_a").is_empty());
    assert!(session_activity(Path::new("no-existe.db"), "ses_a").is_empty());
}

#[test]
fn the_activity_has_the_prompt_texts_and_tools_but_no_reasoning() {
    let (_d, path, c) = db(V2);
    session(&c, "ses_a", None, 5000);
    message(&c, "ses_a", 1, "user", r#"{"text":"el encargo"}"#);
    message(&c, "ses_a", 2, "assistant", "{}");
    part(&c, "ses_a", 2, 0, "reasoning", r#"{"text":"pienso"}"#);
    part(&c, "ses_a", 2, 1, "text", r#"{"text":"voy"}"#);
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    part(
        &c,
        "ses_a",
        2,
        2,
        "tool",
        &shell("cargo test", "completed", secret),
    );
    let edit = r#"{"name":"edit","state":{"status":"error","input":{"path":"src/a.rs"},
        "error":{"message":"no cambia"}}}"#;
    part(&c, "ses_a", 2, 3, "tool", edit);
    let running = r#"{"name":"shell","state":{"status":"streaming","input":"{\"comm"}}"#;
    part(&c, "ses_a", 2, 4, "tool", running);

    let a = session_activity(&path, "ses_a");
    assert_eq!(a.len(), 5, "{a:#?}");
    assert_eq!(a[0].kind, EntryKind::Prompt("el encargo".into()));
    assert_eq!(a[1].kind, EntryKind::Text("voy".into()));
    match &a[2].kind {
        EntryKind::Tool {
            name,
            detail,
            state,
            output,
            ..
        } => {
            assert_eq!(
                (name.as_str(), detail.as_str(), *state),
                ("shell", "cargo test", ToolState::Ok)
            );
            assert!(!output.contains(secret), "{output}");
        }
        other => panic!("{other:?}"),
    }
    assert!(
        matches!(&a[3].kind, EntryKind::Tool { detail, state: ToolState::Failed, output, .. }
        if detail == "src/a.rs" && output == "no cambia")
    );
    assert!(matches!(
        &a[4].kind,
        EntryKind::Tool {
            state: ToolState::Running,
            ..
        }
    ));
    let ids: std::collections::HashSet<&str> = a.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids.len(), a.len(), "ids are unique");
}

#[test]
fn the_activity_is_capped_but_keeps_the_prompt_and_the_end_of_the_output() {
    let (_d, path, c) = db(V2);
    session(&c, "ses_a", None, 5000);
    message(&c, "ses_a", 1, "user", r#"{"text":"el encargo"}"#);
    for seq in 2..300 {
        message(&c, "ses_a", seq, "assistant", "{}");
        let text = format!(r#"{{"text":"t{seq}"}}"#);
        part(&c, "ses_a", seq, 0, "text", &text);
    }
    let long = format!("{}FIN", "línea\n".repeat(20_000));
    part(&c, "ses_a", 299, 1, "tool", &shell("x", "completed", &long));
    let a = session_activity(&path, "ses_a");
    assert_eq!(a.len(), agents_svc::MAX_ACTIVITY_ENTRIES);
    assert_eq!(a[0].kind, EntryKind::Prompt("el encargo".into()));
    assert_eq!(a[a.len() - 2].kind, EntryKind::Text("t299".into()));
    let EntryKind::Tool { output, .. } = &a[a.len() - 1].kind else {
        panic!("the tool is last");
    };
    assert!(output.ends_with("FIN") && output.chars().count() <= agents_svc::MAX_OUTPUT_CHARS);
}

/// Smoke test against the user's database (read-only), with the time each read takes.
#[test]
#[ignore = "reads the real ~/.local/share/opencode/opencode.db (read-only)"]
fn smoke_real_opencode_v2() {
    let Some(dir) = agents_svc::opencode::default_data_dir() else {
        return;
    };
    let db = dir.join("opencode.db");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let repo = std::path::absolute(repo).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for (label, since) in [("24 h", now - 24 * 60 * 60 * 1000), ("all", 0)] {
        for _ in 0..2 {
            let start = std::time::Instant::now();
            let s = sessions_in_projects(&db, std::slice::from_ref(&repo), since);
            let took = start.elapsed();
            let children = s.iter().filter(|s| s.parent_id.is_some()).count();
            let working = s.iter().filter(|s| !s.finished).count();
            let recent = s
                .iter()
                .filter(|s| !s.finished && now - s.updated_ms <= 30 * 60 * 1000)
                .count();
            println!(
                "{label}: {} sessions ({children} subagents, {working} without idle, \
                 {recent} of those active in the last 30 min) in {took:?}",
                s.len()
            );
        }
    }
    let s = sessions_in_projects(&db, std::slice::from_ref(&repo), 0);
    for title in ["oc-docs-eco-notes", "oc-dronte-sidebar-error"] {
        let found: Vec<_> = s.iter().filter(|s| s.title == title).collect();
        println!("{title}: {} found", found.len());
        if let Some(one) = found.first() {
            let start = std::time::Instant::now();
            let entries = session_activity(&db, &one.id);
            println!(
                "  activity: {} entries in {:?}, finished={}, last step={}",
                entries.len(),
                start.elapsed(),
                one.finished,
                one.last_step.is_some()
            );
        }
    }
}
