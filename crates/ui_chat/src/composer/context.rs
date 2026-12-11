//! The ambient `@` mentions (`@git`, `@terminal`, `@error`, `@web`) and the instruction-file
//! ("rules") discovery shown by the composer.
//!
//! Everything here is pure or explicitly backgrounded: the git log / web fetch / terminal snapshot
//! reads happen away from the render, and the composer only keeps what was already loaded. The
//! expansion itself ([`resolve`]) is blocking (git CLI, HTTP) and runs on the background executor.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use git_svc::Commit;
use term_core::BlockSnapshot;

/// Most bytes of a git payload (the diff or `git show` text) sent to the agent.
pub const GIT_MAX_BYTES: usize = 40 * 1024;
/// Most bytes of terminal output sent to the agent.
pub const TERMINAL_MAX_BYTES: usize = 20 * 1024;
/// Most bytes of a fetched web page (after stripping it to text) sent to the agent.
pub const WEB_MAX_BYTES: usize = 30 * 1024;
/// How many recent commits the `@git` submenu lists.
const RECENT_COMMITS: usize = 8;

// ---------------------------------------------------------------------------------------------
// Mention parsing
// ---------------------------------------------------------------------------------------------

/// Which ambient context an `@` token asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AmbientKind {
    /// Uncommitted changes (staged + unstaged diff against HEAD).
    GitDiff,
    /// The last commit (`git show HEAD`).
    GitLast,
    /// A specific commit, by short or full hash.
    GitCommit(String),
    /// Output of the last finished command block.
    Terminal,
    /// The last failed command block.
    Error,
    /// A web page, by URL.
    Web(String),
}

/// One `@...` ambient token found in the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbientMention {
    /// Byte range of the whole token, `@` included.
    pub range: Range<usize>,
    pub kind: AmbientKind,
}

fn is_hex_rev(s: &str) -> bool {
    (4..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Classifies the token that follows an `@` (without the `@`). `None` for anything else.
fn classify(token: &str) -> Option<AmbientKind> {
    match token {
        "terminal" => Some(AmbientKind::Terminal),
        "error" => Some(AmbientKind::Error),
        "git" => Some(AmbientKind::GitDiff),
        _ => {
            if let Some(rest) = token.strip_prefix("git:") {
                return match rest {
                    "diff" | "uncommitted" | "cambios" => Some(AmbientKind::GitDiff),
                    "last" | "ultimo" | "último" => Some(AmbientKind::GitLast),
                    rev if is_hex_rev(rev) => Some(AmbientKind::GitCommit(rev.to_string())),
                    _ => None,
                };
            }
            let rest = token.strip_prefix("web:")?;
            if rest.trim().is_empty() {
                return None;
            }
            Some(AmbientKind::Web(rest.to_string()))
        }
    }
}

/// Every ambient mention in `text`, in byte order.
pub fn parse_ambient(text: &str) -> Vec<AmbientMention> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'@' {
            i += 1;
            continue;
        }
        let starts_word = text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || c == '(');
        if !starts_word {
            i += 1;
            continue;
        }
        let after = i + 1;
        let len = text[after..]
            .find(char::is_whitespace)
            .unwrap_or(text.len() - after);
        let token = &text[after..after + len];
        if let Some(kind) = classify(token) {
            out.push(AmbientMention {
                range: i..after + len,
                kind,
            });
        }
        i = after + len;
    }
    out
}

/// Whether `text` contains at least one ambient mention (cheap gate before spawning a task).
pub fn has_ambient(text: &str) -> bool {
    !parse_ambient(text).is_empty()
}

// ---------------------------------------------------------------------------------------------
// Payload building (pure)
// ---------------------------------------------------------------------------------------------

fn char_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Truncates `text` to `max` bytes on a char boundary, appending a note of what was cut.
pub fn truncate_with_note(text: &str, max: usize, what: &str) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let cut = char_boundary(text, max);
    let mut out = String::with_capacity(cut + 64);
    out.push_str(&text[..cut]);
    out.push_str(&format!(
        "\n… (recortado a {} KB de {what})",
        max / 1024
    ));
    out
}

/// A fence-safe variant: if `text` contains ``` it is left as is (the backticks inside a longer
/// fence are fine), so this mainly guards against a language tag with spaces.
fn fence(lang: &str, body: &str) -> String {
    format!("```{lang}\n{}\n```", body.trim_end())
}

/// The expansion of a git payload: a fenced `diff` block, truncated.
pub fn git_payload(raw: &str) -> String {
    let raw = if raw.trim().is_empty() {
        "(sin cambios)"
    } else {
        raw
    };
    fence("diff", &truncate_with_note(raw, GIT_MAX_BYTES, "git"))
}

/// The expansion of terminal output: the command line, the exit code and a fenced text block.
pub fn terminal_payload(snapshot: &BlockSnapshot) -> String {
    let cmd = snapshot
        .command
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .unwrap_or("(comando desconocido)");
    let code = match snapshot.exit_code {
        Some(c) => format!("exit {c}"),
        None => "sin código de salida".to_string(),
    };
    let body = truncate_with_note(&snapshot.output, TERMINAL_MAX_BYTES, "la salida");
    format!("Último comando: `{cmd}` ({code})\n\n{}", fence("text", &body))
}

/// The expansion of the last failed block: like [`terminal_payload`] with an "error" header.
pub fn error_payload(snapshot: &BlockSnapshot) -> String {
    let cmd = snapshot
        .command
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .unwrap_or("(comando desconocido)");
    let code = snapshot
        .exit_code
        .map(|c| format!("exit {c}"))
        .unwrap_or_else(|| "sin código de salida".to_string());
    let body = truncate_with_note(&snapshot.output, TERMINAL_MAX_BYTES, "la salida");
    format!("Último error: `{cmd}` ({code})\n\n{}", fence("text", &body))
}

/// Strips HTML to readable text: drops `<script>`/`<style>` contents, removes tags, decodes the
/// common entities and collapses runs of blank lines/spaces. Good enough for a page summary.
pub fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut skip_until: Option<&[u8]> = None;
    while i < bytes.len() {
        if let Some(close) = skip_until {
            match lower[i..].find(std::str::from_utf8(close).unwrap_or("")) {
                Some(rel) => {
                    i += rel + close.len();
                    skip_until = None;
                }
                None => break,
            }
            continue;
        }
        if bytes[i] == b'<' {
            let rest = &lower[i + 1..];
            if rest.starts_with("script") {
                skip_until = Some(b"</script>");
                i += 1;
                continue;
            }
            if rest.starts_with("style") {
                skip_until = Some(b"</style>");
                i += 1;
                continue;
            }
            // Comment or tag: skip to the closing `>`.
            if let Some(rel) = html[i..].find('>') {
                // A tag boundary is a good place for a space so words do not run together.
                if !out.ends_with(' ') && !out.ends_with('\n') {
                    out.push(' ');
                }
                i += rel + 1;
                continue;
            }
            break;
        }
        // Copy one UTF-8 scalar.
        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    decode_entities(&out)
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let semi = tail
            .char_indices()
            .take(12)
            .find(|(_, c)| *c == ';')
            .map(|(i, _)| i);
        let (decoded, consumed) = match semi {
            Some(semi) => {
                let entity = &tail[1..semi];
                let d = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" | "#39" => Some('\''),
                    "nbsp" => Some(' '),
                    _ => entity
                        .strip_prefix('#')
                        .and_then(|n| n.parse::<u32>().ok())
                        .and_then(char::from_u32),
                };
                (d, semi + 1)
            }
            None => (None, 0),
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                rest = &tail[consumed..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    collapse_ws(&out)
}

/// Collapses runs of spaces and more than one blank line (HTML → readable prose).
fn collapse_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    let mut blank_lines = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blank_lines += 1;
            continue;
        }
        if blank_lines > 0 {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            blank_lines = 0;
            prev_space = false;
        } else if !out.is_empty() {
            out.push('\n');
            prev_space = false;
        }
        for word in trimmed.split_whitespace() {
            if prev_space {
                out.push(' ');
            }
            out.push_str(word);
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// The expansion of a web page: the source URL and the readable text, fenced and truncated.
pub fn web_payload(url: &str, body: &str, is_html: bool) -> String {
    let text = if is_html || looks_like_html(body) {
        strip_html(body)
    } else {
        body.trim().to_string()
    };
    let text = if text.is_empty() {
        "(la página no tenía texto legible)".to_string()
    } else {
        text
    };
    let text = truncate_with_note(&text, WEB_MAX_BYTES, "la página");
    format!("Fuente: {url}\n\n{}", fence("text", &text))
}

fn looks_like_html(body: &str) -> bool {
    let head = body.trim_start().to_ascii_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("<body")
}

// ---------------------------------------------------------------------------------------------
// Resolution (blocking: git CLI + HTTP)
// ---------------------------------------------------------------------------------------------

/// Applies the replacements to `text` (right to left so earlier ranges stay valid).
fn apply_replacements(text: &str, mut repl: Vec<(Range<usize>, String)>) -> String {
    repl.sort_by_key(|(r, _)| r.start);
    let mut out = text.to_string();
    for (range, value) in repl.into_iter().rev() {
        if range.end <= out.len() {
            out.replace_range(range, &value);
        }
    }
    out
}

/// Resolves every ambient mention with the injected sources. Returns the rewritten text and a
/// hint per mention that could not be expanded (the token is kept, or just the URL for `@web`).
///
/// The closures receive the raw material and this function wraps it (fences, truncation), so tests
/// can inject fakes:
/// - `git(kind)` → the raw `git` text (`diff` or `show`),
/// - `web(url)` → `(body, is_html)`,
/// - `finished()` → the last finished block,
/// - `failed()` → the last failed block.
pub fn resolve_with(
    text: &str,
    git: impl Fn(&AmbientKind) -> Result<String, String>,
    web: impl Fn(&str) -> Result<(String, bool), String>,
    finished: impl Fn() -> Option<BlockSnapshot>,
    failed: impl Fn() -> Option<BlockSnapshot>,
) -> (String, Vec<String>) {
    let mut hints = Vec::new();
    let mut repl = Vec::new();
    for mention in parse_ambient(text) {
        let value = match &mention.kind {
            AmbientKind::GitDiff | AmbientKind::GitLast | AmbientKind::GitCommit(_) => {
                match git(&mention.kind) {
                    Ok(raw) => git_payload(&raw),
                    Err(e) => {
                        hints.push(format!("No se pudo leer de git: {e}"));
                        text[mention.range.clone()].to_string()
                    }
                }
            }
            AmbientKind::Terminal => match finished() {
                Some(snap) if !snap.is_empty() => terminal_payload(&snap),
                _ => {
                    hints.push(
                        "No hay ningún comando terminado en la terminal para `@terminal`."
                            .to_string(),
                    );
                    text[mention.range.clone()].to_string()
                }
            },
            AmbientKind::Error => match failed() {
                Some(snap) if !snap.is_empty() => error_payload(&snap),
                _ => {
                    hints.push(
                        "No hay ningún comando fallido reciente para `@error`.".to_string(),
                    );
                    text[mention.range.clone()].to_string()
                }
            },
            AmbientKind::Web(url) => match web(url) {
                Ok((body, is_html)) => web_payload(url, &body, is_html),
                Err(e) => {
                    hints.push(format!("No se pudo abrir {url}: {e}"));
                    // The brief asks for "the URL only" when the fetch fails.
                    url.clone()
                }
            },
        };
        repl.push((mention.range.clone(), value));
    }
    (apply_replacements(text, repl), hints)
}

/// Resolves the mentions with the real sources (git CLI, HTTP, the process' last blocks). Blocking.
pub fn resolve(text: &str, root: Option<&Path>) -> (String, Vec<String>) {
    resolve_with(
        text,
        |kind| git_lookup(root, kind),
        |url| fetch_url(url).map(|body| (body, true)),
        term_core::last_finished_block,
        term_core::last_failed_block,
    )
}

/// Runs the matching `git` command for `kind` under `root`.
fn git_lookup(root: Option<&Path>, kind: &AmbientKind) -> Result<String, String> {
    let root = root.ok_or_else(|| "el chat no tiene carpeta de proyecto".to_string())?;
    let repo = git_svc::Repo::discover(root)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "este proyecto no es un repositorio git".to_string())?;
    match kind {
        AmbientKind::GitDiff => repo.diff_head().map_err(|e| e.to_string()),
        AmbientKind::GitLast => repo.commit_show("HEAD").map_err(|e| e.to_string()),
        AmbientKind::GitCommit(rev) if is_hex_rev(rev) => {
            repo.commit_show(rev).map_err(|e| e.to_string())
        }
        _ => Err("commit no válido".to_string()),
    }
}

const WEB_MAX_BODY: u64 = 2 * 1024 * 1024;

/// Fetches `url` (GET, capped body, short timeouts). Blocking: background only.
pub fn fetch_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("la URL debe empezar por http:// o https://".to_string());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(false)
        .http_status_as_error(false)
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .max_redirects(8)
        .user_agent(concat!("Selachi-chat/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    if !(200..400).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(WEB_MAX_BODY)
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

// ---------------------------------------------------------------------------------------------
// `@` popup items
// ---------------------------------------------------------------------------------------------

/// The four ambient kinds offered at the top of an empty `@` popup.
pub fn base_items() -> Vec<String> {
    ["ctx:git", "ctx:terminal", "ctx:error", "ctx:web"]
        .map(String::from)
        .to_vec()
}

/// The `@git` submenu: the two fixed entries plus the recent commits as `git:<short>`.
pub fn git_items(log: &[Commit]) -> Vec<String> {
    let mut out = vec!["git:diff".to_string(), "git:last".to_string()];
    out.extend(
        log.iter()
            .take(RECENT_COMMITS)
            .map(|c| format!("git:{}", c.short_hash)),
    );
    out
}

/// What the `@` popup lists for the typed query besides files: the ambient entries.
pub fn mention_items(query: &str, log: Option<&[Commit]>) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return base_items();
    }
    if q.starts_with("http://") || q.starts_with("https://") {
        return vec![format!("web:{query}")];
    }
    if q.starts_with("git:") {
        return Vec::new();
    }
    if q.starts_with("web:") {
        return Vec::new();
    }
    if q.starts_with("git") {
        return git_items(log.unwrap_or(&[]));
    }
    let keyword = |word: &str| q == word || (q.len() >= 3 && word.starts_with(&q));
    if keyword("terminal") {
        return vec!["ctx:terminal".to_string()];
    }
    if keyword("error") {
        return vec!["ctx:error".to_string()];
    }
    if q.starts_with("web") {
        return vec!["ctx:web".to_string()];
    }
    Vec::new()
}

// ---------------------------------------------------------------------------------------------
// Git log cache (the `@git` submenu never runs git on a render)
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct GitLogCache {
    loading: HashSet<PathBuf>,
    log: HashMap<PathBuf, Arc<Vec<Commit>>>,
}

static GIT_LOG: OnceLock<Mutex<GitLogCache>> = OnceLock::new();

fn git_cache() -> &'static Mutex<GitLogCache> {
    GIT_LOG.get_or_init(|| Mutex::new(GitLogCache::default()))
}

/// The recent commits already loaded for `root`.
pub fn git_log_for(root: &Path) -> Option<Arc<Vec<Commit>>> {
    let guard = git_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.log.get(root).cloned()
}

/// Claims the background load of `root`'s recent commits. `false` if cached or already running.
pub fn begin_git_log(root: &Path) -> bool {
    let mut guard = git_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.loading.contains(root) || guard.log.contains_key(root) {
        return false;
    }
    guard.loading.insert(root.to_path_buf());
    true
}

/// Stores a finished load (the background task calls it before notifying).
pub fn store_git_log(root: &Path, log: Vec<Commit>) {
    let mut guard = git_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.loading.remove(root);
    guard.log.insert(root.to_path_buf(), Arc::new(log));
}

/// Reads the recent commits of `root` (blocking: background only; empty when not a repo).
pub fn scan_git_log(root: &Path) -> Vec<Commit> {
    git_svc::Repo::discover(root)
        .ok()
        .flatten()
        .and_then(|repo| repo.recent_commits(RECENT_COMMITS).ok())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Rules (instruction files) discovery + cache
// ---------------------------------------------------------------------------------------------

/// Where an instruction file lives: in the project or in the user's home.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleScope {
    Project,
    User,
}

/// One instruction file that applies to the current project/agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleFile {
    pub path: PathBuf,
    /// Path as shown in the popover (`CLAUDE.md`, `.cursor/rules/rust.mdc`, `~/.claude/CLAUDE.md`).
    pub label: String,
    pub scope: RuleScope,
}

impl RuleFile {
    /// The scope badge of the popover row.
    pub fn scope_label(&self) -> &'static str {
        match self.scope {
            RuleScope::Project => "Proyecto",
            RuleScope::User => "Usuario",
        }
    }
}

fn push_if_file(out: &mut Vec<RuleFile>, path: PathBuf, label: String, scope: RuleScope) {
    if path.is_file() && !out.iter().any(|r| r.path == path) {
        out.push(RuleFile { path, label, scope });
    }
}

/// The instruction files that exist for `root` (and the user's `~/.claude/CLAUDE.md`). Order:
/// project `CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `.github/copilot-instructions.md`,
/// `.cursor/rules/*`, then the user's `CLAUDE.md`.
pub fn discover_rules(root: Option<&Path>, home: Option<&Path>) -> Vec<RuleFile> {
    let mut out = Vec::new();
    if let Some(root) = root {
        for name in ["CLAUDE.md", "AGENTS.md", "GEMINI.md"] {
            push_if_file(
                &mut out,
                root.join(name),
                name.to_string(),
                RuleScope::Project,
            );
        }
        push_if_file(
            &mut out,
            root.join(".github").join("copilot-instructions.md"),
            ".github/copilot-instructions.md".to_string(),
            RuleScope::Project,
        );
        let cursor = root.join(".cursor").join("rules");
        if let Ok(read) = std::fs::read_dir(&cursor) {
            let mut files: Vec<PathBuf> = read
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            files.sort();
            for path in files {
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                push_if_file(
                    &mut out,
                    path,
                    format!(".cursor/rules/{name}"),
                    RuleScope::Project,
                );
            }
        }
    }
    if let Some(home) = home {
        push_if_file(
            &mut out,
            home.join(".claude").join("CLAUDE.md"),
            "~/.claude/CLAUDE.md".to_string(),
            RuleScope::User,
        );
    }
    out
}

#[derive(Default)]
struct RulesCache {
    loading: HashSet<PathBuf>,
    rules: HashMap<PathBuf, Arc<Vec<RuleFile>>>,
}

static RULES: OnceLock<Mutex<RulesCache>> = OnceLock::new();

fn rules_cache() -> &'static Mutex<RulesCache> {
    RULES.get_or_init(|| Mutex::new(RulesCache::default()))
}

/// The rules already scanned for `root`.
pub fn rules_for(root: &Path) -> Option<Arc<Vec<RuleFile>>> {
    let guard = rules_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.rules.get(root).cloned()
}

/// Claims the background scan of `root` (once; `false` if cached or running).
pub fn begin_rules_scan(root: &Path) -> bool {
    let mut guard = rules_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.loading.contains(root) || guard.rules.contains_key(root) {
        return false;
    }
    guard.loading.insert(root.to_path_buf());
    true
}

/// Stores a finished scan.
pub fn store_rules(root: &Path, rules: Vec<RuleFile>) {
    let mut guard = rules_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.loading.remove(root);
    guard.rules.insert(root.to_path_buf(), Arc::new(rules));
}

/// Scans the rules of `root` using the real home folder (blocking: background only).
pub fn scan_rules(root: &Path) -> Vec<RuleFile> {
    discover_rules(Some(root), crate::slash::home_dir().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(command: &str, output: &str, code: Option<i32>) -> BlockSnapshot {
        BlockSnapshot {
            command: Some(command.to_string()),
            output: output.to_string(),
            exit_code: code,
            cwd: None,
            failed: code.is_some_and(|c| c != 0),
        }
    }

    fn kinds(text: &str) -> Vec<AmbientKind> {
        parse_ambient(text).into_iter().map(|m| m.kind).collect()
    }

    #[test]
    fn parses_every_ambient_kind() {
        assert_eq!(
            kinds("mira @git:diff y @git:last y @git:abc123 y @terminal y @error"),
            vec![
                AmbientKind::GitDiff,
                AmbientKind::GitLast,
                AmbientKind::GitCommit("abc123".into()),
                AmbientKind::Terminal,
                AmbientKind::Error,
            ]
        );
        assert_eq!(
            kinds("abre @web:https://example.com/a?b=1 ya"),
            vec![AmbientKind::Web("https://example.com/a?b=1".into())]
        );
        // bare `@git` is the uncommitted diff
        assert_eq!(kinds("@git"), vec![AmbientKind::GitDiff]);
    }

    #[test]
    fn ignores_non_ambient_and_mid_word_tokens() {
        assert!(parse_ambient("@src/main.rs").is_empty());
        assert!(parse_ambient("a@terminal").is_empty());
        assert!(parse_ambient("@git:zzz").is_empty(), "not a hash");
        assert!(parse_ambient("@web:").is_empty(), "empty url");
        assert!(has_ambient("x @error y"));
        assert!(!has_ambient("nada que ver"));
    }

    #[test]
    fn ranges_cover_the_whole_token() {
        let m = parse_ambient("usa @git:last ahora").pop().unwrap();
        assert_eq!(&"usa @git:last ahora"[m.range], "@git:last");
    }

    #[test]
    fn resolves_git_terminal_error_and_web_with_fakes() {
        let git = |kind: &AmbientKind| match kind {
            AmbientKind::GitDiff => Ok("diff --git a/x b/x\n+hola".to_string()),
            AmbientKind::GitLast => Ok("commit abc\n\nsujeto".to_string()),
            AmbientKind::GitCommit(h) => Ok(format!("show {h}")),
            _ => Err("no".to_string()),
        };
        let web = |_url: &str| {
            Ok((
                "<html><body><h1>Hola</h1><script>x()</script><p>mundo &amp; más</p></body></html>"
                    .to_string(),
                true,
            ))
        };
        let finished = || Some(snap("cargo test", "ok\n3 passed", Some(0)));
        let failed = || Some(snap("cargo build", "error[E1]", Some(1)));
        let text = "a @git:diff b @terminal c @error d @web:https://x.test/p e";
        let (out, hints) =
            resolve_with(text, git, web, finished, failed);
        assert!(hints.is_empty(), "{hints:?}");
        assert!(out.contains("```diff") && out.contains("+hola"), "{out}");
        assert!(out.contains("cargo test") && out.contains("3 passed"), "{out}");
        assert!(out.contains("cargo build") && out.contains("error[E1]"), "{out}");
        assert!(
            out.contains("Fuente: https://x.test/p") && out.contains("Hola mundo & más"),
            "{out}"
        );
        assert!(!out.contains("<script>"), "scripts are stripped: {out}");
    }

    #[test]
    fn a_failed_web_fetch_keeps_only_the_url_and_a_hint() {
        let (out, hints) = resolve_with(
            "mira @web:https://x.test/no",
            |_| Ok(String::new()),
            |_| Err("sin red".to_string()),
            || None,
            || None,
        );
        assert_eq!(out, "mira https://x.test/no");
        assert_eq!(hints.len(), 1);
        assert!(hints[0].contains("sin red"));
    }

    #[test]
    fn missing_terminal_data_leaves_the_token_and_a_hint() {
        let (out, hints) = resolve_with(
            "corre @terminal",
            |_| Err("x".to_string()),
            |_| Err("x".to_string()),
            || None,
            || None,
        );
        assert_eq!(out, "corre @terminal");
        assert_eq!(hints.len(), 1);
    }

    #[test]
    fn truncation_cuts_on_a_char_boundary_and_notes_it() {
        let long = "á".repeat(2000);
        let cut = truncate_with_note(&long, 1000, "x");
        assert!(cut.starts_with("áá"));
        assert!(cut.contains("recortado a 0 KB"), "{cut}");
        // Not longer than the cap plus the note.
        assert!(cut.len() <= 1000 + 64);
        // Short text is untouched.
        assert_eq!(truncate_with_note("hola", 100, "x"), "hola");
    }

    #[test]
    fn git_payload_fences_and_handles_empty() {
        assert!(git_payload("diff --git a b").starts_with("```diff\n"));
        assert_eq!(git_payload("  "), "```diff\n(sin cambios)\n```");
    }

    #[test]
    fn strip_html_removes_tags_scripts_and_collapses_space() {
        let html = "<html><head><style>.x{}</style></head><body><p>Uno</p>\n\n\n<p>Dos &lt;3</p></body></html>";
        let text = strip_html(html);
        assert!(!text.contains('<') || text.contains("<3"), "{text}");
        assert!(text.contains("Uno"));
        assert!(text.contains("Dos <3"));
        assert!(!text.contains(".x"), "styles are dropped");
    }

    #[test]
    fn popup_lists_the_base_entries_and_the_git_submenu() {
        assert_eq!(
            mention_items("", None),
            vec![
                "ctx:git".to_string(),
                "ctx:terminal".to_string(),
                "ctx:error".to_string(),
                "ctx:web".to_string(),
            ]
        );
        let log = vec![Commit {
            hash: "abcdef0123456789".into(),
            short_hash: "abcdef0".into(),
            author: "Ana".into(),
            timestamp: 0,
            subject: "feat: algo".into(),
        }];
        let items = mention_items("git", Some(&log));
        assert_eq!(&items[..2], ["git:diff", "git:last"]);
        assert_eq!(items[2], "git:abcdef0");
        // Typing a full token does not reopen the submenu.
        assert!(mention_items("git:diff", Some(&log)).is_empty());
        assert_eq!(mention_items("http://x.test", None), vec!["web:http://x.test"]);
        assert_eq!(mention_items("term", None), vec!["ctx:terminal"]);
    }

    #[test]
    fn rules_discovery_only_lists_existing_files_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        let home = dir.path().join("home");
        std::fs::create_dir_all(root.join(".cursor/rules")).unwrap();
        std::fs::create_dir_all(root.join(".github")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(root.join("CLAUDE.md"), "x").unwrap();
        std::fs::write(root.join("AGENTS.md"), "x").unwrap();
        // GEMINI.md is missing on purpose.
        std::fs::write(root.join(".github/copilot-instructions.md"), "x").unwrap();
        std::fs::write(root.join(".cursor/rules/b.mdc"), "x").unwrap();
        std::fs::write(root.join(".cursor/rules/a.mdc"), "x").unwrap();
        std::fs::write(root.join(".cursor/rules/z.txt"), "x").unwrap();
        std::fs::write(home.join(".claude/CLAUDE.md"), "x").unwrap();

        let rules = discover_rules(Some(&root), Some(&home));
        let labels: Vec<&str> = rules.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "CLAUDE.md",
                "AGENTS.md",
                ".github/copilot-instructions.md",
                ".cursor/rules/a.mdc",
                ".cursor/rules/b.mdc",
                ".cursor/rules/z.txt",
                "~/.claude/CLAUDE.md",
            ]
        );
        assert_eq!(rules[0].scope, RuleScope::Project);
        assert_eq!(rules.last().unwrap().scope, RuleScope::User);
        // Empty project: nothing.
        assert!(discover_rules(None, None).is_empty());
    }

    #[test]
    fn rules_cache_runs_once_per_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("AGENTS.md"), "x").unwrap();
        assert!(begin_rules_scan(&root));
        assert!(!begin_rules_scan(&root), "already loading");
        let rules = discover_rules(Some(&root), None);
        store_rules(&root, rules);
        assert_eq!(rules_for(&root).map(|r| r.len()), Some(1));
        assert!(!begin_rules_scan(&root), "cached");
    }
}
