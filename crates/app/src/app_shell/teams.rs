//! Teams of specialised agents (ola 11) inside the shell: the starter roles and teams for the
//! settings editor, and the parity test that keeps the editor's dry run equal to what the harness
//! would send.
//!
//! The settings crate does not depend on the delegation engine, so it has its own pure prompt and
//! limits preview (`ui_settings::team_dry_run`); the test below compares it with `agent_harness`
//! (`teams::engine::dry_specs` + `Harness::prepare`) on the starter team of every mode.

use std::path::PathBuf;
use std::sync::Mutex;

use agent_harness::Permission;
use agent_harness::teams::{TeamLibrary, templates};
use chat_core::ThreadId;
use gpui::{Context, Window};

use super::AppShell;
use super::delegation::data_dir;
use crate::hint::Hint;

/// Names of the usable teams, for the palette's «Enviar al equipo: …» entries. Filled in the
/// background when the user asks for them (never polled).
static TEAM_NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Id prefix of the palette entries that send the composer's text to a team.
pub(crate) const TEAM_RUN_PREFIX: &str = "team.run:";

/// The team names the palette lists now.
pub(crate) fn team_names() -> Vec<String> {
    TEAM_NAMES.lock().map(|g| g.clone()).unwrap_or_default()
}

/// The usable teams of the data folder and a project (project replaces global by name).
fn read_team_names(project: Option<PathBuf>) -> Vec<String> {
    let Some(dir) = data_dir() else {
        return Vec::new();
    };
    let (settings, _) = agent_harness::profiles::load_settings(&dir);
    let lib = TeamLibrary::new(&dir, project.as_deref(), settings.project_profiles);
    let l = lib.list();
    l.teams
        .iter()
        .filter(|t| agent_harness::teams::resolve(t, &l.roles).is_ok())
        .map(|t| t.name.clone())
        .collect()
}

impl AppShell {
    /// «Enviar al equipo…»: the text typed in the chat's composer goes to a team. This lists the
    /// teams (read off the UI thread) as palette entries and reopens the palette on them.
    pub(super) fn ask_team_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_task(cx).is_none() {
            self.show_hint(
                Hint::text(
                    "Escribe la tarea en el compositor de un chat y vuelve a elegir «Enviar al equipo…»",
                ),
                cx,
            );
            return;
        }
        let project = self.active_info(cx).and_then(|i| i.project_root.or(i.cwd));
        let job = cx
            .background_executor()
            .spawn(async move { read_team_names(project) });
        cx.spawn_in(window, async move |this, cx| {
            let names = job.await;
            this.update_in(cx, |shell, window, cx| {
                if names.is_empty() {
                    shell.show_hint(
                        Hint::text(
                            "No hay equipos todavía: créalos en Ajustes → Agentes → Equipos (hay plantillas)",
                        ),
                        cx,
                    );
                    return;
                }
                if let Ok(mut g) = TEAM_NAMES.lock() {
                    *g = names;
                }
                shell.refresh_palette_actions(cx);
                let info = shell.active_info(cx);
                let ctx = ui_palette::OpenContext {
                    cwd: info.as_ref().and_then(|i| i.cwd.clone()),
                    project_root: info.and_then(|i| i.project_root),
                    tabs: shell.infos(cx),
                    active_tab: shell.active_id(),
                    initial: ">Enviar al equipo: ".into(),
                };
                shell.palette.update(cx, |p, cx| p.toggle(ctx, window, cx));
            })
            .ok();
        })
        .detach();
    }

    /// The task typed in the active chat's composer and the thread it belongs to.
    fn composer_task(&self, cx: &gpui::App) -> Option<(String, Option<ThreadId>)> {
        let tab = self.active_chat_tab(cx)?;
        let tab = tab.read(cx);
        let text = tab.view().read(cx).composer().read(cx).text(cx);
        let text = text.trim().to_string();
        (!text.is_empty()).then(|| (text, tab.thread_id()))
    }

    /// Sends the composer's text to the team called `name`: one `selachi-agent team run` process (the
    /// engine of the CLI and the MCP server), linked to the chat thread so the team shows up under it
    /// in the map, with the thread's permission as the ceiling of every role.
    pub(super) fn send_to_team(&mut self, name: String, cx: &mut Context<Self>) {
        let Some((task, thread)) = self.composer_task(cx) else {
            self.show_hint(
                Hint::text("El compositor está vacío: escribe la tarea primero"),
                cx,
            );
            return;
        };
        let Ok(exe) = crate::cli::agent_exe() else {
            return;
        };
        if !exe.is_file() {
            self.show_hint(
                Hint::text(format!(
                    "No se encontró {} junto a Selachi: reinstala para usar equipos",
                    crate::cli::AGENT_EXE
                )),
                cx,
            );
            return;
        }
        let info = self.active_info(cx);
        let cwd = info
            .and_then(|i| i.project_root.or(i.cwd))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let store: Option<chat_core::ChatStore> =
            self.chat.read(cx).hub().map(|h| h.read(cx).store().clone());
        let label = name.clone();
        let job = cx.background_executor().spawn(async move {
            // the thread's own permission is the ceiling (the harness lowers it again if the user lowers it later)
            let permission = thread
                .and_then(|t| store.as_ref().and_then(|s| s.get_thread(t).ok().flatten()))
                .map(|r| Permission::from_driver(r.permission).min(Permission::AcceptEdits))
                .unwrap_or(Permission::ReadOnly);
            let args = vec![
                "team".to_string(),
                "run".to_string(),
                format!("--cwd={}", cwd.display()),
                "--".to_string(),
                name,
                "-".to_string(),
            ];
            let mut env = vec![
                (
                    "SELACHI_PARENT_PERMISSION".to_string(),
                    permission.as_str().to_string(),
                ),
                ("SELACHI_CHANNEL".to_string(), "cli".to_string()),
            ];
            if let Some(t) = thread {
                env.push(("SELACHI_PARENT_THREAD".to_string(), t.0.to_string()));
            }
            crate::agentmap_host::spawn_retry(
                &exe,
                &crate::agentmap_host::RetryPlan {
                    args,
                    cwd,
                    env,
                    stdin: task,
                },
            )
            .map_err(|e| e.to_string())
        });
        if let Some(tab) = self.active_chat_tab(cx) {
            let composer = tab.read(cx).view().read(cx).composer().clone();
            composer.update(cx, |c, cx| c.set_text("", cx));
        }
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Tarea enviada al equipo «{label}»: mira el mapa de subagentes"),
                Err(e) => format!("No se pudo enviar al equipo: {e}"),
            };
            this.update(cx, |shell, cx| {
                shell.show_hint(Hint::text(text), cx);
                shell.open_agentmap_from_palette(cx);
            })
            .ok();
        })
        .detach();
    }
}

/// The starter roles and teams as the harness renders them: the editor writes exactly this, so the
/// text has a single copy.
pub(crate) fn team_starters() -> Vec<ui_settings::TeamStarter> {
    let roles = templates::starter_roles().into_iter().map(|r| {
        let (file, text) = templates::render_role(&r);
        ui_settings::TeamStarter {
            is_team: false,
            name: r.name,
            file,
            text,
        }
    });
    let teams = templates::starter_teams().into_iter().map(|t| {
        let (file, text) = templates::render_team(&t);
        ui_settings::TeamStarter {
            is_team: true,
            name: t.name,
            file,
            text,
        }
    });
    roles.chain(teams).collect()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use agent_harness::mcp::CallState;
    use agent_harness::mcp::runs::Spec;
    use agent_harness::teams::engine::{
        RoleRunner, TeamRequest, dry_specs, role_prompt, spec_to_request,
    };
    use agent_harness::teams::{Role, Scope, Team, resolve};
    use agent_harness::{Caller, Harness, Permission, Registry, RunResult};

    use super::*;

    struct NoRun(Registry);

    impl RoleRunner for NoRun {
        fn run(&self, _: &Spec, _: &CallState, _: &dyn Fn(&str)) -> RunResult {
            unreachable!("a dry run runs nothing")
        }
        fn diff(&self, _: &str) -> Result<String, String> {
            Err("none".into())
        }
        fn touched_files(&self, _: &Path) -> Option<Vec<String>> {
            None
        }
        fn registry(&self) -> &Registry {
            &self.0
        }
        fn caller_cap(&self) -> Permission {
            Permission::AcceptEdits
        }
        fn max_concurrent(&self) -> usize {
            3
        }
        fn profile_permission(&self, _: &Path, _: &str) -> Option<Permission> {
            None
        }
    }

    #[test]
    fn the_starters_cover_five_roles_and_three_teams_and_the_editor_reads_them() {
        let all = team_starters();
        assert_eq!(all.iter().filter(|s| !s.is_team).count(), 5);
        assert_eq!(all.iter().filter(|s| s.is_team).count(), 3);
        for s in &all {
            if s.is_team {
                ui_settings::team_from_toml(&s.text).unwrap_or_else(|e| panic!("{}: {e}", s.file));
            } else {
                ui_settings::role_from_toml(&s.text).unwrap_or_else(|e| panic!("{}: {e}", s.file));
            }
        }
    }

    #[test]
    fn the_editor_dry_run_equals_what_the_harness_sends() {
        let dir = tempfile::tempdir().unwrap();
        let root: PathBuf = dir.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let data = dir.path().join("data");
        let h = Harness::builder()
            .data_dir(&data)
            .caller(Caller {
                permission: Permission::AcceptEdits,
                ..Caller::default()
            })
            .models(Arc::new(agent_harness::NoModels))
            .build()
            .unwrap();
        let starters = team_starters();
        let harness_roles: Vec<Role> = starters
            .iter()
            .filter(|s| !s.is_team)
            .map(|s| Role::from_toml(&s.text, Path::new(&s.file), Scope::Global).unwrap())
            .collect();
        let ui_roles: Vec<ui_settings::TeamRole> = starters
            .iter()
            .filter(|s| !s.is_team)
            .map(|s| ui_settings::role_from_toml(&s.text).unwrap())
            .collect();
        let limits = ui_settings::ProfileLimits::from_delegation(&store::config::Delegation {
            max_permission: "accept_edits".into(),
            ..store::config::Delegation::default()
        });
        for s in starters.iter().filter(|s| s.is_team) {
            let team = Team::from_toml(&s.text, Path::new(&s.file), Scope::Global).unwrap();
            let resolved = resolve(&team, &harness_roles).unwrap();
            let ui_team = ui_settings::team_from_toml(&s.text).unwrap();
            let task = "Arregla el login: la sesión no expira";
            let runner = NoRun(Registry::new(&data));
            let req = TeamRequest {
                task: task.into(),
                cwd: root.clone(),
                launcher: "cli".into(),
                ..TeamRequest::default()
            };
            let theirs = dry_specs(&runner, &resolved, &req);
            let ours = ui_settings::team_dry_run(&ui_team, &ui_roles, &[], task, &limits);
            assert_eq!(theirs.len(), ours.len(), "{}", s.file);
            for ((entry, spec), mine) in theirs.iter().zip(&ours) {
                let prep = h
                    .prepare(&spec_to_request(spec))
                    .unwrap_or_else(|e| panic!("{} / {}: {}", s.file, entry.role, e.reason));
                assert_eq!(entry.role, mine.role, "{}", s.file);
                assert_eq!(
                    prep.final_prompt, mine.prompt,
                    "{} / {}: the editor's prompt differs from the harness'",
                    s.file, entry.role
                );
                assert_eq!(
                    prep.permission.as_str(),
                    mine.effective.permission,
                    "{} / {}",
                    s.file,
                    entry.role
                );
                assert_eq!(
                    prep.worktree, mine.effective.worktree,
                    "{} / {}",
                    s.file, entry.role
                );
                assert_eq!(
                    prep.budget_tokens, mine.effective.budget_tokens,
                    "{} / {}",
                    s.file, entry.role
                );
            }
        }
        // and the bare prompt function
        let team = Team::from_toml(
            &starters.iter().find(|s| s.is_team).unwrap().text,
            Path::new("t.toml"),
            Scope::Global,
        )
        .unwrap();
        let r = &harness_roles[0];
        let ui = ui_roles.iter().find(|u| u.name == r.name).unwrap();
        for extra in [None, Some("## Extra\ntexto")] {
            assert_eq!(
                role_prompt(&team, r, "  tarea  ", extra, Some(120)),
                ui_settings::team_role_prompt(&team.name, ui, "  tarea  ", extra, Some(120))
            );
        }
    }
}
