#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(feature = "plugins")]
//! The IDE-oriented grammar plugins (PHP + HTML, Dockerfile, Makefile, Batch, INI,
//! properties/.env, SQL) and the TypeScript/TSX plugins: loaded from a plugins folder
//! and used through [`Document`]. Real plugins are `#[ignore]`d like the other real-plugin
//! tests (run `packaging/grammars/build.ps1`, then `cargo test -p viewer_svc -- --ignored`).

mod common;

use std::fs;
use std::sync::{Arc, Mutex, MutexGuard};

use common::{copy_dist, scratch, Fake};
use viewer_svc::grammars::{set_plugin_registry, GrammarRegistry};
use viewer_svc::{Document, HighlightKind, Limits};

static SERIAL: Mutex<()> = Mutex::new(());

struct Global(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Global {
    fn with(root: &std::path::Path) -> (Global, Arc<GrammarRegistry>) {
        let g = Global(SERIAL.lock().unwrap_or_else(|e| e.into_inner()));
        let reg = Arc::new(GrammarRegistry::new(root));
        set_plugin_registry(Some(Arc::clone(&reg)));
        (g, reg)
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        set_plugin_registry(None);
    }
}

/// Write `text` to `<scratch>/<file_name>` and open + highlight it.
fn open_text(scratch_name: &str, file_name: &str, text: &str) -> Document {
    let dir = scratch(scratch_name);
    let p = dir.join(file_name);
    fs::write(&p, text).unwrap();
    let d = Document::open_lazy(&p, Limits::default()).unwrap();
    d.wait_indexed();
    d.highlight_blocking();
    d
}

fn has(d: &Document, kind: HighlightKind, needle: &str) -> bool {
    let n = d.line_count();
    let lines = d.lines(0..n);
    let spans = d.highlight_lines(0..n);
    lines.iter().zip(&spans).any(|(l, sp)| {
        sp.iter()
            .any(|(r, k)| *k == kind && l[r.clone()].contains(needle))
    })
}

#[test]
fn file_names_select_plugins_case_insensitively_and_with_suffixes() {
    let root = scratch("ide_names");
    Fake {
        extensions: &["dockerfile"],
        file_names: &["dockerfile", "containerfile"],
        ..Fake::new("dockerfile")
    }
    .write(&root);
    let (_g, reg) = Global::with(&root);
    for name in [
        "Dockerfile",
        "dockerfile",
        "Containerfile",
        "Dockerfile.dev",
        "dockerfile.prod.local",
    ] {
        assert_eq!(
            reg.id_for_file_name(name).as_deref(),
            Some("dockerfile"),
            "{name}"
        );
    }
    for name in [
        "Dockerfiles",
        "Dockerfile.",
        "notdockerfile",
        "docker-compose.yml",
        "",
    ] {
        assert_eq!(reg.id_for_file_name(name), None, "{name}");
    }
    // A document named Dockerfile (no extension) resolves to the plugin. Opened without
    // highlighting: the fake DLL fails to load and a failed plugin is no longer offered.
    let open_plain = |scratch_name: &str, file_name: &str| {
        let p = scratch(scratch_name).join(file_name);
        fs::write(&p, "FROM scratch\n").unwrap();
        let d = Document::open_lazy(&p, Limits::default()).unwrap();
        d.wait_indexed();
        d
    };
    let d = open_plain("ide_names_doc", "Dockerfile");
    assert_eq!(d.grammar_id().as_deref(), Some("dockerfile"));
    let d = open_plain("ide_names_doc2", "Dockerfile.dev");
    assert_eq!(d.grammar_id().as_deref(), Some("dockerfile"));
    let d = open_plain("ide_names_doc3", "notes.txt");
    assert_eq!(d.grammar_id(), None);
    // the broken fake DLL surfaces as a warning once it failed to load, found by file name
    let d = open_text("ide_names_doc4", "Containerfile", "FROM scratch\n");
    assert!(d.highlight_warning().is_some());
    assert_eq!(d.grammar_id(), None);
}

fn sample(name: &str) -> String {
    fs::read_to_string(common::fixture(name)).unwrap()
}

/// A registry with every real plugin these tests use, copied from `dist/plugins`.
fn real_registry(name: &str) -> (Global, Arc<GrammarRegistry>) {
    let root = scratch(name);
    copy_dist(
        &root,
        &[
            "php",
            "sql",
            "javascript",
            "typescript",
            "tsx",
            "bash",
            "yaml",
            "dockerfile",
            "make",
            "batch",
            "ini",
            "properties",
            "astro",
        ],
    );
    Global::with(&root)
}

fn assert_has(d: &Document, what: &str, expected: &[(HighlightKind, &str)]) {
    for (kind, needle) in expected {
        assert!(has(d, *kind, needle), "{what}: {kind:?} {needle}");
    }
}

#[test]
#[ignore = "needs packaging/grammars/build.ps1 output"]
fn real_php_highlights_code_html_heredocs_and_attributes() {
    let (_g, reg) = real_registry("ide_php");
    for id in [
        "php",
        "dockerfile",
        "make",
        "batch",
        "ini",
        "properties",
        "sql",
    ] {
        assert!(reg.has_plugin(id), "{id}");
    }
    let d = open_text("ide_php_doc", "UserController.php", &sample("sample.php"));
    assert_eq!(d.grammar_id().as_deref(), Some("php"));
    assert_eq!(d.highlight_warning(), None);
    // PHP: keywords, namespaces / use, classes, variables, functions, constants, attributes
    assert_has(
        &d,
        "php",
        &[
            (HighlightKind::Tag, "<?php"),
            (HighlightKind::Keyword, "namespace"),
            (HighlightKind::Keyword, "use"),
            (HighlightKind::Keyword, "final"),
            (HighlightKind::Keyword, "function"),
            (HighlightKind::Type, "Controllers"),
            (HighlightKind::Type, "UserController"),
            (HighlightKind::Type, "Request"),
            (HighlightKind::Variable, "user"),
            (HighlightKind::Function, "__construct"),
            (HighlightKind::Function, "find"),
            (HighlightKind::Constant, "LIMIT"),
            (HighlightKind::Attribute, "#[Route"),
            (HighlightKind::String, "'/users'"),
            (HighlightKind::Property, "name"),
        ],
    );
    // a heredoc tagged SQL is highlighted as SQL; the nowdoc stays a plain string
    assert_has(
        &d,
        "heredoc",
        &[
            (HighlightKind::Keyword, "SELECT"),
            (HighlightKind::Keyword, "WHERE"),
            (HighlightKind::String, "literal $text"),
        ],
    );
    // the HTML outside <?php ... ?> is coloured with the HTML grammar, and the JS / CSS
    // inside it through the HTML grammar's own injections
    assert_has(
        &d,
        "html",
        &[
            (HighlightKind::Tag, "body"),
            (HighlightKind::Attribute, "class"),
            (HighlightKind::Property, "color"),
            (HighlightKind::Keyword, "const"),
            // PHP islands inside the HTML
            (HighlightKind::Keyword, "foreach"),
            (HighlightKind::Function, "htmlspecialchars"),
        ],
    );
    // .phtml opens with the same plugin
    let d = open_text("ide_php_phtml", "view.phtml", "<p><?= $x ?></p>\n");
    assert_eq!(d.grammar_id().as_deref(), Some("php"));
    assert_has(&d, "phtml", &[(HighlightKind::Tag, "p")]);
}

#[test]
#[ignore = "needs packaging/grammars/build.ps1 output"]
fn real_astro_highlights_markup_components_frontmatter_script_and_style() {
    let (_g, _reg) = real_registry("ide_astro");
    let d = open_text("ide_astro_doc", "index.astro", &sample("sample.astro"));
    assert_eq!(d.grammar_id().as_deref(), Some("astro"));
    assert!(
        d.highlight_warning().is_none(),
        "{:?}",
        d.highlight_warning()
    );
    assert_has(
        &d,
        "markup",
        &[
            (HighlightKind::Tag, "main"),
            (HighlightKind::Comment, "<!-- a comment -->"),
            // capitalised tags are components
            (HighlightKind::Type, "Layout"),
            (HighlightKind::Type, "Counter"),
            // Astro directives
            (HighlightKind::Keyword, "client:load"),
            (HighlightKind::String, "hero"),
        ],
    );
    // the frontmatter, the <script> and {expressions} go to the TypeScript plugin, the
    // <style> to the compiled-in CSS grammar
    assert_has(
        &d,
        "injections",
        &[
            (HighlightKind::Keyword, "import"),
            (HighlightKind::Keyword, "interface"),
            (HighlightKind::Keyword, "function"),
            (HighlightKind::Function, "toUpperCase"),
            (HighlightKind::Property, "color"),
        ],
    );
}

#[test]
#[ignore = "needs packaging/grammars/build.ps1 output"]
fn real_dockerfile_is_detected_by_file_name() {
    let (_g, _reg) = real_registry("ide_docker");
    let text = sample("Dockerfile");
    for name in [
        "Dockerfile",
        "dockerfile",
        "Containerfile",
        "Dockerfile.dev",
        "api.Dockerfile",
        "app.dockerfile",
    ] {
        let d = open_text("ide_docker_doc", name, &text);
        assert_eq!(d.grammar_id().as_deref(), Some("dockerfile"), "{name}");
    }
    let d = open_text("ide_docker_main", "Dockerfile", &text);
    assert_has(
        &d,
        "dockerfile",
        &[
            (HighlightKind::Comment, "# syntax"),
            (HighlightKind::Keyword, "FROM"),
            (HighlightKind::Keyword, "AS"),
            (HighlightKind::Keyword, "COPY"),
            (HighlightKind::Keyword, "ENTRYPOINT"),
            (HighlightKind::Type, "node"),
            (HighlightKind::Constant, "runtime"),
            (HighlightKind::Property, "PORT"),
            (HighlightKind::String, "\"info\""),
            (HighlightKind::Number, "8080/tcp"),
            // RUN is shell code: injected Bash
            (HighlightKind::Function, "npm"),
            (HighlightKind::Operator, "&&"),
        ],
    );
    // docker-compose files are YAML
    for name in [
        "docker-compose.yml",
        "compose.yaml",
        "docker-compose.override.yml",
    ] {
        let d = open_text("ide_compose", name, &sample("docker-compose.yml"));
        assert_eq!(d.grammar_id().as_deref(), Some("yaml"), "{name}");
        assert_has(&d, name, &[(HighlightKind::Property, "services")]);
    }
}

#[test]
#[ignore = "needs packaging/grammars/build.ps1 output"]
fn real_script_and_config_grammars_highlight() {
    let (_g, _reg) = real_registry("ide_scripts");
    // Makefile by name (with suffixes too), *.mk by extension
    for name in [
        "Makefile",
        "makefile",
        "GNUmakefile",
        "Makefile.am",
        "rules.mk",
    ] {
        let d = open_text("ide_make", name, &sample("Makefile"));
        assert_eq!(d.grammar_id().as_deref(), Some("make"), "{name}");
    }
    let d = open_text("ide_make_doc", "Makefile", &sample("Makefile"));
    assert_has(
        &d,
        "make",
        &[
            (HighlightKind::Comment, "# Build"),
            (HighlightKind::Keyword, "ifeq"),
            (HighlightKind::Keyword, "endif"),
            (HighlightKind::Constant, ".PHONY"),
            (HighlightKind::Constant, "CFLAGS"),
            (HighlightKind::Operator, ":="),
        ],
    );
    // Windows batch
    for name in ["build.bat", "BUILD.CMD"] {
        let d = open_text("ide_bat", name, &sample("sample.bat"));
        assert_eq!(d.grammar_id().as_deref(), Some("batch"), "{name}");
    }
    let d = open_text("ide_bat_doc", "build.bat", &sample("sample.bat"));
    assert_has(
        &d,
        "batch",
        &[
            (HighlightKind::Comment, "REM"),
            (HighlightKind::Keyword, "setlocal"),
            (HighlightKind::Keyword, "goto"),
            (HighlightKind::Variable, "%%f"),
            (HighlightKind::Variable, "%DATE%"),
            (HighlightKind::Constant, ":fail"),
            (HighlightKind::Function, "echo"),
            (HighlightKind::Number, "1"),
        ],
    );
    // INI-style configuration
    let d = open_text("ide_ini", "settings.ini", &sample("sample.ini"));
    assert_eq!(d.grammar_id().as_deref(), Some("ini"));
    assert_has(
        &d,
        "ini",
        &[
            (HighlightKind::Comment, "; global settings"),
            (HighlightKind::Comment, "# another comment"),
            (HighlightKind::Type, "server"),
            (HighlightKind::Property, "host"),
            (HighlightKind::Operator, "="),
        ],
    );
    let d = open_text("ide_ini2", ".editorconfig", "root = true\n");
    assert_eq!(d.grammar_id().as_deref(), Some("ini"));
    // .env / .properties
    for name in [
        ".env",
        ".env.local",
        ".env.production",
        "app.properties",
        "x.env",
    ] {
        let d = open_text("ide_env", name, &sample("sample.env"));
        assert_eq!(d.grammar_id().as_deref(), Some("properties"), "{name}");
    }
    let d = open_text("ide_env_doc", ".env", &sample("sample.env"));
    assert_has(
        &d,
        "env",
        &[
            (HighlightKind::Comment, "# database"),
            (HighlightKind::Property, "DATABASE_URL"),
            (HighlightKind::Operator, "="),
            (HighlightKind::String, "\"s3cr3t value\""),
        ],
    );
    // SQL
    let d = open_text("ide_sql", "report.sql", &sample("sample.sql"));
    assert_eq!(d.grammar_id().as_deref(), Some("sql"));
    assert_has(
        &d,
        "sql",
        &[
            (HighlightKind::Keyword, "SELECT"),
            (HighlightKind::Keyword, "CREATE"),
            (HighlightKind::Keyword, "GROUP"),
            (HighlightKind::Function, "COUNT"),
            (HighlightKind::String, "'2024-01-01'"),
            (HighlightKind::Number, "10"),
        ],
    );
    // a name nobody claims stays plain
    let d = open_text("ide_plain", "Makefiles.txt", "all:\n");
    assert_eq!(d.grammar_id(), None);
}

#[test]
#[ignore = "needs packaging/grammars/build.ps1 output"]
fn real_typescript_and_tsx_handle_types_generics_decorators_and_jsx() {
    let (_g, _reg) = real_registry("ide_ts");
    let d = open_text("ide_ts_doc", "repo.ts", &sample("sample_generics.ts"));
    assert_eq!(d.grammar_id().as_deref(), Some("typescript"));
    assert_eq!(d.highlight_warning(), None);
    assert_has(
        &d,
        "ts",
        &[
            (HighlightKind::Keyword, "implements"),
            (HighlightKind::Keyword, "keyof"),
            (HighlightKind::Keyword, "enum"),
            (HighlightKind::Keyword, "readonly"),
            (HighlightKind::Type, "Promise"),
            (HighlightKind::Type, "Repo"),
            (HighlightKind::Type, "number"),
            (HighlightKind::Type, "K"),
            (HighlightKind::Function, "identity"),
            (HighlightKind::Function, "get"),
            (HighlightKind::Property, "items"),
            (HighlightKind::String, "\"express\""),
            // decorators (class and parameter)
            (HighlightKind::Attribute, "@Injectable"),
            (HighlightKind::Attribute, "@Inject"),
        ],
    );
    let d = open_text("ide_tsx_doc", "List.tsx", &sample("sample.tsx"));
    assert_eq!(d.grammar_id().as_deref(), Some("tsx"));
    assert_has(
        &d,
        "tsx",
        &[
            (HighlightKind::Keyword, "interface"),
            (HighlightKind::Keyword, "const"),
            (HighlightKind::Type, "Props"),
            (HighlightKind::Type, "number"),
            (HighlightKind::Function, "useState"),
            (HighlightKind::Variable, "items"),
            (HighlightKind::Variable, "render"),
            // JSX
            (HighlightKind::Tag, "ul"),
            (HighlightKind::Tag, "li"),
            (HighlightKind::Attribute, "className"),
            (HighlightKind::Attribute, "onClick"),
            (HighlightKind::String, "\"list\""),
        ],
    );
}

#[test]
fn manifest_file_names_are_normalised_and_validated() {
    use viewer_svc::grammars::Manifest;
    let sha = "0".repeat(64);
    let base = |extra: &str| {
        format!(
            "name = \"x\"\nversion = \"1\"\ndisplay_name = \"X\"\n{extra}\ntree_sitter_abi = 14\n\
             symbol = \"tree_sitter_x\"\n[files]\n\"grammar.dll\" = \"{sha}\"\n\"highlights.scm\" = \"{sha}\"\n"
        )
    };
    let ok = Manifest::parse(
        &base("file_names = [\" Dockerfile \", \".ENV\", \"\"]"),
        std::path::Path::new("m.toml"),
    )
    .unwrap();
    assert_eq!(
        ok.file_names,
        vec!["dockerfile".to_owned(), ".env".to_owned()]
    );
    // manifests written before `file_names` existed still parse
    let old = Manifest::parse(&base(""), std::path::Path::new("m.toml")).unwrap();
    assert!(old.file_names.is_empty());
    // path separators / traversal are rejected
    for bad in ["../x", "a/b", "a\\b"] {
        let t = base(&format!("file_names = [\"{bad}\"]"));
        assert!(
            Manifest::parse(&t, std::path::Path::new("m.toml")).is_err(),
            "{bad}"
        );
    }
}
