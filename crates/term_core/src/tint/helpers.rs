use super::{KNOWN_EXT, Tint};

/// The tint of a leading keyword token, if it is one (and strong enough to be believed).
pub(super) fn lead_tint(tok: &str) -> Option<Tint> {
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
pub(super) fn is_prefix_token(tok: &str) -> bool {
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
pub(super) fn core_of(tok: &str) -> (usize, usize) {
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

pub(super) fn core_str(tok: &str) -> &str {
    let (a, b) = core_of(tok);
    &tok[a..b]
}

/// The next word of a command line at or after byte `i`, as `(start, end)`. A quoted part stays
/// inside its word (`--parameters='{"a": 1}'` is one word); an unclosed quote runs to the end.
pub(super) fn word_at(text: &str, mut i: usize) -> Option<(usize, usize)> {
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
pub(super) fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.as_bytes()[0].is_ascii_digit()
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}

/// `C:\tools\aws.exe` -> `aws`.
pub(super) fn program_name(word: &str) -> &str {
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
pub(super) fn subcommand_slots(program: &str) -> usize {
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
pub(super) fn is_subcommand_word(word: &str) -> bool {
    word.len() <= 32
        && word.bytes().next().is_some_and(|c| c.is_ascii_alphabetic())
        && word
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// `astro`, `app@1.0.0`, `@scope/pkg`: the name in an npm echo line.
pub(super) fn is_package(word: &str) -> bool {
    word.bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'@')
        && word
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_@./".contains(&c))
}

pub(super) fn is_url(core: &str) -> bool {
    [
        "http://", "https://", "ftp://", "file://", "ws://", "wss://",
    ]
    .iter()
    .any(|p| core.len() > p.len() && core.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes()))
}

pub(super) fn is_number(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().next().is_some_and(|c| c.is_ascii_digit())
        && s.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        && s.matches('.').count() <= 1
}

pub(super) fn is_ts_code(core: &str) -> bool {
    core.len() >= 6
        && core.len() <= 7
        && core.starts_with("TS")
        && core[2..].bytes().all(|c| c.is_ascii_digit())
}

/// `ms`/`s`/`m`/`h` suffixed numbers, also compound (`1m23s`).
pub(super) fn is_duration(s: &str) -> bool {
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
pub(super) fn is_clock(s: &str) -> bool {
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
pub(super) fn is_size(s: &str) -> bool {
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
pub(super) fn count_word(num: &str, word: &str) -> Option<Tint> {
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

pub(super) fn http_status(core: &str) -> Option<Tint> {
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
pub(super) fn is_path(core: &str) -> bool {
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
