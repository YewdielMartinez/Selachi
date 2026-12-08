//! What the shell does for each `AgentMapEvent`: cancel, retry, continue, plans, apply and confirm.
//! Moved out of `agentmap.rs`.

use super::*;
use std::path::PathBuf;
use agent_harness::plan::{cli as plan_cli, record as plan_record};
use agent_harness::profiles::memory::{append_lessons, memory_path};
use agent_harness::{Confirmation, Harness, Registry};
use chat_core::ThreadId;
use gpui::Window;
use ui_agentmap::AgentMapEvent;
use ui_review::ReviewSource;
use crate::agentmap_host;
use crate::app_shell::delegation::data_dir;
use crate::hint::Hint;

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Events of the inspector
    // ------------------------------------------------------------------------------------

    pub(super) fn on_agentmap_event(
        &mut self,
        ev: AgentMapEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            AgentMapEvent::OpenThread(id) => self.open_chat_thread(id, window, cx),
            AgentMapEvent::OpenDiff(run_id) => self.agentmap_open_diff(run_id, window, cx),
            AgentMapEvent::Cancel(run_id) => self.agentmap_cancel(run_id, cx),
            AgentMapEvent::CancelTeam(team_run_id) => self.agentmap_cancel_team(team_run_id, cx),
            AgentMapEvent::Retry {
                run_id,
                agent,
                model,
            } => self.agentmap_retry(run_id, agent, model, cx),
            AgentMapEvent::Continue {
                run_id,
                agent,
                model,
            } => self.agentmap_continue(run_id, agent, model, cx),
            AgentMapEvent::OpenWorktree(path) => self.agentmap_open_worktree(path, cx),
            AgentMapEvent::ApplyChanges(run_id) => self.agentmap_plan_apply(run_id, cx),
            AgentMapEvent::DuplicateAsProfile(run_id) => {
                self.agentmap_duplicate(run_id, window, cx)
            }
            AgentMapEvent::StopExternal(pid) => self.agentmap_stop_external(pid, cx),
            AgentMapEvent::OpenInProcesses(pid) => self.agentmap_open_in_processes(pid, cx),
            AgentMapEvent::CopyCommand(command) => self.agentmap_copy_command(command, cx),
            AgentMapEvent::OpenLog(path) => self.agentmap_open_log(path, cx),
            AgentMapEvent::OpenInTab => self.agentmap_to_tab(window, cx),
            AgentMapEvent::DockRight => self.agentmap_to_dock(window, cx),
            AgentMapEvent::StartPlan(id) => self.agentmap_start_plan(id, cx),
            AgentMapEvent::CancelPlan(id) => self.agentmap_cancel_plan(id, cx),
            AgentMapEvent::ApplyPlan(id) => self.agentmap_apply_plan(id, cx),
            AgentMapEvent::OpenPlanFolder(id) => self.agentmap_open_plan_folder(id, cx),
            AgentMapEvent::AcceptLessons { plan_id, task_id } => {
                self.agentmap_accept_lessons(plan_id, task_id, cx)
            }
        }
    }

    /// "Ver diff": the review tab over the run's worktree, against the checkpoint taken before it
    /// started (what `selachi-agent diff` prints).
    fn agentmap_open_diff(&mut self, run_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx
            .background_executor()
            .spawn(async move { Registry::new(&dir).load(&run_id) });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await;
            this.update_in(cx, |shell, window, cx| match res {
                Ok(rec) => match rec.checkpoint_id {
                    Some(id) => shell.open_review_source(
                        ReviewSource::SinceCheckpoint { root: rec.cwd, id },
                        window,
                        cx,
                    ),
                    None => shell.show_hint(
                        Hint::text("Esta ejecución no tiene checkpoint (no corrió en un repositorio git): no hay diff"),
                        cx,
                    ),
                },
                Err(e) => shell.show_hint(Hint::text(format!("No se puede abrir el diff: {e}")), cx),
            })
            .ok();
        })
        .detach();
    }

    /// The user already confirmed in the inspector: write the cancel marker the runner watches.
    pub(in crate::app_shell) fn agentmap_cancel(&mut self, run_id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let id = run_id.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Registry::new(&dir).request_cancel(&id) });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Cancelación solicitada para la ejecución {run_id}"),
                Err(e) => format!("No se pudo cancelar: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// «Cancelar equipo»: the team's cancel marker; its coordinator cancels every running role and
    /// starts no other. Written off the UI thread.
    pub(super) fn agentmap_cancel_team(&mut self, team_run_id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let id = team_run_id.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Registry::new(&dir).request_team_cancel(&id) });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Cancelación solicitada para el equipo {team_run_id}"),
                Err(e) => format!("No se pudo cancelar el equipo: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// "Reintentar": the same task with the chosen agent / model in a new worktree. It is a new
    /// `selachi-agent` process (the engine of the CLI and the MCP server), so it behaves exactly like
    /// a delegation and shows up in the map by itself.
    fn agentmap_retry(
        &mut self,
        run_id: String,
        agent: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(dir), Ok(exe)) = (data_dir(), crate::cli::agent_exe()) else {
            return;
        };
        if !exe.is_file() {
            self.show_hint(
                Hint::text(format!(
                    "No se encontró {} junto a Selachi: reinstala para reintentar",
                    crate::cli::AGENT_EXE
                )),
                cx,
            );
            return;
        }
        let label = agent.clone();
        let job = cx.background_executor().spawn(async move {
            let rec = Registry::new(&dir).load(&run_id)?;
            let plan = agentmap_host::retry_plan(&rec, &agent, model.as_deref());
            agentmap_host::spawn_retry(&exe, &plan).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Reintentando con {label} en un worktree nuevo"),
                Err(e) => format!("No se pudo reintentar: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// "Continuar con otro agente": a new run takes over the finished one's task with a handoff
    /// (same directory, never more permission). The record is linked as its continuation.
    fn agentmap_continue(
        &mut self,
        run_id: String,
        agent: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(dir), Ok(exe)) = (data_dir(), crate::cli::agent_exe()) else {
            return;
        };
        if !exe.is_file() {
            self.show_hint(
                Hint::text(format!(
                    "No se encontró {} junto a Selachi: reinstala para continuar",
                    crate::cli::AGENT_EXE
                )),
                cx,
            );
            return;
        }
        let label = agent.clone();
        let job = cx.background_executor().spawn(async move {
            let rec = Registry::new(&dir).load(&run_id)?;
            let plan = agentmap_host::continue_plan(&rec, &agent, model.as_deref());
            agentmap_host::spawn_continue(&exe, &plan).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Continuando con {label}: recibirá el traspaso del anterior"),
                Err(e) => format!("No se pudo continuar: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// "Abrir worktree": the folder in the file manager.
    fn agentmap_open_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !path.is_dir() {
            self.show_hint(
                Hint::text("El worktree ya no existe (se borró o se limpió)"),
                cx,
            );
            return;
        }
        if let Err(e) = ui_viewer::reveal_in_explorer(&path, true) {
            self.show_hint(Hint::text(format!("No se pudo abrir la carpeta: {e}")), cx);
        }
    }

    /// "Duplicar como perfil": Ajustes -> Agentes -> Perfiles with a new profile seeded from the run.
    fn agentmap_duplicate(&mut self, run_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let Some(seed) = run_id
            .parse::<i64>()
            .ok()
            .and_then(|id| model.read(cx).profile_seed(&NodeKey::Thread(ThreadId(id))))
        else {
            self.show_hint(Hint::text("No se encontró esa ejecución en el mapa"), cx);
            return;
        };
        let profile = agentmap_host::profile_from_seed(&seed, &run_id);
        self.open_settings(window, cx);
        if let Some(settings) = self.settings_view() {
            settings.update(cx, |s, cx| s.new_profile_from(profile, cx));
        }
    }

    // ------------------------------------------------------------------------------------
    // Plans (the «Planes» board): plan records and `selachi-agent plan`, off the UI thread
    // ------------------------------------------------------------------------------------

    /// «Iniciar»: `selachi-agent plan start <id>` as its own process from the plan's project. The
    /// user is the top-level caller: the plan may edit (only in its own worktree), never apply.
    fn agentmap_start_plan(&mut self, id: String, cx: &mut Context<Self>) {
        let (Some(dir), Ok(exe)) = (data_dir(), crate::cli::agent_exe()) else {
            return;
        };
        if !exe.is_file() {
            self.show_hint(
                Hint::text(format!(
                    "No se encontró {} junto a Selachi: reinstala para iniciar planes",
                    crate::cli::AGENT_EXE
                )),
                cx,
            );
            return;
        }
        let label = id.clone();
        let job = cx.background_executor().spawn(async move {
            let rec = plan_record::load(&plan_record::plans_dir(&Registry::new(&dir)), &id)?;
            let start = agentmap_host::RetryPlan {
                args: vec!["plan".into(), "start".into(), id],
                env: vec![
                    ("SELACHI_PARENT_PERMISSION".into(), "accept-edits".into()),
                    ("SELACHI_DELEGATION_DEPTH".into(), "0".into()),
                ],
                stdin: String::new(),
                cwd: rec.project,
            };
            agentmap_host::spawn_retry(&exe, &start).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Plan {label} iniciado"),
                Err(e) => format!("No se pudo iniciar el plan: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// «Cancelar plan»: the plan's cancel marker; its coordinator cancels the running tasks.
    fn agentmap_cancel_plan(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let label = id.clone();
        let job = cx.background_executor().spawn(async move {
            plan_record::request_cancel(&plan_record::plans_dir(&Registry::new(&dir)), &id)
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Cancelación solicitada para el plan {label}"),
                Err(e) => format!("No se pudo cancelar el plan: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// «Aplicar»: the same preview + confirmation dialog as a run's changes.
    fn agentmap_apply_plan(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let h = Harness::builder().data_dir(dir).build()?;
            plan_cli::plan_apply(&h, &id).map(|(_, plan)| plan)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| match res {
                Ok(plan) => {
                    shell.prompts.apply = Some(ApplyPrompt {
                        view: agentmap_host::apply_view(&plan),
                        busy: false,
                        plan: true,
                    });
                    shell.refresh(cx);
                }
                Err(e) => {
                    shell.show_hint(Hint::text(format!("No se puede aplicar el plan: {e}")), cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// «Abrir carpeta»: the plan's worktree (its project when it never got one).
    fn agentmap_open_plan_folder(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            plan_record::load(&plan_record::plans_dir(&Registry::new(&dir)), &id)
                .map(|rec| rec.worktree.unwrap_or(rec.project))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| match res {
                Ok(path) => shell.agentmap_open_worktree(path, cx),
                Err(e) => shell.show_hint(Hint::text(format!("No se encontró el plan: {e}")), cx),
            })
            .ok();
        })
        .detach();
    }

    /// «Guardar lecciones»: the task's `## Lecciones` go to its profile's memory file in the
    /// project (`.selachi/memory/<perfil>.md`). Only ever on this click.
    fn agentmap_accept_lessons(
        &mut self,
        plan_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let rec = plan_record::load(&plan_record::plans_dir(&Registry::new(&dir)), &plan_id)?;
            let task = rec
                .task(&task_id)
                .ok_or_else(|| format!("el plan no tiene la tarea {task_id}"))?;
            let path = memory_path(&rec.project, &task.profile);
            let n =
                append_lessons(&path, &task.profile, &task.lessons).map_err(|e| e.to_string())?;
            Ok::<_, String>((n, task.profile.clone()))
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok((0, p)) => format!("La memoria de {p} ya tenía esas lecciones"),
                Ok((1, p)) => format!("1 lección guardada en la memoria de {p}"),
                Ok((n, p)) => format!("{n} lecciones guardadas en la memoria de {p}"),
                Err(e) => format!("No se pudieron guardar las lecciones: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------------------------------
    // Apply (preview + explicit confirmation, never silent)
    // ------------------------------------------------------------------------------------

    /// Computes what `apply` would do (read-only, off the UI thread) and asks.
    fn agentmap_plan_apply(&mut self, run_id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let h = Harness::builder().data_dir(dir).build()?;
            h.apply_plan(&run_id)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| match res {
                Ok(plan) => {
                    shell.prompts.apply = Some(ApplyPrompt {
                        view: agentmap_host::apply_view(&plan),
                        busy: false,
                        plan: false,
                    });
                    shell.refresh(cx);
                }
                Err(e) => shell.show_hint(
                    Hint::text(format!("No se pueden aplicar los cambios: {e}")),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// The user pressed "Aplicar cambios" in the dialog (the only way changes are applied from the UI).
    pub(super) fn confirm_apply(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &mut self.prompts.apply else {
            return;
        };
        if p.busy || !p.view.can_apply() {
            return;
        }
        p.busy = true;
        let run_id = p.view.run_id.clone();
        let is_plan = p.plan;
        let Some(dir) = data_dir() else {
            return;
        };
        self.refresh(cx);
        let job = cx.background_executor().spawn(async move {
            let h = Harness::builder().data_dir(dir).build()?;
            if is_plan {
                // Recomputed: the plan worktree may have changed since the dialog opened.
                let (rec, plan) = plan_cli::plan_apply(&h, &run_id)?;
                plan_cli::apply_confirmed(&h, rec, &plan)?;
                return Ok((plan.files.len(), plan.target));
            }
            h.apply(&run_id, Confirmation::Gui)
                .map(|rep| (rep.files.len(), rep.target))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| {
                shell.prompts.apply = None;
                let text = match res {
                    Ok((n, target)) => format!(
                        "Cambios aplicados: {n} archivo{} en {target}",
                        if n == 1 { "" } else { "s" },
                    ),
                    Err(e) => format!("No se pudieron aplicar los cambios: {e}"),
                };
                shell.show_hint(Hint::text(text), cx);
                shell.after_git_operation(cx);
            })
            .ok();
        })
        .detach();
    }
}
