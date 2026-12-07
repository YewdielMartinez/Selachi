//! Detects file paths written inside inline code spans of assistant replies (`src/lib.rs:12`,
//! `template.toml`, `.env`). Pure and lexical: no gpui, no filesystem. `md` marks the span while
//! flattening and turns it into a tinted, clickable chip.
//!
//! A span is a path when (after removing an optional `:line[:col]` suffix) it is one of:
//! - a word with a `/` or `\` separator (`crates/app/src/main.rs`, `src/components`),
//! - a bare file with a known extension (`template.toml`, `viewer.rs`),
//! - a dotfile (`.env`, `.gitignore`).
//!
//! Everything else stays plain inline code: URLs, text with spaces, calls (`a.b()`,
//! `self.refresh(cx)`), versions (`1.2.3`), Rust paths (`foo::bar`) and fields
//! (`respect_ignore: true`).

use std::ops::Range;

/// Extensions that make a bare `name.ext` a file mention. Lowercase.
const EXTS: &[&str] = &[
    "rs",
    "toml",
    "md",
    "markdown",
    "json",
    "jsonc",
    "json5",
    "yaml",
    "yml",
    "ts",
    "tsx",
    "js",
    "jsx",
    "mjs",
    "cjs",
    "py",
    "pyi",
    "go",
    "java",
    "kt",
    "kts",
    "cs",
    "css",
    "scss",
    "sass",
    "less",
    "styl",
    "html",
    "htm",
    "vue",
    "svelte",
    "astro",
    "php",
    "rb",
    "c",
    "h",
    "cc",
    "cpp",
    "cxx",
    "hpp",
    "hxx",
    "m",
    "mm",
    "swift",
    "sql",
    "sh",
    "bash",
    "zsh",
    "fish",
    "ps1",
    "psm1",
    "bat",
    "cmd",
    "env",
    "lock",
    "txt",
    "text",
    "xml",
    "svg",
    "png",
    "jpg",
    "jpeg",
    "gif",
    "webp",
    "bmp",
    "ico",
    "pdf",
    "ini",
    "cfg",
    "conf",
    "config",
    "log",
    "dockerfile",
    "gradle",
    "proto",
    "rst",
    "tex",
    "bib",
    "csv",
    "tsv",
    "parquet",
    "ipynb",
    "rsx",
    "lua",
    "dart",
    "scala",
    "clj",
    "ex",
    "exs",
    "erl",
    "hs",
    "ml",
    "fs",
    "fsx",
    "nim",
    "zig",
    "tf",
    "hcl",
    "cmake",
    "mk",
];

/// A path found inside an inline code span. Byte ranges are relative to that span.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlinePath {
    /// The path as written (quotes and `:line[:col]` removed), normalized to one string.
    pub path: String,
    /// 1-based line, when the span carried one.
    pub line: Option<u32>,
    /// 1-based column, when the span carried one too.
    pub col: Option<u32>,
    /// The `:line[:col]` suffix, when present.
    pub suffix: Option<Range<usize>>,
}

/// A path found while flattening inline markdown: [`InlinePath`] placed at its byte range in the
/// flattened text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlatPath {
    /// The whole mention (suffix included) in the flattened text.
    pub range: Range<usize>,
    /// The `:line[:col]` suffix in the flattened text, when present.
    pub suffix: Option<Range<usize>>,
    pub path: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

/// Decides whether the text of an inline code span is a path. See the module docs.
pub fn detect(s: &str) -> Option<InlinePath> {
    if s.len() < 2 || s.len() > 1024 {
        return None;
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    // URLs and other schemes; a bare `mailto:` / `http:` would slip past the separator rules.
    if s.contains("://") || s.to_ascii_lowercase().starts_with("mailto:") {
        return None;
    }
    // Calls, generics, Rust paths and glob quotes are not paths.
    if s.contains([
        '(', ')', '<', '>', '|', '*', '?', '{', '}', '[', ']', '`', '"', '\'',
    ]) {
        return None;
    }
    if s.starts_with('-') || s.contains("::") {
        return None;
    }

    // No suffix: the easiest and most common case.
    if is_path_body(s) {
        return Some(InlinePath {
            path: s.to_string(),
            line: None,
            col: None,
            suffix: None,
        });
    }

    // Peel `:line[:col]` from the end (two at most). A drive letter's colon is never followed by
    // digits only, so `C:\dev\a.rs:7` peels just the `7`.
    let mut body = s;
    let mut nums: Vec<u32> = Vec::new();
    while nums.len() < 2 {
        let Some((head, tail)) = body.rsplit_once(':') else {
            break;
        };
        if head.len() < 2 || !is_line_num(tail) {
            break;
        }
        nums.push(tail.parse().ok()?);
        body = head;
    }
    if nums.is_empty() || !is_path_body(body) {
        return None;
    }
    nums.reverse();
    let line = nums.first().copied();
    let col = nums.get(1).copied();
    Some(InlinePath {
        path: body.to_string(),
        line,
        col,
        suffix: Some(body.len()..s.len()),
    })
}

fn is_line_num(s: &str) -> bool {
    !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Is the suffix-free `s` shaped like a path?
fn is_path_body(s: &str) -> bool {
    if s.len() < 2 {
        return false;
    }
    let b = s.as_bytes();

    // Drive letter: `C:\x`, `C:/x` (a second colon is a location suffix, peeled earlier).
    if b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
        return !s[2..].contains(':');
    }
    // A colon anywhere else is a field / scheme, not a path.
    if s.contains(':') {
        return false;
    }
    // UNC share: `\\server\share`.
    if let Some(rest) = s.strip_prefix("\\\\") {
        return !rest.is_empty() && rest.contains('\\') && !rest.starts_with('\\');
    }
    // Protocol-relative `//x` is not a local path.
    if s.starts_with("//") {
        return false;
    }

    if s.contains('/') || s.contains('\\') {
        let last = s
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("");
        if last.is_empty() {
            // A directory (`src/`): it needs something alphabetic to be a path.
            return s.chars().any(char::is_alphabetic);
        }
        // Reject fractions, dates and float math (`1/2`, `10/12/2025`, `0.0/0.0`) but keep
        // `and/or` and `src/app`.
        return last.chars().any(char::is_alphabetic);
    }

    is_dotfile(s) || has_known_ext(s)
}

fn is_dotfile(s: &str) -> bool {
    s.len() > 1
        && s.starts_with('.')
        && !s.starts_with("..")
        && s[1..].chars().any(|c| c.is_ascii_alphabetic())
        && s[1..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn has_known_ext(s: &str) -> bool {
    s.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && EXTS.contains(&ext.to_ascii_lowercase().as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> (String, Option<u32>, Option<u32>) {
        let p = detect(s).unwrap_or_else(|| panic!("expected a path: {s}"));
        (p.path, p.line, p.col)
    }

    #[test]
    fn recognises_paths_with_and_without_location() {
        assert_eq!(
            ok("crates/ui_viewer/src/tree_panel.rs:3"),
            ("crates/ui_viewer/src/tree_panel.rs".into(), Some(3), None)
        );
        assert_eq!(
            ok("integrations.rs:353"),
            ("integrations.rs".into(), Some(353), None)
        );
        assert_eq!(ok("template.toml"), ("template.toml".into(), None, None));
        assert_eq!(ok("viewer.rs:1251"), ("viewer.rs".into(), Some(1251), None));
        assert_eq!(ok(".env"), (".env".into(), None, None));
        assert_eq!(ok(".gitignore"), (".gitignore".into(), None, None));
        assert_eq!(ok(".env.local"), (".env.local".into(), None, None));
        assert_eq!(
            ok(r"crates\app\main.rs:10:5"),
            (r"crates\app\main.rs".into(), Some(10), Some(5))
        );
        assert_eq!(
            ok(r"C:\dev\Selachi\a.rs:7"),
            (r"C:\dev\Selachi\a.rs".into(), Some(7), None)
        );
        assert_eq!(ok("docs/PLAN.md"), ("docs/PLAN.md".into(), None, None));
        assert_eq!(ok("src/components"), ("src/components".into(), None, None));
        assert_eq!(ok("./run.sh"), ("./run.sh".into(), None, None));
    }

    #[test]
    fn rejects_what_is_not_a_path() {
        for s in [
            "respect_ignore: true",
            "self.refresh(cx)",
            "a.b()",
            "1.2.3",
            "foo::bar",
            "https://x.dev/a.rs",
            "http://localhost",
            "mailto:a@b.com",
            "v1.2.3",
            "1/2",
            "10/12/2025",
            "0.0/0.0",
            "x/2",
            "plainword",
            "foo.bar",
            "Vec<String>",
            "*quoted*",
            "-p",
            "",
            ".",
        ] {
            assert!(detect(s).is_none(), "should not be a path: {s:?}");
        }
    }

    #[test]
    fn suffix_range_covers_line_and_column() {
        let s = "crates/a.rs:12:3";
        let p = detect(s).unwrap();
        let suffix = p.suffix.expect("suffix");
        assert_eq!(&s[suffix], ":12:3");
        assert_eq!((p.line, p.col), (Some(12), Some(3)));
        assert!(detect("template.toml").unwrap().suffix.is_none());
    }

    #[test]
    fn a_dotfile_with_a_line_is_still_a_path() {
        assert_eq!(ok(".env:4"), (".env".into(), Some(4), None));
    }
}
