//! Pure helpers for the viewer's text-selection actions: the line range a selection covers, the
//! `path:start-end` text the host quotes, and the "Copiar con ruta" clipboard payload.
//!
//! The selection model (`ui_kit::SelectionGroup`) addresses text as `(segment, byte)`. In the code
//! and diff bodies a segment is a file line, so its line range is exact. In a rendered Markdown
//! body segments are text runs, not lines; there the range is resolved against the document text by
//! the first and last non-empty lines of the selection.

use std::path::Path;

use ui_kit::SelPos;

use crate::reveal::relative_path;

/// 1-based, inclusive line range covered by the selection `(anchor, head)` of a line-per-segment
/// body. A head at column 0 of a later line does not include that empty trailing line.
pub fn line_range((anchor, head): (SelPos, SelPos)) -> (u32, u32) {
    let mut last = head.seg;
    if last > anchor.seg && head.offset == 0 {
        last -= 1;
    }
    ((anchor.seg as u32) + 1, (last as u32) + 1)
}

/// `"42"` for a single line, `"42-57"` for a range. Used in `path:start-end` mentions.
pub fn line_span(lines: (u32, u32)) -> String {
    if lines.0 == lines.1 {
        lines.0.to_string()
    } else {
        format!("{}-{}", lines.0, lines.1)
    }
}

/// The `ruta:línea-línea` text of a selection: relative to `root` when it is inside it, absolute
/// otherwise.
pub fn path_with_lines(root: Option<&Path>, path: &Path, lines: (u32, u32)) -> String {
    let shown = root
        .and_then(|r| relative_path(r, path))
        .unwrap_or_else(|| path.display().to_string());
    format!("{shown}:{}", line_span(lines))
}

/// "Copiar con ruta": the selected text, then its `ruta:línea-línea` on its own line.
pub fn copy_with_path(root: Option<&Path>, path: &Path, lines: (u32, u32), text: &str) -> String {
    format!("{}\n\n{}", text, path_with_lines(root, path, lines))
}

/// The 1-based line range of `selected` inside `doc`. Segments of a rendered body are text runs,
/// so the first and last non-empty selected lines are located in the document (trimmed, allowing a
/// Markdown prefix such as `# ` before them). `None` when the text cannot be found.
pub fn locate_lines(doc: &str, selected: &str) -> Option<(u32, u32)> {
    // Rendering drops Markdown markers (`#`, `*`, `_`) and reflows whitespace, so compare the
    // alphanumeric letters only.
    fn norm(s: &str) -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    }
    let mut wanted = selected.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = norm(wanted.next()?);
    let rest: Vec<String> = wanted.map(norm).collect();
    let last = rest.last().cloned().unwrap_or_else(|| first.clone());
    if first.is_empty() {
        return None;
    }
    let lines: Vec<&str> = doc.lines().collect();
    let start = lines.iter().position(|l| norm(l).contains(&first))?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start)
        .find(|(_, l)| norm(l).contains(&last))
        .map_or(start, |(i, _)| i);
    Some(((start as u32) + 1, (end as u32) + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_on_one_line_is_one_line() {
        let sel = (SelPos::new(4, 2), SelPos::new(4, 19));
        assert_eq!(line_range(sel), (5, 5));
        assert_eq!(line_span(line_range(sel)), "5");
    }

    #[test]
    fn a_selection_across_lines_includes_the_last_one() {
        let sel = (SelPos::new(1, 0), SelPos::new(3, 7));
        assert_eq!(line_range(sel), (2, 4));
    }

    #[test]
    fn a_head_at_column_zero_does_not_count_the_empty_line() {
        let sel = (SelPos::new(1, 0), SelPos::new(3, 0));
        assert_eq!(line_range(sel), (2, 3));
        assert_eq!(line_span(line_range(sel)), "2-3");
    }

    #[test]
    fn the_path_is_relative_when_inside_the_root_and_uses_windows_separators() {
        let root = Path::new(r"C:\proyecto");
        let path = root.join("src").join("main.rs");
        let shown = path_with_lines(Some(root), &path, (7, 9));
        let rel = Path::new("src").join("main.rs").display().to_string();
        assert_eq!(shown, format!("{rel}:7-9"));
        #[cfg(windows)]
        assert!(shown.contains('\\'), "{shown}");
        assert_eq!(
            path_with_lines(None, Path::new(r"C:\otro\a.rs"), (1, 1)),
            r"C:\otro\a.rs:1"
        );
    }

    #[test]
    fn copy_with_path_keeps_the_text_and_appends_the_location() {
        let out = copy_with_path(
            Some(Path::new(r"C:\proyecto")),
            Path::new(r"C:\proyecto\README.md"),
            (3, 4),
            "hola\nmundo",
        );
        assert_eq!(out, "hola\nmundo\n\nREADME.md:3-4");
    }

    #[test]
    fn locate_lines_finds_the_markdown_source_lines() {
        let doc = "# Título\n\nUn párrafo con *texto*.\n\n```rust\nfn main() {}\n```\n";
        assert_eq!(locate_lines(doc, "Título"), Some((1, 1)));
        assert_eq!(
            locate_lines(doc, "Un párrafo con texto.\nfn main() {}"),
            Some((3, 6))
        );
        assert_eq!(locate_lines(doc, "no está"), None);
        assert_eq!(locate_lines(doc, "  \n  "), None);
    }
}
