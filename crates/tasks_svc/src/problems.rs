//! Problem matchers for task output (errors and warnings with a `file:line:col`).
//!
//! [`ProblemScanner`] is fed one output line at a time ([`ProblemScanner::push_line`]) as the task
//! prints it: every line is looked at exactly once (the matchers are anchored string checks, no
//! regex, no re-scan of the buffer), the scanner only keeps a few lines of state (a pending rustc
//! header, the current eslint file) and a tiny ring of the last lines for context. At most
//! [`MAX_PROBLEMS`] are stored; later ones are only counted.
//!
//! Recognised: rustc/cargo, tsc (both formats), eslint (stylish), dotnet/MSBuild, pytest, and the
//! generic `path:line[:col]: error|warning: msg` (gcc, clang, go...). Paths are kept as printed;
//! [`resolve_path`] joins them with the task's cwd and is meant to be called lazily, on click.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Most problems stored per task. Further ones only bump the counters.
pub const MAX_PROBLEMS: usize = 500;
/// Lines of output kept before a problem (and gathered after it) as context.
const CONTEXT_BEFORE: usize = 4;
const CONTEXT_AFTER: u8 = 4;
/// Longest context line kept, in bytes (minified output must not bloat the model).
const LINE_CAP: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// Which matcher produced a problem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matcher {
    Rustc,
    Tsc,
    Eslint,
    Dotnet,
    Pytest,
    Generic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub severity: Severity,
    pub matcher: Matcher,
    pub message: String,
    /// Error code or rule (`E0308`, `TS2322`, `CS0103`, `no-unused-vars`).
    pub code: Option<String>,
    /// The path as the tool printed it (usually relative to the task's cwd).
    pub file: String,
    pub line: u32,
    pub col: Option<u32>,
    /// Output lines around the problem: the ones before it, itself, and a few after.
    pub context: Vec<String>,
}

impl Problem {
    /// `src/x.rs:10:5`
    pub fn location(&self) -> String {
        match self.col {
            Some(c) => format!("{}:{}:{}", self.file, self.line, c),
            None => format!("{}:{}", self.file, self.line),
        }
    }
}

/// What the scanner found on one line, before context is attached.
struct Hit {
    severity: Severity,
    matcher: Matcher,
    message: String,
    code: Option<String>,
    file: String,
    line: u32,
    col: Option<u32>,
}

struct PendingRustc {
    severity: Severity,
    message: String,
    code: Option<String>,
    /// Lines that may still pass before the `-->` arrow (rustc prints it right after).
    ttl: u8,
}

/// Incremental scanner: feed lines, read [`ProblemScanner::problems`].
#[derive(Default)]
pub struct ProblemScanner {
    problems: Vec<Problem>,
    errors: usize,
    warnings: usize,
    ring: VecDeque<String>,
    pending: Option<PendingRustc>,
    eslint_file: Option<String>,
    /// `(problem index, lines still to append)` for the most recent problems.
    tails: Vec<(usize, u8)>,
}

impl ProblemScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stored problems, in output order (at most [`MAX_PROBLEMS`]).
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// Errors seen, including the ones past the storage cap.
    pub fn error_count(&self) -> usize {
        self.errors
    }

    /// Warnings seen, including the ones past the storage cap.
    pub fn warning_count(&self) -> usize {
        self.warnings
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Looks at one output line (no trailing newline). Returns the index of the stored problem
    /// when the line produced one, so the caller can mark the line clickable.
    pub fn push_line(&mut self, raw: &str) -> Option<usize> {
        let line = strip_ansi(raw);
        let line = line.trim_end_matches(['\r', '\n']);
        self.feed_tails(line);
        let hit = self.detect(line);
        let idx = hit.and_then(|h| self.store(h, line));
        if self.ring.len() == CONTEXT_BEFORE {
            self.ring.pop_front();
        }
        self.ring.push_back(cap(line));
        idx
    }

    fn feed_tails(&mut self, line: &str) {
        if self.tails.is_empty() {
            return;
        }
        let problems = &mut self.problems;
        self.tails.retain_mut(|(i, left)| {
            if let Some(p) = problems.get_mut(*i) {
                p.context.push(cap(line));
            }
            *left -= 1;
            *left > 0
        });
    }

    fn store(&mut self, h: Hit, line: &str) -> Option<usize> {
        match h.severity {
            Severity::Error => self.errors += 1,
            Severity::Warning => self.warnings += 1,
        }
        if self.problems.len() >= MAX_PROBLEMS {
            return None;
        }
        let mut context: Vec<String> = self.ring.iter().cloned().collect();
        context.push(cap(line));
        self.problems.push(Problem {
            severity: h.severity,
            matcher: h.matcher,
            message: h.message,
            code: h.code,
            file: h.file,
            line: h.line,
            col: h.col,
            context,
        });
        let idx = self.problems.len() - 1;
        self.tails.push((idx, CONTEXT_AFTER));
        Some(idx)
    }

    fn detect(&mut self, line: &str) -> Option<Hit> {
        // rustc: `--> file:l:c` completes the pending header.
        if let Some(p) = self.pending.as_mut() {
            if let Some(rest) = line.trim_start().strip_prefix("--> ") {
                if let Some((file, l, c, _)) = split_location(rest.trim()) {
                    let p = self.pending.take()?;
                    return Some(Hit {
                        severity: p.severity,
                        matcher: Matcher::Rustc,
                        message: p.message,
                        code: p.code,
                        file: file.to_string(),
                        line: l,
                        col: c,
                    });
                }
            }
            p.ttl -= 1;
            if p.ttl == 0 {
                self.pending = None;
            }
        }
        if let Some(h) = rustc_header(line) {
            self.pending = Some(h);
            return None;
        }
        if let Some(h) = parse_paren(line).or_else(|| parse_colon(line)) {
            return Some(h);
        }
        if let Some(h) = self.eslint_row(line) {
            return Some(h);
        }
        // Not a problem: maybe the file header of an eslint block.
        if line.trim().is_empty() {
            self.eslint_file = None;
        } else if !line.starts_with(char::is_whitespace) && looks_like_path(line) {
            self.eslint_file = Some(line.trim().to_string());
        }
        None
    }

    fn eslint_row(&self, line: &str) -> Option<Hit> {
        let file = self.eslint_file.as_deref()?;
        if !line.starts_with(char::is_whitespace) {
            return None;
        }
        let s = line.trim();
        let (l, rest) = take_digits(s)?;
        let rest = rest.strip_prefix(':')?;
        let (c, rest) = take_digits(rest)?;
        let rest = rest.trim_start();
        let (sev, rest) = take_severity(rest)?;
        let rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        // `message  rule-name`: the rule is the last token after two or more spaces.
        let (message, code) = match rest.rfind("  ") {
            Some(i) if !rest[i..].trim().contains(' ') && !rest[i..].trim().is_empty() => (
                rest[..i].trim_end().to_string(),
                Some(rest[i..].trim().to_string()),
            ),
            _ => (rest.to_string(), None),
        };
        Some(Hit {
            severity: sev,
            matcher: Matcher::Eslint,
            message,
            code,
            file: file.to_string(),
            line: l,
            col: Some(c),
        })
    }
}

/// `file` joined with `cwd` when relative; `Some` only if it exists. One `stat`: call it when the
/// user clicks, never per line.
pub fn resolve_path(cwd: &Path, file: &str) -> Option<PathBuf> {
    let file = file.trim().trim_matches(['"', '\'']);
    let file = file.strip_prefix("file://").unwrap_or(file);
    let p = Path::new(file);
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    full.is_file().then_some(full)
}

/// The text sent to the agent for one problem: where, what, and the surrounding output.
pub fn problem_prompt(task: &str, p: &Problem) -> String {
    let sev = match p.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    let mut out = format!(
        "La tarea «{task}» reportó un {sev} en `{}`:\n\n{}\n",
        p.location(),
        p.message
    );
    if let Some(code) = &p.code {
        out.push_str(&format!("\nCódigo: {code}\n"));
    }
    if !p.context.is_empty() {
        out.push_str("\nSalida alrededor:\n\n```text\n");
        for l in &p.context {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str("```\n");
    }
    out.push_str("\nArréglalo.");
    out
}

// ----- parsers ---------------------------------------------------------------------------

fn cap(s: &str) -> String {
    if s.len() <= LINE_CAP {
        return s.to_string();
    }
    let mut end = LINE_CAP;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Removes ANSI escape sequences (colour codes in build output). Borrows when there are none.
pub fn strip_ansi(s: &str) -> Cow<'_, str> {
    if !s.contains('\x1b') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match it.peek() {
            Some('[') => {
                it.next();
                for n in it.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            Some(']') => {
                // OSC: until BEL or ST.
                it.next();
                while let Some(n) = it.next() {
                    if n == '\x07' || (n == '\x1b' && it.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {
                it.next();
            }
        }
    }
    Cow::Owned(out)
}

fn take_digits(s: &str) -> Option<(u32, &str)> {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    if end == 0 || end > 9 {
        return None;
    }
    Some((s[..end].parse().ok()?, &s[end..]))
}

fn take_severity(s: &str) -> Option<(Severity, &str)> {
    for (word, sev) in [
        ("fatal error", Severity::Error),
        ("error", Severity::Error),
        ("warning", Severity::Warning),
    ] {
        if let Some(rest) = s.strip_prefix(word) {
            if rest.is_empty() || rest.starts_with([':', ' ', '[']) {
                return Some((sev, rest));
            }
        }
    }
    None
}

fn looks_like_path(s: &str) -> bool {
    let s = s.trim();
    s.len() < 400
        && (s.contains('/') || s.contains('\\') || s.contains('.'))
        && !s.contains("  ")
        && !s.ends_with(['.', ':', ')'])
        && !s.starts_with(['✖', '>', '$'])
}

/// `error[E0308]: msg` / `warning: msg` (rustc headers without a location).
fn rustc_header(line: &str) -> Option<PendingRustc> {
    let (sev, rest) = take_severity(line)?;
    let (code, rest) = match rest.strip_prefix('[') {
        Some(r) => {
            let end = r.find(']')?;
            (Some(r[..end].to_string()), &r[end + 1..])
        }
        None => (None, rest),
    };
    let msg = rest.strip_prefix(':')?.trim();
    // Cargo's summaries never have a location: drop them so they cannot swallow a later arrow.
    if msg.is_empty()
        || msg.starts_with("aborting due to")
        || msg.starts_with("could not compile")
        || msg.contains("generated ")
    {
        return None;
    }
    Some(PendingRustc {
        severity: sev,
        message: msg.to_string(),
        code,
        ttl: 3,
    })
}

/// `path:line[:col]` prefix (a `C:\` drive letter is not a separator). Returns the rest after it.
fn split_location(s: &str) -> Option<(&str, u32, Option<u32>, &str)> {
    let b = s.as_bytes();
    let start = if b.len() > 2
        && b[1] == b':'
        && b[0].is_ascii_alphabetic()
        && matches!(b[2], b'\\' | b'/')
    {
        2
    } else {
        0
    };
    let mut from = start;
    while let Some(off) = s[from..].find(':') {
        let i = from + off;
        from = i + 1;
        if i == 0 {
            continue;
        }
        if let Some((l, rest)) = take_digits(&s[i + 1..]) {
            let (col, rest) = match rest.strip_prefix(':').and_then(take_digits) {
                Some((c, r)) => (Some(c), r),
                None => (None, rest),
            };
            let path = &s[..i];
            if !path.trim().is_empty() && !path.starts_with(char::is_whitespace) {
                return Some((path, l, col, rest));
            }
        }
    }
    None
}

/// `path(l,c): error CODE: msg` (tsc `--pretty false`, dotnet/MSBuild).
fn parse_paren(line: &str) -> Option<Hit> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let mut from = 0;
    while let Some(off) = line[from..].find('(') {
        let i = from + off;
        from = i + 1;
        let Some((l, rest)) = take_digits(&line[i + 1..]) else {
            continue;
        };
        let (col, rest) = match rest.strip_prefix(',').and_then(take_digits) {
            Some((c, r)) => (Some(c), r),
            None => (None, rest),
        };
        let Some(rest) = rest.strip_prefix("):") else {
            continue;
        };
        let Some((sev, rest)) = take_severity(rest.trim_start()) else {
            continue;
        };
        let file = line[..i].trim();
        if file.is_empty() {
            continue;
        }
        let rest = rest.trim_start();
        let (code, msg) = match rest.split_once(':') {
            Some((c, m)) if !c.trim().is_empty() && !c.trim().contains(' ') => {
                (Some(c.trim().to_string()), m.trim())
            }
            _ => (None, rest.trim_start_matches(':').trim()),
        };
        // MSBuild appends ` [C:\x\proj.csproj]`.
        let msg = match msg.rfind(" [") {
            Some(j) if msg.ends_with(']') && msg[j..].contains("proj") => msg[..j].trim_end(),
            _ => msg,
        };
        let matcher = if code.as_deref().is_some_and(|c| c.starts_with("TS")) {
            Matcher::Tsc
        } else {
            Matcher::Dotnet
        };
        return Some(Hit {
            severity: sev,
            matcher,
            message: msg.to_string(),
            code,
            file: file.to_string(),
            line: l,
            col,
        });
    }
    None
}

/// `path:l:c - error TS1: msg` (tsc pretty), `path:l:c: error: msg` (gcc, clang, go),
/// `path.py:10: AssertionError` (pytest).
fn parse_colon(line: &str) -> Option<Hit> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let (file, l, col, rest) = split_location(line)?;
    let (matcher, rest) = match rest.strip_prefix(" - ") {
        Some(r) => (Matcher::Tsc, r),
        None => (Matcher::Generic, rest.strip_prefix(':')?.trim_start()),
    };
    if let Some((sev, rest)) = take_severity(rest) {
        let rest = rest.trim_start();
        // tsc: `error TS2322: msg`; gcc: `error: msg`.
        let (code, msg) = match rest.split_once(':') {
            Some((c, m)) if matcher == Matcher::Tsc && c.starts_with("TS") => {
                (Some(c.trim().to_string()), m.trim())
            }
            _ => (None, rest.trim_start_matches(':').trim()),
        };
        return Some(Hit {
            severity: sev,
            matcher,
            message: msg.to_string(),
            code,
            file: file.to_string(),
            line: l,
            col,
        });
    }
    if matcher != Matcher::Generic {
        return None;
    }
    // pytest: `tests/test_a.py:10: AssertionError`
    if col.is_none() && file.ends_with(".py") {
        let name = rest.split([' ', ':']).next().unwrap_or("");
        if name.ends_with("Error")
            || name.ends_with("Exception")
            || name.ends_with("Failed")
            || name.ends_with("Failure")
        {
            return Some(Hit {
                severity: Severity::Error,
                matcher: Matcher::Pytest,
                message: rest.trim().to_string(),
                code: Some(name.to_string()),
                file: file.to_string(),
                line: l,
                col: None,
            });
        }
    }
    // go build: `./main.go:10:5: undefined: x`
    if col.is_some() && file.ends_with(".go") && !rest.is_empty() {
        return Some(Hit {
            severity: Severity::Error,
            matcher: Matcher::Generic,
            message: rest.trim().to_string(),
            code: None,
            file: file.to_string(),
            line: l,
            col,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(text: &str) -> ProblemScanner {
        let mut s = ProblemScanner::new();
        for l in text.lines() {
            s.push_line(l);
        }
        s
    }

    #[test]
    fn rustc_error_with_arrow() {
        let s = scan(
            "   Compiling x v0.1.0\nerror[E0308]: mismatched types\n  --> src/x.rs:10:5\n   |\n10 |     let a: u32 = \"s\";\n",
        );
        let p = &s.problems()[0];
        assert_eq!(p.matcher, Matcher::Rustc);
        assert_eq!(p.severity, Severity::Error);
        assert_eq!(p.code.as_deref(), Some("E0308"));
        assert_eq!(p.message, "mismatched types");
        assert_eq!((p.file.as_str(), p.line, p.col), ("src/x.rs", 10, Some(5)));
        // Context: before lines, the arrow line itself and the lines after it.
        assert!(p.context.iter().any(|l| l.contains("mismatched types")));
        assert!(p.context.iter().any(|l| l.contains("let a: u32")));
    }

    #[test]
    fn rustc_warning_and_summaries_ignored() {
        let s = scan(
            "warning: unused variable: `x`\n --> src/lib.rs:3:9\nwarning: `x` (lib) generated 1 warning\nerror: aborting due to 1 previous error\nerror: could not compile `x`\n",
        );
        assert_eq!(s.problems().len(), 1);
        assert_eq!(s.problems()[0].severity, Severity::Warning);
        assert_eq!(s.warning_count(), 1);
        assert_eq!(s.error_count(), 0);
    }

    #[test]
    fn rustc_header_without_arrow_does_not_leak_to_a_later_arrow() {
        let s = scan("error: something\nfoo\nbar\nbaz\n --> src/a.rs:1:1\n");
        assert!(s.problems().is_empty());
    }

    #[test]
    fn tsc_paren_format() {
        let s =
            scan("src/a.ts(10,5): error TS2322: Type 'string' is not assignable to type 'number'.");
        let p = &s.problems()[0];
        assert_eq!(p.matcher, Matcher::Tsc);
        assert_eq!(p.code.as_deref(), Some("TS2322"));
        assert_eq!((p.file.as_str(), p.line, p.col), ("src/a.ts", 10, Some(5)));
        assert!(p.message.starts_with("Type 'string'"));
    }

    #[test]
    fn tsc_pretty_format_with_ansi() {
        let s = scan(
            "\x1b[96msrc/a.ts\x1b[0m:\x1b[93m10\x1b[0m:\x1b[93m5\x1b[0m - \x1b[91merror\x1b[0m\x1b[90m TS2322: \x1b[0mBad type.",
        );
        let p = &s.problems()[0];
        assert_eq!(p.matcher, Matcher::Tsc);
        assert_eq!((p.file.as_str(), p.line, p.col), ("src/a.ts", 10, Some(5)));
        assert_eq!(p.code.as_deref(), Some("TS2322"));
        assert_eq!(p.message, "Bad type.");
    }

    #[test]
    fn eslint_stylish_block() {
        let s = scan(
            "/home/u/app/src/b.js\n  10:5  error    'x' is not defined  no-undef\n  12:1  warning  Unexpected console statement  no-console\n\n✖ 2 problems (1 error, 1 warning)\n",
        );
        assert_eq!(s.problems().len(), 2);
        let p = &s.problems()[0];
        assert_eq!(p.matcher, Matcher::Eslint);
        assert_eq!(p.file, "/home/u/app/src/b.js");
        assert_eq!((p.line, p.col), (10, Some(5)));
        assert_eq!(p.code.as_deref(), Some("no-undef"));
        assert_eq!(p.message, "'x' is not defined");
        assert_eq!(s.problems()[1].severity, Severity::Warning);
        assert_eq!((s.error_count(), s.warning_count()), (1, 1));
    }

    #[test]
    fn eslint_rows_without_header_are_ignored() {
        let s = scan("  10:5  error  nope  rule\n");
        assert!(s.problems().is_empty());
    }

    #[test]
    fn generic_gcc_clang() {
        let s = scan(
            "src/main.c:12:7: error: expected ';' before 'return'\nsrc/main.c:3:1: warning: unused variable 'y' [-Wunused]",
        );
        assert_eq!(s.problems().len(), 2);
        assert_eq!(s.problems()[0].matcher, Matcher::Generic);
        assert_eq!(s.problems()[0].message, "expected ';' before 'return'");
        assert_eq!(s.problems()[1].severity, Severity::Warning);
    }

    #[test]
    fn generic_windows_drive_path_and_go() {
        let s = scan(
            "C:\\w\\app\\main.c:5:2: fatal error: x.h: No such file\n./main.go:10:5: undefined: foo",
        );
        assert_eq!(s.problems()[0].file, "C:\\w\\app\\main.c");
        assert_eq!(s.problems()[0].severity, Severity::Error);
        assert_eq!(s.problems()[1].file, "./main.go");
        assert_eq!(s.problems()[1].message, "undefined: foo");
    }

    #[test]
    fn dotnet_format() {
        let s = scan(
            "Program.cs(10,5): error CS0103: The name 'x' does not exist in the current context [C:\\w\\App.csproj]",
        );
        let p = &s.problems()[0];
        assert_eq!(p.matcher, Matcher::Dotnet);
        assert_eq!(p.code.as_deref(), Some("CS0103"));
        assert_eq!(p.file, "Program.cs");
        assert_eq!((p.line, p.col), (10, Some(5)));
        assert_eq!(
            p.message,
            "The name 'x' does not exist in the current context"
        );
    }

    #[test]
    fn pytest_line() {
        let s = scan("tests/test_a.py:10: AssertionError\nE   assert 1 == 2");
        let p = &s.problems()[0];
        assert_eq!(p.matcher, Matcher::Pytest);
        assert_eq!(
            (p.file.as_str(), p.line, p.col),
            ("tests/test_a.py", 10, None)
        );
        assert_eq!(p.code.as_deref(), Some("AssertionError"));
        // The following line lands in the context.
        assert!(p.context.iter().any(|l| l.contains("assert 1 == 2")));
    }

    #[test]
    fn plain_text_is_not_a_problem() {
        let s = scan(
            "Finished dev profile\nlistening on http://localhost:3000\nat 10:30:15 server up\nerror: no location here",
        );
        assert!(s.problems().is_empty());
    }

    #[test]
    fn cap_counts_beyond_the_limit() {
        let mut s = ProblemScanner::new();
        for i in 0..(MAX_PROBLEMS + 25) {
            s.push_line(&format!("a.c:{}:1: error: boom", i + 1));
        }
        assert_eq!(s.problems().len(), MAX_PROBLEMS);
        assert_eq!(s.error_count(), MAX_PROBLEMS + 25);
    }

    #[test]
    fn push_line_returns_index_for_clickable_lines() {
        let mut s = ProblemScanner::new();
        assert_eq!(s.push_line("hello"), None);
        assert_eq!(s.push_line("a.c:1:1: error: x"), Some(0));
        assert_eq!(s.push_line("b.c:1:1: warning: y"), Some(1));
    }

    #[test]
    fn resolve_is_lazy_and_checks_existence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/x.rs"), "fn main(){}").unwrap();
        assert_eq!(
            resolve_path(dir.path(), "src/x.rs"),
            Some(dir.path().join("src/x.rs"))
        );
        assert_eq!(resolve_path(dir.path(), "src/nope.rs"), None);
        let abs = dir.path().join("src/x.rs");
        assert_eq!(
            resolve_path(Path::new("."), abs.to_str().unwrap()),
            Some(abs)
        );
    }

    #[test]
    fn prompt_has_location_message_and_context() {
        let s = scan("error[E0308]: mismatched types\n --> src/x.rs:10:5\n  |\n");
        let t = problem_prompt("cargo build", &s.problems()[0]);
        assert!(t.contains("`src/x.rs:10:5`"));
        assert!(t.contains("mismatched types"));
        assert!(t.contains("E0308"));
        assert!(t.contains("```text"));
        assert!(t.contains("cargo build"));
    }

    #[test]
    fn strip_ansi_borrows_when_clean() {
        assert!(matches!(strip_ansi("plain"), Cow::Borrowed(_)));
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
    }
}
