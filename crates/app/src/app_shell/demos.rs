//! Demo flags for screenshots (no synthetic input, no real model, nothing leaves the machine):
//!
//! | `SELACHI_DEMO=` | Shows |
//! |---|---|
//! | `delegation` | A parent chat that delegated to Codex and Gemini: nested rows in the sidebar, the "Delegó en…" rows in the chat and the summed cost (needs `SELACHI_CHAT_FAKE=1`; use a throwaway `SELACHI_DATA_DIR`) |
//! | `approval` | `delegation` plus two pending requests: a tool and an `apply_changes` plan |
//! | `agentmap` | `delegation` plus the subagent map docked on the right, on the Codex run (needs `SELACHI_CHAT_FAKE=1`) |
//! | `copy` | A chat with the scripted agent, a text selection and the message's "..." copy menu open (needs `SELACHI_CHAT_FAKE=1`) |
//! | `delegation-settings` | Settings -> Agentes, scrolled to Delegación |
//! | `update` | Settings -> General at Actualizaciones and the "Actualización 0.2.0 lista" card |
//! | `settings:<section>[:<scroll>]` | Settings on `general`, `appearance`, `design`, `terminal`, `agents`, `profiles` (Agentes > Perfiles), `git`, `processes`, `plugins`, `keyboard` or `about`, scrolled `<scroll>` logical px (or `end`). `SELACHI_DEMO_SIZE=1100x900` resizes the window (logical px), `SELACHI_DEMO_INVALID=1` types invalid text in the number fields of Agentes > Delegación so their errors show. The pane width is written to `<data dir>/demo-pane.txt` |
//! | `agentmap-empty` | The map docked on the right with nothing delegated (a throwaway `SELACHI_DATA_DIR`); `SELACHI_DEMO_DOCK=330` sets the dock width, `SELACHI_DEMO_MODE` the view |
//! | `agentmap-team` | `agentmap` over a team run: a group node with a node per role and its inspector (needs `SELACHI_CHAT_FAKE=1`) |
//! | `approval-team` | `approval` where the requests come from the roles of a team run: the cards say «Equipo X · Rol» (needs `SELACHI_CHAT_FAKE=1`) |
//! | `settings:teams-templates` | Settings -> Agentes -> Equipos with the «Plantillas iniciales» confirmation open (its text names the folder: a long path) |
//! | `settings:teams` | Settings -> Agentes -> Equipos with the starter roles and teams written to the (throwaway) data folder and the review team open with its dry run |
//! | `tabs-many` / `tabs-list` / `tabs-menu` / `tabs-empty` | Three projects with terminals and files (one pinned, one preview) / the searchable list of all tabs open (`SELACHI_DEMO_QUERY` types in its box) / the menu of a tab / every tab closed (the empty state) |
//! | `whatsnew` | The "Novedades" screen with sample release notes |
//! | `mcp` / `eco-task` / `eco-connections` | The MCP panel / the "Crear tarea" dialog / the Dronte connections of the project at `SELACHI_DEMO_PROJECT` (`eco-task` needs `SELACHI_CHAT_FAKE=1`) |
//! | `panels` | The «Paneles» picker open (every registered panel); `SELACHI_DEMO_QUERY` types in its search box |
//!
//! The demo threads are written to the data folder like real delegations (chat.db + `agent-runs`),
//! so what is on screen goes through the same code paths as a real run.

use std::path::PathBuf;

use agent_harness::{
    ApprovalRequest, PROTOCOL_VERSION, Registry, RunRecord, RunResult, RunStatus, UsageOut,
};
use agents_driver::AgentKind;
use chat_core::{ChatStore, ThreadId, ThreadLink, ThreadSpec};
use gpui::{Context, Window};

use super::AppShell;
use super::delegation::data_dir;

const SAMPLE_NOTES: &str = "## Novedades de esta versión\n\n- **Delegación entre agentes**: Claude Code puede encargar tareas a Codex o Gemini a través de Selachi, con tu aprobación.\n- **Actualizaciones**: Selachi busca versiones nuevas a los 30 s de abrir y cada 24 h; tú decides cuándo instalar.\n- **Estado del PR y de CI** en la barra de estado.\n\n## Arreglos\n\n- La barra lateral anida las delegaciones bajo su hilo padre.\n- Menos consumo en reposo.\n";

const APPLY_DETAIL: &str = "apply run 12: C:/work/selachi-codex-12 -> C:/work/selachi\n  modified     crates/auth/src/session.rs\n  modified     crates/auth/tests/session.rs\n  added        crates/auth/tests/expiry.rs\n 3 files changed, 41 insertions(+), 6 deletions(-)\nWARNING: these files also have uncommitted changes in the project: crates/auth/src/session.rs\n";

fn request(
    id: &str,
    agent: &str,
    tool: &str,
    detail: &str,
    thread: i64,
    parent: i64,
) -> ApprovalRequest {
    ApprovalRequest {
        v: PROTOCOL_VERSION,
        request_id: id.to_string(),
        run_id: thread.to_string(),
        thread_id: thread,
        parent_thread_id: Some(parent),
        agent: agent.to_string(),
        tool: tool.to_string(),
        detail: detail.to_string(),
        permission: "ask".to_string(),
        depth: 1,
        timeout_secs: 120,
    }
}

/// Creates the parent thread and its two delegated children, and their registry records. Returns
/// `(parent, codex child, gemini child)`.
fn seed(store: &ChatStore, root: PathBuf) -> Option<(ThreadId, ThreadId, ThreadId)> {
    let mut spec = ThreadSpec::new(root.clone(), AgentKind::ClaudeCode);
    spec.title = Some("Endurecer la autenticación".to_string());
    let parent = store.create_thread(spec).ok()?;
    let rt = store.open(parent.id).ok()?;
    rt.send(
        "Revisa la autenticación y reparte el trabajo: tests en Codex, resumen en Gemini",
        Vec::new(),
    )
    .ok()?;
    let child = |title: &str, agent: AgentKind| {
        let mut s = ThreadSpec::new(root.clone(), agent);
        s.title = Some(title.to_string());
        s.link = Some(ThreadLink {
            parent_thread_id: Some(parent.id),
            parent_tab: None,
            depth: 1,
            delegated_by: Some("mcp".to_string()),
        });
        store.create_thread(s).ok()
    };
    let codex = child("Revisa los tests de auth", AgentKind::Codex)?;
    let gemini = child("Resumen del módulo de sesiones", AgentKind::OpenCode)?;

    let dir = data_dir()?;
    let reg = Registry::new(&dir);
    let now = chat_core::now_ms();
    let record = |t: &ThreadRecordLite,
                  status: RunStatus,
                  started: i64,
                  finished: Option<i64>,
                  files: &[&str],
                  usd: f64,
                  summary: &str| {
        let mut result = RunResult::empty(status);
        result.files_changed = files.iter().map(|f| (*f).to_string()).collect();
        result.summary = summary.to_string();
        result.usage = UsageOut::new(41_000, 3_200, 0, 120_000);
        result.cost.usd = usd;
        RunRecord {
            run_id: t.id.0.to_string(),
            thread_id: t.id.0,
            agent: t.agent.to_string(),
            model: None,
            permission: "read-only".into(),
            cwd: root.clone(),
            project_root: root.clone(),
            // the Codex run has a worktree: its inspector offers the whole row of actions
            worktree_path: (t.agent == "codex").then(|| {
                root.join(".selachi-worktrees")
                    .join("selachi-codex-12-expiracion-de-sesion")
            }),
            checkpoint_id: None,
            prompt: "demo".into(),
            parent_thread_id: Some(parent.id.0),
            depth: 1,
            started_ms: started,
            finished_ms: finished,
            status,
            runner_pid: std::process::id(),
            runner_start_ms: None,
            deadline_ms: now + 900_000,
            result: Some(result),
            applied_ms: None,
            // the Codex run uses a profile: its card offers "Permitir siempre en este perfil"
            profile: (t.agent == "codex").then(|| "Tests".to_string()),
            final_prompt: None,
            limits: None,
            launcher: Some(if t.agent == "codex" { "cli" } else { "mcp" }.into()),
            effort: None,
            output_format: None,
            context_files: Vec::new(),
            continued_from: None,
        }
    };
    let c = ThreadRecordLite {
        id: codex.id,
        agent: "codex",
    };
    let g = ThreadRecordLite {
        id: gemini.id,
        agent: "opencode",
    };
    let _ = reg.save(&record(
        &c,
        RunStatus::Done,
        now - 150_000,
        Some(now - 30_000),
        &["crates/auth/src/session.rs", "crates/auth/tests/session.rs", "crates/auth/tests/expiry.rs"],
        0.31,
        "Añadí tres pruebas de expiración de sesión y arreglé un off-by-one en `Session::is_expired`.",
    ));
    let _ = reg.save(&record(
        &g,
        RunStatus::Running,
        now - 45_000,
        None,
        &[],
        0.12,
        "",
    ));
    write_demo_events(&reg, gemini.id, now);
    Some((parent.id, codex.id, gemini.id))
}

/// `agentmap-many`: eight more `agy` runs under the parent, as the harness records them (raw first
/// prompt line as the thread title), so the sidebar chip, its fold after five and the map's
/// organization have something to organize.
fn seed_many(store: &ChatStore, root: PathBuf, parent: ThreadId) {
    let Some(dir) = data_dir() else { return };
    let reg = Registry::new(&dir);
    let now = chat_core::now_ms();
    let tasks = [
        "Audita el manejo de errores del cliente HTTP",
        "Revisa la cobertura de tests del módulo de sesiones",
        "Busca usos de unwrap en crates de servicios",
        "Documenta la API pública de store",
        "Compara el esquema de la base con las migraciones",
        "Lista los TODO del repositorio",
        "Revisa la accesibilidad del panel de ajustes",
        "Prueba el flujo de actualización",
    ];
    for (i, task) in tasks.iter().enumerate() {
        let mut s = ThreadSpec::new(
            root.clone(),
            AgentKind::Acp {
                command: "agy acp".into(),
            },
        );
        s.title = Some("agy: tarea de ejemplo".to_string());
        s.link = Some(ThreadLink {
            parent_thread_id: Some(parent),
            parent_tab: None,
            depth: 1,
            delegated_by: Some("mcp".to_string()),
        });
        let Ok(t) = store.create_thread(s) else {
            continue;
        };
        let running = i >= 6;
        let status = if running {
            RunStatus::Running
        } else if i == 2 {
            RunStatus::Error
        } else {
            RunStatus::Done
        };
        let mut result = RunResult::empty(status);
        result.usage = UsageOut::new(8_000 + 2_000 * i as u64, 500, 0, 40_000);
        let started = now - (20 - 2 * i as i64) * 60_000;
        let rec = RunRecord {
            run_id: t.id.0.to_string(),
            thread_id: t.id.0,
            agent: "agy".into(),
            model: Some("gemini-3-pro".into()),
            permission: "read-only".into(),
            cwd: root.clone(),
            project_root: root.clone(),
            worktree_path: None,
            checkpoint_id: None,
            prompt: format!(
                "Repo: Terminal
HARD RULES
- Solo lectura

{task}. Cita archivo y línea."
            ),
            parent_thread_id: Some(parent.0),
            depth: 1,
            started_ms: started,
            finished_ms: (!running).then(|| started + 90_000),
            status,
            runner_pid: std::process::id(),
            runner_start_ms: None,
            deadline_ms: now + 900_000,
            result: (!running).then_some(result),
            applied_ms: None,
            profile: None,
            final_prompt: None,
            limits: None,
            launcher: Some("mcp".into()),
            effort: Some("medium".into()),
            output_format: None,
            context_files: Vec::new(),
            continued_from: None,
        };
        let _ = reg.save(&rec);
    }
}

/// The events log (`<run id>.events.jsonl`, the harness' own format) of the demo's running run: what
/// the map's Actividad tab shows (messages, commands with their state, an edit, an approval).
pub(super) fn write_demo_events(reg: &Registry, run: ThreadId, now: i64) {
    let t = |ago_s: i64| now - ago_s * 1000;
    let lines = [
        format!(r#"{{"t":{},"type":"status","status":"working"}}"#, t(44)),
        format!(
            r#"{{"t":{},"type":"message_delta","text":"Voy a leer el módulo de sesiones y luego correr las pruebas de expiración."}}"#,
            t(42)
        ),
        format!(
            r#"{{"t":{},"type":"tool_start","id":"c1","kind":"command","command":"cargo test -p auth --lib","title":"cargo test -p auth --lib"}}"#,
            t(38)
        ),
        format!(
            r#"{{"t":{},"type":"tool_end","id":"c1","exit_code":0,"duration_ms":9000,"output_tail":"running 14 tests\ntest session::tests::expires_after_ttl ... ok\ntest result: ok. 14 passed; 0 failed","ok":true}}"#,
            t(29)
        ),
        format!(
            r#"{{"t":{},"type":"tool_start","id":"e1","kind":"edit","path":"crates/auth/src/session.rs","title":"crates/auth/src/session.rs"}}"#,
            t(24)
        ),
        format!(
            r#"{{"t":{},"type":"tool_end","id":"e1","duration_ms":120,"output_tail":"","ok":true}}"#,
            t(24)
        ),
        format!(
            r#"{{"t":{},"type":"file_edit","path":"crates/auth/src/session.rs","added":12,"removed":3}}"#,
            t(24)
        ),
        format!(
            r#"{{"t":{},"type":"approval","request":"cargo clippy -p auth","decision":"allowed","mode":"ask"}}"#,
            t(15)
        ),
        format!(
            r#"{{"t":{},"type":"tool_start","id":"c2","kind":"command","command":"cargo clippy -p auth -- -D warnings","title":"cargo clippy -p auth -- -D warnings"}}"#,
            t(14)
        ),
        format!(
            r#"{{"t":{},"type":"message_delta","text":"Las pruebas pasan; ahora reviso los avisos de clippy."}}"#,
            t(6)
        ),
    ];
    let path = reg.events_file(&run.0.to_string());
    let _ = std::fs::write(path, lines.join("\n") + "\n");
}

/// Id of the demo team run (`agentmap-team`).
pub(super) const DEMO_TEAM_RUN: &str = "1700000000000";

/// `agentmap-team`: a review team run over the demo's two children (Codex = the executor, done;
/// OpenCode = a reviewer, running), a reviewer that has not started, one skipped by `when`, and the
/// synthesis role waiting. Written like the harness records it (`team-<id>.json`), so the map and
/// the queue read it by the real code paths.
pub(super) fn seed_team(parent: ThreadId, codex: ThreadId, gemini: ThreadId) {
    if let Some(dir) = data_dir() {
        seed_team_in(&dir, parent, codex, gemini);
    }
}

/// [`seed_team`] into the data folder `dir` (the window tests use a throwaway one).
pub(super) fn seed_team_in(
    dir: &std::path::Path,
    parent: ThreadId,
    codex: ThreadId,
    gemini: ThreadId,
) {
    use agent_harness::teams::record::{Phase, RoleEntry, RoleState, TeamRecord, TeamStatus};
    let now = chat_core::now_ms();
    let mut backend = RoleEntry::new("backend", "Backend", Phase::Executor);
    backend.state = RoleState::Done;
    backend.run_id = Some(codex.0.to_string());
    backend.summary =
        Some("Añadí la expiración de sesión en `Session::is_expired` y tres pruebas.".into());
    backend.files_changed = vec![
        "crates/auth/src/session.rs".into(),
        "crates/auth/tests/expiry.rs".into(),
    ];
    backend.billable_tokens = 44_200;
    backend.cost_usd = 0.31;
    backend.agent = Some("codex".into());
    backend.started_ms = Some(now - 150_000);
    backend.finished_ms = Some(now - 60_000);
    let mut tester = RoleEntry::new("tester", "Tester", Phase::Review);
    tester.state = RoleState::Running;
    tester.run_id = Some(gemini.0.to_string());
    tester.agent = Some("opencode".into());
    tester.started_ms = Some(now - 45_000);
    let sec = RoleEntry::new("ciberseguridad", "Ciberseguridad", Phase::Review);
    let mut front = RoleEntry::new("frontend", "Frontend", Phase::Review);
    front.state = RoleState::Skipped;
    front.reason =
        Some("none of the files the executor changed matches when = [**/*.tsx, **/*.css]".into());
    let synth = RoleEntry::new("buenas-practicas", "Buenas prácticas", Phase::Synthesis);
    let rec = TeamRecord {
        team_run_id: DEMO_TEAM_RUN.into(),
        team: "Cambio con revisión".into(),
        mode: "review".into(),
        task: "Arregla la expiración de sesión en el módulo de autenticación".into(),
        project_root: std::env::current_dir().unwrap_or_default(),
        parent_thread_id: Some(parent.0),
        parent_tab: None,
        launcher: Some("mcp".into()),
        started_ms: now - 160_000,
        finished_ms: None,
        status: TeamStatus::Running,
        runner_pid: std::process::id(),
        runner_start_ms: None,
        budget_tokens: Some(900_000),
        tokens_used: 44_200,
        max_concurrent: 3,
        entries: vec![backend, tester, sec, front, synth],
        synthesis: None,
        notes: Vec::new(),
    };
    let _ = Registry::new(dir).save_team(&rec);
}

/// `SELACHI_DEMO_NODE=done|running|none`, `SELACHI_DEMO_TAB=summary|activity|prompt`,
/// `SELACHI_DEMO_MODE=tree|graph|timeline`: what the map of `agentmap*` shows (screenshots).
fn demo_map_overrides(
    m: &mut ui_agentmap::AgentMapModel,
    codex: ThreadId,
    gemini: ThreadId,
    cx: &mut Context<ui_agentmap::AgentMapModel>,
) {
    use ui_agentmap::{InspectorTab, MapMode};
    let var = |k: &str| std::env::var(k).ok();
    match var("SELACHI_DEMO_NODE").as_deref() {
        Some("done") => m.open_run(codex, cx),
        Some("running") => m.open_run(gemini, cx),
        _ => {}
    }
    match var("SELACHI_DEMO_TAB").as_deref() {
        Some("summary") => m.set_inspector_tab(InspectorTab::Summary, cx),
        Some("prompt") => m.set_inspector_tab(InspectorTab::Prompt, cx),
        Some("activity") => m.set_inspector_tab(InspectorTab::Activity, cx),
        _ => {}
    }
    let mode = match var("SELACHI_DEMO_MODE").as_deref() {
        Some("tree") => Some(MapMode::Tree),
        Some("graph") => Some(MapMode::Graph),
        Some("timeline") => Some(MapMode::Timeline),
        _ => None,
    };
    if let Some(mode) = mode {
        m.update_prefs(|p| p.mode = mode, cx);
    }
}

/// `SELACHI_DEMO_MODE=tree|graph|timeline` for the demos that have no run to open.
fn demo_map_mode(m: &mut ui_agentmap::AgentMapModel, cx: &mut Context<ui_agentmap::AgentMapModel>) {
    use ui_agentmap::MapMode;
    let mode = match std::env::var("SELACHI_DEMO_MODE").ok().as_deref() {
        Some("graph") => MapMode::Graph,
        Some("timeline") => MapMode::Timeline,
        _ => MapMode::Tree,
    };
    m.update_prefs(|p| p.mode = mode, cx);
}

struct ThreadRecordLite {
    id: ThreadId,
    agent: &'static str,
}

impl AppShell {
    /// `SELACHI_DEMO=...` values of wave 6a.4 / 6b.2. Returns whether the value was one of them.
    pub(super) fn run_delegation_demo(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match name {
            "mcp" | "eco-task" | "eco-connections" => {
                self.demo_eco(name.to_string(), window, cx);
                true
            }
            "panels" => {
                // The «Paneles» picker over the real shell (`SELACHI_DEMO_QUERY` types in it).
                self.open_panels_picker(window, cx);
                true
            }
            "delegation" | "approval" | "agentmap" | "agentmap-many" | "agentmap-team"
            | "approval-team" => {
                self.demo_delegation(
                    name == "approval" || name == "approval-team",
                    name.starts_with("agentmap"),
                    name == "agentmap-many",
                    name.ends_with("-team"),
                    window,
                    cx,
                );
                true
            }
            "agentmap-empty" => {
                // the map docked on the right with nothing delegated yet (a fresh data folder):
                // `SELACHI_DEMO_SIZE=WxH` is the window, `SELACHI_DEMO_DOCK=<px>` the dock's width
                if let Some((w, h)) = std::env::var("SELACHI_DEMO_SIZE")
                    .ok()
                    .as_deref()
                    .and_then(|v| v.split_once('x'))
                    .and_then(|(w, h)| {
                        Some((w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?))
                    })
                {
                    window.resize(gpui::size(gpui::px(w), gpui::px(h)));
                }
                if let Some(w) = std::env::var("SELACHI_DEMO_DOCK")
                    .ok()
                    .and_then(|v| v.trim().parse::<f32>().ok())
                {
                    self.splits.right_w = Some(w);
                }
                self.show_agentmap(cx);
                if let Some(model) = cx
                    .try_global::<crate::services::Services>()
                    .and_then(|s| s.agentmap())
                {
                    model.update(cx, demo_map_mode);
                }
                true
            }
            "schedule" => {
                // "Programar mensaje" for the terminal in front, with two files
                self.open_schedule_terminal(window, cx);
                let files = ["informe-de-ventas.pdf", "captura.png"];
                self.dialog_attach(files.map(std::path::PathBuf::from).to_vec(), cx);
                true
            }
            "copy" => {
                self.demo_copy(window, cx);
                true
            }
            "delegation-settings" => {
                self.open_settings(window, cx);
                if let Some(v) = self.settings_view() {
                    v.update(cx, |s, cx| {
                        s.set_section(ui_settings::Section::Agents, cx);
                    });
                    v.read(cx).scroll_to_end();
                    // the scroll offset is applied after the first layout of the long page
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1800))
                            .await;
                        this.update(cx, |s, cx| {
                            if let Some(v) = s.settings_view() {
                                v.read(cx).scroll_to_end();
                            }
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                }
                true
            }
            "update" => {
                self.open_settings(window, cx);
                self.updates.update(cx, |u, cx| {
                    u.demo_ready("0.2.0", SAMPLE_NOTES, cx);
                });
                if let Some(v) = self.settings_view() {
                    v.update(cx, |s, cx| s.set_section(ui_settings::Section::General, cx));
                    v.read(cx).scroll_to_end();
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1800))
                            .await;
                        this.update(cx, |s, cx| {
                            if let Some(v) = s.settings_view() {
                                v.read(cx).scroll_to_end();
                            }
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                }
                true
            }
            "whatsnew" => {
                self.show_whats_new("0.2.0", SAMPLE_NOTES, window, cx);
                true
            }
            other if other.starts_with("settings:") => {
                self.demo_settings(&other["settings:".len()..], window, cx);
                true
            }
            _ => false,
        }
    }

    /// `SELACHI_DEMO=settings:<section>[:<scroll>]`: the real settings tab of the real shell, so a
    /// screenshot shows what the user sees (zone width, tab host, the platform text shaper).
    fn demo_settings(&mut self, spec: &str, window: &mut Window, cx: &mut Context<Self>) {
        use ui_settings::{AgentsTab, Section};
        if let Some((w, h)) = std::env::var("SELACHI_DEMO_SIZE")
            .ok()
            .as_deref()
            .and_then(|v| v.split_once('x'))
            .and_then(|(w, h)| Some((w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?)))
        {
            window.resize(gpui::size(gpui::px(w), gpui::px(h)));
        }
        let mut parts = spec.split(':');
        let name = parts.next().unwrap_or("general");
        let scroll = parts.next().map(str::to_string);
        let (section, tab) = match name {
            "appearance" => (Section::Appearance, AgentsTab::General),
            "design" => (Section::Design, AgentsTab::General),
            "terminal" => (Section::Terminal, AgentsTab::General),
            "agents" => (Section::Agents, AgentsTab::General),
            "profiles" => (Section::Agents, AgentsTab::Profiles),
            "teams" | "teams-templates" => (Section::Agents, AgentsTab::Teams),
            "git" => (Section::Git, AgentsTab::General),
            "processes" => (Section::Processes, AgentsTab::General),
            "plugins" => (Section::Plugins, AgentsTab::General),
            "keyboard" => (Section::Keyboard, AgentsTab::General),
            "about" => (Section::About, AgentsTab::General),
            _ => (Section::General, AgentsTab::General),
        };
        if name == "teams" {
            // the starter roles and teams, written like the editor's «Plantillas iniciales» does
            if let Some(dir) = data_dir() {
                for s in super::teams::team_starters() {
                    let base = if s.is_team {
                        dir.join("teams")
                    } else {
                        dir.join("teams").join("roles")
                    };
                    let _ = std::fs::create_dir_all(&base);
                    let _ = std::fs::write(base.join(&s.file), &s.text);
                }
            }
        }
        self.open_settings(window, cx);
        let invalid = std::env::var_os("SELACHI_DEMO_INVALID").is_some();
        if let Some(v) = self.settings_view() {
            v.update(cx, |s, cx| {
                if name == "teams" {
                    s.open_team("Cambio con revisión", true, cx);
                } else if name == "teams-templates" {
                    s.demo_ask_starters(cx);
                } else if section == Section::Agents {
                    s.set_agents_tab(tab, cx);
                } else {
                    s.set_section(section, cx);
                }
            });
        }
        // The page is laid out for the first time a few frames later: scroll and the invalid
        // values wait for it.
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            this.update(cx, |s, cx| {
                if let Some(dir) = data_dir() {
                    let _ = std::fs::write(
                        dir.join("demo-pane.txt"),
                        format!("{:.0}", s.main_pane_width()),
                    );
                }
                if let Some(v) = s.settings_view() {
                    if invalid {
                        v.update(cx, |s, cx| s.demo_invalid_values(cx));
                    }
                    match scroll.as_deref() {
                        Some("end") => v.read(cx).scroll_to_end(),
                        Some(y) => {
                            if let Ok(y) = y.parse::<f32>() {
                                v.read(cx).scroll_to(y);
                            }
                        }
                        None => {}
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn demo_delegation(
        &mut self,
        with_cards: bool,
        with_map: bool,
        many: bool,
        team: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::chat_host::fake_requested() {
            log::warn!("SELACHI_DEMO=delegation needs SELACHI_CHAT_FAKE=1");
            return;
        }
        if team {
            // tall enough to read the inspector of the group (its roles' reports)
            window.resize(gpui::size(gpui::px(1500.0), gpui::px(1500.0)));
        }
        if let Some((w, h)) = std::env::var("SELACHI_DEMO_SIZE")
            .ok()
            .as_deref()
            .and_then(|v| v.split_once('x'))
            .and_then(|(w, h)| Some((w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?)))
        {
            window.resize(gpui::size(gpui::px(w), gpui::px(h)));
        }
        // The hub opens `chat.db` in the background: the demo continues when it is ready.
        self.chat.update(cx, |c, cx| c.ensure(cx));
        cx.spawn_in(window, async move |this, cx| {
            // wait for the hub (it announces itself through `ChatHostEvent::Ready`; a short poll
            // here is fine for a demo and never runs in normal use)
            let mut hub = None;
            for _ in 0..100 {
                hub = this
                    .update(cx, |s, cx| s.chat.read(cx).hub())
                    .ok()
                    .flatten();
                if hub.is_some() {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
            }
            let Some(hub) = hub else { return };
            let Ok(store) = hub.read_with(cx, |h, _| h.store().clone()) else {
                return;
            };
            let root = std::env::current_dir().unwrap_or_default();
            let ids = cx
                .background_executor()
                .spawn(async move {
                    let ids = seed(&store, root.clone());
                    if many && let Some((parent, ..)) = &ids {
                        seed_many(&store, root, *parent);
                    }
                    if team && let Some((parent, codex, gemini)) = &ids {
                        seed_team(*parent, *codex, *gemini);
                    }
                    ids
                })
                .await;
            let Some((parent, codex, gemini)) = ids else {
                return;
            };
            this.update_in(cx, |shell, window, cx| {
                shell.reload_runs(cx);
                shell.open_chat_thread(parent, window, cx);
                if with_map {
                    shell.set_agentmap_root(Some(ui_agentmap::NodeKey::Thread(parent)), cx);
                    if std::env::var("SELACHI_DEMO_PLACE").as_deref() == Ok("tab") {
                        shell.agentmap_to_tab(window, cx);
                    }
                    if let Some(model) = cx
                        .try_global::<crate::services::Services>()
                        .and_then(|s| s.agentmap())
                    {
                        model.update(cx, |m, cx| {
                            if std::env::var("SELACHI_DEMO_NODE").as_deref() != Ok("none") {
                                m.open_run(gemini, cx);
                            }
                            m.set_inspector_tab(ui_agentmap::InspectorTab::Activity, cx);
                            demo_map_overrides(m, codex, gemini, cx);
                        });
                    }
                }
                if team
                    && let Some(model) = cx
                        .try_global::<crate::services::Services>()
                        .and_then(|s| s.agentmap())
                {
                    // the group node exists once the map has read the registry: select it then
                    cx.spawn_in(window, async move |_, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1800))
                            .await;
                        model
                            .update(cx, |m, cx| {
                                m.select(
                                    Some(ui_agentmap::NodeKey::Team(DEMO_TEAM_RUN.to_string())),
                                    cx,
                                )
                            })
                            .ok();
                    })
                    .detach();
                }
                if with_cards {
                    shell.deleg.approvals.update(cx, |q, cx| {
                        q.add_demo(
                            request(
                                "demo-1",
                                "codex",
                                "Bash",
                                "cargo test -p auth -- --nocapture",
                                codex.0,
                                parent.0,
                            ),
                            cx,
                        );
                        q.add_demo(
                            request(
                                "demo-apply",
                                "codex",
                                "selachi:apply_changes",
                                APPLY_DETAIL,
                                codex.0,
                                parent.0,
                            ),
                            cx,
                        );
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    /// `SELACHI_DEMO=mcp|eco-task|eco-connections`, over the project `SELACHI_DEMO_PROJECT`.
    fn demo_eco(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = std::env::var_os("SELACHI_DEMO_PROJECT").map(PathBuf::from) else {
            log::warn!("SELACHI_DEMO={name} needs SELACHI_DEMO_PROJECT");
            return;
        };
        self.add_project(root.clone(), cx);
        if name == "eco-task" {
            self.run_chat_intent(
                crate::chat_host::ChatIntent::NewThread(Some(root.clone())),
                window,
                cx,
            );
        }
        cx.spawn_in(window, async move |this, cx| {
            // demo only: the project and the chat store load in the background
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2000))
                .await;
            this.update_in(cx, |s, window, cx| match name.as_str() {
                "mcp" => s.show_panel(panel_api::PanelId::new("mcp"), window, cx),
                "eco-connections" => s.open_connections(root, cx),
                _ => {
                    let Some(hub) = s.chat.read(cx).hub() else {
                        return;
                    };
                    let spec = ThreadSpec::new(root, AgentKind::ClaudeCode);
                    let thread = hub.read(cx).store().create_thread(spec);
                    if let Ok(thread) = thread {
                        let text = "## Revisar los reportes de ventas\n\nEl total del mes no \
                                    coincide con la suma por día. Comparar ambas consultas.";
                        s.open_task_dialog(thread.id, text.to_string(), window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// `SELACHI_DEMO=copy`: a scripted chat, then (once the answer has streamed) a selection in
    /// the last assistant text and its copy menu, with no pointer input.
    fn demo_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::chat_host::fake_requested() {
            log::warn!("SELACHI_DEMO=copy needs SELACHI_CHAT_FAKE=1");
            return;
        }
        self.run_chat_intent(crate::chat_host::ChatIntent::Demo, window, cx);
        cx.spawn(async move |this, cx| {
            // demo only: the scripted answer streams for about 3 s
            cx.background_executor()
                .timer(std::time::Duration::from_millis(4500))
                .await;
            this.update(cx, |shell, cx| {
                if let Some(tab) = shell.active_chat_tab(cx) {
                    let view = tab.read(cx).view().clone();
                    view.update(cx, |v, cx| v.debug_select((0, 20), (4, 12), true, cx));
                }
            })
            .ok();
        })
        .detach();
    }
}
