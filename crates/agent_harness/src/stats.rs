//! Statistics of the run registry, grouped by profile, agent and model (PLAN section 4).
//!
//! Pure aggregation over [`Registry`]'s records: runs, ok / error / cancelled, success rate, mean
//! billable tokens and cost (reported by the agent, or estimated with `agents_svc::pricing` when the
//! record has no cost). `stats_cli` is the command the integrator connects to `selachi-agent stats`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::output::RunStatus;
use crate::registry::{Registry, RunRecord};

/// Default window, in days.
pub const DEFAULT_DAYS: u32 = 30;
/// The record has no profile (`None`): shown as this label.
pub const NO_PROFILE: &str = "sin perfil";
/// The record has no model (`None`): shown as this label.
pub const NO_MODEL: &str = "sin modelo";
const DAY_MS: i64 = 86_400_000;

/// One `(profile, agent, model)` line of the report.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatsRow {
    pub profile: String,
    pub agent: String,
    pub model: String,
    pub runs: usize,
    pub ok: usize,
    pub error: usize,
    /// Cancelled by the user, timed out, over budget or interrupted.
    pub cancelled: usize,
    /// `ok / (ok + error + cancelled)`, 0.0 when nothing finished.
    pub success_rate: f64,
    /// Mean billable tokens per counted run.
    pub avg_tokens: u64,
    /// Sum of the known costs (reported or estimated); `None` when none is known.
    pub cost_usd: Option<f64>,
    /// `cost_usd / ok`; `None` when there is no successful run or no known cost.
    pub cost_per_success_usd: Option<f64>,
}

/// The whole report for a window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatsReport {
    pub days: u32,
    /// Unix ms of the oldest run counted.
    pub since_ms: i64,
    pub runs: usize,
    pub rows: Vec<StatsRow>,
}

#[derive(Debug, Default)]
struct Acc {
    runs: usize,
    ok: usize,
    error: usize,
    cancelled: usize,
    tokens: u64,
    cost: f64,
    cost_known: bool,
}

impl Acc {
    fn add(&mut self, rec: &RunRecord, now_ms: i64, pricing: &agents_svc::PricingTable) {
        self.runs += 1;
        self.tokens = self.tokens.saturating_add(rec.billable_tokens());
        match classify(rec, now_ms) {
            RunStatus::Done => self.ok += 1,
            RunStatus::Error | RunStatus::Refused => self.error += 1,
            _ => self.cancelled += 1,
        }
        if let Some(cost) = record_cost(rec, pricing) {
            self.cost += cost;
            self.cost_known = true;
        }
    }

    fn row(&self, profile: String, agent: String, model: String) -> StatsRow {
        let finished = self.ok + self.error + self.cancelled;
        let success_rate = if finished == 0 {
            0.0
        } else {
            self.ok as f64 / finished as f64
        };
        let avg_tokens = if self.runs == 0 {
            0
        } else {
            self.tokens / self.runs as u64
        };
        let cost_usd = self.cost_known.then_some(self.cost);
        let cost_per_success_usd = match (cost_usd, self.ok) {
            (Some(total), ok) if ok > 0 => Some(total / ok as f64),
            _ => None,
        };
        StatsRow {
            profile,
            agent,
            model,
            runs: self.runs,
            ok: self.ok,
            error: self.error,
            cancelled: self.cancelled,
            success_rate,
            avg_tokens,
            cost_usd,
            cost_per_success_usd,
        }
    }
}

/// How a record counts in the report (an abandoned `running` one counts as cancelled, never as ok).
fn classify(rec: &RunRecord, now_ms: i64) -> RunStatus {
    if rec.status == RunStatus::Running && rec.interrupted_reason(now_ms).is_some() {
        return RunStatus::Interrupted;
    }
    rec.status
}

/// Reported cost of the run, or the local price estimate when the record carries none.
fn record_cost(rec: &RunRecord, pricing: &agents_svc::PricingTable) -> Option<f64> {
    let result = rec.result.as_ref()?;
    if result.cost.usd > 0.0 {
        return Some(result.cost.usd);
    }
    let agent = agents_svc::Agent::parse(&rec.agent)?;
    let model = result
        .model
        .as_deref()
        .or(rec.model.as_deref())
        .filter(|m| !m.trim().is_empty())?;
    let tokens = agents_svc::TokenCounts {
        input: result.usage.input,
        output: result.usage.output,
        cache_create: result.usage.cache_create,
        cache_create_1h: 0,
        cache_read: result.usage.cache_read,
    };
    pricing.cost(agent, model, &tokens)
}

/// Aggregate the records of `data_dir/agent-runs` that started in the last `days` days.
pub fn collect(data_dir: &Path, days: u32, now_ms: i64) -> StatsReport {
    let registry = Registry::new(data_dir);
    let since_ms = now_ms.saturating_sub(i64::from(days).saturating_mul(DAY_MS));
    let pricing = agents_svc::PricingTable::embedded();
    let mut groups: BTreeMap<(String, String, String), Acc> = BTreeMap::new();
    let mut runs = 0usize;
    for rec in registry.list() {
        if rec.started_ms < since_ms {
            continue;
        }
        runs += 1;
        let profile = rec
            .profile
            .clone()
            .unwrap_or_else(|| NO_PROFILE.to_string());
        let model = rec
            .model
            .clone()
            .or_else(|| rec.result.as_ref().and_then(|r| r.model.clone()))
            .unwrap_or_else(|| NO_MODEL.to_string());
        groups
            .entry((profile, rec.agent.clone(), model))
            .or_default()
            .add(&rec, now_ms, &pricing);
    }
    let mut rows: Vec<StatsRow> = groups
        .into_iter()
        .map(|((profile, agent, model), acc)| acc.row(profile, agent, model))
        .collect();
    rows.sort_by(|a, b| {
        b.runs
            .cmp(&a.runs)
            .then_with(|| a.profile.cmp(&b.profile))
            .then_with(|| a.agent.cmp(&b.agent))
            .then_with(|| a.model.cmp(&b.model))
    });
    StatsReport {
        days,
        since_ms,
        runs,
        rows,
    }
}

impl StatsReport {
    /// Aligned table in Spanish (one line per row), or a short "no runs" message.
    pub fn to_text(&self) -> String {
        if self.rows.is_empty() {
            return format!("Sin corridas en los últimos {} días.\n", self.days);
        }
        let headers = [
            "Perfil",
            "Agente",
            "Modelo",
            "Corridas",
            "OK",
            "Error",
            "Cancel.",
            "Éxito",
            "Tokens med.",
            "Costo",
            "$/éxito",
        ];
        let mut table: Vec<Vec<String>> = Vec::with_capacity(self.rows.len() + 1);
        table.push(headers.iter().map(|h| h.to_string()).collect());
        for r in &self.rows {
            table.push(vec![
                r.profile.clone(),
                r.agent.clone(),
                r.model.clone(),
                r.runs.to_string(),
                r.ok.to_string(),
                r.error.to_string(),
                r.cancelled.to_string(),
                format!("{:.0} %", r.success_rate * 100.0),
                r.avg_tokens.to_string(),
                money(r.cost_usd),
                money(r.cost_per_success_usd),
            ]);
        }
        render_table(&table)
    }

    /// The report as JSON (the `--json` output).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }
}

fn money(v: Option<f64>) -> String {
    match v {
        Some(v) => format!("${v:.4}"),
        None => "—".to_string(),
    }
}

/// Left-align text columns (profile, agent, model) and right-align the numbers.
fn render_table(rows: &[Vec<String>]) -> String {
    let cols = rows.first().map_or(0, Vec::len);
    let mut widths = vec![0usize; cols];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let right = [
        false, false, false, true, true, true, true, true, true, true, true,
    ];
    let mut out = String::new();
    for (ri, row) in rows.iter().enumerate() {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            let pad = widths[i].saturating_sub(cell.chars().count());
            if right.get(i).copied().unwrap_or(false) {
                out.push_str(&" ".repeat(pad));
                out.push_str(cell);
            } else {
                out.push_str(cell);
                out.push_str(&" ".repeat(pad));
            }
        }
        out.push('\n');
        if ri == 0 {
            for (i, w) in widths.iter().enumerate() {
                if i > 0 {
                    out.push_str("  ");
                }
                out.push_str(&"-".repeat(*w));
            }
            out.push('\n');
        }
    }
    out
}

/// `selachi-agent stats [--days N] [--json]`: prints the report. Returns the process exit code.
pub fn stats_cli(args: &[String]) -> i32 {
    let mut days = DEFAULT_DAYS;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--days" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("falta el valor de --days (número de días)");
                    return 2;
                };
                match v.parse::<u32>() {
                    Ok(0) | Err(_) => {
                        eprintln!("--days necesita un número de días mayor que 0, no `{v}`");
                        return 2;
                    }
                    Ok(n) => days = n,
                }
            }
            "-h" | "--help" => {
                println!("uso: selachi-agent stats [--days N] [--json]");
                println!("  --days N   ventana en días (por defecto {DEFAULT_DAYS})");
                println!("  --json     salida JSON");
                return 0;
            }
            other => {
                eprintln!("argumento no reconocido: `{other}`");
                eprintln!("uso: selachi-agent stats [--days N] [--json]");
                return 2;
            }
        }
        i += 1;
    }
    let data_dir = match store::paths::app_data_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("no se encuentra la carpeta de datos de Selachi: {e}");
            return 1;
        }
    };
    let report = collect(&data_dir, days, chat_core::now_ms());
    if json {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.to_text());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::{CostOut, DiffStat, RunResult, UsageOut};

    fn record(id: &str, profile: Option<&str>, status: RunStatus, tokens: u64) -> RunRecord {
        let mut result = RunResult::empty(status);
        result.usage = UsageOut::new(tokens, 0, 0, 0);
        result.cost = CostOut {
            usd: 0.5,
            exact: true,
            source: "reported".into(),
        };
        result.diff_stat = DiffStat::default();
        RunRecord {
            run_id: id.into(),
            thread_id: id.parse().unwrap(),
            agent: "codex".into(),
            model: Some("gpt-x".into()),
            permission: "read-only".into(),
            cwd: "C:/p".into(),
            project_root: "C:/p".into(),
            worktree_path: None,
            checkpoint_id: None,
            prompt: "p".into(),
            parent_thread_id: None,
            depth: 1,
            started_ms: chat_core::now_ms() - 1_000,
            finished_ms: Some(chat_core::now_ms()),
            status,
            runner_pid: 1,
            runner_start_ms: None,
            deadline_ms: chat_core::now_ms() + 1_000,
            result: Some(result),
            applied_ms: None,
            profile: profile.map(str::to_string),
            final_prompt: None,
            limits: None,
            launcher: None,
            effort: None,
            output_format: None,
            context_files: Vec::new(),
            continued_from: None,
        }
    }

    #[test]
    fn stats_aggregate_by_profile_agent_and_model() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::new(dir.path());
        reg.save(&record("1", Some("Revisor"), RunStatus::Done, 100))
            .unwrap();
        reg.save(&record("2", Some("Revisor"), RunStatus::Error, 300))
            .unwrap();
        reg.save(&record("3", None, RunStatus::Cancelled, 50))
            .unwrap();
        reg.save(&record("4", None, RunStatus::Done, 50)).unwrap();
        let report = collect(dir.path(), 30, chat_core::now_ms());
        assert_eq!(report.runs, 4);
        assert_eq!(report.rows.len(), 2);
        let with_profile = report.rows.iter().find(|r| r.profile == "Revisor").unwrap();
        assert_eq!(
            (with_profile.runs, with_profile.ok, with_profile.error),
            (2, 1, 1)
        );
        assert!((with_profile.success_rate - 0.5).abs() < 1e-9);
        assert_eq!(with_profile.avg_tokens, 200);
        assert_eq!(with_profile.cost_usd, Some(1.0));
        assert_eq!(with_profile.cost_per_success_usd, Some(1.0));
        let no_profile = report
            .rows
            .iter()
            .find(|r| r.profile == NO_PROFILE)
            .unwrap();
        assert_eq!(
            (no_profile.runs, no_profile.ok, no_profile.cancelled),
            (2, 1, 1)
        );
        assert!((no_profile.success_rate - 0.5).abs() < 1e-9);
        // the text table names every group
        let text = report.to_text();
        assert!(
            text.contains("Revisor") && text.contains(NO_PROFILE),
            "{text}"
        );
        assert!(
            text.contains("Perfil") && text.contains("$/éxito"),
            "{text}"
        );
        // and the JSON parses back
        let back: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
        assert_eq!(back["runs"], 4);
        assert_eq!(back["rows"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn stats_ignore_runs_outside_the_window_and_empty_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = record("7", None, RunStatus::Done, 10);
        old.started_ms = chat_core::now_ms() - 40 * DAY_MS;
        Registry::new(dir.path()).save(&old).unwrap();
        let report = collect(dir.path(), 30, chat_core::now_ms());
        assert_eq!(report.runs, 0);
        assert!(report.rows.is_empty());
        assert!(report.to_text().contains("Sin corridas"));
        // the same record inside a wider window counts
        let wide = collect(dir.path(), 60, chat_core::now_ms());
        assert_eq!(wide.runs, 1);
    }

    #[test]
    fn stats_estimate_cost_when_the_record_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut rec = record("8", None, RunStatus::Done, 1_000_000);
        let result = rec.result.as_mut().unwrap();
        result.cost = CostOut::default();
        // a model the embedded table prices for Claude
        rec.agent = "claude".into();
        rec.model = Some("claude-opus-5-5".into());
        let tokens = 1_000_000u64;
        result.usage = UsageOut::new(tokens, 0, 0, 0);
        Registry::new(dir.path()).save(&rec).unwrap();
        let report = collect(dir.path(), 30, chat_core::now_ms());
        let row = &report.rows[0];
        // 1M input tokens priced by the table, never zero
        assert!(row.cost_usd.is_some_and(|c| c > 0.0), "{row:?}");
        assert!(row.cost_per_success_usd.is_some_and(|c| c > 0.0));
    }
}
