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

#[test]
fn append_from_chat_creates_the_inbox_by_default() {
    let dir = tempdir().unwrap();
    let path = append_to_note(
        dir.path(),
        None,
        "revisar el traspaso",
        &NoteSource::chat("2026-12-04 10:32"),
    )
    .unwrap();
    assert_eq!(path.file_name().unwrap(), "inbox.md");
    assert_eq!(
        read(&path).unwrap().body,
        "> desde chat · 2026-12-04 10:32\n\nrevisar el traspaso\n"
    );
}

#[test]
fn append_from_terminal_uses_a_code_block_and_keeps_the_previous_text() {
    let dir = tempdir().unwrap();
    let path = create(dir.path(), "Bandeja").unwrap();
    save(&path, "# Bandeja\n", false).unwrap();
    let path = append_to_note(
        dir.path(),
        Some("Bandeja"),
        "cargo test -p notes_core",
        &NoteSource::terminal(r"C:\repo\proyecto"),
    )
    .unwrap();
    assert_eq!(
        read(&path).unwrap().body,
        "# Bandeja\n\n> desde terminal · C:\\repo\\proyecto\n\n```\ncargo test -p notes_core\n```\n"
    );
}

#[test]
fn append_from_file_names_the_range_and_grows_the_note_downwards() {
    let dir = tempdir().unwrap();
    let path = append_to_note(
        dir.path(),
        Some("Revisión"),
        "el parser pierde los acentos",
        &NoteSource::file("src/parser.rs", "10-14"),
    )
    .unwrap();
    append_to_note(
        dir.path(),
        Some("Revisión"),
        "y el caret salta al pegar",
        &NoteSource::file("src/editor.rs", "22"),
    )
    .unwrap();
    assert_eq!(
        read(&path).unwrap().body,
        "> desde archivo src/parser.rs:10-14\n\nel parser pierde los acentos\n\n\
         > desde archivo src/editor.rs:22\n\ny el caret salta al pegar\n"
    );
    // An empty text is refused.
    assert!(matches!(
        append_to_note(dir.path(), Some("Revisión"), "   ", &NoteSource::chat("x")),
        Err(NoteError::InvalidName)
    ));
}

#[test]
fn tasks_parse_indent_marks_and_crlf_but_not_fenced_code() {
    let body = "# Lista\r\n\
                - [ ] uno\r\n\
                \x20\x20* [x] dos\r\n\
                * [ ] tres\r\n\
                - [X] cuatro\r\n\
                ```\r\n\
                - [ ] dentro\r\n\
                ```\r\n\
                - [ ] cinco\r\n\
                - no es tarea\r\n\
                - [ ] arreglar (agente: Hilo 2)\r\n";
    let note = Note {
        path: "x/Lista.md".into(),
        title: "Lista".into(),
        body: body.into(),
        pinned: false,
    };
    let got = tasks(&note);
    let summary: Vec<(usize, usize, bool, &str, Option<&str>)> = got
        .iter()
        .map(|t| {
            (
                t.line,
                t.indent,
                t.done,
                t.text.as_str(),
                t.assigned.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (1, 0, false, "uno", None),
            (2, 2, true, "dos", None),
            (3, 0, false, "tres", None),
            (4, 0, true, "cuatro", None),
            (8, 0, false, "cinco", None),
            (10, 0, false, "arreglar", Some("Hilo 2")),
        ]
    );
}

#[test]
fn toggle_task_flips_the_box_only_on_checklist_lines() {
    let mut note = Note {
        path: "x/Lista.md".into(),
        title: "Lista".into(),
        body: "- [ ] a\r\n* [x] b\r\n```\r\n- [ ] dentro\r\n```\r\n".into(),
        pinned: false,
    };
    assert!(toggle_task(&mut note, 0));
    assert!(toggle_task(&mut note, 1));
    assert_eq!(
        note.body,
        "- [x] a\r\n* [ ] b\r\n```\r\n- [ ] dentro\r\n```\r\n"
    );
    // Not a task: a code block line, a plain line and out of range.
    assert!(!toggle_task(&mut note, 3));
    assert!(!toggle_task(&mut note, 4));
    assert!(!toggle_task(&mut note, 99));
    assert_eq!(
        note.body,
        "- [x] a\r\n* [ ] b\r\n```\r\n- [ ] dentro\r\n```\r\n"
    );
}

#[test]
fn assign_appends_the_agent_and_replaces_an_old_one() {
    let mut note = Note {
        path: "x/Lista.md".into(),
        title: "Lista".into(),
        body: "- [ ] a\n- [x] b\n".into(),
        pinned: false,
    };
    assert!(assign(&mut note, 0, "Hilo 2"));
    assert!(assign(&mut note, 1, "Hilo 9"));
    assert_eq!(
        note.body,
        "- [ ] a (agente: Hilo 2)\n- [x] b (agente: Hilo 9)\n"
    );
    assert!(assign(&mut note, 0, "Hilo 3"));
    assert_eq!(
        note.body,
        "- [ ] a (agente: Hilo 3)\n- [x] b (agente: Hilo 9)\n"
    );
    assert!(!assign(&mut note, 5, "Hilo 1"));
}

#[test]
fn assign_with_link_marks_title_and_thread_and_parses_them_back() {
    let mut note = Note {
        path: "x/Lista.md".into(),
        title: "Lista".into(),
        body: "- [ ] arreglar el parser\n- [x] otra\n".into(),
        pinned: false,
    };
    assert!(assign_with_link(&mut note, 0, "Arreglar el parser", 42));
    assert_eq!(
        note.body,
        "- [ ] arreglar el parser (agente: Arreglar el parser) [#42](selachi://thread/42)\n- [x] otra\n"
    );
    let first = tasks(&note);
    assert_eq!(first[0].text, "arreglar el parser");
    assert_eq!(first[0].assigned.as_deref(), Some("Arreglar el parser"));
    assert_eq!(first[0].assigned_thread, Some(42));
    // Re-assigning replaces both the marker and the old link.
    assert!(assign_with_link(&mut note, 0, "Otro título", 7));
    let after = tasks(&note);
    assert_eq!(after[0].assigned.as_deref(), Some("Otro título"));
    assert_eq!(after[0].assigned_thread, Some(7));
    assert_eq!(after[0].text, "arreglar el parser");
    assert!(note.body.contains("[#7](selachi://thread/7)"));
    assert!(!note.body.contains("#42"));
}

#[test]
fn attached_query_is_parsed_and_persisted_with_the_task() {
    let body = "## Plan\n\n- [ ] revisar pedidos\n  ```sql conexion:Local%20facturaci%C3%B3n\n  SELECT id, total\n  FROM pedidos\n  WHERE total > 0\n  ```\n- [ ] sin query\n- [ ] otra\n  ```sql\n  SELECT 1\n  ```\n";
    let tasks = tasks_in(body);
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].text, "revisar pedidos");
    let q = tasks[0].query.as_ref().expect("first task has a query");
    assert_eq!(q.connection.as_deref(), Some("Local facturación"));
    assert_eq!(q.sql, "SELECT id, total\nFROM pedidos\nWHERE total > 0");
    assert!(
        tasks[1].query.is_none(),
        "the fence under task 3 is not task 2's"
    );
    assert_eq!(
        tasks[2].query.as_ref().map(|q| q.sql.as_str()),
        Some("SELECT 1")
    );
    assert_eq!(
        tasks[2]
            .query
            .as_ref()
            .and_then(|q| q.connection.as_deref()),
        None
    );

    // append_task writes a task with its SQL block that parses back identically.
    let query = TaskQuery {
        sql: "SELECT count(*) FROM clientes\nWHERE activo = 1".into(),
        connection: Some("Local facturación".into()),
    };
    let out = append_task("# Nota\n", "Contar clientes activos", Some(&query));
    let parsed = tasks_in(&out);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].text, "Contar clientes activos");
    assert_eq!(parsed[0].query.as_ref(), Some(&query));
    // Appending a second task without query keeps the first one untouched.
    let out2 = append_task(&out, "Otra tarea", None);
    let parsed = tasks_in(&out2);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].query.as_ref(), Some(&query));
    assert_eq!(parsed[1].query, None);
    // Plain code blocks at column 0 are not attached to the previous task.
    let plain = "- [ ] a\n\n```sql\nSELECT 2\n```\n";
    assert!(tasks_in(plain)[0].query.is_none());

    // Toggling and assigning keep the attached block intact.
    let line = parsed[0].line;
    let mut note = Note {
        path: "x/Lista.md".into(),
        title: "Lista".into(),
        body: out2,
        pinned: false,
    };
    assert!(assign(&mut note, line, "Hilo 3"));
    assert!(toggle_task(&mut note, line));
    let parsed = tasks_in(&note.body);
    assert_eq!(parsed[0].query.as_ref(), Some(&query));
    assert_eq!(parsed[0].assigned.as_deref(), Some("Hilo 3"));
}
