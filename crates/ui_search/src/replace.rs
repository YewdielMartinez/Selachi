//! Project-wide replace: the pure half («Reemplazar» in the search panel) plus the file write.
//!
//! The matches come from the same matcher the search uses ([`SearchOptions::matcher`]), so a
//! replace touches exactly what the results showed. Capture groups (`$1`, `${name}`) are expanded
//! with the regex crate only in regex mode and only when the replacement has a `$`; a match the
//! regex crate would expand differently is refused, never guessed.
//!
//! Safety: each selected line carries the [`line_digest`] the search recorded. Before a line is
//! replaced its current content must hash to the same value; otherwise the whole file is skipped
//! as changed since the search. Line terminators (`\n`, `\r\n`), a missing final newline and a BOM
//! are kept byte for byte. Binary and non-UTF-8 files are never written.
//!
//! No GPUI here: unit-tested.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::Path;

use grep_matcher::Matcher;
use grep_regex::RegexMatcher;
use regex::{Regex, RegexBuilder};

use crate::engine::{SearchError, SearchOptions};

/// UTF-8 byte order mark (kept out of the matching, written back unchanged).
const BOM: char = '\u{feff}';

/// Digest of a line's content (its text without the `\n` / `\r` terminator, BOM included). The
/// search stores it on every hit; the replace compares it before writing.
pub fn line_digest(line: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    line.hash(&mut hasher);
    hasher.finish()
}

/// What stopped a replace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplaceError {
    /// The search pattern does not compile (the same error the search shows).
    Pattern(SearchError),
    /// Line `line` no longer holds what the search saw (or no longer exists).
    Changed { line: u32 },
    /// The regex crate would expand the captures of a match on line `line` differently.
    Expansion { line: u32 },
}

impl fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplaceError::Pattern(e) => write!(f, "{e}"),
            ReplaceError::Changed { line } => {
                write!(f, "La línea {line} cambió desde la búsqueda")
            }
            ReplaceError::Expansion { line } => {
                write!(f, "No se pudo expandir el reemplazo en la línea {line}")
            }
        }
    }
}

impl std::error::Error for ReplaceError {}

/// A line the user chose to replace, as the search saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedLine {
    /// 1-based line number.
    pub line: u32,
    /// [`line_digest`] of the line when the search found it.
    pub digest: u64,
}

/// The new text of a file and how many matches it replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    pub text: String,
    pub count: usize,
}

/// The search pattern and the replacement, compiled once for a whole replace.
#[derive(Clone)]
pub struct ReplacePattern {
    matcher: RegexMatcher,
    replacement: String,
    /// Set in regex mode when the replacement has a `$`: expands `$1` / `${name}`.
    expander: Option<Regex>,
}

impl ReplacePattern {
    /// Compiles the search `options` (the same ones the results came from) and the replacement.
    /// Literal mode (`regex` off) always inserts the replacement as typed.
    pub fn new(options: &SearchOptions, replacement: &str) -> Result<Self, ReplaceError> {
        let matcher = options.matcher().map_err(ReplaceError::Pattern)?;
        let expander = if options.regex && replacement.contains('$') {
            let regex = RegexBuilder::new(options.text.trim())
                .case_insensitive(!options.case_sensitive)
                .build()
                .map_err(|e| ReplaceError::Pattern(SearchError::InvalidRegex(e.to_string())))?;
            Some(regex)
        } else {
            None
        };
        Ok(Self {
            matcher,
            replacement: replacement.to_owned(),
            expander,
        })
    }

    /// The matches of `line` (its content, without terminator; `number` is only for errors) and
    /// the text each one becomes, in order. Empty when nothing matches.
    pub fn plan_line(
        &self,
        line: &str,
        number: u32,
    ) -> Result<Vec<(Range<usize>, String)>, ReplaceError> {
        let mut ranges = Vec::new();
        // The matcher's error type is `NoError`, as in the search.
        let _ = Matcher::find_iter(&self.matcher, line.as_bytes(), |m| {
            ranges.push(m.start()..m.end());
            true
        });
        let mut edits = Vec::with_capacity(ranges.len());
        for range in ranges {
            let new = match &self.expander {
                None => self.replacement.clone(),
                Some(regex) => {
                    // Only trust the expansion when the regex finds the very span the engine did.
                    let caps = regex
                        .captures_at(line, range.start)
                        .filter(|c| c.get(0).is_some_and(|m| m.range() == range))
                        .ok_or(ReplaceError::Expansion { line: number })?;
                    let mut out = String::new();
                    caps.expand(&self.replacement, &mut out);
                    out
                }
            };
            edits.push((range, new));
        }
        Ok(edits)
    }
}

/// Replaces the `expected` lines of `text` and returns the new text. Every other byte is kept.
/// Fails (writing nothing) when one expected line changed or vanished since the search.
pub fn replace_in_text(
    pattern: &ReplacePattern,
    text: &str,
    expected: &[ExpectedLine],
) -> Result<Replaced, ReplaceError> {
    let wanted: HashMap<u32, u64> = expected.iter().map(|e| (e.line, e.digest)).collect();
    let mut seen = HashSet::new();
    let mut out = String::with_capacity(text.len());
    let mut count = 0usize;
    for (index, segment) in text.split_inclusive('\n').enumerate() {
        let line = u32::try_from(index + 1).unwrap_or(u32::MAX);
        let Some(&digest) = wanted.get(&line) else {
            out.push_str(segment);
            continue;
        };
        seen.insert(line);
        // The search reads through a BOM sniffer, so a BOM is never part of a line it hashed or
        // matched: strip it here too and write it back unchanged.
        let (bom, raw) = match segment.strip_prefix(BOM) {
            Some(rest) if index == 0 => (&segment[..BOM.len_utf8()], rest),
            _ => ("", segment),
        };
        let (body, terminator) = split_terminator(raw);
        if line_digest(body) != digest {
            return Err(ReplaceError::Changed { line });
        }
        let edits = pattern.plan_line(body, line)?;
        if edits.is_empty() {
            return Err(ReplaceError::Changed { line });
        }
        out.push_str(bom);
        let mut pos = 0;
        for (range, new) in &edits {
            out.push_str(&body[pos..range.start]);
            out.push_str(new);
            pos = range.end;
        }
        out.push_str(&body[pos..]);
        out.push_str(terminator);
        count += edits.len();
    }
    if let Some(e) = expected.iter().find(|e| !seen.contains(&e.line)) {
        return Err(ReplaceError::Changed { line: e.line });
    }
    Ok(Replaced { text: out, count })
}

/// Splits a raw line into its content and its terminator (every trailing `\r` / `\n`), the same
/// split the search uses to build the hit text.
fn split_terminator(segment: &str) -> (&str, &str) {
    let content_len = segment.trim_end_matches(['\r', '\n']).len();
    segment.split_at(content_len)
}

/// Why a file was not written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    /// Contains a NUL byte: never touched.
    Binary,
    /// Not valid UTF-8: never touched.
    NotUtf8,
    /// Changed since the search (the expected lines differ or are gone).
    Changed,
    /// Could not read, expand or write it (the message says why).
    Failed(String),
}

impl fmt::Display for Skip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Skip::Binary => f.write_str("binario"),
            Skip::NotUtf8 => f.write_str("no es UTF-8"),
            Skip::Changed => f.write_str("cambió desde la búsqueda"),
            Skip::Failed(e) => f.write_str(e),
        }
    }
}

/// The result of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOutcome {
    /// The file was written with `count` matches replaced.
    Replaced { count: usize },
    /// The file was left as it was.
    Skipped(Skip),
}

/// Reads `path`, replaces the `expected` lines and writes it back when something changed.
/// Binary, non-UTF-8 and changed files are skipped and left byte for byte as they were.
pub fn replace_in_file(
    path: &Path,
    pattern: &ReplacePattern,
    expected: &[ExpectedLine],
) -> FileOutcome {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => return FileOutcome::Skipped(Skip::Failed(format!("no se pudo leer: {e}"))),
    };
    if bytes.contains(&0) {
        return FileOutcome::Skipped(Skip::Binary);
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return FileOutcome::Skipped(Skip::NotUtf8);
    };
    let replaced = match replace_in_text(pattern, &text, expected) {
        Ok(replaced) => replaced,
        Err(ReplaceError::Changed { .. }) => return FileOutcome::Skipped(Skip::Changed),
        Err(e) => return FileOutcome::Skipped(Skip::Failed(e.to_string())),
    };
    if replaced.count == 0 {
        return FileOutcome::Replaced { count: 0 };
    }
    match fs::write(path, replaced.text) {
        Ok(()) => FileOutcome::Replaced {
            count: replaced.count,
        },
        Err(e) => FileOutcome::Skipped(Skip::Failed(format!("no se pudo escribir: {e}"))),
    }
}

/// What a batch of files did: the matches written, the files that got them, the skips.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub count: usize,
    pub files: usize,
    /// Project-relative path and the reason, in order.
    pub skipped: Vec<(String, Skip)>,
}

/// Folds the outcome of every file (`rel` is its project-relative path) into a [`Summary`].
pub fn summarize(results: &[(String, FileOutcome)]) -> Summary {
    let mut summary = Summary::default();
    for (rel, outcome) in results {
        match outcome {
            FileOutcome::Replaced { count } if *count > 0 => {
                summary.count += count;
                summary.files += 1;
            }
            FileOutcome::Replaced { .. } => {}
            FileOutcome::Skipped(skip) => summary.skipped.push((rel.clone(), skip.clone())),
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn summary_counts_written_matches_and_lists_the_skips() {
        let results = vec![
            ("a.rs".to_owned(), FileOutcome::Replaced { count: 2 }),
            ("b.rs".to_owned(), FileOutcome::Skipped(Skip::Changed)),
            ("c.rs".to_owned(), FileOutcome::Replaced { count: 0 }),
            ("d.bin".to_owned(), FileOutcome::Skipped(Skip::Binary)),
            ("e.rs".to_owned(), FileOutcome::Replaced { count: 1 }),
        ];
        let summary = summarize(&results);
        assert_eq!(summary.count, 3);
        assert_eq!(summary.files, 2);
        assert_eq!(
            summary.skipped,
            vec![
                ("b.rs".to_owned(), Skip::Changed),
                ("d.bin".to_owned(), Skip::Binary)
            ]
        );
    }

    fn options(text: &str, regex: bool) -> SearchOptions {
        SearchOptions {
            text: text.to_owned(),
            regex,
            ..SearchOptions::default()
        }
    }

    /// The expected lines of `text` for the 1-based `lines`, digested the way the search does
    /// (BOM sniffed away on line 1, terminators left out).
    fn expect(text: &str, lines: &[u32]) -> Vec<ExpectedLine> {
        let all: Vec<&str> = text.split_inclusive('\n').collect();
        lines
            .iter()
            .map(|&n| {
                let segment = all[n as usize - 1];
                let raw = if n == 1 {
                    segment.strip_prefix(BOM).unwrap_or(segment)
                } else {
                    segment
                };
                let content = raw.trim_end_matches(['\r', '\n']);
                ExpectedLine {
                    line: n,
                    digest: line_digest(content),
                }
            })
            .collect()
    }

    fn replace(text: &str, opts: &SearchOptions, repl: &str, lines: &[u32]) -> Replaced {
        let pattern = ReplacePattern::new(opts, repl).expect("pattern");
        replace_in_text(&pattern, text, &expect(text, lines)).expect("replace")
    }

    #[test]
    fn capture_groups_expand_in_regex_mode() {
        let text = "key=1\nkey=22\n";
        let r = replace(text, &options(r"(\w+)=(\d+)", true), "$2:$1", &[1, 2]);
        assert_eq!(r.text, "1:key\n22:key\n");
        assert_eq!(r.count, 2);

        let named = "k=1\n";
        let r = replace(named, &options(r"(?P<k>\w+)=\d+", true), "[${k}]", &[1]);
        assert_eq!(r.text, "[k]\n");
    }

    #[test]
    fn literal_mode_inserts_the_replacement_as_typed() {
        let r = replace("cost\n", &options("cost", false), "$1 USD", &[1]);
        assert_eq!(r.text, "$1 USD\n");
    }

    #[test]
    fn crlf_line_endings_are_kept() {
        let text = "a foo\r\nb foo\r\n";
        let r = replace(text, &options("foo", false), "bar", &[1, 2]);
        assert_eq!(r.text, "a bar\r\nb bar\r\n");
    }

    #[test]
    fn bom_is_kept_and_never_matched() {
        let text = "\u{feff}foo\nfoo\n";
        let r = replace(text, &options("foo", false), "bar", &[1, 2]);
        assert_eq!(r.text, "\u{feff}bar\nbar\n");

        // A regex that would match the BOM char must not eat it.
        let r = replace("\u{feff}ab\n", &options(".", true), "x", &[1]);
        assert_eq!(r.text, "\u{feff}xx\n");
    }

    #[test]
    fn a_file_changed_since_the_search_is_refused() {
        let pattern = ReplacePattern::new(&options("foo", false), "bar").expect("pattern");
        let expected = expect("foo\n", &[1]);
        let err = replace_in_text(&pattern, "foo changed\n", &expected).expect_err("changed");
        assert_eq!(err, ReplaceError::Changed { line: 1 });
    }

    #[test]
    fn a_line_removed_since_the_search_is_refused() {
        let pattern = ReplacePattern::new(&options("foo", false), "bar").expect("pattern");
        let expected = expect("foo\nfoo\nfoo\n", &[1, 3]);
        let err = replace_in_text(&pattern, "foo\nfoo\n", &expected).expect_err("short");
        assert_eq!(err, ReplaceError::Changed { line: 3 });
    }

    #[test]
    fn a_line_without_a_match_any_more_is_refused() {
        let pattern = ReplacePattern::new(&options("foo", false), "bar").expect("pattern");
        // Same digest, but the pattern no longer finds anything there.
        let expected = vec![ExpectedLine {
            line: 1,
            digest: line_digest("bar"),
        }];
        let err = replace_in_text(&pattern, "bar\n", &expected).expect_err("no match");
        assert_eq!(err, ReplaceError::Changed { line: 1 });
    }

    #[test]
    fn several_matches_on_one_line_are_all_replaced() {
        let r = replace("foo foo foo\n", &options("foo", false), "x", &[1]);
        assert_eq!(r.text, "x x x\n");
        assert_eq!(r.count, 3);
    }

    #[test]
    fn an_empty_replacement_deletes_the_matches() {
        let r = replace("a foo b\n", &options("foo", false), "", &[1]);
        assert_eq!(r.text, "a  b\n");
        assert_eq!(r.count, 1);

        let r = replace("a foo b\n", &options("fo+", true), "", &[1]);
        assert_eq!(r.text, "a  b\n");
    }

    #[test]
    fn case_follows_the_search_options() {
        let r = replace("FOO foo\n", &options("foo", false), "x", &[1]);
        assert_eq!(r.text, "x x\n", "case-insensitive by default");

        let mut sensitive = options("foo", false);
        sensitive.case_sensitive = true;
        let r = replace("FOO foo\n", &sensitive, "x", &[1]);
        assert_eq!(r.text, "FOO x\n");
    }

    #[test]
    fn whole_word_replaces_only_whole_words() {
        let mut word = options("foo", false);
        word.whole_word = true;
        let r = replace("foo foobar\n", &word, "bar", &[1]);
        assert_eq!(r.text, "bar foobar\n");
    }

    #[test]
    fn lines_not_selected_and_a_missing_final_newline_are_kept() {
        let text = "foo\nkeep foo\nfoo";
        let r = replace(text, &options("foo", false), "bar", &[1, 3]);
        assert_eq!(r.text, "bar\nkeep foo\nbar");
        assert_eq!(r.count, 2);
    }

    #[test]
    fn a_match_the_expansion_cannot_reproduce_is_refused() {
        // Word mode wraps the pattern in `\<(?:a|ab)\>`, so the engine matches `ab`; the plain
        // regex prefers `a` at the same position. Refuse rather than replace the wrong span.
        let mut word = options("a|ab", true);
        word.whole_word = true;
        let pattern = ReplacePattern::new(&word, "[$0]").expect("pattern");
        let err = replace_in_text(&pattern, "ab\n", &expect("ab\n", &[1])).expect_err("expansion");
        assert_eq!(err, ReplaceError::Expansion { line: 1 });
    }

    #[test]
    fn a_binary_file_is_never_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bin.dat");
        let bytes = b"foo\0bar\n".to_vec();
        fs::write(&path, &bytes).expect("write");
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let pattern = ReplacePattern::new(&options("foo", false), "x").expect("pattern");
        let outcome = replace_in_file(&path, &pattern, &expect(&text, &[1]));
        assert_eq!(outcome, FileOutcome::Skipped(Skip::Binary));
        assert_eq!(fs::read(&path).expect("read"), bytes);
    }

    #[test]
    fn a_non_utf8_file_is_never_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("latin1.txt");
        let bytes = b"foo \xff\n".to_vec();
        fs::write(&path, &bytes).expect("write");
        let pattern = ReplacePattern::new(&options("foo", false), "x").expect("pattern");
        let expected = vec![ExpectedLine { line: 1, digest: 0 }];
        let outcome = replace_in_file(&path, &pattern, &expected);
        assert_eq!(outcome, FileOutcome::Skipped(Skip::NotUtf8));
        assert_eq!(fs::read(&path).expect("read"), bytes);
    }

    #[test]
    fn a_changed_file_is_skipped_and_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.txt");
        fs::write(&path, "bar changed\n").expect("write");
        let pattern = ReplacePattern::new(&options("foo", false), "x").expect("pattern");
        let expected = expect("foo\n", &[1]);
        let outcome = replace_in_file(&path, &pattern, &expected);
        assert_eq!(outcome, FileOutcome::Skipped(Skip::Changed));
        assert_eq!(fs::read_to_string(&path).expect("read"), "bar changed\n");
    }

    #[test]
    fn replace_in_file_keeps_the_bom_and_the_crlf_endings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("win.txt");
        fs::write(&path, "\u{feff}foo\r\nbaz\r\n").expect("write");
        let pattern = ReplacePattern::new(&options("foo", false), "bar").expect("pattern");
        let expected = expect("\u{feff}foo\r\nbaz\r\n", &[1]);
        let outcome = replace_in_file(&path, &pattern, &expected);
        assert_eq!(outcome, FileOutcome::Replaced { count: 1 });
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "\u{feff}bar\r\nbaz\r\n"
        );
    }

    #[test]
    fn the_digest_the_search_records_is_the_one_replace_checks() {
        use crate::engine::collect;
        use std::sync::atomic::AtomicBool;

        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("win.txt"), "\u{feff}foo\r\nbar\r\n").expect("write");
        let cancel = AtomicBool::new(false);
        let (files, _) = collect(dir.path(), &options("foo", false), &cancel).expect("search");
        let hit = &files[0].hits[0];
        let expected = vec![ExpectedLine {
            line: hit.line,
            digest: hit.digest,
        }];
        let pattern = ReplacePattern::new(&options("foo", false), "x").expect("pattern");
        let outcome = replace_in_file(&files[0].path, &pattern, &expected);
        assert_eq!(outcome, FileOutcome::Replaced { count: 1 });
        assert_eq!(
            fs::read_to_string(&files[0].path).expect("read"),
            "\u{feff}x\r\nbar\r\n"
        );
    }

    #[test]
    fn an_invalid_pattern_is_reported_before_any_file_is_read() {
        let mut bad = options("(", true);
        bad.regex = true;
        let err = ReplacePattern::new(&bad, "x").err().expect("invalid");
        assert!(matches!(
            err,
            ReplaceError::Pattern(SearchError::InvalidRegex(_))
        ));
    }
}
