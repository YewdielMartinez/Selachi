//! The `.http` / `.rest` parser.
//!
//! It follows the layout of the VS Code REST Client, which is what people already have on disk:
//!
//! ```text
//! @base = http://localhost:3000
//!
//! # @name health
//! GET {{base}}/health
//!
//! ### create user
//! # @name create_user
//! POST {{base}}/users
//! Content-Type: application/json
//!
//! { "name": "Ada" }
//! ```
//!
//! Requests are separated by a line that starts with `###` (the trailing text is a title for the
//! next request); `# @name x` names one; `@name = value` before a request is a global variable and
//! inside a request block a request variable. Everything after the first blank line is the body,
//! so `#` lines inside JSON are kept verbatim.

/// A `@name = value` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Var {
    pub name: String,
    pub value: String,
}

/// One request of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// `# @name x`, or the title after `###`.
    pub name: Option<String>,
    /// Upper-case HTTP method (`GET`, `POST`, ...).
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// 0-based line of the method + URL line.
    pub line: usize,
    /// `@var = value` lines declared inside this request's block.
    pub vars: Vec<Var>,
    /// `# @assert ...` comment lines (see [`crate::assertions`]).
    pub asserts: Vec<String>,
    /// `# @oauth2 ...` comment line: OAuth2 client credentials (see [`crate::auth`]).
    pub oauth2: Option<crate::auth::OAuth2>,
}

impl Request {
    /// A short display name when the file does not give one: `GET /health`.
    pub fn display_name(&self) -> String {
        if let Some(name) = &self.name
            && !name.trim().is_empty()
        {
            return name.trim().to_string();
        }
        let url = self
            .url
            .split(['?', '#'])
            .next()
            .unwrap_or(self.url.as_str());
        let path = match url.split_once("://") {
            Some((_, rest)) => rest.find('/').map_or("/", |slash| &rest[slash..]),
            None => url,
        };
        format!("{} {}", self.method, path.trim())
    }
}

/// A parsed file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpFile {
    /// `@var = value` lines before the first request.
    pub globals: Vec<Var>,
    pub requests: Vec<Request>,
}

/// HTTP methods understood on a request line.
const METHODS: [&str; 9] = [
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE", "CONNECT",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Comments, variables and blank lines before the method line.
    Leading,
    Headers,
    Body,
}

struct Builder {
    method: String,
    url: String,
    name: Option<String>,
    headers: Vec<(String, String)>,
    body: String,
    line: usize,
    vars: Vec<Var>,
    asserts: Vec<String>,
    oauth2: Option<crate::auth::OAuth2>,
    started_body: bool,
}

impl Builder {
    fn finish(self) -> Option<Request> {
        if self.method.is_empty() || self.url.is_empty() {
            return None;
        }
        let mut body = self.body;
        if body.ends_with('\n') {
            body.pop();
        }
        let body = if body.is_empty() { None } else { Some(body) };
        Some(Request {
            name: self.name,
            method: self.method,
            url: self.url,
            headers: self.headers,
            body,
            line: self.line,
            vars: self.vars,
            asserts: self.asserts,
            oauth2: self.oauth2,
        })
    }
}

/// Parses a `.http` / `.rest` file. Never fails: malformed lines are skipped.
pub fn parse(text: &str) -> HttpFile {
    let mut file = HttpFile::default();
    let mut current: Option<Builder> = None;
    let mut phase = Phase::Leading;
    let mut block_title: Option<String> = None;
    let mut pending_name: Option<String> = None;
    let mut pending_asserts: Vec<String> = Vec::new();
    let mut pending_oauth2: Option<crate::auth::OAuth2> = None;

    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim_start();

        if trimmed.starts_with("###") {
            if let Some(request) = current.take().and_then(Builder::finish) {
                file.requests.push(request);
            }
            phase = Phase::Leading;
            let title = trimmed.trim_start_matches('#').trim();
            block_title = (!title.is_empty()).then(|| title.to_string());
            pending_name = None;
            pending_asserts.clear();
            pending_oauth2 = None;
            continue;
        }

        if phase != Phase::Body {
            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                if let Some((key, rest)) = directive(trimmed) {
                    match (current.as_mut(), phase, key) {
                        (Some(builder), Phase::Headers, "assert") => builder.asserts.push(rest),
                        (Some(builder), Phase::Headers, "oauth2") => {
                            builder.oauth2 = crate::auth::OAuth2::parse(&rest);
                        }
                        (_, _, "assert") => pending_asserts.push(rest),
                        (_, _, "oauth2") => pending_oauth2 = crate::auth::OAuth2::parse(&rest),
                        _ => {}
                    }
                    continue;
                }
                if let Some(name) = at_name(trimmed) {
                    match current.as_mut() {
                        Some(builder) if phase == Phase::Headers => builder.name = Some(name),
                        _ => pending_name = Some(name),
                    }
                }
                continue;
            }

            if let Some(var) = parse_var(trimmed) {
                match current.as_mut() {
                    Some(builder) if phase == Phase::Headers => builder.vars.push(var),
                    _ => file.globals.push(var),
                }
                continue;
            }
        }

        if phase == Phase::Leading {
            if let Some((method, url)) = request_line(trimmed) {
                if let Some(request) = current.take().and_then(Builder::finish) {
                    file.requests.push(request);
                }
                current = Some(Builder {
                    method,
                    url,
                    name: pending_name.take().or_else(|| block_title.take()),
                    headers: Vec::new(),
                    body: String::new(),
                    line: idx,
                    vars: Vec::new(),
                    asserts: std::mem::take(&mut pending_asserts),
                    oauth2: pending_oauth2.take(),
                    started_body: false,
                });
                phase = Phase::Headers;
            }
            continue;
        }

        let Some(builder) = current.as_mut() else {
            phase = Phase::Leading;
            continue;
        };

        if phase == Phase::Headers {
            if trimmed.is_empty() {
                phase = Phase::Body;
                builder.started_body = true;
                continue;
            }
            if let Some((method, url)) = request_line(trimmed) {
                if let Some(request) = current.take().and_then(Builder::finish) {
                    file.requests.push(request);
                }
                current = Some(Builder {
                    method,
                    url,
                    name: pending_name.take().or_else(|| block_title.take()),
                    headers: Vec::new(),
                    body: String::new(),
                    line: idx,
                    vars: Vec::new(),
                    asserts: std::mem::take(&mut pending_asserts),
                    oauth2: pending_oauth2.take(),
                    started_body: false,
                });
                phase = Phase::Headers;
                continue;
            }
            if let Some((name, value)) = header_line(line) {
                builder.headers.push((name, value));
                continue;
            }
            // A non-header line without a preceding blank starts the body anyway.
            builder.started_body = true;
            phase = Phase::Body;
        }

        if phase == Phase::Body && builder.started_body {
            builder.body.push_str(line);
            builder.body.push('\n');
        }
    }

    if let Some(request) = current.take().and_then(Builder::finish) {
        file.requests.push(request);
    }
    file
}

pub(crate) fn request_line(line: &str) -> Option<(String, String)> {
    let mut parts = line.splitn(2, char::is_whitespace);
    let method = parts.next()?.trim();
    if method.is_empty() || !METHODS.contains(&method.to_ascii_uppercase().as_str()) {
        return None;
    }
    let mut url = parts.next()?.trim();
    if url.is_empty() {
        return None;
    }
    if let Some(stripped) = url.strip_suffix("HTTP/1.1") {
        url = stripped.trim_end();
    }
    if url.is_empty() {
        return None;
    }
    Some((method.to_ascii_uppercase(), url.to_string()))
}

pub(crate) fn header_line(line: &str) -> Option<(String, String)> {
    let (name, value) = line.split_once(':')?;
    let name = name.trim();
    if name.is_empty()
        || name.contains(char::is_whitespace)
        || name.starts_with('#')
        || name.starts_with("//")
    {
        return None;
    }
    Some((name.to_string(), value.trim().to_string()))
}

fn parse_var(line: &str) -> Option<Var> {
    let rest = line.strip_prefix('@')?;
    let (name, value) = rest.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    Some(Var {
        name: name.to_string(),
        value: value.trim().to_string(),
    })
}

fn at_name(line: &str) -> Option<String> {
    let rest = line
        .strip_prefix("//")
        .or_else(|| line.strip_prefix('#'))
        .unwrap_or(line)
        .trim_start();
    let name = rest.strip_prefix("@name")?.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// Rewrites the leading `@var = value` block of a `.http` file from the panel. Only the globals
/// before the first request line are replaced; comments, separators and requests stay verbatim.
pub fn rewrite_globals(text: &str, globals: &[Var]) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut kept: Vec<&str> = Vec::new();
    let mut before_first = true;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim_start();
        if before_first {
            if trimmed.starts_with("###") {
                kept.push(line);
                continue;
            }
            if parse_var(trimmed).is_some() {
                continue;
            }
            if request_line(trimmed).is_some() {
                before_first = false;
            }
            kept.push(line);
        } else {
            kept.push(line);
        }
    }

    let mut out = String::new();
    for var in globals {
        out.push('@');
        out.push_str(&var.name);
        out.push_str(" = ");
        out.push_str(&var.value);
        out.push_str(newline);
    }
    if !globals.is_empty() {
        out.push_str(newline);
    }
    for (index, line) in kept.iter().enumerate() {
        if index > 0 {
            out.push_str(newline);
        }
        out.push_str(line);
    }
    if text.ends_with('\n') && !out.ends_with(newline) {
        out.push_str(newline);
    }
    out
}

/// `# @assert rest` / `// @oauth2 rest`: the comment directives of a request. Returns the key
/// (`assert`, `oauth2`) and the text after it.
pub(crate) fn directive(line: &str) -> Option<(&str, String)> {
    let rest = line
        .strip_prefix("//")
        .or_else(|| line.strip_prefix('#'))?
        .trim_start();
    let rest = rest.strip_prefix('@')?;
    let (key, value) = match rest.split_once(char::is_whitespace) {
        Some((key, value)) => (key, value.trim()),
        None => (rest, ""),
    };
    matches!(key, "assert" | "oauth2").then(|| (key, value.to_string()))
}
