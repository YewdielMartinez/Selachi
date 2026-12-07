//! The plan registry: our own, tolerant view of `<agent-runs>/plans/<plan_id>.json`.
//!
//! The harness owns this format (see the batch-4 design and `agent_harness::plan::record`); the UI
//! must not depend on `agent_harness`, so the shape is copied here as plain serde types. Every
//! field is optional when reading (`#[serde(default)]`) and unknown fields are ignored: a record
//! written by a newer harness still loads. Reading is done on the background executor and capped
//! to the [`MAX_PLANS`] newest files of at most [`MAX_PLAN_BYTES`].

use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Deserializer};

/// Most plan records kept (newest by file modification time).
pub const MAX_PLANS: usize = 50;
/// A plan record larger than this is skipped (it is not one of ours, or it is corrupt).
pub const MAX_PLAN_BYTES: u64 = 2 * 1024 * 1024;
/// Prefix of a plan id (they look like `plan-20261207-153012-a1b2`).
pub const PLAN_ID_PREFIX: &str = "plan-";

/// State of a whole plan (`draft|running|verifying|done|failed|cancelled`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlanStatus {
    #[default]
    Draft,
    Running,
    Verifying,
    Done,
    Failed,
    Cancelled,
}

impl PlanStatus {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "running" => PlanStatus::Running,
            "verifying" => PlanStatus::Verifying,
            "done" => PlanStatus::Done,
            "failed" => PlanStatus::Failed,
            "cancelled" | "canceled" => PlanStatus::Cancelled,
            _ => PlanStatus::Draft,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PlanStatus::Draft => "Borrador",
            PlanStatus::Running => "En marcha",
            PlanStatus::Verifying => "Verificando",
            PlanStatus::Done => "Terminado",
            PlanStatus::Failed => "Falló",
            PlanStatus::Cancelled => "Cancelado",
        }
    }

    /// Waiting for the user (`Iniciar`) or in flight.
    pub fn is_active(self) -> bool {
        matches!(self, PlanStatus::Running | PlanStatus::Verifying)
    }

    pub fn is_final(self) -> bool {
        matches!(
            self,
            PlanStatus::Done | PlanStatus::Failed | PlanStatus::Cancelled
        )
    }
}

/// State of one task (`pending|running|verifying|retrying|done|failed|skipped|cancelled`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskState {
    #[default]
    Pending,
    Running,
    Verifying,
    Retrying,
    Done,
    Failed,
    Skipped,
    Cancelled,
}

impl TaskState {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "running" => TaskState::Running,
            "verifying" => TaskState::Verifying,
            "retrying" => TaskState::Retrying,
            "done" => TaskState::Done,
            "failed" => TaskState::Failed,
            "skipped" => TaskState::Skipped,
            "cancelled" | "canceled" => TaskState::Cancelled,
            _ => TaskState::Pending,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TaskState::Pending => "Pendiente",
            TaskState::Running => "En curso",
            TaskState::Verifying => "Verificando",
            TaskState::Retrying => "Reintentando",
            TaskState::Done => "Listo",
            TaskState::Failed => "Falló",
            TaskState::Skipped => "Omitida",
            TaskState::Cancelled => "Cancelada",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            TaskState::Running | TaskState::Verifying | TaskState::Retrying
        )
    }

    pub fn is_final(self) -> bool {
        matches!(
            self,
            TaskState::Done | TaskState::Failed | TaskState::Skipped | TaskState::Cancelled
        )
    }
}

/// The four columns of the board.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlanColumn {
    #[default]
    Pending,
    Active,
    Done,
    Failed,
}

impl PlanColumn {
    pub const ALL: [PlanColumn; 4] = [
        PlanColumn::Pending,
        PlanColumn::Active,
        PlanColumn::Done,
        PlanColumn::Failed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PlanColumn::Pending => "Pendiente",
            PlanColumn::Active => "En curso",
            PlanColumn::Done => "Listo",
            PlanColumn::Failed => "Falló",
        }
    }

    /// Which column a task state belongs to.
    pub fn of(state: TaskState) -> Self {
        match state {
            TaskState::Pending => PlanColumn::Pending,
            TaskState::Running | TaskState::Verifying | TaskState::Retrying => PlanColumn::Active,
            TaskState::Done => PlanColumn::Done,
            TaskState::Failed | TaskState::Skipped | TaskState::Cancelled => PlanColumn::Failed,
        }
    }
}

fn de_plan_status<'de, D: Deserializer<'de>>(d: D) -> Result<PlanStatus, D::Error> {
    Ok(PlanStatus::parse(&String::deserialize(d)?))
}

fn de_task_state<'de, D: Deserializer<'de>>(d: D) -> Result<TaskState, D::Error> {
    Ok(TaskState::parse(&String::deserialize(d)?))
}

/// One shell check of a task or of the plan.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PlanCheck {
    pub cmd: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub secs: f64,
    pub output_tail: String,
}

/// One run of a task.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PlanAttempt {
    pub run_id: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub status: Option<String>,
    pub tokens: u64,
    pub cost_usd: f64,
    pub scope_violations: Vec<String>,
    pub checks: Vec<PlanCheck>,
}

/// One task of the plan.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PlanTask {
    pub id: String,
    pub profile: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub goal: String,
    pub depends: Vec<String>,
    pub writes: bool,
    #[serde(deserialize_with = "de_task_state")]
    pub state: TaskState,
    pub reason: Option<String>,
    pub attempts: Vec<PlanAttempt>,
    pub summary: Option<String>,
    pub lessons: Vec<String>,
}

impl PlanTask {
    pub fn tokens(&self) -> u64 {
        self.attempts.iter().map(|a| a.tokens).sum()
    }

    pub fn cost_usd(&self) -> f64 {
        self.attempts.iter().map(|a| a.cost_usd).sum()
    }

    /// `agent · model`, either part may be missing.
    pub fn agent_model(&self) -> String {
        match (
            self.agent.as_deref().filter(|s| !s.is_empty()),
            self.model.as_deref().filter(|s| !s.is_empty()),
        ) {
            (Some(a), Some(m)) => format!("{a} · {m}"),
            (Some(a), None) => a.to_string(),
            (None, Some(m)) => m.to_string(),
            (None, None) => "—".to_string(),
        }
    }
}

/// `git diff --stat` totals of the plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct PlanDiffStat {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

/// One plan record (`agent-runs/plans/<plan_id>.json`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PlanRecord {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub goal: String,
    pub project: String,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    #[serde(deserialize_with = "de_plan_status")]
    pub status: PlanStatus,
    pub reason: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub budget_tokens: Option<u64>,
    pub used_tokens: u64,
    pub cost_usd: f64,
    pub tasks: Vec<PlanTask>,
    pub final_checks: Vec<PlanCheck>,
    pub diff_stat: PlanDiffStat,
    /// Allowed retries per task (`max_retries` of the plan file). The record does not always keep
    /// it; when present it gives the `N/M` of the cards.
    pub max_retries: Option<u32>,
}

impl PlanRecord {
    /// Billable tokens: the record's total when set, else what the attempts add up to.
    pub fn billable_tokens(&self) -> u64 {
        if self.used_tokens > 0 {
            self.used_tokens
        } else {
            self.tasks.iter().map(PlanTask::tokens).sum()
        }
    }

    /// Cost of the plan: the record's total when set, else the attempts' sum.
    pub fn total_cost_usd(&self) -> f64 {
        if self.cost_usd > 0.0 {
            self.cost_usd
        } else {
            self.tasks.iter().map(PlanTask::cost_usd).sum()
        }
    }

    pub fn task(&self, id: &str) -> Option<&PlanTask> {
        self.tasks.iter().find(|t| t.id == id)
    }

    /// Short display name (the id when the record has no name).
    pub fn title(&self) -> String {
        if self.name.trim().is_empty() {
            self.id.clone()
        } else {
            self.name.clone()
        }
    }

    /// Dependencies of `task` that are not done yet (`espera a: …`), in the record's order.
    pub fn waiting_on(&self, task: &PlanTask) -> Vec<String> {
        task.depends
            .iter()
            .filter(|d| {
                self.task(d)
                    .is_none_or(|t| !matches!(t.state, TaskState::Done))
            })
            .cloned()
            .collect()
    }

    /// `files`, `+added`, `-removed` when there is a diff.
    pub fn diff_label(&self) -> Option<String> {
        (self.diff_stat.files > 0).then(|| {
            format!(
                "{} archivos · +{} −{}",
                self.diff_stat.files, self.diff_stat.added, self.diff_stat.removed
            )
        })
    }

    /// The task indices of each board column, in the record's order.
    pub fn columns(&self) -> [Vec<usize>; 4] {
        columns_of(&self.tasks)
    }
}

/// Groups task indices into the four board columns.
pub fn columns_of(tasks: &[PlanTask]) -> [Vec<usize>; 4] {
    let mut out: [Vec<usize>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for (ix, t) in tasks.iter().enumerate() {
        let col = match PlanColumn::of(t.state) {
            PlanColumn::Pending => 0,
            PlanColumn::Active => 1,
            PlanColumn::Done => 2,
            PlanColumn::Failed => 3,
        };
        out[col].push(ix);
    }
    out
}

/// Orders `(modified, record)` newest first and keeps at most [`MAX_PLANS`]. Pure, for the tests:
/// ties fall back to `created_at`.
pub fn order_newest(mut items: Vec<(i64, PlanRecord)>) -> Vec<PlanRecord> {
    items.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.created_at.cmp(&a.1.created_at))
    });
    items.truncate(MAX_PLANS);
    items.into_iter().map(|(_, r)| r).collect()
}

/// Reads the plan records in `dir` (the `<agent-runs>/plans` folder). Never fails: a missing
/// folder, an unreadable file or a corrupt record is skipped. The `*.spec.json` copies of the
/// definitions are not records and are ignored. Blocking: call it from the background executor.
pub fn read_plans(dir: &Path) -> Vec<PlanRecord> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(i64, PlanRecord)> = Vec::new();
    for entry in rd.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(PLAN_ID_PREFIX)
            || !name.ends_with(".json")
            || name.ends_with(".spec.json")
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > MAX_PLAN_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(mut record) = serde_json::from_str::<PlanRecord>(&text) else {
            log::warn!(
                "agent map: skipping corrupt plan record {}",
                entry.path().display()
            );
            continue;
        };
        if record.id.is_empty() {
            record.id = name.trim_end_matches(".json").to_string();
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        items.push((modified, record));
    }
    order_newest(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"{
      "version": 1,
      "id": "plan-20261207-153012-a1b2",
      "name": "Login con JWT",
      "goal": "Agregar login con JWT al API",
      "project": "C:\\repo",
      "worktree": "C:\\repo.wt",
      "branch": "selachi/plan-20261207-153012-a1b2",
      "status": "running",
      "reason": null,
      "created_at": "2026-12-07T15:30:12Z",
      "started_at": "2026-12-07T15:31:00Z",
      "ended_at": null,
      "budget_tokens": 1500000,
      "used_tokens": 12000,
      "cost_usd": 0.4,
      "tasks": [
        {
          "id": "diseno",
          "profile": "Arquitecto",
          "agent": "claude",
          "model": "opus",
          "goal": "Diseña la interfaz del módulo auth",
          "depends": [],
          "writes": false,
          "state": "done",
          "reason": null,
          "attempts": [
            {
              "run_id": "2",
              "started_at": "2026-12-07T15:31:00Z",
              "ended_at": "2026-12-07T15:33:00Z",
              "status": "ok",
              "tokens": 8000,
              "cost_usd": 0.2,
              "scope_violations": [],
              "checks": [
                {"cmd": "cargo check", "ok": true, "exit_code": 0, "secs": 12.3, "output_tail": "ok"}
              ]
            }
          ],
          "summary": "Tipos públicos definidos",
          "lessons": ["Usar el módulo auth existente"]
        },
        {
          "id": "api",
          "profile": "Backend",
          "agent": "codex",
          "model": "gpt-5",
          "goal": "Implementa el endpoint",
          "depends": ["diseno"],
          "writes": true,
          "state": "running",
          "attempts": [],
          "summary": null,
          "lessons": []
        }
      ],
      "final_checks": [],
      "diff_stat": {"files": 3, "added": 42, "removed": 7}
    }"#;

    #[test]
    fn the_design_json_parses_into_the_record() {
        let p: PlanRecord = serde_json::from_str(EXAMPLE).unwrap();
        assert_eq!(p.id, "plan-20261207-153012-a1b2");
        assert_eq!(p.name, "Login con JWT");
        assert_eq!(p.status, PlanStatus::Running);
        assert_eq!(p.tasks.len(), 2);
        assert_eq!(p.tasks[0].state, TaskState::Done);
        assert_eq!(p.tasks[0].attempts.len(), 1);
        assert_eq!(p.tasks[0].attempts[0].tokens, 8000);
        assert_eq!(p.tasks[0].attempts[0].checks[0].cmd, "cargo check");
        assert!(p.tasks[0].attempts[0].checks[0].ok);
        assert_eq!(p.tasks[1].state, TaskState::Running);
        assert_eq!(p.billable_tokens(), 12_000);
        assert_eq!(p.total_cost_usd(), 0.4);
        assert_eq!(p.diff_label().as_deref(), Some("3 archivos · +42 −7"));
        assert_eq!(p.waiting_on(&p.tasks[1]), Vec::<String>::new());
    }

    #[test]
    fn unknown_fields_are_ignored_and_missing_fields_default() {
        // a future harness adds fields; an older one sends only the essentials
        let extra = EXAMPLE.replace(
            "\"version\": 1,",
            "\"version\": 1, \"future\": {\"x\": [1,2]}, \"another\": true,",
        );
        let p: PlanRecord = serde_json::from_str(&extra).unwrap();
        assert_eq!(p.name, "Login con JWT");

        let p: PlanRecord = serde_json::from_str(r#"{"id":"plan-1","name":"Solo"}"#).unwrap();
        assert_eq!(p.id, "plan-1");
        assert_eq!(p.status, PlanStatus::Draft);
        assert!(p.tasks.is_empty());
        assert!(p.budget_tokens.is_none());
        assert_eq!(p.diff_stat, PlanDiffStat::default());
        assert_eq!(p.billable_tokens(), 0);
    }

    #[test]
    fn state_values_group_into_the_four_columns() {
        let tasks: Vec<PlanTask> = [
            ("a", TaskState::Pending),
            ("b", TaskState::Running),
            ("c", TaskState::Verifying),
            ("d", TaskState::Retrying),
            ("e", TaskState::Done),
            ("f", TaskState::Failed),
            ("g", TaskState::Skipped),
            ("h", TaskState::Cancelled),
        ]
        .into_iter()
        .map(|(id, state)| PlanTask {
            id: id.to_string(),
            state,
            ..PlanTask::default()
        })
        .collect();
        let cols = columns_of(&tasks);
        assert_eq!(cols[0], vec![0]);
        assert_eq!(cols[1], vec![1, 2, 3]);
        assert_eq!(cols[2], vec![4]);
        assert_eq!(cols[3], vec![5, 6, 7]);
        assert_eq!(PlanColumn::of(TaskState::Retrying), PlanColumn::Active);
    }

    #[test]
    fn plans_are_ordered_newest_first_and_capped() {
        let mk = |id: &str, created: &str| PlanRecord {
            id: id.to_string(),
            created_at: created.to_string(),
            ..PlanRecord::default()
        };
        let out = order_newest(vec![
            (10, mk("plan-a", "2026-01-01T00:00:00Z")),
            (30, mk("plan-b", "2026-01-01T00:00:00Z")),
            (20, mk("plan-c", "2026-01-01T00:00:00Z")),
        ]);
        assert_eq!(
            out.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["plan-b", "plan-c", "plan-a"]
        );
        // equal mtimes fall back to the newest created_at
        let out = order_newest(vec![
            (5, mk("plan-old", "2026-01-01T00:00:00Z")),
            (5, mk("plan-new", "2026-06-01T00:00:00Z")),
        ]);
        assert_eq!(out[0].id, "plan-new");

        let many = (0..(MAX_PLANS + 3))
            .map(|i| (i as i64, mk(&format!("plan-{i}"), "")))
            .collect();
        assert_eq!(order_newest(many).len(), MAX_PLANS);
    }

    #[test]
    fn read_plans_ignores_specs_junk_and_big_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("plan-1.json"), EXAMPLE).unwrap();
        std::fs::write(dir.path().join("plan-1.spec.json"), "{\"name\":\"x\"}").unwrap();
        std::fs::write(dir.path().join("plan-2.json"), "{not json").unwrap();
        std::fs::write(dir.path().join("other.json"), "{}").unwrap();
        let big = dir.path().join("plan-3.json");
        std::fs::write(&big, vec![b' '; MAX_PLAN_BYTES as usize + 1]).unwrap();
        let plans = read_plans(dir.path());
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].id, "plan-20261207-153012-a1b2");
        assert!(read_plans(&dir.path().join("missing")).is_empty());
    }
}
