use std::path::Path;
use std::time::Duration;

use crate::mcp::runs::Spec;
use crate::output::cap_chars;
use crate::policy::Permission;
use crate::run::RunRequest;

use crate::teams::record::{Phase, RoleEntry};
use crate::teams::Team;
use super::{
    plan_entries, ResolvedTeam, Role, RoleRunner, TeamRequest, MAX_DIFF_CHARS, MAX_REPORT_CHARS,
};

// ---------------------------------------------------------------------------
// Pure pieces: prompts, specs, budgets
// ---------------------------------------------------------------------------

fn or_default(s: &str, default: &'static str) -> String {
    if s.trim().is_empty() {
        default.to_string()
    } else {
        s.trim().to_string()
    }
}

/// A duration in words: «20 minutos», «90 segundos», «2 min 30 s».
fn duration_words(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} minutos", secs / 60)
    } else if secs > 60 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else {
        format!("{secs} segundos")
    }
}

/// The short block a prompt gets with the limits the harness enforces for that run. Empty when
/// neither value is known (the lines that are unknown are left out; the hard limits stay as backstops).
fn limits_block(timeout: Option<Duration>, budget_tokens: Option<u64>) -> String {
    if timeout.is_none() && budget_tokens.is_none() {
        return String::new();
    }
    let mut s = String::from("\n## Límites de esta ejecución\n");
    if let Some(t) = timeout {
        s.push_str(&format!("- Tiempo máximo: {}.\n", duration_words(t)));
    }
    if let Some(b) = budget_tokens {
        s.push_str(&format!("- Presupuesto de tokens: {b}.\n"));
    }
    s.push_str(
        "Usa los recursos que la tarea necesite; si el tiempo se acaba, deja el trabajo en un estado \
         coherente y di qué falta.\n",
    );
    s
}

/// The prompt a role gets: its role and focus, how to report, the task, the limits this run enforces
/// and `extra` (what a reviewer reviews, what the synthesis merges). `budget_tokens` is what
/// [`allocate_budget`] gave the role, when the team has a budget.
pub fn role_prompt(
    team: &Team,
    role: &Role,
    task: &str,
    extra: Option<&str>,
    budget_tokens: Option<u64>,
) -> String {
    let mut s = format!(
        "Eres «{}» en el equipo «{}». Respondes desde tu rol; otros roles cubren el resto.\n\n## Tu rol\n{}\n\n## Formato del informe\n{}\n\n## Tarea\n{}\n",
        role.label,
        team.name,
        role.focus.trim(),
        or_default(
            &role.output,
            "Un informe claro en Markdown: hallazgos o cambios, archivos afectados y siguientes pasos."
        ),
        task.trim()
    );
    s.push_str(&limits_block(role.timeout, budget_tokens));
    if let Some(x) = extra.map(str::trim).filter(|x| !x.is_empty()) {
        s.push('\n');
        s.push_str(x);
        s.push('\n');
    }
    s
}

/// What a reviewer reviews: the executor's report and its diff.
pub fn review_extra(
    executor: &RoleEntry,
    diff: Option<&str>,
    diff_problem: Option<&str>,
    worktree: Option<&str>,
) -> String {
    let mut s = format!("## Cambio que revisas (hecho por «{}»)\n", executor.label);
    if let Some(w) = worktree {
        s.push_str(&format!("Worktree con el cambio: {w}\n"));
    }
    if !executor.files_changed.is_empty() {
        s.push_str(&format!(
            "Archivos cambiados: {}\n",
            executor.files_changed.join(", ")
        ));
    }
    if let Some(r) = executor.summary.as_deref().filter(|r| !r.trim().is_empty()) {
        s.push_str(&format!(
            "\n### Informe del ejecutor\n{}\n",
            cap_chars(r.trim(), MAX_REPORT_CHARS)
        ));
    }
    match (diff, diff_problem) {
        (Some(d), _) if !d.trim().is_empty() => {
            let shown = cap_chars(&store::redact(d).text, MAX_DIFF_CHARS);
            s.push_str(&format!("\n### Diff\n```diff\n{}\n```\n", shown.trim_end()));
        }
        (_, Some(p)) => s.push_str(&format!("\n(No hay diff disponible: {p}.)\n")),
        _ => s.push_str("\n(El ejecutor no dejó cambios en el diff.)\n"),
    }
    s.push_str(
        "\nRevisa este cambio desde tu rol; el ejecutor ya lo hizo, así que informa de lo que \
         encuentres en vez de reescribirlo.\n",
    );
    s
}

/// The reports a synthesis merges: `(label, state, report or reason)`.
pub fn synthesis_prompt(team_name: &str, task: &str, entries: &[&RoleEntry]) -> String {
    let mut s = format!(
        "Junta en un solo informe lo que dijeron los roles del equipo «{team_name}» sobre esta tarea.\n\n## Tarea original\n{}\n\n## Informes de los roles\n",
        task.trim()
    );
    let mut missing: Vec<String> = Vec::new();
    for e in entries {
        if e.state.is_ok() && e.summary.as_deref().is_some_and(|x| !x.trim().is_empty()) {
            s.push_str(&format!(
                "\n### {} ({})\n{}\n",
                e.label,
                e.phase.as_str(),
                cap_chars(e.summary.as_deref().unwrap_or("").trim(), MAX_REPORT_CHARS)
            ));
            if !e.files_changed.is_empty() {
                s.push_str(&format!(
                    "Archivos cambiados: {}\n",
                    e.files_changed.join(", ")
                ));
            }
        } else {
            missing.push(format!(
                "{} ({}{})",
                e.label,
                e.state.as_str(),
                e.reason
                    .as_deref()
                    .map(|r| format!(": {}", cap_chars(r, 200)))
                    .unwrap_or_default()
            ));
        }
    }
    if !missing.is_empty() {
        s.push_str(&format!("\n## Roles sin informe\n{}\n", missing.join("\n")));
    }
    s.push_str(
        "\n## Qué entregar\n\
1. **Conflictos**: dónde los informes se contradicen o se pisan, quién dice qué y qué postura es la más sólida.\n\
2. **Prioridades**: los hallazgos sin duplicados, ordenados por severidad e impacto.\n\
3. **Qué aplicar**: la lista concreta y ordenada de cambios a hacer, y lo que se descarta y por qué.\n\
Cada hallazgo debe venir de un informe; no añadas ninguno que ningún rol haya reportado.",
    );
    s
}

/// The tokens a role may use, or `Err` when the team's budget is spent. `used` are the tokens of the
/// roles that finished, `reserved` the caps of the ones running, `planned` how many roles will run.
pub fn allocate_budget(
    team_budget: Option<u64>,
    used: u64,
    reserved: u64,
    planned: usize,
    role_budget: Option<u64>,
) -> Result<Option<u64>, String> {
    let Some(total) = team_budget else {
        return Ok(role_budget);
    };
    let available = total.saturating_sub(used.saturating_add(reserved));
    if available == 0 {
        return Err(format!(
            "the team's token budget is spent ({used} of {total} billable tokens used{})",
            if reserved > 0 {
                format!(", {reserved} reserved by roles still running")
            } else {
                String::new()
            }
        ));
    }
    let share = total.div_ceil(planned.max(1) as u64);
    Ok(Some(role_budget.unwrap_or(share).min(available)))
}

/// The run of one role as a [`Spec`].
pub struct SpecInput<'a> {
    pub team: &'a Team,
    pub role: &'a Role,
    pub prompt: String,
    pub cwd: &'a Path,
    pub cap: Permission,
    /// The permission the role's profile asks for (when it has one that exists).
    pub profile_permission: Option<Permission>,
    pub budget_tokens: Option<u64>,
}

/// The effective permission of a role: its own, else its profile's, else read-only, never above `cap`.
pub fn role_permission(
    role: &Role,
    profile_permission: Option<Permission>,
    cap: Permission,
) -> Permission {
    role.permission
        .or(profile_permission)
        .unwrap_or(Permission::ReadOnly)
        .min(cap)
}

/// A role that can change files (it needs its own worktree).
pub fn is_editing(role: &Role, profile_permission: Option<Permission>, cap: Permission) -> bool {
    role_permission(role, profile_permission, cap) >= Permission::Ask
}

pub fn role_spec(i: &SpecInput<'_>) -> Spec {
    let perm = role_permission(i.role, i.profile_permission, i.cap);
    let permission = match (i.role.permission, &i.role.profile) {
        // its own permission, never above the caller's
        (Some(p), _) => Some(p.min(i.cap).as_str().to_string()),
        // the profile's applies (the run lowers it to the caller's)
        (None, Some(_)) => None,
        (None, None) => Some(Permission::ReadOnly.as_str().to_string()),
    };
    Spec {
        agent: i.role.agent.clone(),
        profile: i.role.profile.clone(),
        prompt: i.prompt.clone(),
        cwd: i.cwd.to_path_buf(),
        model: i.role.model.clone(),
        effort: i.role.effort.clone(),
        wait_for_background: None,
        permission,
        // an editing role always works in its own worktree: two roles never write the same tree
        worktree: perm >= Permission::Ask,
        timeout_s: i.role.timeout.map(|d| d.as_secs()),
        budget_tokens: match (i.role.budget_tokens, i.budget_tokens) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        },
        approvals: i.role.approvals,
        allowed_commands: i.role.allowed_commands.clone(),
        background: false,
        continue_from: None,
        cancel_previous: false,
    }
}

/// A [`Spec`] as the request the harness prepares (the editor's dry run, `team dry-run`).
pub fn spec_to_request(spec: &Spec) -> RunRequest {
    let mut req = RunRequest::new(
        spec.agent.clone().unwrap_or_default(),
        spec.prompt.clone(),
        spec.cwd.clone(),
    );
    req.profile = spec.profile.clone();
    req.model = spec.model.clone();
    req.effort = spec.effort.clone();
    if let Some(p) = spec.permission.as_deref().and_then(Permission::parse) {
        req.permission = p;
        req.permission_explicit = true;
    }
    req.worktree = spec.worktree;
    req.timeout = spec.timeout_s.map(Duration::from_secs);
    req.budget_tokens = spec.budget_tokens;
    req.approvals = spec.approvals;
    req.allowed_commands = spec.allowed_commands.clone();
    req
}

/// Everything `team dry-run` and the editor's dry run show without running anything: the spec of each
/// role (review reviewers and the synthesis get a placeholder where the executor's diff and the
/// reports will go).
pub fn dry_specs(
    runner: &dyn RoleRunner,
    team: &ResolvedTeam,
    req: &TeamRequest,
) -> Vec<(RoleEntry, Spec)> {
    let cap = runner.caller_cap();
    let entries = plan_entries(team);
    let planned = entries.len();
    let budget = match (team.team.budget_tokens, req.budget_tokens) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    entries
        .into_iter()
        .filter_map(|mut e| {
            let role = team
                .roles
                .iter()
                .chain(team.synthesizer.iter())
                .find(|r| r.name == e.role)?;
            let extra = match e.phase {
                Phase::Review => Some(
                    "## Cambio que revisas\n(aquí irán el informe del ejecutor y su diff cuando termine)".to_string(),
                ),
                Phase::Synthesis => Some(
                    "## Informes de los roles\n(aquí irán los informes de los demás roles cuando terminen)".to_string(),
                ),
                _ => None,
            };
            let profile_permission = role
                .profile
                .as_deref()
                .and_then(|p| runner.profile_permission(&req.cwd, p));
            let role_budget = allocate_budget(budget, 0, 0, planned, role.budget_tokens)
                .ok()
                .flatten();
            let spec = role_spec(&SpecInput {
                team: &team.team,
                role,
                prompt: role_prompt(&team.team, role, &req.task, extra.as_deref(), role_budget),
                cwd: &req.cwd,
                cap,
                profile_permission,
                budget_tokens: role_budget,
            });
            e.budget_tokens = spec.budget_tokens;
            e.permission = spec.permission.clone();
            e.agent = spec.agent.clone();
            Some((e, spec))
        })
        .collect()
}
