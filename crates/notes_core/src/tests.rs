use std::fs;

use tempfile::tempdir;

use crate::*;

#[test]
fn project_dir_is_dot_selachi_notes() {
    let root = std::path::Path::new("C:/repo");
    assert_eq!(project_notes_dir(root), root.join(".selachi").join("notes"));
    assert!(
        project_notes_dir(root)
            .ends_with(PROJECT_NOTES_REL.replace('/', std::path::MAIN_SEPARATOR_STR))
    );
}

#[test]
fn create_makes_unique_files_and_lists_them() {
    let dir = tempdir().unwrap();
    let notes = dir.path().join("notes");
    let a = create(&notes, "Ideas").unwrap();
    let b = create(&notes, "Ideas").unwrap();
    assert_eq!(a.file_name().unwrap(), "Ideas.md");
    assert_eq!(b.file_name().unwrap(), "Ideas (2).md");
    fs::write(notes.join("otro.txt"), "no es nota").unwrap();
    let listed = list(&notes).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|n| n.body.is_empty() && !n.pinned));
}

#[test]
fn missing_folder_lists_empty() {
    let dir = tempdir().unwrap();
    assert!(list(&dir.path().join("nope")).unwrap().is_empty());
}

#[test]
fn save_and_read_roundtrip_keeps_body_exact() {
    let dir = tempdir().unwrap();
    let path = create(dir.path(), "Diario").unwrap();
    save(&path, "# Hoy\n\ntexto [[Ideas]]\n", false).unwrap();
    let n = read(&path).unwrap();
    assert_eq!(n.title, "Diario");
    assert_eq!(n.body, "# Hoy\n\ntexto [[Ideas]]\n");
    assert!(!n.pinned);
    // A body that looks like front matter survives the roundtrip.
    save(&path, "---\nfoo: bar\n---\nx", false).unwrap();
    assert_eq!(read(&path).unwrap().body, "---\nfoo: bar\n---\nx");
    save(&path, "---\n---\ny", false).unwrap();
    assert_eq!(read(&path).unwrap().body, "---\n---\ny");
}

#[test]
fn pin_is_front_matter_and_sorts_first() {
    let dir = tempdir().unwrap();
    let a = create(dir.path(), "a").unwrap();
    let b = create(dir.path(), "b").unwrap();
    save(&b, "contenido", false).unwrap();
    set_pinned(&b, true).unwrap();
    let raw = fs::read_to_string(&b).unwrap();
    assert!(raw.starts_with("---\npinned: true\n---\n"));
    let listed = list(dir.path()).unwrap();
    assert_eq!(listed[0].title, "b");
    assert!(listed[0].pinned);
    assert_eq!(listed[0].body, "contenido");
    set_pinned(&b, false).unwrap();
    assert_eq!(fs::read_to_string(&b).unwrap(), "contenido");
    assert_eq!(list(dir.path()).unwrap()[0].title, "a");
    let _ = a;
}

#[test]
fn parse_ignores_unknown_front_matter() {
    assert_eq!(
        parse("---\ntitle: x\n---\nhola"),
        (false, "---\ntitle: x\n---\nhola")
    );
    assert_eq!(parse("---\r\npinned: true\r\n---\r\nhola"), (true, "hola"));
    assert_eq!(parse("sin front"), (false, "sin front"));
}

#[test]
fn rename_moves_file_and_refuses_collisions() {
    let dir = tempdir().unwrap();
    let a = create(dir.path(), "uno").unwrap();
    create(dir.path(), "dos").unwrap();
    assert!(matches!(rename(&a, "dos"), Err(NoteError::Exists(_))));
    let moved = rename(&a, "tres").unwrap();
    assert_eq!(moved.file_name().unwrap(), "tres.md");
    assert!(!a.exists() && moved.exists());
    // Same name again is a no-op.
    assert_eq!(rename(&moved, "tres").unwrap(), moved);
}

#[test]
fn delete_removes_the_file() {
    let dir = tempdir().unwrap();
    let a = create(dir.path(), "borrame").unwrap();
    delete(&a).unwrap();
    assert!(list(dir.path()).unwrap().is_empty());
}

#[test]
fn capture_creates_dated_note_in_folder() {
    let dir = tempdir().unwrap();
    let stamp = stamp_label(2026, 12, 4, 10, 32);
    assert_eq!(stamp, "2026-12-04 10:32");
    let path = capture(dir.path(), "Nota", "  revisar el parser  ", &stamp).unwrap();
    assert_eq!(path.file_name().unwrap(), "Nota 2026-12-04 1032.md");
    let n = read(&path).unwrap();
    assert_eq!(n.body, "# 2026-12-04 10:32\n\nrevisar el parser\n");
    assert!(matches!(
        capture(dir.path(), "Nota", "   ", &stamp),
        Err(NoteError::InvalidName)
    ));
    let bandeja = capture(dir.path(), "Bandeja", "x", &stamp).unwrap();
    assert!(
        bandeja
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("Bandeja 2026")
    );
}

#[test]
fn sanitize_rejects_paths_reserved_and_empty() {
    assert_eq!(sanitize_name(r"  a/b\c:d*  ").as_deref(), Some("abcd"));
    assert_eq!(sanitize_name("..").as_deref(), None);
    assert_eq!(sanitize_name("../../etc").as_deref(), Some("etc"));
    assert_eq!(sanitize_name("CON").as_deref(), None);
    assert_eq!(sanitize_name("com1").as_deref(), None);
    assert_eq!(sanitize_name("Ideas.md").as_deref(), Some("Ideas"));
    assert_eq!(sanitize_name("   ").as_deref(), None);
    assert_eq!(sanitize_name("a   b").as_deref(), Some("a b"));
    let long = "x".repeat(300);
    assert_eq!(sanitize_name(&long).unwrap().chars().count(), 100);
    // Creating with a traversal name stays inside the folder.
    let dir = tempdir().unwrap();
    let p = create(dir.path(), "../fuera").unwrap();
    assert_eq!(p.parent().unwrap(), dir.path());
}

#[test]
fn links_are_distinct_and_resolve_by_title() {
    let body = "ver [[Ideas]] y [[ideas]] y [[Plan|el plan]]\n[[]] [[sin cierre\nnada";
    assert_eq!(links(body), vec!["Ideas".to_string(), "Plan".to_string()]);
    let notes = vec![
        Note {
            path: "x/Ideas.md".into(),
            title: "Ideas".into(),
            body: String::new(),
            pinned: false,
        },
        Note {
            path: "x/ideas-2.md".into(),
            title: "ideas".into(),
            body: String::new(),
            pinned: false,
        },
    ];
    assert_eq!(find_link(&notes, "Ideas").unwrap().title, "Ideas");
    assert_eq!(find_link(&notes, "IDEAS.md").unwrap().title, "Ideas");
    assert_eq!(find_link(&notes, "ideas").unwrap().title, "ideas");
    assert!(find_link(&notes, "nada").is_none());
}

#[test]
fn search_is_fuzzy_title_weighted_and_all_words() {
    let mk = |title: &str, body: &str| Note {
        path: format!("{title}.md").into(),
        title: title.into(),
        body: body.into(),
        pinned: false,
    };
    let notes = vec![
        mk("Plan de release", "migrar la base"),
        mk("Compras", "pan, leche, release del vino"),
        mk("Diario", "nada relevante"),
    ];
    assert_eq!(search(&notes, ""), vec![0, 1, 2]);
    let rel = search(&notes, "rel");
    assert_eq!(rel[0], 0);
    assert_eq!(rel.len(), 3);
    // Fuzzy: "pdr" matches "Plan de release" as a subsequence... only in the title.
    assert_eq!(search(&notes, "pdr"), vec![0]);
    // Every word must match.
    assert_eq!(search(&notes, "release leche"), vec![1]);
    assert!(search(&notes, "zzz").is_empty());
    assert!(fuzzy_score("ab", "ba").is_none());
    assert!(
        fuzzy_score("PLAN", "plan de").unwrap() > fuzzy_score("p-l-a-n", "plan de").unwrap_or(0)
    );
}

#[test]
fn gitignore_detection() {
    assert!(gitignore_covers_notes("target/\n.selachi/notes/\n"));
    assert!(gitignore_covers_notes("/.selachi\n"));
    assert!(!gitignore_covers_notes("target/\n*.log\n"));
    assert!(!gitignore_covers_notes("!.selachi/notes\n"));
}
