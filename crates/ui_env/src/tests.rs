//! Behaviour tests: the classification of cells and the panel in a real test window. Values in
//! these tests are fake and short-lived; the assertions check masking, marks and the hand-off.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gpui::{TestAppContext, VisualTestContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use secrets_core::MASK;
use theme::Theme;
use ui_kit::testing::{click_id, open_window};

use crate::snapshot::{CellKind, Risk, load};
use crate::view::{EnvPanel, OpenTerminalFn, cell_label, file_label};

const FAKE: &str = "valor-falso-de-prueba";

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

#[test]
fn masked_cells_never_contain_the_value() {
    let shown = cell_label(CellKind::Value, Some(FAKE), false);
    assert_eq!(shown, MASK);
    assert!(!shown.contains(FAKE));
    assert_eq!(cell_label(CellKind::Value, Some(FAKE), true), FAKE);
    assert_eq!(cell_label(CellKind::Value, Some(""), true), "(vacío)");
    assert_eq!(cell_label(CellKind::Missing, None, false), "falta");
    assert_eq!(cell_label(CellKind::Extra, Some(FAKE), false), "sobra");
    assert_eq!(cell_label(CellKind::Absent, None, false), "—");
}

#[test]
fn column_titles_are_short() {
    assert_eq!(file_label(".env"), "base");
    assert_eq!(file_label(".env.local"), "local");
    assert_eq!(file_label(".env.example"), "example");
}

#[test]
fn the_table_marks_gaps_against_the_template() {
    let dir = project(&[
        (".env.example", "API_KEY=\nDB_URL=\n"),
        (".env", &format!("API_KEY={FAKE}\nEXTRA_ONE=x\n")),
    ]);
    let snap = load(dir.path());
    let env = snap.files.iter().position(|f| f.name == ".env").unwrap();
    assert_eq!(snap.cell("API_KEY", env), CellKind::Value);
    assert_eq!(snap.cell("DB_URL", env), CellKind::Missing, "falta en .env");
    assert_eq!(
        snap.cell("EXTRA_ONE", env),
        CellKind::Extra,
        "sobra frente a la plantilla"
    );
    let example = snap
        .files
        .iter()
        .position(|f| f.name == ".env.example")
        .unwrap();
    assert_eq!(snap.cell("DB_URL", example), CellKind::Value);
    assert_eq!(snap.cell("NOPE", example), CellKind::Absent);
}

#[test]
fn a_folder_outside_git_has_no_risks_and_templates_never_count() {
    let dir = project(&[(".env", "A=1\n"), (".env.example", "A=\n")]);
    let snap = load(dir.path());
    assert!(snap.risks().is_empty(), "no repository, nothing to publish");
    assert_eq!(snap.launch_vars, vec![("A".to_string(), "1".to_string())]);
}

fn ctx(root: &Path) -> PanelCtx {
    let mut ctx = PanelCtx::new(PanelZone::Right, WidthClass::Regular, Theme::dark());
    ctx.project_root = Some(root.to_path_buf());
    ctx
}

type Opened = Rc<RefCell<Option<(std::path::PathBuf, Vec<(String, String)>)>>>;

fn open_panel<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (gpui::Entity<EnvPanel>, Opened, &'a mut VisualTestContext) {
    cx.update(|cx| {
        cx.text_system().add_fonts(theme::fonts::embedded()).ok();
    });
    let opened: Opened = Rc::new(RefCell::new(None));
    let sink = opened.clone();
    let on_open: OpenTerminalFn = Rc::new(move |root, vars, _cx| {
        *sink.borrow_mut() = Some((root, vars));
    });
    let context = ctx(root);
    let (panel, vcx) = open_window(cx, move |_, cx| EnvPanel::new(context, on_open, cx));
    vcx.run_until_parked();
    (panel, opened, vcx)
}

#[gpui::test]
async fn the_panel_loads_the_project_and_masks_values(cx: &mut TestAppContext) {
    let dir = project(&[
        (".env.example", "API_KEY=\nDB_URL=\n"),
        (".env", &format!("API_KEY={FAKE}\n")),
    ]);
    let (panel, _opened, vcx) = open_panel(cx, dir.path());
    let files = panel.read_with(vcx, |p, _| {
        p.state
            .snapshot()
            .map(|s| s.files.iter().map(|f| f.name.clone()).collect::<Vec<_>>())
    });
    assert_eq!(
        files,
        Some(vec![".env".to_string(), ".env.example".to_string()])
    );
    assert!(panel.read_with(vcx, |p, _| p.state.revealed().is_none()));
}

#[gpui::test]
async fn one_click_reveals_one_value(cx: &mut TestAppContext) {
    let dir = project(&[
        (".env.example", "API_KEY=\n"),
        (".env", &format!("API_KEY={FAKE}\n")),
    ]);
    let (panel, _opened, vcx) = open_panel(cx, dir.path());
    click_id(vcx, "env-cell-0-API_KEY");
    vcx.run_until_parked();
    let revealed = panel.read_with(vcx, |p, _| {
        p.state
            .revealed()
            .map(|(f, k)| (f.to_string(), k.to_string()))
    });
    assert_eq!(revealed, Some((".env".to_string(), "API_KEY".to_string())));

    click_id(vcx, "env-cell-0-API_KEY");
    vcx.run_until_parked();
    assert!(panel.read_with(vcx, |p, _| p.state.revealed().is_none()));
}

#[gpui::test]
async fn the_terminal_action_hands_over_the_project_variables(cx: &mut TestAppContext) {
    let dir = project(&[
        (".env", &format!("API_KEY={FAKE}\n")),
        (".env.local", "EXTRA=1\n"),
    ]);
    let (_panel, opened, vcx) = open_panel(cx, dir.path());
    click_id(vcx, "env-open");
    vcx.run_until_parked();
    let (root, vars) = opened
        .borrow()
        .clone()
        .expect("the host was asked to open a terminal");
    assert_eq!(root, dir.path());
    assert_eq!(
        vars,
        vec![
            ("API_KEY".to_string(), FAKE.to_string()),
            ("EXTRA".to_string(), "1".to_string()),
        ]
    );
}

#[gpui::test]
async fn gitignore_change_waits_for_confirmation(cx: &mut TestAppContext) {
    let dir = project(&[(".env", &format!("API_KEY={FAKE}\n"))]);
    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["init", "-q"])
        .status();
    if !init.is_ok_and(|s| s.success()) {
        return; // git is not installed here: the git paths are covered by secrets_core tests
    }
    let (panel, _opened, vcx) = open_panel(cx, dir.path());
    click_id(vcx, "env-ignore-.env");
    vcx.run_until_parked();
    assert_eq!(
        panel.read_with(vcx, |p, _| p.state.pending_gitignore().map(str::to_string)),
        Some(".env".to_string())
    );
    assert!(
        !dir.path().join(".gitignore").exists(),
        "nothing written before confirming"
    );

    click_id(vcx, "env-ignore-ok");
    vcx.run_until_parked();
    let text = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert_eq!(text, "/.env\n");
    assert!(panel.read_with(vcx, |p, _| p.state.pending_gitignore().is_none()));
    assert!(
        panel.read_with(vcx, |p, _| p
            .state
            .snapshot()
            .is_some_and(|s| s.risks().iter().all(|(_, r)| *r != Risk::NotIgnored))),
        "the warning goes away after the reload"
    );
}

#[gpui::test]
async fn the_variable_list_is_idle_at_rest(cx: &mut TestAppContext) {
    // The rows sit in a reflow list: once they have settled, nothing asks for frames.
    let dir = project(&[
        (".env.example", "API_KEY=\nDB=\n"),
        (".env", &format!("API_KEY={FAKE}\nDB=x\n")),
    ]);
    let (_panel, _opened, vcx) = open_panel(cx, dir.path());
    ui_kit::motion::testing::settle(vcx);
    ui_kit::motion::testing::assert_idle(vcx);
}

#[gpui::test]
async fn right_click_on_a_variable_row_opens_its_menu(cx: &mut TestAppContext) {
    let dir = project(&[
        (".env.example", "API_KEY=\n"),
        (".env", &format!("API_KEY={FAKE}\n")),
    ]);
    let (panel, _opened, vcx) = open_panel(cx, dir.path());
    let row = ui_kit::testing::bounds_of(vcx, "ctx-env-API_KEY").expect("row painted");
    vcx.simulate_mouse_down(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.run_until_parked();
    ui_kit::motion::testing::render_frame(vcx);
    assert!(ui_kit::testing::bounds_of(vcx, "ctx-env-API_KEY-menu-copy-name").is_some());
    click_id(vcx, "ctx-env-API_KEY-menu-reveal-0");
    vcx.run_until_parked();
    assert_eq!(
        panel.read_with(vcx, |p, _| p.state.revealed().map(|(_, k)| k.to_string())),
        Some("API_KEY".to_string())
    );
}
