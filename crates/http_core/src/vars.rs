//! Variable substitution: `{{name}}` (recursive, last definition wins) and the dynamic values the
//! REST Client offers: `{{$timestamp}}`, `{{$guid}}` and `{{$randomInt a b}}`.
//!
//! [`Dynamic`] is injectable so the tests are deterministic; [`Dynamic::now`] is the real clock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::client::PreparedRequest;
use crate::parse::{Request, Var};

/// Deepest chain of variables resolved before the rest is left literal (guards `a = {{b}}`,
/// `b = {{a}}`).
const MAX_DEPTH: usize = 16;

/// Counter that keeps two GUIDs requested in the same nanosecond distinct.
static GUID_SEQ: AtomicU64 = AtomicU64::new(0);

/// The values of a dynamic substitution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dynamic {
    /// `{{$timestamp}}`: Unix seconds.
    pub timestamp: i64,
    /// `{{$guid}}`: a fresh GUID.
    pub guid: String,
    /// Seed for `{{$randomInt a b}}` (deterministic in tests).
    pub rand_int: u64,
}

impl Dynamic {
    pub fn now() -> Self {
        Self {
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            guid: fresh_guid(),
            rand_int: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
        }
    }

    /// A fixed value for tests and previews.
    pub fn fixed(timestamp: i64, rand_int: u64, guid: impl Into<String>) -> Self {
        Self {
            timestamp,
            guid: guid.into(),
            rand_int,
        }
    }
}

/// Variable pairs, lowest precedence first. A later pair overrides an earlier one with the same
/// name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolver {
    pairs: Vec<(String, String)>,
}

impl Resolver {
    /// Globals, then the active environment, then the request's own variables.
    pub fn new(globals: &[Var], env: &[Var], request: &[Var]) -> Self {
        let mut pairs = Vec::with_capacity(globals.len() + env.len() + request.len());
        for var in globals.iter().chain(env).chain(request) {
            pairs.push((var.name.clone(), var.value.clone()));
        }
        Self { pairs }
    }

    pub fn pairs(&self) -> &[(String, String)] {
        &self.pairs
    }

    pub fn substitute(&self, text: &str) -> String {
        substitute_with(text, &self.pairs, &Dynamic::now())
    }

    pub fn substitute_with(&self, text: &str, dynamic: &Dynamic) -> String {
        substitute_with(text, &self.pairs, dynamic)
    }
}

/// Substitutes with the real clock.
pub fn substitute(text: &str, vars: &[(String, String)]) -> String {
    substitute_with(text, vars, &Dynamic::now())
}

/// Substitutes with an injectable clock and GUID. Unknown `{{...}}` placeholders stay literal.
pub fn substitute_with(text: &str, vars: &[(String, String)], dynamic: &Dynamic) -> String {
    resolve(text, vars, dynamic, 0)
}

/// Builds the request that actually goes on the wire, substituting URL, headers and body.
pub fn build_request(request: &Request, resolver: &Resolver) -> PreparedRequest {
    build_request_with(request, resolver, &Dynamic::now())
}

pub fn build_request_with(
    request: &Request,
    resolver: &Resolver,
    dynamic: &Dynamic,
) -> PreparedRequest {
    let url = resolver.substitute_with(&request.url, dynamic);
    let headers = request
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), resolver.substitute_with(value, dynamic)))
        .collect();
    let body = request
        .body
        .as_ref()
        .map(|body| resolver.substitute_with(body, dynamic).into_bytes());
    PreparedRequest {
        method: request.method.clone(),
        url,
        headers,
        body,
    }
}

fn lookup<'a>(name: &str, vars: &'a [(String, String)]) -> Option<&'a str> {
    vars.iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn resolve(text: &str, vars: &[(String, String)], dynamic: &Dynamic, depth: usize) -> String {
    if depth >= MAX_DEPTH {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = after[..end].trim();
        out.push_str(&evaluate(inner, vars, dynamic, depth));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn evaluate(inner: &str, vars: &[(String, String)], dynamic: &Dynamic, depth: usize) -> String {
    if let Some(expr) = inner.strip_prefix('$') {
        return dynamic_value(expr, dynamic).unwrap_or_else(|| format!("{{{{{inner}}}}}"));
    }
    match lookup(inner, vars) {
        Some(value) => resolve(value, vars, dynamic, depth + 1),
        None => format!("{{{{{inner}}}}}"),
    }
}

fn dynamic_value(expr: &str, dynamic: &Dynamic) -> Option<String> {
    let (name, args) = match expr.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, rest.trim()),
        None => (expr, ""),
    };
    match name {
        "timestamp" => Some(dynamic.timestamp.to_string()),
        "guid" | "uuid" => Some(dynamic.guid.clone()),
        "randomInt" => random_int(args, dynamic.rand_int),
        _ => None,
    }
}

fn random_int(args: &str, seed: u64) -> Option<String> {
    let mut parts = args.split_whitespace();
    let a: i64 = parts.next()?.parse().ok()?;
    let b: i64 = parts.next()?.parse().ok()?;
    let (low, high) = if a <= b { (a, b) } else { (b, a) };
    let span = high.checked_sub(low)?.checked_add(1)?;
    let span = u64::try_from(span).ok().filter(|s| *s > 0)?;
    let value = low + i64::try_from(seed % span).ok()?;
    Some(value.to_string())
}

fn fresh_guid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = GUID_SEQ.fetch_add(1, Ordering::Relaxed);
    let high = splitmix(nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let low = splitmix(high ^ 0xD1B5_4A32_D192_ED03);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&high.to_le_bytes());
    bytes[8..].copy_from_slice(&low.to_le_bytes());
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}{}{}{}-{}{}-{}{}-{}{}-{}{}{}{}{}{}",
        hex[0],
        hex[1],
        hex[2],
        hex[3],
        hex[4],
        hex[5],
        hex[6],
        hex[7],
        hex[8],
        hex[9],
        hex[10],
        hex[11],
        hex[12],
        hex[13],
        hex[14],
        hex[15]
    )
}

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}
