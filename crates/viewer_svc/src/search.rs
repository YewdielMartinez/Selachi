//! Project-wide text search: the engine behind the «Buscar» panel.
//!
//! One walk of the project with the `ignore` crate (so `.gitignore`, `.git/info/exclude` and the
//! global ignore file are honoured), a [`regex::Regex`] built from the query, and a callback per
//! file with matches so the caller can stream results. The walk is cancellable and bounded
//! ([`SearchOptions`]): binaries, empty files and files over the size cap are skipped.
//!
//! The UI never calls this on its frame: the panel runs [`search_project`] on the background
//! executor and sends the [`FileHits`] through a channel.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use regex::{Regex, RegexBuilder};

use crate::error::{Error, Result};

/// Matches kept by one search before it stops (the rest is reported as truncated).
pub const MAX_MATCHES: usize = 5_000;
/// Files with matches kept by one search.
pub const MAX_FILES: usize = 2_000;
/// Files larger than this are skipped (searching a 200 MB log is not a use case).
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Bytes read to decide whether a file is binary (a NUL byte in here means binary).
const BINARY_PROBE: usize = 8_000;
/// Longest line stored in a [`SearchHit`] (a minified bundle is one huge line).
const HIT_LINE_BYTES: usize = 400;
/// Context kept before the first match when a line is clipped.
const HIT_LEAD_BYTES: usize = 120;
/// Matches highlighted on one line at most (the count still reflects every match).
const HIT_RANGES_PER_LINE: usize = 64;

/// What to search and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    /// The text (or the regex when [`regex`](Self::regex) is on).
    pub text: String,
    /// `Aa`: match case.
    pub case_sensitive: bool,
    /// `ab`: the match must be a whole word (`\b` around the pattern).
    pub whole_word: bool,
    /// `.*`: `text` is a regular expression.
    pub regex: bool,
    /// Glob patterns; when non-empty, only matching files are searched.
    pub include: Vec<String>,
    /// Glob patterns of files and folders to skip (`target`, `*.log`, `dist/**`...).
    pub exclude: Vec<String>,
    /// Matches kept before reporting truncation.
    pub max_matches: usize,
    /// Files with matches kept before reporting truncation.
    pub max_files: usize,
    /// Files larger than this are skipped.
    pub max_file_bytes: u64,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            text: String::new(),
            case_sensitive: false,
            whole_word: false,
            regex: false,
            include: Vec::new(),
            exclude: Vec::new(),
            max_matches: MAX_MATCHES,
            max_files: MAX_FILES,
            max_file_bytes: MAX_FILE_BYTES,
        }
    }
}

/// One match inside a line. Offsets are byte ranges into [`SearchHit::text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    /// 1-based line number.
    pub line: u32,
    /// 1-based column (chars) of the first match.
    pub col: u32,
    /// The line, clipped to [`HIT_LINE_BYTES`] around the first match when it is very long.
    pub text: String,
    /// Byte ranges of every highlighted match inside `text`, sorted.
    pub ranges: Vec<Range<usize>>,
}

/// The matches of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHits {
    /// Absolute path.
    pub path: PathBuf,
    /// Project-relative path with `/` separators (what the panel shows and mentions).
    pub rel: String,
    /// One entry per line with matches (a line with several matches is one hit, several ranges).
    pub hits: Vec<SearchHit>,
}

/// How a search ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOutcome {
    /// Matches found (may be capped by [`SearchOptions::max_matches`]).
    pub matches: usize,
    /// Files with matches.
    pub files: usize,
    /// A cap was reached and the walk stopped early.
    pub truncated: bool,
    /// The caller's cancel flag was set.
    pub cancelled: bool,
}

impl SearchOptions {
    /// Compiles the query into the regex the walk runs.
    pub fn compile(&self) -> Result<Regex> {
        if self.text.is_empty() {
            return Err(Error::InvalidInput("la búsqueda está vacía".into()));
        }
        let source = if self.regex {
            self.text.clone()
        } else {
            regex::escape(&self.text)
        };
        let source = if self.whole_word {
            format!(r"\b(?:{source})\b")
        } else {
            source
        };
        RegexBuilder::new(&source)
            .case_insensitive(!self.case_sensitive)
            .multi_line(false)
            .build()
            .map_err(|e| Error::InvalidInput(format!("expresión no válida: {e}")))
    }

    /// Builds the include glob set, `None` when the list is empty.
    fn include_set(&self) -> Result<Option<GlobSet>> {
        build_globset(&self.include)
    }

    /// Builds the exclude glob set, `None` when the list is empty.
    fn exclude_set(&self) -> Result<Option<GlobSet>> {
        build_globset(&self.exclude)
    }
}

fn build_globset(patterns: &[String]) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        let glob = Glob::new(pattern)
            .map_err(|e| Error::InvalidInput(format!("patrón «{pattern}» no válido: {e}")))?;
        builder.add(glob);
    }
    let set = builder
        .build()
        .map_err(|e| Error::InvalidInput(format!("patrones no válidos: {e}")))?;
    Ok(Some(set))
}

/// Relative path with `/` separators.
fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Glob test for a file or a folder. Folders also test `dir/` and `dir/<probe>` so `target/**`
/// prunes the `target` folder itself instead of walking it.
fn glob_matches(set: &GlobSet, rel: &str, is_dir: bool) -> bool {
    if set.is_match(rel) {
        return true;
    }
    if is_dir {
        if set.is_match(format!("{rel}/")) {
            return true;
        }
        if set.is_match(format!("{rel}/__selachi_search_probe__")) {
            return true;
        }
    }
    false
}

/// Searches `root` for [`SearchOptions::text`]. `on_file` is called once per file with matches, as
/// they are found (the walk is single-threaded and sorted by path, so results are deterministic).
/// `cancel` is checked between files and every 128 lines: setting it stops the walk early.
pub fn search_project(
    root: &Path,
    options: &SearchOptions,
    cancel: &AtomicBool,
    mut on_file: impl FnMut(FileHits),
) -> Result<SearchOutcome> {
    let regex = options.compile()?;
    let include = options.include_set()?;
    let exclude = options.exclude_set()?;
    if !root.is_dir() {
        return Err(Error::InvalidInput(format!(
            "la carpeta {} no existe",
            root.display()
        )));
    }

    let mut outcome = SearchOutcome::default();
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(false)
        .parents(true)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_path(|a, b| a.cmp(b));
    // Folder pruning: `.git` is never walked, and an excluded folder (and its subtree) is skipped
    // before its entries are even read. Files are filtered in the loop below.
    let filter_root = root.to_path_buf();
    let filter_exclude = exclude.clone();
    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_name() == ".git" {
            return false;
        }
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            if let Some(set) = &filter_exclude {
                return !glob_matches(set, &rel_path(&filter_root, entry.path()), true);
            }
        }
        true
    });
    let walker = builder.build();

    for entry in walker.filter_map(std::result::Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
            return Ok(outcome);
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let rel = rel_path(root, path);
        if let Some(set) = &exclude {
            if glob_matches(set, &rel, false) {
                continue;
            }
        }
        if let Some(set) = &include {
            if !set.is_match(&rel) {
                continue;
            }
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() == 0 || meta.len() > options.max_file_bytes {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let probe = &bytes[..bytes.len().min(BINARY_PROBE)];
        if probe.contains(&0) {
            continue;
        }
        let Ok(content) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let hits = search_text(content, &regex, options, cancel, &mut outcome);
        if hits.is_empty() {
            continue;
        }
        // The cap is reported only when a file *past* it would have matched.
        if outcome.files >= options.max_files {
            outcome.truncated = true;
            break;
        }
        outcome.files += 1;
        on_file(FileHits {
            path: path.to_path_buf(),
            rel,
            hits,
        });
        if outcome.cancelled {
            return Ok(outcome);
        }
        if outcome.truncated {
            break;
        }
    }
    Ok(outcome)
}

/// Searches a text (no file system), for tests and for single-file use.
fn search_text(
    content: &str,
    regex: &Regex,
    options: &SearchOptions,
    cancel: &AtomicBool,
    outcome: &mut SearchOutcome,
) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    for (index, line) in content.lines().enumerate() {
        if index % 128 == 0 && cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
            return hits;
        }
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for m in regex.find_iter(line) {
            if outcome.matches + ranges.len() >= options.max_matches {
                outcome.truncated = true;
                break;
            }
            ranges.push(m.start()..m.end());
            if ranges.len() >= HIT_RANGES_PER_LINE {
                break;
            }
        }
        if ranges.is_empty() {
            continue;
        }
        let first = ranges[0].start;
        let (text, ranges) = clip_line(line, &ranges);
        outcome.matches += ranges.len();
        hits.push(SearchHit {
            line: index as u32 + 1,
            col: char_column(line, first),
            text,
            ranges,
        });
        if outcome.truncated {
            break;
        }
    }
    hits
}

/// 1-based char column of byte `at` in `line`.
fn char_column(line: &str, at: usize) -> u32 {
    let at = at.min(line.len());
    let at = if line.is_char_boundary(at) {
        at
    } else {
        let mut i = at;
        while i > 0 && !line.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    line[..at].chars().count() as u32 + 1
}

/// Keeps at most [`HIT_LINE_BYTES`] of a very long line around its first match and remaps the
/// ranges to the clipped text.
fn clip_line(line: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    if line.len() <= HIT_LINE_BYTES {
        return (line.to_owned(), ranges.to_vec());
    }
    let first = ranges.first().map_or(0, |r| r.start);
    let mut start = first.saturating_sub(HIT_LEAD_BYTES);
    while start > 0 && !line.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + HIT_LINE_BYTES).min(line.len());
    while end < line.len() && !line.is_char_boundary(end) {
        end += 1;
    }
    let text = line[start..end].to_owned();
    let clipped = ranges
        .iter()
        .filter_map(|r| {
            let s = r.start.max(start);
            let e = r.end.min(end);
            (s < e).then_some((s - start)..(e - start))
        })
        .collect();
    (text, clipped)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::fs;

    /// Base directory of the temporary trees of this agent (`C:/tmp/ex-data-Q` on Windows).
    fn temp_root() -> PathBuf {
        let base = if cfg!(windows) {
            PathBuf::from("C:/tmp/ex-data-Q")
        } else {
            std::env::temp_dir().join("ex-data-Q")
        };
        fs::create_dir_all(&base).unwrap();
        base
    }

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::Builder::new()
            .prefix("search-")
            .tempdir_in(temp_root())
            .unwrap();
        for (path, body) in files {
            let path = dir.path().join(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, body).unwrap();
        }
        dir
    }

    fn run(root: &Path, options: &SearchOptions) -> (Vec<FileHits>, SearchOutcome) {
        let cancel = AtomicBool::new(false);
        let mut files = Vec::new();
        let outcome = search_project(root, options, &cancel, |f| files.push(f)).unwrap();
        (files, outcome)
    }

    fn opts(text: &str) -> SearchOptions {
        SearchOptions {
            text: text.to_owned(),
            ..SearchOptions::default()
        }
    }

    #[test]
    fn finds_lines_and_columns_with_every_range() {
        let dir = tree(&[
            ("a.rs", "fn main() {\n    let total = 0;\n}\n"),
            ("b.txt", "nothing here\n"),
        ]);
        let (files, outcome) = run(dir.path(), &opts("total"));
        assert_eq!(outcome.matches, 1);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].rel, "a.rs");
        let hit = &files[0].hits[0];
        assert_eq!(hit.line, 2);
        assert_eq!(hit.col, 9);
        assert_eq!(hit.text, "    let total = 0;");
        let range = &hit.ranges[0];
        assert_eq!(&hit.text[range.clone()], "total");
    }

    #[test]
    fn several_matches_on_one_line_are_one_hit() {
        let dir = tree(&[("a.txt", "cat cat\ncat\n")]);
        let (files, outcome) = run(dir.path(), &opts("cat"));
        assert_eq!(outcome.matches, 3);
        assert_eq!(files[0].hits.len(), 2);
        assert_eq!(files[0].hits[0].ranges.len(), 2);
        assert_eq!(files[0].hits[1].line, 2);
    }

    #[test]
    fn honours_gitignore_and_skips_git() {
        let dir = tree(&[
            (".gitignore", "target/\n*.log\n"),
            ("src/main.rs", "needle\n"),
            ("target/debug/out.rs", "needle\n"),
            ("debug.log", "needle\n"),
            (".git/HEAD", "needle\n"),
        ]);
        let (files, outcome) = run(dir.path(), &opts("needle"));
        assert_eq!(outcome.matches, 1);
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["src/main.rs"]);
    }

    #[test]
    fn include_and_exclude_globs_filter_files_and_folders() {
        let dir = tree(&[
            ("src/a.rs", "needle\n"),
            ("src/a.txt", "needle\n"),
            ("vendor/b.rs", "needle\n"),
            ("notes/deep/c.rs", "needle\n"),
        ]);
        let mut options = opts("needle");
        options.include = vec!["*.rs".into()];
        options.exclude = vec!["vendor/**".into(), "notes".into()];
        let (files, _) = run(dir.path(), &options);
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["src/a.rs"]);
    }

    #[test]
    fn case_is_insensitive_by_default_and_exact_when_asked() {
        let dir = tree(&[("a.txt", "Needle\nneedle\n")]);
        let (files, outcome) = run(dir.path(), &opts("needle"));
        assert_eq!(outcome.matches, 2);
        assert_eq!(files[0].hits.len(), 2);

        let mut options = opts("needle");
        options.case_sensitive = true;
        let (files, outcome) = run(dir.path(), &options);
        assert_eq!(outcome.matches, 1);
        assert_eq!(files[0].hits[0].line, 2);
    }

    #[test]
    fn whole_word_does_not_match_inside_other_words() {
        let dir = tree(&[("a.txt", "cat\nconcatenate\ncat.\n")]);
        let mut options = opts("cat");
        options.whole_word = true;
        let (files, outcome) = run(dir.path(), &options);
        assert_eq!(outcome.matches, 2);
        let lines: Vec<u32> = files[0].hits.iter().map(|h| h.line).collect();
        assert_eq!(lines, [1, 3]);
    }

    #[test]
    fn regex_mode_matches_patterns_and_reports_bad_ones() {
        let dir = tree(&[("a.rs", "fn main() {}\nfn other() {}\n")]);
        let mut options = opts(r"fn\s+\w+");
        options.regex = true;
        let (files, outcome) = run(dir.path(), &options);
        assert_eq!(outcome.matches, 2);
        assert_eq!(files[0].hits[0].line, 1);

        let mut bad = opts("fn (");
        bad.regex = true;
        let cancel = AtomicBool::new(false);
        let err = search_project(dir.path(), &bad, &cancel, |_| {}).unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)));
    }

    #[test]
    fn skips_binary_and_large_files() {
        let dir = tree(&[("binary.bin", "text\0needle\n"), ("huge.txt", "")]);
        fs::write(dir.path().join("huge.txt"), "needle\n".repeat(64)).unwrap();
        let mut options = opts("needle");
        options.max_file_bytes = 32;
        let (files, outcome) = run(dir.path(), &options);
        assert_eq!(outcome.matches, 0);
        assert!(files.is_empty());
    }

    #[test]
    fn stops_at_the_match_cap_and_says_so() {
        let dir = tree(&[("a.txt", "x x x x x\n"), ("b.txt", "x x\n")]);
        let mut options = opts("x");
        options.max_matches = 3;
        let (_, outcome) = run(dir.path(), &options);
        assert!(outcome.truncated);
        assert_eq!(outcome.matches, 3);
    }

    #[test]
    fn stops_at_the_file_cap_and_says_so() {
        let dir = tree(&[("a.txt", "x\n"), ("b.txt", "x\n"), ("c.txt", "x\n")]);
        let mut options = opts("x");
        options.max_files = 2;
        let (files, outcome) = run(dir.path(), &options);
        assert!(outcome.truncated);
        assert_eq!(files.len(), 2);
        assert_eq!(outcome.files, 2);
    }

    #[test]
    fn cancellation_stops_the_walk() {
        let dir = tree(&[("a.txt", "x\n"), ("b.txt", "x\n"), ("c.txt", "x\n")]);
        let cancel = AtomicBool::new(true);
        let mut seen = 0usize;
        let outcome = search_project(dir.path(), &opts("x"), &cancel, |_| seen += 1).unwrap();
        assert!(outcome.cancelled);
        assert_eq!(seen, 0);
    }

    #[test]
    fn a_long_line_is_clipped_around_the_first_match() {
        let mut line = String::new();
        line.push_str(&"a".repeat(2_000));
        line.push_str("needle");
        line.push_str(&"b".repeat(2_000));
        let dir = tree(&[("long.txt", &format!("{line}\n"))]);
        let (files, outcome) = run(dir.path(), &opts("needle"));
        assert_eq!(outcome.matches, 1);
        let hit = &files[0].hits[0];
        assert!(hit.text.len() <= HIT_LINE_BYTES);
        assert!(hit.text.contains("needle"));
        let range = &hit.ranges[0];
        assert_eq!(&hit.text[range.clone()], "needle");
    }

    #[test]
    fn empty_query_is_an_error() {
        let dir = tree(&[]);
        let cancel = AtomicBool::new(false);
        assert!(search_project(dir.path(), &opts(""), &cancel, |_| {}).is_err());
    }

    #[test]
    fn missing_root_is_an_error() {
        let cancel = AtomicBool::new(false);
        assert!(
            search_project(
                &temp_root().join("does-not-exist-xyz"),
                &opts("x"),
                &cancel,
                |_| {}
            )
            .is_err()
        );
    }
}
