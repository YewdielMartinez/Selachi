//! The plan record: `agent-runs/plans/<plan_id>.json`, rewritten atomically after every change.
//!
//! The shape is the one the app and the MCP tools read (see the batch-4 design): every field is
//! optional when reading (`#[serde(default)]`) so the record can grow without breaking an older
//! reader. Next to it, `<plan_id>.spec.json` keeps the validated plan file, so `plan start <id>` can
//! run a plan that was only ever sent as a JSON object.
//!
//! Plan ids look like `plan-20261207-153012-a1b2`; they are used as file names and as the name of the
//! git worktree, so [`valid_id`] only accepts `[a-z0-9-]`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::output::DiffStat;
use crate::registry::Registry;

use super::{Plan, PlanFile, ProfileView};

/// Version of the record format.
pub const VERSION: u32 = 1;
/// Prefix of a plan id.
pub const ID_PREFIX: &str = "plan-";
/// Longest plan id.
pub const MAX_ID_CHARS: usize = 80;

/// State of a whole plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// Created and validated, waiting for `plan start` (`start = "manual"`).
    Draft,
    Running,
    /// Every task ended; the plan's own checks are running.
    Verifying,
    Done,
    Failed,
    Cancelled,
}

impl PlanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanStatus::Draft => "draft",
            PlanStatus::Running => "running",
            PlanStatus::Verifying => "verifying",
            PlanStatus::Done => "done",
            PlanStatus::Failed => "failed",
            PlanStatus::Cancelled => "cancelled",
        }
    }

    pub fn is_final(self) -> bool {
        matches!(
            self,
            PlanStatus::Done | PlanStatus::Failed | PlanStatus::Cancelled
        )
    }

    pub fn is_active(self) -> bool {
        matches!(self, PlanStatus::Running | PlanStatus::Verifying)
    }

    /// Process exit code of `plan start` / `plan status`.
    pub fn exit_code(self) -> i32 {
        match self {
            PlanStatus::Done | PlanStatus::Draft | PlanStatus::Running | PlanStatus::Verifying => 0,
            PlanStatus::Failed => 1,
            PlanStatus::Cancelled => 5,
        }
    }
}

/// State of one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    #[default]
    Pending,
    Running,
    /// The agent finished; the scope and the checks are being verified.
    Verifying,
    /// The verification failed and the task is about to run again.
    Retrying,
    Done,
    Failed,
    /// A dependency failed, or the plan was cancelled.
    Skipped,
    Cancelled,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Pending => "pending",
            TaskState::Running => "running",
            TaskState::Verifying => "verifying",
            TaskState::Retrying => "retrying",
            TaskState::Done => "done",
            TaskState::Failed => "failed",
            TaskState::Skipped => "skipped",
            TaskState::Cancelled => "cancelled",
        }
    }

    pub fn is_final(self) -> bool {
        matches!(
            self,
            TaskState::Done | TaskState::Failed | TaskState::Skipped | TaskState::Cancelled
        )
    }

    pub fn is_ok(self) -> bool {
        self == TaskState::Done
    }
}

/// State of one attempt of a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Running,
    Ok,
    Error,
    Cancelled,
    Timeout,
}

impl AttemptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AttemptStatus::Running => "running",
            AttemptStatus::Ok => "ok",
            AttemptStatus::Error => "error",
            AttemptStatus::Cancelled => "cancelled",
            AttemptStatus::Timeout => "timeout",
        }
    }
}

/// One shell check of a task or of the plan.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckResult {
    pub cmd: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub secs: f64,
    /// Redacted, capped tail of the command's output.
    pub output_tail: String,
}

/// One run of a task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attempt {
    pub run_id: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub status: Option<AttemptStatus>,
    pub tokens: u64,
    pub cost_usd: f64,
    /// Files the task changed that its scope does not allow.
    pub scope_violations: Vec<String>,
    pub checks: Vec<CheckResult>,
}

/// One task in the record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskRecord {
    pub id: String,
    pub profile: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub goal: String,
    pub depends: Vec<String>,
    pub writes: bool,
    pub state: TaskState,
    pub reason: Option<String>,
    pub attempts: Vec<Attempt>,
    /// First lines of the report of the last successful attempt.
    pub summary: Option<String>,
    /// `## Lecciones` bullets of the report (kept, never written automatically).
    pub lessons: Vec<String>,
}

impl TaskRecord {
    pub fn tokens(&self) -> u64 {
        self.attempts.iter().map(|a| a.tokens).sum()
    }

    pub fn cost_usd(&self) -> f64 {
        self.attempts.iter().map(|a| a.cost_usd).sum()
    }

    pub fn last_attempt(&self) -> Option<&Attempt> {
        self.attempts.last()
    }
}

/// Summary of the whole worktree diff (the design's `{files, added, removed}`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanDiffStat {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

impl From<DiffStat> for PlanDiffStat {
    fn from(d: DiffStat) -> Self {
        PlanDiffStat {
            files: d.files,
            added: d.insertions,
            removed: d.deletions,
        }
    }
}

/// `agent-runs/plans/<id>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanRecord {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub goal: String,
    pub project: PathBuf,
    /// The plan worktree, once the plan started.
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub status: PlanStatus,
    pub reason: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub budget_tokens: Option<u64>,
    pub used_tokens: u64,
    pub cost_usd: f64,
    pub tasks: Vec<TaskRecord>,
    pub final_checks: Vec<CheckResult>,
    pub diff_stat: PlanDiffStat,
    // ---- additive fields (ignored by older readers) ----
    /// Where the plan file came from, when it came from a file.
    pub source: Option<String>,
    /// The checkpoint of the plan worktree taken right before the first task (base of the final diff).
    pub base_checkpoint: Option<String>,
    /// Set by `plan apply`.
    pub applied_at: Option<String>,
    /// The process that coordinates the plan (to reconcile a crash).
    pub runner_pid: u32,
    pub runner_start_ms: Option<i64>,
}

impl Default for PlanRecord {
    fn default() -> Self {
        PlanRecord {
            version: VERSION,
            id: String::new(),
            name: String::new(),
            goal: String::new(),
            project: PathBuf::new(),
            worktree: None,
            branch: None,
            status: PlanStatus::Draft,
            reason: None,
            created_at: String::new(),
            started_at: None,
            ended_at: None,
            budget_tokens: None,
            used_tokens: 0,
            cost_usd: 0.0,
            tasks: Vec::new(),
            final_checks: Vec::new(),
            diff_stat: PlanDiffStat::default(),
            source: None,
            base_checkpoint: None,
            applied_at: None,
            runner_pid: 0,
            runner_start_ms: None,
        }
    }
}

impl PlanRecord {
    /// The draft record of a validated plan.
    pub fn from_plan(
        plan: &Plan,
        project: &Path,
        id: String,
        source: Option<PathBuf>,
        profile_of: &dyn Fn(&str) -> Option<ProfileView>,
    ) -> PlanRecord {
        let tasks = plan
            .tasks
            .iter()
            .map(|t| {
                let view = profile_of(&t.profile);
                TaskRecord {
                    id: t.id.clone(),
                    profile: t.profile.clone(),
                    agent: view.as_ref().map(|v| v.agent.clone()),
                    model: view.as_ref().and_then(|v| v.model.clone()),
                    goal: t.goal.clone(),
                    depends: t.depends.clone(),
                    writes: view.as_ref().is_some_and(ProfileView::writes),
                    state: TaskState::Pending,
                    reason: None,
                    attempts: Vec::new(),
                    summary: None,
                    lessons: Vec::new(),
                }
            })
            .collect();
        PlanRecord {
            version: VERSION,
            id,
            name: plan.name.clone(),
            goal: plan.goal.clone(),
            project: project.to_path_buf(),
            worktree: None,
            branch: None,
            status: PlanStatus::Draft,
            reason: None,
            created_at: now_rfc3339(),
            started_at: None,
            ended_at: None,
            budget_tokens: plan.budget_tokens,
            used_tokens: 0,
            cost_usd: 0.0,
            tasks,
            final_checks: Vec::new(),
            diff_stat: PlanDiffStat::default(),
            source: source.map(|p| p.to_string_lossy().into_owned()),
            base_checkpoint: None,
            applied_at: None,
            runner_pid: 0,
            runner_start_ms: None,
        }
    }

    pub fn billable_tokens(&self) -> u64 {
        self.tasks.iter().map(TaskRecord::tokens).sum()
    }

    pub fn total_cost_usd(&self) -> f64 {
        self.tasks.iter().map(TaskRecord::cost_usd).sum()
    }

    pub fn task(&self, id: &str) -> Option<&TaskRecord> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.tasks.iter().position(|t| t.id == id)
    }

    /// The status the tasks add up to.
    pub fn final_status(&self, cancelled: bool) -> PlanStatus {
        if cancelled {
            return PlanStatus::Cancelled;
        }
        if self
            .tasks
            .iter()
            .any(|t| matches!(t.state, TaskState::Failed | TaskState::Cancelled))
        {
            // `skipped` because a dependency failed also means the plan did not deliver
            return PlanStatus::Failed;
        }
        if self.tasks.iter().any(|t| t.state == TaskState::Skipped) {
            return PlanStatus::Failed;
        }
        PlanStatus::Done
    }

    /// Text for a person (`plan status`).
    pub fn to_text(&self) -> String {
        use std::fmt::Write as _;
        let mut s = String::new();
        let _ = writeln!(
            s,
            "plan {} · {} · {}",
            self.id,
            self.name,
            self.status.as_str()
        );
        if let Some(r) = &self.reason {
            let _ = writeln!(s, "reason: {r}");
        }
        let _ = writeln!(s, "goal: {}", self.goal);
        let _ = writeln!(s, "project: {}", self.project.display());
        if let Some(w) = &self.worktree {
            let _ = writeln!(
                s,
                "worktree: {} (branch {})",
                w.display(),
                self.branch.as_deref().unwrap_or("-")
            );
        }
        let _ = writeln!(
            s,
            "tokens: {} billable{} · cost ${:.4}",
            self.billable_tokens(),
            self.budget_tokens
                .map(|b| format!(" of {b}"))
                .unwrap_or_default(),
            self.total_cost_usd()
        );
        if self.diff_stat.files > 0 {
            let _ = writeln!(
                s,
                "diff: {} file(s), +{} -{}",
                self.diff_stat.files, self.diff_stat.added, self.diff_stat.removed
            );
        }
        for t in &self.tasks {
            let _ = writeln!(
                s,
                "\n[{}] {} · {}{}{}",
                t.state.as_str(),
                t.id,
                t.profile,
                if t.writes { " · escribe" } else { "" },
                t.reason
                    .as_ref()
                    .map(|r| format!(" · {r}"))
                    .unwrap_or_default()
            );
            if let Some(sum) = &t.summary {
                let first: String = sum.lines().take(6).collect::<Vec<_>>().join("\n");
                let _ = writeln!(s, "{first}");
            }
        }
        if !self.final_checks.is_empty() {
            let _ = writeln!(s, "\nchecks finales:");
            for c in &self.final_checks {
                let _ = writeln!(s, "  [{}] {}", if c.ok { "ok" } else { "FAIL" }, c.cmd);
            }
        }
        s
    }

    /// Short JSON view for `plan list`.
    pub fn summary_value(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "status": self.status.as_str(),
            "project": self.project,
            "created_at": self.created_at,
            "used_tokens": self.billable_tokens(),
            "tasks": self.tasks.len(),
            "done": self.tasks.iter().filter(|t| t.state == TaskState::Done).count(),
            "failed": self.tasks.iter().filter(|t| t.state == TaskState::Failed).count(),
        })
    }
}

/// RFC3339 timestamp in local time.
pub fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// `agent-runs/plans`.
pub fn plans_dir(registry: &Registry) -> PathBuf {
    registry.dir().join("plans")
}

/// A new, unused plan id: `plan-YYYYMMDD-HHMMSS-xxxx`.
pub fn new_id(dir: &Path) -> String {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut salt: u32 = (std::process::id() ^ (chat_core::now_ms() as u32)) & 0xffff;
    loop {
        let id = format!("{ID_PREFIX}{stamp}-{salt:04x}");
        if !file_of(dir, &id).exists() && !spec_file(dir, &id).exists() {
            return id;
        }
        salt = salt.wrapping_add(1);
    }
}

/// A plan id can be a file name and a git worktree name: `[a-z0-9-]`, starts with `plan-`.
pub fn valid_id(id: &str) -> bool {
    id.starts_with(ID_PREFIX)
        && id.chars().count() <= MAX_ID_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.ends_with('-')
}

fn file_of(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

fn spec_file(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.spec.json"))
}

fn cancel_file(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.cancel"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("json")
    ));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Write the record atomically.
pub fn save(dir: &Path, rec: &PlanRecord) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(rec).map_err(std::io::Error::other)?;
    write_atomic(&file_of(dir, &rec.id), &json)
}

/// Keep a copy of the validated plan so it can be started later without the original file.
pub fn save_spec(dir: &Path, id: &str, spec: &PlanFile) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(spec).map_err(std::io::Error::other)?;
    write_atomic(&spec_file(dir, id), &json)
}

pub fn load_spec(dir: &Path, id: &str) -> Result<PlanFile, String> {
    if !valid_id(id) {
        return Err(format!(
            "`{id}` is not a plan id (they look like plan-20261207-153012-a1b2)"
        ));
    }
    let text = std::fs::read_to_string(spec_file(dir, id))
        .map_err(|e| format!("plan {id} has no stored definition: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("the definition of plan {id} is corrupt: {e}"))
}

/// Load a record. A record that still says running whose coordinator is gone is reconciled to
/// `failed` (and saved), so a crash never leaves a plan spinning forever.
pub fn load(dir: &Path, id: &str) -> Result<PlanRecord, String> {
    if !valid_id(id) {
        return Err(format!(
            "`{id}` is not a plan id (they look like plan-20261207-153012-a1b2)"
        ));
    }
    let text = std::fs::read_to_string(file_of(dir, id)).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("no plan {id} in {}", dir.display()),
        _ => format!("cannot read plan {id}: {e}"),
    })?;
    let mut rec: PlanRecord =
        serde_json::from_str(&text).map_err(|e| format!("plan {id} is corrupt: {e}"))?;
    if rec.status.is_active() && !coordinator_alive(&rec) {
        rec.status = PlanStatus::Failed;
        rec.reason = Some("the process coordinating the plan ended without finishing".into());
        rec.ended_at = Some(now_rfc3339());
        for t in &mut rec.tasks {
            if !t.state.is_final() {
                t.state = TaskState::Failed;
                t.reason = Some("the process coordinating the plan ended without finishing".into());
            }
        }
        if let Err(e) = save(dir, &rec) {
            log::warn!("agent_harness: cannot reconcile plan {id}: {e}");
        }
    }
    Ok(rec)
}

/// Every readable plan record, newest first.
pub fn list(dir: &Path) -> Vec<PlanRecord> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PlanRecord> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with(ID_PREFIX) && n.ends_with(".json") && !n.ends_with(".spec.json")
        })
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

pub fn request_cancel(dir: &Path, id: &str) -> std::io::Result<()> {
    if let Some(parent) = cancel_file(dir, id).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(cancel_file(dir, id), b"cancel")
}

pub fn cancel_requested(dir: &Path, id: &str) -> bool {
    cancel_file(dir, id).exists()
}

pub fn clear_cancel(dir: &Path, id: &str) {
    let _ = std::fs::remove_file(cancel_file(dir, id));
}

fn coordinator_alive(rec: &PlanRecord) -> bool {
    if rec.runner_pid == 0 {
        return false;
    }
    let Some(started) = proc_svc::start_time_of(rec.runner_pid) else {
        return false;
    };
    let Some(expected) = rec.runner_start_ms else {
        return true;
    };
    let actual = started
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    (actual - expected).abs() < 2_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Task, DEFAULT_MAX_RETRIES};

    fn plan() -> Plan {
        Plan {
            name: "P".into(),
            goal: "g".into(),
            budget_tokens: Some(1000),
            max_concurrent: None,
            max_retries: DEFAULT_MAX_RETRIES,
            checks: Vec::new(),
            auto_start: false,
            tasks: vec![Task {
                id: "a".into(),
                profile: "Dev".into(),
                goal: "x".into(),
                accept: Vec::new(),
                depends: Vec::new(),
                scope: Vec::new(),
                checks: Vec::new(),
                budget_tokens: None,
            }],
            order: vec![0],
        }
    }

    #[test]
    fn save_load_list_cancel_and_spec() {
        let dir = tempfile::tempdir().unwrap();
        let plans = dir.path().join("plans");
        assert!(list(&plans).is_empty());
        let id = new_id(&plans);
        assert!(valid_id(&id));
        let rec = PlanRecord::from_plan(
            &plan(),
            Path::new("C:/proj"),
            id.clone(),
            Some(PathBuf::from("C:/proj/.selachi/plans/p.toml")),
            &|_| {
                Some(ProfileView {
                    agent: "codex".into(),
                    model: None,
                    permission: crate::policy::Permission::AcceptEdits,
                    worktree: false,
                    write_scope: Vec::new(),
                    checks: Vec::new(),
                    memory: false,
                })
            },
        );
        assert_eq!(rec.status, PlanStatus::Draft);
        assert!(rec.tasks[0].writes);
        save(&plans, &rec).unwrap();
        save_spec(&plans, &id, &PlanFile::default()).unwrap();
        let back = load(&plans, &id).unwrap();
        assert_eq!(back.name, "P");
        assert_eq!(back.version, VERSION);
        assert_eq!(list(&plans).len(), 1);
        assert_eq!(load_spec(&plans, &id).unwrap(), PlanFile::default());
        assert!(load(&plans, "nope").unwrap_err().contains("not a plan id"));
        assert!(!cancel_requested(&plans, &id));
        request_cancel(&plans, &id).unwrap();
        assert!(cancel_requested(&plans, &id));
        clear_cancel(&plans, &id);
        assert!(!cancel_requested(&plans, &id));
    }

    #[test]
    fn final_status_and_text() {
        let mut rec = PlanRecord::from_plan(
            &plan(),
            Path::new("C:/proj"),
            "plan-20260101-000000-0001".into(),
            None,
            &|_| None,
        );
        rec.tasks[0].state = TaskState::Done;
        assert_eq!(rec.final_status(false), PlanStatus::Done);
        rec.tasks[0].state = TaskState::Failed;
        assert_eq!(rec.final_status(false), PlanStatus::Failed);
        rec.tasks[0].state = TaskState::Skipped;
        assert_eq!(rec.final_status(false), PlanStatus::Failed);
        assert_eq!(rec.final_status(true), PlanStatus::Cancelled);
        rec.tasks[0].state = TaskState::Done;
        rec.tasks[0].summary = Some("informe".into());
        let text = rec.to_text();
        assert!(
            text.contains("plan plan-") && text.contains("informe"),
            "{text}"
        );
    }

    #[test]
    fn a_dead_coordinator_does_not_leave_the_plan_running() {
        let dir = tempfile::tempdir().unwrap();
        let plans = dir.path().join("plans");
        let mut rec =
            PlanRecord::from_plan(&plan(), Path::new("C:/proj"), new_id(&plans), None, &|_| {
                None
            });
        rec.status = PlanStatus::Running;
        rec.runner_pid = u32::MAX - 1;
        rec.tasks[0].state = TaskState::Running;
        save(&plans, &rec).unwrap();
        let back = load(&plans, &rec.id).unwrap();
        assert_eq!(back.status, PlanStatus::Failed);
        assert_eq!(back.tasks[0].state, TaskState::Failed);
    }
}
