//! Handoff text for continuing a delegated run with another agent or model (EX1-B).
//!
//! Deterministic and local: built from the run record and its events log only (no LLM call). The
//! text is in Spanish and tells the next agent the original task, who ran it, how it ended, its last
//! message, the files it touched, the commands it ran (and which failed), the approvals that were
//! denied and what is left to do. [`build_handoff`] is what `selachi-agent continue` and the MCP
//! `run_agent` tool send before the caller's extra instruction.

use std::collections::HashSet;

use crate::events::{ApprovalOutcome, EventBody, EventToolKind, RunEvent};
use crate::output::{cap_chars, RunStatus};
use crate::registry::RunRecord;

/// Longest quoted last message (characters).
pub const MAX_LAST_MESSAGE_CHARS: usize = 2000;
/// Longest whole handoff (characters); `~12 KB` of UTF-8.
pub const MAX_HANDOFF_CHARS: usize = 12_000;
/// Most files listed.
pub const MAX_FILES: usize = 40;
/// Most recent commands listed.
pub const MAX_COMMANDS: usize = 12;
/// Most denied approvals listed.
pub const MAX_DENIALS: usize = 10;
/// Longest command shown in one line.
const MAX_COMMAND_CHARS: usize = 300;
/// Longest failed-command output snippet.
const MAX_TAIL_CHARS: usize = 300;

#[derive(Debug, Default, Clone)]
struct CommandRow {
    id: String,
    command: String,
    ended: bool,
    ok: bool,
    exit_code: Option<i64>,
    output_tail: String,
}

/// The state of a run in Spanish.
fn status_label(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "en curso",
        RunStatus::Done => "terminado",
        RunStatus::Error => "error",
        RunStatus::Cancelled => "cancelado",
        RunStatus::TimedOut => "agotó el tiempo máximo",
        RunStatus::BudgetExceeded => "agotó el presupuesto de tokens",
        RunStatus::Interrupted => "interrumpido (el proceso terminó sin cerrar la ejecución)",
        RunStatus::Refused => "rechazado por una regla antes de empezar",
    }
}

/// Everything the agent streamed (used when the record has no final summary).
fn streamed_text(events: &[RunEvent]) -> String {
    let mut out = String::new();
    for ev in events {
        if let EventBody::MessageDelta { text } = &ev.body {
            out.push_str(text);
        }
    }
    out
}

/// Files edited by the run, in order of first touch and without duplicates.
fn files_touched(rec: &RunRecord, events: &[RunEvent]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for ev in events {
        if let EventBody::FileEdit { path, .. } = &ev.body {
            if seen.insert(path.to_ascii_lowercase()) {
                out.push(path.clone());
            }
        }
    }
    // The git checkpoint knows every file the run changed, including the ones whose edit event was
    // never written (a truncated log, a driver that does not report edits).
    if let Some(result) = &rec.result {
        for path in &result.files_changed {
            if seen.insert(path.to_ascii_lowercase()) {
                out.push(path.clone());
            }
        }
    }
    out
}

fn command_rows(events: &[RunEvent]) -> Vec<CommandRow> {
    let mut rows: Vec<CommandRow> = Vec::new();
    for ev in events {
        match &ev.body {
            EventBody::ToolStart {
                id,
                kind: EventToolKind::Command,
                command: Some(command),
                ..
            } => rows.push(CommandRow {
                id: id.clone(),
                command: command.clone(),
                ..CommandRow::default()
            }),
            EventBody::ToolEnd {
                id,
                exit_code,
                output_tail,
                ok,
                ..
            } => {
                if let Some(row) = rows.iter_mut().rev().find(|r| r.id == *id) {
                    row.ended = true;
                    row.ok = *ok;
                    row.exit_code = *exit_code;
                    row.output_tail = output_tail.clone();
                }
            }
            _ => {}
        }
    }
    rows
}

fn denied_approvals(events: &[RunEvent]) -> Vec<(String, Option<String>)> {
    events
        .iter()
        .filter_map(|ev| match &ev.body {
            EventBody::Approval {
                request,
                decision: ApprovalOutcome::Denied | ApprovalOutcome::Blocked,
                reason,
                ..
            } => Some((request.clone(), reason.clone())),
            _ => None,
        })
        .collect()
}

fn quote(out: &mut String, text: &str, prefix: &str) {
    for line in text.trim().lines() {
        out.push_str(prefix);
        out.push_str(line);
        out.push('\n');
    }
}

/// The handoff prompt for running `rec`'s task again on another agent/model.
///
/// It is redacted with [`store::redact`] and capped at [`MAX_HANDOFF_CHARS`], so it is safe to send
/// as a prompt and fine to show in the UI. The same record and events always produce the same text.
pub fn build_handoff(rec: &RunRecord, events: &[RunEvent]) -> String {
    let mut out = String::new();

    out.push_str("Traspaso de ejecución\n\n");
    out.push_str("Tarea original:\n");
    if rec.prompt.trim().is_empty() {
        out.push_str("> (sin prompt guardado)\n");
    } else {
        quote(&mut out, &rec.prompt, "> ");
    }

    let model = rec
        .model
        .as_deref()
        .filter(|m| !m.is_empty())
        .map(|m| format!(" · {m}"))
        .unwrap_or_default();
    out.push_str(&format!(
        "\nAgente y modelo anterior: {}{model}\n",
        rec.agent
    ));

    out.push_str(&format!("\nEstado: {}\n", status_label(rec.status)));
    if let Some(reason) = rec
        .result
        .as_ref()
        .and_then(|r| r.reason.as_deref())
        .filter(|r| !r.trim().is_empty())
    {
        out.push_str("Motivo: ");
        out.push_str(&cap_chars(reason.trim(), MAX_LAST_MESSAGE_CHARS));
        out.push('\n');
    }

    let last_message = rec
        .result
        .as_ref()
        .map(|r| r.summary.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| streamed_text(events).trim().to_string());
    out.push_str("\nÚltimo mensaje del agente:\n");
    if last_message.is_empty() {
        out.push_str("- (no hay ningún mensaje registrado)\n");
    } else {
        quote(
            &mut out,
            &cap_chars(&last_message, MAX_LAST_MESSAGE_CHARS),
            "> ",
        );
    }

    let files = files_touched(rec, events);
    out.push_str("\nArchivos tocados:\n");
    if files.is_empty() {
        out.push_str("- ninguno todavía (o no se pudo detectar)\n");
    } else {
        for f in files.iter().take(MAX_FILES) {
            out.push_str("- ");
            out.push_str(f);
            out.push('\n');
        }
        if files.len() > MAX_FILES {
            out.push_str(&format!("- … y {} más\n", files.len() - MAX_FILES));
        }
    }

    let commands = command_rows(events);
    let shown: Vec<&CommandRow> = commands
        .iter()
        .rev()
        .take(MAX_COMMANDS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    out.push_str("\nÚltimos comandos ejecutados:\n");
    if shown.is_empty() {
        out.push_str("- ninguno\n");
    } else {
        for c in &shown {
            out.push_str("- `");
            out.push_str(&cap_chars(
                c.command.trim().replace(['\r', '\n'], " ").as_str(),
                MAX_COMMAND_CHARS,
            ));
            out.push('`');
            if !c.ended {
                out.push_str(" → sin resultado (seguía ejecutándose)");
            } else if c.ok {
                out.push_str(" → ok");
            } else {
                match c.exit_code {
                    Some(code) => out.push_str(&format!(" → FALLÓ (código {code})")),
                    None => out.push_str(" → FALLÓ"),
                }
                let tail = c.output_tail.trim();
                if !tail.is_empty() {
                    let one_line = tail.replace(['\r', '\n'], " ");
                    out.push_str(": ");
                    out.push_str(&cap_chars(one_line.trim(), MAX_TAIL_CHARS));
                }
            }
            out.push('\n');
        }
    }

    let denials = denied_approvals(events);
    out.push_str("\nAprobaciones denegadas:\n");
    if denials.is_empty() {
        out.push_str("- ninguna\n");
    } else {
        for (request, reason) in denials.iter().rev().take(MAX_DENIALS).rev() {
            out.push_str("- `");
            out.push_str(&cap_chars(request.trim(), MAX_COMMAND_CHARS));
            out.push('`');
            if let Some(reason) = reason.as_deref().filter(|r| !r.trim().is_empty()) {
                out.push_str(": ");
                out.push_str(&cap_chars(reason.trim(), MAX_TAIL_CHARS));
            }
            out.push('\n');
        }
    }

    out.push_str("\nEn qué se quedó:\n");
    match rec.status {
        RunStatus::Done => {
            out.push_str("- El agente terminó su turno; revisa su último mensaje y los archivos tocados antes de seguir.\n");
        }
        RunStatus::Running => {
            out.push_str("- La ejecución seguía en curso cuando se preparó este traspaso; puede haber trabajo a medias.\n");
        }
        RunStatus::Cancelled => {
            out.push_str(
                "- La ejecución se canceló antes de terminar; el trabajo puede estar a medias.\n",
            );
        }
        RunStatus::TimedOut => {
            out.push_str("- La ejecución se interrumpió al agotarse el tiempo; el trabajo puede estar a medias.\n");
        }
        RunStatus::BudgetExceeded => {
            out.push_str("- La ejecución se interrumpió al agotarse el presupuesto de tokens; el trabajo puede estar a medias.\n");
        }
        RunStatus::Interrupted => {
            out.push_str("- La ejecución quedó interrumpida sin cerrar; retoma desde el último paso que veas hecho.\n");
        }
        RunStatus::Error => {
            out.push_str("- La ejecución terminó con error; mira el motivo y los comandos fallidos de arriba.\n");
        }
        RunStatus::Refused => {
            out.push_str("- La ejecución no llegó a empezar (la rechazó una regla); el trabajo está entero por hacer.\n");
        }
    }
    let failed: Vec<&CommandRow> = commands.iter().filter(|c| c.ended && !c.ok).collect();
    if let Some(c) = failed.last() {
        out.push_str("- El último comando fallido fue `");
        out.push_str(&cap_chars(c.command.trim(), MAX_COMMAND_CHARS));
        out.push('`');
        if let Some(code) = c.exit_code {
            out.push_str(&format!(" (código {code})"));
        }
        out.push_str("; no lo repitas tal cual: primero corrige la causa.\n");
    }
    if let Some((request, _)) = denials.last() {
        out.push_str("- Se denegó `");
        out.push_str(&cap_chars(request.trim(), MAX_COMMAND_CHARS));
        out.push_str("`; no vuelvas a pedirlo del mismo modo.\n");
    }
    if !files.is_empty() {
        out.push_str(
            "- Comprueba el estado real con `git status` y `git diff` antes de tocar nada.\n",
        );
    }

    out.push_str("\nContinúa desde aquí; no repitas lo ya hecho.\n");

    let redacted = store::redact(&out).text;
    cap_chars(&redacted, MAX_HANDOFF_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{ApprovalOutcome, EventToolKind};
    use crate::output::{RunResult, UsageOut};

    fn record(status: RunStatus) -> RunRecord {
        let mut result = RunResult::empty(status);
        result.summary = "Terminé la primera parte: falta el test de `src/b.rs`.".into();
        result.reason = (status != RunStatus::Done).then(|| "se canceló a petición".to_string());
        result.files_changed = vec!["src/a.rs".into()];
        result.usage = UsageOut::new(10, 20, 0, 0);
        RunRecord {
            run_id: "7".into(),
            thread_id: 7,
            agent: "claude".into(),
            model: Some("haiku".into()),
            permission: "read-only".into(),
            cwd: "C:/p".into(),
            project_root: "C:/p".into(),
            worktree_path: None,
            checkpoint_id: None,
            prompt: "Arregla el parser y añade tests".into(),
            parent_thread_id: None,
            depth: 1,
            started_ms: 1,
            finished_ms: Some(2),
            status,
            runner_pid: 0,
            runner_start_ms: None,
            deadline_ms: 3,
            result: Some(result),
            applied_ms: None,
            profile: None,
            final_prompt: None,
            limits: None,
            launcher: None,
            effort: None,
            output_format: None,
            context_files: Vec::new(),
            continued_from: None,
        }
    }

    fn event(t: i64, body: EventBody) -> RunEvent {
        RunEvent::new(t, body)
    }

    #[test]
    fn handoff_is_spanish_deterministic_and_has_every_fact() {
        let rec = record(RunStatus::Done);
        let events = vec![
            event(
                1,
                EventBody::MessageDelta {
                    text: "Voy a ejecutar los tests. ".into(),
                },
            ),
            event(
                2,
                EventBody::ToolStart {
                    id: "c1".into(),
                    kind: EventToolKind::Command,
                    command: Some("cargo test -p parser".into()),
                    path: None,
                    title: None,
                },
            ),
            event(
                3,
                EventBody::ToolEnd {
                    id: "c1".into(),
                    exit_code: Some(101),
                    duration_ms: 90,
                    output_tail: "test result: FAILED. 2 passed; 1 failed".into(),
                    ok: false,
                },
            ),
            event(
                4,
                EventBody::FileEdit {
                    path: "src/b.rs".into(),
                    added: 3,
                    removed: 1,
                },
            ),
            event(
                5,
                EventBody::Approval {
                    request: "rm -rf C:/".into(),
                    decision: ApprovalOutcome::Blocked,
                    mode: "ask".into(),
                    reason: Some("comando peligroso".into()),
                },
            ),
        ];
        let text = build_handoff(&rec, &events);
        assert_eq!(text, build_handoff(&rec, &events), "deterministic");
        assert!(text.contains("Tarea original:\n> Arregla el parser"));
        assert!(text.contains("claude · haiku"));
        assert!(text.contains("Estado: terminado"));
        assert!(text.contains("Terminé la primera parte"));
        assert!(text.contains("- src/b.rs") && text.contains("- src/a.rs"));
        assert!(text.contains("cargo test -p parser"));
        assert!(text.contains("FALLÓ (código 101)"));
        assert!(text.contains("Aprobaciones denegadas:"));
        assert!(text.contains("rm -rf C:/"));
        assert!(text.contains("En qué se quedó:"));
        assert!(text.contains("Continúa desde aquí; no repitas lo ya hecho."));
    }

    #[test]
    fn handoff_caps_and_redacts() {
        let mut rec = record(RunStatus::Cancelled);
        rec.result.as_mut().unwrap().summary = "x".repeat(10_000);
        rec.prompt = "usa sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789".into();
        let text = build_handoff(&rec, &[]);
        assert!(!text.contains("abcdefghijklmnop"));
        assert!(text.chars().count() <= MAX_HANDOFF_CHARS + 1);
    }

    #[test]
    fn handoff_of_a_run_without_events_still_has_the_task_and_state() {
        let mut rec = record(RunStatus::Running);
        rec.result = None;
        let text = build_handoff(&rec, &[]);
        assert!(text.contains("Arregla el parser"));
        assert!(text.contains("Estado: en curso"));
        assert!(text.contains("- ninguno"));
        assert!(text.contains("En qué se quedó:"));
    }
}
