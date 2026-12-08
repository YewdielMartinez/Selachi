use std::path::PathBuf;
use std::time::Instant;

use chat_core::{ApprovalDecision as ChatDecision, PolicyDenial, ThreadRuntime};

use crate::approval_policy::{ApprovalMode, Gate, OwnedScope};
use crate::approvals::{ApprovalRequest, Decision, PROTOCOL_VERSION};
use crate::events::{ApprovalOutcome, Recorder};
use crate::output::cap_chars;
use crate::policy::{Caller, Permission};
use crate::registry::RunRecord;
use crate::turns::Denial;

use super::{redacted, RunRequest};

use super::Harness;

impl Harness {
    /// Reads the driver's refusals so far (events log + the list the agent is told about).
    pub(super) fn note_denials(rt: &ThreadRuntime, ctx: &mut ApprovalCtx, rec: &mut Recorder) {
        let (total, kept) = rt.with_state(|s| (s.policy_denied_total, s.policy_denials.clone()));
        Self::log_denials(total, &kept, ctx, rec);
    }

    /// Records the refusals the driver made on its own that the events log has not seen yet.
    pub(super) fn log_denials(total: u32, kept: &[PolicyDenial], ctx: &mut ApprovalCtx, rec: &mut Recorder) {
        if total <= ctx.denials_logged {
            return;
        }
        let new = (total - ctx.denials_logged) as usize;
        let skip = kept.len().saturating_sub(new);
        for d in &kept[skip..] {
            let outcome = if d.blocked {
                ApprovalOutcome::Blocked
            } else {
                ApprovalOutcome::Denied
            };
            rec.approval(&d.command, outcome, &ctx.mode.to_string(), Some(&d.reason));
            ctx.turn_denials.push(Denial {
                command: redacted(&d.command),
                reason: redacted(&d.reason),
            });
        }
        ctx.denials_logged = total;
    }

    /// Persists what changed while the run is in flight (the map inspector reads the record).
    fn save_progress(&self, record: &RunRecord) {
        if let Err(e) = self.registry.save(record) {
            log::warn!("agent_harness: cannot update the run record: {e}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn answer_approval(
        &self,
        rt: &ThreadRuntime,
        record: &mut RunRecord,
        ctx: &mut ApprovalCtx,
        rec: &mut Recorder,
        request_id: &str,
        tool: &str,
        detail: &str,
        deadline: Instant,
        notes: &mut Vec<String>,
    ) {
        let shell = crate::approval_policy::shell_command(tool, detail);
        let shown = shell.clone().unwrap_or_else(|| format!("{tool}: {detail}"));
        let mode_when_asked = ctx.mode.to_string();
        // The hard blocklist first, in every mode; then the mode decides between answering on its
        // own and sending the request to a Selachi window.
        match ctx.scope.gate(ctx.mode, &ctx.allowed, tool, detail) {
            Gate::Block(reason) => {
                notes.push(format!(
                    "approval denied for {}: blocked without asking, {reason}",
                    cap_chars(&redacted(tool), 100)
                ));
                rec.approval(
                    &shown,
                    ApprovalOutcome::Blocked,
                    &mode_when_asked,
                    Some(&reason),
                );
                if let Some(l) = record.limits.as_mut() {
                    l.blocked = l.blocked.saturating_add(1);
                }
                ctx.refused += 1;
                ctx.last_refused = Some(redacted(&shown));
                ctx.turn_denials.push(Denial {
                    command: redacted(&shown),
                    reason: redacted(&reason),
                });
                self.save_progress(record);
                if let Err(e) = rt.approve(request_id, ChatDecision::Deny) {
                    notes.push(format!("could not deliver the approval answer: {e}"));
                }
                return;
            }
            Gate::Auto => {
                if let Some(l) = record.limits.as_mut() {
                    l.note_auto_approved(&redacted(&shown));
                }
                rec.approval(&shown, ApprovalOutcome::Auto, &mode_when_asked, None);
                self.save_progress(record);
                if let Err(e) = rt.approve(request_id, ChatDecision::Allow) {
                    notes.push(format!("could not deliver the approval answer: {e}"));
                }
                return;
            }
            Gate::Ask => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now()).as_secs();
        let wait = self.cfg.approval_timeout_secs.min(remaining.max(1));
        let req = ApprovalRequest {
            v: PROTOCOL_VERSION,
            // Agents number their requests per session (ACP ids start at 0/1), so two runs asking
            // at once sent the same id and Selachi's queue treated the second as a retry of the
            // first, denying it ("superseded"). Scope the wire id by run.
            request_id: format!("run{}:{request_id}", record.run_id),
            run_id: record.run_id.clone(),
            thread_id: record.thread_id,
            parent_thread_id: record.parent_thread_id,
            agent: record.agent.clone(),
            // Agents put whole shell commands in the title; Selachi refuses titles over 256 bytes
            // (100 chars + the truncation note stays under it even with multi-byte text).
            // Keep a short title and move the full command to the detail.
            tool: cap_chars(&redacted(tool), 100),
            detail: if tool.chars().count() > 100 {
                cap_chars(&format!("{}\n\n{}", redacted(tool), redacted(detail)), 4000)
            } else {
                cap_chars(&redacted(detail), 4000)
            },
            permission: record.permission.clone(),
            depth: record.depth,
            timeout_secs: wait,
        };
        let verdict = self.broker.decide(&req);
        let chat = match verdict.decision {
            Decision::Allow => ChatDecision::Allow,
            Decision::Deny => ChatDecision::Deny,
            Decision::Always => ChatDecision::Always,
            // allowed now; the rest of the run is approved by the harness (see below)
            Decision::AlwaysRun | Decision::AlwaysProfile => ChatDecision::Allow,
        };
        let outcome = match verdict.decision {
            Decision::Allow | Decision::Always => ApprovalOutcome::Allowed,
            Decision::Deny => ApprovalOutcome::Denied,
            Decision::AlwaysRun => ApprovalOutcome::AlwaysRun,
            Decision::AlwaysProfile => ApprovalOutcome::AlwaysProfile,
        };
        let mut event_reason = verdict.reason.clone();
        if verdict.decision == Decision::AlwaysRun && ctx.mode != ApprovalMode::Auto {
            ctx.mode = ApprovalMode::Auto;
            if let Some(l) = record.limits.as_mut() {
                l.approvals = ApprovalMode::Auto.to_string();
            }
            self.save_progress(record);
            notes.push(
                "the user chose \"don't ask again in this run\" in Selachi: the rest of the run is approved automatically (the blocklist still applies)"
                    .to_string(),
            );
        }
        if verdict.decision == Decision::AlwaysProfile {
            let note = self.remember_in_profile(ctx, record, shell.as_deref());
            event_reason = Some(note.clone());
            notes.push(note);
        }
        match verdict.decision {
            Decision::Deny => notes.push(format!(
                "approval denied for {}: {}",
                req.tool,
                verdict
                    .reason
                    .as_deref()
                    .unwrap_or("denied by the user in Selachi")
            )),
            _ => notes.push(format!(
                "approval for {} was granted from Selachi",
                req.tool
            )),
        }
        if outcome == ApprovalOutcome::Denied {
            ctx.refused += 1;
            ctx.last_refused = Some(redacted(&shown));
            if event_reason.is_none() {
                event_reason = Some("denied by the user in Selachi".into());
            }
            ctx.turn_denials.push(Denial {
                command: redacted(&shown),
                reason: verdict
                    .reason
                    .as_deref()
                    .map(redacted)
                    .unwrap_or_else(|| "el usuario lo rechazó en Selachi".to_string()),
            });
        }
        rec.approval(&shown, outcome, &mode_when_asked, event_reason.as_deref());
        if let Err(e) = rt.approve(request_id, chat) {
            notes.push(format!("could not deliver the approval answer: {e}"));
        }
    }

    /// `always_profile`: save the command's pattern in the run's profile and let the rest of the run
    /// use it. Returns the sentence for the run's notes (what happened, or why it was only a single
    /// allow).
    fn remember_in_profile(
        &self,
        ctx: &mut ApprovalCtx,
        record: &mut RunRecord,
        command: Option<&str>,
    ) -> String {
        const SINGLE: &str = "allowed this once";
        let (Some(path), Some(scope)) = (ctx.profile_path.clone(), ctx.profile_scope) else {
            return format!(
                "the user chose \"always allow in this profile\" but this run has no profile, so it was {SINGLE}; use a profile (`--profile`) to keep such permissions"
            );
        };
        let Some(command) = command else {
            return format!(
                "the user chose \"always allow in this profile\" but the request is not a shell command, so it was {SINGLE}"
            );
        };
        let pattern = match crate::always_profile::normalize_pattern(command, &ctx.scope) {
            Ok(p) => p,
            Err(why) => {
                return format!(
                    "the user chose \"always allow in this profile\" but a pattern for `{}` cannot be saved ({why}), so it was {SINGLE}",
                    cap_chars(&redacted(command), 80)
                )
            }
        };
        let saved = match crate::always_profile::add_to_profile(&path, scope, &pattern) {
            Ok(crate::always_profile::Added::Added) => "added to",
            Ok(crate::always_profile::Added::AlreadyThere) => "was already in",
            Err(e) => {
                return format!(
                    "the user chose \"always allow in this profile\" but the profile could not be updated ({e}), so it was {SINGLE}"
                )
            }
        };
        if !ctx.allowed.iter().any(|a| a.eq_ignore_ascii_case(&pattern)) {
            ctx.allowed.push(pattern.clone());
        }
        if ctx.mode < ApprovalMode::Allowlist {
            ctx.mode = ApprovalMode::Allowlist;
        }
        if let Some(l) = record.limits.as_mut() {
            l.approvals = ctx.mode.to_string();
            l.allowed_commands = ctx.allowed.clone();
        }
        self.save_progress(record);
        format!(
            "the user chose \"always allow in this profile\": `{pattern}` {saved} allowed_commands of {}; matching commands are approved without asking from now on (the blocklist still applies)",
            store::paths::clean_display(&path.to_string_lossy())
        )
    }
}

pub(super) struct ApprovalCtx {
    /// Current mode (the effective one, or `auto` after "no volver a preguntar").
    pub(super) mode: ApprovalMode,
    pub(super) allowed: Vec<String>,
    pub(super) scope: OwnedScope,
    /// The run's profile file and where it lives (for `always_profile`).
    pub(super) profile_path: Option<PathBuf>,
    pub(super) profile_scope: Option<crate::profiles::Scope>,
    /// Refusals of the driver (read-only mode, credentials) already written to the events log.
    pub(super) denials_logged: u32,
    /// Requests the harness itself refused (blocklist) or the user denied in Selachi.
    pub(super) refused: u32,
    pub(super) last_refused: Option<String>,
    /// Requests refused during the current turn (what the agent is told if it ends the turn early).
    pub(super) turn_denials: Vec<Denial>,
}

impl ApprovalCtx {
    /// A new turn starts: the driver's refusal counters restart with it.
    pub(super) fn begin_turn(&mut self) {
        self.denials_logged = 0;
        self.turn_denials.clear();
    }
}

pub(super) struct EmptyAnswer<'a> {
    pub(super) denied: u32,
    pub(super) last_denied: Option<&'a PolicyDenial>,
    pub(super) refused: u32,
    pub(super) last_refused: Option<&'a str>,
    pub(super) stop_reason: Option<&'a str>,
    pub(super) permission: Permission,
    pub(super) thread_id: i64,
}

fn short_cmd(c: &str) -> String {
    let one: String = c.split_whitespace().collect::<Vec<_>>().join(" ");
    cap_chars(&redacted(&one), 160)
        .replace("\n[...truncated; see the thread for the full answer]", "…")
}

pub(super) fn denied_note(n: u32, last: &PolicyDenial) -> String {
    let who = if n == 1 {
        "1 comando fue denegado".to_string()
    } else {
        format!("{n} comandos fueron denegados")
    };
    format!(
        "{who} automáticamente, sin preguntar; el último: `{}` ({})",
        short_cmd(&last.command),
        redacted(&last.reason)
    )
}

pub(super) fn empty_answer_error(e: &EmptyAnswer<'_>) -> String {
    let mut s = String::from("El agente terminó el turno sin ninguna respuesta.");
    if let (true, Some(last)) = (e.denied > 0, e.last_denied) {
        s.push(' ');
        s.push_str(&denied_note(e.denied, last));
        s.push('.');
    }
    if e.refused > 0 {
        s.push_str(&format!(
            " {} petición(es) fueron rechazadas por la lista de bloqueo o por el usuario en Selachi{}.",
            e.refused,
            e.last_refused
                .map(|l| format!(" (la última: `{}`)", short_cmd(l)))
                .unwrap_or_default()
        ));
    }
    if let Some(sr) = e.stop_reason {
        s.push_str(&format!(" Motivo de parada del agente: `{sr}`."));
    }
    if e.denied > 0 && e.permission == Permission::ReadOnly {
        s.push_str(" Cómo arreglarlo: en solo lectura solo se ejecutan comandos de consulta (listar, leer, buscar, git log/diff/status); \
            relanza con permission=ask o accept_edits (si la sesión que llama lo permite; un perfil también puede subirlo) o pide una tarea que no necesite ejecutar comandos.");
    } else if e.refused > 0 {
        s.push_str(" Cómo arreglarlo: revisa el modo de aprobación (approvals = ask | allowlist | auto, `allowed_commands` del perfil) y responde las peticiones en la cola de atención de Selachi.");
    } else if e.denied == 0 {
        s.push_str(&format!(
            " Puede que el modelo no pudiera responder (límite de uso, sesión del agente caída o un error que no llegó): abre el hilo {} en Selachi para ver qué ocurrió.",
            e.thread_id
        ));
    }
    s
}

pub(super) fn permission_reason(
    req: &RunRequest,
    prep: &crate::profiles::prepare::Prepared,
    caller: &Caller,
    parent_lowered: Option<&str>,
) -> String {
    if let Some(why) = parent_lowered {
        if prep.permission == caller.permission {
            return why.to_string();
        }
    }
    if let Some(p) = &prep.profile {
        return format!("lo fija el perfil «{p}» (nunca por encima de la sesión que llama ni de [delegation] max_permission)");
    }
    if !req.permission_explicit {
        return "valor por defecto de run_agent; pide permission=ask o accept_edits para más, si la sesión que llama lo permite".to_string();
    }
    if caller.permission == Permission::ReadOnly && prep.permission == Permission::ReadOnly {
        return "pedido; además la sesión que llama tiene permiso de solo lectura, el máximo para sus delegaciones".to_string();
    }
    "pedido por el llamador (como máximo el permiso de la sesión que llama y [delegation] max_permission)".to_string()
}
