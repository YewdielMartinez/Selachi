#![allow(clippy::unwrap_used, clippy::expect_used)]
//! OpenCode ingestion pinned to the CURRENT database schema (opencode 1.19.x), with synthetic
//! rows only: no prompt, answer or path from a real session is used.
//!
//! The DDL below is the `sqlite_master` text of `project`, `workspace`, `session` and `message`
//! as they exist in opencode 1.19.6. `session` carries per-session aggregates (`cost`,
//! `tokens_*`) that opencode's own `stats` command reads; the test checks that the message-level
//! sums Selachi ingests match those aggregates, which is what `opencode stats` reports:
//! input, cache read, cache write and cost match exactly; `stats` "Output" excludes reasoning
//! tokens, Selachi folds them into output (see `agents_svc::opencode`).

use agents_svc::{Agent, IngestConfig, Ingestor, PricingTable, Range};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const OC_SCHEMA_1_19: &str = r#"
CREATE TABLE `project` ( `id` text PRIMARY KEY, `worktree` text NOT NULL, `vcs` text, `name` text, `icon_url` text, `icon_color` text, `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `time_initialized` integer, `sandboxes` text NOT NULL , `commands` text, `icon_url_override` text);
CREATE TABLE "workspace" ( `id` text PRIMARY KEY, `type` text NOT NULL, `name` text DEFAULT '' NOT NULL, `branch` text, `directory` text, `extra` text, `project_id` text NOT NULL, `time_used` integer NOT NULL DEFAULT 0, CONSTRAINT `fk_workspace_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE );
CREATE TABLE `session` ( `id` text PRIMARY KEY, `project_id` text NOT NULL, `parent_id` text, `slug` text NOT NULL, `directory` text NOT NULL, `title` text NOT NULL, `version` text NOT NULL, `share_url` text, `summary_additions` integer, `summary_deletions` integer, `summary_files` integer, `summary_diffs` text, `revert` text, `permission` text, `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `time_compacting` integer, `time_archived` integer, `workspace_id` text, `path` text, `agent` text, `model` text, `cost` real DEFAULT 0 NOT NULL, `tokens_input` integer DEFAULT 0 NOT NULL, `tokens_output` integer DEFAULT 0 NOT NULL, `tokens_reasoning` integer DEFAULT 0 NOT NULL, `tokens_cache_read` integer DEFAULT 0 NOT NULL, `tokens_cache_write` integer DEFAULT 0 NOT NULL, `metadata` text, CONSTRAINT `fk_session_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE );
CREATE TABLE `message` ( `id` text PRIMARY KEY, `session_id` text NOT NULL, `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `data` text NOT NULL, CONSTRAINT `fk_message_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE );
CREATE INDEX `message_session_time_created_id_idx` ON `message` (`session_id`,`time_created`,`id`);
"#;

/// Tokens of one synthetic assistant message: input, output, reasoning, cache read, cache write.
#[derive(Clone, Copy)]
struct Tok {
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
}

fn fixture(root: &Path) -> (PathBuf, Connection) {
    let dir = root.join("opencode");
    fs::create_dir_all(&dir).unwrap();
    let conn = Connection::open(dir.join("opencode.db")).unwrap();
    let _: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .unwrap();
    conn.execute_batch(OC_SCHEMA_1_19).unwrap();
    conn.execute(
        "INSERT INTO project(id, worktree, time_created, time_updated, sandboxes) VALUES ('prj_1','C:\\synthetic\\proj',0,0,'[]')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workspace(id, type, branch, directory, project_id) VALUES ('wrk_1','worktree','synthetic-branch','C:\\synthetic\\proj','prj_1')",
        [],
    )
    .unwrap();
    for (id, ws) in [("ses_1", None), ("ses_2", Some("wrk_1"))] {
        conn.execute(
            "INSERT INTO session(id, project_id, slug, directory, title, version, time_created, time_updated, workspace_id) \
             VALUES (?1,'prj_1','s','C:\\synthetic\\proj','t','1.19.6',0,0,?2)",
            params![id, ws],
        )
        .unwrap();
    }
    (dir, conn)
}

fn put_message(
    conn: &Connection,
    id: &str,
    session: &str,
    created: i64,
    updated: i64,
    data: &Value,
) {
    conn.execute(
        "INSERT INTO message(id, session_id, time_created, time_updated, data) VALUES (?1,?2,?3,?4,?5) \
         ON CONFLICT(id) DO UPDATE SET time_updated=?4, data=?5",
        params![id, session, created, updated, data.to_string()],
    )
    .unwrap();
}

fn assistant(model: &str, cost: f64, t: Tok) -> Value {
    json!({
        "parentID": "msg_user", "role": "assistant", "mode": "build", "agent": "build",
        "path": {"cwd": "C:\\synthetic\\proj", "root": "C:\\synthetic\\proj"},
        "cost": cost,
        "tokens": {
            "total": t.input + t.output + t.reasoning + t.cache_read + t.cache_write,
            "input": t.input, "output": t.output, "reasoning": t.reasoning,
            "cache": {"write": t.cache_write, "read": t.cache_read}
        },
        "modelID": model, "providerID": "opencode-go",
        "time": {"created": 1_796_400_000_000i64, "completed": 1_796_400_010_000i64},
        "finish": "stop"
    })
}

const T0: i64 = 1_796_400_000_000;

#[test]
fn current_schema_totals_match_what_opencode_stats_reports() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, conn) = fixture(tmp.path());

    // A user prompt (never counted) and an assistant turn that failed before any tokens.
    put_message(
        &conn,
        "msg_u1",
        "ses_1",
        T0,
        T0,
        &json!({"role": "user", "time": {"created": T0}, "agent": "build"}),
    );
    put_message(
        &conn,
        "msg_err",
        "ses_2",
        T0,
        T0,
        &json!({"role": "assistant", "time": {"created": T0}, "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}}, "cost": 0}),
    );
    // Priced by the provider: reported cost, reasoning tokens, cache read and write.
    put_message(
        &conn,
        "msg_a1",
        "ses_1",
        T0 + 1,
        T0 + 2,
        &assistant(
            "deepseek-v4-pro",
            0.25,
            Tok {
                input: 1000,
                output: 200,
                reasoning: 50,
                cache_read: 40_000,
                cache_write: 300,
            },
        ),
    );
    put_message(
        &conn,
        "msg_a2",
        "ses_1",
        T0 + 3,
        T0 + 4,
        &assistant(
            "gpt-5.6-luna",
            0.10,
            Tok {
                input: 500,
                output: 100,
                reasoning: 0,
                cache_read: 10_000,
                cache_write: 0,
            },
        ),
    );
    // A free model: tokens but no reported cost, so no cost may be invented for it.
    put_message(
        &conn,
        "msg_a3",
        "ses_2",
        T0 + 5,
        T0 + 6,
        &assistant(
            "deepseek-v4.1-flash",
            0.0,
            Tok {
                input: 10,
                output: 5,
                reasoning: 0,
                cache_read: 0,
                cache_write: 0,
            },
        ),
    );
    // Per-session aggregates, kept by opencode itself next to the messages (same numbers).
    conn.execute_batch(
        "UPDATE session SET cost=0.35, tokens_input=1500, tokens_output=300, tokens_reasoning=50, \
             tokens_cache_read=50000, tokens_cache_write=300 WHERE id='ses_1';
         UPDATE session SET cost=0, tokens_input=10, tokens_output=5 WHERE id='ses_2';",
    )
    .unwrap();
    drop(conn);

    let mut ing = Ingestor::open(
        &tmp.path().join("selachi.db"),
        IngestConfig {
            opencode_data: Some(dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    ing.store_mut().set_pricing(PricingTable::embedded());
    let rep = ing.scan().unwrap();
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    assert_eq!(rep.opencode_files, 1, "{rep:?}");
    assert_eq!(
        rep.events_inserted, 3,
        "error turn skipped, user turn ignored: {rep:?}"
    );

    let rows = ing.store().usage_summary(&Range::All).unwrap();
    let oc: Vec<_> = rows.iter().filter(|r| r.agent == Agent::OpenCode).collect();
    let sum = |f: fn(&agents_svc::AgentUsage) -> u64| oc.iter().map(|r| f(r)).sum::<u64>();
    // `opencode stats` for the same rows: Input 1.51K, Cache Read 50K, Cache Write 300, Output 305
    // (+50 reasoning, which stats lists apart and Selachi counts as output), Total Cost $0.35.
    assert_eq!(sum(|r| r.input), 1_510, "input");
    assert_eq!(sum(|r| r.cache_read), 50_000, "cache read");
    assert_eq!(sum(|r| r.cache_create), 300, "cache write");
    assert_eq!(sum(|r| r.output), 355, "output incl. reasoning (305 + 50)");
    assert_eq!(sum(|r| r.events), 3);

    let reported = ing.store().reported_costs(&Range::All).unwrap();
    let total: f64 = reported.iter().map(|r| r.cost_usd).sum();
    let n: u64 = reported.iter().map(|r| r.events).sum();
    assert!((total - 0.35).abs() < 1e-9, "reported cost {total}");
    assert_eq!(
        n, 2,
        "only the two provider-priced turns carry a reported cost"
    );
    assert!(reported
        .iter()
        .all(|r| r.agent == Agent::OpenCode && r.source == "opencode"));

    // Cost per agent: the free model has no reported cost and no table price, so the agent total
    // is partial: reported $0.35 only, never a guessed figure for the free turn.
    let priced: f64 = oc.iter().filter_map(|r| r.est_cost_usd).sum();
    assert!((priced - 0.35).abs() < 1e-9, "priced {priced}");
    assert!(oc
        .iter()
        .any(|r| r.model == "deepseek-v4.1-flash" && r.est_cost_usd.is_none()));

    // Same numbers as the per-session aggregates opencode keeps in `session` (tokens_* and cost).
    let check = Connection::open_with_flags(
        dir.join("opencode.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (cost, input, output, reasoning, cr, cw): (f64, i64, i64, i64, i64, i64) = check.query_row(
        "SELECT SUM(cost), SUM(tokens_input), SUM(tokens_output), SUM(tokens_reasoning), SUM(tokens_cache_read), SUM(tokens_cache_write) FROM session",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )
    .unwrap();
    assert!((cost - 0.35).abs() < 1e-9);
    assert_eq!(
        (input as u64, output as u64, reasoning as u64),
        (1_510, 305, 50)
    );
    assert_eq!((cr as u64, cw as u64), (50_000, 300));
}
