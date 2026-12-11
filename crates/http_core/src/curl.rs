//! `curl` text in both directions: "copy as curl" for a [`PreparedRequest`], and reading a
//! `curl` command (copied from a chat, a README or a terminal) back into a [`Request`].
//!
//! The generated single line quotes values with `'` (`'` escaped as `'\''`), so a JSON body with
//! double quotes survives. This is meant for the user's clipboard, so it is **not** masked: it is
//! the request they just wrote.
//!
//! [`from_curl`] understands the flags people actually paste: `-X`/`--request`, the URL,
//! `-H`/`--header`, `-d`/`--data*`/`--json`, `-u`/`--user` and the line continuations of bash
//! (`\`), cmd (`^`) and PowerShell (`` ` ``). Everything else is ignored rather than rejected, so a
//! `curl -sL --compressed …` still loads.

use crate::client::PreparedRequest;
use crate::parse::Request;

pub fn to_curl(request: &PreparedRequest) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3 + request.headers.len());
    parts.push(format!("curl -X {}", request.method));
    parts.push(quote(&request.url));
    for (name, value) in &request.headers {
        parts.push("-H".to_string());
        parts.push(quote(&format!("{name}: {value}")));
    }
    if let Some(body) = &request.body
        && !body.is_empty()
    {
        parts.push("--data-raw".to_string());
        parts.push(quote(&String::from_utf8_lossy(body)));
    }
    parts.join(" ")
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Reads a `curl` command into a [`Request`]. `None` when the text is not a curl command or has no
/// URL.
pub fn from_curl(text: &str) -> Option<Request> {
    let tokens = tokenize(&join_continuations(text));
    let mut tokens = tokens.into_iter().peekable();
    // A pasted prompt (`$ curl …`) is harmless.
    while matches!(tokens.peek().map(String::as_str), Some("$" | ">" | "PS>")) {
        tokens.next();
    }
    let command = tokens.next()?;
    let command = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&command)
        .to_ascii_lowercase();
    if command != "curl" && command != "curl.exe" {
        return None;
    }
    let tokens: Vec<String> = tokens.collect();

    let mut method: Option<String> = None;
    let mut url: Option<String> = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut data: Vec<String> = Vec::new();
    let mut json_body = false;
    let mut get_flag = false;
    let mut head = false;
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if token == "--" {
            // Everything after `--` is a positional argument (the URL).
            if url.is_none()
                && let Some(next) = tokens.get(i + 1)
            {
                url = Some(next.clone());
            }
            break;
        }
        if let Some(rest) = token.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (rest, None),
            };
            match name {
                "request" => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        method = Some(value.to_ascii_uppercase());
                    }
                }
                "url" => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        url = Some(value);
                    }
                }
                "header" => {
                    if let Some(value) = value(inline, &tokens, &mut i)
                        && let Some(header) = header(&value)
                    {
                        headers.push(header);
                    }
                }
                "data" | "data-raw" | "data-binary" | "data-ascii" | "data-urlencode" => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        data.push(value);
                    }
                }
                "json" => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        data.push(value);
                        json_body = true;
                    }
                }
                "user" => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        headers.push(basic_auth(&value));
                    }
                }
                "get" => {
                    get_flag = true;
                    i += 1;
                }
                "head" => {
                    head = true;
                    i += 1;
                }
                "user-agent" | "cookie" | "referer" | "proxy" | "output" | "write-out"
                | "max-time" | "connect-timeout" | "retry" | "cacert" | "cert" | "key"
                | "resolve" | "form" => {
                    let _ = value(inline, &tokens, &mut i);
                }
                _ => i += 1,
            }
            continue;
        }
        if token.len() > 1 && token.starts_with('-') {
            let rest = &token[1..];
            let flag = rest.chars().next().unwrap_or('-');
            let inline = &rest[flag.len_utf8()..];
            let inline = (!inline.is_empty()).then_some(inline);
            match flag {
                'X' => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        method = Some(value.to_ascii_uppercase());
                    }
                }
                'H' => {
                    if let Some(value) = value(inline, &tokens, &mut i)
                        && let Some(header) = header(&value)
                    {
                        headers.push(header);
                    }
                }
                'd' => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        data.push(value);
                    }
                }
                'u' => {
                    if let Some(value) = value(inline, &tokens, &mut i) {
                        headers.push(basic_auth(&value));
                    }
                }
                'G' => {
                    get_flag = true;
                    i += 1;
                }
                'I' => {
                    head = true;
                    i += 1;
                }
                'A' | 'b' | 'e' | 'o' | 'w' | 'F' | 'T' | 'm' | 'x' => {
                    let _ = value(inline, &tokens, &mut i);
                }
                // Ignored flags without a value (`-s`, `-L`, `-k`, combined `-sS`...).
                _ => i += 1,
            }
            continue;
        }
        if url.is_none() {
            url = Some(token.to_string());
        }
        i += 1;
    }

    let url = url?;
    let method = method.unwrap_or_else(|| {
        if head {
            "HEAD".to_string()
        } else if !data.is_empty() && !get_flag {
            "POST".to_string()
        } else {
            "GET".to_string()
        }
    });
    if json_body
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
    }
    let body = (!data.is_empty()).then(|| data.join("&"));
    Some(Request {
        name: None,
        method,
        url,
        headers,
        body,
        line: 0,
        vars: Vec::new(),
        asserts: Vec::new(),
        oauth2: None,
    })
}

/// Joins the physical lines split by the shell continuation of bash / PowerShell (`\`, `` ` ``) or
/// cmd (`^`).
fn join_continuations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let line = line.trim_end();
        let (content, more) = split_continuation(line);
        out.push_str(content);
        out.push(if more { ' ' } else { '\n' });
    }
    out
}

fn split_continuation(line: &str) -> (&str, bool) {
    if let Some(before) = line.strip_suffix('\\') {
        // An even number of trailing backslashes is an escaped backslash, not a continuation.
        let count = line.chars().rev().take_while(|c| *c == '\\').count();
        if count % 2 == 1 {
            return (before, true);
        }
    }
    if let Some(before) = line.strip_suffix('^') {
        return (before, true);
    }
    if let Some(before) = line.strip_suffix('`') {
        return (before, true);
    }
    (line, false)
}

/// Splits a command into words, honouring single and double quotes, the backslash escapes of a
/// shell and the PowerShell backtick escape. Unclosed quotes are tolerated (the rest is one word).
fn tokenize(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    word.push(c);
                }
                started = true;
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' || c == '`' {
                    if let Some(next) = chars.next() {
                        word.push(next);
                    }
                } else {
                    word.push(c);
                }
                started = true;
            }
            _ => {
                if c.is_whitespace() {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                } else if c == '\'' || c == '"' {
                    quote = Some(c);
                    started = true;
                } else if c == '\\' || c == '`' {
                    if let Some(next) = chars.next() {
                        word.push(next);
                    }
                    started = true;
                } else {
                    word.push(c);
                    started = true;
                }
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// Next value of an option: the attached `=value` / `-Xvalue`, else the following word.
fn value(inline: Option<&str>, tokens: &[String], i: &mut usize) -> Option<String> {
    if let Some(value) = inline {
        *i += 1;
        return Some(value.to_string());
    }
    let value = tokens.get(*i + 1)?.clone();
    *i += 2;
    Some(value)
}

fn header(text: &str) -> Option<(String, String)> {
    let (name, value) = text.split_once(':')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some((name.to_string(), value.trim_start().to_string()))
}

fn basic_auth(user_pass: &str) -> (String, String) {
    (
        "Authorization".to_string(),
        format!("Basic {}", crate::postman::base64(user_pass)),
    )
}
