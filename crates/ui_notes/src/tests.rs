//! Tests of the notes model and panel: create, search, save (autosave), pin, rename, delete,
//! capture and the palette's `note:` syntax. Hosts with real windows are covered by the captures
//! taken with the demo, not here.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use notes_core::NoteSource;
use tempfile::TempDir;
use theme::Theme;

use crate::palette::{NoteTarget, capture_text, parse_send_action};
use crate::view::snippet;
use crate::{NoteScope, NotesEvent, NotesModel, NotesPanel};

/// A project root and a global folder, both inside a temp dir.
struct Dirs {
    _tmp: TempDir,
    project: PathBuf,
    global: PathBuf,
}

fn dirs() -> Dirs {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("proyecto");
    let global = tmp.path().join("global");
    fs::create_dir_all(&project).unwrap();
    Dirs {
        _tmp: tmp,
        project,
        global,
    }
}

fn model(cx: &mut TestAppContext, d: &Dirs) -> Entity<NotesModel> {
    let global = d.global.clone();
    let project = d.project.clone();
    let model = cx.new(|_| NotesModel::new(global));
    model.update(cx, |m, cx| m.set_project_root(Some(project), cx));
    cx.run_until_parked();
    model
}

fn events(cx: &mut TestAppContext, model: &Entity<NotesModel>) -> Rc<RefCell<Vec<NotesEvent>>> {
    let seen: Rc<RefCell<Vec<NotesEvent>>> = Rc::default();
    let sink = seen.clone();
    cx.update(|cx| {
        cx.subscribe(model, move |_, ev: &NotesEvent, _| {
            sink.borrow_mut().push(ev.clone());
        })
        .detach();
    });
    seen
}

fn titles(model: &Entity<NotesModel>, cx: &TestAppContext) -> Vec<(String, NoteScope)> {
    model.read_with(cx, |m, _| {
        m.entries()
            .iter()
            .map(|e| (e.note.title.clone(), e.scope))
            .collect()
    })
}

#[gpui::test]
fn create_lists_in_the_right_scope(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    m.update(cx, |m, cx| {
        m.create(NoteScope::Project, "Plan", cx).unwrap();
        m.create(NoteScope::Global, "Ideas", cx).unwrap();
    });
    cx.run_until_parked();
    let mut got = titles(&m, cx);
    got.sort();
    assert_eq!(
        got,
        vec![
            ("Ideas".to_string(), NoteScope::Global),
            ("Plan".to_string(), NoteScope::Project)
        ]
    );
    assert!(d.project.join(".selachi/notes/Plan.md").exists());
    assert!(d.global.join("Ideas.md").exists());
}

#[gpui::test]
fn capture_goes_to_project_or_bandeja(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let (path, scope) = m
        .update(cx, |m, cx| m.capture("revisar el parser", cx))
        .unwrap();
    assert_eq!(scope, NoteScope::Project);
    assert!(path.starts_with(d.project.join(".selachi/notes")));
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("revisar el parser")
    );

    // Without a project the capture lands in the global folder as "Bandeja".
    m.update(cx, |m, cx| m.set_project_root(None, cx));
    cx.run_until_parked();
    let (path, scope) = m.update(cx, |m, cx| m.capture("comprar pan", cx)).unwrap();
    assert_eq!(scope, NoteScope::Global);
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("Bandeja ")
    );
    assert!(path.starts_with(&d.global));
}

#[gpui::test]
fn rename_pin_and_delete_go_through_the_folder(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "uno", cx))
        .unwrap();
    cx.run_until_parked();
    m.update(cx, |m, cx| m.set_pinned(&path, true, cx).unwrap());
    cx.run_until_parked();
    assert!(m.read_with(cx, |m, _| m.entries()[0].note.pinned));
    let renamed = m.update(cx, |m, cx| m.rename(&path, "dos", cx)).unwrap();
    cx.run_until_parked();
    assert_eq!(renamed.file_name().unwrap(), "dos.md");
    assert_eq!(titles(&m, cx)[0].0, "dos");
    m.update(cx, |m, cx| m.delete(&renamed, cx).unwrap());
    cx.run_until_parked();
    assert!(titles(&m, cx).is_empty());
}

#[gpui::test]
fn find_resolves_links_across_scopes(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    m.update(cx, |m, cx| {
        m.create(NoteScope::Global, "Ideas", cx).unwrap();
    });
    cx.run_until_parked();
    let hit = m.read_with(cx, |m, _| m.find("ideas").map(|e| e.note.title.clone()));
    assert_eq!(hit.as_deref(), Some("Ideas"));
    assert!(m.read_with(cx, |m, _| m.find("nada").is_none()));
}

#[gpui::test]
fn panel_search_filters_by_title_and_body(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Compras", cx))
        .unwrap();
    fs::write(&path, "pan, leche, vino").unwrap();
    m.update(cx, |m, cx| {
        m.create(NoteScope::Project, "Plan de release", cx)
    })
    .unwrap();
    cx.run_until_parked();

    let (panel, vcx) = cx.add_window_view({
        let m = m.clone();
        move |_, cx| NotesPanel::new(m, Theme::dark(), cx)
    });
    let all = panel.read_with(vcx, |p, app| p.visible_count(app));
    assert_eq!(all, 2);
    panel.update(vcx, |p, cx| p.set_query("leche", cx));
    assert_eq!(panel.read_with(vcx, |p, app| p.visible_count(app)), 1);
    panel.update(vcx, |p, cx| p.set_query("plan rel", cx));
    assert_eq!(panel.read_with(vcx, |p, app| p.visible_count(app)), 1);
    panel.update(vcx, |p, cx| p.set_query("zzzz", cx));
    assert_eq!(panel.read_with(vcx, |p, app| p.visible_count(app)), 0);
}

#[gpui::test]
fn editor_autosaves_after_a_pause(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Diario", cx))
        .unwrap();
    cx.run_until_parked();
    let (panel, vcx) = cx.add_window_view({
        let m = m.clone();
        move |_, cx| NotesPanel::new(m, Theme::dark(), cx)
    });
    let open_path = path.clone();
    panel.update_in(vcx, |p, window, cx| {
        p.open_note(open_path, NoteScope::Project, window, cx)
    });
    let editor = panel.read_with(vcx, |p, app| p.editor_text(app).is_some());
    assert!(editor);
    panel.update_in(vcx, |p, _, cx| {
        let text = "hoy migré el panel";
        p.insert_for_test(text, cx);
    });
    // Nothing on disk until the pause has passed.
    assert_eq!(fs::read_to_string(&path).unwrap(), "");
    vcx.executor().advance_clock(Duration::from_secs(2));
    vcx.run_until_parked();
    assert_eq!(fs::read_to_string(&path).unwrap(), "hoy migré el panel");
    assert!(!panel.read_with(vcx, |p, _| p.is_dirty()));
    // The model's copy follows the save (search sees the new text).
    let body = m.read_with(vcx, |m, _| m.entries()[0].note.body.clone());
    assert_eq!(body, "hoy migré el panel");
}

#[gpui::test]
fn quick_note_opens_a_dated_empty_note(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let (path, scope) = m.update(cx, |m, cx| m.quick_note(cx)).unwrap();
    assert_eq!(scope, NoteScope::Project);
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("Nota 20")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "");
    let _: &Path = &path;
}

#[test]
fn note_colon_syntax_is_recognised() {
    assert_eq!(
        capture_text("note: revisar el parser"),
        Some("revisar el parser")
    );
    assert_eq!(capture_text("  NOTA:   algo  "), Some("algo"));
    assert_eq!(capture_text("note:"), None);
    assert_eq!(capture_text("nota:   "), None);
    assert_eq!(capture_text("notes are great"), None);
    assert_eq!(capture_text("tab new"), None);
}

#[test]
fn snippet_skips_blank_lines_and_headings() {
    assert_eq!(
        snippet(
            "

# Título
cuerpo"
        ),
        "cuerpo"
    );
    assert_eq!(snippet("# Solo título"), "Solo título");
    assert_eq!(snippet(""), "");
    assert_eq!(snippet("   "), "");
}

#[test]
fn palette_offers_a_capture_row_only_for_note_colon() {
    use ui_palette::{Cancel, PaletteEvent, PaletteSource, Scope, SourceCtx, SourceQuery};
    let ctx = SourceCtx::default();
    let cancel = Cancel::new();
    let run = |text: &str| {
        crate::NotesSource.query(&SourceQuery {
            text,
            scope: Scope::All,
            limit: 5,
            ctx: &ctx,
            cancel: &cancel,
        })
    };
    assert!(run("tab nueva").is_empty());
    let rows = run("note: revisar el parser");
    assert_eq!(rows.len(), 1);
    match &rows[0].primary.kind {
        ui_palette::ActionKind::Emit(PaletteEvent::Action(id)) => {
            assert_eq!(id.as_ref(), "notes.capture:revisar el parser");
        }
        other => panic!("unexpected action {other:?}"),
    }
}

#[gpui::test]
fn append_writes_the_block_and_emits_changed(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let seen = events(cx, &m);
    let (path, scope) = m
        .update(cx, |m, cx| {
            m.append(
                None,
                "revisar el traspaso",
                NoteSource::chat("2026-12-04 10:32"),
                cx,
            )
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(scope, NoteScope::Project);
    assert_eq!(path.file_name().unwrap(), "inbox.md");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "> desde chat · 2026-12-04 10:32\n\nrevisar el traspaso\n"
    );
    assert!(
        seen.borrow()
            .iter()
            .any(|e| matches!(e, NotesEvent::Changed))
    );
}

#[gpui::test]
fn send_events_carry_the_text_and_root(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let seen = events(cx, &m);
    m.update(cx, |m, cx| m.send_text("contexto", cx));
    m.update(cx, |m, cx| m.send_to_terminal("cargo test", cx));
    m.update(cx, |m, cx| {
        m.request_assign_task(d.project.join(".selachi/notes/a.md"), 3, "tarea", cx)
    });
    let got = seen.borrow().clone();
    assert_eq!(
        got,
        vec![
            NotesEvent::SendText {
                text: "contexto".into(),
                root: Some(d.project.clone())
            },
            NotesEvent::SendToTerminal {
                text: "cargo test".into()
            },
            NotesEvent::AssignTask {
                note: d.project.join(".selachi/notes/a.md"),
                line: 3,
                text: "tarea".into(),
                root: Some(d.project.clone())
            },
        ]
    );
}

#[gpui::test]
fn open_thread_is_asked_for_by_a_task_pill(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let seen = events(cx, &m);
    m.update(cx, |m, cx| m.open_thread(7, cx));
    assert_eq!(
        seen.borrow().clone(),
        vec![NotesEvent::OpenThread { thread: 7 }]
    );
}

#[gpui::test]
fn toggle_and_assign_rewrite_the_note(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Lista", cx))
        .unwrap();
    fs::write(&path, "- [ ] abierta\n- [x] hecha\n").unwrap();
    m.update(cx, |m, cx| m.reload(cx));
    cx.run_until_parked();

    assert!(
        m.update(cx, |m, cx| m.assign_task(&path, 0, "Hilo 2", 2, cx))
            .unwrap()
    );
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "- [ ] abierta (agente: Hilo 2) [#2](selachi://thread/2)\n- [x] hecha\n"
    );
    assert!(m.update(cx, |m, cx| m.toggle_task(&path, 0, cx)).unwrap());
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "- [x] abierta (agente: Hilo 2) [#2](selachi://thread/2)\n- [x] hecha\n"
    );
    // A line that is not a task is a no-op, not an error.
    assert!(!m.update(cx, |m, cx| m.toggle_task(&path, 5, cx)).unwrap());
}

#[gpui::test]
fn complete_task_checks_an_open_task_only_once(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Lista", cx))
        .unwrap();
    fs::write(&path, "- [ ] abierta\n- [x] hecha\n").unwrap();
    m.update(cx, |m, cx| m.reload(cx));
    cx.run_until_parked();

    assert!(m.update(cx, |m, cx| m.complete_task(&path, 0, cx)).unwrap());
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "- [x] abierta\n- [x] hecha\n"
    );
    assert!(!m.update(cx, |m, cx| m.complete_task(&path, 0, cx)).unwrap());
    assert!(!m.update(cx, |m, cx| m.complete_task(&path, 5, cx)).unwrap());
}

#[gpui::test]
fn panel_lists_the_open_tasks_of_the_project(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Lista", cx))
        .unwrap();
    fs::write(&path, "- [ ] abierta\n- [x] hecha\n- [ ] otra\n").unwrap();
    m.update(cx, |m, cx| m.reload(cx));
    cx.run_until_parked();
    let (panel, vcx) = cx.add_window_view({
        let m = m.clone();
        move |_, cx| NotesPanel::new(m, Theme::dark(), cx)
    });
    assert_eq!(panel.read_with(vcx, |p, app| p.open_task_count(app)), 2);
}

#[gpui::test]
fn task_with_attached_query_persists_and_paints_sql_with_open_in_dronte(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    m.update(cx, |m, cx| {
        m.add_query_task(
            NoteScope::Project,
            "Tareas",
            "Revisar pedidos",
            "SELECT * FROM pedidos WHERE total > 0",
            Some("Local facturación"),
            cx,
        )
    })
    .unwrap();
    cx.run_until_parked();
    let path = d.project.join(".selachi").join("notes").join("Tareas.md");
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.contains("- [ ] Revisar pedidos"), "{raw}");
    assert!(
        raw.contains("```sql conexion:Local%20facturaci%C3%B3n"),
        "{raw}"
    );
    assert!(
        raw.contains("SELECT * FROM pedidos WHERE total > 0"),
        "{raw}"
    );
    // A second task with the same note appends to it instead of creating another note.
    m.update(cx, |m, cx| {
        m.add_query_task(
            NoteScope::Project,
            "Tareas",
            "Contar clientes",
            "SELECT count(*) FROM clientes",
            None,
            cx,
        )
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        fs::read_dir(d.project.join(".selachi").join("notes"))
            .unwrap()
            .count(),
        1
    );
    // The rendered Tareas section has the read-only SQL block and its «Abrir en Dronte» button.
    let global = d.global.clone();
    let root = d.project.clone();
    let fresh = cx.new(|_| NotesModel::new(global));
    fresh.update(cx, |m, cx| m.set_project_root(Some(root), cx));
    cx.run_until_parked();
    let (panel, vcx) = open_panel(cx, &fresh);
    assert!(ui_kit::testing::bounds_of(vcx, "notes-task-query").is_some());
    assert!(ui_kit::testing::bounds_of(vcx, "notes-task-dronte-0").is_some());
    let seen: Rc<RefCell<Vec<NotesEvent>>> = Rc::default();
    let sink = seen.clone();
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(&fresh, move |_, ev: &NotesEvent, _| {
            sink.borrow_mut().push(ev.clone())
        })
    });
    let presence = ui_chat::DrontePresence::new();
    presence.set(true);
    vcx.update(|_, cx| cx.set_global(presence));
    panel.update(vcx, |_, cx| cx.notify());
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    ui_kit::testing::click_id(vcx, "notes-task-dronte-0");
    vcx.run_until_parked();
    assert!(
        seen.borrow().iter().any(|ev| matches!(
            ev,
            NotesEvent::OpenInDronte { sql, connection }
                if sql == "SELECT * FROM pedidos WHERE total > 0"
                    && connection.as_deref() == Some("Local facturación")
        )),
        "expected OpenInDronte, got {:?}",
        seen.borrow()
    );
}

#[test]
fn send_action_parser_reads_the_picker_rows() {
    use ui_palette::PaletteSource as _;
    let source = crate::SendToNoteSource::new(vec!["Ideas".into(), "Plan".into()]);
    let ctx = ui_palette::SourceCtx::default();
    let cancel = ui_palette::Cancel::new();
    let rows = source.query(&ui_palette::SourceQuery {
        text: "",
        scope: ui_palette::Scope::All,
        limit: 10,
        ctx: &ctx,
        cancel: &cancel,
    });
    assert_eq!(rows.len(), 4);
    let action = |row: &ui_palette::PaletteItem| match &row.primary.kind {
        ui_palette::ActionKind::Emit(ui_palette::PaletteEvent::Action(id)) => id.to_string(),
        other => panic!("unexpected action {other:?}"),
    };
    assert_eq!(action(&rows[0]), "notes.send:");
    assert_eq!(action(&rows[1]), "notes.send:Ideas");
    assert_eq!(action(&rows[3]), "notes.send_new:");
    assert_eq!(
        parse_send_action(&action(&rows[0])),
        Some(NoteTarget::Inbox)
    );
    assert_eq!(
        parse_send_action(&action(&rows[1])),
        Some(NoteTarget::Existing("Ideas".into()))
    );
    assert_eq!(parse_send_action(&action(&rows[3])), Some(NoteTarget::New));
    assert_eq!(parse_send_action("notes.quick"), None);
    assert_eq!(
        crate::derived_name("# Plan de release\n\ncuerpo"),
        "Plan de release"
    );
    assert_eq!(crate::derived_name("   \n- tarea"), "tarea");
    assert_eq!(crate::derived_name("   "), "Nota");
}

fn open_panel<'a>(
    cx: &'a mut TestAppContext,
    m: &Entity<NotesModel>,
) -> (Entity<NotesPanel>, &'a mut gpui::VisualTestContext) {
    let model = m.clone();
    ui_kit::testing::open_window(cx, move |_, cx| NotesPanel::new(model, Theme::dark(), cx))
}

fn open_with<'a>(
    cx: &'a mut TestAppContext,
    d: &Dirs,
    body: &str,
) -> (Entity<NotesPanel>, &'a mut gpui::VisualTestContext) {
    let m = model(cx, d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Teclas", cx))
        .unwrap();
    fs::write(&path, body).unwrap();
    m.update(cx, |m, cx| m.reload(cx));
    cx.run_until_parked();
    let (panel, vcx) = open_panel(cx, &m);
    panel.update_in(vcx, |p, window, cx| {
        p.open_note(path.clone(), NoteScope::Project, window, cx)
    });
    vcx.run_until_parked();
    (panel, vcx)
}

fn text(panel: &Entity<NotesPanel>, cx: &gpui::VisualTestContext) -> String {
    panel
        .read_with(cx, |p, app| p.editor_text(app))
        .unwrap_or_default()
}

#[gpui::test]
fn ctrl_b_wraps_and_unwraps_the_selection(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "hola");
    ui_kit::testing::press(vcx, "ctrl-a ctrl-b");
    assert_eq!(text(&panel, vcx), "**hola**");
    assert_eq!(
        panel.read_with(vcx, |p, app| p.editor_selection(app)),
        Some(2..6),
        "the word stays selected inside the marks"
    );
    assert_eq!(panel.read_with(vcx, |p, app| p.editor_caret(app)), Some(6));
    ui_kit::testing::press(vcx, "ctrl-b");
    assert_eq!(text(&panel, vcx), "hola");
    assert_eq!(
        panel.read_with(vcx, |p, app| p.editor_selection(app)),
        Some(0..4),
        "unwrapping leaves the word selected too"
    );
}

#[gpui::test]
fn ctrl_k_without_a_url_selects_the_url_placeholder(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "hola");
    vcx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("sin enlace".into()));
    });
    ui_kit::testing::press(vcx, "ctrl-a ctrl-k");
    assert_eq!(text(&panel, vcx), "[hola](url)");
    assert_eq!(
        panel.read_with(vcx, |p, app| p.editor_selection(app)),
        Some(7..10),
        "`url` is selected so the user can type it"
    );
}

#[gpui::test]
fn enter_continues_a_list_and_tab_indents_it(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "- uno");
    ui_kit::testing::press(vcx, "enter");
    assert_eq!(text(&panel, vcx), "- uno\n- ");
    ui_kit::testing::press(vcx, "enter");
    assert_eq!(text(&panel, vcx), "- uno\n");
    ui_kit::testing::press(vcx, "ctrl-home tab");
    assert_eq!(text(&panel, vcx), "  - uno\n");
    ui_kit::testing::press(vcx, "shift-tab");
    assert_eq!(text(&panel, vcx), "- uno\n");
}

#[gpui::test]
fn ctrl_enter_marks_the_task_under_the_caret(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "- [ ] uno");
    ui_kit::testing::press(vcx, "ctrl-enter");
    assert_eq!(text(&panel, vcx), "- [x] uno");
}

#[gpui::test]
fn slash_menu_opens_filters_and_applies_a_command(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "");
    ui_kit::testing::type_text(vcx, "/");
    vcx.run_until_parked();
    assert!(panel.read_with(vcx, |p, _| p.menu_is_open()));
    assert_eq!(panel.read_with(vcx, |p, _| p.menu_selected()), 0);
    ui_kit::testing::press(vcx, "down enter");
    vcx.run_until_parked();
    assert!(!panel.read_with(vcx, |p, _| p.menu_is_open()));
    assert_eq!(text(&panel, vcx), "## ");
}

#[gpui::test]
fn table_prompt_inserts_a_table(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "");
    ui_kit::testing::press(vcx, "ctrl-alt-t");
    vcx.run_until_parked();
    ui_kit::testing::press(vcx, "enter");
    vcx.run_until_parked();
    let body = text(&panel, vcx);
    assert!(body.contains("| Col 1"), "{body}");
    let widths: Vec<usize> = body
        .trim_end_matches('\n')
        .lines()
        .map(|l| l.chars().count())
        .collect();
    assert!(widths.windows(2).all(|w| w[0] == w[1]), "{body}");
}

#[gpui::test]
fn shortcuts_sheet_opens_and_closes(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "hola");
    panel.update(vcx, |p, cx| p.toggle_shortcuts(cx));
    vcx.run_until_parked();
    panel.update(vcx, |p, cx| p.toggle_shortcuts(cx));
    vcx.run_until_parked();
    assert_eq!(text(&panel, vcx), "hola");
}

#[test]
fn palette_offers_the_markdown_shortcuts_sheet() {
    use ui_palette::{Cancel, PaletteEvent, PaletteSource, Scope, SourceCtx, SourceQuery};
    let ctx = SourceCtx::default();
    let cancel = Cancel::new();
    let rows = crate::NotesSource.query(&SourceQuery {
        text: "atajos",
        scope: Scope::All,
        limit: 5,
        ctx: &ctx,
        cancel: &cancel,
    });
    assert_eq!(rows.len(), 1);
    match &rows[0].primary.kind {
        ui_palette::ActionKind::Emit(PaletteEvent::Action(id)) => {
            assert_eq!(id.as_ref(), crate::ACTION_SHORTCUTS);
        }
        other => panic!("unexpected action {other:?}"),
    }
}

#[gpui::test]
fn note_link_autocomplete_inserts_an_existing_title(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let target = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Diario", cx))
        .unwrap();
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Semanal", cx))
        .unwrap();
    m.update(cx, |m, cx| m.reload(cx));
    cx.run_until_parked();
    let (panel, vcx) = open_panel(cx, &m);
    panel.update_in(vcx, |p, window, cx| {
        p.open_note(path.clone(), NoteScope::Project, window, cx)
    });
    vcx.run_until_parked();
    ui_kit::testing::press(vcx, "ctrl-shift-k");
    vcx.run_until_parked();
    assert!(panel.read_with(vcx, |p, _| p.menu_is_open()));
    ui_kit::testing::press(vcx, "enter");
    vcx.run_until_parked();
    assert_eq!(text(&panel, vcx), "[[Diario]]");
    let _ = target;
}

#[gpui::test]
fn palette_shortcuts_event_opens_the_sheet(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let (panel, vcx) = open_panel(cx, &m);
    m.update(vcx, |m, cx| m.show_shortcuts(cx));
    vcx.run_until_parked();
    assert!(panel.read_with(vcx, |p, _| p.shortcuts_open()));
}

mod test_keys {
    gpui::actions!(notes_test, [GlobalDummy]);
}

#[gpui::test]
fn editor_shortcuts_win_over_a_global_binding(cx: &mut TestAppContext) {
    cx.update(|cx| {
        ui_kit::init(cx);
        cx.bind_keys([gpui::KeyBinding::new(
            "ctrl-b",
            test_keys::GlobalDummy,
            None,
        )]);
    });
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "hola");
    ui_kit::testing::press(vcx, "ctrl-a ctrl-b");
    assert_eq!(text(&panel, vcx), "**hola**");
}

#[gpui::test]
fn slash_table_removes_the_query_and_inserts_the_table(cx: &mut TestAppContext) {
    let d = dirs();
    let (panel, vcx) = open_with(cx, &d, "");
    ui_kit::testing::type_text(vcx, "/tabla");
    vcx.run_until_parked();
    assert!(panel.read_with(vcx, |p, _| p.menu_is_open()));
    ui_kit::testing::press(vcx, "enter");
    vcx.run_until_parked();
    ui_kit::testing::press(vcx, "enter");
    vcx.run_until_parked();
    let body = text(&panel, vcx);
    assert!(!body.contains("/tabla"), "{body}");
    assert!(body.starts_with("| Col 1"), "{body}");
}

#[gpui::test]
fn right_click_on_a_note_row_opens_its_menu_and_pin_works(cx: &mut TestAppContext) {
    let d = dirs();
    let m = model(cx, &d);
    let path = m
        .update(cx, |m, cx| m.create(NoteScope::Project, "Compras", cx))
        .unwrap();
    cx.run_until_parked();
    let (_panel, vcx) = ui_kit::testing::open_window(cx, {
        let m = m.clone();
        move |_, cx| NotesPanel::new(m, Theme::dark(), cx)
    });
    vcx.run_until_parked();
    let row = ui_kit::testing::bounds_of(vcx, "ctx-notes-row-0").expect("the row is painted");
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
    assert!(ui_kit::testing::bounds_of(vcx, "ctx-notes-row-0-menu-delete").is_some());
    ui_kit::testing::click_id(vcx, "ctx-notes-row-0-menu-pin");
    vcx.run_until_parked();
    assert!(
        m.read_with(vcx, |m, _| m
            .entries()
            .iter()
            .any(|e| e.note.path == path && e.note.pinned)),
        "the note is pinned from the row menu"
    );
}
