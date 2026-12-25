#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Usage of OpenCode 2.x: assistant messages live in `session_message` (the old `message` table is
//! frozen, and its rows were copied with the same ids). Synthetic rows only.

use agents_svc::{IngestConfig, Ingestor, ScanReport};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::Path;

const V2: &str = "
    CREATE TABLE workspace(id TEXT PRIMARY KEY, branch TEXT);
    CREATE TABLE session_v2(id TEXT PRIMARY KEY, workspace_id TEXT, directory TEXT NOT NULL);
    CREATE TABLE session_message(
        id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL,
        time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE INDEX session_message_time_created_idx ON session_message(time_created);
    INSERT INTO workspace VALUES('w', 'feature/x');
    INSERT INTO session_v2 VALUES('s', 'w', 'C:\\proj');
";
const OLD: &str = "
    CREATE TABLE session(id TEXT PRIMARY KEY, workspace_id TEXT, directory TEXT);
    CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
        time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
";
const T0: i64 = 1_797_000_000_000;

fn setup(schema: &[&str]) -> (tempfile::TempDir, Connection, Ingestor) {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("opencode");
    std::fs::create_dir_all(&data).unwrap();
    let conn = Connection::open(data.join("opencode.db")).unwrap();
    for s in schema {
        conn.execute_batch(s).unwrap();
    }
    let ing = ingestor(tmp.path());
    (tmp, conn, ing)
}

fn ingestor(tmp: &Path) -> Ingestor {
    let cfg = IngestConfig {
        opencode_data: Some(tmp.join("opencode")),
        ..Default::default()
    };
    Ingestor::open(&tmp.join("selachi.db"), cfg).unwrap()
}

fn step(created: i64, input: u64) -> Value {
    json!({
        "time": {"created": created, "completed": created + 10},
        "agent": "build",
        "model": {"id": "deepseek-v4.1-flash", "providerID": "opencode-go", "variant": "default"},
        "content": [{"type": "text", "text": "x".repeat(5_000)}],
        "finish": "stop", "cost": 0.25,
        "tokens": {"input": input, "output": 20, "reasoning": 5, "cache": {"read": 60, "write": 7}}
    })
}

fn put(c: &Connection, id: &str, kind: &str, created: i64, updated: i64, data: &str) {
    c.execute(
        "INSERT INTO session_message VALUES(?1, 's', ?2, 0, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET time_updated = ?4, data = ?5",
        params![id, kind, created, updated, data],
    )
    .unwrap();
}

fn scan(ing: &mut Ingestor) -> ScanReport {
    let rep = ing.scan().unwrap();
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    rep
}

/// `(msg_key, input)` of every stored event.
fn events(tmp: &Path) -> Vec<(String, i64)> {
    let c = Connection::open(tmp.join("selachi.db")).unwrap();
    let mut s = c
        .prepare("SELECT msg_key, input FROM usage_events ORDER BY msg_key")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn v2_messages_are_counted_with_model_cost_and_session_context() {
    let (tmp, oc, mut ing) = setup(&[V2]);
    put(
        &oc,
        "a",
        "assistant",
        T0,
        T0 + 10,
        &step(T0, 10).to_string(),
    );
    put(
        &oc,
        "b",
        "compaction",
        T0 + 1,
        T0 + 11,
        &step(T0 + 1, 30).to_string(),
    );
    put(&oc, "c", "user", T0 + 2, T0 + 2, r#"{"text":"hi"}"#);
    let aborted = json!({"time": {"created": T0 + 3}, "finish": "error"}).to_string();
    put(&oc, "d", "assistant", T0 + 3, T0 + 3, &aborted);
    put(&oc, "e", "assistant", T0 + 4, T0 + 4, "{broken");

    let rep = scan(&mut ing);
    assert_eq!((rep.events_inserted, rep.malformed_lines), (2, 1));
    let row = Connection::open(tmp.path().join("selachi.db"))
        .unwrap()
        .query_row(
            "SELECT ts, model, output, cache_create, cache_read, reasoning, reported_cost, provider,
                    cwd || '|' || git_branch
             FROM usage_events WHERE msg_key = 'opencode:a'",
            [],
            |r| {
                Ok((
                    (r.get::<_, i64>(0)?, r.get::<_, String>(1)?),
                    [r.get::<_, i64>(2)?, r.get(3)?, r.get(4)?, r.get(5)?],
                    r.get::<_, f64>(6)?,
                    (r.get::<_, String>(7)?, r.get::<_, String>(8)?),
                ))
            },
        )
        .unwrap();
    assert_eq!(row.0, (T0 + 10, "deepseek-v4.1-flash".to_string()));
    assert_eq!(row.1, [25, 7, 60, 5]);
    assert_eq!(row.2, 0.25);
    assert_eq!(
        row.3,
        ("opencode-go".to_string(), "C:\\proj|feature/x".to_string())
    );
}

#[test]
fn messages_copied_from_the_old_table_are_counted_once() {
    let (tmp, oc, mut ing) = setup(&[OLD, V2]);
    let mut old = step(T0, 10);
    old["role"] = json!("assistant");
    oc.execute(
        "INSERT INTO message VALUES('a', 's', ?1, ?1, ?2)",
        params![T0, old.to_string()],
    )
    .unwrap();
    put(
        &oc,
        "a",
        "assistant",
        T0,
        T0 + 10,
        &step(T0, 10).to_string(),
    );
    assert_eq!(scan(&mut ing).events_inserted, 1);

    // A cursor saved by the version that only knew the old table must not hide what v2 has older
    // than it.
    Connection::open(tmp.path().join("selachi.db"))
        .unwrap()
        .execute(
            "UPDATE ingest_offsets SET ctx = ?1",
            [json!({"t": T0 + 5_000, "id": ""}).to_string()],
        )
        .unwrap();
    put(
        &oc,
        "b",
        "assistant",
        T0 + 1,
        T0 + 11,
        &step(T0 + 1, 30).to_string(),
    );
    let rep = scan(&mut ing);
    assert_eq!((rep.events_inserted, rep.events_updated), (1, 0));
    assert_eq!(
        events(tmp.path()),
        [
            ("opencode:a".to_string(), 10),
            ("opencode:b".to_string(), 30)
        ]
    );
}

#[test]
fn a_workspace_table_without_branch_does_not_stop_the_reading() {
    let (tmp, oc, mut ing) = setup(&[OLD, V2]);
    oc.execute_batch("ALTER TABLE workspace DROP COLUMN branch")
        .unwrap();
    let mut old = step(T0, 10);
    old["role"] = json!("assistant");
    oc.execute(
        "INSERT INTO message VALUES('a', 's', ?1, ?1, ?2)",
        params![T0, old.to_string()],
    )
    .unwrap();
    put(
        &oc,
        "b",
        "assistant",
        T0,
        T0 + 10,
        &step(T0, 30).to_string(),
    );
    assert_eq!(scan(&mut ing).events_inserted, 2);
    assert_eq!(events(tmp.path()).len(), 2);
}

#[test]
fn a_message_that_finishes_later_is_updated_and_old_ones_are_not_read_again() {
    let (tmp, oc, mut ing) = setup(&[V2]);
    put(&oc, "a", "assistant", T0, T0 + 10, &step(T0, 1).to_string());
    let running = json!({"time": {"created": T0 + 20}}).to_string();
    put(&oc, "b", "assistant", T0 + 20, T0 + 20, &running);
    put(
        &oc,
        "c",
        "assistant",
        T0 + 30,
        T0 + 40,
        &step(T0 + 30, 3).to_string(),
    );
    scan(&mut ing);
    // `b` was created before the cursor and finishes after it.
    put(
        &oc,
        "b",
        "assistant",
        T0 + 20,
        T0 + 90,
        &step(T0 + 20, 2).to_string(),
    );
    let rep = scan(&mut ing);
    assert_eq!(rep.events_inserted, 1);
    assert_eq!(rep.lines, 2, "only `b` and the boundary row");
    assert_eq!(events(tmp.path()).len(), 3);
}

#[test]
fn more_rows_than_a_chunk_are_all_read() {
    let (tmp, oc, mut ing) = setup(&[V2]);
    oc.execute_batch("BEGIN").unwrap();
    for i in 0..4_500 {
        // Many rows share a millisecond.
        let t = T0 + i / 100;
        put(
            &oc,
            &format!("m{i:05}"),
            "assistant",
            t,
            t,
            &step(t, 1).to_string(),
        );
    }
    oc.execute_batch("COMMIT").unwrap();
    assert_eq!(scan(&mut ing).events_inserted, 4_500);
    assert_eq!(events(tmp.path()).len(), 4_500);
}
