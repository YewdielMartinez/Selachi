//! Secret scanner (docs/ECOSISTEMA.md 5.13): gitleaks-like rules over text, a staged diff or the
//! whole staged index, with an allowlist (`.selachi/secrets-allow.toml`) and an inline escape
//! hatch (`selachi:allow-secret`).
//!
//! A [`Finding`] names the rule, the file, the line and column, and a masked fragment — never the
//! secret itself. The fingerprint is a stable, non-cryptographic hash of the rule and the secret
//! (FNV-1a 64), used only to recognise an allowed finding later.
//!
//! Nothing here logs a value, and the `Debug` output of a [`Finding`] carries only the masked
//! fragment.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::Regex;

/// File, relative to the project root, that lists allowed findings.
pub const ALLOW_PATH: &str = ".selachi/secrets-allow.toml";

/// Inline marker that hides the findings of the line it appears on.
pub const ALLOW_COMMENT: &str = "selachi:allow-secret";

/// One detected secret. The value is never stored; [`Finding::masked`] is a safe fragment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// Stable rule id (`aws-access-key`, `github-token`...).
    pub rule: &'static str,
    /// Human name in Spanish (shown in the UI).
    pub name: &'static str,
    /// File, relative to the project root and with forward slashes.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column of the secret (characters, not bytes).
    pub column: usize,
    /// Masked fragment: the beginning, an ellipsis and the end of the value.
    pub masked: String,
    /// Stable, non-cryptographic fingerprint of the rule and the value.
    pub fingerprint: String,
}

impl Finding {
    /// `archivo:línea · regla` for a compact list.
    pub fn label(&self) -> String {
        format!("{}:{} · {}", self.file, self.line, self.name)
    }
}

// ---------------------------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------------------------

struct Rule {
    id: &'static str,
    name: &'static str,
    re: Regex,
    /// 1-based capture group holding the secret value (`None` = the whole match).
    group: Option<usize>,
    /// Extra check on the value (entropy, placeholders, the key has a digit...).
    check: Option<fn(&str) -> bool>,
    /// Also usable on a single line (a diff hunk). The full PEM block is whole-text only; the
    /// BEGIN marker covers the per-line case.
    line: bool,
}

#[allow(clippy::expect_used)]
fn re(pattern: &str) -> Regex {
    // The patterns are literals of this file; a typo must show up in the tests.
    Regex::new(pattern).expect("valid secret regex")
}

fn rules() -> &'static [Rule] {
    static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
        vec![
            Rule {
                id: "private-key",
                name: "clave privada PEM",
                re: re(
                    r"-----BEGIN (?:[A-Z]+ )*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?-----END (?:[A-Z]+ )*PRIVATE KEY(?: BLOCK)?-----",
                ),
                group: None,
                check: None,
                line: false,
            },
            Rule {
                id: "private-key-begin",
                name: "clave privada PEM",
                re: re(r"-----BEGIN (?:[A-Z]+ )*PRIVATE KEY(?: BLOCK)?-----"),
                group: None,
                check: None,
                line: true,
            },
            Rule {
                id: "aws-access-key",
                name: "clave de AWS",
                re: re(r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b"),
                group: None,
                check: None,
                line: true,
            },
            Rule {
                id: "github-token",
                name: "token de GitHub",
                re: re(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})"),
                group: None,
                check: None,
                line: true,
            },
            Rule {
                id: "anthropic-key",
                name: "clave de Anthropic",
                re: re(r"\bsk-ant-[A-Za-z0-9_-]{16,}"),
                group: None,
                check: None,
                line: true,
            },
            Rule {
                id: "openai-key",
                name: "clave de OpenAI",
                re: re(r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}"),
                group: None,
                check: Some(openai_ok),
                line: true,
            },
            Rule {
                id: "stripe-key",
                name: "clave de Stripe",
                re: re(r"\b[sr]k_(?:live|test)_[A-Za-z0-9]{16,}"),
                group: None,
                check: None,
                line: true,
            },
            Rule {
                id: "slack-token",
                name: "token de Slack",
                re: re(r"\bxox[bpasr]-[A-Za-z0-9-]{10,}"),
                group: None,
                check: None,
                line: true,
            },
            Rule {
                id: "google-api-key",
                name: "clave de Google",
                re: re(r"\bAIza[A-Za-z0-9_-]{35}"),
                group: None,
                check: Some(google_end),
                line: true,
            },
            Rule {
                id: "jwt",
                name: "token JWT",
                re: re(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*"),
                group: None,
                check: None,
                line: true,
            },
            Rule {
                id: "url-credentials",
                name: "contraseña en URL",
                re: re(r"\b[A-Za-z][A-Za-z0-9+.-]*://[^\s/:@]+:([^\s/@]+)@"),
                group: Some(1),
                check: Some(not_placeholder),
                line: true,
            },
            Rule {
                id: "generic-secret",
                name: "secreto genérico",
                re: re(
                    r#"(?i)(?:api[_-]?key|secret|token|password|passwd|pwd|access[_-]?key|private[_-]?key|client[_-]?secret)\s*[:=]\s*["']([^"'\r\n]{8,})["']"#,
                ),
                group: Some(1),
                check: Some(generic_ok),
                line: true,
            },
            Rule {
                id: "generic-secret",
                name: "secreto genérico",
                re: re(
                    r"(?i)(?:api[_-]?key|secret|token|password|passwd|pwd|access[_-]?key|private[_-]?key|client[_-]?secret)\s*[:=]\s*([A-Za-z0-9_\-./+=]{12,})",
                ),
                group: Some(1),
                check: Some(generic_ok),
                line: true,
            },
        ]
    });
    &RULES
}

fn has_digit(value: &str) -> bool {
    value.bytes().any(|b| b.is_ascii_digit())
}

/// OpenAI keys always mix in digits; `sk-ant-` belongs to the Anthropic rule.
fn openai_ok(value: &str) -> bool {
    has_digit(value) && !value.starts_with("sk-ant-")
}

/// A Google key is not followed by more token characters (so base64 noise is ignored).
fn google_end(value: &str) -> bool {
    !value
        .chars()
        .next_back()
        .is_some_and(|c| c == '_' || c == '-')
}

fn not_placeholder(value: &str) -> bool {
    !looks_placeholder(value)
}

fn generic_ok(value: &str) -> bool {
    let value = value.trim();
    if value.len() < 12 || value.chars().any(char::is_whitespace) {
        return false;
    }
    !looks_placeholder(value) && entropy(value) >= 3.5
}

fn looks_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    const WORDS: &[&str] = &[
        "example",
        "sample",
        "dummy",
        "placeholder",
        "changeme",
        "cambiame",
        "your_",
        "your-",
        "yourkey",
        "xxxx",
        "redacted",
        "todo",
        "fake",
        "aqui",
        "aquí",
    ];
    if WORDS.iter().any(|w| lower.contains(w)) {
        return true;
    }
    if value.contains(['<', '>', '{', '}', '$', ' ']) {
        return true;
    }
    // A single repeated character (`aaaa...`) carries no secret.
    let mut chars = value.chars();
    chars.next().is_some_and(|first| chars.all(|c| c == first))
}

fn entropy(value: &str) -> f64 {
    let mut counts = [0usize; 256];
    let mut n = 0usize;
    for b in value.bytes() {
        counts[b as usize] += 1;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }
    let n = n as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

// ---------------------------------------------------------------------------------------------
// Text scanning
// ---------------------------------------------------------------------------------------------

/// Scans `text` (a message, an error, a file) with every rule. `file` is only a label.
pub fn scan_text(text: &str, file: &str) -> Vec<Finding> {
    scan_text_with(text, file, &Allowlist::default())
}

/// [`scan_text`] honouring an allowlist.
pub fn scan_text_with(text: &str, file: &str, allow: &Allowlist) -> Vec<Finding> {
    let mut out = scan_whole(text, file, None);
    out.retain(|f| !allow.allows(f));
    out
}

fn scan_whole(text: &str, file: &str, only_line: Option<usize>) -> Vec<Finding> {
    let mut hits: Vec<Hit> = Vec::new();
    for rule in rules() {
        if only_line.is_some() && !rule.line {
            continue;
        }
        for caps in rule.re.captures_iter(text) {
            let Some(m) = caps.get(0) else { continue };
            let (start, end) = (m.start(), m.end());
            let (sstart, send) = match rule.group {
                Some(g) => match caps.get(g) {
                    Some(v) => (v.start(), v.end()),
                    None => continue,
                },
                None => (start, end),
            };
            let secret = &text[sstart..send];
            if let Some(check) = rule.check
                && !check(secret)
            {
                continue;
            }
            hits.push(Hit {
                start,
                end,
                sstart,
                send,
                rule,
            });
        }
    }
    dedupe(text, file, hits, only_line)
}

/// Sorts by position (longest first at the same start), drops overlaps and builds the findings.
fn dedupe(text: &str, file: &str, mut hits: Vec<Hit>, only_line: Option<usize>) -> Vec<Finding> {
    hits.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let mut out = Vec::new();
    let mut last_end = 0usize;
    for hit in hits {
        if hit.start < last_end {
            continue;
        }
        last_end = hit.end;
        let (line, column) = line_col(text, hit.sstart);
        if let Some(n) = only_line
            && line != n
        {
            continue;
        }
        if line_has_marker(text, line) {
            continue;
        }
        let secret = &text[hit.sstart..hit.send];
        out.push(Finding {
            rule: hit.rule.id,
            name: hit.rule.name,
            file: file.to_string(),
            line,
            column,
            masked: mask(secret),
            fingerprint: fingerprint(hit.rule.id, secret),
        });
    }
    out
}

struct Hit {
    start: usize,
    end: usize,
    sstart: usize,
    send: usize,
    rule: &'static Rule,
}

fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let before = &text[..offset];
    let line = before.bytes().filter(|b| *b == b'\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let column = text[line_start..offset].chars().count() + 1;
    (line, column)
}

fn line_text(text: &str, line: usize) -> &str {
    text.split('\n').nth(line.saturating_sub(1)).unwrap_or("")
}

fn line_has_marker(text: &str, line: usize) -> bool {
    line_text(text, line).contains(ALLOW_COMMENT)
}

// ---------------------------------------------------------------------------------------------
// Masks and fingerprints
// ---------------------------------------------------------------------------------------------

fn mask(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 8 {
        return "•".repeat(chars.len().max(4));
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().rev().take(2).rev().collect();
    format!("{head}…{tail}")
}

/// FNV-1a 64 of `rule` + separator + `secret`. Stable across runs and processes; not
/// cryptographic (it is only an allowlist id).
fn fingerprint(rule: &str, secret: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in rule
        .bytes()
        .chain(std::iter::once(0x1f))
        .chain(secret.bytes())
    {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

// ---------------------------------------------------------------------------------------------
// Unified diff (added hunks only)
// ---------------------------------------------------------------------------------------------

/// Scans only the added lines of a unified diff (`git diff`), honouring `allow` and the inline
/// marker. File names come from the `+++` headers.
pub fn scan_diff(diff: &str, allow: &Allowlist) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    let mut file = String::new();
    let mut new_no = 0usize;
    for raw in diff.lines() {
        if let Some(path) = raw.strip_prefix("+++ ") {
            file = clean_diff_path(path);
            continue;
        }
        if raw.starts_with("--- ") || raw.starts_with("diff --git ") {
            continue;
        }
        if let Some(start) = parse_hunk_new_start(raw) {
            new_no = start;
            continue;
        }
        if raw.starts_with("@@") {
            continue;
        }
        if let Some(body) = raw.strip_prefix('+') {
            for f in scan_one_line(body, &file, new_no) {
                if !allow.allows(&f) {
                    out.push(f);
                }
            }
            new_no += 1;
        } else if raw.starts_with('-') {
            // A removed line has no new-side number.
        } else {
            new_no += 1;
        }
    }
    out
}

/// Scans one line (an added diff line) with the per-line rules.
pub fn scan_line(text: &str, file: &str, line: usize) -> Vec<Finding> {
    scan_one_line(text, file, line)
}

fn scan_one_line(text: &str, file: &str, line: usize) -> Vec<Finding> {
    let owned = text.to_string();
    let mut out = scan_whole(&owned, file, Some(1));
    for f in &mut out {
        f.line = line;
    }
    out
}

fn clean_diff_path(path: &str) -> String {
    let path = path.split('\t').next().unwrap_or(path).trim();
    let path = path
        .strip_prefix("b/")
        .or_else(|| path.strip_prefix("a/"))
        .unwrap_or(path);
    path.trim_matches('"').replace('\\', "/")
}

fn parse_hunk_new_start(line: &str) -> Option<usize> {
    let rest = line.strip_prefix("@@ ")?;
    let (_, rest) = rest.split_once(" +")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs `git diff --cached` and scans only its added lines, honouring the project allowlist.
pub fn scan_staged(root: &Path) -> io::Result<Vec<Finding>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .args([
            "diff",
            "--cached",
            "--no-color",
            "--no-ext-diff",
            "--unified=0",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let diff = String::from_utf8_lossy(&out.stdout);
    let allow = Allowlist::load(root);
    Ok(scan_diff(&diff, &allow))
}

// ---------------------------------------------------------------------------------------------
// Allowlist
// ---------------------------------------------------------------------------------------------

/// One entry of `.selachi/secrets-allow.toml`. Every present field must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AllowEntry {
    pub path: Option<String>,
    pub rule: Option<String>,
    pub fingerprint: Option<String>,
}

impl AllowEntry {
    /// The entry that allows exactly `finding`.
    pub fn for_finding(finding: &Finding) -> Self {
        Self {
            path: Some(finding.file.clone()),
            rule: Some(finding.rule.to_string()),
            fingerprint: Some(finding.fingerprint.clone()),
        }
    }

    fn empty(&self) -> bool {
        self.path.is_none() && self.rule.is_none() && self.fingerprint.is_none()
    }

    fn matches(&self, finding: &Finding) -> bool {
        if self.empty() {
            return false;
        }
        if let Some(path) = &self.path
            && !path_matches(path, &finding.file)
        {
            return false;
        }
        if let Some(rule) = &self.rule
            && rule != finding.rule
        {
            return false;
        }
        if let Some(fp) = &self.fingerprint
            && fp != &finding.fingerprint
        {
            return false;
        }
        true
    }
}

/// The allowlist of a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowlist {
    pub entries: Vec<AllowEntry>,
}

impl Allowlist {
    /// Reads `.selachi/secrets-allow.toml` under `root` (a missing file is an empty list).
    pub fn load(root: &Path) -> Self {
        let text = std::fs::read_to_string(root.join(ALLOW_PATH)).unwrap_or_default();
        Self::from_toml(&text)
    }

    /// Parses the TOML (an unreadable file yields an empty list).
    pub fn from_toml(text: &str) -> Self {
        let Ok(value) = text.parse::<toml::Value>() else {
            return Self::default();
        };
        let Some(rows) = value.get("allow").and_then(toml::Value::as_array) else {
            return Self::default();
        };
        let field = |row: &toml::Value, name: &str| {
            row.get(name)
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        };
        Self {
            entries: rows
                .iter()
                .map(|row| AllowEntry {
                    path: field(row, "path"),
                    rule: field(row, "rule"),
                    fingerprint: field(row, "fingerprint"),
                })
                .collect(),
        }
    }

    /// Whether some entry allows `finding`.
    pub fn allows(&self, finding: &Finding) -> bool {
        self.entries.iter().any(|e| e.matches(finding))
    }

    /// Appends a specific entry for `finding` (idempotent). Returns whether it was written.
    pub fn append_finding(&self, root: &Path, finding: &Finding) -> io::Result<bool> {
        if self.allows(finding) {
            return Ok(false);
        }
        let path = root.join(ALLOW_PATH);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str("[[allow]]\n");
        text.push_str(&format!("path = {}\n", quote(&finding.file)));
        text.push_str(&format!("rule = {}\n", quote(finding.rule)));
        text.push_str(&format!("fingerprint = {}\n", quote(&finding.fingerprint)));
        std::fs::write(&path, text)?;
        Ok(true)
    }
}

/// Allows `finding` in the project rooted at `root`. Returns whether the file changed.
pub fn allow_finding(root: &Path, finding: &Finding) -> io::Result<bool> {
    Allowlist::load(root).append_finding(root, finding)
}

fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn normalize_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    path.trim_start_matches('/').to_string()
}

fn path_matches(pattern: &str, path: &str) -> bool {
    let pattern = normalize_path(pattern);
    let path = normalize_path(path);
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('*') && !pattern.contains('?') {
        return path == pattern || path.ends_with(&format!("/{pattern}"));
    }
    wildcard(pattern.as_bytes(), path.as_bytes())
}

/// `*` matches any run of characters (including `/`); `?` matches one.
fn wildcard(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            mark = t;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// `~/.selachi`-free helper for callers that already have the project root.
pub fn allow_path(root: &Path) -> PathBuf {
    root.join(ALLOW_PATH)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every literal below is a made-up value that only matches the shape of the rule. None is a
    // real credential, and none has ever been used.
    const AWS_FAKE: &str = "AKIAIOSFODNN7EXAMPLE";
    const GITHUB_FAKE: &str = "ghp_0123456789abcdefghijABCDEFGHIJ012345";
    const GITHUB_PAT_FAKE: &str = "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWX";
    const OPENAI_FAKE: &str = "sk-proj-AbCdEf0123456789AbCdEf0123456789";
    const ANTHROPIC_FAKE: &str = "sk-ant-api03-AbCdEf0123456789";
    const STRIPE_FAKE: &str = "sk_live_0123456789abcdefABCDEFGH";
    const SLACK_FAKE: &str = "xoxb-123456789012-abcdefghijkl";
    const GOOGLE_FAKE: &str = "AIzaAbCdEf0123456789AbCdEf0123456789ABC";
    const JWT_FAKE: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
    const GENERIC_FAKE: &str = "Zx9Qw2Er7Ty4Ui6Op1As";

    fn ids(text: &str) -> Vec<&'static str> {
        scan_text(text, "test.txt")
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    #[test]
    fn each_rule_finds_its_example() {
        let cases = [
            (AWS_FAKE, "aws-access-key"),
            (GITHUB_FAKE, "github-token"),
            (GITHUB_PAT_FAKE, "github-token"),
            (OPENAI_FAKE, "openai-key"),
            (ANTHROPIC_FAKE, "anthropic-key"),
            (STRIPE_FAKE, "stripe-key"),
            (SLACK_FAKE, "slack-token"),
            (GOOGLE_FAKE, "google-api-key"),
            (JWT_FAKE, "jwt"),
            (
                "postgres://usuario:contraseña-falsa-123@localhost:5432/db",
                "url-credentials",
            ),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIE-falsa\n-----END RSA PRIVATE KEY-----",
                "private-key",
            ),
            ("-----BEGIN OPENSSH PRIVATE KEY-----", "private-key-begin"),
            (&format!("api_key = \"{GENERIC_FAKE}\""), "generic-secret"),
        ];
        for (text, rule) in cases {
            let found = ids(text);
            assert!(
                found.contains(&rule),
                "rule {rule} not in {found:?} for {text:?}"
            );
        }
    }

    #[test]
    fn each_rule_ignores_a_look_alike() {
        let negatives = [
            ("AKIA1234", "aws-access-key"),
            ("ghp_short", "github-token"),
            ("github_pat_short", "github-token"),
            ("sk-no-digits-here", "openai-key"),
            ("sk-ant-", "anthropic-key"),
            ("sk_live_short", "stripe-key"),
            ("xoxz-123456789012", "slack-token"),
            ("AIzaShort", "google-api-key"),
            ("eyJhbGciOiJIUzI1NiJ9", "jwt"),
            ("https://usuario@example.com", "url-credentials"),
            ("api_key = \"cambiame\"", "generic-secret"),
            ("api_key = \"short\"", "generic-secret"),
        ];
        for (text, rule) in negatives {
            let found = ids(text);
            assert!(
                !found.contains(&rule),
                "rule {rule} wrongly matched {text:?}: {found:?}"
            );
        }
    }

    #[test]
    fn findings_carry_line_column_and_a_masked_fragment() {
        let text = "linea\n  token: AKIAIOSFODNN7EXAMPLE\n";
        let f = scan_text(text, "src/config.rs")
            .into_iter()
            .find(|f| f.rule == "aws-access-key")
            .unwrap();
        assert_eq!(f.file, "src/config.rs");
        assert_eq!(f.line, 2);
        assert_eq!(f.column, 10);
        assert!(!f.masked.contains("IOSFODNN7"));
        assert_eq!(f.fingerprint.len(), 16);
    }

    #[test]
    fn inline_marker_hides_only_its_line() {
        let text = format!("ok = \"{AWS_FAKE}\" # {ALLOW_COMMENT}\nbad = \"{AWS_FAKE}\"\n");
        let found = scan_text(&text, "a.txt");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 2);
    }

    #[test]
    fn scan_diff_only_looks_at_added_lines() {
        let diff = format!(
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +1,2 @@\n+port = 5432\n+key = \"{AWS_FAKE}\"\n@@ -9 +9 @@\n-old = \"{GITHUB_FAKE}\"\n+new = \"safe\"\n"
        );
        let found = scan_diff(&diff, &Allowlist::default());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].rule, "aws-access-key");
        assert_eq!(found[0].file, "x");
        assert_eq!(found[0].line, 2);

        let removed_only = format!("--- a/x\n+++ b/x\n@@ -3 +0,0 @@\n-key = \"{AWS_FAKE}\"\n");
        assert!(scan_diff(&removed_only, &Allowlist::default()).is_empty());
    }

    #[test]
    fn allowlist_matches_by_path_rule_and_fingerprint() {
        let f = scan_text(AWS_FAKE, "src/lib.rs").remove(0);
        let toml = format!(
            "[[allow]]\npath = \"src/*.rs\"\nrule = \"aws-access-key\"\nfingerprint = \"{}\"\n",
            f.fingerprint
        );
        let allow = Allowlist::from_toml(&toml);
        assert!(allow.allows(&f));
        assert!(!allow.allows(&Finding {
            fingerprint: "0000000000000000".into(),
            ..f.clone()
        }));
        assert!(!allow.allows(&Finding {
            file: "other.txt".into(),
            ..f
        }));
    }

    #[test]
    fn appending_a_finding_writes_the_allowlist_once() {
        let dir = tempfile::tempdir().unwrap();
        let f = scan_text(AWS_FAKE, "src/lib.rs").remove(0);
        assert!(allow_finding(dir.path(), &f).unwrap());
        assert!(!allow_finding(dir.path(), &f).unwrap());
        let loaded = Allowlist::load(dir.path());
        assert!(loaded.allows(&f));
        let text = std::fs::read_to_string(dir.path().join(ALLOW_PATH)).unwrap();
        assert_eq!(text.matches("[[allow]]").count(), 1);
    }

    #[test]
    fn allowlist_ignores_a_broken_file() {
        let allow = Allowlist::from_toml("this is not toml = [");
        assert!(allow.entries.is_empty());
        assert!(!allow.allows(&scan_text(AWS_FAKE, "a.txt").remove(0)));
    }

    #[test]
    fn wildcard_paths_match_forward_slashes() {
        assert!(path_matches("src/**/*.rs", "src/a/b/lib.rs"));
        assert!(path_matches("*.env", "config/.env"));
        assert!(!path_matches("src/*.rs", "tests/a.rs"));
    }
}
