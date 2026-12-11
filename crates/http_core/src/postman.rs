//! Postman Collection (v2.0 / v2.1) import.
//!
//! A collection is flattened into the same [`HttpFile`] the `.http` parser produces, so the
//! resolver, the client, the history and the curl export work unchanged:
//!
//! * nested folders become part of the request name (`Carpeta / Sub / Request`);
//! * collection variables become globals;
//! * `auth` (collection, folder or request) becomes `Authorization` / API-key headers;
//! * `url` accepts `raw` or the `host` / `path` / `query` object, and `:pathVariables` become
//!   `{{var}}`;
//! * `body` supports `raw`, `urlencoded`, text `formdata` and `graphql` (as JSON).
//!
//! Only text data is imported: file bodies and file form-data fields are skipped.

use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::parse::{HttpFile, Request, Var};

/// Cheap check used by file discovery: the first bytes have the collection shape.
pub fn looks_like_collection_prefix(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.contains("collection")
        && text.contains("\"item\"")
        && (text.contains("\"info\"") || text.contains("\"variable\""))
}

/// Parses a Postman collection. `None` when the JSON is not a v2 collection.
pub fn parse_collection(text: &str) -> Option<HttpFile> {
    let value: Value = serde_json::from_str(text).ok()?;
    parse_collection_value(&value)
}

/// Parses an already-decoded collection.
pub fn parse_collection_value(root: &Value) -> Option<HttpFile> {
    let schema = root
        .get("info")
        .and_then(|info| info.get("schema"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !schema.contains("collection") {
        return None;
    }
    let mut file = HttpFile::default();
    if let Some(variables) = root.get("variable").and_then(Value::as_array) {
        for variable in variables {
            if let Some(var) = collection_var(variable) {
                file.globals.push(var);
            }
        }
    }
    let inherited = root.get("auth");
    let mut counter = 0usize;
    collect_items(
        root.get("item").and_then(Value::as_array),
        &[],
        inherited,
        &mut file,
        &mut counter,
    );
    Some(file)
}

fn collection_var(value: &Value) -> Option<Var> {
    let name = value.get("key").and_then(Value::as_str)?.trim();
    if name.is_empty()
        || value.get("enabled").and_then(Value::as_bool) == Some(false)
        || value.get("disabled").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    Some(Var {
        name: name.to_string(),
        value: scalar(value.get("value")),
    })
}

fn collect_items(
    items: Option<&Vec<Value>>,
    folders: &[String],
    inherited_auth: Option<&Value>,
    file: &mut HttpFile,
    counter: &mut usize,
) {
    let Some(items) = items else {
        return;
    };
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if let Some(children) = item.get("item").and_then(Value::as_array) {
            let mut next = folders.to_vec();
            if !name.is_empty() {
                next.push(name);
            }
            let folder_auth = item.get("auth").or(inherited_auth);
            collect_items(Some(children), &next, folder_auth, file, counter);
            continue;
        }
        let Some(request_value) = item.get("request") else {
            continue;
        };
        let (method, url, mut headers, body, vars) = request_parts(request_value);
        let auth = request_auth(request_value, inherited_auth);
        apply_auth(auth, &mut headers);
        let display_name = if name.is_empty() {
            None
        } else {
            let mut path = folders.to_vec();
            path.push(name);
            Some(path.join(" / "))
        };
        file.requests.push(Request {
            name: display_name,
            method,
            url,
            headers,
            body,
            line: *counter,
            vars,
            asserts: Vec::new(),
            oauth2: None,
        });
        *counter += 1;
    }
}

/// The pieces of a Postman request: method, URL, headers, optional body and URL variables.
type RequestParts = (
    String,
    String,
    Vec<(String, String)>,
    Option<String>,
    Vec<Var>,
);

fn request_parts(request: &Value) -> RequestParts {
    if let Some(url) = request.as_str() {
        return (
            "GET".to_string(),
            url.to_string(),
            Vec::new(),
            None,
            Vec::new(),
        );
    }
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let (url, vars) = url_of(request.get("url"));
    let mut headers = headers_of(request.get("header"));
    let body = body_of(request.get("body"), &mut headers);
    (method, url, headers, body, vars)
}

fn request_auth<'a>(request: &'a Value, inherited: Option<&'a Value>) -> Option<&'a Value> {
    match request.get("auth") {
        Some(auth) => {
            if auth.get("type").and_then(Value::as_str) == Some("noauth") {
                None
            } else {
                Some(auth)
            }
        }
        None => inherited,
    }
}

fn headers_of(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item.get("disabled").and_then(Value::as_bool) != Some(true))
        .filter_map(|item| {
            let name = item.get("key").and_then(Value::as_str)?.trim();
            if name.is_empty() {
                return None;
            }
            let value = item.get("value").and_then(Value::as_str).unwrap_or("");
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case(name))
}

fn push_header(headers: &mut Vec<(String, String)>, name: &str, value: impl Into<String>) {
    if !has_header(headers, name) {
        headers.push((name.to_string(), value.into()));
    }
}

fn url_of(value: Option<&Value>) -> (String, Vec<Var>) {
    let Some(value) = value else {
        return (String::new(), Vec::new());
    };
    if let Some(raw) = value.as_str() {
        return (raw.to_string(), Vec::new());
    }
    let mut vars = Vec::new();
    if let Some(variables) = value.get("variable").and_then(Value::as_array) {
        for variable in variables {
            if let Some(var) = collection_var(variable) {
                vars.push(var);
            }
        }
    }
    let mut url = value
        .get("raw")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if url.is_empty() {
        let scheme = value.get("protocol").and_then(Value::as_str);
        let host = joined(value.get("host"), ".");
        let path = joined(value.get("path"), "/");
        let mut built = String::new();
        if let Some(scheme) = scheme {
            built.push_str(scheme);
            built.push_str("://");
        }
        built.push_str(&host);
        if !path.is_empty() {
            if !built.ends_with('/') && !path.starts_with('/') {
                built.push('/');
            }
            built.push_str(&path);
        }
        let query = query_string(value.get("query"));
        if !query.is_empty() {
            built.push('?');
            built.push_str(&query);
        }
        url = built;
    }
    for var in &vars {
        url = url.replace(&format!(":{}", var.name), &format!("{{{{{}}}}}", var.name));
    }
    (url, vars)
}

fn joined(value: Option<&Value>, separator: &str) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                Value::Object(object) => object
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

fn query_string(value: Option<&Value>) -> String {
    let Some(items) = value.and_then(Value::as_array) else {
        return String::new();
    };
    items
        .iter()
        .filter(|item| item.get("disabled").and_then(Value::as_bool) != Some(true))
        .filter_map(|item| {
            let key = item.get("key").and_then(Value::as_str)?;
            if key.is_empty() {
                return None;
            }
            let value = item.get("value").and_then(Value::as_str).unwrap_or("");
            Some(format!("{key}={value}"))
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn body_of(body: Option<&Value>, headers: &mut Vec<(String, String)>) -> Option<String> {
    let body = body?;
    if body.get("disabled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    match body.get("mode").and_then(Value::as_str)? {
        "raw" => body
            .get("raw")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string),
        "urlencoded" => {
            let pairs = form_pairs(body.get("urlencoded"));
            if pairs.is_empty() {
                return None;
            }
            push_header(headers, "Content-Type", "application/x-www-form-urlencoded");
            Some(pairs)
        }
        "formdata" => {
            let pairs = form_pairs(body.get("formdata"));
            if pairs.is_empty() {
                return None;
            }
            push_header(headers, "Content-Type", "application/x-www-form-urlencoded");
            Some(pairs)
        }
        "graphql" => {
            let graphql = body.get("graphql")?;
            let query = graphql
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let variables = match graphql.get("variables") {
                Some(Value::String(text)) => {
                    serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.clone()))
                }
                Some(value) => value.clone(),
                None => Value::Null,
            };
            push_header(headers, "Content-Type", "application/json");
            Some(json!({ "query": query, "variables": variables }).to_string())
        }
        _ => None,
    }
}

fn form_pairs(value: Option<&Value>) -> String {
    let Some(items) = value.and_then(Value::as_array) else {
        return String::new();
    };
    items
        .iter()
        .filter(|item| item.get("disabled").and_then(Value::as_bool) != Some(true))
        .filter(|item| item.get("type").and_then(Value::as_str) != Some("file"))
        .filter_map(|item| {
            let key = item.get("key").and_then(Value::as_str)?;
            if key.is_empty() {
                return None;
            }
            let value = item.get("value").and_then(Value::as_str).unwrap_or("");
            Some(format!("{key}={value}"))
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn apply_auth(auth: Option<&Value>, headers: &mut Vec<(String, String)>) {
    let Some(auth) = auth else {
        return;
    };
    if has_header(headers, "Authorization") {
        return;
    }
    match auth.get("type").and_then(Value::as_str).unwrap_or("") {
        "bearer" => {
            let token = param(auth, "bearer", "token").unwrap_or_default();
            push_header(headers, "Authorization", format!("Bearer {token}"));
        }
        "basic" => {
            let user = param(auth, "basic", "username").unwrap_or_default();
            let password = param(auth, "basic", "password").unwrap_or_default();
            push_header(
                headers,
                "Authorization",
                format!("Basic {}", base64(&format!("{user}:{password}"))),
            );
        }
        "apikey" => {
            let key = param(auth, "apikey", "key").unwrap_or("X-API-Key");
            let value = param(auth, "apikey", "value").unwrap_or_default();
            push_header(headers, key, value);
        }
        _ => {}
    }
}

/// Reads an auth parameter from both Postman shapes: an array of `{key, value}` items or a plain
/// object.
fn param<'a>(auth: &'a Value, kind: &str, name: &str) -> Option<&'a str> {
    let inner = auth.get(kind)?;
    if let Some(items) = inner.as_array() {
        return items
            .iter()
            .find(|item| item.get("key").and_then(Value::as_str) == Some(name))
            .and_then(|item| item.get("value"))
            .and_then(Value::as_str);
    }
    inner.get(name).and_then(Value::as_str)
}

pub(crate) fn base64(input: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Rewrites the collection's `variable` array (globals) from the panel, preserving every other
/// field of the collection and each variable's extra metadata.
pub fn save_collection_variables(path: &Path, vars: &[Var]) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut value: Value = serde_json::from_str(&text)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let root = value
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a JSON object"))?;
    let wanted: Vec<(&str, &str)> = vars
        .iter()
        .map(|var| (var.name.as_str(), var.value.as_str()))
        .collect();
    let variables = root
        .entry("variable")
        .or_insert(Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "variable is not an array"))?;
    variables.retain(|entry| {
        entry
            .get("key")
            .and_then(Value::as_str)
            .is_some_and(|key| wanted.iter().any(|(name, _)| *name == key))
    });
    for entry in variables.iter_mut() {
        let Some(key) = entry.get("key").and_then(Value::as_str) else {
            continue;
        };
        if let Some((_, new_value)) = wanted.iter().find(|(name, _)| *name == key)
            && let Some(object) = entry.as_object_mut()
        {
            object.insert("value".to_string(), Value::String((*new_value).to_string()));
        }
    }
    for (name, value) in &wanted {
        if variables
            .iter()
            .any(|entry| entry.get("key").and_then(Value::as_str) == Some(*name))
        {
            continue;
        }
        let mut object = Map::new();
        object.insert("key".to_string(), Value::String((*name).to_string()));
        object.insert("value".to_string(), Value::String((*value).to_string()));
        variables.push(Value::Object(object));
    }
    write_json(path, &value)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    text.push('\n');
    std::fs::write(path, text)
}

fn scalar(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLLECTION: &str = r#"{
      "info": {
        "name": "Demo",
        "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
      },
      "variable": [
        { "key": "token", "value": "abc123" }
      ],
      "item": [
        {
          "name": "Carpeta",
          "item": [
            {
              "name": "Crear",
              "request": {
                "method": "POST",
                "header": [
                  { "key": "Accept", "value": "application/json" },
                  { "key": "X-Skip", "value": "no", "disabled": true }
                ],
                "auth": {
                  "type": "bearer",
                  "bearer": [ { "key": "token", "value": "{{token}}" } ]
                },
                "url": {
                  "host": [ "api", "example", "com" ],
                  "path": [ "users" ],
                  "query": [
                    { "key": "page", "value": "2" },
                    { "key": "debug", "value": "1", "disabled": true }
                  ]
                },
                "body": {
                  "mode": "urlencoded",
                  "urlencoded": [
                    { "key": "name", "value": "Ada" },
                    { "key": "role", "value": "admin" }
                  ]
                }
              }
            }
          ]
        }
      ]
    }"#;

    #[test]
    fn a_collection_is_flattened_with_folders_auth_and_query() {
        let file = parse_collection(COLLECTION).expect("collection");
        assert_eq!(file.globals.len(), 1);
        assert_eq!(file.globals[0].name, "token");
        assert_eq!(file.requests.len(), 1);
        let request = &file.requests[0];
        assert_eq!(request.name.as_deref(), Some("Carpeta / Crear"));
        assert_eq!(request.method, "POST");
        assert_eq!(request.url, "api.example.com/users?page=2");
        assert_eq!(
            request.headers,
            vec![
                ("Accept".to_string(), "application/json".to_string()),
                (
                    "Content-Type".to_string(),
                    "application/x-www-form-urlencoded".to_string()
                ),
                ("Authorization".to_string(), "Bearer {{token}}".to_string()),
            ]
        );
        assert_eq!(request.body.as_deref(), Some("name=Ada&role=admin"));
        assert_eq!(request.vars, Vec::new());
    }

    #[test]
    fn raw_urls_and_basic_auth_are_understood() {
        let text = r#"{
          "info": { "schema": "https://schema.getpostman.com/json/collection/v2.0.0/collection.json" },
          "item": [
            {
              "name": "Login",
              "request": {
                "method": "GET",
                "auth": { "type": "basic", "basic": { "username": "ada", "password": "pw" } },
                "url": "http://localhost/login"
              }
            }
          ]
        }"#;
        let file = parse_collection(text).expect("collection");
        let request = &file.requests[0];
        assert_eq!(request.url, "http://localhost/login");
        assert_eq!(
            request.headers,
            vec![(
                "Authorization".to_string(),
                "Basic YWRhOnB3".to_string()
            )]
        );
    }

    #[test]
    fn collection_variables_resolve_in_urls_and_auth() {
        let file = parse_collection(COLLECTION).expect("collection");
        let request = &file.requests[0];
        let resolver = crate::vars::Resolver::new(&file.globals, &[], &request.vars);
        let prepared = crate::vars::build_request_with(
            request,
            &resolver,
            &crate::vars::Dynamic::fixed(0, 0, "g"),
        );
        assert_eq!(prepared.url, "api.example.com/users?page=2");
        assert_eq!(
            prepared.headers.iter().find(|(name, _)| name == "Authorization"),
            Some(&("Authorization".to_string(), "Bearer abc123".to_string()))
        );
    }

    #[test]
    fn collection_variables_can_be_saved_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.postman_collection.json");
        std::fs::write(&path, COLLECTION).unwrap();
        save_collection_variables(
            &path,
            &[
                Var {
                    name: "token".to_string(),
                    value: "new".to_string(),
                },
                Var {
                    name: "base".to_string(),
                    value: "http://api".to_string(),
                },
            ],
        )
        .unwrap();
        let file = parse_collection(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            file.globals,
            vec![
                Var {
                    name: "token".to_string(),
                    value: "new".to_string()
                },
                Var {
                    name: "base".to_string(),
                    value: "http://api".to_string()
                },
            ]
        );
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["info"]["name"], "Demo");
    }
}
