//! Per-profile memory (batch 4): durable lessons an agent writes down so the next task of the same
//! profile starts knowing them.
//!
//! The file lives inside the project, at `<project>/.selachi/memory/<slug>.md`. It is **never**
//! written automatically: only [`append_lessons`] writes, and only an explicit user action calls it.
//! A profile with `memory = true` gets the file attached as context and is asked to end its reply
//! with a `## Lecciones` section, which [`extract_lessons`] turns into bullet lines.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use super::slugify;

/// Most lessons kept from one agent reply.
pub const MAX_LESSONS: usize = 10;
/// Longest lesson kept, in characters.
pub const MAX_LESSON_CHARS: usize = 400;

/// `<project>/.selachi/memory/<slug>.md` (not created).
pub fn memory_path(project: &Path, profile_name: &str) -> PathBuf {
    project
        .join(".selachi")
        .join("memory")
        .join(format!("{}.md", slugify(profile_name)))
}

fn fold_char(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' | 'Á' | 'À' | 'Ä' | 'Â' | 'Ã' | 'Å' => 'a',
        'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'Ó' | 'Ò' | 'Ö' | 'Ô' | 'Õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
        'ñ' | 'Ñ' => 'n',
        other => other,
    }
}

/// Lowercase, accent-free form used to compare headings and duplicate lessons.
fn folded(s: &str) -> String {
    s.chars()
        .flat_map(|c| fold_char(c).to_lowercase())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_lessons_heading(line: &str) -> bool {
    let t = line.trim();
    if !t.starts_with('#') {
        return false;
    }
    let text = t
        .trim_start_matches('#')
        .trim()
        .trim_end_matches(':')
        .trim();
    matches!(folded(text).as_str(), "lecciones" | "lessons")
}

/// The text of a `-` / `*` bullet, or `None` when the line is not one.
fn bullet_text(line: &str) -> Option<&str> {
    let t = line.trim();
    let rest = t.strip_prefix('-').or_else(|| t.strip_prefix('*'))?;
    if rest.is_empty() {
        return Some("");
    }
    rest.starts_with([' ', '\t']).then(|| rest.trim())
}

fn clip(item: &str) -> String {
    let item = item.trim();
    if item.chars().count() <= MAX_LESSON_CHARS {
        item.to_string()
    } else {
        item.chars().take(MAX_LESSON_CHARS).collect()
    }
}

/// The bullet lessons under a `## Lecciones` / `## Lessons` heading (up to [`MAX_LESSONS`], trimmed
/// and without duplicates). No such section means no lessons.
pub fn extract_lessons(agent_text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_section = false;
    for line in agent_text.lines() {
        let t = line.trim();
        if t.starts_with('#') {
            if in_section && !is_lessons_heading(t) {
                break;
            }
            in_section = is_lessons_heading(t);
            continue;
        }
        if !in_section {
            continue;
        }
        let Some(raw) = bullet_text(t) else {
            continue;
        };
        let item = clip(raw);
        if item.is_empty() || out.iter().any(|q| folded(q) == folded(&item)) {
            continue;
        }
        out.push(item);
        if out.len() >= MAX_LESSONS {
            break;
        }
    }
    out
}

/// Append `lessons` to the memory file at `path`, creating the file and its folder. A lesson whose
/// (trimmed, accent-folded) text is already there is not repeated. Each write is a dated block.
/// Returns how many lessons were actually written.
pub fn append_lessons(
    path: &Path,
    profile_name: &str,
    lessons: &[String],
) -> std::io::Result<usize> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut existing = String::new();
    match std::fs::read_to_string(path) {
        Ok(t) => existing = t,
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if !path.exists() {
        let mut f = std::fs::File::create(path)?;
        writeln!(f, "# Memoria del perfil {profile_name}")?;
        writeln!(f)?;
    }
    let seen: Vec<String> = existing
        .lines()
        .filter_map(|l| bullet_text(l))
        .map(folded)
        .filter(|s| !s.is_empty())
        .collect();
    let mut fresh: Vec<String> = Vec::new();
    for lesson in lessons {
        let item = clip(lesson);
        if item.is_empty() {
            continue;
        }
        let key = folded(&item);
        if seen.contains(&key) || fresh.iter().any(|q| folded(q) == key) {
            continue;
        }
        fresh.push(item);
    }
    if fresh.is_empty() {
        return Ok(0);
    }
    let mut f = std::fs::OpenOptions::new().append(true).open(path)?;
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    writeln!(f)?;
    writeln!(f, "## {date} — {profile_name}")?;
    writeln!(f)?;
    for item in &fresh {
        writeln!(f, "- {item}")?;
    }
    Ok(fresh.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_path_is_inside_the_project() {
        let p = memory_path(Path::new("C:/repo"), "Desarrollador");
        assert_eq!(
            p.to_string_lossy().replace('\\', "/"),
            "C:/repo/.selachi/memory/desarrollador.md"
        );
    }

    #[test]
    fn lessons_are_read_from_the_section_only() {
        let text = "Reporte\n\n## Lecciones\n- Usa `cargo fmt` antes de terminar.\n* Los tests viven en `tests/`.\n- Usa `cargo fmt` antes de terminar.\n\n## Otra cosa\n- no es lección\n";
        assert_eq!(
            extract_lessons(text),
            [
                "Usa `cargo fmt` antes de terminar.",
                "Los tests viven en `tests/`."
            ]
        );
        // accents and the English heading are accepted; no section means nothing
        assert_eq!(extract_lessons("## Lecciónes\n- con tilde\n").len(), 1);
        assert_eq!(extract_lessons("## LECCIONES:\n* uno\n").len(), 1);
        assert_eq!(extract_lessons("## Lessons\n- in English\n").len(), 1);
        assert!(extract_lessons("texto sin sección\n- algo\n").is_empty());
        assert!(extract_lessons("## Otra\n- x\n").is_empty());
    }

    #[test]
    fn lessons_are_capped_trimmed_and_deduplicated() {
        let mut text = String::from("## Lecciones\n");
        for i in 0..15 {
            text.push_str(&format!("-   lección {i}  \n"));
        }
        text.push_str(&format!("- {}\n", "x".repeat(MAX_LESSON_CHARS * 2)));
        text.push_str("- lección 1\n");
        let got = extract_lessons(&text);
        assert_eq!(got.len(), MAX_LESSONS);
        assert_eq!(got[0], "lección 0", "whitespace is trimmed");
        // the long one was clipped (it is the 11th, past the cap, so check a shorter case)
        assert!(
            extract_lessons(&format!(
                "## Lecciones\n- {}\n",
                "y".repeat(MAX_LESSON_CHARS * 2)
            ))[0]
                .chars()
                .count()
                == MAX_LESSON_CHARS
        );
    }

    #[test]
    fn appending_creates_the_file_and_does_not_repeat_lessons() {
        let dir = tempfile::tempdir().unwrap();
        let path = memory_path(dir.path(), "Desarrollador");
        assert!(!path.exists());
        let first = append_lessons(
            &path,
            "Desarrollador",
            &["Usa `cargo fmt`.".to_string(), "  ".to_string()],
        )
        .unwrap();
        assert_eq!(first, 1);
        assert!(path.is_file());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# Memoria del perfil Desarrollador"));
        assert!(text.contains("## ") && text.contains(" — Desarrollador"));
        assert!(text.contains("- Usa `cargo fmt`."));
        // a second call with the same lesson adds nothing
        assert_eq!(
            append_lessons(&path, "Desarrollador", &["usa `CARGO FMT`.".to_string()]).unwrap(),
            0
        );
        // a genuinely new one is added in a new dated block
        assert_eq!(
            append_lessons(
                &path,
                "Desarrollador",
                &["Los tests van en `tests/`.".to_string()]
            )
            .unwrap(),
            1
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("## ").count(), 2, "{text}");
        assert!(text.contains("- Los tests van en `tests/`."));
        // duplicates within the same batch are collapsed too
        assert_eq!(
            append_lessons(
                &path,
                "Desarrollador",
                &["Nueva.".to_string(), "nueva.".to_string()]
            )
            .unwrap(),
            1
        );
    }
}
