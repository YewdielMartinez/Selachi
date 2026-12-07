#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Several Claude accounts: every config folder is ingested, rows carry their account, and the
//! store's account filter limits the numbers (and only Claude's) to one of them.
use agents_svc::{Agent, IngestConfig, Ingestor, Range, SourceKind};
use std::fs;
use std::path::Path;

fn line(msg: &str, out: u64) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"2026-03-02T10:00:00.000Z","sessionId":"s-{msg}","cwd":"C:/p","gitBranch":"main","requestId":"r-{msg}","uuid":"u-{msg}","message":{{"id":"{msg}","model":"claude-opus-5-5","usage":{{"input_tokens":10,"output_tokens":{out},"cache_creation_input_tokens":0,"cache_read_input_tokens":0}},"content":[]}}}}"#
    )
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("{text}\n")).unwrap();
}

fn ingestor(dir: &Path) -> Ingestor {
    Ingestor::open(
        &dir.join("t.db"),
        IngestConfig {
            claude_projects: Some(dir.join("default").join("projects")),
            claude_accounts: vec![("work".into(), dir.join("work").join("projects"))],
            ..Default::default()
        },
    )
    .unwrap()
}

fn claude_output(ing: &Ingestor) -> u64 {
    ing.store()
        .usage_summary(&Range::All)
        .unwrap()
        .iter()
        .filter(|u| u.agent == Agent::Claude)
        .map(|u| u.output)
        .sum()
}

#[test]
fn every_accounts_folder_is_ingested_and_tagged() {
    let tmp = tempfile::tempdir().unwrap();
    write(&tmp.path().join("default/projects/p/a.jsonl"), &line("m1", 100));
    write(&tmp.path().join("work/projects/p/b.jsonl"), &line("m2", 40));
    let mut ing = ingestor(tmp.path());
    let rep = ing.scan().unwrap();
    assert_eq!(rep.claude_files, 2, "{rep:?}");
    assert_eq!(rep.events_inserted, 2, "{rep:?}");

    assert_eq!(claude_output(&ing), 140, "no filter: every account");
    ing.store_mut().set_account_filter(Some(String::new()));
    assert_eq!(claude_output(&ing), 100, "the default account");
    ing.store_mut().set_account_filter(Some("work".into()));
    assert_eq!(claude_output(&ing), 40, "the extra account");
    ing.store_mut().set_account_filter(Some("nobody".into()));
    assert_eq!(claude_output(&ing), 0);
}

#[test]
fn watched_and_changed_paths_cover_every_account() {
    let tmp = tempfile::tempdir().unwrap();
    let ing = ingestor(tmp.path());
    let work = tmp.path().join("work/projects/p/b.jsonl");
    let cfg = IngestConfig {
        claude_projects: Some(tmp.path().join("default/projects")),
        claude_accounts: vec![("work".into(), tmp.path().join("work/projects"))],
        ..Default::default()
    };
    assert_eq!(cfg.classify(&work), Some(SourceKind::Claude));
    assert_eq!(cfg.watch_dirs().len(), 2);
    drop(ing);

    // A changed path of the extra account is ingested with its tag.
    write(&work, &line("m3", 7));
    let mut ing = ingestor(tmp.path());
    let rep = ing.scan_paths(&[work]).unwrap();
    assert_eq!(rep.events_inserted, 1, "{rep:?}");
    ing.store_mut().set_account_filter(Some("work".into()));
    assert_eq!(claude_output(&ing), 7);
    ing.store_mut().set_account_filter(Some(String::new()));
    assert_eq!(claude_output(&ing), 0);
}

#[test]
fn the_filter_leaves_other_agents_alone_and_limits_follow_the_account() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ing = ingestor(tmp.path());
    let snap = |used: f64| agents_svc::RateLimitSnapshot {
        agent: Agent::Claude,
        ts_ms: 1_000 + used as i64,
        window: "five_hour".into(),
        used_percent: used,
        resets_at_ms: None,
        source: "claude-oauth".into(),
    };
    ing.store().insert_rate_limit_for(&snap(10.0), None).unwrap();
    ing.store().insert_rate_limit_for(&snap(70.0), Some("work")).unwrap();

    ing.store_mut().set_account_filter(Some("work".into()));
    let l = ing.store().latest_rate_limits().unwrap();
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].used_percent, 70.0);
    ing.store_mut().set_account_filter(Some(String::new()));
    let l = ing.store().latest_rate_limits().unwrap();
    assert_eq!(l[0].used_percent, 10.0);
}
