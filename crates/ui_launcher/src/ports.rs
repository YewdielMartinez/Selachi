//! The local address a dev server announces in its output, and the port clash it reports.
//!
//! [`url_in_line`] reads one line of terminal output (ANSI already stripped or not) and returns
//! the first local URL it announces: `http://localhost:5173`, `http://127.0.0.1:8000`,
//! `Listening on 0.0.0.0:3000`, `Now listening on: https://localhost:7001`... A wildcard host
//! (`0.0.0.0`, `[::]`, `::`) becomes `localhost`, the address the browser can open. URLs that
//! point elsewhere (a LAN IP, a public site) are not the server the launcher started: they are
//! ignored. [`port_in_use`] recognises the usual "address already in use" failures and the port
//! they name, when the line names one.
//!
//! [`scan`] checks a whole block line by line and prefers a URL over a clash: a server that fell
//! back to the next port (vite does) prints the URL after the error. Pure, no allocations beyond
//! the returned strings.

/// The port a "already in use" line named, when it names one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortInUse {
    pub port: Option<u16>,
}

/// What one block of output announced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// The local URL the server listens on (first one seen).
    Url(String),
    /// A bind failed because something else holds the port.
    PortInUse(PortInUse),
}

/// The first local URL announced in `line`.
pub fn url_in_line(line: &str) -> Option<String> {
    let text = strip_ansi(line);
    find_scheme_url(&text).or_else(|| find_bare_address(&text))
}

/// The port clash announced in `line`, if any.
pub fn port_in_use(line: &str) -> Option<PortInUse> {
    let text = strip_ansi(line);
    let lower = text.to_ascii_lowercase();
    let clash = lower.contains("eaddrinuse")
        || lower.contains("already in use")
        || lower.contains("only one usage of each socket address")
        || lower.contains("port is already allocated")
        || lower.contains("bind failed")
        || lower.contains("failed to bind");
    if !clash {
        return None;
    }
    Some(PortInUse {
        port: named_port(&text),
    })
}

/// What `text` (several lines; a whole command's output) announced. A URL wins over a clash:
/// when the server retried and bound another port, both are in the output and the URL is true.
pub fn scan(text: &str) -> Option<Signal> {
    let mut clash = None;
    for line in text.lines() {
        if let Some(url) = url_in_line(line) {
            return Some(Signal::Url(url));
        }
        if clash.is_none() {
            clash = port_in_use(line);
        }
    }
    clash.map(Signal::PortInUse)
}

/// Removes ANSI escape sequences and keeps what a carriage return left on the line.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek().copied() {
                // CSI: ESC [ ... final byte in 0x40..=0x7e.
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL or ST (ESC \).
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\u{7}' {
                            break;
                        }
                        if ch == '\u{1b}' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                // ESC ( / ) / # / % + one byte (character set selection).
                Some('(') | Some(')') | Some('#') | Some('%') => {
                    chars.next();
                    chars.next();
                }
                // Any other two-byte escape.
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\r' => out.clear(),
            _ => out.push(c),
        }
    }
    out
}

/// A `http(s)://` URL whose host is this machine.
fn find_scheme_url(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(start) = ["https://", "http://"]
        .iter()
        .filter_map(|p| lower[from..].find(p).map(|i| from + i))
        .min()
    {
        let scheme = if lower[start..].starts_with("https://") {
            "https"
        } else {
            "http"
        };
        let rest_at = start + scheme.len() + 3;
        let end = text[rest_at..]
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`' | '\''))
            .map_or(text.len(), |i| rest_at + i);
        let raw = text[rest_at..end].trim_end_matches(|c: char| {
            matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}')
        });
        let authority_end = raw.find(['/', '?', '#']).unwrap_or(raw.len());
        let authority = &raw[..authority_end];
        if let Some(host) = local_host(authority) {
            let tail = &raw[authority_end..];
            return Some(format!("{scheme}://{host}{tail}"));
        }
        from = end.max(start + 1);
    }
    None
}

/// A scheme-less `host:port` (what `Listening on 0.0.0.0:3000` prints) whose host is local.
fn find_bare_address(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let token = token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '{' | '}' | '<' | '>' | ',' | ';' | '\'' | '"' | '`')
        });
        if token.starts_with("http://") || token.starts_with("https://") {
            continue;
        }
        if let Some(host) = local_host(token) {
            return Some(format!("http://{host}"));
        }
    }
    None
}

/// The normalised `host[:port]` of `authority` when it points at this machine.
fn local_host(authority: &str) -> Option<String> {
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if authority.is_empty() {
        return None;
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = after.strip_prefix(':')?;
        (host, Some(port))
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        // `:3000` or `:::3000` is a bind error's notation, not a host to open.
        if host.is_empty() || host.contains(':') {
            return None;
        }
        (host, port)
    };
    if host.is_empty() {
        return None;
    }
    if let Some(port) = port {
        let port: u16 = port.parse().ok()?;
        if port == 0 {
            return None;
        }
    }
    let host = match host.to_ascii_lowercase().as_str() {
        "0.0.0.0" | "::" | "::1" => "localhost".to_string(),
        "localhost" => "localhost".to_string(),
        h if h.starts_with("127.") => h.to_string(),
        _ => return None,
    };
    Some(match port {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// The port named in a clash line: `:3000`, `:::3000`, `port 3000` or `('127.0.0.1', 8000)`.
fn named_port(text: &str) -> Option<u16> {
    let lower = text.to_ascii_lowercase();
    if let Some(rest) = lower
        .find("port ")
        .map(|i| &lower[i + "port ".len()..])
    {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(port) = digits.parse()
            && port != 0
        {
            return Some(port);
        }
    }
    let bytes = text.as_bytes();
    let mut found = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] == b':' {
                j += 1;
            }
            let start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start {
                let port = text[start..j].parse::<u16>().ok();
                if let Some(port) = port.filter(|p| *p != 0) {
                    found = Some(port);
                }
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    found.or_else(|| {
        // Bind errors that name the port without a `:`: `('127.0.0.1', 8000)`. A real listener
        // port is never privileged, so the errno and the digits of the address are skipped.
        let mut run_start = None;
        for (i, b) in bytes.iter().enumerate() {
            if b.is_ascii_digit() {
                run_start.get_or_insert(i);
            } else if let Some(start) = run_start.take()
                && let Ok(port) = text[start..i].parse::<u16>()
                && port >= 1024
            {
                return Some(port);
            }
        }
        if let Some(start) = run_start {
            return text[start..].parse::<u16>().ok().filter(|p| *p >= 1024);
        }
        None
    })
}
