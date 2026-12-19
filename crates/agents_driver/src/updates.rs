//! Pending updates of the agent CLIs (`claude`, `codex`, `opencode`, `gemini`, `agy`).
//!
//! The pure part (version extraction and comparison, npm JSON, the on-disk cache, the update
//! commands) is unit tested. The blocking part asks the npm registry for the latest version
//! ([`refresh`]) and runs the update command ([`run_update`]); both are meant for a background
//! thread. Nothing here polls: [`spawn_scheduler`] is one sleeping thread (first check ~20 s after
//! start, then at most every 12 h; a fresh cache means a restart does not touch the network).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::detect::DetectedAgent;
use crate::proc;

/// File name of the cache inside the app data directory.
pub const CACHE_FILE: &str = "agent-updates.json";
/// How long a cached check stays valid.
pub const CACHE_TTL: Duration = Duration::from_secs(12 * 3600);
/// Delay of the first background check after startup.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// The CLIs we can update, in display order.
pub const AGENTS: [&str; 5] = ["claude", "codex", "opencode", "gemini", "agy"];

/// npm package of an agent (`None`: no registry to ask, e.g. `agy`).
pub fn npm_package(name: &str) -> Option<&'static str> {
    match name {
        "claude" => Some("@anthropic-ai/claude-code"),
        "codex" => Some("@openai/codex"),
        "opencode" => Some("@opencode/cli"),
        "gemini" => Some("@google/gemini-cli"),
        _ => None,
    }
}

/// `claude`, `codex`, ... of a detected CLI (from its executable name).
pub fn name_of(d: &DetectedAgent) -> Option<&'static str> {
    let stem = d.path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    AGENTS.iter().copied().find(|n| *n == stem)
}

/// First `major.minor.patch` (optionally with a `-pre` suffix) in `s`:
/// `"2.1.312 (Claude Code)"` -> `2.1.312`, `"opencode v2.5.1"` -> `2.5.1`.
pub fn extract_version(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let starts = b[i].is_ascii_digit()
            && (i == 0
                || matches!(b[i - 1], b'v' | b'V')
                || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.'));
        if !starts {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut dots = 0;
        while j < b.len() && (b[j].is_ascii_digit() || (b[j] == b'.' && dots < 2)) {
            if b[j] == b'.' {
                if !b.get(j + 1).is_some_and(u8::is_ascii_digit) {
                    break;
                }
                dots += 1;
            }
            j += 1;
        }
        if dots == 2 {
            if b.get(j) == Some(&b'-') {
                let mut k = j + 1;
                while k < b.len() && (b[k].is_ascii_alphanumeric() || b[k] == b'.') {
                    k += 1;
                }
                if k > j + 1 {
                    j = k;
                }
            }
            return Some(s[i..j].to_string());
        }
        i = j.max(i + 1);
    }
    None
}

/// `(major, minor, patch, is_release)`; a pre-release sorts below its release.
fn key(v: &str) -> Option<(u64, u64, u64, bool)> {
    let v = extract_version(v)?;
    let (core, release) = match v.split_once('-') {
        Some((c, _)) => (c, false),
        None => (v.as_str(), true),
    };
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next()??, release))
}

/// `latest` is strictly newer than `installed` (unparseable on either side: `false`).
pub fn is_newer(installed: &str, latest: &str) -> bool {
    match (key(installed), key(latest)) {
        (Some(a), Some(b)) => b > a,
        _ => false,
    }
}

/// `version` of the registry's `/<package>/latest` document.
pub fn parse_npm_latest(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    extract_version(v.get("version")?.as_str()?)
}

/// One agent in the cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub installed: Option<String>,
    pub latest: Option<String>,
}

impl Entry {
    pub fn has_update(&self) -> bool {
        match (&self.installed, &self.latest) {
            (Some(i), Some(l)) => is_newer(i, l),
            _ => false,
        }
    }
}

/// What the last check found. `notified` remembers the version each agent was announced for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cache {
    /// Unix seconds of the check.
    pub checked_at: u64,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub notified: BTreeMap<String, String>,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Cache {
    /// Checked less than `ttl` ago (a clock that went backwards counts as stale).
    pub fn is_fresh(&self, now: u64, ttl: Duration) -> bool {
        self.checked_at != 0 && now >= self.checked_at && now - self.checked_at < ttl.as_secs()
    }

    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// Entries with a newer version that was never announced; marks them announced.
    pub fn take_unannounced(&mut self) -> Vec<Entry> {
        let mut out = Vec::new();
        for e in self.entries.iter().filter(|e| e.has_update()) {
            let latest = e.latest.clone().unwrap_or_default();
            if self.notified.get(&e.name) != Some(&latest) {
                self.notified.insert(e.name.clone(), latest);
                out.push(e.clone());
            }
        }
        out
    }
}

pub fn cache_path(dir: &Path) -> PathBuf {
    dir.join(CACHE_FILE)
}

/// The cache, or `None` when missing or unreadable.
pub fn load(path: &Path) -> Option<Cache> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub fn save(path: &Path, cache: &Cache) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(cache).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Latest published version of an npm package (blocking, 10 s timeout).
pub fn fetch_latest(package: &str) -> Result<String, String> {
    let url = format!("https://registry.npmjs.org/{package}/latest");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .build()
        .into();
    let body = agent
        .get(&url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    parse_npm_latest(&body).ok_or_else(|| "respuesta de npm sin versión".to_string())
}

/// Detect the CLIs and ask the registry (blocking: network + `--version` probes).
pub fn check_all() -> Cache {
    let detected = crate::detect::detect();
    let entries = AGENTS
        .iter()
        .filter_map(|name| {
            let d = detected.iter().find(|d| name_of(d) == Some(*name))?;
            let installed = d.version.as_deref().and_then(extract_version);
            let latest = npm_package(name).and_then(|p| fetch_latest(p).ok());
            Some(Entry {
                name: (*name).to_string(),
                installed,
                latest,
            })
        })
        .collect();
    Cache {
        checked_at: now_secs(),
        entries,
        notified: BTreeMap::new(),
    }
}

/// The cache at `path` when fresh and `!force`; otherwise a new check, saved (keeping what was
/// already announced). Blocking.
pub fn refresh(path: &Path, force: bool) -> Cache {
    let old = load(path);
    if let Some(c) = old
        .as_ref()
        .filter(|c| !force && c.is_fresh(now_secs(), CACHE_TTL))
    {
        return c.clone();
    }
    let mut fresh = check_all();
    if let Some(o) = old {
        fresh.notified = o.notified;
    }
    if let Err(e) = save(path, &fresh) {
        log::warn!("could not save the agent update cache: {e}");
    }
    fresh
}

/// One sleeping thread: first check after [`FIRST_CHECK_DELAY`], then whenever the cache goes
/// stale (at most every 12 h). `on_new` gets the entries newly seen with an update. Once per
/// process: later calls (one per window) are no-ops.
pub fn spawn_scheduler(path: PathBuf, on_new: impl Fn(Vec<Entry>) + Send + 'static) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("selachi-agent-updates".into())
        .spawn(move || {
            std::thread::sleep(FIRST_CHECK_DELAY);
            loop {
                let mut cache = refresh(&path, false);
                let fresh = cache.take_unannounced();
                if !fresh.is_empty() {
                    if let Err(e) = save(&path, &cache) {
                        log::warn!("could not save the agent update cache: {e}");
                    }
                    on_new(fresh);
                }
                let wait = CACHE_TTL
                    .as_secs()
                    .saturating_sub(now_secs().saturating_sub(cache.checked_at))
                    .max(60);
                std::thread::sleep(Duration::from_secs(wait));
            }
        });
    if let Err(e) = spawned {
        log::warn!("could not start the update checker: {e}");
    }
}

/// Program and arguments that update `name`: the CLI's own command when it has one, else
/// `npm i -g <pkg>@latest`.
pub fn update_command(
    name: &str,
    exe: &Path,
    npm: Option<&Path>,
) -> Option<(PathBuf, Vec<String>)> {
    let own = |arg: &str| Some((exe.to_path_buf(), vec![arg.to_string()]));
    match name {
        "claude" | "agy" => own("update"),
        "opencode" => own("upgrade"),
        _ => {
            let pkg = npm_package(name)?;
            Some((
                npm?.to_path_buf(),
                vec!["i".into(), "-g".into(), format!("{pkg}@latest")],
            ))
        }
    }
}

/// Last `n` non-empty lines of `s`.
pub fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Result of an update run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOutcome {
    pub ok: bool,
    /// Last lines of stdout + stderr (or the spawn error).
    pub output: String,
    /// Version found by `--version` after the run.
    pub version: Option<String>,
}

/// Run the update of `name` hidden and wait for it (blocking: background thread only), then
/// re-read the version.
pub fn run_update(name: &str) -> UpdateOutcome {
    let fail = |output: String| UpdateOutcome {
        ok: false,
        output,
        version: None,
    };
    let Some(exe) = crate::detect::locate(name) else {
        return fail("No se encontró el CLI en el PATH.".into());
    };
    let npm = proc::resolve_executable("npm");
    let Some((program, args)) = update_command(name, &exe, npm.as_deref()) else {
        return fail("No hay comando de actualización (¿falta npm en el PATH?).".into());
    };
    let mut cmd = proc::command_for(&program);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => return fail(format!("No se pudo ejecutar la actualización: {e}")),
    };
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let mut vcmd = proc::command_for(&exe);
    vcmd.arg("--version");
    let version = proc::run_capture(vcmd, Duration::from_secs(5))
        .and_then(|s| s.lines().next().and_then(extract_version));
    UpdateOutcome {
        ok: out.status.success(),
        output: tail_lines(&text, 6),
        version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_versions_from_cli_banners() {
        assert_eq!(
            extract_version("2.1.312 (Claude Code)").as_deref(),
            Some("2.1.312")
        );
        assert_eq!(extract_version("opencode v2.5.1").as_deref(), Some("2.5.1"));
        assert_eq!(extract_version("0.70.0").as_deref(), Some("0.70.0"));
        assert_eq!(
            extract_version("agy 1.5.20-beta.2 x").as_deref(),
            Some("1.5.20-beta.2")
        );
        assert_eq!(extract_version("codex-cli 0.9.1"), Some("0.9.1".into()));
        assert_eq!(extract_version("no version"), None);
        assert_eq!(extract_version("1.2"), None);
    }

    #[test]
    fn compares_numerically_not_lexically() {
        assert!(is_newer("2.1.312", "2.1.320"));
        assert!(is_newer("2.1.9", "2.1.10"));
        assert!(is_newer("0.9.9", "1.0.0"));
        assert!(!is_newer("2.1.312", "2.1.312"));
        assert!(!is_newer("2.2.0", "2.1.999"));
        assert!(is_newer("1.0.0-beta.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0-beta.1"));
        assert!(!is_newer("???", "1.0.0"));
    }

    #[test]
    fn reads_the_npm_latest_document() {
        assert_eq!(
            parse_npm_latest(r#"{"name":"x","version":"2.1.320","bin":{}}"#).as_deref(),
            Some("2.1.320")
        );
        assert_eq!(parse_npm_latest("{}"), None);
        assert_eq!(parse_npm_latest("not json"), None);
    }

    #[test]
    fn cache_freshness() {
        let ttl = Duration::from_secs(100);
        let c = Cache {
            checked_at: 1000,
            ..Cache::default()
        };
        assert!(c.is_fresh(1050, ttl));
        assert!(!c.is_fresh(1100, ttl));
        assert!(!c.is_fresh(900, ttl), "clock went backwards");
        assert!(!Cache::default().is_fresh(5, ttl));
    }

    #[test]
    fn cache_roundtrips_and_announces_each_version_once() {
        let dir = std::env::temp_dir().join(format!("sel-upd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = cache_path(&dir);
        let entry = |n: &str, i: &str, l: Option<&str>| Entry {
            name: n.into(),
            installed: Some(i.into()),
            latest: l.map(Into::into),
        };
        let mut c = Cache {
            checked_at: 7,
            entries: vec![
                entry("claude", "2.1.312", Some("2.1.320")),
                entry("agy", "1.5.20", None),
            ],
            notified: BTreeMap::new(),
        };
        assert_eq!(c.take_unannounced().len(), 1);
        assert!(c.take_unannounced().is_empty());
        save(&path, &c).unwrap();
        let mut back = load(&path).unwrap();
        assert_eq!(back, c);
        assert!(back.take_unannounced().is_empty());
        back.entries[0].latest = Some("2.1.321".into());
        assert_eq!(
            back.take_unannounced().len(),
            1,
            "a newer version is announced again"
        );
        assert!(load(&dir.join("missing.json")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_commands() {
        let exe = Path::new("C:/bin/claude.exe");
        let npm = Path::new("C:/n/npm.cmd");
        assert_eq!(
            update_command("claude", exe, None).unwrap().1,
            vec!["update"]
        );
        assert_eq!(
            update_command("opencode", exe, None).unwrap().1,
            vec!["upgrade"]
        );
        assert_eq!(update_command("agy", exe, None).unwrap().1, vec!["update"]);
        let (p, a) = update_command("codex", exe, Some(npm)).unwrap();
        assert_eq!(p, npm);
        assert_eq!(a, vec!["i", "-g", "@openai/codex@latest"]);
        assert!(update_command("gemini", exe, None).is_none());
    }

    #[test]
    fn tail_keeps_last_lines() {
        assert_eq!(tail_lines("a\n\nb\nc\n", 2), "b\nc");
    }
}
