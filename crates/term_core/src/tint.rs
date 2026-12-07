//! Smart tint: which parts of a line of terminal output deserve a subtle colour.
//!
//! [`classify`] looks at the text of one row (no state between rows, so the result can be cached
//! by the row's content hash) and says, per byte, whether it is an error, a warning, a success, a
//! secondary detail or something clickable (path, URL). The renderer applies the answer **only
//! to cells the program left uncoloured** (see `CellFlags::default_fg`), so an ANSI colour set by
//! the program is never overridden.
//!
//! Recognised: keywords at the start of a line or as tokens (`error`, `Error:`, `ERR!`, `FAILED`,
//! `fatal`, `warning`, `WARN`, `deprecated`, `PASS`, `ok`, `Done`, `✓`, `✗`...), file paths with
//! `:line:col`, URLs, git status and diff markers, durations and sizes, HTTP status codes in
//! request logs, stack-trace frames (PHP, Node, Rust, Python, Go) and the conventions of
//! Composer, `php artisan`, PHPUnit, npm / pnpm, Vitest, `tsc` and `cargo`.
//!
//! Typed commands ([`classify_command`]) are a separate entry point: the caller knows where the
//! command starts (after the prompt, from the shell's OSC 133 `B` mark), so the words of the line
//! are read as a command line instead: the program, its subcommands, flags and quoted arguments.
//! Numbers, ids and plain arguments keep the text colour.
//!
//! Cost: one pass over the tokens of the line, no regular expressions and no allocation besides
//! the token list; rows without any word-like content return immediately.

/// What a piece of text is, in the theme's vocabulary.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Tint {
    /// Errors, failures, removed lines.
    Error,
    /// Warnings, deprecations, modified files.
    Warning,
    /// Passed tests, done, added lines.
    Success,
    /// Secondary details: durations, sizes, stack frames, diff headers.
    Muted,
    /// Paths, URLs, hunk headers, informational labels.
    Accent,
    /// The program of a typed command (`aws`, `git`).
    Command,
    /// A subcommand of a typed command (`ssm`, `start-session`, `commit`).
    Subcommand,
    /// An option of a typed command (`--target`, `-m`).
    Flag,
    /// A quoted argument of a typed command.
    String,
}

/// Fills `out` with one entry per byte of `text` (`None` = leave the colour alone).
pub fn classify(text: &str, out: &mut Vec<Option<Tint>>) {
    out.clear();
    out.resize(text.len(), None);
    if text.bytes().all(|b| b == b' ' || b == b'\t') {
        return;
    }
    let toks = tokens(text);
    let mut c = Classifier {
        text,
        out,
        toks: &toks,
    };
    c.line_rules();
    c.token_rules();
}

/// Fills `out` for a command the user typed: `text[from..]` is the command (the prompt before
/// `from` is left alone). `head` is `false` on a wrapped continuation line, whose first word is
/// an argument, not the program.
pub fn classify_command(text: &str, from: usize, head: bool, out: &mut Vec<Option<Tint>>) {
    out.clear();
    out.resize(text.len(), None);
    let mut c = Classifier {
        text,
        out,
        toks: &[],
    };
    c.command_rules(from, head, false);
}

type Tok = (usize, usize);

fn tokens(text: &str) -> Vec<Tok> {
    let mut toks = Vec::with_capacity(8);
    let mut start = None;
    for (i, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                toks.push((s, i));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        toks.push((s, text.len()));
    }
    toks
}

struct Classifier<'a> {
    text: &'a str,
    out: &'a mut Vec<Option<Tint>>,
    toks: &'a [Tok],
}

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// Extensions that make a bare `name.ext` (no folder, no line number) look like a file.
const KNOWN_EXT: [&str; 40] = [
    "rs", "php", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "java", "json", "toml",
    "yaml", "yml", "md", "css", "scss", "html", "vue", "svelte", "ps1", "sh", "bat", "cmd", "cs",
    "cpp", "c", "h", "rb", "xml", "sql", "env", "ini", "lock", "kt", "swift", "dart", "twig",
    "dll",
];

const ERRNO: [&str; 13] = [
    "ENOENT",
    "EACCES",
    "EPERM",
    "EADDRINUSE",
    "ECONNREFUSED",
    "ECONNRESET",
    "ETIMEDOUT",
    "ELIFECYCLE",
    "EEXIST",
    "ENOTFOUND",
    "ERESOLVE",
    "EISDIR",
    "ENOTDIR",
];

impl<'a> Classifier<'a> {
    fn tok(&self, i: usize) -> &'a str {
        let (a, b) = self.toks[i];
        &self.text[a..b]
    }

    fn paint(&mut self, a: usize, b: usize, tint: Tint) {
        for slot in &mut self.out[a..b] {
            *slot = Some(tint);
        }
    }

    fn paint_tok(&mut self, i: usize, tint: Tint) {
        let (a, b) = self.toks[i];
        self.paint(a, b, tint);
    }

    fn paint_to_end(&mut self, from: usize, tint: Tint) {
        let end = self.text.trim_end().len();
        if from < end {
            self.paint(from, end, tint);
        }
    }

    // ---- line level --------------------------------------------------------------------

    fn line_rules(&mut self) {
        let text = self.text;
        let first = self.tok(0);
        let trimmed = text.trim_start();

        // Conflict markers and diffs (column 0 only: the signs are the first character).
        if text.starts_with("<<<<<<<") || text.starts_with(">>>>>>>") {
            return self.paint_to_end(0, Tint::Error);
        }
        if text.trim_end() == "=======" {
            return self.paint_to_end(0, Tint::Muted);
        }
        if let Some(rest) = text.strip_prefix("@@ ") {
            if let Some(end) = rest.find(" @@") {
                self.paint(0, 3 + end + 3, Tint::Accent);
            }
            return;
        }
        if text.starts_with("diff --git ")
            || text.starts_with("index ")
            || text.starts_with("+++ ")
            || text.starts_with("--- ")
            || text.starts_with("new file mode")
            || text.starts_with("deleted file mode")
            || text.starts_with("similarity index")
        {
            return self.paint_to_end(0, Tint::Muted);
        }
        if self.diff_line() {
            return;
        }
        if self.short_status() {
            return;
        }

        // Stack traces.
        if trimmed.starts_with("at ")
            && (trimmed.contains('(') || trimmed.bytes().any(|b| b.is_ascii_digit()))
            && trimmed.len() > 4
        {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Muted);
        }
        if let Some(rest) = trimmed.strip_prefix('#')
            && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && rest.contains(' ')
        {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Muted);
        }
        if trimmed.starts_with("File \"") && trimmed.contains("\", line ") {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Muted);
        }
        if trimmed.starts_with("--> ") {
            let a = text.len() - trimmed.len();
            return self.paint(a, a + 3, Tint::Muted);
        }
        if first.ends_with(':')
            && first[..first.len() - 1].bytes().all(|b| b.is_ascii_digit())
            && first.len() > 1
            && self.toks.len() > 1
            && self.tok(1).contains("::")
        {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Muted);
        }
        if trimmed.contains("panicked at") || trimmed.starts_with("Traceback (most recent") {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Error);
        }
        for muted in [
            "Stack trace:",
            "stack backtrace:",
            "Call Stack:",
            "goroutine ",
            "npm notice",
            "npm http",
            "Loading composer",
            "Updating dependencies",
            "Installing dependencies",
            "Package operations",
            "Lock file operations",
            "Writing lock file",
            "Generating ",
            "Nothing to install",
            "Verifying lock file",
            "(use \"git ",
            "running ",
            "Compiling ",
            "Downloading ",
            "Downloaded ",
            "Blocking ",
            "Fresh ",
            "Time: ",
        ] {
            if trimmed.starts_with(muted) {
                return self.paint_to_end(text.len() - trimmed.len(), Tint::Muted);
            }
        }
        if trimmed.starts_with("Caused by:") {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Error);
        }
        if trimmed.starts_with("Running ") && trimmed.contains('`') {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Muted);
        }

        // npm echoes the script it runs: `> astro dev`, `> app@1.0.0 start`.
        if text.starts_with("> ") && self.toks.len() > 1 && is_package(self.tok(1)) {
            return self.command_rules(self.toks[1].0, true, true);
        }

        // Git (long form) and its section headers.
        if self.git_long() {
            return;
        }

        // Composer: `  - Installing foo/bar (1.0.0): Extracting archive`.
        if first == "-" && self.toks.len() > 1 {
            let tint = match self.tok(1) {
                "Installing" | "Locking" | "Adding" => Some(Tint::Success),
                "Removing" => Some(Tint::Error),
                "Upgrading" | "Updating" | "Downgrading" | "Reinstalling" => Some(Tint::Warning),
                "Downloading" | "Extracting" | "Syncing" => Some(Tint::Muted),
                _ => None,
            };
            if let Some(t) = tint {
                self.paint_tok(1, t);
                return;
            }
        }
        if trimmed.starts_with("No security vulnerability advisories") {
            return self.paint_to_end(text.len() - trimmed.len(), Tint::Success);
        }
        if trimmed.starts_with("npm ")
            && self.toks.len() > 1
            && let Some(t) = lead_tint(self.tok(1))
        {
            // `npm ERR! ...`, `npm WARN ...`
            let from = self.toks[0].0;
            return match t {
                Tint::Error | Tint::Warning => self.paint_to_end(from, t),
                _ => self.paint_tok(1, t),
            };
        }

        self.lead_keyword();
    }

    /// `+added` / `-removed` lines of a diff.
    fn diff_line(&mut self) -> bool {
        let b = self.text.as_bytes();
        if b.len() < 2 {
            return false;
        }
        let ok_second = b[1] != b[0];
        if !ok_second {
            return false;
        }
        match b[0] {
            b'+' => {
                self.paint_to_end(0, Tint::Success);
                true
            }
            b'-' => {
                // `-rw-r--r--` listings and YAML lists (`- name: x`) are not diffs.
                let rest = &self.text[1..];
                let first_word = rest.split_whitespace().next().unwrap_or("");
                let perms = first_word.len() >= 8
                    && first_word
                        .bytes()
                        .all(|c| matches!(c, b'r' | b'w' | b'x' | b'-' | b's' | b't'));
                let yaml = rest.starts_with(' ') && first_word.ends_with(':');
                // `- item` (one space, a word) is a bullet; a diff keeps the code's own indent.
                let bullet = rest.len() > 1
                    && rest.starts_with(' ')
                    && rest.as_bytes()[1].is_ascii_alphanumeric();
                if perms || yaml || bullet {
                    return false;
                }
                self.paint_to_end(0, Tint::Error);
                true
            }
            _ => false,
        }
    }

    /// `git status -s`: ` M src/main.rs`, `?? new.txt`.
    fn short_status(&mut self) -> bool {
        let b = self.text.as_bytes();
        if b.len() < 4 || b[2] != b' ' || b[3] == b' ' {
            return false;
        }
        let (x, y) = (b[0], b[1]);
        let pair_ok = (x == b'?' && y == b'?')
            || (x == b'!' && y == b'!')
            || (b" MADRCU".contains(&x) && b" MADRCU".contains(&y) && (x != b' ' || y != b' '));
        if !pair_ok {
            return false;
        }
        let rest = self.text[3..].split_whitespace().next().unwrap_or("");
        if !rest.contains(['.', '/', '\\']) {
            return false;
        }
        match (x, y) {
            (b'?', _) => self.paint(0, 2, Tint::Error),
            (b'!', _) => self.paint(0, 2, Tint::Muted),
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => self.paint(0, 2, Tint::Error),
            _ => {
                if x != b' ' {
                    self.paint(
                        0,
                        1,
                        if x == b'R' || x == b'C' {
                            Tint::Accent
                        } else {
                            Tint::Success
                        },
                    );
                }
                if y != b' ' {
                    self.paint(
                        1,
                        2,
                        if y == b'M' {
                            Tint::Warning
                        } else {
                            Tint::Error
                        },
                    );
                }
            }
        }
        true
    }

    /// `\tmodified:   file`, `Changes not staged for commit:` ...
    fn git_long(&mut self) -> bool {
        let trimmed = self.text.trim_start();
        let a = self.text.len() - trimmed.len();
        for (label, tint) in [
            ("both modified:", Tint::Error),
            ("both added:", Tint::Error),
            ("deleted by us:", Tint::Error),
            ("deleted by them:", Tint::Error),
            ("added by us:", Tint::Error),
            ("added by them:", Tint::Error),
            ("modified:", Tint::Warning),
            ("new file:", Tint::Success),
            ("deleted:", Tint::Error),
            ("renamed:", Tint::Accent),
            ("copied:", Tint::Accent),
            ("typechange:", Tint::Accent),
        ] {
            if trimmed.starts_with(label) && a > 0 {
                self.paint(a, a + label.len(), tint);
                return true;
            }
        }
        for (head, tint) in [
            ("Changes to be committed:", Tint::Success),
            ("Changes not staged for commit:", Tint::Warning),
            ("Untracked files:", Tint::Error),
            ("Unmerged paths:", Tint::Error),
            ("nothing to commit", Tint::Success),
            ("CONFLICT (", Tint::Error),
            ("Auto-merging ", Tint::Muted),
        ] {
            if trimmed.starts_with(head) {
                self.paint_to_end(a, tint);
                return true;
            }
        }
        false
    }

    /// A keyword among the first words: `error: ...`, `[12:00:01] WARN ...`, `PHP Fatal error: ...`.
    fn lead_keyword(&mut self) {
        let n = self.toks.len().min(5);
        for i in 0..n {
            let tok = self.tok(i);
            if let Some(t) = lead_tint(tok) {
                let (a, b) = self.toks[i];
                match t {
                    Tint::Error | Tint::Warning => self.paint_to_end(a, t),
                    _ => self.paint(a, b, t),
                }
                // `ok  github.com/x/y 0.2s` needs a package next to it, see `lead_tint`.
                return;
            }
            if !is_prefix_token(tok) {
                return;
            }
        }
    }

    // ---- tokens ------------------------------------------------------------------------

    fn token_rules(&mut self) {
        let n = self.toks.len();
        let http_from = self.http_context();
        for i in 0..n {
            let (ts, te) = self.toks[i];
            let tok = &self.text[ts..te];
            // Symbols that stand for a result.
            if let Some(first) = tok.chars().next() {
                let tint = match first {
                    '✓' | '✔' | '✅' | '√' => Some(Tint::Success),
                    '✗' | '✘' | '✖' | '❌' | '×' => Some(Tint::Error),
                    '⚠' => Some(Tint::Warning),
                    _ => None,
                };
                if let Some(t) = tint {
                    self.paint(ts, ts + first.len_utf8(), t);
                    continue;
                }
            }
            let (ca, cb) = core_of(tok);
            if ca >= cb {
                continue;
            }
            let core = &tok[ca..cb];
            let (a, b) = (ts + ca, ts + cb);

            if is_url(core) {
                self.paint(a, b, Tint::Accent);
                continue;
            }
            if core.bytes().all(|c| c == b'.') && core.len() >= 3 {
                self.paint(a, b, Tint::Muted); // `........` leaders of artisan / Pest
                continue;
            }
            if ERRNO.contains(&core) || core.starts_with("ERR_") && core.len() > 5 {
                self.paint(a, b, Tint::Error);
                continue;
            }
            if core == "error" && i + 1 < n && is_ts_code(core_str(self.tok(i + 1))) {
                let end = self.toks[i + 1].1;
                self.paint(a, end, Tint::Error);
                continue;
            }
            if is_ts_code(core) {
                self.paint(a, b, Tint::Error);
                continue;
            }
            // A prompt (`PS C:\work>`) is not a path to point at.
            let prompt = tok.ends_with('>') && !tok.starts_with('<');
            if !prompt && is_path(core) {
                self.paint(a, b, Tint::Accent);
                continue;
            }
            if is_duration(core) || is_clock(core) {
                self.paint(a, b, Tint::Muted);
                continue;
            }
            // `10 MB`, `120 ms`: the unit is the next token.
            if is_number(core) && i + 1 < n {
                let next = self.tok(i + 1);
                let unit = next.trim_end_matches([',', ')', ']', '.', ';']);
                if matches!(
                    unit,
                    "B" | "KB"
                        | "kB"
                        | "MB"
                        | "GB"
                        | "TB"
                        | "KiB"
                        | "MiB"
                        | "GiB"
                        | "TiB"
                        | "ms"
                        | "seconds"
                        | "second"
                        | "sec"
                        | "minutes"
                ) {
                    let end = self.toks[i + 1].0 + unit.len();
                    self.paint(a, end, Tint::Muted);
                    continue;
                }
                if let Some(t) = count_word(core, unit) {
                    let end = self.toks[i + 1].0 + unit.len();
                    self.paint(a, end, t);
                    continue;
                }
            }
            if is_size(core) {
                self.paint(a, b, Tint::Muted);
                continue;
            }
            // `Failures: 1`, `Errors: 2` (PHPUnit): the label and its number.
            if tok.ends_with(':') && i + 1 < n {
                let label = &tok[..tok.len() - 1];
                let num = self.tok(i + 1).trim_end_matches([',', '.']);
                if is_number(num) {
                    let zero = num.bytes().all(|c| c == b'0');
                    let t = match label {
                        "Failures" | "Errors" => Some(if zero { Tint::Muted } else { Tint::Error }),
                        "Warnings" | "Skipped" | "Incomplete" | "Risky" | "Deprecations" => {
                            Some(if zero { Tint::Muted } else { Tint::Warning })
                        }
                        _ => None,
                    };
                    if let Some(t) = t {
                        let end = self.toks[i + 1].0 + num.len();
                        self.paint(ts, end, t);
                        continue;
                    }
                }
            }
            if let Some(from) = http_from
                && i >= from
                && let Some(t) = http_status(core)
            {
                self.paint(a, b, t);
                continue;
            }
            if i > 0 && core.len() == 3 {
                let prev = self.tok(i - 1).trim_end_matches(':');
                if matches!(prev, "status" | "Status" | "HTTP" | "code")
                    && let Some(t) = http_status(core)
                {
                    self.paint(a, b, t);
                    continue;
                }
            }
            // Results at the end of a line: `test foo ... ok`, `... FAILED`.
            if i + 1 == n && i > 0 && self.tok(i - 1) == "..." {
                let t = match core {
                    "ok" => Some(Tint::Success),
                    "FAILED" => Some(Tint::Error),
                    "ignored" => Some(Tint::Warning),
                    _ => None,
                };
                if let Some(t) = t {
                    self.paint(a, b, t);
                    continue;
                }
            }
            // Loud words anywhere (all capitals: `[ERROR]`, `WARN`, `FAILED`, `DONE`).
            if core.len() >= 4 && core.bytes().all(|c| c.is_ascii_uppercase()) {
                if let Some(t) = lead_tint(core) {
                    self.paint(a, b, t);
                    continue;
                }
            } else if (core.ends_with("Error") || core.ends_with("Exception"))
                && tok.ends_with(':')
                && core.bytes().next().is_some_and(|c| c.is_ascii_uppercase())
            {
                self.paint(a, b, Tint::Error);
            }
        }
    }

    /// The words of a typed command from byte `from` on. The first word is the program when
    /// `program` is set, then come the subcommands of tools that have them, flags (which end the
    /// subcommands), quoted arguments and paths. `echo` is npm's `> astro dev`: the second word is
    /// a script, so one subcommand slot.
    fn command_rules(&mut self, from: usize, program: bool, echo: bool) {
        let text = self.text;
        let mut at = from;
        let mut in_command = program;
        let mut slots = 0;
        let mut target = false;
        while let Some((a, b)) = word_at(text, at) {
            at = b;
            let word = &text[a..b];
            if std::mem::take(&mut target) {
                continue; // the file of `> out.txt`
            }
            if matches!(word, "|" | "||" | "&&" | ";" | "&") {
                in_command = true;
                slots = 0;
                continue;
            }
            if word.contains(['>', '<']) {
                target = word.ends_with(['>', '<']);
                continue;
            }
            if in_command && is_assignment(word) {
                continue; // `NODE_ENV=prod npm run build`
            }
            if word.len() > 1 && word.starts_with('-') && !word.as_bytes()[1].is_ascii_digit() {
                slots = 0;
                in_command = false;
                // `--format=%h`, `--parameters='{...}'`: the option, then its value if quoted.
                let flag_end = word.find(['=', '\'', '"']).map_or(b, |i| a + i);
                self.paint(a, flag_end, Tint::Flag);
                let value = if text[flag_end..b].starts_with('=') {
                    flag_end + 1
                } else {
                    flag_end
                };
                if value < b && matches!(text.as_bytes()[value], b'\'' | b'"' | b'`') {
                    self.paint(value, b, Tint::String);
                }
                continue;
            }
            if std::mem::take(&mut in_command) {
                if !word.starts_with(['\'', '"', '`']) {
                    self.paint(a, b, Tint::Command);
                    slots = if echo {
                        1
                    } else {
                        subcommand_slots(program_name(word))
                    };
                }
                continue;
            }
            if word.starts_with(['\'', '"', '`']) {
                slots = 0;
                self.paint(a, b, Tint::String);
                continue;
            }
            if slots > 0 && is_subcommand_word(word) {
                slots -= 1;
                self.paint(a, b, Tint::Subcommand);
                continue;
            }
            slots = 0;
            let (ca, cb) = core_of(word);
            if ca < cb && is_path(&word[ca..cb]) {
                self.paint(a + ca, a + cb, Tint::Accent);
            }
        }
    }

    /// Index of the first token after which HTTP status codes may appear, if the line looks like
    /// a request log (`GET /x 200`, `"GET /x HTTP/1.1" 404`).
    fn http_context(&self) -> Option<usize> {
        for i in 0..self.toks.len() {
            let t = self.tok(i).trim_matches(['"', '\'', '[', ']']);
            if t.starts_with("HTTP/") {
                return Some(i + 1);
            }
            if t.split('|').all(|m| METHODS.contains(&m))
                && i + 1 < self.toks.len()
                && (self.tok(i + 1).starts_with('/') || self.tok(i + 1).starts_with("http"))
            {
                return Some(i + 2);
            }
        }
        None
    }
}

/// The tint of a leading keyword token, if it is one (and strong enough to be believed).
fn lead_tint(tok: &str) -> Option<Tint> {
    // `[ERROR]`, `local.ERROR:`, `error[E0308]:`, `Error:`
    let t = tok.trim_start_matches(['[', '(', '<', '*']);
    let bracketed = t.len() != tok.len();
    let t = match t.split_once('.') {
        Some((chan, rest))
            if !chan.is_empty()
                && chan.bytes().all(|c| c.is_ascii_alphabetic())
                && !rest.is_empty()
                && rest.bytes().next().is_some_and(|c| c.is_ascii_alphabetic()) =>
        {
            rest
        }
        _ => t,
    };
    let word_len = t
        .bytes()
        .take_while(|c| c.is_ascii_alphabetic() || *c == b'_')
        .count();
    if word_len == 0 || word_len > 14 {
        return None;
    }
    let (word, rest) = t.split_at(word_len);
    let caps = word.len() >= 2 && word.bytes().all(|c| c.is_ascii_uppercase());
    let title = word.bytes().next().is_some_and(|c| c.is_ascii_uppercase())
        && word.bytes().skip(1).all(|c| c.is_ascii_lowercase());
    let punct = rest.starts_with(':') || rest.starts_with('[') || rest.starts_with('!');
    let strong = caps || punct || bracketed;

    let mut buf = [0u8; 16];
    for (d, s) in buf.iter_mut().zip(word.bytes()) {
        *d = s.to_ascii_lowercase();
    }
    let low = std::str::from_utf8(&buf[..word.len()]).unwrap_or("");

    // `TypeError:`, `ValueError:`, `RuntimeException:`
    if rest.starts_with(':') && (word.ends_with("Error") || word.ends_with("Exception")) {
        return Some(Tint::Error);
    }
    match low {
        "error" | "err" | "errors" | "fatal" | "failed" | "failure" | "failures" | "fail"
        | "exception" | "panic" | "critical" | "abort" | "aborted" | "conflict" | "uncaught"
        | "unhandled" | "traceback" | "emergency" => (strong || title).then_some(Tint::Error),
        "warning" | "warn" | "warnings" | "deprecated" | "deprecation" | "caution" | "notice" => {
            (strong || title).then_some(Tint::Warning)
        }
        "pass" | "passed" | "success" | "successful" | "succeeded" | "done" | "complete"
        | "completed" | "finished" => (strong || title || low == "done").then_some(Tint::Success),
        "ok" => (caps || bracketed).then_some(Tint::Success),
        "info" | "note" | "help" | "hint" => (strong).then_some(Tint::Accent),
        "debug" | "trace" | "verbose" => strong.then_some(Tint::Muted),
        _ => None,
    }
}

/// Tokens that may precede the keyword of a log line: timestamps, `[tags]`, `PHP`, `npm`.
fn is_prefix_token(tok: &str) -> bool {
    if tok.starts_with('[') || tok.starts_with('(') {
        return true;
    }
    if tok.bytes().next().is_some_and(|c| c.is_ascii_digit()) {
        return tok.bytes().all(|c| {
            c.is_ascii_digit() || matches!(c, b'-' | b':' | b'.' | b',' | b'T' | b'Z' | b'/' | b']')
        });
    }
    matches!(
        tok,
        "PHP" | "Parse" | "Syntax" | "Uncaught" | ">" | "|" | "-"
    ) || tok
        .bytes()
        .all(|c| matches!(c, b'-' | b'=' | b'*' | b'#' | b'>'))
}

/// The token without surrounding quotes, brackets and trailing punctuation: byte range in `tok`.
/// A closing `)` stays when it closes a `(` of the token (`a.ts(12,5)`).
fn core_of(tok: &str) -> (usize, usize) {
    let lead = tok.len()
        - tok
            .trim_start_matches(['(', '[', '<', '{', '"', '\'', '`'])
            .len();
    if tok[lead..].bytes().all(|c| c == b'.') && tok.len() > lead {
        return (lead, tok.len()); // `........` leaders
    }
    let b = tok.as_bytes();
    let mut end = tok.len();
    let mut open = tok[lead..].bytes().filter(|&c| c == b'(').count();
    let mut close = tok[lead..].bytes().filter(|&c| c == b')').count();
    while end > lead {
        match b[end - 1] {
            b')' if close <= open => break,
            b')' => close -= 1,
            b'(' => open = open.saturating_sub(1),
            b']' | b'>' | b'}' | b'"' | b'\'' | b'`' | b',' | b';' | b'.' | b':' | b'!' | b'?' => {}
            _ => break,
        }
        end -= 1;
    }
    (lead, end)
}

fn core_str(tok: &str) -> &str {
    let (a, b) = core_of(tok);
    &tok[a..b]
}

/// The next word of a command line at or after byte `i`, as `(start, end)`. A quoted part stays
/// inside its word (`--parameters='{"a": 1}'` is one word); an unclosed quote runs to the end.
fn word_at(text: &str, mut i: usize) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= b.len() {
        return None;
    }
    let start = i;
    while i < b.len() && !b[i].is_ascii_whitespace() {
        if matches!(b[i], b'\'' | b'"' | b'`') {
            let quote = b[i];
            i += 1;
            while i < b.len() && b[i] != quote {
                i += 1;
            }
        }
        i += 1;
    }
    Some((start, i.min(b.len())))
}

/// `NODE_ENV=prod`: a variable set for the command that follows.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.as_bytes()[0].is_ascii_digit()
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}

/// `C:\tools\aws.exe` -> `aws`.
fn program_name(word: &str) -> &str {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    match base.len().checked_sub(4) {
        Some(i)
            if base
                .get(i..)
                .is_some_and(|e| e.eq_ignore_ascii_case(".exe")) =>
        {
            &base[..i]
        }
        _ => base,
    }
}

/// How many words after the program are subcommands: `aws ssm start-session`, `docker compose up`.
fn subcommand_slots(program: &str) -> usize {
    const TOOLS: &[&str] = &[
        "aws",
        "az",
        "gcloud",
        "kubectl",
        "docker",
        "docker-compose",
        "git",
        "npm",
        "pnpm",
        "yarn",
        "dotnet",
        "cargo",
        "pip",
        "pip3",
        "gh",
        "helm",
        "terraform",
    ];
    if TOOLS.iter().any(|t| program.eq_ignore_ascii_case(t)) {
        3
    } else {
        0
    }
}

/// `ssm`, `start-session`, `commit`: a word that can name a subcommand (not a number or a path).
fn is_subcommand_word(word: &str) -> bool {
    word.len() <= 32
        && word.bytes().next().is_some_and(|c| c.is_ascii_alphabetic())
        && word
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// `astro`, `app@1.0.0`, `@scope/pkg`: the name in an npm echo line.
fn is_package(word: &str) -> bool {
    word.bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'@')
        && word
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_@./".contains(&c))
}

fn is_url(core: &str) -> bool {
    [
        "http://", "https://", "ftp://", "file://", "ws://", "wss://",
    ]
    .iter()
    .any(|p| core.len() > p.len() && core.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes()))
}

fn is_number(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().next().is_some_and(|c| c.is_ascii_digit())
        && s.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        && s.matches('.').count() <= 1
}

fn is_ts_code(core: &str) -> bool {
    core.len() >= 6
        && core.len() <= 7
        && core.starts_with("TS")
        && core[2..].bytes().all(|c| c.is_ascii_digit())
}

/// `ms`/`s`/`m`/`h` suffixed numbers, also compound (`1m23s`).
fn is_duration(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let mut parts = 0;
    while i < b.len() {
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == st {
            return false;
        }
        if i < b.len() && b[i] == b'.' {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        let u = i;
        while i < b.len() && !b[i].is_ascii_digit() {
            i += 1;
        }
        if !matches!(
            &s[u..i],
            "ms" | "s" | "sec" | "secs" | "m" | "min" | "mins" | "h" | "hr" | "us" | "µs" | "ns"
        ) {
            return false;
        }
        parts += 1;
    }
    parts > 0
}

/// `00:01.250`, `1:02:03`: PHPUnit's `Time:` and friends.
fn is_clock(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 5
        && s.matches(':').count() >= 1
        && s.matches(':').count() <= 2
        && b[0].is_ascii_digit()
        && s.bytes()
            .all(|c| c.is_ascii_digit() || c == b':' || c == b'.')
        && s.contains(':')
        && s.matches('.').count() <= 1
        && !s.starts_with(':')
        && !s.ends_with(':')
}

/// `120KB`, `3.2MB` (unit attached).
fn is_size(s: &str) -> bool {
    let n = s
        .bytes()
        .take_while(|c| c.is_ascii_digit() || *c == b'.')
        .count();
    n > 0
        && is_number(&s[..n])
        && matches!(
            &s[n..],
            "B" | "KB" | "kB" | "MB" | "GB" | "TB" | "KiB" | "MiB" | "GiB" | "TiB"
        )
}

/// `3 failed`, `0 failed`, `12 passed`, `2 errors`: the number and the word.
fn count_word(num: &str, word: &str) -> Option<Tint> {
    let zero = num.bytes().all(|c| c == b'0' || c == b'.');
    match word {
        "failed" | "failures" | "failure" => Some(if zero { Tint::Muted } else { Tint::Error }),
        "errors" | "error" => Some(if zero { Tint::Success } else { Tint::Error }),
        "passed" => Some(if zero { Tint::Muted } else { Tint::Success }),
        "skipped" | "todo" | "pending" | "warnings" | "warning" | "ignored" => {
            Some(if zero { Tint::Muted } else { Tint::Warning })
        }
        _ => None,
    }
}

fn http_status(core: &str) -> Option<Tint> {
    if core.len() != 3 || !core.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    match core.as_bytes()[0] {
        b'2' => Some(Tint::Success),
        b'3' => Some(Tint::Accent),
        b'4' => Some(Tint::Warning),
        b'5' => Some(Tint::Error),
        _ => None,
    }
}

/// `main.rs:12:5`, `src/a/b.ts(3,4)`, `C:\x\y.php`, `./run.sh`, `/var/www/app.php`.
fn is_path(core: &str) -> bool {
    if core.len() < 3 || core.contains("://") || core.starts_with('-') {
        return false;
    }
    let name = strip_position(core);
    let has_pos = name.len() != core.len();
    let allowed = |c: char| c.is_alphanumeric() || "/\\._-~@$:+[]{}%#".contains(c);
    if !name.chars().all(allowed) {
        return false;
    }
    let b = name.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    if drive {
        return true;
    }
    let rel = ["./", "../", "~/", ".\\", "..\\"]
        .iter()
        .any(|p| name.starts_with(p));
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let ext = ext_of(last);
    let seps = name.bytes().filter(|c| matches!(c, b'/' | b'\\')).count();
    if rel {
        return name.len() > 2;
    }
    if seps > 0 {
        return ext.is_some() || seps >= 2;
    }
    if name.contains(':') {
        return false;
    }
    match ext {
        Some(e) => {
            let known = KNOWN_EXT.iter().any(|k| k.eq_ignore_ascii_case(e));
            let stem = &last[..last.len() - e.len() - 1];
            known && !stem.is_empty()
                || has_pos && !stem.is_empty() && stem.bytes().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

/// The extension of a file name: starts with a letter, 1 to 10 alphanumerics.
fn ext_of(last: &str) -> Option<&str> {
    let (stem, ext) = last.rsplit_once('.')?;
    (!stem.is_empty()
        && (1..=10).contains(&ext.len())
        && ext.bytes().next().is_some_and(|c| c.is_ascii_alphabetic())
        && ext.bytes().all(|c| c.is_ascii_alphanumeric()))
    .then_some(ext)
}

/// Removes a trailing `:12`, `:12:5`, `(12)` or `(12,5)`.
fn strip_position(s: &str) -> &str {
    if s.ends_with(')')
        && let Some(i) = s.rfind('(')
    {
        let inner = &s[i + 1..s.len() - 1];
        if !inner.is_empty() && inner.bytes().all(|c| c.is_ascii_digit() || c == b',') {
            return &s[..i];
        }
    }
    let mut cur = s;
    for _ in 0..2 {
        match cur.rfind(':') {
            Some(i)
                if i > 1
                    && cur.len() > i + 1
                    && cur[i + 1..].bytes().all(|c| c.is_ascii_digit()) =>
            {
                cur = &cur[..i];
            }
            _ => break,
        }
    }
    cur
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of the bytes tinted `t`, as separate runs.
    fn runs(text: &str, t: Tint) -> Vec<String> {
        let mut out = Vec::new();
        classify(text, &mut out);
        spans(text, &out, t)
    }

    /// The same for a typed command from byte `from` on (a first line, see [`classify_command`]).
    fn command_runs(text: &str, from: usize, t: Tint) -> Vec<String> {
        let mut out = Vec::new();
        classify_command(text, from, true, &mut out);
        spans(text, &out, t)
    }

    fn spans(text: &str, out: &[Option<Tint>], t: Tint) -> Vec<String> {
        let mut res = Vec::new();
        let mut cur: Option<(usize, usize)> = None;
        for (i, tint) in out.iter().enumerate() {
            if *tint == Some(t) {
                cur = match cur {
                    Some((a, _)) => Some((a, i + 1)),
                    None => Some((i, i + 1)),
                };
            } else if let Some((a, b)) = cur.take() {
                res.push(text[a..b].to_string());
            }
        }
        if let Some((a, b)) = cur {
            res.push(text[a..b].to_string());
        }
        res
    }

    fn tinted(text: &str) -> bool {
        let mut out = Vec::new();
        classify(text, &mut out);
        out.iter().any(Option::is_some)
    }

    #[test]
    fn errors_warnings_and_successes_at_the_start_of_a_line() {
        assert_eq!(
            runs("error: could not compile `x`", Tint::Error),
            ["error: could not compile `x`"]
        );
        assert_eq!(runs("error[E0308]: mismatched types", Tint::Error).len(), 1);
        assert_eq!(runs("Error: ENOENT: no such file", Tint::Error).len(), 1);
        assert_eq!(runs("fatal: not a git repository", Tint::Error).len(), 1);
        assert_eq!(runs("npm ERR! code ELIFECYCLE", Tint::Error).len(), 1);
        assert_eq!(
            runs("npm WARN deprecated foo@1.0.0", Tint::Warning).len(),
            1
        );
        assert_eq!(
            runs("warning: unused variable: `x`", Tint::Warning).len(),
            1
        );
        assert_eq!(runs(" WARN  deprecated rimraf@3", Tint::Warning).len(), 1);
        assert_eq!(
            runs("[2024-05-01 12:00:00] local.ERROR: boom", Tint::Error).len(),
            1
        );
        assert_eq!(
            runs("2024-05-01T12:00:00Z WARN slow query", Tint::Warning).len(),
            1
        );
        assert_eq!(
            runs("PHP Fatal error:  Uncaught Exception: x", Tint::Error).len(),
            1
        );
        assert_eq!(
            runs("PASS  tests/Unit/FooTest.php", Tint::Success),
            ["PASS"]
        );
        assert_eq!(runs("Done in 2.1s", Tint::Success), ["Done"]);
        assert_eq!(runs("OK (5 tests, 9 assertions)", Tint::Success), ["OK"]);
        assert_eq!(runs("ok  \tgithub.com/x/y\t0.2s", Tint::Success).len(), 0);
        assert_eq!(
            runs("FAIL  src/a.test.ts > adds", Tint::Accent),
            ["src/a.test.ts"]
        );
        assert!(!runs("FAIL  src/a.test.ts > adds", Tint::Error).is_empty());
        assert_eq!(runs("   INFO  Running migrations.", Tint::Accent), ["INFO"]);
    }

    #[test]
    fn prose_and_ordinary_words_stay_untouched() {
        for line in [
            "hello world",
            "error handling is hard",
            "the build was ok",
            "Compiling is fun",
            "this is a warning about nothing",
            "PS C:\\Users\\me\\proj>",
            "    return value;",
            "version 1.2.3 released",
            "a/b",
            "and/or",
            "TCP/IP",
            "e.g. this",
            "- item one",
            "",
            "   ",
        ] {
            let mut out = Vec::new();
            classify(line, &mut out);
            // `Compiling ` is muted on purpose (cargo); everything else is untouched.
            if !line.starts_with("Compiling") {
                assert!(!tinted(line), "{line:?} was tinted: {out:?}");
            }
        }
    }

    #[test]
    fn symbols_of_test_runners() {
        assert_eq!(runs(" ✓ src/a.test.ts (3 tests) 5ms", Tint::Success), ["✓"]);
        assert_eq!(runs(" ✗ it fails", Tint::Error), ["✗"]);
        assert_eq!(runs(" × it fails 2ms", Tint::Error), ["×"]);
        assert_eq!(runs("  ⚠ careful", Tint::Warning), ["⚠"]);
    }

    #[test]
    fn paths_with_positions_and_urls() {
        assert_eq!(
            runs("  --> src/main.rs:4:5", Tint::Accent),
            ["src/main.rs:4:5"]
        );
        assert_eq!(
            runs("src/app.ts(12,5): error TS2322: bad", Tint::Accent),
            ["src/app.ts(12,5)"]
        );
        assert_eq!(
            runs("src/app.ts(12,5): error TS2322: bad", Tint::Error),
            ["error TS2322:"]
        );
        assert_eq!(
            runs("in C:\\www\\app\\Foo.php on line 12", Tint::Accent),
            ["C:\\www\\app\\Foo.php"]
        );
        assert_eq!(runs("see (./run.sh) now", Tint::Accent), ["./run.sh"]);
        assert_eq!(
            runs("Local: http://localhost:5173/", Tint::Accent),
            ["http://localhost:5173/"]
        );
        assert_eq!(runs("open composer.json", Tint::Accent), ["composer.json"]);
        assert_eq!(
            runs("at /var/www/app/Http/Kernel.php:30", Tint::Accent),
            ["/var/www/app/Http/Kernel.php:30"]
        );
        assert!(runs("took 3.14 seconds", Tint::Accent).is_empty());
        assert!(runs("version v1.2.3", Tint::Accent).is_empty());
        assert!(runs("console.error(x)", Tint::Accent).is_empty());
    }

    #[test]
    fn durations_and_sizes() {
        assert_eq!(runs("done in 120ms", Tint::Muted), ["120ms"]);
        assert_eq!(runs("took 1m23s total", Tint::Muted), ["1m23s"]);
        assert_eq!(runs("(12.5s)", Tint::Muted), ["12.5s"]);
        assert_eq!(runs("dist/app.js  120.4 kB", Tint::Muted), ["120.4 kB"]);
        assert_eq!(runs("Memory: 10.00 MB", Tint::Muted), ["10.00 MB"]);
        assert_eq!(runs("size 3.2MB", Tint::Muted), ["3.2MB"]);
        assert_eq!(
            runs("Time: 00:00.123, Memory: 8.00 MB", Tint::Muted).len(),
            1
        );
    }

    #[test]
    fn git_status_and_diff() {
        assert_eq!(runs("\tmodified:   src/a.rs", Tint::Warning), ["modified:"]);
        assert_eq!(runs("\tnew file:   b.txt", Tint::Success), ["new file:"]);
        assert_eq!(runs("\tdeleted:    c.txt", Tint::Error), ["deleted:"]);
        assert_eq!(
            runs("Changes not staged for commit:", Tint::Warning).len(),
            1
        );
        assert_eq!(runs(" M src/main.rs", Tint::Warning), ["M"]);
        assert_eq!(runs("?? notes.md", Tint::Error), ["??"]);
        assert_eq!(runs("A  new/file.rs", Tint::Success), ["A"]);
        assert_eq!(
            runs("@@ -1,4 +1,5 @@ fn main()", Tint::Accent),
            ["@@ -1,4 +1,5 @@"]
        );
        assert_eq!(runs("+let x = 1;", Tint::Success), ["+let x = 1;"]);
        assert_eq!(runs("-let y = 2;", Tint::Error), ["-let y = 2;"]);
        assert_eq!(runs("+++ b/src/a.rs", Tint::Muted).len(), 1);
        assert_eq!(runs("diff --git a/a b/a", Tint::Muted).len(), 1);
        assert!(
            !tinted("-rw-r--r-- 1 me me 10 a.txt")
                || runs("-rw-r--r-- 1 me me 10 a.txt", Tint::Error).is_empty()
        );
        assert!(runs("- name: build", Tint::Error).is_empty());
        assert_eq!(runs("<<<<<<< HEAD", Tint::Error).len(), 1);
    }

    #[test]
    fn http_status_codes_in_request_logs() {
        assert_eq!(runs("GET /api/users 200 12ms", Tint::Success), ["200"]);
        assert_eq!(runs("POST /login 422", Tint::Warning), ["422"]);
        assert_eq!(
            runs("127.0.0.1 - \"GET /x HTTP/1.1\" 500 123", Tint::Error),
            ["500"]
        );
        assert_eq!(runs("GET /old 301", Tint::Accent), ["301"]);
        assert!(runs("took 200 items", Tint::Success).is_empty());
        assert!(runs("port 404 is open", Tint::Warning).is_empty());
        assert_eq!(runs("status: 503", Tint::Error), ["503"]);
    }

    #[test]
    fn stack_frames() {
        assert!(!runs("    at Object.<anonymous> (/app/x.js:10:5)", Tint::Muted).is_empty());
        assert_eq!(
            runs("    at Object.<anonymous> (/app/x.js:10:5)", Tint::Accent),
            ["/app/x.js:10:5"]
        );
        assert!(!runs("#0 /var/www/a.php(12): Foo->bar()", Tint::Muted).is_empty());
        assert_eq!(
            runs("#0 /var/www/a.php(12): Foo->bar()", Tint::Accent),
            ["/var/www/a.php(12)"]
        );
        assert!(!runs("  File \"app.py\", line 3, in run", Tint::Muted).is_empty());
        assert_eq!(
            runs("Traceback (most recent call last):", Tint::Error).len(),
            1
        );
        assert_eq!(runs("ValueError: bad value", Tint::Error).len(), 1);
        assert!(!runs("thread 'main' panicked at src/main.rs:2:5:", Tint::Error).is_empty());
        assert!(!runs("   0: std::rt::lang_start", Tint::Muted).is_empty());
    }

    #[test]
    fn tool_conventions() {
        // cargo test
        assert_eq!(runs("test tint::basic ... ok", Tint::Success), ["ok"]);
        assert_eq!(runs("test tint::basic ... FAILED", Tint::Error), ["FAILED"]);
        let line = "test result: ok. 3 passed; 0 failed; 0 ignored";
        assert_eq!(runs(line, Tint::Success), ["3 passed"].map(String::from));
        assert!(!runs(line, Tint::Muted).is_empty());
        assert_eq!(
            runs("test result: FAILED. 1 passed; 2 failed;", Tint::Error),
            ["FAILED", "2 failed"]
        );
        // vitest summary
        assert_eq!(
            runs(" Test Files  1 failed | 2 passed (3)", Tint::Error),
            ["1 failed"]
        );
        // phpunit
        assert_eq!(
            runs("Tests: 5, Assertions: 7, Failures: 1.", Tint::Error),
            ["Failures: 1"]
        );
        assert_eq!(runs("FAILURES!", Tint::Error).len(), 1);
        // composer
        assert_eq!(
            runs(
                "  - Installing laravel/framework (v11.0.0): Extracting archive",
                Tint::Success
            ),
            ["Installing"]
        );
        assert_eq!(
            runs("  - Removing foo/bar (1.0)", Tint::Error),
            ["Removing"]
        );
        assert!(!runs("Generating optimized autoload files", Tint::Muted).is_empty());
        // artisan
        assert_eq!(
            runs(
                "  2024_01_01_000000_create_users_table ........ 12ms DONE",
                Tint::Success
            ),
            ["DONE"]
        );
        assert_eq!(
            runs(
                "  2024_01_01_000000_create_users_table ........ 12ms DONE",
                Tint::Muted
            )
            .len(),
            2
        );
        // tsc
        assert_eq!(runs("Found 2 errors in 1 file.", Tint::Error), ["2 errors"]);
        assert_eq!(runs("Found 0 errors.", Tint::Success), ["0 errors"]);
        // pnpm
        assert_eq!(
            runs(" ERR_PNPM_NO_PKG_MANIFEST  No package.json", Tint::Error),
            ["ERR_PNPM_NO_PKG_MANIFEST"]
        );
    }

    #[test]
    fn multibyte_text_never_panics_and_keeps_alignment() {
        for line in [
            "日本語のエラー: ファイル",
            "ñandú error: ✓ ok",
            "✓✓✓ 12ms",
            "héllo/wörld.rs:3",
            "— ✗ —",
        ] {
            let mut out = Vec::new();
            classify(line, &mut out);
            assert_eq!(out.len(), line.len());
        }
    }

    #[test]
    fn typed_command_words_get_their_own_tints() {
        let line = "aws ssm start-session --target i-0042f --parameters '{\"host\":[\"x\"]}'";
        assert_eq!(command_runs(line, 0, Tint::Command), ["aws"]);
        assert_eq!(
            command_runs(line, 0, Tint::Subcommand),
            ["ssm", "start-session"]
        );
        assert_eq!(
            command_runs(line, 0, Tint::Flag),
            ["--target", "--parameters"]
        );
        assert_eq!(
            command_runs(line, 0, Tint::String),
            ["'{\"host\":[\"x\"]}'"]
        );
        // The id and the numbers keep the text colour.
        let mut out = Vec::new();
        classify_command(line, 0, true, &mut out);
        assert!(out[line.find("i-0042f").unwrap()].is_none());
    }

    #[test]
    fn only_the_command_after_the_prompt_is_read() {
        let row = "PS C:\\work> git commit -m \"fix bug\"";
        let from = row.find("git").unwrap();
        assert_eq!(command_runs(row, from, Tint::Command), ["git"]);
        assert_eq!(command_runs(row, from, Tint::Subcommand), ["commit"]);
        assert_eq!(command_runs(row, from, Tint::Flag), ["-m"]);
        assert_eq!(command_runs(row, from, Tint::String), ["\"fix bug\""]);
        let mut out = Vec::new();
        classify_command(row, from, true, &mut out);
        assert!(out[..from].iter().all(Option::is_none), "prompt untouched");
    }

    #[test]
    fn pipelines_redirections_and_assignments() {
        let line = "cargo build 2>&1 | grep -v warning";
        assert_eq!(command_runs(line, 0, Tint::Command), ["cargo", "grep"]);
        assert_eq!(command_runs(line, 0, Tint::Subcommand), ["build"]);
        assert_eq!(command_runs(line, 0, Tint::Flag), ["-v"]);
        assert!(command_runs(line, 0, Tint::Accent).is_empty());

        // An assignment is not the program; `.exe` and an unclosed quote are handled too.
        let line = "NODE_ENV=prod git.exe log --format='%h";
        assert_eq!(command_runs(line, 0, Tint::Command), ["git.exe"]);
        assert_eq!(command_runs(line, 0, Tint::Subcommand), ["log"]);
        assert_eq!(command_runs(line, 0, Tint::Flag), ["--format"]);
        assert_eq!(command_runs(line, 0, Tint::String), ["'%h"]);

        let line = "> out.txt";
        assert!(command_runs(line, 0, Tint::Command).is_empty());
    }

    #[test]
    fn subcommands_stop_at_the_first_flag_and_unknown_tools_have_none() {
        let line = "kubectl get pods -n prod";
        assert_eq!(command_runs(line, 0, Tint::Subcommand), ["get", "pods"]);
        assert_eq!(command_runs(line, 0, Tint::Flag), ["-n"]);

        let line = "mytool build --fast 42";
        assert_eq!(command_runs(line, 0, Tint::Command), ["mytool"]);
        assert!(command_runs(line, 0, Tint::Subcommand).is_empty());
        assert_eq!(command_runs(line, 0, Tint::Flag), ["--fast"]);

        // `docker compose up`: three words of subcommands.
        assert_eq!(
            command_runs("docker compose up -d", 0, Tint::Subcommand),
            ["compose", "up"]
        );
    }

    #[test]
    fn continuation_lines_have_no_program() {
        let line = "start-session --target x";
        let mut out = Vec::new();
        classify_command(line, 0, false, &mut out);
        assert_eq!(spans(line, &out, Tint::Flag), ["--target"]);
        assert!(spans(line, &out, Tint::Command).is_empty(), "no program");
        assert!(
            spans(line, &out, Tint::Subcommand).is_empty(),
            "no subcommand"
        );
    }

    #[test]
    fn npm_echo_lines_name_the_script() {
        assert_eq!(runs("> astro dev", Tint::Command), ["astro"]);
        assert_eq!(runs("> astro dev", Tint::Subcommand), ["dev"]);
        assert_eq!(runs("> app@1.0.0 start", Tint::Subcommand), ["start"]);
        // Not an echo: a number after the `>`.
        assert!(!tinted("> 1 + 2 = 3"));
    }

    #[test]
    fn output_rows_do_not_get_command_tints() {
        assert!(!tinted("aws ssm start-session --target x"));
        assert!(!tinted("git commit -m fix"));
    }

    #[test]
    fn multibyte_commands_and_out_of_range_starts_are_safe() {
        assert_eq!(command_runs("echo ñandú --x=é 'ü'", 0, Tint::Flag), ["--x"]);
        let mut out = Vec::new();
        classify_command("git", 10, true, &mut out);
        assert!(out.iter().all(Option::is_none));
        classify_command("", 0, true, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn classifying_a_large_buffer_is_fast() {
        let samples = [
            "error[E0308]: mismatched types",
            "  --> src/main.rs:4:5",
            "test result: ok. 3 passed; 0 failed; 0 ignored",
            "GET /api/users 200 12ms",
            "plain output without anything special in it at all",
            "    at Object.<anonymous> (/app/x.js:10:5)",
            "   INFO  Running migrations.",
            "\tmodified:   src/app.rs",
            "dist/assets/index-abc123.js   120.40 kB",
        ];
        let mut out = Vec::new();
        let start = std::time::Instant::now();
        let n = 100_000;
        for i in 0..n {
            classify(samples[i % samples.len()], &mut out);
        }
        let per_line = start.elapsed() / n as u32;
        // Generous bound for debug builds on a busy CI box: the point is "microseconds", not ms.
        assert!(
            per_line < std::time::Duration::from_micros(200),
            "{per_line:?} per line"
        );
    }
}
