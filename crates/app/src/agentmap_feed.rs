//! Feeds the subagent map with agent CLIs that were launched **outside** the harness (ola 8A / 8C):
//! an `agy -p ...` that Claude started with Bash instead of the MCP `run_agent`.
//!
//! # Where the data comes from
//!
//! The same sources the process monitor uses: one `proc_svc::snapshot()` plus a [`CpuSampler`], and the
//! shared [`Tracker`](proc_svc::Tracker) to know which processes are the roots of which tab. The
//! monitor (`ui_procs::ProcsModel`) only samples while its own panel is open, so the map does the same
//! while *it* is on screen:
//!
//! * **Map hidden: nothing runs.** No task, no timer, no snapshot, no CPU baseline.
//! * **Map visible: one sample per [`SAMPLE_INTERVAL`]** (the monitor's cadence), taken on the
//!   background executor. The loop is a [`gpui::Task`]; dropping it (the last map view went away) ends it.
//!
//! The detection itself is `proc_svc::find_external_agents_with`, pure over the snapshot. This module
//! only decides *which roots to walk* and *which matches to keep* ([`externals_by_parent`], pure and
//! unit-tested), and turns the results into the map's [`ExternalProc`] rows.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

use agents_svc::{EntryKind, SessionEntry, SessionSummary, ToolState};
use proc_svc::{
    CpuSampler, ExternalAgentProc, OwnerReport, ProcInfo, find_external_agents_cfg,
    find_loose_agents,
};
use ui_agentmap::{
    ActivityEvent, ActivityKind, CommandEntry, CommandStatus, ExternalChild, ExternalMeta,
    ExternalProc, NodeKey,
};
use ui_procs::SharedTracker;

use crate::chat_host::OWNER_BASE;

/// Time between samples while the map is visible (the process monitor's own cadence).
pub const SAMPLE_INTERVAL: Duration = ui_procs::SAMPLE_INTERVAL;

/// The map node a tracker owner hangs its external agents from: a chat thread (its owner id is
/// `OWNER_BASE | thread id`) or a terminal tab (its owner id is the tab's entity id).
pub fn parent_key(owner: u64) -> NodeKey {
    if owner >= OWNER_BASE {
        NodeKey::Thread(chat_core::ThreadId((owner & !OWNER_BASE) as i64))
    } else {
        NodeKey::Tab(owner.to_string())
    }
}

fn started_ms(p: &ExternalAgentProc) -> i64 {
    p.start_time
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

fn to_row(p: &ExternalAgentProc) -> ExternalProc {
    ExternalProc {
        agent: p.agent.clone(),
        pid: p.pid,
        cmdline_redacted: p.cmdline_redacted.clone(),
        cwd: p.cwd.clone(),
        model: p.model.clone(),
        effort: p.effort.clone(),
        started_ms: started_ms(p),
        ended_ms: None,
        exit_code: None,
        cpu_pct: p.cpu_pct,
        rss_bytes: p.rss_bytes,
    }
}

/// Is some ancestor of `pid` (by `ppid`, validated by start time so a reused pid is not followed) in
/// `agents`?
fn has_agent_ancestor(pid: u32, by_pid: &HashMap<u32, &ProcInfo>, agents: &HashSet<u32>) -> bool {
    let mut cur = pid;
    for _ in 0..64 {
        let Some(info) = by_pid.get(&cur) else {
            return false;
        };
        let Some(parent) = by_pid.get(&info.ppid) else {
            return false;
        };
        if parent.pid == cur || parent.start_time > info.start_time {
            return false; // stale ppid: the parent started after the child
        }
        if agents.contains(&parent.pid) {
            return true;
        }
        cur = parent.pid;
    }
    false
}

/// For every owner that has a root process: the external agent CLIs in its process tree.
///
/// * A **chat thread** owner's root is the agent itself (`claude`...): every agent below it is an
///   external subagent.
/// * A **terminal tab** owner's root is the shell. The agent the user runs there is the *session*, not
///   an external subagent, so only agents nested below another agent are kept (the `agy` that a
///   `claude` started), never the top-level one.
/// * The roots of the other owners are skipped (their own tree is theirs), and `selachi-agent` /
///   `selachi` subtrees are never entered (those runs are in the registry).
///
/// Owners without a root are left out; owners with a root but nothing found are listed with an empty
/// list, so a process that disappeared gets marked as finished by the map.
pub fn externals_by_parent(
    reports: &[OwnerReport],
    procs: &[ProcInfo],
    cpu_by_pid: &HashMap<u32, f32>,
    extra_agents: &[String],
) -> Vec<(NodeKey, Vec<ExternalProc>)> {
    let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let all_roots: Vec<(u64, u32)> = reports
        .iter()
        .flat_map(|r| {
            r.processes
                .iter()
                .filter(|p| p.is_root)
                .map(|p| (r.owner, p.info.pid))
        })
        .collect();
    let mut out = Vec::new();
    for report in reports {
        let roots: Vec<u32> = all_roots
            .iter()
            .filter(|(o, _)| *o == report.owner)
            .map(|(_, p)| *p)
            .collect();
        if roots.is_empty() {
            continue;
        }
        let exclude: HashSet<u32> = all_roots
            .iter()
            .filter(|(o, _)| *o != report.owner)
            .map(|(_, p)| *p)
            .collect();
        let mut found: Vec<ExternalAgentProc> = Vec::new();
        for root in roots {
            for p in find_external_agents_cfg(root, procs, cpu_by_pid, extra_agents, &exclude) {
                if !found.iter().any(|f| f.pid == p.pid) {
                    found.push(p);
                }
            }
        }
        if report.owner < OWNER_BASE {
            let agents: HashSet<u32> = found.iter().map(|p| p.pid).collect();
            found.retain(|p| has_agent_ancestor(p.pid, &by_pid, &agents));
        }
        out.push((
            parent_key(report.owner),
            found.iter().map(to_row).collect::<Vec<_>>(),
        ));
    }
    out
}

/// Case-insensitive, component-aware containment (`C:\repo` contains `C:\repo\src\a`).
fn path_within(root: &std::path::Path, path: &std::path::Path) -> bool {
    let r = root.to_string_lossy().replace('\\', "/").to_lowercase();
    let p = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let r = r.trim_end_matches('/');
    p == r || p.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'))
}

/// [`externals_by_parent`] plus agent CLIs that do **not** hang from a session (orphans left by a
/// launcher that died, or ones started from another terminal) whose working directory is inside one
/// of `project_roots` (`(project folder, map node of that project)`). Each one is attached under the
/// deepest project that contains it; nothing already found by the tree walk is duplicated.
pub fn externals_by_parent_with_loose(
    reports: &[OwnerReport],
    procs: &[ProcInfo],
    cpu_by_pid: &HashMap<u32, f32>,
    extra_agents: &[String],
    project_roots: &[(PathBuf, NodeKey)],
) -> Vec<(NodeKey, Vec<ExternalProc>)> {
    let mut rows = externals_by_parent(reports, procs, cpu_by_pid, extra_agents);
    if project_roots.is_empty() {
        return rows;
    }
    let session_roots: Vec<u32> = reports
        .iter()
        .flat_map(|r| r.processes.iter().filter(|p| p.is_root).map(|p| p.info.pid))
        .collect();
    let already: HashSet<u32> = rows
        .iter()
        .flat_map(|(_, l)| l.iter().map(|e| e.pid))
        .collect();
    let roots: Vec<PathBuf> = project_roots.iter().map(|(p, _)| p.clone()).collect();
    let refs: Vec<&str> = extra_agents.iter().map(String::as_str).collect();
    let loose = find_loose_agents(procs, cpu_by_pid, &roots, &refs, &session_roots, &already);
    for l in loose {
        if already.contains(&l.agent.pid) {
            continue;
        }
        let Some((_, key)) = project_roots
            .iter()
            .filter(|(p, _)| path_within(p, &l.project))
            .max_by_key(|(p, _)| p.components().count())
        else {
            continue;
        };
        let ix = match rows.iter().position(|(k, _)| k == key) {
            Some(ix) => ix,
            None => {
                rows.push((key.clone(), Vec::new()));
                rows.len() - 1
            }
        };
        if rows[ix].1.iter().any(|e| e.pid == l.agent.pid) {
            continue;
        }
        rows[ix].1.push(to_row(&l.agent));
    }
    rows
}

/// Most descendants listed per external agent (what `agy` started: its shells, `cargo`, `git`...).
pub const MAX_CHILDREN_PER_AGENT: usize = 48;

/// The processes below each external agent, from the same snapshot as the agents themselves: what
/// the map's Activity tab shows as the agent's commands. Pure.
///
/// Every descendant (child, grandchild...) is listed once, oldest first, except the other external
/// agents and what runs under them (they are map nodes of their own). A parent that started *after*
/// its child is a recycled pid and is not followed. Each agent is listed even with no children, so
/// the map can mark the ones that ended. Command lines are redacted here (the map redacts again).
pub fn children_of_externals(
    rows: &[(NodeKey, Vec<ExternalProc>)],
    procs: &[ProcInfo],
    cpu_by_pid: &HashMap<u32, f32>,
) -> Vec<(NodeKey, Vec<ExternalChild>)> {
    let mut kids_of: HashMap<u32, Vec<&ProcInfo>> = HashMap::new();
    for p in procs {
        kids_of.entry(p.ppid).or_default().push(p);
    }
    let agent_pids: HashSet<u32> = rows
        .iter()
        .flat_map(|(_, l)| l.iter().map(|e| e.pid))
        .collect();
    let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut out = Vec::new();
    for (_, list) in rows {
        for ext in list {
            let mut found: Vec<&ProcInfo> = Vec::new();
            let mut queue = vec![ext.pid];
            let mut seen: HashSet<u32> = HashSet::from([ext.pid]);
            while let Some(parent) = queue.pop() {
                let parent_start = by_pid.get(&parent).and_then(|p| p.start_time);
                for k in kids_of.get(&parent).map(Vec::as_slice).unwrap_or(&[]) {
                    // pid-reuse guard, like `proc_svc`: a real child never starts before its parent
                    let ok =
                        matches!((parent_start, k.start_time), (Some(ps), Some(ks)) if ks >= ps);
                    if !ok || agent_pids.contains(&k.pid) || !seen.insert(k.pid) {
                        continue;
                    }
                    found.push(k);
                    queue.push(k.pid);
                }
            }
            found.sort_by_key(|k| (k.start_time, k.pid));
            let excess = found.len().saturating_sub(MAX_CHILDREN_PER_AGENT);
            found.drain(..excess); // keep the newest
            out.push((
                ext.key(),
                found
                    .into_iter()
                    .map(|k| {
                        let cmd = k.cmdline.as_deref().filter(|c| !c.trim().is_empty());
                        ExternalChild {
                            pid: k.pid,
                            cmdline_redacted: store::redact(cmd.unwrap_or(&k.name)).text,
                            started_ms: k
                                .start_time
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map_or(0, |d| d.as_millis() as i64),
                            ended_ms: None,
                            exit_code: None,
                            cpu_pct: cpu_by_pid.get(&k.pid).copied(),
                            rss_bytes: k.working_set,
                        }
                    })
                    .collect(),
            ));
        }
    }
    out
}

/// One sample of the map's feed.
#[derive(Default)]
pub struct Sample {
    /// The external agents of every parent.
    pub rows: Vec<(NodeKey, Vec<ExternalProc>)>,
    /// The processes under each external agent (`ExternalProc::key()` -> children).
    pub children: Vec<(NodeKey, Vec<ExternalChild>)>,
    /// What the command line says beyond the row: the `--title` (opencode) and the log redirect.
    pub metas: Vec<(NodeKey, ExternalMeta)>,
}

/// `--title` and a `> ruta.log` redirect of every live external agent, keyed by its node.
pub fn external_metas(
    rows: &[(NodeKey, Vec<ExternalProc>)],
    procs: &[ProcInfo],
) -> Vec<(NodeKey, ExternalMeta)> {
    let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut out = Vec::new();
    for (_, list) in rows {
        for ext in list {
            if ext.pid == 0 {
                // A session read from `opencode.db` (no live process): the host feeds its meta.
                continue;
            }
            let Some(info) = by_pid.get(&ext.pid) else {
                continue;
            };
            let Some(cmd) = info.cmdline.as_deref() else {
                continue;
            };
            let parsed = proc_svc::parse_agent_cli_args(cmd);
            let meta = ExternalMeta {
                title: parsed.title.map(|t| store::redact(&t).text),
                last_step: None,
                log_path: proc_svc::parse_log_redirect(cmd),
                parent_title: None,
                session_id: None,
            };
            if !meta.is_empty() {
                out.push((ext.key(), meta));
            }
        }
    }
    out
}

/// One sample, blocking: meant for the background executor. `extra_agents` is
/// `[delegation] extra_agents` of the config. `project_roots` are the open projects
/// (`(folder, map node)`) where orphan / other-terminal agents are looked for.
pub fn sample(
    tracker: &SharedTracker,
    cpu: &Mutex<CpuSampler>,
    extra_agents: &[String],
    project_roots: &[(PathBuf, NodeKey)],
) -> Sample {
    // Heavy syscalls first, with no lock held.
    let procs = proc_svc::snapshot();
    let cores = proc_svc::logical_cores().max(1) as f32;
    let cpu_by_pid: HashMap<u32, f32> = cpu
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .sample(&procs)
        .into_iter()
        .map(|(pid, v)| (pid, v / cores))
        .collect();
    let reports = tracker
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .report_from(&procs, &HashMap::new());
    let rows =
        externals_by_parent_with_loose(&reports, &procs, &cpu_by_pid, extra_agents, project_roots);
    let children = children_of_externals(&rows, &procs, &cpu_by_pid);
    let metas = external_metas(&rows, &procs);
    Sample {
        rows,
        children,
        metas,
    }
}

/// What the map saw of the agents a session launched outside Selachi: the data of the chat row
/// «Lanzó agy fuera de Selachi · 3 procesos» and of the sidebar's map icon.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ExternalSeen {
    /// Distinct agent ids in the order they were first seen.
    pub agents: Vec<String>,
    /// Processes detected, the finished ones included.
    pub count: usize,
}

/// Summary of the external agents the map holds for one parent (`None` when there are none).
pub fn seen_of(procs: &[ExternalProc]) -> Option<ExternalSeen> {
    if procs.is_empty() {
        return None;
    }
    let mut agents: Vec<String> = Vec::new();
    for p in procs {
        if !agents.contains(&p.agent) {
            agents.push(p.agent.clone());
        }
    }
    Some(ExternalSeen {
        agents,
        count: procs.len(),
    })
}

/// The ingested-usage agent an external process belongs to (`None` for agents whose sessions
/// `agents_svc` does not ingest, like Gemini, and for configured extras).
pub fn usage_agent(agent: &str) -> Option<agents_svc::Agent> {
    match agent.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => Some(agents_svc::Agent::Antigravity),
        "codex" => Some(agents_svc::Agent::Codex),
        "claude" | "claude-code" => Some(agents_svc::Agent::Claude),
        "opencode" => Some(agents_svc::Agent::OpenCode),
        _ => None,
    }
}

/// The external processes whose usage is still to be looked up: not looked up yet, or looked up
/// for a different end time (it was running, now it ended). `done` maps a node to the `ended_ms` its
/// lookup was made for. Agents without ingested sessions are never listed.
pub fn usage_todo<'a>(
    done: &HashMap<NodeKey, Option<i64>>,
    procs: &'a [ExternalProc],
) -> Vec<&'a ExternalProc> {
    procs
        .iter()
        .filter(|p| usage_agent(&p.agent).is_some())
        .filter(|p| done.get(&p.key()) != Some(&p.ended_ms))
        .collect()
}

/// Tokens (billable) and the estimated cost of the session an external agent ran in, from the usage
/// `agents_svc` already ingested. Blocking (opens the database): background executor only.
/// `end_ms` is the process end, or now while it runs.
pub fn lookup_usage(
    db: &std::path::Path,
    agent: &str,
    cwd: &str,
    start_ms: i64,
    end_ms: i64,
) -> Option<(u64, Option<f64>)> {
    let agent = usage_agent(agent)?;
    let u = agents_svc::usage_for_external(db, agent, cwd, start_ms, end_ms)?;
    Some((u.billable_tokens(), u.cost))
}

// ---------------------------------------------------------------------------------------------
// OpenCode sessions
// ---------------------------------------------------------------------------------------------

/// Finished sessions older than this are not shown.
pub const SESSION_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// An unfinished session without a process and without changes for this long is not alive.
pub const STALE_SESSION_MS: i64 = 30 * 60 * 1000;
/// Clock slack between a process and what its session wrote.
const SLACK_MS: i64 = 5_000;
/// A session is created at most this long after its `opencode run` started.
const START_WINDOW_MS: i64 = 120_000;

/// Session id -> the process node that shows it.
pub type Bindings = HashMap<String, NodeKey>;

/// What the OpenCode sessions add to the map.
#[derive(Default)]
pub struct SessionRows {
    /// Nodes of the sessions without a process, per project node.
    pub history: HashMap<NodeKey, Vec<ExternalProc>>,
    /// For session and process nodes alike.
    pub metas: Vec<(NodeKey, ExternalMeta)>,
    pub usage: Vec<(NodeKey, (u64, Option<f64>))>,
    /// `(parent, process node)` of processes that were lost while their session goes on: the
    /// session node replaces them.
    pub superseded: Vec<(NodeKey, NodeKey)>,
}

/// Everything a session read depends on: the database file and its write-ahead log.
pub type DbStamp = [Option<(u64, std::time::SystemTime)>; 2];

/// The project folders and database files a session read was made from.
pub type SessionsRead = (Vec<PathBuf>, DbStamp);

pub fn db_stamp(db: &std::path::Path) -> DbStamp {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    [db.to_path_buf(), PathBuf::from(wal)].map(|p| {
        let m = std::fs::metadata(p).ok()?;
        Some((m.len(), m.modified().ok()?))
    })
}

/// OpenCode's database (`opencode.db`, else the one of another channel).
pub fn opencode_db() -> Option<PathBuf> {
    let dir = agents_svc::opencode::default_data_dir()?;
    let main = dir.join("opencode.db");
    if main.is_file() {
        return Some(main);
    }
    agents_svc::opencode::find_dbs(&dir).into_iter().next()
}

/// Is `proc` (running) the process of `session`? `None` if not; else how far apart they started
/// (smaller is better).
fn process_match(proc: &ExternalProc, session: &SessionSummary) -> Option<i64> {
    if proc.cmdline_redacted.contains(&session.id) {
        return Some(-1);
    }
    let apart = (session.created_ms - proc.started_ms).abs();
    if let Some(title) = proc_svc::parse_agent_cli_args(&proc.cmdline_redacted).title {
        let ok = title == session.title && session.updated_ms >= proc.started_ms - SLACK_MS;
        return ok.then_some(apart);
    }
    let after = session.created_ms - proc.started_ms;
    let same_folder = proc
        .cwd
        .as_deref()
        .is_none_or(|c| path_within(c, &session.directory) || path_within(&session.directory, c));
    (session.parent_id.is_none() && (-SLACK_MS..=START_WINDOW_MS).contains(&after) && same_folder)
        .then_some(apart)
}

/// Joins the sessions of the open projects with the OpenCode processes on the map (`procs`, as
/// `(parent, row)`), so each session is exactly one node. Pure; `bound` remembers which process
/// showed which session.
pub fn session_rows(
    sessions: &[SessionSummary],
    projects: &[(PathBuf, NodeKey)],
    procs: &[(NodeKey, ExternalProc)],
    bound: &mut Bindings,
    now_ms: i64,
) -> SessionRows {
    let procs: Vec<&(NodeKey, ExternalProc)> = procs
        .iter()
        .filter(|(_, p)| p.agent == "opencode" && p.pid > 0)
        .collect();
    bound.retain(|_, key| procs.iter().any(|(_, p)| p.key() == *key));
    let shown: Vec<(&SessionSummary, &NodeKey)> = sessions
        .iter()
        .filter(|s| s.updated_ms >= now_ms - SESSION_WINDOW_MS)
        .filter_map(|s| {
            projects
                .iter()
                .filter(|(p, _)| path_within(p, &s.directory))
                .max_by_key(|(p, _)| p.components().count())
                .map(|(_, key)| (s, key))
        })
        .collect();

    let mut running: Vec<&ExternalProc> = procs
        .iter()
        .map(|(_, p)| p)
        .filter(|p| p.ended_ms.is_none() && p.exit_code.is_none())
        .collect();
    running.sort_by_key(|p| p.started_ms);
    for p in running {
        if bound.values().any(|k| *k == p.key()) {
            continue;
        }
        let best = shown
            .iter()
            .filter(|(s, _)| !bound.contains_key(&s.id))
            .filter_map(|(s, _)| Some((process_match(p, s)?, &s.id)))
            .min();
        if let Some((_, id)) = best {
            bound.insert(id.clone(), p.key());
        }
    }

    let titles: HashMap<&str, String> =
        sessions.iter().map(|s| (s.id.as_str(), s.name())).collect();
    let mut out = SessionRows::default();
    for (s, project) in shown {
        let recent = now_ms - s.updated_ms <= STALE_SESSION_MS;
        let mut key = None;
        if let Some(k) = bound.get(&s.id)
            && let Some((parent, p)) = procs
                .iter()
                .find(|(_, p)| p.key() == *k)
                .map(|x| (&x.0, &x.1))
        {
            let lost = p
                .ended_ms
                .is_some_and(|end| !s.finished && recent && s.updated_ms > end + SLACK_MS);
            if lost {
                out.superseded.push((parent.clone(), k.clone()));
                bound.remove(&s.id);
            } else {
                // its own `--title` names the process node
                let own = proc_svc::parse_agent_cli_args(&p.cmdline_redacted).title;
                let title = (own.is_none() && s.title != s.id).then(|| s.name());
                key = Some((k.clone(), title));
            }
        }
        let (key, title) = key.unwrap_or_else(|| {
            let row = ExternalProc {
                agent: "opencode".into(),
                pid: 0,
                cmdline_redacted: String::new(),
                cwd: Some(s.directory.clone()),
                model: s.model.clone(),
                effort: None,
                started_ms: s.created_ms,
                ended_ms: (s.finished || !recent).then(|| s.updated_ms.max(s.created_ms)),
                exit_code: None,
                cpu_pct: None,
                rss_bytes: 0,
            };
            let key = row.key();
            out.history.entry(project.clone()).or_default().push(row);
            (key, Some(s.name()))
        });
        out.metas.push((
            key.clone(),
            ExternalMeta {
                title,
                last_step: s.last_step.clone(),
                log_path: None,
                parent_title: s
                    .parent_id
                    .as_ref()
                    .and_then(|p| titles.get(p.as_str()))
                    .cloned(),
                session_id: Some(s.id.clone()),
            },
        ));
        if s.tokens > 0 || s.cost_usd.is_some() {
            out.usage.push((key, (s.tokens, s.cost_usd)));
        }
    }
    out
}

/// What [`agents_svc::session_activity`] read, as rows of the inspector's feed.
pub fn activity_events(entries: Vec<SessionEntry>) -> Vec<ActivityEvent> {
    let mut last = 0;
    entries
        .into_iter()
        .map(|e| {
            // the feed sorts by time: never let it reorder the session
            last = e.t_ms.max(last);
            let kind = match e.kind {
                EntryKind::Prompt(text) => ActivityKind::Prompt { text },
                EntryKind::Text(text) => ActivityKind::Message {
                    text,
                    streaming: false,
                },
                EntryKind::Tool {
                    name,
                    detail,
                    state: ToolState::Ok,
                    ..
                } if matches!(name.as_str(), "edit" | "write") && !detail.is_empty() => {
                    ActivityKind::File {
                        path: detail,
                        added: None,
                        removed: None,
                    }
                }
                EntryKind::Tool {
                    name,
                    detail,
                    state,
                    exit_code,
                    output,
                } => ActivityKind::Command(CommandEntry {
                    command: match (name.as_str(), detail.is_empty()) {
                        (_, true) => name,
                        ("shell" | "bash", false) => detail,
                        (_, false) => format!("{name}: {detail}"),
                    },
                    status: match state {
                        ToolState::Running => CommandStatus::Running,
                        ToolState::Ok => CommandStatus::Ok,
                        ToolState::Failed => CommandStatus::Failed,
                    },
                    exit_code,
                    duration_ms: None,
                    output,
                    pid: None,
                    cpu_pct: None,
                    rss_bytes: None,
                }),
            };
            ActivityEvent::new(e.id, last, kind)
        })
        .collect()
}

/// The sampling loop of the map: alive only while a map view is on screen.
#[derive(Default)]
pub struct AgentMapFeed {
    /// `Some` while the loop runs. Dropping it cancels the timer.
    pub(crate) task: Option<gpui::Task<()>>,
    /// CPU baselines between two samples; dropped when the loop stops.
    pub(crate) cpu: std::sync::Arc<Mutex<CpuSampler>>,
    /// Parents that were fed at some point: the ones that vanish from the tracker are cleared.
    pub(crate) fed: HashSet<NodeKey>,
    /// External agents whose usage was looked up (node -> the `ended_ms` it was looked up for);
    /// forgotten when the loop stops.
    pub(crate) usage: HashMap<NodeKey, Option<i64>>,
    /// What the map last saw of each parent. Kept after the map closes: the chat row and the
    /// sidebar icon only know what the feed found while it ran (nothing else watches for them).
    pub(crate) seen: HashMap<NodeKey, ExternalSeen>,
    /// The OpenCode sessions of the open projects, as last read.
    pub(crate) sessions: Vec<SessionSummary>,
    /// What that read depended on (the project folders and the database files): unchanged, it
    /// is not repeated.
    pub(crate) sessions_read: Option<SessionsRead>,
    /// Which process node shows which session. Kept with the map closed, like the nodes.
    pub(crate) bound: Bindings,
    /// Project nodes that were given session nodes.
    pub(crate) session_parents: HashSet<NodeKey>,
    /// `(session, database files)` of the last activity read of the inspector.
    pub(crate) activity_read: Option<(String, DbStamp)>,
    /// An activity read is running.
    pub(crate) activity_busy: bool,
}

impl AgentMapFeed {
    pub fn is_running(&self) -> bool {
        self.task.is_some()
    }

    /// Ends the loop and forgets the CPU baseline (the next sample would span minutes).
    pub fn stop(&mut self) {
        self.task = None;
        self.usage.clear();
        self.sessions.clear();
        self.sessions_read = None;
        self.activity_read = None;
        self.activity_busy = false;
        self.cpu.lock().unwrap_or_else(|p| p.into_inner()).reset();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use proc_svc::{OwnerMeta, ProcState, TrackedProc, classify};

    use super::*;

    fn p(pid: u32, ppid: u32, name: &str, cmd: &str, start: u64) -> ProcInfo {
        ProcInfo {
            pid,
            ppid,
            name: name.into(),
            exe_path: None,
            cmdline: Some(cmd.into()),
            start_time: Some(UNIX_EPOCH + Duration::from_secs(start)),
            working_set: 10 * 1024 * 1024,
            private_bytes: 0,
            cpu_time: Duration::ZERO,
            threads: 1,
            access_denied: false,
        }
    }

    fn tracked(info: &ProcInfo, is_root: bool) -> TrackedProc {
        TrackedProc {
            runtime: classify(&info.name, info.cmdline.as_deref(), None),
            info: info.clone(),
            ports: Vec::new(),
            state: ProcState::Active,
            is_root,
        }
    }

    fn report(owner: u64, root: &ProcInfo) -> OwnerReport {
        OwnerReport {
            owner,
            meta: OwnerMeta::default(),
            processes: vec![tracked(root, true)],
        }
    }

    #[test]
    fn owners_map_to_chat_threads_and_terminal_tabs() {
        assert_eq!(
            parent_key(OWNER_BASE | 7),
            NodeKey::Thread(chat_core::ThreadId(7))
        );
        assert_eq!(parent_key(42), NodeKey::Tab("42".into()));
        // the shell's tab id is the one exported as SELACHI_PARENT_TAB (`TabId::as_u64`)
        assert_eq!(parent_key(4_294_967_297), NodeKey::Tab("4294967297".into()));
    }

    #[test]
    fn a_chat_agent_that_launches_other_agents_with_bash_is_detected() {
        // claude (chat root) -> bash -> agy --effort medium (x2), and a harness run that must not count
        let procs = vec![
            p(100, 4, "claude.exe", "claude", 10),
            p(110, 100, "bash.exe", "bash -c agy", 20),
            p(
                120,
                110,
                "agy.exe",
                r#"agy -p "do it" --effort medium --model gemini-3-pro"#,
                30,
            ),
            p(121, 110, "agy.exe", "agy -p x", 31),
            p(
                130,
                100,
                "selachi-agent.exe",
                "selachi-agent run codex x",
                25,
            ),
            p(131, 130, "codex.exe", "codex app-server", 26),
        ];
        let rows = externals_by_parent(
            &[report(OWNER_BASE | 5, &procs[0])],
            &procs,
            &HashMap::new(),
            &[],
        );
        assert_eq!(rows.len(), 1);
        let (key, list) = &rows[0];
        assert_eq!(*key, NodeKey::Thread(chat_core::ThreadId(5)));
        let pids: Vec<u32> = list.iter().map(|e| e.pid).collect();
        assert_eq!(pids, [120, 121], "the harness' codex is not external");
        assert_eq!(list[0].agent, "agy");
        assert_eq!(list[0].model.as_deref(), Some("gemini-3-pro"));
        assert_eq!(list[0].effort.as_deref(), Some("medium"));
        assert_eq!(list[0].started_ms, 30_000);
        assert!(list[0].ended_ms.is_none() && list[0].rss_bytes > 0);
    }

    #[test]
    fn the_agent_a_user_runs_in_a_terminal_is_the_session_not_an_external_subagent() {
        // shell (tab root) -> claude -> bash -> agy ; plus a second terminal with only `codex`
        let procs = vec![
            p(10, 4, "pwsh.exe", "pwsh", 1),
            p(11, 10, "claude.exe", "claude", 2),
            p(12, 11, "bash.exe", "bash", 3),
            p(13, 12, "agy.exe", "agy -p x", 4),
            p(20, 4, "pwsh.exe", "pwsh", 1),
            p(21, 20, "codex.exe", "codex", 2),
        ];
        let rows = externals_by_parent(
            &[report(7, &procs[0]), report(8, &procs[4])],
            &procs,
            &HashMap::new(),
            &[],
        );
        assert_eq!(rows.len(), 2);
        let first = rows
            .iter()
            .find(|(k, _)| *k == NodeKey::Tab("7".into()))
            .unwrap();
        assert_eq!(
            first.1.iter().map(|e| e.pid).collect::<Vec<_>>(),
            [13],
            "only the nested agy"
        );
        let second = rows
            .iter()
            .find(|(k, _)| *k == NodeKey::Tab("8".into()))
            .unwrap();
        assert!(
            second.1.is_empty(),
            "a lone `codex` in a terminal is the user's session; the tab is still listed so a finished process is marked"
        );
    }

    #[test]
    fn opencode_is_an_external_agent_in_every_shape_it_runs_in_and_counts_once() {
        // terminal tab: pwsh -> node (opencode-ai launcher) -> opencode.exe is the user's own session
        // (one agent, so nothing nested below another agent); a `claude` there that ran
        // `opencode run` through bash does have an external opencode.
        let procs = vec![
            p(10, 4, "pwsh.exe", "pwsh", 1),
            p(
                11,
                10,
                "node.exe",
                r"node C:\u\npm\node_modules\opencode-ai\bin\opencode",
                2,
            ),
            p(12, 11, "opencode.exe", "opencode", 3),
            p(20, 4, "pwsh.exe", "pwsh", 1),
            p(21, 20, "claude.exe", "claude", 2),
            p(22, 21, "bash.exe", "bash", 3),
            p(
                23,
                22,
                "opencode.exe",
                r#"opencode run "resume" -m anthropic/x"#,
                4,
            ),
        ];
        let rows = externals_by_parent(
            &[report(7, &procs[0]), report(8, &procs[3])],
            &procs,
            &HashMap::new(),
            &[],
        );
        let of = |tab: &str| {
            rows.iter()
                .find(|(k, _)| *k == NodeKey::Tab(tab.into()))
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert!(
            of("7").is_empty(),
            "the launcher and its native binary are the user's session, not a subagent"
        );
        let nested = of("8");
        assert_eq!(nested.iter().map(|e| e.pid).collect::<Vec<_>>(), [23]);
        assert_eq!(nested[0].agent, "opencode");
        assert_eq!(nested[0].model.as_deref(), Some("anthropic/x"));
        // its usage is looked up like claude's and codex's
        assert!(usage_agent("opencode").is_some());
    }

    #[test]
    fn owners_without_a_root_are_skipped_and_other_owners_roots_are_not_walked() {
        let procs = vec![
            p(10, 4, "pwsh.exe", "pwsh", 1),
            p(11, 10, "claude.exe", "claude", 2),
            p(12, 11, "agy.exe", "agy -p x", 3),
        ];
        // an owner with no registered root
        let empty = OwnerReport {
            owner: 3,
            meta: OwnerMeta::default(),
            processes: Vec::new(),
        };
        assert!(externals_by_parent(&[empty], &procs, &HashMap::new(), &[]).is_empty());
        // claude is its own chat owner: its agy belongs to that owner, not to the terminal
        let rows = externals_by_parent(
            &[report(7, &procs[0]), report(OWNER_BASE | 1, &procs[1])],
            &procs,
            &HashMap::new(),
            &[],
        );
        let term = rows
            .iter()
            .find(|(k, _)| *k == NodeKey::Tab("7".into()))
            .unwrap();
        assert!(term.1.is_empty(), "{:?}", term.1);
        let chat = rows
            .iter()
            .find(|(k, _)| *k == NodeKey::Thread(chat_core::ThreadId(1)))
            .unwrap();
        assert_eq!(chat.1.iter().map(|e| e.pid).collect::<Vec<_>>(), [12]);
    }

    #[test]
    fn a_reused_parent_pid_is_not_followed() {
        // agy claims parent 11, but pid 11 started AFTER it: a recycled pid
        let procs = [
            p(10, 4, "pwsh.exe", "pwsh", 1),
            p(11, 10, "claude.exe", "claude", 50),
            p(12, 11, "agy.exe", "agy -p x", 5),
        ];
        let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|x| (x.pid, x)).collect();
        let agents: HashSet<u32> = [11, 12].into();
        assert!(!has_agent_ancestor(12, &by_pid, &agents));
    }

    fn ext_proc(agent: &str, pid: u32, started_ms: i64, ended: Option<i64>) -> ExternalProc {
        ExternalProc {
            agent: agent.into(),
            pid,
            cmdline_redacted: format!("{agent} -p x"),
            cwd: None,
            model: None,
            effort: None,
            started_ms,
            ended_ms: ended,
            exit_code: None,
            cpu_pct: None,
            rss_bytes: 1 << 20,
        }
    }

    #[test]
    fn the_processes_under_an_external_agent_are_its_children_but_other_agents_are_not() {
        // claude (chat root) -> bash -> agy(120) -> cmd -> cargo -> rustc ; agy(121) alone ;
        // agy(120) also started codex(125) (another external node of its own, with a child)
        let procs = vec![
            p(100, 4, "claude.exe", "claude", 10),
            p(110, 100, "bash.exe", "bash -c agy", 20),
            p(120, 110, "agy.exe", "agy -p x", 30),
            p(
                122,
                120,
                "cmd.exe",
                "cmd /c cargo test --token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
                31,
            ),
            p(123, 122, "cargo.exe", "cargo test", 32),
            p(124, 123, "rustc.exe", "rustc x", 33),
            p(125, 120, "codex.exe", "codex exec y", 34),
            p(126, 125, "git.exe", "git status", 35),
            p(121, 110, "agy.exe", "agy -p z", 31),
            // a recycled parent pid: the "child" started before its parent
            p(127, 120, "old.exe", "old", 5),
        ];
        let cpu: HashMap<u32, f32> = [(123, 12.5)].into();
        let rows = externals_by_parent(&[report(OWNER_BASE | 5, &procs[0])], &procs, &cpu, &[]);
        let kids = children_of_externals(&rows, &procs, &cpu);
        let of = |pid: u32| -> Vec<u32> {
            kids.iter()
                .find(|(k, _)| matches!(k, NodeKey::External { pid: p, .. } if *p == pid))
                .map(|(_, l)| l.iter().map(|c| c.pid).collect())
                .unwrap_or_else(|| panic!("agent {pid} is listed"))
        };
        assert_eq!(
            of(120),
            [122, 123, 124],
            "the shell, cargo and rustc; not codex nor old.exe"
        );
        assert_eq!(of(125), [126], "codex has its own children");
        assert!(
            of(121).is_empty(),
            "an agent with no children is still listed (so it can end)"
        );
        let find = |pid: u32| {
            kids.iter()
                .flat_map(|(_, l)| l)
                .find(|c| c.pid == pid)
                .unwrap()
        };
        assert_eq!(find(123).cpu_pct, Some(12.5));
        assert_eq!(find(123).started_ms, 32_000);
        assert!(
            !find(122)
                .cmdline_redacted
                .contains("abcdefghijklmnopqrstuvwxyz0123456789"),
            "{}",
            find(122).cmdline_redacted
        );
    }

    #[test]
    fn extra_agents_from_the_config_are_found_and_shells_are_ignored() {
        let procs = vec![
            p(100, 4, "claude.exe", "claude", 10),
            p(110, 100, "aider.exe", "aider --yes", 20),
            p(111, 100, "node.exe", "node build.js", 21),
        ];
        let owners = [report(OWNER_BASE | 5, &procs[0])];
        let none = externals_by_parent(&owners, &procs, &HashMap::new(), &[]);
        assert!(none[0].1.is_empty(), "aider is not an agent by default");
        let extra = vec!["aider".to_string(), "node".to_string()];
        let rows = externals_by_parent(&owners, &procs, &HashMap::new(), &extra);
        assert_eq!(
            rows[0].1.iter().map(|e| e.pid).collect::<Vec<_>>(),
            [110],
            "aider is found, node (a runtime) is refused even when configured"
        );
        assert_eq!(rows[0].1[0].agent, "aider");
    }

    #[test]
    fn what_the_map_saw_summarizes_per_parent() {
        assert_eq!(seen_of(&[]), None);
        let seen = seen_of(&[
            ext_proc("agy", 1, 10, None),
            ext_proc("codex", 2, 11, Some(20)),
            ext_proc("agy", 3, 12, None),
        ])
        .unwrap();
        assert_eq!(seen.agents, ["agy", "codex"]);
        assert_eq!(seen.count, 3, "finished processes count too");
    }

    #[test]
    fn usage_is_looked_up_once_per_process_and_again_only_when_it_ends() {
        assert_eq!(usage_agent("agy"), Some(agents_svc::Agent::Antigravity));
        assert_eq!(usage_agent("Codex"), Some(agents_svc::Agent::Codex));
        assert_eq!(usage_agent("claude"), Some(agents_svc::Agent::Claude));
        assert_eq!(usage_agent("opencode"), Some(agents_svc::Agent::OpenCode));
        assert_eq!(usage_agent("gemini"), None, "its sessions are not ingested");
        assert_eq!(usage_agent("aider"), None);

        let running = ext_proc("agy", 1, 1_000, None);
        let gemini = ext_proc("gemini", 2, 1_000, None);
        let mut done: HashMap<NodeKey, Option<i64>> = HashMap::new();
        let list = [running.clone(), gemini];
        assert_eq!(
            usage_todo(&done, &list).len(),
            1,
            "only agents with ingested sessions"
        );
        done.insert(running.key(), None);
        assert!(
            usage_todo(&done, &list).is_empty(),
            "already looked up while running"
        );
        let ended = ext_proc("agy", 1, 1_000, Some(9_000));
        assert_eq!(
            usage_todo(&done, std::slice::from_ref(&ended)).len(),
            1,
            "its end time changed: look again for the final numbers"
        );
        done.insert(ended.key(), Some(9_000));
        assert!(usage_todo(&done, &[ended]).is_empty());
    }

    /// `2026-05-01T11:00:00Z` -> unix ms, without a date crate for one test.
    fn unix_ms(s: &str) -> i64 {
        let (date, time) = s.trim_end_matches('Z').split_once('T').unwrap();
        let d: Vec<i64> = date.split('-').map(|x| x.parse().unwrap()).collect();
        let t: Vec<i64> = time.split(':').map(|x| x.parse().unwrap()).collect();
        // days from civil (Howard Hinnant)
        let (y, m, dd) = (d[0] - i64::from(d[1] <= 2), d[1], d[2]);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + dd - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        ((days * 24 + t[0]) * 60 + t[1]) * 60_000 + t[2] * 1000
    }

    /// The numbers come from the ingested logs (a synthetic Claude session) as billable tokens and
    /// an estimated cost; another folder, an unsupported agent or a missing database find nothing.
    #[test]
    fn usage_comes_from_the_ingested_session_of_that_folder_and_window() {
        use std::io::Write as _;
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join("claude").join("p");
        std::fs::create_dir_all(&claude).unwrap();
        let cwd = r"C:\work\app";
        let mut f = std::fs::File::create(claude.join("a.jsonl")).unwrap();
        for (ts, id, out) in [
            ("2026-05-01T11:00:00Z", "m1", 200),
            ("2026-05-01T11:05:00Z", "m2", 300),
        ] {
            writeln!(
                f,
                r#"{{"type":"assistant","timestamp":"{ts}","sessionId":"s1","cwd":"{}","gitBranch":"main","requestId":"r-{id}","uuid":"u-{id}","message":{{"id":"{id}","model":"claude-opus-5-5","usage":{{"input_tokens":10,"output_tokens":{out},"cache_creation_input_tokens":0,"cache_read_input_tokens":0}},"content":[]}}}}"#,
                cwd.replace('\\', "\\\\")
            )
            .unwrap();
        }
        drop(f);
        let db = tmp.path().join("t.db");
        let mut ing = agents_svc::Ingestor::open(
            &db,
            agents_svc::IngestConfig {
                claude_projects: Some(tmp.path().join("claude")),
                ..Default::default()
            },
        )
        .unwrap();
        ing.scan().unwrap();
        drop(ing);
        let (start, end) = (
            unix_ms("2026-05-01T10:59:00Z"),
            unix_ms("2026-05-01T11:10:00Z"),
        );
        let (tokens, cost) = lookup_usage(&db, "claude", cwd, start, end).expect("the session");
        assert_eq!(
            tokens,
            10 + 200 + 10 + 300,
            "input + output of both responses"
        );
        assert!(cost.is_some_and(|c| c > 0.0), "{cost:?}");
        assert!(lookup_usage(&db, "claude", r"C:\elsewhere", start, end).is_none());
        assert!(lookup_usage(&db, "gemini", cwd, start, end).is_none());
        assert!(lookup_usage(&tmp.path().join("none.db"), "claude", cwd, start, end).is_none());
    }

    #[test]
    fn the_feed_does_not_run_until_started_and_stop_is_idempotent() {
        let mut feed = AgentMapFeed::default();
        assert!(!feed.is_running(), "hidden map: no task");
        feed.stop();
        feed.stop();
        assert!(!feed.is_running());
        assert_eq!(SAMPLE_INTERVAL, Duration::from_secs(2));
    }

    fn session(id: &str, title: &str, created: i64, updated: i64) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            parent_id: None,
            title: title.into(),
            directory: PathBuf::from("C:/repo"),
            model: None,
            tokens: 10,
            cost_usd: None,
            last_step: Some("shell: cargo test".into()),
            finish: None,
            finished: false,
            created_ms: created,
            updated_ms: updated,
        }
    }

    const NOW: i64 = 10_000_000;

    fn run(
        sessions: &[SessionSummary],
        procs: &[ExternalProc],
        bound: &mut Bindings,
    ) -> SessionRows {
        let projects = [(PathBuf::from("C:/repo"), NodeKey::Tab("1".into()))];
        let procs: Vec<(NodeKey, ExternalProc)> = procs
            .iter()
            .map(|p| (NodeKey::Tab("9".into()), p.clone()))
            .collect();
        session_rows(sessions, &projects, &procs, bound, NOW)
    }

    fn opencode(cmd: &str, started: i64, ended: Option<i64>) -> ExternalProc {
        ExternalProc {
            cmdline_redacted: cmd.into(),
            ..ext_proc("opencode", 7, started, ended)
        }
    }

    fn history(rows: &SessionRows) -> Vec<&ExternalProc> {
        rows.history.values().flatten().collect()
    }

    #[test]
    fn a_working_session_without_a_process_is_live_until_it_goes_stale() {
        let working = session("ses_a", "t", NOW - 5_000, NOW - 1_000);
        let rows = run(&[working], &[], &mut Bindings::new());
        let h = history(&rows);
        assert_eq!((h.len(), h[0].pid, h[0].ended_ms), (1, 0, None));
        let meta = &rows.metas[0].1;
        assert_eq!(meta.session_id.as_deref(), Some("ses_a"));
        assert_eq!(meta.title.as_deref(), Some("t"));
        assert_eq!(rows.usage[0].1, (10, None));

        let stale = session("ses_a", "t", 1_000, NOW - STALE_SESSION_MS - 1);
        let rows = run(&[stale], &[], &mut Bindings::new());
        assert_eq!(history(&rows)[0].ended_ms, Some(NOW - STALE_SESSION_MS - 1));

        let mut done = session("ses_a", "t", NOW - 5_000, NOW - 1_000);
        done.finished = true;
        let rows = run(&[done], &[], &mut Bindings::new());
        assert_eq!(history(&rows)[0].ended_ms, Some(NOW - 1_000));
    }

    #[test]
    fn a_session_with_its_process_in_sight_is_one_node() {
        let s = session("ses_a", "oc-task", NOW - 4_000, NOW - 1_000);
        for cmd in [
            "opencode run --title oc-task haz algo",
            "opencode run haz algo",
            "opencode run -s ses_a sigue",
        ] {
            let proc = opencode(cmd, NOW - 6_000, None);
            let mut bound = Bindings::new();
            let rows = run(
                std::slice::from_ref(&s),
                std::slice::from_ref(&proc),
                &mut bound,
            );
            assert!(history(&rows).is_empty(), "{cmd}");
            assert_eq!(rows.metas[0].0, proc.key(), "{cmd}");
            assert_eq!(bound.get("ses_a"), Some(&proc.key()));
        }
        // another title, another folder or a process of long before: not its session
        let other = opencode("opencode run --title otra x", NOW - 6_000, None);
        let mut elsewhere = opencode("opencode run x", NOW - 6_000, None);
        elsewhere.cwd = Some(PathBuf::from("C:/elsewhere"));
        let old = opencode("opencode run x", NOW - 900_000, None);
        for proc in [other, elsewhere, old] {
            let rows = run(std::slice::from_ref(&s), &[proc], &mut Bindings::new());
            assert_eq!(history(&rows).len(), 1);
        }
    }

    #[test]
    fn when_the_process_ends_the_session_keeps_being_one_node() {
        let proc = opencode("opencode run x", NOW - 60_000, None);
        let mut bound = Bindings::new();
        let mut s = session("ses_a", "t", NOW - 59_000, NOW - 50_000);
        run(
            std::slice::from_ref(&s),
            std::slice::from_ref(&proc),
            &mut bound,
        );

        // it ended and the session did not move since: the process node is the finished one
        let ended = opencode("opencode run x", NOW - 60_000, Some(NOW - 40_000));
        let rows = run(
            std::slice::from_ref(&s),
            std::slice::from_ref(&ended),
            &mut bound,
        );
        assert!(history(&rows).is_empty() && rows.superseded.is_empty());
        assert_eq!(rows.metas[0].0, ended.key());

        // the session keeps working: the lost process node gives way to a live session node
        s.updated_ms = NOW - 1_000;
        let rows = run(
            std::slice::from_ref(&s),
            std::slice::from_ref(&ended),
            &mut bound,
        );
        assert_eq!(history(&rows)[0].ended_ms, None);
        assert_eq!(rows.superseded, [(NodeKey::Tab("9".into()), ended.key())]);
        assert!(bound.is_empty());
    }

    #[test]
    fn sessions_of_other_projects_or_older_than_a_day_are_left_out() {
        let mut other = session("ses_a", "t", NOW, NOW);
        other.directory = PathBuf::from("C:/elsewhere");
        let old = session("ses_b", "t", 0, NOW - SESSION_WINDOW_MS - 1);
        let rows = run(&[other, old], &[], &mut Bindings::new());
        assert!(history(&rows).is_empty() && rows.metas.is_empty());
    }

    #[test]
    fn the_activity_of_a_session_becomes_feed_events() {
        let tool = |name: &str, detail: &str, state| EntryKind::Tool {
            name: name.into(),
            detail: detail.into(),
            state,
            exit_code: Some(0),
            output: "ok".into(),
        };
        let entries: Vec<SessionEntry> = [
            EntryKind::Prompt("encargo".into()),
            EntryKind::Text("voy".into()),
            tool("shell", "cargo test", ToolState::Ok),
            tool("edit", "src/a.rs", ToolState::Ok),
            tool("read", "src/b.rs", ToolState::Running),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| SessionEntry {
            id: i.to_string(),
            t_ms: 100 - i as i64,
            kind,
        })
        .collect();
        let events = activity_events(entries);
        assert!(
            events.windows(2).all(|w| w[0].t_ms <= w[1].t_ms),
            "order kept"
        );
        assert!(matches!(&events[0].kind, ActivityKind::Prompt { text } if text == "encargo"));
        assert!(matches!(&events[1].kind, ActivityKind::Message { text, .. } if text == "voy"));
        assert!(matches!(&events[2].kind, ActivityKind::Command(c)
            if c.command == "cargo test" && c.status == CommandStatus::Ok && c.output == "ok"));
        assert!(matches!(&events[3].kind, ActivityKind::File { path, .. } if path == "src/a.rs"));
        assert!(matches!(&events[4].kind, ActivityKind::Command(c)
            if c.command == "read: src/b.rs" && c.status == CommandStatus::Running));
    }
}
