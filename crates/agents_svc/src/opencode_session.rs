//! Read-only enrichment of OpenCode sessions for the subagent map.
//!
//! OpenCode writes its sessions to SQLite (`<data>/opencode.db`, see [`crate::opencode`]). The
//! `session` row already carries the title, the working directory, the model, the accumulated
//! tokens and the reported cost, and the `message` / `part` rows say how the last turn ended and
//! what the session did last. This module reads that (never writes, never opens the credentials)
//! so an external `opencode run` node can be named after its `--title`/session title, show its
//! model and tokens/cost, a live "last step" line, and appear under «Terminados» when it is over.
//!
//! Everything here is offline and cheap: one query per session for the summary and one small
//! query for the last turn. Call it from a background thread.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::model::normalize_path;

/// Longest "last step" kept (the map shows it on one line).
pub const MAX_STEP_CHARS: usize = 160;

/// One OpenCode session, as far as the map needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    /// OpenCode session id (`ses_...`).
    pub id: String,
    /// The session that delegated this one (`session.parent_id`), if any.
    pub parent_id: Option<String>,
    /// The title OpenCode stored (the `--title` of `opencode run`, or its own summary).
    pub title: String,
    /// Working directory of the session.
    pub directory: PathBuf,
    /// `provider/model` (e.g. `opencode-go/deepseek-v4.1-flash`), if known.
    pub model: Option<String>,
    /// Billable tokens: input + output + reasoning (cache reads excluded).
    pub tokens: u64,
    /// Cost OpenCode reported, when it is positive.
    pub cost_usd: Option<f64>,
    /// What the session did last (`bash: cargo test -p auth`), if it ran a tool.
    pub last_step: Option<String>,
    /// `finish` of the last assistant message (`stop`, `tool-calls`, ...), if any.
    pub finish: Option<String>,
    /// The last assistant message finished and is not waiting for another tool call.
    pub finished: bool,
    /// Creation time (unix ms).
    pub created_ms: i64,
    /// Last update (unix ms).
    pub updated_ms: i64,
}

impl SessionSummary {
    /// The node name: the stored title, trimmed; the id otherwise.
    pub fn name(&self) -> String {
        let t = self.title.trim();
        if !t.is_empty() {
            t.chars().take(80).collect()
        } else {
            self.id.clone()
        }
    }
}

pub(crate) fn open_read_only(db: &Path) -> Option<Connection> {
    if !db.is_file() {
        return None;
    }
    Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

/// Billable tokens: input + output + reasoning.
pub(crate) fn billable(input: i64, output: i64, reasoning: i64) -> u64 {
    [input, output, reasoning]
        .into_iter()
        .fold(0, |sum, n| sum.saturating_add(u64::try_from(n).unwrap_or(0)))
}

/// Reads the sessions updated at or after `since_ms` whose directory is inside one of `projects`,
/// newest first, from the 2.x tables ([`crate::opencode_v2`]) and the old ones; a session in both
/// is taken from 2.x.
///
/// `projects` is required: the map only shows sessions of a project open in Selachi. A missing or
/// unreadable database (or one without the session tables) gives an empty list, never an error.
pub fn sessions_in_projects(db: &Path, projects: &[PathBuf], since_ms: i64) -> Vec<SessionSummary> {
    if projects.is_empty() {
        return Vec::new();
    }
    let Some(conn) = open_read_only(db) else {
        return Vec::new();
    };
    let roots: Vec<String> = projects
        .iter()
        .map(|p| normalize_path(&p.to_string_lossy()))
        .collect();
    let (mut out, v2_ids) = crate::opencode_v2::summaries(&conn, &roots, since_ms);
    let old = old_sessions(&conn, &roots, since_ms);
    out.extend(old.into_iter().filter(|s| !v2_ids.contains(&s.id)));
    out.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
    out
}

/// The sessions of the 1.x tables.
fn old_sessions(conn: &Connection, roots: &[String], since_ms: i64) -> Vec<SessionSummary> {
    let mut stmt = match conn.prepare(
        "SELECT id, parent_id, directory, title, time_created, time_updated,
                cost, tokens_input, tokens_output, tokens_reasoning, model
         FROM session
         WHERE time_updated >= ?1
         ORDER BY time_updated DESC",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = stmt.query_map([since_ms], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, f64>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, i64>(9)?,
            r.get::<_, Option<String>>(10)?,
        ))
    });
    let Ok(rows) = rows else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for row in rows.flatten() {
        let (
            id,
            parent_id,
            directory,
            title,
            created,
            updated,
            cost,
            input,
            output,
            reasoning,
            model,
        ) = row;
        let dir = PathBuf::from(&directory);
        if !roots.iter().any(|r| path_within(r, &directory)) {
            continue;
        }
        let tokens = billable(input, output, reasoning);
        let (finish, last_step) = last_turn(conn, &id);
        let finished = finish
            .as_deref()
            .is_some_and(|f| !f.is_empty() && f != "tool-calls");
        out.push(SessionSummary {
            title: name_or_id(&title, &id),
            id,
            parent_id,
            directory: dir,
            model: parse_model(model.as_deref()),
            tokens,
            cost_usd: (cost > 0.0 && cost.is_finite()).then_some(cost),
            last_step,
            finish,
            finished,
            created_ms: created,
            updated_ms: updated,
        });
    }
    out
}

fn name_or_id(title: &str, id: &str) -> String {
    let t = title.trim();
    if t.is_empty() {
        id.to_string()
    } else {
        t.to_string()
    }
}

/// `providerID/id` from the session's model JSON, else `id`, else `None`.
pub(crate) fn parse_model(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return Some(raw.to_string());
    };
    let id = v
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let provider = v
        .get("providerID")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match (provider, id) {
        (Some(p), Some(i)) => Some(format!("{p}/{i}")),
        (None, Some(i)) => Some(i.to_string()),
        (Some(p), None) => Some(p.to_string()),
        _ => None,
    }
}

/// The `finish` of the last assistant message and the last tool the session ran.
fn last_turn(conn: &Connection, session_id: &str) -> (Option<String>, Option<String>) {
    let finish = conn
        .prepare(
            "SELECT data FROM message WHERE session_id = ?1
             ORDER BY time_created DESC, id DESC LIMIT 6",
        )
        .ok()
        .and_then(|mut stmt| {
            let rows = stmt
                .query_map([session_id], |r| r.get::<_, String>(0))
                .ok()?;
            for data in rows.flatten() {
                let Ok(v) = serde_json::from_str::<Value>(&data) else {
                    continue;
                };
                if v.get("role").and_then(Value::as_str) != Some("assistant") {
                    continue;
                }
                let finish = v.get("finish").and_then(Value::as_str).map(str::to_string);
                return Some(finish);
            }
            None
        })
        .flatten();

    let last_step = last_tool_step(conn, session_id);
    (finish, last_step)
}

/// The most recent `tool` part of the session, as `tool: command` (or its title), capped.
fn last_tool_step(conn: &Connection, session_id: &str) -> Option<String> {
    let mut stmt = conn
        .prepare(
            "SELECT data FROM part WHERE session_id = ?1
             ORDER BY time_updated DESC, id DESC LIMIT 60",
        )
        .ok()?;
    let rows = stmt
        .query_map([session_id], |r| r.get::<_, String>(0))
        .ok()?;
    for data in rows.flatten() {
        let Ok(v) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let tool = v.get("tool").and_then(Value::as_str).unwrap_or("tool");
        let state = v.get("state");
        let command = state
            .and_then(|s| s.get("input"))
            .and_then(|i| i.get("command"))
            .and_then(Value::as_str)
            .or_else(|| state.and_then(|s| s.get("title")).and_then(Value::as_str));
        let step = match command {
            Some(c) if !c.trim().is_empty() => format!("{tool}: {}", c.trim()),
            _ => tool.to_string(),
        };
        return Some(cap_chars(&step, MAX_STEP_CHARS));
    }
    None
}

pub(crate) fn cap_chars(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// Case-insensitive, component-aware containment (`C:\repo` contains `C:\repo\src\a`).
pub(crate) fn path_within(root: &str, path: &str) -> bool {
    let p = normalize_path(path);
    let r = normalize_path(root);
    let r = r.trim_end_matches('/');
    p == r || p.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn schema(conn: &Connection) {
        conn.execute_batch(
            r#"
            CREATE TABLE session(
                id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT,
                directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER,
                cost REAL DEFAULT 0, tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
                tokens_reasoning INTEGER DEFAULT 0, tokens_cache_read INTEGER DEFAULT 0,
                tokens_cache_write INTEGER DEFAULT 0, model TEXT
            );
            CREATE TABLE message(
                id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER,
                data TEXT
            );
            CREATE TABLE part(
                id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT,
                time_created INTEGER, time_updated INTEGER, data TEXT
            );
            "#,
        )
        .unwrap();
    }

    #[test]
    fn reads_title_model_tokens_cost_finish_and_last_step_of_a_project_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        schema(&conn);
        conn.execute(
            "INSERT INTO session(id,parent_id,directory,title,time_created,time_updated,cost,
                 tokens_input,tokens_output,tokens_reasoning,model)
             VALUES('ses_1',NULL,'C:/work/proj','EX4-Q',1000,5000,0.054,100,20,5,
                 '{\"id\":\"deepseek-v4.1-flash\",\"providerID\":\"opencode-go\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session(id,parent_id,directory,title,time_created,time_updated,cost,
                 tokens_input,tokens_output,tokens_reasoning,model)
             VALUES('ses_old',NULL,'C:/work/proj','old',1,2,0,0,0,0,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session(id,directory,title,time_created,time_updated,cost,
                 tokens_input,tokens_output,tokens_reasoning,model)
             VALUES('ses_other','C:/elsewhere','de otro',1000,5000,0,0,0,0,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message(id,session_id,time_created,time_updated,data)
             VALUES('msg_1','ses_1',4000,4000,'{\"role\":\"user\",\"time\":{\"created\":4000}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message(id,session_id,time_created,time_updated,data)
             VALUES('msg_2','ses_1',4500,4500,'{\"role\":\"assistant\",\"finish\":\"stop\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part(id,message_id,session_id,time_created,time_updated,data)
             VALUES('p1','msg_2','ses_1',4501,4501,
                 '{\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"input\":{\"command\":\"cargo test -p auth\"}}}')",
            [],
        )
        .unwrap();
        drop(conn);

        let sessions = sessions_in_projects(&db, &[PathBuf::from("C:/work/proj")], 100);
        assert_eq!(sessions.len(), 1, "{sessions:#?}");
        let s = &sessions[0];
        assert_eq!(s.id, "ses_1");
        assert_eq!(s.title, "EX4-Q");
        assert_eq!(s.model.as_deref(), Some("opencode-go/deepseek-v4.1-flash"));
        assert_eq!(s.tokens, 125);
        assert_eq!(s.cost_usd, Some(0.054));
        assert_eq!(s.finish.as_deref(), Some("stop"));
        assert!(s.finished);
        assert_eq!(s.last_step.as_deref(), Some("bash: cargo test -p auth"));
        assert_eq!(s.parent_id, None);
        assert_eq!(s.created_ms, 1000);
        assert_eq!(s.updated_ms, 5000);

        // since_ms cuts it; another project hides it; a missing db is empty.
        assert!(sessions_in_projects(&db, &[PathBuf::from("C:/work/proj")], 9_000).is_empty());
        assert!(sessions_in_projects(&db, &[PathBuf::from("C:/other")], 100).is_empty());
        assert!(
            sessions_in_projects(&db.join("missing.db"), &[PathBuf::from("C:/work/proj")], 0)
                .is_empty()
        );
    }

    #[test]
    fn a_session_waiting_on_tools_is_not_finished_and_keeps_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        schema(&conn);
        conn.execute(
            "INSERT INTO session(id,parent_id,directory,title,time_created,time_updated,cost,
                 tokens_input,tokens_output,tokens_reasoning,model)
             VALUES('ses_child','ses_parent','C:/repo','hijo',1,2,0,3,4,0,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message(id,session_id,time_created,time_updated,data)
             VALUES('m','ses_child',2,2,'{\"role\":\"assistant\",\"finish\":\"tool-calls\"}')",
            [],
        )
        .unwrap();
        drop(conn);
        let s = sessions_in_projects(&db, &[PathBuf::from("C:/repo")], 0);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].parent_id.as_deref(), Some("ses_parent"));
        assert_eq!(s[0].finish.as_deref(), Some("tool-calls"));
        assert!(!s[0].finished);
        assert_eq!(s[0].tokens, 7);
        assert_eq!(s[0].model, None);
        assert_eq!(s[0].last_step, None);
    }
}
