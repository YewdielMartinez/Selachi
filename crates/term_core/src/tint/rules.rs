use super::helpers::*;
use super::{Classifier, ERRNO, METHODS, Tint};

impl<'a> Classifier<'a> {
    // ---- line level --------------------------------------------------------------------

    pub(super) fn line_rules(&mut self) {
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

    pub(super) fn token_rules(&mut self) {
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
    pub(super) fn command_rules(&mut self, from: usize, program: bool, echo: bool) {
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
