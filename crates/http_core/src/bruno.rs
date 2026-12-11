//! Bruno (`.bru`) import: one file, or a folder / a list of files (the relative path gives the
//! `Carpeta / Petición` name, like the other importers).
//!
//! A `.bru` file is a list of blocks (`name { ... }`, the closing brace at column 0):
//!
//! ```text
//! meta { name: Get user, seq: 2 }
//! get { url: https://x/users/:id, body: none, auth: bearer }
//! params:query { limit: 10, ~off: 1 }      # `~` disables a line
//! params:path { id: 5 }
//! headers { Accept: application/json }
//! auth:bearer { token: {{token}} }
//! body:json { ... }                        # also body:text, body:xml, body:form-urlencoded
//! vars:pre-request { x: 1 }
//! assert { res.status: eq 200 }
//! ```
//!
//! Files without a method block are ignored, except `environments/*.bru` whose `vars` become
//! globals. Only text bodies are imported.

use std::collections::BTreeMap;

use crate::import::{Format, Imported, push_header};
use crate::parse::{HttpFile, Request, Var};
use crate::postman::base64;

const METHODS: [&str; 9] = [
    "get", "post", "put", "patch", "delete", "head", "options", "trace", "connect",
];
/// Files read from one import.
const MAX_FILES: usize = 2000;

/// One parsed `.bru` file.
#[derive(Debug, Clone, Default)]
pub struct Bru {
    pub name: Option<String>,
    pub seq: f64,
    /// `None` for a file without a method block (collection / folder / environment files).
    pub request: Option<Request>,
    /// The `vars { }` block of an environment file.
    pub env_vars: Vec<Var>,
}

struct Block {
    name: String,
    lines: Vec<String>,
}

fn blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut current: Option<(Block, &'static str)> = None;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        match &mut current {
            Some((block, close)) => {
                if line.trim_end() == *close {
                    out.push(current.take().map(|(block, _)| block).unwrap_or(Block {
                        name: String::new(),
                        lines: Vec::new(),
                    }));
                } else {
                    block.lines.push(line.to_string());
                }
            }
            None => {
                if line.starts_with(char::is_whitespace) {
                    continue;
                }
                let trimmed = line.trim_end();
                let (head, close) = if let Some(head) = trimmed.strip_suffix('{') {
                    (head, "}")
                } else if let Some(head) = trimmed.strip_suffix('[') {
                    (head, "]")
                } else {
                    continue;
                };
                let name = head.trim();
                if !name.is_empty() && !name.contains(char::is_whitespace) {
                    current = Some((
                        Block {
                            name: name.to_string(),
                            lines: Vec::new(),
                        },
                        close,
                    ));
                }
            }
        }
    }
    out
}

/// `key: value` lines that are not disabled (`~key`), in order.
fn dict(block: &Block) -> Vec<(String, String)> {
    block
        .lines
        .iter()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('~') {
                return None;
            }
            let (key, value) = line.split_once(':')?;
            let key = key.trim();
            (!key.is_empty()).then(|| (key.to_string(), value.trim().to_string()))
        })
        .collect()
}

fn get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// The raw text of a body block: the 2-space indent removed, outer blank lines trimmed.
fn body_text(block: &Block) -> String {
    let lines: Vec<&str> = block
        .lines
        .iter()
        .map(|line| {
            line.strip_prefix("  ")
                .or_else(|| line.strip_prefix('\t'))
                .unwrap_or(line)
        })
        .collect();
    lines
        .join("\n")
        .trim_matches(['\n', '\r'])
        .trim_end()
        .to_string()
}

/// Parses one `.bru` file. `None` when it has neither a method block nor an environment `vars`.
pub fn parse_bru(text: &str) -> Option<Bru> {
    let text = text.trim_start_matches('\u{feff}');
    let blocks = blocks(text);
    let find = |name: &str| blocks.iter().find(|block| block.name == name);

    let meta = find("meta").map(dict).unwrap_or_default();
    let name = get(&meta, "name")
        .map(str::to_string)
        .filter(|n| !n.is_empty());
    let seq = get(&meta, "seq")
        .and_then(|seq| seq.parse().ok())
        .unwrap_or(0.0);

    let Some(method_block) = blocks
        .iter()
        .find(|block| METHODS.contains(&block.name.as_str()))
    else {
        let env_vars: Vec<Var> = find("vars")
            .map(dict)
            .unwrap_or_default()
            .into_iter()
            .map(|(name, value)| Var { name, value })
            .collect();
        if env_vars.is_empty() && name.is_none() {
            return None;
        }
        return Some(Bru {
            name,
            seq,
            request: None,
            env_vars,
        });
    };

    let head = dict(method_block);
    let mut url = get(&head, "url").unwrap_or("").to_string();
    if url.is_empty() {
        return None;
    }
    let mut vars: Vec<Var> = Vec::new();

    // Path params: `/users/:id` with `params:path { id: 5 }`.
    for (key, value) in find("params:path").map(dict).unwrap_or_default() {
        let marker = format!(":{key}");
        if let Some(at) = find_segment(&url, &marker) {
            url.replace_range(at..at + marker.len(), &format!("{{{{{key}}}}}"));
            vars.push(Var { name: key, value });
        }
    }
    // Query params not already in the URL.
    let queries = find("params:query").map(dict).unwrap_or_default();
    let present: Vec<String> = url
        .split_once('?')
        .map(|(_, query)| {
            query
                .split('&')
                .map(|pair| pair.split('=').next().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default();
    let extra: Vec<String> = queries
        .iter()
        .filter(|(key, _)| !present.contains(key))
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    if !extra.is_empty() {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&extra.join("&"));
    }

    let mut headers: Vec<(String, String)> = find("headers").map(dict).unwrap_or_default();

    // Auth.
    let auth_mode = get(&head, "auth").unwrap_or("");
    if !matches!(auth_mode, "none" | "inherit")
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
    {
        if let Some(block) = find("auth:bearer") {
            let token = get(&dict(block), "token").unwrap_or("").to_string();
            headers.push(("Authorization".into(), format!("Bearer {token}")));
        } else if let Some(block) = find("auth:basic") {
            let pairs = dict(block);
            let user = get(&pairs, "username").unwrap_or("");
            let pass = get(&pairs, "password").unwrap_or("");
            let value = if user.contains("{{") || pass.contains("{{") {
                format!("Basic {user}:{pass}")
            } else {
                format!("Basic {}", base64(&format!("{user}:{pass}")))
            };
            headers.push(("Authorization".into(), value));
        } else if let Some(block) = find("auth:apikey") {
            let pairs = dict(block);
            let key = get(&pairs, "key").unwrap_or("");
            let value = get(&pairs, "value").unwrap_or("");
            if !key.is_empty() {
                if get(&pairs, "placement") == Some("queryparams") {
                    url.push(if url.contains('?') { '&' } else { '?' });
                    url.push_str(&format!("{key}={value}"));
                } else {
                    headers.push((key.to_string(), value.to_string()));
                }
            }
        }
    }

    // Body.
    let mode = get(&head, "body").unwrap_or("");
    let candidates = [
        ("json", "body:json", "application/json"),
        ("text", "body:text", "text/plain"),
        ("xml", "body:xml", "application/xml"),
        (
            "formUrlEncoded",
            "body:form-urlencoded",
            "application/x-www-form-urlencoded",
        ),
    ];
    let mut body = None;
    if mode != "none" {
        let chosen = candidates.iter().find(|(m, _, _)| *m == mode).or_else(|| {
            if mode.is_empty() {
                candidates
                    .iter()
                    .find(|(_, block, _)| find(block).is_some())
            } else {
                None
            }
        });
        if let Some((kind, block_name, content_type)) = chosen
            && let Some(block) = find(block_name)
        {
            let text = if *kind == "formUrlEncoded" {
                dict(block)
                    .into_iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("&")
            } else {
                body_text(block)
            };
            if !text.is_empty() {
                push_header(&mut headers, "Content-Type", content_type);
                body = Some(text);
            }
        }
    }

    for (key, value) in find("vars:pre-request").map(dict).unwrap_or_default() {
        vars.push(Var { name: key, value });
    }
    let asserts = find("assert")
        .map(dict)
        .unwrap_or_default()
        .iter()
        .filter_map(|(key, value)| assertion(key, value))
        .collect();

    Some(Bru {
        name: name.clone(),
        seq,
        request: Some(Request {
            name,
            method: method_block.name.to_ascii_uppercase(),
            url,
            headers,
            body,
            line: 0,
            vars,
            asserts,
            oauth2: None,
        }),
        env_vars: Vec::new(),
    })
}

/// Position of `marker` (`:id`) in the path part of `url`, only as a whole segment.
fn find_segment(url: &str, marker: &str) -> Option<usize> {
    let path_end = url.find(['?', '#']).unwrap_or(url.len());
    let mut from = 0;
    while let Some(found) = url[from..path_end].find(marker) {
        let at = from + found;
        let after = url[at + marker.len()..].chars().next();
        if url[..at].ends_with('/') && matches!(after, None | Some('/' | '?' | '#')) {
            return Some(at);
        }
        from = at + marker.len();
    }
    None
}

/// `res.status: eq 200` to `status == 200`; what has no equivalent is dropped.
fn assertion(key: &str, value: &str) -> Option<String> {
    let (op, operand) = match value.split_once(char::is_whitespace) {
        Some((op, rest)) => (op, rest.trim()),
        None => (value, ""),
    };
    let symbol = match op {
        "eq" => "==",
        "neq" => "!=",
        "gt" => ">",
        "gte" => ">=",
        "lt" => "<",
        "lte" => "<=",
        "contains" => "contains",
        "isDefined" => return target(key).map(|t| format!("{t} exists")),
        "isUndefined" => return target(key).map(|t| format!("{t} missing")),
        _ => return None,
    };
    if operand.is_empty() {
        return None;
    }
    Some(format!("{} {symbol} {operand}", target(key)?))
}

fn target(key: &str) -> Option<String> {
    if key == "res.status" {
        return Some("status".to_string());
    }
    if key == "res.responseTime" {
        return Some("time".to_string());
    }
    if let Some(name) = key.strip_prefix("res.headers.") {
        return Some(format!("header {name}"));
    }
    let path = key.strip_prefix("res.body")?;
    (path.starts_with('.') || path.starts_with('[')).then(|| format!("${path}"))
}

/// Converts several `.bru` files. `files` are `(path, text)` with `/` or `\` separators, relative
/// to the chosen folder; folders become `Carpeta / Petición`. `name` names the collection.
pub fn import_bruno(name: &str, files: &[(String, String)]) -> Result<Imported, String> {
    let mut found: Vec<(Vec<String>, f64, Request)> = Vec::new();
    let mut globals: Vec<Var> = Vec::new();
    for (path, text) in files.iter().take(MAX_FILES) {
        let parts: Vec<String> = path
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_string)
            .collect();
        let Some((file_name, folders)) = parts.split_last() else {
            continue;
        };
        let Some(bru) = parse_bru(text) else {
            continue;
        };
        let in_environments = folders
            .last()
            .is_some_and(|folder| folder.eq_ignore_ascii_case("environments"));
        match bru.request {
            Some(mut request) if !in_environments => {
                let stem = file_name.strip_suffix(".bru").unwrap_or(file_name);
                let base = bru.name.clone().unwrap_or_else(|| stem.to_string());
                let mut full = folders.to_vec();
                full.push(base);
                request.name = Some(full.join(" / "));
                found.push((folders.to_vec(), bru.seq, request));
            }
            _ if in_environments => {
                for var in bru.env_vars {
                    if !globals.iter().any(|existing| existing.name == var.name) {
                        globals.push(var);
                    }
                }
            }
            _ => {}
        }
    }
    // Folder by folder, then by `seq`, then by name.
    found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.total_cmp(&b.1))
            .then(a.2.name.cmp(&b.2.name))
    });
    let mut file = HttpFile {
        globals,
        requests: Vec::new(),
    };
    for (index, (_, _, mut request)) in found.into_iter().enumerate() {
        request.line = index;
        file.requests.push(request);
    }
    if file.requests.is_empty() && file.globals.is_empty() {
        return Err(
            "Los archivos .bru no contienen peticiones (se esperaba un bloque get / post / ...)."
                .to_string(),
        );
    }
    let name = match (name.trim(), file.requests.as_slice()) {
        ("", [only]) => only.name.clone().unwrap_or_else(|| "bruno".to_string()),
        ("", _) => "bruno".to_string(),
        (name, _) => name.to_string(),
    };
    Ok(Imported {
        format: Format::Bruno,
        name,
        file,
    })
}

/// Index files by folder for a quick summary (used by tests and the panel message).
pub fn count_by_folder(file: &HttpFile) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for request in &file.requests {
        let name = request.name.as_deref().unwrap_or("");
        let folder = name.rsplit_once(" / ").map_or("", |(folder, _)| folder);
        *out.entry(folder.to_string()).or_insert(0) += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{import_text, to_http};
    use crate::parse::parse;

    const CREATE: &str = r#"meta {
  name: Create user
  type: http
  seq: 2
}

post {
  url: {{base}}/users/:id?x=1
  body: json
  auth: bearer
}

params:query {
  x: 1
  limit: 10
  ~skipped: 1
}

params:path {
  id: 5
}

headers {
  X-Trace: abc
  ~X-Off: 1
}

auth:bearer {
  token: {{token}}
}

body:json {
  {
    "name": "Ada",
    "tags": ["a"]
  }
}

vars:pre-request {
  lang: es
}

assert {
  res.status: eq 201
  res.body.data[0].id: gte 1
  res.headers.content-type: contains json
  res.body.ok: isDefined
  res.body.x: matches foo
}
"#;

    #[test]
    fn a_single_file_is_parsed() {
        let bru = parse_bru(CREATE).unwrap();
        assert_eq!(bru.name.as_deref(), Some("Create user"));
        assert_eq!(bru.seq, 2.0);
        let request = bru.request.unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.url, "{{base}}/users/{{id}}?x=1&limit=10");
        assert_eq!(
            request.vars,
            vec![
                Var {
                    name: "id".into(),
                    value: "5".into()
                },
                Var {
                    name: "lang".into(),
                    value: "es".into()
                }
            ]
        );
        assert_eq!(
            request.headers,
            vec![
                ("X-Trace".to_string(), "abc".to_string()),
                ("Authorization".to_string(), "Bearer {{token}}".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ]
        );
        let body: serde_json::Value =
            serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["name"], "Ada");
        assert_eq!(
            request.asserts,
            vec![
                "status == 201",
                "$.data[0].id >= 1",
                "header content-type contains json",
                "$.ok exists",
            ]
        );
    }

    #[test]
    fn text_bodies_basic_auth_and_apikey() {
        let text = "meta {\n  name: T\n}\n\nput {\n  url: http://x\n  body: text\n}\n\nauth:basic {\n  username: a\n  password: b\n}\n\nbody:text {\n  hello\n  world\n}\n";
        let request = parse_bru(text).unwrap().request.unwrap();
        assert_eq!(request.body.as_deref(), Some("hello\nworld"));
        assert!(
            request
                .headers
                .contains(&("Content-Type".into(), "text/plain".into()))
        );
        assert!(
            request
                .headers
                .contains(&("Authorization".into(), "Basic YTpi".into()))
        );

        let key = "get {\n  url: http://x/y\n}\n\nauth:apikey {\n  key: k\n  value: v\n  placement: queryparams\n}\n";
        assert_eq!(
            parse_bru(key).unwrap().request.unwrap().url,
            "http://x/y?k=v"
        );

        let none = "get {\n  url: http://x\n  auth: none\n}\n\nauth:bearer {\n  token: t\n}\n";
        assert!(parse_bru(none).unwrap().request.unwrap().headers.is_empty());
    }

    #[test]
    fn urls_with_ports_keep_their_colons() {
        let text = "get {\n  url: http://localhost:3000/a/:b\n}\n";
        assert_eq!(
            parse_bru(text).unwrap().request.unwrap().url,
            "http://localhost:3000/a/:b"
        );
    }

    #[test]
    fn non_bruno_text_is_not_a_request() {
        assert!(parse_bru("hello there").is_none());
        assert!(parse_bru("get {\n  body: none\n}\n").is_none());
    }

    #[test]
    fn a_pasted_file_goes_through_import_text() {
        let imported = import_text(CREATE).unwrap();
        assert_eq!(imported.format, Format::Bruno);
        assert_eq!(imported.name, "Create user");
        assert_eq!(imported.file.requests.len(), 1);
        let back = parse(&to_http(&imported.file));
        assert_eq!(back.requests[0].asserts.len(), 4);
        assert_eq!(back.requests[0].url, "{{base}}/users/{{id}}?x=1&limit=10");
    }

    #[test]
    fn a_folder_of_files_is_ordered_and_grouped() {
        let get = |name: &str, seq: u32| {
            format!(
                "meta {{\n  name: {name}\n  seq: {seq}\n}}\n\nget {{\n  url: http://x/{name}\n}}\n"
            )
        };
        let files = vec![
            ("users/Zeta.bru".to_string(), get("Zeta", 1)),
            ("users/Alpha.bru".to_string(), get("Alpha", 2)),
            ("Root.bru".to_string(), get("Root", 1)),
            (
                "collection.bru".to_string(),
                "headers {\n  A: b\n}\n".to_string(),
            ),
            ("bruno.json".to_string(), "{}".to_string()),
            (
                "environments/Local.bru".to_string(),
                "vars {\n  host: http://localhost\n}\nvars:secret [\n  token\n]\n".to_string(),
            ),
            ("users\\win\\Deep.bru".to_string(), get("Deep", 1)),
        ];
        let imported = import_bruno("My API", &files).unwrap();
        assert_eq!(imported.name, "My API");
        let names: Vec<&str> = imported
            .file
            .requests
            .iter()
            .map(|r| r.name.as_deref().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "Root",
                "users / Zeta",
                "users / Alpha",
                "users / win / Deep"
            ]
        );
        assert_eq!(
            imported.file.globals,
            vec![Var {
                name: "host".into(),
                value: "http://localhost".into()
            }]
        );
        let counts = count_by_folder(&imported.file);
        assert_eq!(counts.get("users"), Some(&2));
    }

    #[test]
    fn an_empty_selection_is_an_error() {
        let error = import_bruno("x", &[("a.bru".into(), "nada".into())]).unwrap_err();
        assert!(error.contains(".bru"));
    }
}
