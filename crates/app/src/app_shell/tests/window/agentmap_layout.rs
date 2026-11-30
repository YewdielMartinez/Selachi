//! The layout contract of the subagent map as the REAL shell shows it: docked on the right (240 to
//! the 520 px maximum of the dock) and as a tab of the main zone (900 and 1300 px), in the tree,
//! the graph and the timeline, with the inspector open on a finished run (long paths, approvals,
//! changes), on a running one, on a team, and with the «Organizar» panel open.
//!
//! The checks are the ones of `ui_kit::layout_audit`: no column of letters or words, no text
//! under another text or widget, nothing past the right edge of its panel, no text box taller or
//! shorter than the rows it painted (the empty gaps), no gap of more than two lines in a flow,
//! rows of buttons wrap inside the panel.
//!
//! The test window uses gpui's test text system (wider than a real font, so it is the harsher of
//! the two); DirectWrite is covered by the screenshots `docs/screenshots/w12-*.png`.

use super::*;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use agents_driver::{AgentKind, PermissionMode};
use chat_core::{ThreadId, ThreadLink, ThreadRecord, ThreadStatus};
use serde_json::{Value, json};
use ui_agentmap::{
    AgentMapModel, AgentMapPanelProvider, AgentMapView, ApprovalEntry, InspectorTab, MapMode,
    NodeKey, SessionSource,
};
use ui_kit::layout_audit::{Frame, audit_scene, measure};

use super::settings_layout::window_for_pane;

// ---------------------------------------------------------------------------------------------
// Fixture: what the harness leaves behind after a busy session
// ---------------------------------------------------------------------------------------------

const PARENT: i64 = 1;
const DONE: i64 = 2;
const RUNNING: i64 = 3;

struct FakeSource {
    threads: Vec<ThreadRecord>,
    first: HashMap<i64, String>,
}

impl SessionSource for FakeSource {
    fn threads(&self) -> Vec<ThreadRecord> {
        self.threads.clone()
    }
    fn first_user_message(&self, id: ThreadId) -> Option<String> {
        self.first.get(&id.0).cloned()
    }
    fn approvals(&self, _: ThreadId) -> Vec<ApprovalEntry> {
        Vec::new()
    }
}

fn thread(id: i64, title: &str, agent: AgentKind, parent: Option<i64>) -> ThreadRecord {
    ThreadRecord {
        id: ThreadId(id),
        title: title.into(),
        project_root: PathBuf::from("C:/Users/venta/Desktop/Terminal"),
        worktree_path: None,
        agent,
        model: Some("gpt-5".into()),
        effort: Some("high".into()),
        permission: PermissionMode::ReadOnly,
        status: ThreadStatus::Done,
        created_ms: 1_000 * id,
        updated_ms: 1_000 * id + 500,
        agent_session_id: None,
        archived: false,
        checkpoint_before_turn: false,
        link: ThreadLink {
            parent_thread_id: parent.map(ThreadId),
            parent_tab: None,
            depth: u32::from(parent.is_some()),
            delegated_by: parent.map(|_| "cli".to_string()),
        },
    }
}

const LONG_PATH: &str = "C:\\Users\\venta\\Desktop\\Terminal.selachi-worktrees\\selachi-codex-2-expiracion-de-sesion-del-modulo-de-autenticacion";
const LONG_COMMAND: &str = "Get-ChildItem -Recurse -File crates/ui_agentmap/src | Select-String -Pattern 'unwrap\\(\\)' | Sort-Object Path | Format-Table -AutoSize";

fn run(id: i64, agent: &str, status: &str, started: i64, finished: Option<i64>) -> Value {
    let mut v = json!({
        "run_id": id.to_string(),
        "thread_id": id,
        "agent": agent,
        "model": "gemini-3-pro",
        "effort": "medium",
        "permission": "read-only",
        "cwd": "C:/Users/venta/Desktop/Terminal",
        "project_root": "C:/Users/venta/Desktop/Terminal",
        "prompt": format!("Revisa el módulo {id}"),
        "parent_thread_id": PARENT,
        "depth": 1,
        "started_ms": started,
        "deadline_ms": started + 900_000,
        "status": status,
        "launcher": "cli",
    });
    if let Some(f) = finished {
        v["finished_ms"] = json!(f);
    }
    v
}

struct Fixture {
    source: Arc<FakeSource>,
    runs_dir: PathBuf,
    now: i64,
    _dir: tempfile::TempDir,
}

/// Writes the registry the map reads (into the throwaway data folder of the test process) and
/// returns the chat side.
fn fixture(team: bool) -> Fixture {
    let now = chat_core::now_ms();
    let dir = tempfile::tempdir().expect("temp dir");
    let runs_dir = dir.path().join("agent-runs");
    std::fs::create_dir_all(&runs_dir).ok();
    let save = |id: i64, v: &Value| {
        std::fs::write(runs_dir.join(format!("{id}.json")), v.to_string()).ok();
    };

    let mut threads = vec![thread(
        PARENT,
        "Endurecer la autenticación",
        AgentKind::ClaudeCode,
        None,
    )];
    let mut first: HashMap<i64, String> = HashMap::new();
    first.insert(
        PARENT,
        "Revisa la autenticación y reparte el trabajo: tests en Codex, resumen en Gemini".into(),
    );

    // a finished run: long worktree path, three files, a summary with paths, approvals with long
    // commands, a profile and the limits the harness recorded
    let mut done = run(DONE, "codex", "done", now - 150_000, Some(now - 140_000));
    done["profile"] = json!("Tests de regresión del módulo de sesiones");
    done["worktree_path"] = json!(LONG_PATH);
    done["final_prompt"] = json!(
        "HARD RULES\n- Solo lectura fuera del worktree\n- No ejecutes comandos de red\n\nArregla la expiración de sesión en crates/auth/src/session.rs y añade pruebas en crates/auth/tests/expiry.rs. Cita archivo y línea de cada cambio."
    );
    done["limits"] = json!({
        "permission": "accept-edits", "depth": 1, "timeout_secs": 900,
        "budget_tokens": 200000, "worktree": true, "approvals": "allowlist",
        "auto_approved": 7
    });
    done["approvals"] = json!([
        {"tool": "Bash", "detail": LONG_COMMAND, "decision": "allowed"},
        {"tool": "Bash", "detail": "cargo test -p auth --lib -- --nocapture", "decision": "always"},
        {"tool": "selachi:apply_changes", "detail": LONG_PATH, "decision": "denied"},
        {"tool": "Write", "detail": "crates/auth/src/session.rs", "decision": "expired"},
    ]);
    done["result"] = json!({
        "summary": "Añadí tres pruebas de expiración de sesión en crates/auth/tests/expiry.rs y arreglé un off-by-one en `Session::is_expired` (crates/auth/src/session.rs:128).",
        "notes": ["Se omitió crates/auth/tests/legacy_tokens.rs: depende de un servicio externo que no está disponible en el worktree."],
        "files_changed": ["crates/auth/src/session.rs", "crates/auth/tests/session.rs", "crates/auth/tests/expiry.rs"],
        "diff_stat": {"files": 3, "insertions": 41, "deletions": 6,
            "text": " crates/auth/src/session.rs       | 14 ++++++++------\n crates/auth/tests/expiry.rs        | 22 ++++++++++++++++++++++\n crates/auth/tests/session.rs       |  9 +++++----\n 3 files changed, 41 insertions(+), 6 deletions(-)"},
        "usage": {"billable": 44200}, "cost": {"usd": 0.31, "exact": false},
    });
    save(DONE, &done);
    threads.push(thread(
        DONE,
        "Revisa los tests de auth",
        AgentKind::Codex,
        Some(PARENT),
    ));
    first.insert(DONE, "Arregla la expiración de sesión en crates/auth/src/session.rs y añade pruebas en crates/auth/tests/expiry.rs. Cita archivo y línea de cada cambio.".into());

    // a running run with an events log
    let running = run(RUNNING, "opencode", "running", now - 45_000, None);
    save(RUNNING, &running);
    threads.push(thread(
        RUNNING,
        "Resumen del módulo de sesiones",
        AgentKind::OpenCode,
        Some(PARENT),
    ));
    first.insert(
        RUNNING,
        "Resume el módulo de sesiones y lista sus puntos de entrada".into(),
    );
    super::super::super::demos::write_demo_events(
        &agent_harness::Registry::new(dir.path()),
        ThreadId(RUNNING),
        now,
    );

    // eight more `agy` runs like the harness records them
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
        let id = 10 + i as i64;
        let started = now - (20 - 2 * i as i64) * 60_000;
        let (status, finished) = if i >= 6 {
            ("running", None)
        } else if i == 2 {
            ("error", Some(started + 90_000))
        } else {
            ("done", Some(started + 90_000))
        };
        let mut v = run(id, "agy", status, started, finished);
        v["result"] = json!({"summary": "Sin hallazgos", "usage": {"billable": 8000 + 2000 * i}});
        save(id, &v);
        threads.push(thread(
            id,
            "agy: tarea de ejemplo",
            AgentKind::Acp {
                command: "agy acp".into(),
            },
            Some(PARENT),
        ));
        first.insert(
            id,
            format!("HARD RULES\n- Solo lectura\n\n{task}. Cita archivo y línea."),
        );
    }

    if team {
        super::super::super::demos::seed_team_in(
            dir.path(),
            ThreadId(PARENT),
            ThreadId(DONE),
            ThreadId(RUNNING),
        );
    }
    Fixture {
        source: Arc::new(FakeSource { threads, first }),
        runs_dir,
        now,
        _dir: dir,
    }
}

// ---------------------------------------------------------------------------------------------
// Rig: a shell whose map provider hands the views out
// ---------------------------------------------------------------------------------------------

struct Provider {
    inner: AgentMapPanelProvider,
    views: Rc<RefCell<Vec<Entity<AgentMapView>>>>,
}

impl PanelProvider for Provider {
    fn id(&self) -> PanelId {
        self.inner.id()
    }
    fn title(&self) -> SharedString {
        self.inner.title()
    }
    fn icon(&self) -> ui_kit::Icon {
        self.inner.icon()
    }
    fn allowed_zones(&self) -> &'static [PanelZone] {
        self.inner.allowed_zones()
    }
    fn build(&self, ctx: PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
        let view = self.inner.build(ctx, window, cx);
        if let Ok(v) = view.clone().downcast::<AgentMapView>() {
            self.views.borrow_mut().push(v);
        }
        view
    }
    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.inner.context_changed(view, ctx, window, cx)
    }
}

struct Env {
    rig: Rig,
    model: Entity<AgentMapModel>,
    views: Rc<RefCell<Vec<Entity<AgentMapView>>>>,
    fx: Fixture,
}

fn env(cx: &mut TestAppContext, team: bool) -> (Env, &mut VisualTestContext) {
    // the harness' own folder layout: <data dir>/agent-runs
    let fx = fixture(team);
    let (rig, vcx) = rig(cx, false);
    add_tab(&rig, vcx, "uno", None);
    let views = Rc::new(RefCell::new(Vec::new()));
    let source: Arc<dyn SessionSource> = fx.source.clone();
    let runs = fx.runs_dir.clone();
    let model = vcx.update(|_, cx| {
        let model = cx.new(|_| AgentMapModel::new(source, runs));
        let provider = Provider {
            inner: AgentMapPanelProvider::new(model.clone()),
            views: views.clone(),
        };
        cx.update_global::<PanelRegistry, _>(|r, _| r.register(provider));
        model
    });
    (
        Env {
            rig,
            model,
            views,
            fx,
        },
        vcx,
    )
}

fn pump(vcx: &mut VisualTestContext) {
    vcx.executor().allow_parking();
    for _ in 0..4 {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }
}

/// Real time for the background load of the map (file reads happen off the main thread).
fn wait_loaded(env: &Env, vcx: &mut VisualTestContext) {
    vcx.executor().allow_parking();
    for _ in 0..400 {
        vcx.run_until_parked();
        let ready = vcx.update(|_, cx| {
            let m = env.model.read(cx);
            m.is_loaded() && m.forest().nodes.len() >= 11
        });
        if ready {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("the map never loaded the fixture");
}

fn view(env: &Env) -> Entity<AgentMapView> {
    env.views
        .borrow()
        .last()
        .cloned()
        .expect("the map view was built")
}

fn dock_at(env: &Env, vcx: &mut VisualTestContext, width: f32) {
    vcx.update(|_, cx| {
        env.rig.shell.update(cx, |s, cx| {
            s.splits.right_w = Some(width);
            s.refresh(cx);
        })
    });
}

fn thread_key(id: i64) -> NodeKey {
    NodeKey::Thread(ThreadId(id))
}

/// Puts the map in the state a scenario wants.
struct Scene {
    name: &'static str,
    mode: MapMode,
    select: Option<NodeKey>,
    tab: InspectorTab,
    organize: bool,
}

fn apply(env: &Env, vcx: &mut VisualTestContext, s: &Scene) {
    let view = view(env);
    vcx.update(|_, cx| {
        env.model.update(cx, |m, cx| {
            m.update_prefs(|p| p.mode = s.mode, cx);
            m.select(s.select.clone(), cx);
            m.set_inspector_tab(s.tab, cx);
        });
        view.update(cx, |v, cx| v.set_options_open(s.organize, cx));
    });
    pump(vcx);
}

/// `SELACHI_SCENE=<substring>` narrows a run to the matching scenes (debugging).
fn wanted(name: &str) -> bool {
    std::env::var("SELACHI_SCENE")
        .ok()
        .is_none_or(|w| name.contains(&w))
}

fn scenes() -> Vec<Scene> {
    vec![
        Scene {
            name: "tree",
            mode: MapMode::Tree,
            select: None,
            tab: InspectorTab::Summary,
            organize: false,
        },
        Scene {
            name: "tree + Organizar",
            mode: MapMode::Tree,
            select: None,
            tab: InspectorTab::Summary,
            organize: true,
        },
        Scene {
            name: "graph",
            mode: MapMode::Graph,
            select: None,
            tab: InspectorTab::Summary,
            organize: false,
        },
        Scene {
            name: "timeline",
            mode: MapMode::Timeline,
            select: None,
            tab: InspectorTab::Summary,
            organize: false,
        },
        Scene {
            name: "inspector: finished run, Resumen",
            mode: MapMode::Tree,
            select: Some(thread_key(DONE)),
            tab: InspectorTab::Summary,
            organize: false,
        },
        Scene {
            name: "inspector: finished run, Prompt",
            mode: MapMode::Tree,
            select: Some(thread_key(DONE)),
            tab: InspectorTab::Prompt,
            organize: false,
        },
        Scene {
            name: "inspector: running run, Resumen",
            mode: MapMode::Tree,
            select: Some(thread_key(RUNNING)),
            tab: InspectorTab::Summary,
            organize: false,
        },
        Scene {
            name: "inspector: running run, Actividad",
            mode: MapMode::Tree,
            select: Some(thread_key(RUNNING)),
            tab: InspectorTab::Activity,
            organize: false,
        },
        Scene {
            name: "inspector over the graph",
            mode: MapMode::Graph,
            select: Some(thread_key(DONE)),
            tab: InspectorTab::Summary,
            organize: false,
        },
        Scene {
            name: "inspector over the timeline",
            mode: MapMode::Timeline,
            select: Some(thread_key(DONE)),
            tab: InspectorTab::Summary,
            organize: false,
        },
    ]
}

fn audit(label: &str, width: f32, frame: &Frame, bad: &mut Vec<String>) {
    dump(&format!("{label} at {width}px"), frame);
    let at = |what: &str| format!("{label} at {width}px: {what}");
    if !frame.settled {
        bad.push(at("the layout never settled"));
    }
    ui_kit::layout_audit::check_texts(&at, &frame.texts, true, bad);
    audit_scene(&at, frame, "agentmap", &["agentmap-flow"], bad);
}

fn report(bad: Vec<String>) {
    let mut bad = bad;
    bad.sort();
    bad.dedup();
    assert!(
        bad.is_empty(),
        "{} layout problems in the subagent map:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

#[gpui::test]
fn the_docked_map_lays_out_cleanly_in_the_real_shell(cx: &mut TestAppContext) {
    let (env, vcx) = env(cx, false);
    let mut bad = Vec::new();
    vcx.simulate_resize(gpui::size(gpui::px(1500.0), gpui::px(1100.0)));
    vcx.update(|_, cx| {
        env.model
            .update(cx, |m, cx| m.set_root(Some(thread_key(PARENT)), cx))
    });
    vcx.update(|_, cx| {
        env.rig.shell.update(cx, |s, cx| {
            s.toggle_right_panel(PanelId::new(ui_agentmap::PANEL_ID), cx)
        })
    });
    wait_loaded(&env, vcx);
    for width in [240.0, 360.0, 480.0, 640.0] {
        dock_at(&env, vcx, width);
        for scene in scenes().into_iter().filter(|s| wanted(s.name)) {
            apply(&env, vcx, &scene);
            let frame = measure(vcx, 1500.0, 1100.0);
            audit(
                &format!("docked map, {}", scene.name),
                width,
                &frame,
                &mut bad,
            );
        }
    }
    let _ = env.fx.now;
    report(bad);
}

#[gpui::test]
fn the_map_tab_lays_out_cleanly_in_the_real_shell(cx: &mut TestAppContext) {
    let (env, vcx) = env(cx, false);
    let mut bad = Vec::new();
    vcx.update(|_, cx| {
        env.model
            .update(cx, |m, cx| m.set_root(Some(thread_key(PARENT)), cx))
    });
    vcx.update(|window, cx| {
        env.rig
            .shell
            .update(cx, |s, cx| s.open_agentmap_tab(window, cx))
    });
    wait_loaded(&env, vcx);
    for pane in [900.0, 1300.0] {
        let window = window_for_pane(&env.rig, vcx, pane);
        vcx.simulate_resize(gpui::size(gpui::px(window), gpui::px(1100.0)));
        for scene in scenes().into_iter().filter(|s| wanted(s.name)) {
            apply(&env, vcx, &scene);
            let frame = measure(vcx, window, 1100.0);
            audit(&format!("map tab, {}", scene.name), pane, &frame, &mut bad);
        }
    }
    report(bad);
}

/// `SELACHI_LAYOUT_DUMP=<scene substring>`: prints the regions and widgets of the matching scenes.
fn dump(label: &str, frame: &Frame) {
    let Some(want) = std::env::var_os("SELACHI_LAYOUT_DUMP") else {
        return;
    };
    if !label.contains(want.to_string_lossy().as_ref()) {
        return;
    }
    eprintln!("=== {label}");
    for b in &frame.boxes {
        eprintln!("  {:?} `{}` {:?}", b.kind, b.label, b.bounds);
    }
    for t in &frame.texts {
        eprintln!(
            "  text `{}` rows {} box {:?} painted {:?}",
            t.text.replace('\n', "|"),
            t.rows,
            t.bounds,
            t.painted_width
        );
    }
}

/// The scenes of a map with a team run: every node of the team (the group and its roles) with its
/// inspector, in the tree, the graph and the timeline.
fn team_scenes(env: &Env, vcx: &mut VisualTestContext) -> Vec<Scene> {
    let keys: Vec<NodeKey> = vcx.update(|_, cx| {
        env.model
            .read(cx)
            .forest()
            .nodes
            .iter()
            .filter(|n| n.team_group().is_some() || n.team_role().is_some())
            .map(|n| n.key.clone())
            .collect()
    });
    assert!(
        keys.len() >= 4,
        "the team shows its group and roles: {keys:?}"
    );
    let mut v: Vec<Scene> = [
        ("team: tree", MapMode::Tree),
        ("team: graph", MapMode::Graph),
        ("team: timeline", MapMode::Timeline),
    ]
    .into_iter()
    .map(|(name, mode)| Scene {
        name,
        mode,
        select: None,
        tab: InspectorTab::Summary,
        organize: false,
    })
    .collect();
    for k in keys {
        v.push(Scene {
            name: "team: inspector of a node",
            mode: MapMode::Tree,
            select: Some(k),
            tab: InspectorTab::Summary,
            organize: false,
        });
    }
    v
}

#[gpui::test]
fn a_map_with_a_team_lays_out_cleanly_in_the_real_shell(cx: &mut TestAppContext) {
    let (env, vcx) = env(cx, true);
    let mut bad = Vec::new();
    vcx.simulate_resize(gpui::size(gpui::px(1500.0), gpui::px(1100.0)));
    vcx.update(|_, cx| {
        env.model
            .update(cx, |m, cx| m.set_root(Some(thread_key(PARENT)), cx))
    });
    vcx.update(|_, cx| {
        env.rig.shell.update(cx, |s, cx| {
            s.toggle_right_panel(PanelId::new(ui_agentmap::PANEL_ID), cx)
        })
    });
    wait_loaded(&env, vcx);
    let scenes = team_scenes(&env, vcx);
    for width in [240.0, 360.0, 520.0] {
        dock_at(&env, vcx, width);
        for scene in &scenes {
            apply(&env, vcx, scene);
            let frame = measure(vcx, 1500.0, 1100.0);
            audit(
                &format!("docked map, {}", scene.name),
                width,
                &frame,
                &mut bad,
            );
        }
    }
    report(bad);
}
