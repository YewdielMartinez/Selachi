//! Auth helpers: OAuth2 client credentials (RFC 6749 4.4) with an in-memory token cache.
//!
//! The configuration lives in the `.http` file as one comment line under the request line:
//!
//! ```text
//! # @oauth2 token_url={{authUrl}}/token client_id={{clientId}} client_secret={{clientSecret}} scope=read write
//! ```
//!
//! Values may use `{{variables}}` (no spaces inside a value); `scope` is last and may contain
//! spaces. Keep the secret in a variable so it stays out of the file.
//!
//! The token is fetched with the same blocking client as every request (the caller runs it on a
//! worker thread), cached in memory until it expires, and injected as `Authorization: Bearer`. The
//! secret and the token are never logged, never put in error messages and never reach the history:
//! [`OAuth2`] and [`Token`] print `***` in `Debug`, and the history masks `Authorization`.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::client::{ClientOptions, PreparedRequest, execute};

/// Seconds before the real expiry at which a cached token is considered stale.
const SKEW_SECS: u64 = 30;
/// Lifetime assumed when the server omits `expires_in`.
const DEFAULT_LIFETIME_SECS: u64 = 3600;
/// Tokens kept in memory.
const CACHE_CAP: usize = 16;

/// OAuth2 client-credentials settings, as written in the file (variables not yet resolved).
#[derive(Clone, PartialEq, Eq, Default)]
pub struct OAuth2 {
    pub token_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub scope: String,
}

impl std::fmt::Debug for OAuth2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuth2")
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .field("client_secret", &"***")
            .field("scope", &self.scope)
            .finish()
    }
}

impl OAuth2 {
    /// Reads the text after `# @oauth2`. `None` when there is no token URL.
    pub fn parse(text: &str) -> Option<Self> {
        let (head, scope) = match text.find("scope=") {
            Some(at) if at == 0 || text[..at].ends_with(char::is_whitespace) => {
                (&text[..at], text[at + 6..].trim())
            }
            _ => (text, ""),
        };
        let mut out = OAuth2 {
            scope: scope.to_string(),
            ..OAuth2::default()
        };
        for pair in head.split_whitespace() {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            match key {
                "token_url" => out.token_url = value.to_string(),
                "client_id" => out.client_id = value.to_string(),
                "client_secret" => out.client_secret = value.to_string(),
                _ => {}
            }
        }
        (!out.token_url.is_empty()).then_some(out)
    }

    /// The text after `# @oauth2` that [`OAuth2::parse`] reads back.
    pub fn to_line(&self) -> String {
        let one = |text: &str| text.replace(['\r', '\n'], " ").replace(' ', "");
        let mut line = format!(
            "token_url={} client_id={} client_secret={}",
            one(&self.token_url),
            one(&self.client_id),
            one(&self.client_secret)
        );
        let scope = self.scope.replace(['\r', '\n'], " ");
        if !scope.trim().is_empty() {
            line.push_str(" scope=");
            line.push_str(scope.trim());
        }
        line
    }

    /// The same settings with every field passed through `f` (variable substitution).
    pub fn map(&self, f: impl Fn(&str) -> String) -> OAuth2 {
        OAuth2 {
            token_url: f(&self.token_url),
            client_id: f(&self.client_id),
            client_secret: f(&self.client_secret),
            scope: f(&self.scope),
        }
    }

    fn cache_key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        (
            &self.token_url,
            &self.client_id,
            &self.client_secret,
            &self.scope,
        )
            .hash(&mut hasher);
        hasher.finish()
    }
}

/// An access token with the instant it stops being usable.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    access_token: String,
    expires_at: Instant,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Token")
            .field("access_token", &"***")
            .finish_non_exhaustive()
    }
}

impl Token {
    pub fn new(access_token: impl Into<String>, expires_at: Instant) -> Self {
        Self {
            access_token: access_token.into(),
            expires_at,
        }
    }

    pub fn access_token(&self) -> &str {
        &self.access_token
    }

    pub fn is_valid_at(&self, now: Instant) -> bool {
        now < self.expires_at
    }

    /// The `Authorization` header this token produces.
    pub fn header(&self) -> (String, String) {
        (
            "Authorization".to_string(),
            format!("Bearer {}", self.access_token),
        )
    }
}

/// Reads a token endpoint response. The error never contains the body (it could echo secrets);
/// only the standard `error` / `error_description` fields are shown.
pub fn token_from_response(status: u16, body: &[u8], now: Instant) -> Result<Token, String> {
    let json: Option<Value> = serde_json::from_slice(body).ok();
    if !(200..300).contains(&status) {
        let field = |name: &str| {
            json.as_ref()
                .and_then(|json| json.get(name))
                .and_then(Value::as_str)
                .map(|text| {
                    secrets_core::redact(text)
                        .chars()
                        .take(160)
                        .collect::<String>()
                })
        };
        let detail = match (field("error"), field("error_description")) {
            (Some(error), Some(description)) => format!(": {error} ({description})"),
            (Some(error), None) => format!(": {error}"),
            _ => String::new(),
        };
        return Err(format!("El servidor de tokens respondió {status}{detail}"));
    }
    let json = json.ok_or("La respuesta del servidor de tokens no es JSON.")?;
    let access = json
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or("La respuesta del servidor de tokens no trae access_token.")?;
    let lifetime = match json.get("expires_in") {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
    .unwrap_or(DEFAULT_LIFETIME_SECS);
    let usable = if lifetime > SKEW_SECS * 2 {
        lifetime - SKEW_SECS
    } else {
        lifetime / 2
    };
    Ok(Token::new(access, now + Duration::from_secs(usable)))
}

fn form_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The token request for resolved settings (`client_secret_post`).
pub fn token_request(config: &OAuth2) -> PreparedRequest {
    let mut body = format!(
        "grant_type=client_credentials&client_id={}&client_secret={}",
        form_encode(&config.client_id),
        form_encode(&config.client_secret)
    );
    if !config.scope.trim().is_empty() {
        body.push_str("&scope=");
        body.push_str(&form_encode(config.scope.trim()));
    }
    PreparedRequest {
        method: "POST".to_string(),
        url: config.token_url.clone(),
        headers: vec![
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("Accept".to_string(), "application/json".to_string()),
        ],
        body: Some(body.into_bytes()),
    }
}

/// Asks the token endpoint for a token. Blocking: run it on a worker thread.
pub fn fetch_token(
    config: &OAuth2,
    options: &ClientOptions,
    cancel: &AtomicBool,
) -> Result<Token, String> {
    if config.token_url.trim().is_empty() || config.client_id.trim().is_empty() {
        return Err("OAuth2: faltan la URL del token o el client id.".to_string());
    }
    let result = execute(&token_request(config), options, cancel)
        .map_err(|error| format!("OAuth2: {error}"))?;
    token_from_response(result.status, &result.body, Instant::now())
}

/// Tokens kept in memory until they expire. Keyed by the full settings, so changing the secret or
/// the scope fetches a new token.
#[derive(Default)]
pub struct TokenCache {
    tokens: Mutex<HashMap<u64, Token>>,
}

impl std::fmt::Debug for TokenCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenCache(..)")
    }
}

impl TokenCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Token>> {
        self.tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A still valid token for `config`.
    pub fn get(&self, config: &OAuth2, now: Instant) -> Option<Token> {
        self.lock()
            .get(&config.cache_key())
            .filter(|token| token.is_valid_at(now))
            .cloned()
    }

    pub fn insert(&self, config: &OAuth2, token: Token) {
        let mut tokens = self.lock();
        let now = Instant::now();
        tokens.retain(|_, token| token.is_valid_at(now));
        if tokens.len() >= CACHE_CAP {
            tokens.clear();
        }
        tokens.insert(config.cache_key(), token);
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// The cached token, or the result of `fetch` (which is then cached).
    pub fn token_for(
        &self,
        config: &OAuth2,
        now: Instant,
        fetch: impl FnOnce() -> Result<Token, String>,
    ) -> Result<Token, String> {
        if let Some(token) = self.get(config, now) {
            return Ok(token);
        }
        let token = fetch()?;
        self.insert(config, token.clone());
        Ok(token)
    }

    /// Fetches (or reuses) the token for the resolved `config` and sets `Authorization` on
    /// `request`, replacing a previous one.
    pub fn apply(
        &self,
        request: &mut PreparedRequest,
        config: &OAuth2,
        options: &ClientOptions,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let token = self.token_for(config, Instant::now(), || {
            fetch_token(config, options, cancel)
        })?;
        set_header(&mut request.headers, token.header());
        Ok(())
    }
}

/// Sets (or replaces, case-insensitively) a header.
pub fn set_header(headers: &mut Vec<(String, String)>, header: (String, String)) {
    match headers
        .iter_mut()
        .find(|(name, _)| name.eq_ignore_ascii_case(&header.0))
    {
        Some(existing) => *existing = header,
        None => headers.push(header),
    }
}

/// The value of an `Authorization: Bearer ...` header, when there is one.
pub fn bearer_of(headers: &[(String, String)]) -> Option<&str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, value)| value.strip_prefix("Bearer "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    fn config() -> OAuth2 {
        OAuth2 {
            token_url: "http://auth/token".into(),
            client_id: "id".into(),
            client_secret: "s3cret".into(),
            scope: "read write".into(),
        }
    }

    #[test]
    fn the_comment_line_round_trips() {
        let line = config().to_line();
        assert_eq!(
            line,
            "token_url=http://auth/token client_id=id client_secret=s3cret scope=read write"
        );
        assert_eq!(OAuth2::parse(&line), Some(config()));
        let no_scope = OAuth2 {
            scope: String::new(),
            ..config()
        };
        assert_eq!(OAuth2::parse(&no_scope.to_line()), Some(no_scope));
        assert_eq!(OAuth2::parse("client_id=x"), None);
    }

    #[test]
    fn variables_survive_the_line() {
        let c = OAuth2::parse(
            "token_url={{u}}/t client_id={{id}} client_secret={{secret}} scope={{s}}",
        )
        .unwrap();
        assert_eq!(c.client_secret, "{{secret}}");
        assert_eq!(c.scope, "{{s}}");
    }

    #[test]
    fn debug_never_prints_the_secret_or_the_token() {
        assert!(!format!("{:?}", config()).contains("s3cret"));
        let token = Token::new("tok123", Instant::now());
        assert!(!format!("{token:?}").contains("tok123"));
    }

    #[test]
    fn the_token_request_is_a_form_post() {
        let request = token_request(&config());
        assert_eq!(request.method, "POST");
        let body = String::from_utf8(request.body.unwrap()).unwrap();
        assert_eq!(
            body,
            "grant_type=client_credentials&client_id=id&client_secret=s3cret&scope=read+write"
        );
        assert_eq!(form_encode("a&b=c/é"), "a%26b%3Dc%2F%C3%A9");
    }

    #[test]
    fn responses_become_tokens_with_a_safety_margin() {
        let now = Instant::now();
        let token = token_from_response(
            200,
            br#"{"access_token":"abc","token_type":"Bearer","expires_in":3600}"#,
            now,
        )
        .unwrap();
        assert_eq!(token.access_token(), "abc");
        assert!(token.is_valid_at(now + Duration::from_secs(3500)));
        assert!(!token.is_valid_at(now + Duration::from_secs(3580)));
        let short =
            token_from_response(200, br#"{"access_token":"abc","expires_in":"20"}"#, now).unwrap();
        assert!(!short.is_valid_at(now + Duration::from_secs(11)));
        let default = token_from_response(200, br#"{"access_token":"abc"}"#, now).unwrap();
        assert!(default.is_valid_at(now + Duration::from_secs(3000)));
    }

    #[test]
    fn failures_are_explained_without_echoing_the_body() {
        let now = Instant::now();
        let error = token_from_response(
            401,
            br#"{"error":"invalid_client","error_description":"bad client","secret":"zzz"}"#,
            now,
        )
        .unwrap_err();
        assert!(error.contains("401") && error.contains("invalid_client"));
        assert!(!error.contains("zzz"));
        assert!(token_from_response(200, b"nope", now).is_err());
        assert!(token_from_response(200, br#"{"x":1}"#, now).is_err());
        assert!(
            token_from_response(500, b"<html>", now)
                .unwrap_err()
                .contains("500")
        );
    }

    #[test]
    fn the_cache_reuses_until_expiry_and_keys_on_the_settings() {
        let cache = TokenCache::new();
        let now = Instant::now();
        let mut calls = 0;
        let mut fetch = |name: &str| {
            calls += 1;
            Ok(Token::new(name, now + Duration::from_secs(60)))
        };
        let a = cache.token_for(&config(), now, || fetch("one")).unwrap();
        let b = cache.token_for(&config(), now, || fetch("two")).unwrap();
        assert_eq!(a.access_token(), "one");
        assert_eq!(b.access_token(), "one");
        let other = OAuth2 {
            client_secret: "other".into(),
            ..config()
        };
        let c = cache.token_for(&other, now, || fetch("three")).unwrap();
        assert_eq!(c.access_token(), "three");
        // Past the expiry the token is fetched again.
        let later = now + Duration::from_secs(61);
        let d = cache.token_for(&config(), later, || fetch("four")).unwrap();
        assert_eq!(d.access_token(), "four");
        assert_eq!(calls, 3);
        assert!(
            cache
                .token_for(&OAuth2::default(), now, || Err("boom".into()))
                .is_err()
        );
    }

    #[test]
    fn apply_fetches_once_from_a_local_server_and_injects_the_header() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            // Only one connection is accepted: the second apply must come from the cache.
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let mut request = String::new();
            while !request.contains("scope=") {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "client closed early");
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            let body = br#"{"access_token":"live-token","expires_in":3600}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            request
        });
        let config = OAuth2 {
            token_url: format!("http://{addr}/token"),
            ..config()
        };
        let cache = TokenCache::new();
        let cancel = AtomicBool::new(false);
        let mut request = PreparedRequest {
            method: "GET".into(),
            url: "http://api/x".into(),
            headers: vec![("authorization".into(), "old".into())],
            body: None,
        };
        cache
            .apply(&mut request, &config, &ClientOptions::default(), &cancel)
            .unwrap();
        assert_eq!(
            request.headers,
            vec![("Authorization".into(), "Bearer live-token".into())]
        );
        let mut second = request.clone();
        second.headers.clear();
        cache
            .apply(&mut second, &config, &ClientOptions::default(), &cancel)
            .unwrap();
        assert_eq!(bearer_of(&second.headers), Some("live-token"));
        let seen = server.join().unwrap();
        assert!(seen.starts_with("POST /token"));
        assert!(seen.contains("grant_type=client_credentials"));
        assert_eq!(cache.len(), 1);
    }
}
