//! Tests of the notes model and panel: create, search, save (autosave), pin, rename, delete,
//! capture and the palette's `note:` syntax. Hosts with real windows are covered by the captures
//! taken with the demo, not here.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use tempfile::TempDir;
use theme::Theme;

use crate::palette::capture_text;
use crate::view::snippet;
use crate::{NoteScope, NotesModel, NotesPanel};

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
