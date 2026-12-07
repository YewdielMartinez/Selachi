//! Live limits: the windows (5 h, weekly, monthly...) read from each provider's own usage endpoint.
//!
//! * **opencode Go** (documented): `GET https://opencode.ai/inference/go/v1/usage` with the key of
//!   `~/.local/share/opencode/auth.json` (`["opencode-go"]["key"]`).
//! * **Claude** (undocumented, the one Claude Code uses): `GET https://api.anthropic.com/api/oauth/usage`
//!   with the access token of `~/.claude/.credentials.json`. An expired token is **not** refreshed:
//!   it is reported as [`LimitError::Expired`].
//! * **Codex** (undocumented): `GET https://chatgpt.com/backend-api/wham/usage` with the token of
//!   `~/.codex/auth.json` (`CODEX_HOME` honoured). Tokens are never refreshed here.
//!
//! Security: credentials are read at the moment of the request, sent only to their issuer over
//! https (no redirects), and never stored, logged or put in an error. [`Secret`] has a redacted
//! `Debug` so a credential cannot leak through `{:?}` either. The parsers are pure functions over
//! the response text, so they are tested without the network.
//!
//! Nothing here runs by itself: the host decides when to call the `fetch_*` functions (blocking, so
//! on a background executor) and records the good reads with [`record`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::db::Store;
use crate::model::{Agent, RateLimitSnapshot};

/// Connect and whole-request timeout of every call.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Largest response body read (the real ones are a few hundred bytes).
const MAX_BODY_BYTES: u64 = 1024 * 1024;

const OPENCODE_USAGE_URL: &str = "https://opencode.ai/inference/go/v1/usage";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CLAUDE_BETA: &str = "oauth-2025-04-20";

/// Which provider a live read comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LimitProvider {
    OpenCodeGo,
    Claude,
    Codex,
}

impl LimitProvider {
    pub const ALL: [LimitProvider; 3] = [
        LimitProvider::OpenCodeGo,
        LimitProvider::Claude,
        LimitProvider::Codex,
    ];

    /// The agent whose windows these are.
    pub fn agent(self) -> Agent {
        match self {
            LimitProvider::OpenCodeGo => Agent::OpenCode,
            LimitProvider::Claude => Agent::Claude,
            LimitProvider::Codex => Agent::Codex,
        }
    }

    /// The `RateLimitSnapshot::source` written for these reads.
    pub fn source(self) -> &'static str {
        match self {
            LimitProvider::OpenCodeGo => "opencode-api",
            LimitProvider::Claude => "claude-oauth-api",
            LimitProvider::Codex => "codex-api",
        }
    }

    /// Whether the endpoint is an undocumented one (the UI says so).
    pub fn is_unofficial(self) -> bool {
        !matches!(self, LimitProvider::OpenCodeGo)
    }
}

/// One window as the provider reported it.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveWindow {
    /// Window key: `five_hour`, `seven_day`, `seven_day_opus`, `seven_day_sonnet` (Claude),
    /// `monthly` (opencode), `<N>m` for other lengths (Codex: `43200m` is 30 days).
    pub key: String,
    /// 0..=100 as reported (clamped).
    pub used_percent: f64,
    /// Unix milliseconds when the window resets, when the provider says.
    pub resets_at_ms: Option<i64>,
    /// The provider says the limit is hit right now.
    pub rate_limited: bool,
}

/// A successful read.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderLimits {
    pub provider: LimitProvider,
    /// `Go`, `pro`, `plus`... as the provider names it, when it says.
    pub plan: Option<String>,
    /// Ordered: five hours, weekly, then the rest.
    pub windows: Vec<LiveWindow>,
    /// When the read happened (Unix ms).
    pub fetched_at_ms: i64,
}

/// Why a read failed. Never carries a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitError {
    /// No credential file, or no entry for the provider: the provider is simply not configured.
    NoCredentials,
    /// The credential file exists but cannot be read as expected (text only, no contents).
    BadCredentials(String),
    /// The Claude access token has expired (checked locally; not refreshed here).
    Expired,
    /// 401: the provider rejects the credential.
    Unauthorized,
    /// 403 (opencode: the account has no Go subscription).
    NotEntitled,
    /// 429: too many requests.
    RateLimited,
    /// Any other HTTP status.
    Http(u16),
    /// Connection, DNS or timeout.
    Network(String),
    /// A 200 whose body does not have the expected shape.
    UnexpectedResponse(String),
}

impl LimitError {
    /// Short Spanish text for the panel.
    pub fn user_message(&self) -> &'static str {
        match self {
            LimitError::NoCredentials => "no configurado",
            LimitError::BadCredentials(_) => "credenciales ilegibles",
            LimitError::Expired => "sesión caducada, abre Claude Code",
            LimitError::Unauthorized => "sesión no válida, inicia sesión de nuevo",
            LimitError::NotEntitled => "sin suscripción Go",
            LimitError::RateLimited => "demasiadas consultas, se reintenta más tarde",
            LimitError::Http(_) => "el servicio respondió con error",
            LimitError::Network(_) => "sin conexión con el servicio",
            LimitError::UnexpectedResponse(_) => "respuesta inesperada del servicio",
        }
    }

    /// Whether the panel should say nothing at all (the provider is not set up here).
    pub fn is_silent(&self) -> bool {
        matches!(self, LimitError::NoCredentials)
    }
}

impl std::fmt::Display for LimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.user_message())
    }
}

impl std::error::Error for LimitError {}

/// A credential. Its `Debug` is redacted; there is no `Display` and no accessor besides
/// [`Secret::expose`], which only the request builders call.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The raw value, for the `Authorization` header only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redactado>)")
    }
}

// ---------------------------------------------------------------------------------------------
// Paths and credentials
// ---------------------------------------------------------------------------------------------

/// The user's home directory (`USERPROFILE` on Windows, `HOME` elsewhere).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// `~/.local/share/opencode/auth.json`.
pub fn opencode_auth_path(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("opencode")
        .join("auth.json")
}

/// `~/.claude/.credentials.json`.
pub fn claude_credentials_path(home: &Path) -> PathBuf {
    home.join(".claude").join(".credentials.json")
}

/// `$CODEX_HOME/auth.json`, or `~/.codex/auth.json`.
pub fn codex_auth_path(home: &Path) -> PathBuf {
    match std::env::var_os("CODEX_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("auth.json"),
        _ => home.join(".codex").join("auth.json"),
    }
}

fn read_json(path: &Path) -> Result<Option<Value>, LimitError> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|_| LimitError::BadCredentials(file_name(path))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(LimitError::BadCredentials(file_name(path))),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

/// The opencode Go key from the content of `auth.json`.
pub fn parse_opencode_key(auth: &Value) -> Result<Secret, LimitError> {
    non_empty_str(auth.get("opencode-go").and_then(|g| g.get("key")))
        .map(Secret::new)
        .ok_or(LimitError::NoCredentials)
}

/// Claude's OAuth credential: the token, the plan and the expiry (Unix ms).
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCredential {
    pub token: Secret,
    pub plan: Option<String>,
    pub expires_at_ms: Option<i64>,
}

/// Reads `claudeAiOauth` from the content of `.credentials.json`.
pub fn parse_claude_credential(doc: &Value) -> Result<ClaudeCredential, LimitError> {
    let oauth = doc.get("claudeAiOauth").ok_or(LimitError::NoCredentials)?;
    let token = non_empty_str(oauth.get("accessToken"))
        .map(Secret::new)
        .ok_or_else(|| LimitError::BadCredentials(".credentials.json".into()))?;
    Ok(ClaudeCredential {
        token,
        plan: non_empty_str(oauth.get("subscriptionType")).map(str::to_string),
        expires_at_ms: oauth.get("expiresAt").and_then(Value::as_i64),
    })
}

/// Codex's credential: the access token and the account id (sent as `chatgpt-account-id`).
#[derive(Debug, Clone, PartialEq)]
pub struct CodexCredential {
    pub token: Secret,
    pub account_id: Option<String>,
}

/// Reads `tokens` from the content of Codex's `auth.json`.
pub fn parse_codex_credential(doc: &Value) -> Result<CodexCredential, LimitError> {
    let tokens = doc.get("tokens").ok_or(LimitError::NoCredentials)?;
    let token = non_empty_str(tokens.get("access_token"))
        .map(Secret::new)
        .ok_or_else(|| LimitError::BadCredentials("auth.json".into()))?;
    Ok(CodexCredential {
        token,
        account_id: non_empty_str(tokens.get("account_id")).map(str::to_string),
    })
}

/// Reads the opencode key from `home`. `NoCredentials` when the file is absent.
pub fn load_opencode_key(home: &Path) -> Result<Secret, LimitError> {
    match read_json(&opencode_auth_path(home))? {
        Some(doc) => parse_opencode_key(&doc),
        None => Err(LimitError::NoCredentials),
    }
}

/// Reads Claude's credential from `home`; an expired token is refused before any request.
pub fn load_claude_credential(home: &Path, now_ms: i64) -> Result<ClaudeCredential, LimitError> {
    load_claude_credential_in(&home.join(".claude"), now_ms)
}

/// [`load_claude_credential`] for one config folder (`CLAUDE_CONFIG_DIR`: an account's own login).
pub fn load_claude_credential_in(
    config_dir: &Path,
    now_ms: i64,
) -> Result<ClaudeCredential, LimitError> {
    let doc = read_json(&config_dir.join(".credentials.json"))?.ok_or(LimitError::NoCredentials)?;
    let cred = parse_claude_credential(&doc)?;
    if cred.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
        return Err(LimitError::Expired);
    }
    Ok(cred)
}

/// Reads Codex's credential from `home` (or `CODEX_HOME`).
pub fn load_codex_credential(home: &Path) -> Result<CodexCredential, LimitError> {
    match read_json(&codex_auth_path(home))? {
        Some(doc) => parse_codex_credential(&doc),
        None => Err(LimitError::NoCredentials),
    }
}

// ---------------------------------------------------------------------------------------------
// Responses (pure)
// ---------------------------------------------------------------------------------------------

/// Order of the windows in every result: five hours, weekly, then the rest (stable).
fn window_rank(key: &str) -> u8 {
    match key {
        "five_hour" => 0,
        "seven_day" => 1,
        _ => 2,
    }
}

fn sort_windows(windows: &mut [LiveWindow]) {
    windows.sort_by_key(|w| window_rank(&w.key));
}

fn clamp_percent(v: f64) -> Option<f64> {
    v.is_finite().then(|| v.clamp(0.0, 100.0))
}

fn parse_reset(v: Option<&Value>) -> Option<i64> {
    let s = v.and_then(Value::as_str)?;
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc).timestamp_millis())
}

/// Maps a non-success HTTP status to its error. `Ok` for 2xx.
pub fn classify_status(status: u16) -> Result<(), LimitError> {
    match status {
        200..=299 => Ok(()),
        401 => Err(LimitError::Unauthorized),
        403 => Err(LimitError::NotEntitled),
        429 => Err(LimitError::RateLimited),
        other => Err(LimitError::Http(other)),
    }
}

/// `GET /inference/go/v1/usage`:
/// `{"usage":{"rolling":{"status":"ok","percent":14,"resetsAt":"…Z"},"weekly":{…},"monthly":{…}}}`.
/// `rolling` is the 5 h window, `weekly` the 7 day one. `status` `rate-limited` marks the window.
pub fn parse_opencode_usage(body: &str, fetched_at_ms: i64) -> Result<ProviderLimits, LimitError> {
    let doc = parse_doc(body)?;
    let usage = doc
        .get("usage")
        .and_then(Value::as_object)
        .ok_or_else(|| unexpected("usage"))?;
    let mut windows = Vec::new();
    for (name, key) in [
        ("rolling", "five_hour"),
        ("weekly", "seven_day"),
        ("monthly", "monthly"),
    ] {
        let Some(w) = usage.get(name).and_then(Value::as_object) else {
            continue;
        };
        let Some(percent) = w
            .get("percent")
            .and_then(Value::as_f64)
            .and_then(clamp_percent)
        else {
            continue;
        };
        windows.push(LiveWindow {
            key: key.to_string(),
            used_percent: percent,
            resets_at_ms: parse_reset(w.get("resetsAt")),
            rate_limited: w.get("status").and_then(Value::as_str) == Some("rate-limited"),
        });
    }
    sort_windows(&mut windows);
    Ok(ProviderLimits {
        provider: LimitProvider::OpenCodeGo,
        plan: Some("Go".to_string()),
        windows,
        fetched_at_ms,
    })
}

/// `GET /api/oauth/usage`: `{"five_hour":{"utilization":25.0,"resets_at":"…"},"seven_day":{…},
/// "seven_day_opus":null,…}`. Every non-null object with a `utilization` is a window; its key is
/// the JSON key.
pub fn parse_claude_usage(
    body: &str,
    plan: Option<String>,
    fetched_at_ms: i64,
) -> Result<ProviderLimits, LimitError> {
    let doc = parse_doc(body)?;
    let obj = doc.as_object().ok_or_else(|| unexpected("objeto raíz"))?;
    let mut windows = Vec::new();
    for (key, w) in obj {
        if !(key == "five_hour" || key.starts_with("seven_day")) {
            continue;
        }
        let Some(percent) = w
            .get("utilization")
            .and_then(Value::as_f64)
            .and_then(clamp_percent)
        else {
            continue;
        };
        windows.push(LiveWindow {
            key: key.clone(),
            used_percent: percent,
            resets_at_ms: parse_reset(w.get("resets_at")),
            rate_limited: false,
        });
    }
    sort_windows(&mut windows);
    Ok(ProviderLimits {
        provider: LimitProvider::Claude,
        plan,
        windows,
        fetched_at_ms,
    })
}

/// `GET /backend-api/wham/usage`: `{"plan_type":"free","rate_limit":{"limit_reached":false,
/// "primary_window":{"used_percent":0,"limit_window_seconds":2592000,"reset_at":1799085896},
/// "secondary_window":null},"credits":{…}}`. The window is named by its length.
pub fn parse_codex_usage(body: &str, fetched_at_ms: i64) -> Result<ProviderLimits, LimitError> {
    let doc = parse_doc(body)?;
    let plan = non_empty_str(doc.get("plan_type")).map(str::to_string);
    let limit = doc
        .get("rate_limit")
        .ok_or_else(|| unexpected("rate_limit"))?;
    let limit_reached = limit
        .get("limit_reached")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut windows = Vec::new();
    for slot in ["primary_window", "secondary_window"] {
        let Some(w) = limit.get(slot).and_then(Value::as_object) else {
            continue;
        };
        let Some(percent) = w
            .get("used_percent")
            .and_then(Value::as_f64)
            .and_then(clamp_percent)
        else {
            continue;
        };
        let Some(secs) = w.get("limit_window_seconds").and_then(Value::as_i64) else {
            continue;
        };
        windows.push(LiveWindow {
            key: codex_window_key(secs),
            used_percent: percent,
            resets_at_ms: w
                .get("reset_at")
                .and_then(Value::as_i64)
                .map(|s| s.saturating_mul(1000)),
            rate_limited: limit_reached,
        });
    }
    sort_windows(&mut windows);
    Ok(ProviderLimits {
        provider: LimitProvider::Codex,
        plan,
        windows,
        fetched_at_ms,
    })
}

/// 18000 s → `five_hour`, 604800 s → `seven_day`, anything else → minutes (`43200m` = 30 days).
pub fn codex_window_key(seconds: i64) -> String {
    match seconds {
        18_000 => "five_hour".to_string(),
        604_800 => "seven_day".to_string(),
        s => format!("{}m", s / 60),
    }
}

fn parse_doc(body: &str) -> Result<Value, LimitError> {
    serde_json::from_str(body).map_err(|_| unexpected("JSON no válido"))
}

fn unexpected(what: &str) -> LimitError {
    LimitError::UnexpectedResponse(what.to_string())
}

// ---------------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------------

/// One `GET` over https with a timeout, no redirects and a size cap. Returns the body of a 2xx.
fn get_text(url: &str, headers: &[(&str, String)]) -> Result<String, LimitError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_connect(Some(TIMEOUT))
        .timeout_global(Some(TIMEOUT))
        .user_agent(concat!("Selachi-limits/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let mut request = agent.get(url).header("Accept", "application/json");
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let mut response = request
        .call()
        .map_err(|e| LimitError::Network(network_text(&e)))?;
    classify_status(response.status().as_u16())?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES)
        .read_to_string()
        .map_err(|e| LimitError::Network(network_text(&e)))
}

/// The transport error text, without any header or URL that could carry a credential.
fn network_text(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => "tiempo agotado".to_string(),
        ureq::Error::HostNotFound => "servidor no encontrado".to_string(),
        _ => "error de conexión".to_string(),
    }
}

/// Reads the opencode Go usage now (blocking).
pub fn fetch_opencode_go() -> Result<ProviderLimits, LimitError> {
    let home = home_dir().ok_or(LimitError::NoCredentials)?;
    fetch_opencode_go_in(&home, now_ms())
}

/// [`fetch_opencode_go`] with the home directory and the clock given.
pub fn fetch_opencode_go_in(home: &Path, now_ms: i64) -> Result<ProviderLimits, LimitError> {
    let key = load_opencode_key(home)?;
    let body = get_text(
        OPENCODE_USAGE_URL,
        &[("Authorization", format!("Bearer {}", key.expose()))],
    )?;
    parse_opencode_usage(&body, now_ms)
}

/// Reads Claude's windows now (blocking). `Expired` without a request when the token is old.
pub fn fetch_claude() -> Result<ProviderLimits, LimitError> {
    fetch_claude_account(None)
}

/// [`fetch_claude`] for the account whose config folder is `config_dir` (`None`: the default
/// `~/.claude`).
pub fn fetch_claude_account(config_dir: Option<&Path>) -> Result<ProviderLimits, LimitError> {
    match config_dir {
        Some(dir) => fetch_claude_dir(dir, now_ms()),
        None => fetch_claude_in(&home_dir().ok_or(LimitError::NoCredentials)?, now_ms()),
    }
}

/// [`fetch_claude`] with the home directory and the clock given.
pub fn fetch_claude_in(home: &Path, now_ms: i64) -> Result<ProviderLimits, LimitError> {
    fetch_claude_dir(&home.join(".claude"), now_ms)
}

/// [`fetch_claude`] with the config folder and the clock given.
pub fn fetch_claude_dir(config_dir: &Path, now_ms: i64) -> Result<ProviderLimits, LimitError> {
    let cred = load_claude_credential_in(config_dir, now_ms)?;
    let body = get_text(
        CLAUDE_USAGE_URL,
        &[
            ("Authorization", format!("Bearer {}", cred.token.expose())),
            ("anthropic-beta", CLAUDE_BETA.to_string()),
        ],
    )?;
    parse_claude_usage(&body, cred.plan, now_ms)
}

/// Reads Codex's windows now (blocking).
pub fn fetch_codex() -> Result<ProviderLimits, LimitError> {
    let home = home_dir().ok_or(LimitError::NoCredentials)?;
    fetch_codex_in(&home, now_ms())
}

/// [`fetch_codex`] with the home directory and the clock given.
pub fn fetch_codex_in(home: &Path, now_ms: i64) -> Result<ProviderLimits, LimitError> {
    let cred = load_codex_credential(home)?;
    let mut headers = vec![
        ("Authorization", format!("Bearer {}", cred.token.expose())),
        ("User-Agent", "codex_cli_rs".to_string()),
    ];
    if let Some(account) = &cred.account_id {
        headers.push(("chatgpt-account-id", account.clone()));
    }
    let body = get_text(CODEX_USAGE_URL, &headers)?;
    parse_codex_usage(&body, now_ms)
}

/// Fetches one provider now (blocking).
pub fn fetch(provider: LimitProvider) -> Result<ProviderLimits, LimitError> {
    match provider {
        LimitProvider::OpenCodeGo => fetch_opencode_go(),
        LimitProvider::Claude => fetch_claude(),
        LimitProvider::Codex => fetch_codex(),
    }
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------------------------

/// The `RateLimitSnapshot`s of one good read, one per window, stamped with its time. These go into
/// `rate_limit_snapshots` so the usage panel's history and forecast see them like any other read.
pub fn snapshots(limits: &ProviderLimits) -> Vec<RateLimitSnapshot> {
    limits
        .windows
        .iter()
        .map(|w| RateLimitSnapshot {
            agent: limits.provider.agent(),
            ts_ms: limits.fetched_at_ms,
            window: w.key.clone(),
            used_percent: w.used_percent,
            resets_at_ms: w.resets_at_ms,
            source: limits.provider.source().to_string(),
        })
        .collect()
}

/// Stores one good read. Returns how many rows were new.
pub fn record(store: &Store, limits: &ProviderLimits) -> anyhow::Result<usize> {
    record_for(store, limits, None)
}

/// [`record`] tagged with the Claude account (`id`) the read was made for (`None`: default).
pub fn record_for(
    store: &Store,
    limits: &ProviderLimits,
    account: Option<&str>,
) -> anyhow::Result<usize> {
    let mut inserted = 0;
    for s in snapshots(limits) {
        if store.insert_rate_limit_for(&s, account)? {
            inserted += 1;
        }
    }
    Ok(inserted)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_796_400_000_000; // 2026-12-05, any fixed instant

    const OPENCODE_OK: &str = r#"{"usage":{"rolling":{"status":"ok","percent":14,"resetsAt":"2026-12-05T19:35:31.000Z"},
        "weekly":{"status":"rate-limited","percent":91,"resetsAt":"2026-12-09T00:00:00.000Z"},
        "monthly":{"status":"ok","percent":3,"resetsAt":"2027-01-01T00:00:00.000Z"}}}"#;

    const CLAUDE_OK: &str = r#"{"five_hour":{"utilization":25.0,"resets_at":"2026-12-05T19:30:00.47+00:00"},
        "seven_day":{"utilization":8.5,"resets_at":"2026-12-09T10:00:00.00+00:00"},
        "seven_day_opus":null,"seven_day_sonnet":{"utilization":2,"resets_at":null},"extra_usage":null}"#;

    const CODEX_OK: &str = r#"{"plan_type":"free","rate_limit":{"limit_reached":false,
        "primary_window":{"used_percent":0,"limit_window_seconds":2592000,"reset_at":1799085896},
        "secondary_window":null},"credits":{"has_credits":false}}"#;

    #[test]
    fn opencode_maps_rolling_weekly_monthly() {
        let l = parse_opencode_usage(OPENCODE_OK, NOW).unwrap();
        assert_eq!(l.provider, LimitProvider::OpenCodeGo);
        assert_eq!(l.plan.as_deref(), Some("Go"));
        let keys: Vec<_> = l.windows.iter().map(|w| w.key.as_str()).collect();
        assert_eq!(keys, ["five_hour", "seven_day", "monthly"]);
        assert_eq!(l.windows[0].used_percent, 14.0);
        assert!(!l.windows[0].rate_limited);
        assert!(
            l.windows[1].rate_limited,
            "status rate-limited marks the window"
        );
        assert_eq!(l.windows[0].resets_at_ms, Some(1_796_499_331_000));
    }

    #[test]
    fn opencode_tolerates_missing_and_null_fields() {
        let body = r#"{"usage":{"rolling":{"percent":"x"},"weekly":null,"monthly":{"percent":7}}}"#;
        let l = parse_opencode_usage(body, NOW).unwrap();
        assert_eq!(l.windows.len(), 1);
        assert_eq!(l.windows[0].key, "monthly");
        assert_eq!(l.windows[0].resets_at_ms, None);
    }

    #[test]
    fn opencode_without_usage_is_unexpected() {
        assert!(matches!(
            parse_opencode_usage("{}", NOW),
            Err(LimitError::UnexpectedResponse(_))
        ));
        assert!(matches!(
            parse_opencode_usage("no json", NOW),
            Err(LimitError::UnexpectedResponse(_))
        ));
    }

    #[test]
    fn claude_takes_every_non_null_window() {
        let l = parse_claude_usage(CLAUDE_OK, Some("pro".into()), NOW).unwrap();
        let keys: Vec<_> = l.windows.iter().map(|w| w.key.as_str()).collect();
        assert_eq!(keys, ["five_hour", "seven_day", "seven_day_sonnet"]);
        assert_eq!(l.plan.as_deref(), Some("pro"));
        assert_eq!(l.windows[1].used_percent, 8.5);
        assert_eq!(l.windows[2].resets_at_ms, None, "null reset stays unknown");
        assert!(
            l.windows[0].resets_at_ms.is_some_and(|r| r > 0),
            "fractional seconds with an offset parse"
        );
    }

    #[test]
    fn claude_all_null_is_empty_not_an_error() {
        let l = parse_claude_usage(r#"{"five_hour":null,"seven_day":null}"#, None, NOW).unwrap();
        assert!(l.windows.is_empty());
    }

    #[test]
    fn codex_names_windows_by_length() {
        let l = parse_codex_usage(CODEX_OK, NOW).unwrap();
        assert_eq!(l.plan.as_deref(), Some("free"));
        assert_eq!(l.windows.len(), 1);
        assert_eq!(l.windows[0].key, "43200m", "2592000 s is 30 days");
        assert_eq!(l.windows[0].resets_at_ms, Some(1_799_085_896_000));
        assert_eq!(codex_window_key(18_000), "five_hour");
        assert_eq!(codex_window_key(604_800), "seven_day");
        assert_eq!(codex_window_key(3_600), "60m");
    }

    #[test]
    fn codex_limit_reached_marks_windows() {
        let body = r#"{"plan_type":"plus","rate_limit":{"limit_reached":true,
            "primary_window":{"used_percent":100,"limit_window_seconds":18000,"reset_at":1799085896},
            "secondary_window":{"used_percent":40,"limit_window_seconds":604800,"reset_at":1799085896}}}"#;
        let l = parse_codex_usage(body, NOW).unwrap();
        let keys: Vec<_> = l.windows.iter().map(|w| w.key.as_str()).collect();
        assert_eq!(keys, ["five_hour", "seven_day"]);
        assert!(l.windows.iter().all(|w| w.rate_limited));
    }

    #[test]
    fn percentages_are_clamped() {
        let body = r#"{"five_hour":{"utilization":140.0,"resets_at":null}}"#;
        let l = parse_claude_usage(body, None, NOW).unwrap();
        assert_eq!(l.windows[0].used_percent, 100.0);
    }

    #[test]
    fn status_codes_map_to_errors() {
        assert_eq!(classify_status(200), Ok(()));
        assert_eq!(classify_status(401), Err(LimitError::Unauthorized));
        assert_eq!(classify_status(403), Err(LimitError::NotEntitled));
        assert_eq!(classify_status(429), Err(LimitError::RateLimited));
        assert_eq!(classify_status(500), Err(LimitError::Http(500)));
        assert_eq!(classify_status(302), Err(LimitError::Http(302)));
    }

    #[test]
    fn user_messages_are_spanish_and_expired_says_how_to_fix() {
        assert!(LimitError::Expired.user_message().contains("Claude Code"));
        assert!(LimitError::NotEntitled.user_message().contains("Go"));
        assert!(LimitError::NoCredentials.is_silent());
        assert!(!LimitError::Unauthorized.is_silent());
    }

    fn temp_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("selachi-live-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_credential_files_mean_not_configured() {
        let home = temp_home("missing");
        assert_eq!(load_opencode_key(&home), Err(LimitError::NoCredentials));
        assert_eq!(
            load_claude_credential(&home, NOW).map(|_| ()),
            Err(LimitError::NoCredentials)
        );
        assert_eq!(
            load_codex_credential(&home).map(|_| ()),
            Err(LimitError::NoCredentials)
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn opencode_key_is_read_and_must_not_be_empty() {
        let doc: Value =
            serde_json::from_str(r#"{"opencode-go":{"type":"api","key":"k-123"}}"#).unwrap();
        assert_eq!(parse_opencode_key(&doc).unwrap().expose(), "k-123");
        let empty: Value = serde_json::from_str(r#"{"opencode-go":{"key":"  "}}"#).unwrap();
        assert_eq!(
            parse_opencode_key(&empty).map(|_| ()),
            Err(LimitError::NoCredentials)
        );
    }

    #[test]
    fn expired_claude_token_is_refused_locally() {
        let home = temp_home("claude-expired");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            claude_credentials_path(&home),
            r#"{"claudeAiOauth":{"accessToken":"tok-expired","expiresAt":1000,"subscriptionType":"max"}}"#,
        )
        .unwrap();
        assert_eq!(
            load_claude_credential(&home, NOW).map(|_| ()),
            Err(LimitError::Expired)
        );
        let fresh = load_claude_credential(&home, 500).unwrap();
        assert_eq!(fresh.plan.as_deref(), Some("max"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn unreadable_credentials_say_only_the_file_name() {
        let home = temp_home("bad-json");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            codex_auth_path(&home),
            r#"{"tokens": {"access_token": "SECRET-XYZ""#,
        )
        .unwrap();
        let err = load_codex_credential(&home).unwrap_err();
        assert_eq!(err, LimitError::BadCredentials("auth.json".into()));
        assert!(!format!("{err:?}").contains("SECRET-XYZ"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn debug_of_errors_and_secrets_never_shows_a_token() {
        let secret = Secret::new("sk-ant-very-secret");
        assert!(!format!("{secret:?}").contains("very-secret"));
        let cred = parse_codex_credential(
            &serde_json::from_str::<Value>(
                r#"{"tokens":{"access_token":"tok-codex-42","account_id":"acc"}}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!format!("{cred:?}").contains("tok-codex-42"));
        for e in [
            LimitError::Unauthorized,
            LimitError::Network("error de conexión".into()),
            LimitError::UnexpectedResponse("JSON no válido".into()),
        ] {
            assert!(!format!("{e:?} {e}").contains("tok-codex-42"));
        }
    }

    #[test]
    fn snapshots_carry_source_agent_and_one_row_per_window() {
        let l = parse_opencode_usage(OPENCODE_OK, NOW).unwrap();
        let rows = snapshots(&l);
        assert_eq!(rows.len(), 3);
        assert!(rows
            .iter()
            .all(|r| r.agent == Agent::OpenCode && r.ts_ms == NOW));
        assert!(rows.iter().all(|r| r.source == "opencode-api"));
        assert_eq!(rows[0].window, "five_hour");
    }

    #[test]
    fn record_stores_good_reads_and_is_idempotent() {
        let store = Store::open_in_memory().unwrap();
        let l = parse_codex_usage(CODEX_OK, NOW).unwrap();
        assert_eq!(record(&store, &l).unwrap(), 1);
        assert_eq!(record(&store, &l).unwrap(), 0, "same read twice is not new");
        let latest = store.latest_rate_limits().unwrap();
        assert!(latest
            .iter()
            .any(|s| s.agent == Agent::Codex && s.source == "codex-api"));
    }
}
