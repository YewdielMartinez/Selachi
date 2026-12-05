//! `[[nota]]` references.

use crate::note::Note;

/// The distinct targets of `[[target]]` (or `[[target|shown text]]`) in `body`, in order of
/// appearance. Links do not span lines.
pub fn links(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in body.lines() {
        let mut rest = line;
        while let Some(start) = rest.find("[[") {
            let after = &rest[start + 2..];
            let Some(end) = after.find("]]") else {
                break;
            };
            let target = after[..end].split('|').next().unwrap_or("").trim();
            if !target.is_empty() && !out.iter().any(|t| t.eq_ignore_ascii_case(target)) {
                out.push(target.to_string());
            }
            rest = &after[end + 2..];
        }
    }
    out
}

/// The note a link points to: its title, matched without case and without a `.md` suffix. An
/// exact-case match wins over a case-insensitive one.
pub fn find_link<'a>(notes: impl IntoIterator<Item = &'a Note>, target: &str) -> Option<&'a Note> {
    let t = target.trim();
    let t = match t.len().checked_sub(3) {
        Some(n) if t.is_char_boundary(n) && t[n..].eq_ignore_ascii_case(".md") => &t[..n],
        _ => t,
    };
    let mut loose = None;
    for note in notes {
        if note.title == t {
            return Some(note);
        }
        if loose.is_none() && note.title.eq_ignore_ascii_case(t) {
            loose = Some(note);
        }
    }
    loose
}
