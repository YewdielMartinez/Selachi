//! Explicit import of collections from other tools into the common [`HttpFile`] model, and the
//! `.http` writer that turns an import into an editable, git-friendly file.
//!
//! The format is detected from the content:
//!
//! * Postman collection v2.0 / v2.1 (see [`crate::postman`]);
//! * Postman environment (`values` array): the variables become globals;
//! * Insomnia export v4 (`_type: "export"`, JSON): `request`, `request_group` (folders become
//!   `Carpeta / Request` names) and `environment` resources, with `{{ _.var }}` rewritten to
//!   `{{var}}`;
//! * HAR 1.2 (`log.entries[].request`);
//! * a pasted `curl` command.
//!
//! * Insomnia export v5 (YAML or JSON, `type: collection.insomnia.rest/5.0`);
//! * OpenAPI 3.x / Swagger 2.0, JSON or YAML (see [`crate::openapi`]);
//! * Bruno `.bru` text (see [`crate::bruno`]; several files go through [`crate::bruno::import_bruno`]).
//!
//! Only text bodies are imported, like the Postman importer.

use serde_json::Value;

use crate::curl::from_curl;
use crate::parse::{HttpFile, Request, Var};
use crate::postman::{base64, parse_collection_value};

/// The format the content was recognised as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    PostmanCollection,
    PostmanEnvironment,
    InsomniaV4,
    InsomniaV5,
    OpenApi,
    Bruno,
    Har,
    Curl,
}

impl Format {
    /// Spanish label for the status line.
    pub fn label(self) -> &'static str {
        match self {
            Format::PostmanCollection => "colección de Postman",
            Format::PostmanEnvironment => "entorno de Postman",
            Format::InsomniaV4 => "exportación de Insomnia",
            Format::InsomniaV5 => "exportación de Insomnia v5",
            Format::OpenApi => "especificación OpenAPI",
            Format::Bruno => "petición de Bruno",
            Format::Har => "archivo HAR",
            Format::Curl => "comando curl",
        }
    }
}

/// The result of an import.
#[derive(Debug, Clone)]
pub struct Imported {
    pub format: Format,
    /// A name for the new `.http` file (not yet sanitised).
    pub name: String,
    pub file: HttpFile,
}

const UNKNOWN: &str = "No se reconoce el formato. Se admiten colecciones y entornos de Postman (v2.x), Insomnia (v4 y v5), OpenAPI / Swagger (JSON o YAML), Bruno (.bru), HAR y comandos curl.";

/// Detects the format of `text` and converts it. The error is a user-facing Spanish message.
pub fn import_text(text: &str) -> Result<Imported, String> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Err("El contenido está vacío.".to_string());
    }
    let imported = match serde_json::from_str::<Value>(text) {
        Ok(root) => import_json(&root)?,
        Err(_) => import_plain(text)?,
    };
    if imported.file.requests.is_empty() && imported.file.globals.is_empty() {
        return Err(format!(
            "El {} no contiene peticiones ni variables que importar.",
            imported.format.label()
        ));
    }
    Ok(imported)
}

fn import_plain(text: &str) -> Result<Imported, String> {
    if let Some(request) = from_curl(text) {
        let name = host_of(&request.url).unwrap_or_else(|| "curl".to_string());
        return Ok(Imported {
            format: Format::Curl,
            name,
            file: HttpFile {
                globals: Vec::new(),
                requests: vec![request],
            },
        });
    }
    if let Some(bru) = crate::bruno::parse_bru(text)
        && bru.request.is_some()
    {
        let files = [("request.bru".to_string(), text.to_string())];
        return crate::bruno::import_bruno("", &files);
    }
    if looks_like_yaml_spec(text)
        && let Ok(root) = crate::yaml::yaml_to_json(text)
        && root.is_object()
    {
        return import_json(&root);
    }
    Err(UNKNOWN.to_string())
}

/// Cheap guard before parsing YAML: the document mentions one of the formats we read from YAML.
fn looks_like_yaml_spec(text: &str) -> bool {
    text.contains("openapi") || text.contains("swagger") || text.contains("collection.insomnia")
}

fn import_json(root: &Value) -> Result<Imported, String> {
    if crate::openapi::is_openapi(root) {
        let (name, file) = crate::openapi::convert(root);
        return Ok(Imported {
            format: Format::OpenApi,
            name,
            file,
        });
    }
    if root
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.starts_with("collection.insomnia.rest/5"))
    {
        return Ok(insomnia_v5(root));
    }
    if root.get("_type").and_then(Value::as_str) == Some("export")
        && root.get("resources").is_some()
    {
        return Ok(insomnia(root));
    }
    if root.get("log").and_then(|log| log.get("entries")).is_some() {
        return Ok(har(root));
    }
    if let Some(file) = parse_collection_value(root) {
        let name = root
            .get("info")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("postman")
            .to_string();
        return Ok(Imported {
            format: Format::PostmanCollection,
            name,
            file,
        });
    }
    if let Some(values) = root.get("values").and_then(Value::as_array) {
        let globals = values
            .iter()
            .filter(|item| item.get("enabled").and_then(Value::as_bool) != Some(false))
            .filter_map(|item| {
                let name = item.get("key").and_then(Value::as_str)?.trim();
                (!name.is_empty()).then(|| Var {
                    name: name.to_string(),
                    value: scalar(item.get("value")),
                })
            })
            .collect();
        let name = root
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("entorno")
            .to_string();
        return Ok(Imported {
            format: Format::PostmanEnvironment,
            name,
            file: HttpFile {
                globals,
                requests: Vec::new(),
            },
        });
    }
    Err(UNKNOWN.to_string())
}

// ------------------------------------------------------------------------------------------
// Insomnia v4
// ------------------------------------------------------------------------------------------

fn str_of<'a>(item: &'a Value, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or("")
}

fn insomnia(root: &Value) -> Imported {
    let resources: Vec<&Value> = root
        .get("resources")
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default();
    let of_type = |kind: &'static str| {
        resources
            .iter()
            .copied()
            .filter(move |item| str_of(item, "_type") == kind)
    };

    let mut file = HttpFile::default();
    let workspace_ids: Vec<&str> = of_type("workspace")
        .map(|item| str_of(item, "_id"))
        .collect();
    let name = of_type("workspace")
        .next()
        .map(|item| str_of(item, "name"))
        .filter(|name| !name.is_empty())
        .unwrap_or("insomnia")
        .to_string();

    // Base environments first; sub-environments only add what is still missing.
    let mut envs: Vec<&Value> = of_type("environment").collect();
    envs.sort_by_key(|item| !workspace_ids.contains(&str_of(item, "parentId")));
    for env in envs {
        let Some(data) = env.get("data").and_then(Value::as_object) else {
            continue;
        };
        for (key, value) in data {
            if matches!(value, Value::Object(_) | Value::Array(_))
                || file.globals.iter().any(|var| &var.name == key)
            {
                continue;
            }
            file.globals.push(Var {
                name: key.clone(),
                value: insomnia_vars(&scalar(Some(value))),
            });
        }
    }

    let group_ids: Vec<&str> = of_type("request_group")
        .map(|item| str_of(item, "_id"))
        .collect();
    let roots: Vec<&Value> = resources
        .iter()
        .copied()
        .filter(|item| matches!(str_of(item, "_type"), "request" | "request_group"))
        .filter(|item| !group_ids.contains(&str_of(item, "parentId")))
        .collect();
    let mut counter = 0usize;
    insomnia_walk(&resources, roots, &[], &mut file, &mut counter, 0);
    Imported {
        format: Format::InsomniaV4,
        name,
        file,
    }
}

fn insomnia_walk(
    all: &[&Value],
    mut items: Vec<&Value>,
    folders: &[String],
    file: &mut HttpFile,
    counter: &mut usize,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    items.sort_by(|a, b| {
        let key = |v: &Value| v.get("metaSortKey").and_then(Value::as_f64).unwrap_or(0.0);
        key(a).total_cmp(&key(b))
    });
    for item in items {
        let name = str_of(item, "name").trim().to_string();
        if str_of(item, "_type") == "request_group" {
            let own = str_of(item, "_id");
            let children: Vec<&Value> = all
                .iter()
                .copied()
                .filter(|child| {
                    str_of(child, "parentId") == own
                        && matches!(str_of(child, "_type"), "request" | "request_group")
                })
                .collect();
            let mut next = folders.to_vec();
            if !name.is_empty() {
                next.push(name);
            }
            insomnia_walk(all, children, &next, file, counter, depth + 1);
            continue;
        }
        if let Some(request) = insomnia_request(item, folders, *counter) {
            file.requests.push(request);
            *counter += 1;
        }
    }
}

/// One Insomnia request (v4 resource or v5 collection item) as a [`Request`]; `None` without URL.
fn insomnia_request(item: &Value, folders: &[String], line: usize) -> Option<Request> {
    let mut headers = enabled_pairs(item.get("headers"));
    let mut url = insomnia_vars(str_of(item, "url"));
    if url.is_empty() {
        return None;
    }
    let query: Vec<String> = enabled_pairs(item.get("parameters"))
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    if !query.is_empty() {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&query.join("&"));
    }
    let body = insomnia_body(item.get("body"), &mut headers);
    insomnia_auth(item.get("authentication"), &mut headers);
    let name = str_of(item, "name").trim().to_string();
    let display = (!name.is_empty()).then(|| {
        let mut path = folders.to_vec();
        path.push(name);
        path.join(" / ")
    });
    Some(Request {
        name: display,
        method: match str_of(item, "method") {
            "" => "GET".to_string(),
            method => method.to_ascii_uppercase(),
        },
        url,
        headers,
        body,
        line,
        vars: Vec::new(),
        asserts: Vec::new(),
        oauth2: None,
    })
}

// ------------------------------------------------------------------------------------------
// Insomnia v5 (YAML / JSON)
// ------------------------------------------------------------------------------------------

fn insomnia_v5(root: &Value) -> Imported {
    let mut file = HttpFile::default();
    if let Some(env) = root.get("environments") {
        let mut envs: Vec<&Value> = vec![env];
        if let Some(subs) = env.get("subEnvironments").and_then(Value::as_array) {
            envs.extend(subs);
        }
        for env in envs {
            let Some(data) = env.get("data").and_then(Value::as_object) else {
                continue;
            };
            for (key, value) in data {
                if matches!(value, Value::Object(_) | Value::Array(_))
                    || file.globals.iter().any(|var| &var.name == key)
                {
                    continue;
                }
                file.globals.push(Var {
                    name: key.clone(),
                    value: insomnia_vars(&scalar(Some(value))),
                });
            }
        }
    }
    let items: Vec<&Value> = root
        .get("collection")
        .and_then(Value::as_array)
        .map(|list| list.iter().collect())
        .unwrap_or_default();
    let mut counter = 0usize;
    insomnia_v5_walk(items, &[], &mut file, &mut counter, 0);
    let name = str_of(root, "name").trim();
    Imported {
        format: Format::InsomniaV5,
        name: if name.is_empty() { "insomnia" } else { name }.to_string(),
        file,
    }
}

fn insomnia_v5_walk(
    mut items: Vec<&Value>,
    folders: &[String],
    file: &mut HttpFile,
    counter: &mut usize,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    items.sort_by(|a, b| {
        let key = |v: &Value| {
            v.get("meta")
                .and_then(|meta| meta.get("sortKey"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        };
        key(a).total_cmp(&key(b))
    });
    for item in items {
        if let Some(children) = item.get("children").and_then(Value::as_array) {
            let mut next = folders.to_vec();
            let name = str_of(item, "name").trim();
            if !name.is_empty() {
                next.push(name.to_string());
            }
            insomnia_v5_walk(children.iter().collect(), &next, file, counter, depth + 1);
        } else if let Some(request) = insomnia_request(item, folders, *counter) {
            file.requests.push(request);
            *counter += 1;
        }
    }
}

/// `{name, value}` entries that are not disabled, with Insomnia templates converted.
fn enabled_pairs(value: Option<&Value>) -> Vec<(String, String)> {
    value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|entry| entry.get("disabled").and_then(Value::as_bool) != Some(true))
                .filter(|entry| entry.get("type").and_then(Value::as_str) != Some("file"))
                .filter_map(|entry| {
                    let key = str_of(entry, "name").trim();
                    (!key.is_empty())
                        .then(|| (key.to_string(), insomnia_vars(&scalar(entry.get("value")))))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn insomnia_body(body: Option<&Value>, headers: &mut Vec<(String, String)>) -> Option<String> {
    let body = body?;
    let mime = str_of(body, "mimeType");
    if mime.contains("x-www-form-urlencoded") || mime.contains("multipart") {
        let pairs: Vec<String> = enabled_pairs(body.get("params"))
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        if pairs.is_empty() {
            return None;
        }
        push_header(headers, "Content-Type", "application/x-www-form-urlencoded");
        return Some(pairs.join("&"));
    }
    let text = str_of(body, "text");
    if text.is_empty() {
        return None;
    }
    if mime.contains("graphql") {
        push_header(headers, "Content-Type", "application/json");
    } else if !mime.is_empty() {
        push_header(headers, "Content-Type", mime);
    }
    Some(insomnia_vars(text))
}

fn insomnia_auth(auth: Option<&Value>, headers: &mut Vec<(String, String)>) {
    let Some(auth) = auth else {
        return;
    };
    if auth.get("disabled").and_then(Value::as_bool) == Some(true)
        || headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("Authorization"))
    {
        return;
    }
    let field = |name: &str| insomnia_vars(str_of(auth, name));
    match str_of(auth, "type") {
        "bearer" => {
            let prefix = match str_of(auth, "prefix") {
                "" => "Bearer",
                prefix => prefix,
            };
            headers.push((
                "Authorization".to_string(),
                format!("{prefix} {}", field("token")),
            ));
        }
        "basic" => {
            let user = field("username");
            let password = field("password");
            // A templated credential cannot be pre-encoded; keep it readable for the user.
            let value = if user.contains("{{") || password.contains("{{") {
                format!("Basic {user}:{password}")
            } else {
                format!("Basic {}", base64(&format!("{user}:{password}")))
            };
            headers.push(("Authorization".to_string(), value));
        }
        "apikey" => {
            let key = field("key");
            if !key.is_empty() && str_of(auth, "addTo") != "queryParams" {
                headers.push((key, field("value")));
            }
        }
        _ => {}
    }
}

/// `{{ _.var }}` (Insomnia) to `{{var}}`.
fn insomnia_vars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let inner = after[..close].trim();
        let inner = inner.strip_prefix("_.").unwrap_or(inner);
        out.push_str("{{");
        out.push_str(inner);
        out.push_str("}}");
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------------------------------
// HAR
// ------------------------------------------------------------------------------------------

fn har(root: &Value) -> Imported {
    let entries = root
        .get("log")
        .and_then(|log| log.get("entries"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut file = HttpFile::default();
    for (index, entry) in entries.iter().enumerate() {
        let Some(request) = entry.get("request") else {
            continue;
        };
        let url = str_of(request, "url").to_string();
        if url.is_empty() {
            continue;
        }
        let mut headers: Vec<(String, String)> = request
            .get("headers")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|h| {
                        let key = str_of(h, "name").trim();
                        let skip = key.is_empty()
                            || key.starts_with(':')
                            || key.eq_ignore_ascii_case("content-length")
                            || key.eq_ignore_ascii_case("host");
                        (!skip).then(|| (key.to_string(), scalar(h.get("value"))))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let post = request.get("postData");
        let mime = post.map_or("", |p| str_of(p, "mimeType"));
        let mut body = post
            .map(|p| str_of(p, "text"))
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        if body.is_none()
            && let Some(params) = post.and_then(|p| p.get("params")).and_then(Value::as_array)
        {
            let pairs: Vec<String> = params
                .iter()
                .filter(|p| p.get("fileName").is_none())
                .filter_map(|p| {
                    let key = p.get("name").and_then(Value::as_str)?;
                    Some(format!("{key}={}", scalar(p.get("value"))))
                })
                .collect();
            if !pairs.is_empty() {
                body = Some(pairs.join("&"));
            }
        }
        if body.is_some() && !mime.is_empty() {
            push_header(
                &mut headers,
                "Content-Type",
                mime.split(';').next().unwrap_or(mime).trim(),
            );
        }
        file.requests.push(Request {
            name: None,
            method: match str_of(request, "method") {
                "" => "GET".to_string(),
                method => method.to_ascii_uppercase(),
            },
            url,
            headers,
            body,
            line: index,
            vars: Vec::new(),
            asserts: Vec::new(),
            oauth2: None,
        });
    }
    Imported {
        format: Format::Har,
        name: "har".to_string(),
        file,
    }
}

// ------------------------------------------------------------------------------------------
// helpers
// ------------------------------------------------------------------------------------------

pub(crate) fn push_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    if !headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case(name))
    {
        headers.push((name.to_string(), value.to_string()));
    }
}

fn scalar(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty() && !host.contains('{')).then(|| host.to_string())
}

// ------------------------------------------------------------------------------------------
// `.http` writer
// ------------------------------------------------------------------------------------------

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

/// Writes `file` as `.http` text that [`crate::parse::parse`] reads back to the same requests.
pub fn to_http(file: &HttpFile) -> String {
    let var_line = |var: &Var| {
        format!(
            "@{} = {}\n",
            one_line(&var.name).replace(' ', "_"),
            one_line(&var.value)
        )
    };
    let mut out = String::new();
    for var in &file.globals {
        out.push_str(&var_line(var));
    }
    let mut after_body = false;
    for request in &file.requests {
        // A blank line before `###` would become part of the previous body.
        if !out.is_empty() && !after_body {
            out.push('\n');
        }
        after_body = request.body.as_deref().is_some_and(|body| !body.is_empty());
        match request
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Some(name) => {
                let name = one_line(name);
                out.push_str(&format!("### {name}\n# @name {name}\n"));
            }
            None => out.push_str("###\n"),
        }
        out.push_str(&format!("{} {}\n", request.method, one_line(&request.url)));
        for assertion in &request.asserts {
            out.push_str(&format!("# @assert {}\n", one_line(assertion)));
        }
        if let Some(oauth2) = &request.oauth2 {
            out.push_str(&format!("# @oauth2 {}\n", oauth2.to_line()));
        }
        for var in &request.vars {
            out.push_str(&var_line(var));
        }
        for (name, value) in &request.headers {
            out.push_str(&format!(
                "{}: {}\n",
                one_line(name).replace(' ', "-"),
                one_line(value)
            ));
        }
        if let Some(body) = request.body.as_deref().filter(|body| !body.is_empty()) {
            out.push('\n');
            out.push_str(body);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    fn var(name: &str, value: &str) -> Var {
        Var {
            name: name.into(),
            value: value.into(),
        }
    }

    fn assert_round_trip(file: &HttpFile) {
        let back = parse(&to_http(file));
        assert_eq!(back.globals, file.globals);
        assert_eq!(back.requests.len(), file.requests.len());
        for (a, b) in back.requests.iter().zip(&file.requests) {
            assert_eq!(a.method, b.method);
            assert_eq!(a.url, b.url);
            assert_eq!(a.headers, b.headers);
            assert_eq!(a.body, b.body);
            assert_eq!(a.vars, b.vars);
            assert_eq!(a.name, b.name);
        }
    }

    #[test]
    fn postman_collection_is_detected() {
        let text = r#"{"info":{"name":"Demo","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
          "variable":[{"key":"base","value":"http://x"}],
          "item":[{"name":"Users","item":[{"name":"List","request":{"method":"GET","url":"{{base}}/u"}}]}]}"#;
        let imported = import_text(text).unwrap();
        assert_eq!(imported.format, Format::PostmanCollection);
        assert_eq!(imported.name, "Demo");
        assert_eq!(
            imported.file.requests[0].name.as_deref(),
            Some("Users / List")
        );
        assert_eq!(imported.file.globals[0].name, "base");
        assert_round_trip(&imported.file);
    }

    #[test]
    fn postman_environment_becomes_globals() {
        let text = r#"{"id":"1","name":"Prod","values":[{"key":"host","value":"h","enabled":true},{"key":"off","value":"x","enabled":false}],"_postman_variable_scope":"environment"}"#;
        let imported = import_text(text).unwrap();
        assert_eq!(imported.format, Format::PostmanEnvironment);
        assert_eq!(imported.name, "Prod");
        assert_eq!(imported.file.globals, vec![var("host", "h")]);
        assert!(imported.file.requests.is_empty());
    }

    const INSOMNIA: &str = r#"{"_type":"export","__export_format":4,"resources":[
      {"_id":"wrk_1","_type":"workspace","name":"Mi API","parentId":null},
      {"_id":"env_1","_type":"environment","parentId":"wrk_1","name":"Base","data":{"base":"http://localhost","n":3}},
      {"_id":"fld_1","_type":"request_group","parentId":"wrk_1","name":"Usuarios","metaSortKey":1},
      {"_id":"req_1","_type":"request","parentId":"fld_1","name":"Crear","method":"post","url":"{{ _.base }}/users",
       "headers":[{"name":"X-A","value":"{{ _.n }}"},{"name":"X-Off","value":"1","disabled":true}],
       "parameters":[{"name":"q","value":"1"}],
       "body":{"mimeType":"application/json","text":"{\"a\":\"{{ _.base }}\"}"},
       "authentication":{"type":"bearer","token":"{{ _.tok }}"}},
      {"_id":"req_2","_type":"request","parentId":"wrk_1","name":"Raíz","method":"GET","url":"http://x/y","metaSortKey":0}
    ]}"#;

    #[test]
    fn insomnia_v4_flattens_folders_vars_and_auth() {
        let imported = import_text(INSOMNIA).unwrap();
        assert_eq!(imported.format, Format::InsomniaV4);
        assert_eq!(imported.name, "Mi API");
        let file = &imported.file;
        assert_eq!(file.globals.len(), 2);
        assert!(file.globals.contains(&var("n", "3")));
        let names: Vec<_> = file
            .requests
            .iter()
            .map(|r| r.name.clone().unwrap())
            .collect();
        assert_eq!(names, vec!["Raíz", "Usuarios / Crear"]);
        let create = &file.requests[1];
        assert_eq!(create.method, "POST");
        assert_eq!(create.url, "{{base}}/users?q=1");
        assert!(create.headers.contains(&("X-A".into(), "{{n}}".into())));
        assert!(!create.headers.iter().any(|(k, _)| k == "X-Off"));
        assert!(
            create
                .headers
                .contains(&("Authorization".into(), "Bearer {{tok}}".into()))
        );
        assert!(
            create
                .headers
                .contains(&("Content-Type".into(), "application/json".into()))
        );
        assert_eq!(create.body.as_deref(), Some(r#"{"a":"{{base}}"}"#));
        assert_round_trip(file);
    }

    #[test]
    fn har_entries_become_requests() {
        let text = r#"{"log":{"version":"1.2","entries":[
          {"request":{"method":"POST","url":"https://api.test/a?x=1","headers":[{"name":":authority","value":"h"},{"name":"Host","value":"h"},{"name":"Accept","value":"*/*"}],
           "postData":{"mimeType":"application/json; charset=utf-8","text":"{\"k\":1}"}}},
          {"request":{"method":"GET","url":"https://api.test/b","headers":[]}}]}}"#;
        let imported = import_text(text).unwrap();
        assert_eq!(imported.format, Format::Har);
        let file = &imported.file;
        assert_eq!(file.requests.len(), 2);
        assert_eq!(
            file.requests[0].headers,
            vec![
                ("Accept".to_string(), "*/*".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ]
        );
        assert_eq!(file.requests[0].body.as_deref(), Some("{\"k\":1}"));
        assert_round_trip(file);
    }

    #[test]
    fn curl_command_is_imported() {
        let imported = import_text("curl -X POST https://api.test/x -H 'A: b' -d 'hola'").unwrap();
        assert_eq!(imported.format, Format::Curl);
        assert_eq!(imported.name, "api.test");
        assert_eq!(imported.file.requests[0].method, "POST");
        assert_round_trip(&imported.file);
    }

    #[test]
    fn unknown_and_empty_content_give_spanish_errors() {
        assert!(import_text("   ").unwrap_err().contains("vacío"));
        assert!(import_text("hola mundo").unwrap_err().contains("formato"));
        assert!(import_text(r#"{"a":1}"#).unwrap_err().contains("formato"));
        assert!(
            import_text("_type: export\nresources: []")
                .unwrap_err()
                .contains("YAML")
        );
        assert!(
            import_text(r#"{"log":{"entries":[]}}"#)
                .unwrap_err()
                .contains("no contiene")
        );
    }

    #[test]
    fn writer_round_trips_multiline_bodies_and_request_vars() {
        let file = HttpFile {
            globals: vec![var("a", "1")],
            requests: vec![
                Request {
                    name: Some("Uno / Dos".into()),
                    method: "PUT".into(),
                    url: "http://h/{{a}}".into(),
                    headers: vec![("X".into(), "y".into())],
                    body: Some("{\n  \"a\": 1,\n\n  \"b\": 2\n}".into()),
                    line: 0,
                    vars: vec![var("id", "7")],
                    asserts: vec![],
                    oauth2: None,
                },
                Request {
                    name: None,
                    method: "GET".into(),
                    url: "http://h/z".into(),
                    headers: vec![],
                    body: None,
                    line: 1,
                    vars: vec![],
                    asserts: vec![],
                    oauth2: None,
                },
            ],
        };
        assert_round_trip(&file);
    }
}

#[cfg(test)]
mod tests_v5 {
    use super::*;
    use crate::parse::parse;

    const INSOMNIA_V5: &str = r#"type: collection.insomnia.rest/5.0
name: Mi API v5
meta:
  id: wrk_1
collection:
  - name: Usuarios
    meta:
      id: fld_1
      sortKey: 1
    children:
      - url: "{{ _.base }}/users"
        name: Crear
        meta:
          id: req_1
          sortKey: 2
        method: POST
        body:
          mimeType: application/json
          text: '{"a": 1}'
        headers:
          - name: X-A
            value: "{{ _.n }}"
          - name: X-Off
            value: "1"
            disabled: true
        parameters:
          - name: q
            value: "1"
        authentication:
          type: bearer
          token: "{{ _.tok }}"
      - url: http://x/list
        name: Listar
        meta:
          sortKey: 1
        method: GET
  - url: http://x/root
    name: Raíz
    meta:
      sortKey: 0
    method: GET
environments:
  name: Base Environment
  meta:
    id: env_1
  data:
    base: http://localhost
    n: 3
  subEnvironments:
    - name: Prod
      data:
        base: https://prod
        extra: x
"#;

    #[test]
    fn insomnia_v5_yaml_flattens_folders_vars_and_auth() {
        let imported = import_text(INSOMNIA_V5).unwrap();
        assert_eq!(imported.format, Format::InsomniaV5);
        assert_eq!(imported.name, "Mi API v5");
        let file = &imported.file;
        let names: Vec<&str> = file
            .requests
            .iter()
            .map(|r| r.name.as_deref().unwrap())
            .collect();
        assert_eq!(names, vec!["Raíz", "Usuarios / Listar", "Usuarios / Crear"]);
        let create = &file.requests[2];
        assert_eq!(create.method, "POST");
        assert_eq!(create.url, "{{base}}/users?q=1");
        assert_eq!(create.body.as_deref(), Some("{\"a\": 1}"));
        assert!(create.headers.contains(&("X-A".into(), "{{n}}".into())));
        assert!(create
            .headers
            .contains(&("Authorization".into(), "Bearer {{tok}}".into())));
        assert!(!create.headers.iter().any(|(k, _)| k == "X-Off"));
        let globals: Vec<(&str, &str)> = file
            .globals
            .iter()
            .map(|v| (v.name.as_str(), v.value.as_str()))
            .collect();
        assert_eq!(
            globals,
            vec![("base", "http://localhost"), ("n", "3"), ("extra", "x")]
        );
        let back = parse(&to_http(file));
        assert_eq!(back.requests.len(), 3);
    }

    #[test]
    fn insomnia_v5_json_is_accepted_too() {
        let json = r#"{"type":"collection.insomnia.rest/5.0","name":"J","collection":[{"url":"http://x","name":"A","method":"GET"}]}"#;
        let imported = import_text(json).unwrap();
        assert_eq!(imported.format, Format::InsomniaV5);
        assert_eq!(imported.file.requests.len(), 1);
    }

    #[test]
    fn unrelated_yaml_is_not_a_known_format() {
        let error = import_text("name: demo\nversion: 1\n").unwrap_err();
        assert!(error.contains("formato"));
        assert!(import_text("openapi: 3.0.0\n").is_err());
    }

    #[test]
    fn requests_keep_assertions_and_oauth2_through_the_writer() {
        let text = "### a\n# @name a\nGET http://x\n# @assert status == 200\n# @assert $.ok exists\n# @oauth2 token_url=http://t client_id=i client_secret={{s}} scope=r w\nAccept: */*\n";
        let file = parse(text);
        assert_eq!(file.requests[0].asserts.len(), 2);
        assert_eq!(file.requests[0].oauth2.as_ref().unwrap().scope, "r w");
        let written = to_http(&file);
        let back = parse(&written);
        assert_eq!(back.requests[0].asserts, file.requests[0].asserts);
        assert_eq!(back.requests[0].oauth2, file.requests[0].oauth2);
        assert_eq!(back.requests[0].headers, file.requests[0].headers);
    }
}
