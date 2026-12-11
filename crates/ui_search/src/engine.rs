//! Project-wide text search: the engine behind the «Buscar» panel.
//!
//! One parallel walk of the project with the `ignore` crate (so `.gitignore` / `.git/info/exclude`
//! are honoured, unless the caller asks for ignored files too), a `grep-searcher` pass per file
//! with a `grep-regex` matcher, and a callback with the hits of every file. The walk is
//! cancellable, skips binary files and files over [`MAX_FILE_BYTES`], and stops after
//! [`MAX_MATCHES`] matches.
//!
//! Two entry points:
//! * [`collect`]: runs the walk on the calling thread and returns every hit (tests, benchmarks).
//! * [`spawn`]: runs the walk on a background thread and streams [`Batch`]es (every ~50 ms or
//!   200 matches) through a channel the UI can await without blocking the frame.
//!
//! No GPUI here: this module is pure so it can be unit-tested without a window.

use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

/// Matches kept by one search before it stops (the rest is reported as truncated).
pub const MAX_MATCHES: usize = 10_000;
/// Files larger than this are skipped (searching a 200 MB log is not a use case).
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Longest line stored in a [`SearchHit`] (a minified bundle is one huge line).
const HIT_LINE_BYTES: usize = 300;
/// Bytes kept before the first match when a line is clipped.
const HIT_LEAD_BYTES: usize = 80;
/// Matches searched on one line at most (a pathological regex on one line).
const HIT_RANGES_PER_LINE: usize = 64;
/// How often a streaming search flushes its accumulated hits.
pub const FLUSH_EVERY: Duration = Duration::from_millis(50);
/// Hits accumulated before a streaming search flushes, even before [`FLUSH_EVERY`].
pub const FLUSH_HITS: usize = 200;

/// What went wrong before the walk could start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// The query is empty.
    Empty,
    /// The query is not a valid regular expression (`regex` on).
    InvalidRegex(String),
    /// The include / exclude glob list is invalid.
    InvalidGlob(String),
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SearchError::Empty => f.write_str("La búsqueda está vacía"),
            SearchError::InvalidRegex(e) => write!(f, "Expresión regular inválida: {e}"),
            SearchError::InvalidGlob(e) => write!(f, "Glob inválido: {e}"),
        }
    }
}

impl std::error::Error for SearchError {}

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
    /// Search files git ignores (the `.gitignore` is not consulted).
    pub include_ignored: bool,
    /// Matches kept before reporting truncation.
    pub max_matches: usize,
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
            include_ignored: false,
            max_matches: MAX_MATCHES,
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
    /// [`crate::replace::line_digest`] of the whole line (not the clipped `text`). The replace
    /// compares it with the line on disk before writing.
    pub digest: u64,
}

/// The matches of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHits {
    /// Absolute path.
    pub path: PathBuf,
    /// Project-relative path with `/` separators (what the panel shows).
    pub rel: String,
    /// One entry per line with matches (a line with several matches is one hit).
    pub hits: Vec<SearchHit>,
}

impl FileHits {
    /// Number of matches of the file (a line with several matches counts several).
    pub fn matches(&self) -> usize {
        self.hits.iter().map(|h| h.ranges.len()).sum()
    }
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

/// One streamed chunk: some files and, at the end, how the walk ended.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    /// Files found since the previous batch, sorted by relative path.
    pub files: Vec<FileHits>,
    /// The final outcome, only on the last batch.
    pub outcome: Option<SearchOutcome>,
    /// A fatal error (the query did not compile); only on the last batch.
    pub error: Option<String>,
}

impl SearchOptions {
    /// Compiles the matcher the walk runs, or the inline error the panel shows.
    pub fn matcher(&self) -> Result<RegexMatcher, SearchError> {
        let text = self.text.trim();
        if text.is_empty() {
            return Err(SearchError::Empty);
        }
        RegexMatcherBuilder::new()
            .case_insensitive(!self.case_sensitive)
            .fixed_strings(!self.regex)
            .word(self.whole_word)
            .build(text)
            .map_err(|e| SearchError::InvalidRegex(e.to_string()))
    }

    /// The include / exclude globs as the walk's override set. Bare patterns (`*.rs`, `target`)
    /// match at any depth, like ripgrep's `-g`.
    fn overrides(&self, root: &Path) -> Result<ignore::overrides::Override, SearchError> {
        let mut builder = OverrideBuilder::new(root);
        for pattern in &self.include {
            for glob in normalize_glob(pattern) {
                builder
                    .add(&glob)
                    .map_err(|e| SearchError::InvalidGlob(e.to_string()))?;
            }
        }
        // Excludes go last: the last matching glob wins, so an exclude beats an include.
        for pattern in &self.exclude {
            for glob in normalize_glob(pattern) {
                let negated = format!("!{glob}");
                builder
                    .add(&negated)
                    .map_err(|e| SearchError::InvalidGlob(e.to_string()))?;
            }
        }
        builder
            .build()
            .map_err(|e| SearchError::InvalidGlob(e.to_string()))
    }
}

/// A bare pattern (`*.rs`) matches at any depth, like ripgrep (`**/*.rs`). Patterns with a `/`
/// are anchored; the bare form may also be listed to cover the root.
fn normalize_glob(pattern: &str) -> Vec<String> {
    let pattern = pattern.trim().replace('\\', "/");
    if pattern.is_empty() {
        return Vec::new();
    }
    if pattern.contains('/') || pattern.starts_with("**") {
        return vec![pattern];
    }
    vec![format!("**/{pattern}"), pattern]
}

/// Runs the search on the calling thread and returns every hit, sorted by relative path and line.
/// Cancelling before the call returns an empty, cancelled outcome.
pub fn collect(
    root: &Path,
    options: &SearchOptions,
    cancel: &AtomicBool,
) -> Result<(Vec<FileHits>, SearchOutcome), SearchError> {
    let matcher = options.matcher()?;
    let overrides = options.overrides(root)?;
    let files = Mutex::new(Vec::new());
    let outcome = walk_into(root, options, matcher, overrides, cancel, &|file| {
        if let Ok(mut files) = files.lock() {
            files.push(file);
        }
    });
    let mut files = files.into_inner().unwrap_or_default();
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok((files, outcome))
}

/// Starts the search on a background thread and streams [`Batch`]es until the walk ends.
/// The returned receiver is closed after the final batch (which carries the outcome).
pub fn spawn(
    root: PathBuf,
    options: SearchOptions,
    cancel: Arc<AtomicBool>,
) -> UnboundedReceiver<Batch> {
    let (tx, rx) = unbounded();
    let matcher = match options.matcher() {
        Ok(m) => m,
        Err(e) => {
            let _ = tx.unbounded_send(Batch {
                error: Some(e.to_string()),
                ..Batch::default()
            });
            return rx;
        }
    };
    let overrides = match options.overrides(&root) {
        Ok(o) => o,
        Err(e) => {
            let _ = tx.unbounded_send(Batch {
                error: Some(e.to_string()),
                ..Batch::default()
            });
            return rx;
        }
    };
    std::thread::spawn(move || {
        let (raw_tx, raw_rx) = std::sync::mpsc::channel::<FileHits>();
        let walker = {
            let options = options.clone();
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                walk_into(&root, &options, matcher, overrides, &cancel, &|file| {
                    let _ = raw_tx.send(file);
                })
            })
        };
        forward(raw_rx, &tx);
        let outcome = walker.join().unwrap_or_default();
        let _ = tx.unbounded_send(Batch {
            outcome: Some(outcome),
            ..Batch::default()
        });
    });
    rx
}

/// Accumulates the hits the walkers send and flushes a [`Batch`] every [`FLUSH_EVERY`] or
/// [`FLUSH_HITS`]. It runs until the walk thread closes its sender.
fn forward(raw: std::sync::mpsc::Receiver<FileHits>, tx: &UnboundedSender<Batch>) {
    let mut files: Vec<FileHits> = Vec::new();
    let mut hits = 0usize;
    let mut deadline = Instant::now() + FLUSH_EVERY;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match raw.recv_timeout(remaining) {
            Ok(file) => {
                hits += file.matches();
                files.push(file);
                if hits >= FLUSH_HITS {
                    flush(&mut files, tx);
                    hits = 0;
                    deadline = Instant::now() + FLUSH_EVERY;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if !files.is_empty() {
                    flush(&mut files, tx);
                    hits = 0;
                }
                deadline = Instant::now() + FLUSH_EVERY;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    flush(&mut files, tx);
}

fn flush(files: &mut Vec<FileHits>, tx: &UnboundedSender<Batch>) {
    if files.is_empty() {
        return;
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    let _ = tx.unbounded_send(Batch {
        files: std::mem::take(files),
        ..Batch::default()
    });
}

/// The parallel walk. Returns the outcome once every worker is done.
fn walk_into(
    root: &Path,
    options: &SearchOptions,
    matcher: RegexMatcher,
    overrides: ignore::overrides::Override,
    cancel: &AtomicBool,
    emit: &(dyn Fn(FileHits) + Sync),
) -> SearchOutcome {
    let found = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let files = AtomicUsize::new(0);
    let max = if options.max_matches == 0 {
        MAX_MATCHES
    } else {
        options.max_matches
    };

    let mut builder = WalkBuilder::new(root);
    builder
        .require_git(false)
        .git_ignore(!options.include_ignored)
        .git_global(!options.include_ignored)
        .git_exclude(!options.include_ignored)
        .ignore(!options.include_ignored)
        .parents(!options.include_ignored)
        .overrides(overrides)
        .threads(threads());

    builder.build_parallel().run(|| {
        let matcher = matcher.clone();
        let found = &found;
        let stop = &stop;
        let files = &files;
        Box::new(move |result| {
            if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = result else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return ignore::WalkState::Continue;
            }
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                return ignore::WalkState::Continue;
            };
            if meta.len() > options.max_file_bytes {
                return ignore::WalkState::Continue;
            }
            let mut sink = FileSink::new(&matcher, found, stop, max);
            let mut searcher = searcher();
            if searcher.search_path(&matcher, path, &mut sink).is_err() {
                return ignore::WalkState::Continue;
            }
            if sink.hits.is_empty() {
                return ignore::WalkState::Continue;
            }
            let rel = match path.strip_prefix(root) {
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => path.to_string_lossy().replace('\\', "/"),
            };
            files.fetch_add(1, Ordering::Relaxed);
            emit(FileHits {
                path: path.to_path_buf(),
                rel,
                hits: sink.hits,
            });
            ignore::WalkState::Continue
        })
    });

    let matches = found.load(Ordering::Relaxed).min(max);
    SearchOutcome {
        matches,
        files: files.load(Ordering::Relaxed),
        truncated: stop.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed),
        cancelled: cancel.load(Ordering::Relaxed),
    }
}

fn threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(2)
}

fn searcher() -> Searcher {
    SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\0'))
        .build()
}

/// The sink of one file: collects its matching lines and stops at the global cap.
struct FileSink<'a> {
    matcher: &'a RegexMatcher,
    found: &'a AtomicUsize,
    stop: &'a AtomicBool,
    max: usize,
    hits: Vec<SearchHit>,
}

impl<'a> FileSink<'a> {
    fn new(
        matcher: &'a RegexMatcher,
        found: &'a AtomicUsize,
        stop: &'a AtomicBool,
        max: usize,
    ) -> Self {
        Self {
            matcher,
            found,
            stop,
            max,
            hits: Vec::new(),
        }
    }
}

impl Sink for FileSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        let mut text = String::from_utf8_lossy(mat.bytes()).into_owned();
        while text.ends_with('\n') || text.ends_with('\r') {
            text.pop();
        }
        let digest = crate::replace::line_digest(&text);
        let mut ranges = Vec::new();
        let _ = Matcher::find_iter(self.matcher, text.as_bytes(), |m| {
            ranges.push(m.start()..m.end());
            ranges.len() < HIT_RANGES_PER_LINE
        });
        if ranges.is_empty() {
            return Ok(true);
        }
        let mut kept = Vec::with_capacity(ranges.len());
        for range in ranges {
            if self.found.fetch_add(1, Ordering::Relaxed) >= self.max {
                self.stop.store(true, Ordering::Relaxed);
                break;
            }
            kept.push(range);
        }
        if kept.is_empty() {
            return Ok(false);
        }
        let line = mat.line_number().unwrap_or(0) as u32;
        let (text, ranges) = clip_line(text, kept);
        let col = text
            .get(..ranges.first().map_or(0, |r| r.start))
            .map(|s| s.chars().count() as u32 + 1)
            .unwrap_or(1);
        self.hits.push(SearchHit {
            line,
            col,
            text,
            ranges,
            digest,
        });
        Ok(!self.stop.load(Ordering::Relaxed))
    }

    fn binary_data(
        &mut self,
        _searcher: &Searcher,
        _binary_byte_offset: u64,
    ) -> Result<bool, io::Error> {
        // A binary file: drop whatever was matched before the NUL and stop it.
        self.hits.clear();
        Ok(false)
    }
}

fn clip_line(text: String, mut ranges: Vec<Range<usize>>) -> (String, Vec<Range<usize>>) {
    if text.len() <= HIT_LINE_BYTES || ranges.is_empty() {
        return (text, ranges);
    }
    let first = ranges[0].start;
    let mut start = first.saturating_sub(HIT_LEAD_BYTES);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + HIT_LINE_BYTES).min(text.len());
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if end < text.len() { "…" } else { "" };
    let body = &text[start..end];
    let shift = prefix.len().saturating_sub(start);
    let mut out = String::with_capacity(prefix.len() + body.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(body);
    out.push_str(suffix);
    ranges.retain_mut(|r| {
        let from = r.start.max(start);
        let to = r.end.min(end);
        if from >= to {
            return false;
        }
        *r = (from + shift)..(to + shift);
        true
    });
    (out, ranges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicBool;

    fn options(text: &str) -> SearchOptions {
        SearchOptions {
            text: text.to_owned(),
            ..SearchOptions::default()
        }
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("src");
        fs::write(
            dir.path().join("src/main.rs"),
            "fn main() {\n    // needle here\n}\n",
        )
        .expect("main");
        fs::write(dir.path().join("src/lib.rs"), "pub fn needle() {}\n").expect("lib");
        fs::write(dir.path().join("README.md"), "needle in docs\n").expect("readme");
        dir
    }

    #[test]
    fn finds_text_case_insensitively_by_default() {
        let dir = project();
        let cancel = AtomicBool::new(false);
        let (_files, outcome) = collect(dir.path(), &options("NEEDLE"), &cancel).expect("search");
        assert_eq!(outcome.matches, 3);
        assert_eq!(outcome.files, 3);
        assert!(!outcome.truncated);
        assert!(!outcome.cancelled);
    }

    #[test]
    fn case_sensitive_only_matches_the_exact_case() {
        let dir = project();
        let cancel = AtomicBool::new(false);
        let mut q = options("NEEDLE");
        q.case_sensitive = true;
        let (files, outcome) = collect(dir.path(), &q, &cancel).expect("search");
        assert!(files.is_empty(), "nothing spells NEEDLE");
        assert_eq!(outcome.matches, 0);
    }

    #[test]
    fn whole_word_skips_substring_matches() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a.txt"), "needles\nneedle\n").expect("a");
        let cancel = AtomicBool::new(false);
        let mut q = options("needle");
        q.whole_word = true;
        let (files, outcome) = collect(dir.path(), &q, &cancel).expect("search");
        assert_eq!(outcome.matches, 1);
        assert_eq!(files[0].hits[0].line, 2);
    }

    #[test]
    fn invalid_regex_is_an_inline_error() {
        let cancel = AtomicBool::new(false);
        let mut q = options("(");
        q.regex = true;
        let err = collect(Path::new("."), &q, &cancel).expect_err("must fail");
        assert!(matches!(err, SearchError::InvalidRegex(_)));
        assert!(err.to_string().contains("regular"));
    }

    #[test]
    fn includes_and_excludes_filter_the_walk() {
        let dir = project();
        fs::create_dir_all(dir.path().join("target")).expect("target");
        fs::write(dir.path().join("target/gen.rs"), "needle\n").expect("gen");
        let cancel = AtomicBool::new(false);
        let mut q = options("needle");
        q.include = vec!["*.rs".into()];
        q.exclude = vec!["target".into()];
        let (files, _) = collect(dir.path(), &q, &cancel).expect("search");
        let rels: Vec<_> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(
            rels,
            vec!["src/lib.rs", "src/main.rs"],
            "only .rs, no target"
        );
    }

    #[test]
    fn gitignore_is_respected_unless_ignored_files_are_included() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join(".gitignore"), "ignored.txt\n").expect("gitignore");
        fs::write(dir.path().join("ignored.txt"), "needle\n").expect("ignored");
        fs::write(dir.path().join("kept.txt"), "needle\n").expect("kept");
        let cancel = AtomicBool::new(false);

        let (files, _) = collect(dir.path(), &options("needle"), &cancel).expect("search");
        let rels: Vec<_> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, vec!["kept.txt"], "gitignore hides ignored.txt");

        let mut q = options("needle");
        q.include_ignored = true;
        let (files, _) = collect(dir.path(), &q, &cancel).expect("search");
        let rels: Vec<_> = files.iter().map(|f| f.rel.as_str()).collect();
        assert!(
            rels.contains(&"ignored.txt"),
            "the toggle includes it: {rels:?}"
        );
    }

    #[test]
    fn results_are_grouped_by_file_and_ordered() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("b.txt"), "x needle\nneedle\n").expect("b");
        fs::write(dir.path().join("a.txt"), "needle\n").expect("a");
        let cancel = AtomicBool::new(false);
        let (files, _) = collect(dir.path(), &options("needle"), &cancel).expect("search");
        assert_eq!(
            files.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(),
            vec!["a.txt", "b.txt"],
            "files sorted by relative path"
        );
        assert_eq!(
            files[1].hits.iter().map(|h| h.line).collect::<Vec<_>>(),
            vec![1, 2],
            "hits sorted by line"
        );
        let first = &files[1].hits[0];
        assert_eq!(&first.text[first.ranges[0].clone()], "needle");
    }

    #[test]
    fn the_match_limit_truncates_and_stops() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut body = String::new();
        for _ in 0..20 {
            body.push_str("needle\n");
        }
        fs::write(dir.path().join("many.txt"), body).expect("many");
        let cancel = AtomicBool::new(false);
        let mut q = options("needle");
        q.max_matches = 5;
        let (files, outcome) = collect(dir.path(), &q, &cancel).expect("search");
        let total: usize = files.iter().map(FileHits::matches).sum();
        assert_eq!(outcome.matches, 5);
        assert_eq!(total, 5);
        assert!(outcome.truncated);
    }

    #[test]
    fn cancelling_before_the_walk_returns_nothing() {
        let dir = project();
        let cancel = AtomicBool::new(true);
        let (files, outcome) = collect(dir.path(), &options("needle"), &cancel).expect("search");
        assert!(files.is_empty());
        assert!(outcome.cancelled);
        assert_eq!(outcome.matches, 0);
    }

    #[test]
    fn parser_gives_line_column_and_clipped_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a.txt"), "    needle rest\n").expect("a");
        let cancel = AtomicBool::new(false);
        let (files, _) = collect(dir.path(), &options("needle"), &cancel).expect("search");
        let hit = &files[0].hits[0];
        assert_eq!(hit.line, 1);
        assert_eq!(hit.col, 5, "1-based char column");
        assert_eq!(&hit.text[hit.ranges[0].clone()], "needle");
    }

    #[test]
    fn files_over_the_size_cap_are_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("big.txt"), "needle\n").expect("big");
        let cancel = AtomicBool::new(false);
        let mut q = options("needle");
        q.max_file_bytes = 2;
        let (files, _) = collect(dir.path(), &q, &cancel).expect("search");
        assert!(files.is_empty(), "the file is larger than the cap");
    }

    #[test]
    fn batches_flush_and_the_last_one_carries_the_outcome() {
        use futures::StreamExt as _;
        let dir = project();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut rx = spawn(dir.path().to_path_buf(), options("needle"), cancel);
        let mut seen = 0usize;
        let mut outcome = None;
        while let Some(batch) = futures::executor::block_on(rx.next()) {
            seen += batch.files.len();
            if batch.outcome.is_some() {
                outcome = batch.outcome;
            }
        }
        assert_eq!(seen, 3);
        let outcome = outcome.expect("final outcome");
        assert_eq!(outcome.matches, 3);
        assert!(!outcome.cancelled);
    }
}
