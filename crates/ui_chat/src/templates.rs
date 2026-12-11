//! Prompt templates ("Plantillas"): the built-in starters, the `.selachi/templates/*.md` and
//! user-folder templates, their `{placeholder}` parsing/filling and the "save as template" writer.
//! Pure data and file work: the form that asks for the placeholders lives in the composer.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use ui_kit::Icon;

/// Invisible marker the welcome chips carry so the composer knows a chip opens a template form
/// instead of dropping text. It never reaches the field.
pub const CHIP_PREFIX: &str = "\u{2063}plantilla:";

/// Every `.md` of a templates folder is read at most as this many bytes (a runaway file must not
/// be loaded whole).
const MAX_TEMPLATE_BYTES: u64 = 256 * 1024;

/// One template: what the palette and the welcome screen show and the body they fill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub title: String,
    pub icon: Icon,
    /// The prompt, with `{placeholder}` tokens still in place.
    pub body: String,
    /// The built-in slug (`arreglar-bug`); `None` for a user template.
    pub builtin: Option<&'static str>,
    /// The `.md` it was read from, when it has one.
    pub source: Option<PathBuf>,
}

/// The static shape of a built-in template (its fields are `'static` so they can be a `const`).
struct Builtin {
    slug: &'static str,
    title: &'static str,
    icon: &'static str,
    body: &'static str,
    chip: &'static str,
}

const BUILTINS: &[Builtin] = &[
    Builtin {
        slug: "arreglar-bug",
        title: "Arreglar un bug",
        icon: "alert",
        body: "Arregla este bug en {archivo}.\n\nQué ocurre: {descripción del bug}\n\nReproduce el problema, encuentra la causa raíz y aplica el arreglo mínimo. Añade un test que lo cubra.",
        chip: "\u{2063}plantilla:arreglar-bug",
    },
    Builtin {
        slug: "escribir-tests",
        title: "Escribir tests",
        icon: "check",
        body: "Escribe tests para {archivo}. Cubre el camino feliz, los casos límite y los errores; sigue el estilo de los tests que ya existen.",
        chip: "\u{2063}plantilla:escribir-tests",
    },
    Builtin {
        slug: "revisar-pr",
        title: "Revisar un PR",
        icon: "review",
        body: "Revisa el PR #{número de PR}: busca riesgos, errores y cambios que rompan compatibilidad. Resume qué cambia y qué falta antes de fusionar.",
        chip: "\u{2063}plantilla:revisar-pr",
    },
    Builtin {
        slug: "explicar-codigo",
        title: "Explicar este código",
        icon: "info",
        body: "Explica {archivo} paso a paso: qué hace, cómo está organizado y qué partes conviene revisar antes de tocarlo.",
        chip: "\u{2063}plantilla:explicar-codigo",
    },
    Builtin {
        slug: "refactorizar",
        title: "Refactorizar",
        icon: "tune",
        body: "Refactoriza {archivo} sin cambiar su comportamiento: reduce la duplicación, aclara los nombres y divide las funciones largas. Mantén los tests en verde.",
        chip: "\u{2063}plantilla:refactorizar",
    },
    Builtin {
        slug: "documentar",
        title: "Documentar",
        icon: "note",
        body: "Documenta {archivo}: explica qué hace, sus partes principales y cómo se usa. Actualiza los comentarios y el README si hace falta.",
        chip: "\u{2063}plantilla:documentar",
    },
];

/// Map the `icon` of a front-matter (or a built-in name) to an existing [`Icon`].
pub fn icon_from_name(name: &str) -> Icon {
    match name.trim().to_ascii_lowercase().as_str() {
        "alert" | "bug" | "error" => Icon::Alert,
        "check" | "test" | "tests" => Icon::Check,
        "review" | "pr" => Icon::Review,
        "search" | "info" | "explain" => Icon::Info,
        "tune" | "refactor" => Icon::Tune,
        "note" | "document" | "doc" => Icon::Note,
        "mic" | "voice" => Icon::Mic,
        "sparkle" => Icon::Sparkle,
        "terminal" => Icon::Terminal,
        "bolt" => Icon::Bolt,
        _ => Icon::Note,
    }
}

/// The six built-in starters, in palette order.
pub fn builtins() -> Vec<Template> {
    BUILTINS
        .iter()
        .map(|b| Template {
            title: b.title.to_string(),
            icon: icon_from_name(b.icon),
            body: b.body.to_string(),
            builtin: Some(b.slug),
            source: None,
        })
        .collect()
}

/// The built-in template a welcome chip stands for (see [`CHIP_PREFIX`]).
pub fn template_for_chip(text: &str) -> Option<Template> {
    let slug = text.trim().strip_prefix(CHIP_PREFIX)?;
    builtin_for_slug(slug)
}

/// The built-in with `slug`, if there is one.
pub fn builtin_for_slug(slug: &str) -> Option<Template> {
    BUILTINS.iter().find(|b| b.slug == slug).map(|b| Template {
        title: b.title.to_string(),
        icon: icon_from_name(b.icon),
        body: b.body.to_string(),
        builtin: Some(b.slug),
        source: None,
    })
}

/// `(chip label, chip text)` for the welcome screen: the chip text is the invisible sentinel that
/// makes the composer open the template form (never a prompt put in the field).
pub fn starter_chips() -> Vec<(&'static str, &'static str)> {
    BUILTINS.iter().map(|b| (b.title, b.chip)).collect()
}

/// One `{...}` of a body: the label shown in the form and whether it names a file (its field gets
/// the `@file` search).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placeholder {
    /// The text inside the braces, trimmed (`descripción del bug`).
    pub label: String,
    /// The field is a file path: it is filled as an `@mention`.
    pub is_file: bool,
}

fn is_file_label(label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    l.contains("archivo")
        || l.contains("fichero")
        || l.contains("ruta")
        || l.contains("path")
        || l.contains("file")
}

/// The placeholders of `body`, in order of first appearance and without repeats.
pub fn placeholders(body: &str) -> Vec<Placeholder> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        // `{{` escapes a literal brace.
        if bytes.get(i + 1) == Some(&b'{') {
            i += 2;
            continue;
        }
        let Some(close) = body[i + 1..].find('}').map(|p| i + 1 + p) else {
            break;
        };
        let label = body[i + 1..close].trim();
        if !label.is_empty()
            && label.len() <= 80
            && !label.contains('{')
            && seen.insert(label.to_string())
        {
            out.push(Placeholder {
                label: label.to_string(),
                is_file: is_file_label(label),
            });
        }
        i = close + 1;
    }
    out
}

/// Fills `body` with `values` (`(label, value)`). File placeholders get an `@` before the path
/// when the value does not carry one; empty values leave the token in place so the user notices.
pub fn fill(body: &str, values: &[(String, String)]) -> String {
    let mut out = body.to_string();
    for (label, value) in values {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let token = format!("{{{label}}}");
        let replacement = if is_file_label(label) && !value.starts_with('@') {
            format!("@{value}")
        } else {
            value.to_string()
        };
        out = out.replace(&token, &replacement);
    }
    out
}

/// A title derived from the body's first non-empty line (for "save as template").
pub fn title_from_body(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let line = line.trim_start_matches(['#', '-', '*', '>', ' ']).trim();
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    if title.is_empty() {
        "Plantilla".to_string()
    } else {
        title
    }
}

/// A filesystem-safe slug for a template title (`Escribir tests` → `escribir-tests`).
pub fn slugify(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut dash = false;
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "plantilla".to_string()
    } else {
        out.chars().take(60).collect()
    }
}

/// Splits the leading `---` front-matter from the body. Keys are lower-cased and trimmed.
fn split_front_matter(text: &str) -> (Vec<(String, String)>, &str) {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return (Vec::new(), text);
    };
    if first.trim() != "---" {
        return (Vec::new(), text);
    }
    let mut meta = Vec::new();
    let mut offset = first.len() + 1;
    for line in lines {
        offset += line.len() + 1;
        if line.trim() == "---" {
            let body = text.get(offset..).unwrap_or("");
            return (meta, body);
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let value = v.trim().trim_matches(['"', '\'']).to_string();
            if !key.is_empty() {
                meta.push((key, value));
            }
        }
    }
    // No closing marker: it was never front-matter.
    (Vec::new(), text)
}

/// Parses a template `.md` (front-matter `title` / `icon`, body after the second `---`).
/// `fallback_title` names it when the file omits the title (typically its file stem).
pub fn parse_md(text: &str, fallback_title: &str, source: Option<PathBuf>) -> Template {
    let (meta, body) = split_front_matter(text);
    let title = meta
        .iter()
        .find(|(k, _)| k == "title")
        .map(|(_, v)| v.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| fallback_title.to_string());
    let icon = meta
        .iter()
        .find(|(k, _)| k == "icon")
        .map(|(_, v)| icon_from_name(v))
        .unwrap_or(Icon::Note);
    Template {
        title,
        icon,
        body: body.trim_start_matches(['\r', '\n']).trim_end().to_string(),
        builtin: None,
        source,
    }
}

/// Every template `.md` of `dir` (missing folders are simply empty), sorted by file name.
pub fn load_dir(dir: &Path) -> Vec<Template> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md")))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if len > MAX_TEMPLATE_BYTES {
                return None;
            }
            let text = std::fs::read_to_string(&path).ok()?;
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Plantilla".to_string());
            Some(parse_md(&text, &stem, Some(path)))
        })
        .collect()
}

/// The project's and the user's templates. Blocking: background only.
pub fn load_all(project_root: Option<&Path>, user_dir: Option<&Path>) -> Vec<Template> {
    let mut out = Vec::new();
    if let Some(dir) = user_dir {
        out.extend(load_dir(dir));
    }
    if let Some(dir) = project_templates_dir(project_root) {
        out.extend(load_dir(&dir));
    }
    out
}

/// `<project>/.selachi/templates`.
pub fn project_templates_dir(root: Option<&Path>) -> Option<PathBuf> {
    root.map(|r| r.join(".selachi").join("templates"))
}

/// The markdown of a saved template: front-matter (title and optional icon) plus the body.
pub fn template_md(title: &str, icon: Option<&str>, body: &str) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("title: {}\n", title.trim()));
    if let Some(icon) = icon {
        out.push_str(&format!("icon: {}\n", icon.trim()));
    }
    out.push_str("---\n\n");
    out.push_str(body.trim_end());
    out.push('\n');
    out
}

/// Writes `<dir>/<slug>.md` (adding `-2`, `-3`… instead of overwriting). Blocking: background only.
pub fn save_template(
    dir: &Path,
    title: &str,
    icon: Option<&str>,
    body: &str,
) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let slug = slugify(title);
    let mut path = dir.join(format!("{slug}.md"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{slug}-{n}.md"));
        n += 1;
    }
    std::fs::write(&path, template_md(title, icon, body))?;
    Ok(path)
}

/// The templates whose title matches `query` (case-insensitive substring or subsequence), in order.
pub fn filter(templates: &[Template], query: &str) -> Vec<Template> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return templates.to_vec();
    }
    let subseq = |hay: &str, needle: &str| {
        let mut it = hay.chars();
        needle.chars().all(|n| it.any(|h| h == n))
    };
    templates
        .iter()
        .filter(|t| {
            let title = t.title.to_lowercase();
            title.contains(&q) || subseq(&title, &q)
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_have_titles_bodies_and_placeholders() {
        let all = builtins();
        assert_eq!(all.len(), 6);
        assert_eq!(all[0].title, "Arreglar un bug");
        assert_eq!(all[0].builtin, Some("arreglar-bug"));
        assert!(
            all.iter()
                .all(|t| !t.title.is_empty() && !t.body.is_empty())
        );
        assert!(all.iter().any(|t| t.title == "Escribir tests"));
        assert!(all.iter().any(|t| t.title == "Revisar un PR"));
        assert!(all.iter().any(|t| t.title == "Explicar este código"));
        assert!(all.iter().any(|t| t.title == "Refactorizar"));
        assert!(all.iter().any(|t| t.title == "Documentar"));
    }

    #[test]
    fn placeholders_are_unique_ordered_and_classified() {
        let body = "Arregla {archivo} y revisa {archivo}. Bug: {descripción del bug}.";
        let p = placeholders(body);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].label, "archivo");
        assert!(p[0].is_file);
        assert_eq!(p[1].label, "descripción del bug");
        assert!(!p[1].is_file);
        // doubles are escaped and singles must be closed.
        assert!(
            placeholders("{{literal}} y {x}")
                .iter()
                .any(|p| p.label == "x")
        );
        assert!(placeholders("sin cerrar {nada").is_empty());
    }

    #[test]
    fn fill_replaces_tokens_and_prefixes_at_for_files() {
        let body = "Arregla {archivo}. Bug: {descripción del bug}.";
        let out = fill(
            body,
            &[
                ("archivo".to_string(), "src/lib.rs".to_string()),
                (
                    "descripción del bug".to_string(),
                    "el botón no responde".to_string(),
                ),
            ],
        );
        assert_eq!(out, "Arregla @src/lib.rs. Bug: el botón no responde.");
    }

    #[test]
    fn fill_keeps_at_and_skips_empty_values() {
        let body = "{archivo} {otro}";
        let out = fill(
            body,
            &[
                ("archivo".to_string(), "@src/a.ts".to_string()),
                ("otro".to_string(), "   ".to_string()),
            ],
        );
        assert_eq!(out, "@src/a.ts {otro}");
    }

    #[test]
    fn chip_sentinel_opens_the_matching_builtin() {
        let chips = starter_chips();
        assert_eq!(chips.len(), 6);
        for (label, chip) in &chips {
            assert!(!label.is_empty());
            let t = template_for_chip(chip).expect("chip maps to a template");
            assert_eq!(&t.title, label);
        }
        assert!(template_for_chip("no es una plantilla").is_none());
    }

    #[test]
    fn load_dir_reads_front_matter_and_falls_back_to_the_file_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("deploy.md"),
            "---\ntitle: Desplegar\nicon: bolt\n---\n\nDespliega {archivo} a producción.\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("sin-titulo.md"), "Solo cuerpo {archivo}.").unwrap();
        std::fs::write(dir.path().join("ignored.txt"), "no").unwrap();
        let found = load_dir(dir.path());
        assert_eq!(found.len(), 2);
        let deploy = found.iter().find(|t| t.title == "Desplegar").unwrap();
        assert_eq!(deploy.icon, Icon::Bolt);
        assert_eq!(deploy.body, "Despliega {archivo} a producción.");
        assert!(deploy.source.is_some());
        assert!(found.iter().any(|t| t.title == "sin-titulo"));
    }

    #[test]
    fn missing_folder_is_empty_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_dir(&dir.path().join("nope")).is_empty());
    }

    #[test]
    fn save_template_writes_front_matter_and_a_unique_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = save_template(
            dir.path(),
            "Revisar PR",
            Some("review"),
            "Revisa {archivo}.",
        )
        .unwrap();
        assert_eq!(path.file_name().unwrap(), "revisar-pr.md");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "---\ntitle: Revisar PR\nicon: review\n---\n\nRevisa {archivo}.\n"
        );
        let second = save_template(dir.path(), "Revisar PR", None, "Otra.").unwrap();
        assert_eq!(second.file_name().unwrap(), "revisar-pr-2.md");
        assert!(!std::fs::read_to_string(&second).unwrap().contains("icon:"));
    }

    #[test]
    fn title_and_slug_come_from_the_first_line() {
        assert_eq!(
            title_from_body("\n\n  Arregla el bug\nresto"),
            "Arregla el bug"
        );
        assert_eq!(title_from_body("   "), "Plantilla");
        assert_eq!(
            slugify("Escribir tests de integración"),
            "escribir-tests-de-integraci-n"
        );
        assert_eq!(slugify("!!!"), "plantilla");
    }

    #[test]
    fn filter_matches_titles() {
        let all = builtins();
        let bug = filter(&all, "bug");
        assert_eq!(bug.len(), 1);
        assert_eq!(bug[0].title, "Arreglar un bug");
        assert_eq!(filter(&all, "escr").len(), 1);
        assert_eq!(filter(&all, "").len(), all.len());
        assert!(filter(&all, "zzz").is_empty());
    }
}
