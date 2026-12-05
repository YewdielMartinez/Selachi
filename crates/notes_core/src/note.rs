//! A note: the file's body plus the one optional front matter key Selachi writes (`pinned`).

use std::path::PathBuf;

/// One note read from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub path: PathBuf,
    /// The file stem (the name the user sees and links with `[[...]]`).
    pub title: String,
    /// The Markdown without the front matter.
    pub body: String,
    pub pinned: bool,
}

/// Splits a file's text into `(pinned, body)`.
///
/// Front matter is recognised only when it is a `---` block whose lines are all `pinned: <bool>`
/// and that is closed by another `---`. Anything else is body, unchanged.
pub fn parse(raw: &str) -> (bool, &str) {
    let Some(rest) = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))
    else {
        return (false, raw);
    };
    let mut pinned = None;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let t = line.trim_end_matches(['\r', '\n']);
        if t == "---" {
            return match pinned {
                Some(value) => (value, &rest[offset + line.len()..]),
                None => (false, raw),
            };
        }
        match t.split_once(':') {
            Some(("pinned", value)) => pinned = Some(value.trim() == "true"),
            _ => return (false, raw),
        }
        offset += line.len();
    }
    (false, raw)
}

/// The text to write for `body` with the given pin. A body that starts with `---` also gets its
/// front matter (`pinned: false`) so it is never mistaken for one.
pub fn serialize(pinned: bool, body: &str) -> String {
    if pinned || body.starts_with("---") {
        format!("---\npinned: {pinned}\n---\n{body}")
    } else {
        body.to_string()
    }
}
