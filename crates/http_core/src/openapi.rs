//! OpenAPI 3.x and Swagger 2.0 (JSON or YAML, already parsed to a [`Value`]) to the common
//! [`HttpFile`]: one request per path + method.
//!
//! * The base URL (`servers[0]`, or `schemes` + `host` + `basePath` in Swagger 2) is the global
//!   `{{baseUrl}}`.
//! * Path parameters become `{{param}}` with a request variable holding the example / default.
//! * Query and header parameters are included when they have an example or default, or are
//!   required (then with a value synthesized from the schema).
//! * The JSON body is the example of the request body, or a minimal skeleton synthesized from the
//!   schema; local `$ref`s are resolved with a recursion guard.
//! * Bearer / OAuth2 security adds `Authorization: Bearer {{token}}`, an API key adds its header
//!   (or query parameter) with `{{apiKey}}`; the globals are declared empty.
//! * The request name is the summary (or operationId); requests are grouped by their first tag as
//!   `Tag / Name`, the same convention the Postman and Insomnia importers use for folders.

use serde_json::Value;

use crate::parse::{HttpFile, Request, Var};

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
/// Deepest schema nesting synthesized.
const MAX_DEPTH: usize = 8;
const MAX_REF_CHAIN: usize = 16;

/// Whether the root object is an OpenAPI 3.x or Swagger 2.0 document.
pub fn is_openapi(root: &Value) -> bool {
    let openapi = root
        .get("openapi")
        .and_then(Value::as_str)
        .is_some_and(|v| v.starts_with('3'));
    let swagger = root
        .get("swagger")
        .map(|v| v.as_str() == Some("2.0") || v.as_f64() == Some(2.0))
        .unwrap_or(false);
    (openapi || swagger) && root.get("paths").is_some_and(Value::is_object)
}

/// Converts the document. Returns the collection name (`info.title`) and the requests.
pub fn convert(root: &Value) -> (String, HttpFile) {
    let v2 = root.get("swagger").is_some();
    let mut file = HttpFile::default();
    file.globals.push(Var {
        name: "baseUrl".to_string(),
        value: base_url(root, v2),
    });
    let mut used_token = false;
    let mut used_key = false;

    let mut staged: Vec<(Option<String>, Request)> = Vec::new();
    if let Some(paths) = root.get("paths").and_then(Value::as_object) {
        for (path, item) in paths {
            let Some(item) = deref(root, item) else {
                continue;
            };
            for method in METHODS {
                let Some(op) = item.get(method).filter(|op| op.is_object()) else {
                    continue;
                };
                let built = build_request(root, v2, path, method, item, op);
                used_token |= built.uses_token;
                used_key |= built.uses_key;
                staged.push((built.tag, built.request));
            }
        }
    }
    // Group by first tag, keeping the order in which tags first appear.
    let mut order: Vec<Option<String>> = Vec::new();
    for (tag, _) in &staged {
        if !order.contains(tag) {
            order.push(tag.clone());
        }
    }
    staged.sort_by_key(|(tag, _)| order.iter().position(|t| t == tag));
    for (index, (_, mut request)) in staged.into_iter().enumerate() {
        request.line = index;
        file.requests.push(request);
    }
    for (used, name) in [(used_token, "token"), (used_key, "apiKey")] {
        if used {
            file.globals.push(Var {
                name: name.to_string(),
                value: String::new(),
            });
        }
    }
    let name = root
        .get("info")
        .and_then(|info| info.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("openapi")
        .to_string();
    (name, file)
}

fn base_url(root: &Value, v2: bool) -> String {
    const FALLBACK: &str = "http://localhost";
    if v2 {
        let Some(host) = root
            .get("host")
            .and_then(Value::as_str)
            .filter(|h| !h.is_empty())
        else {
            return FALLBACK.to_string();
        };
        let schemes: Vec<&str> = root
            .get("schemes")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let scheme = if schemes.contains(&"https") {
            "https"
        } else {
            schemes.first().copied().unwrap_or("http")
        };
        let base = root.get("basePath").and_then(Value::as_str).unwrap_or("");
        return format!("{scheme}://{host}{}", base.trim_end_matches('/'));
    }
    let Some(server) = root
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|servers| servers.first())
    else {
        return FALLBACK.to_string();
    };
    let mut url = server
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(vars) = server.get("variables").and_then(Value::as_object) {
        for (name, var) in vars {
            if let Some(default) = var.get("default").and_then(Value::as_str) {
                url = url.replace(&format!("{{{name}}}"), default);
            }
        }
    }
    if url.is_empty() {
        return FALLBACK.to_string();
    }
    if url.starts_with('/') {
        url.insert_str(0, FALLBACK);
    }
    url.trim_end_matches('/').to_string()
}

/// Follows local `$ref`s (`#/...`) until a concrete value, or `None` for an unknown / cyclic ref.
fn deref<'a>(root: &'a Value, value: &'a Value) -> Option<&'a Value> {
    let mut current = value;
    for _ in 0..MAX_REF_CHAIN {
        match current.get("$ref").and_then(Value::as_str) {
            Some(reference) => current = root.pointer(reference.strip_prefix('#')?)?,
            None => return Some(current),
        }
    }
    None
}

// ------------------------------------------------------------------------------------------
// Schemas
// ------------------------------------------------------------------------------------------

/// A minimal value for `schema`: its example / default / first enum value, or a skeleton.
fn skeleton(root: &Value, schema: &Value, refs: &mut Vec<String>, depth: usize) -> Option<Value> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        if refs.iter().any(|seen| seen == reference) {
            return None;
        }
        let target = root.pointer(reference.strip_prefix('#')?)?;
        refs.push(reference.to_string());
        let out = skeleton(root, target, refs, depth + 1);
        refs.pop();
        return out;
    }
    for key in ["example", "x-example", "default"] {
        if let Some(value) = schema.get(key).filter(|v| !v.is_null()) {
            return Some(value.clone());
        }
    }
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
    {
        return Some(first.clone());
    }
    if let Some(parts) = schema.get("allOf").and_then(Value::as_array) {
        let mut merged = serde_json::Map::new();
        for part in parts {
            if let Some(Value::Object(map)) = skeleton(root, part, refs, depth + 1) {
                merged.extend(map);
            }
        }
        if let Some(Value::Object(own)) = object_skeleton(root, schema, refs, depth) {
            merged.extend(own);
        }
        return Some(Value::Object(merged));
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(first) = schema
            .get(key)
            .and_then(Value::as_array)
            .and_then(|list| list.first())
        {
            return skeleton(root, first, refs, depth + 1);
        }
    }
    let kind = schema
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            if schema.get("properties").is_some() {
                "object"
            } else if schema.get("items").is_some() {
                "array"
            } else {
                ""
            }
        });
    match kind {
        "object" => object_skeleton(root, schema, refs, depth),
        "array" => {
            let item = schema
                .get("items")
                .and_then(|items| skeleton(root, items, refs, depth + 1));
            Some(Value::Array(item.into_iter().collect()))
        }
        "string" => Some(Value::String(
            match schema.get("format").and_then(Value::as_str) {
                Some("date-time") => "2024-01-01T00:00:00Z",
                Some("date") => "2024-01-01",
                Some("email") => "user@example.com",
                Some("uuid") => "00000000-0000-0000-0000-000000000000",
                Some("uri" | "url") => "https://example.com",
                _ => "string",
            }
            .to_string(),
        )),
        "integer" | "number" => Some(Value::from(0)),
        "boolean" => Some(Value::Bool(false)),
        _ => None,
    }
}

fn object_skeleton(
    root: &Value,
    schema: &Value,
    refs: &mut Vec<String>,
    depth: usize,
) -> Option<Value> {
    let mut map = serde_json::Map::new();
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (name, prop) in props {
            let target = deref(root, prop).unwrap_or(prop);
            if target.get("readOnly").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(value) = skeleton(root, prop, refs, depth + 1) {
                map.insert(name.clone(), value);
            }
        }
    }
    Some(Value::Object(map))
}

fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(scalar_text).collect::<Vec<_>>().join(","),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

// ------------------------------------------------------------------------------------------
// Operations
// ------------------------------------------------------------------------------------------

struct Built {
    tag: Option<String>,
    request: Request,
    uses_token: bool,
    uses_key: bool,
}

/// The value a parameter should carry: example, default, first enum value; `None` when the
/// document gives none.
fn param_example(root: &Value, param: &Value) -> Option<String> {
    let schema = param.get("schema").map(|s| deref(root, s).unwrap_or(s));
    let from = |holder: &Value| -> Option<Value> {
        if let Some(value) = holder.get("example").filter(|v| !v.is_null()) {
            return Some(value.clone());
        }
        if let Some(first) = holder
            .get("examples")
            .and_then(Value::as_object)
            .and_then(|map| map.values().next())
        {
            return first.get("value").cloned().or_else(|| Some(first.clone()));
        }
        for key in ["x-example", "default"] {
            if let Some(value) = holder.get(key).filter(|v| !v.is_null()) {
                return Some(value.clone());
            }
        }
        holder
            .get("enum")
            .and_then(Value::as_array)
            .and_then(|e| e.first())
            .cloned()
    };
    from(param)
        .or_else(|| schema.and_then(from))
        .map(|value| scalar_text(&value))
}

/// A placeholder for a required parameter without any example.
fn param_placeholder(root: &Value, param: &Value) -> String {
    let schema = param.get("schema").unwrap_or(param);
    skeleton(root, schema, &mut Vec::new(), 0)
        .map(|value| scalar_text(&value))
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "1".to_string())
}

fn braces_to_vars(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        out.push_str(&format!("{{{{{}}}}}", &rest[open + 1..open + close]));
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

fn security_scheme<'a>(root: &'a Value, name: &str) -> Option<&'a Value> {
    root.pointer(&format!("/components/securitySchemes/{name}"))
        .or_else(|| root.pointer(&format!("/securityDefinitions/{name}")))
        .and_then(|scheme| deref(root, scheme))
}

fn build_request(
    root: &Value,
    v2: bool,
    path: &str,
    method: &str,
    item: &Value,
    op: &Value,
) -> Built {
    // Parameters: path-item level first, the operation overrides by (name, in).
    let mut params: Vec<&Value> = Vec::new();
    for list in [item.get("parameters"), op.get("parameters")] {
        for param in list.and_then(Value::as_array).into_iter().flatten() {
            let Some(param) = deref(root, param) else {
                continue;
            };
            let key = (
                param.get("name").and_then(Value::as_str),
                param.get("in").and_then(Value::as_str),
            );
            params.retain(|existing| {
                (
                    existing.get("name").and_then(Value::as_str),
                    existing.get("in").and_then(Value::as_str),
                ) != key
            });
            params.push(param);
        }
    }

    let mut vars: Vec<Var> = Vec::new();
    let mut query: Vec<(String, String)> = Vec::new();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut form: Vec<(String, String)> = Vec::new();
    let mut v2_body: Option<&Value> = None;
    for param in &params {
        let Some(name) = param.get("name").and_then(Value::as_str) else {
            continue;
        };
        let required = param.get("required").and_then(Value::as_bool) == Some(true);
        let example = param_example(root, param);
        match param.get("in").and_then(Value::as_str) {
            Some("path") => vars.push(Var {
                name: name.to_string(),
                value: example.unwrap_or_else(|| param_placeholder(root, param)),
            }),
            Some("query") => {
                if let Some(value) =
                    example.or_else(|| required.then(|| param_placeholder(root, param)))
                {
                    query.push((name.to_string(), value));
                }
            }
            Some("header") => {
                if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "content-type" | "accept" | "authorization"
                ) {
                    continue;
                }
                if let Some(value) =
                    example.or_else(|| required.then(|| param_placeholder(root, param)))
                {
                    headers.push((name.to_string(), value));
                }
            }
            Some("formData") => {
                if param.get("type").and_then(Value::as_str) != Some("file")
                    && let Some(value) =
                        example.or_else(|| required.then(|| param_placeholder(root, param)))
                {
                    form.push((name.to_string(), value));
                }
            }
            Some("body") => v2_body = Some(param),
            _ => {}
        }
    }

    // Body.
    let mut body: Option<String> = None;
    let mut content_type: Option<String> = None;
    if v2 {
        let consumes: Vec<&str> = op
            .get("consumes")
            .or_else(|| root.get("consumes"))
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let Some(param) = v2_body {
            let schema = param.get("schema").unwrap_or(param);
            let value = param
                .get("example")
                .cloned()
                .or_else(|| skeleton(root, schema, &mut Vec::new(), 0));
            if let Some(value) = value {
                body = Some(pretty(&value));
                content_type = Some(
                    consumes
                        .iter()
                        .find(|c| c.contains("json"))
                        .copied()
                        .unwrap_or("application/json")
                        .to_string(),
                );
            }
        } else if !form.is_empty() {
            body = Some(urlencoded(&form));
            content_type = Some("application/x-www-form-urlencoded".to_string());
        }
    } else if let Some(content) = op
        .get("requestBody")
        .and_then(|rb| deref(root, rb))
        .and_then(|rb| rb.get("content"))
        .and_then(Value::as_object)
    {
        let json = content.iter().find(|(key, _)| key.contains("json"));
        let form_media = content
            .iter()
            .find(|(key, _)| key.contains("x-www-form-urlencoded"));
        if let Some((key, media)) = json {
            let value = media_example(root, media);
            if let Some(value) = value {
                body = Some(pretty(&value));
                content_type = Some(key.clone());
            }
        } else if let Some((key, media)) = form_media
            && let Some(Value::Object(map)) = media_example(root, media)
        {
            let pairs: Vec<(String, String)> = map
                .iter()
                .map(|(name, value)| (name.clone(), scalar_text(value)))
                .collect();
            body = Some(urlencoded(&pairs));
            content_type = Some(key.clone());
        }
    }

    // Security: the first alternative of the operation (or document) requirement list.
    let requirements = op.get("security").or_else(|| root.get("security"));
    let mut uses_token = false;
    let mut uses_key = false;
    let mut auth_headers: Vec<(String, String)> = Vec::new();
    if let Some(first) = requirements
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .and_then(Value::as_object)
    {
        for scheme_name in first.keys() {
            let Some(scheme) = security_scheme(root, scheme_name) else {
                continue;
            };
            let kind = scheme.get("type").and_then(Value::as_str).unwrap_or("");
            let location = scheme.get("in").and_then(Value::as_str).unwrap_or("");
            let bearer = kind == "oauth2"
                || (kind == "http"
                    && scheme
                        .get("scheme")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case("bearer")));
            if bearer {
                auth_headers.push(("Authorization".to_string(), "Bearer {{token}}".to_string()));
                uses_token = true;
            } else if kind == "apiKey"
                && let Some(key_name) = scheme.get("name").and_then(Value::as_str)
            {
                uses_key = true;
                match location {
                    "header" => auth_headers.push((key_name.to_string(), "{{apiKey}}".to_string())),
                    "query" => query.push((key_name.to_string(), "{{apiKey}}".to_string())),
                    _ => uses_key = false,
                }
            }
        }
    }

    let mut all_headers = Vec::new();
    all_headers.extend(auth_headers);
    all_headers.extend(headers);
    if let Some(content_type) = content_type {
        all_headers.push(("Content-Type".to_string(), content_type));
    }

    let mut url = format!("{{{{baseUrl}}}}{}", braces_to_vars(path));
    if !query.is_empty() {
        url.push('?');
        url.push_str(
            &query
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&"),
        );
    }

    let upper = method.to_ascii_uppercase();
    let summary = op
        .get("summary")
        .and_then(Value::as_str)
        .or_else(|| op.get("operationId").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let name = summary.map_or_else(|| format!("{upper} {path}"), str::to_string);
    let tag = op
        .get("tags")
        .and_then(Value::as_array)
        .and_then(|tags| tags.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let display = match &tag {
        Some(tag) => format!("{tag} / {name}"),
        None => name,
    };
    Built {
        tag,
        request: Request {
            name: Some(display),
            method: upper,
            url,
            headers: all_headers,
            body,
            line: 0,
            vars,
            asserts: Vec::new(),
            oauth2: None,
        },
        uses_token,
        uses_key,
    }
}

fn media_example(root: &Value, media: &Value) -> Option<Value> {
    if let Some(example) = media.get("example").filter(|v| !v.is_null()) {
        return Some(example.clone());
    }
    if let Some(first) = media
        .get("examples")
        .and_then(Value::as_object)
        .and_then(|map| map.values().next())
    {
        let first = deref(root, first).unwrap_or(first);
        if let Some(value) = first.get("value") {
            return Some(value.clone());
        }
    }
    media
        .get("schema")
        .and_then(|schema| skeleton(root, schema, &mut Vec::new(), 0))
}

fn pretty(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn urlencoded(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Format, import_text, to_http};
    use crate::parse::parse;

    pub(crate) const PETSTORE_JSON: &str = r##"{
      "openapi": "3.0.3",
      "info": {"title": "Petstore", "version": "1.0"},
      "servers": [{"url": "https://{env}.petstore.test/v1/", "variables": {"env": {"default": "api"}}}],
      "security": [{"bearerAuth": []}],
      "paths": {
        "/pets": {
          "get": {
            "tags": ["pets"], "summary": "List pets", "operationId": "listPets",
            "parameters": [
              {"name": "limit", "in": "query", "schema": {"type": "integer", "default": 20}},
              {"name": "status", "in": "query", "schema": {"type": "string", "enum": ["available", "sold"]}},
              {"name": "cursor", "in": "query", "schema": {"type": "string"}},
              {"name": "X-Trace", "in": "header", "example": "abc", "schema": {"type": "string"}}
            ]
          },
          "post": {
            "tags": ["pets"], "operationId": "createPet",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/NewPet"}}}}
          }
        },
        "/pets/{petId}": {
          "parameters": [{"name": "petId", "in": "path", "required": true, "schema": {"type": "integer"}, "example": 7}],
          "get": {"tags": ["pets"], "summary": "Get a pet"},
          "delete": {
            "tags": ["admin"], "summary": "Delete a pet",
            "security": [{"keyAuth": []}]
          }
        },
        "/health": {"get": {"summary": "Health", "security": []}},
        "/login": {
          "post": {
            "summary": "Login",
            "requestBody": {"content": {"application/json": {"example": {"user": "ada", "password": "x"}}}}
          }
        }
      },
      "components": {
        "securitySchemes": {
          "bearerAuth": {"type": "http", "scheme": "bearer"},
          "keyAuth": {"type": "apiKey", "in": "header", "name": "X-API-Key"}
        },
        "schemas": {
          "NewPet": {
            "type": "object",
            "required": ["name"],
            "properties": {
              "id": {"type": "integer", "readOnly": true},
              "name": {"type": "string", "example": "Rex"},
              "tag": {"type": "string"},
              "born": {"type": "string", "format": "date"},
              "owner": {"$ref": "#/components/schemas/Owner"},
              "friends": {"type": "array", "items": {"$ref": "#/components/schemas/NewPet"}}
            }
          },
          "Owner": {
            "type": "object",
            "properties": {"name": {"type": "string"}, "pet": {"$ref": "#/components/schemas/NewPet"}}
          }
        }
      }
    }"##;

    pub(crate) const PETSTORE_YAML: &str = r##"
openapi: 3.0.3
info:
  title: Petstore
  version: "1.0"
servers:
  - url: https://{env}.petstore.test/v1/
    variables:
      env:
        default: api
security:
  - bearerAuth: []
paths:
  /pets:
    get:
      tags: [pets]
      summary: List pets
      operationId: listPets
      parameters:
        - name: limit
          in: query
          schema: {type: integer, default: 20}
        - name: status
          in: query
          schema: {type: string, enum: [available, sold]}
        - name: cursor
          in: query
          schema: {type: string}
        - name: X-Trace
          in: header
          example: abc
          schema: {type: string}
    post:
      tags: [pets]
      operationId: createPet
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/NewPet'
  /pets/{petId}:
    parameters:
      - name: petId
        in: path
        required: true
        schema: {type: integer}
        example: 7
    get:
      tags: [pets]
      summary: Get a pet
    delete:
      tags: [admin]
      summary: Delete a pet
      security:
        - keyAuth: []
  /health:
    get:
      summary: Health
      security: []
  /login:
    post:
      summary: Login
      requestBody:
        content:
          application/json:
            example:
              user: ada
              password: x
components:
  securitySchemes:
    bearerAuth: {type: http, scheme: bearer}
    keyAuth: {type: apiKey, in: header, name: X-API-Key}
  schemas:
    NewPet:
      type: object
      required: [name]
      properties:
        id: {type: integer, readOnly: true}
        name: {type: string, example: Rex}
        tag: {type: string}
        born: {type: string, format: date}
        owner:
          $ref: '#/components/schemas/Owner'
        friends:
          type: array
          items:
            $ref: '#/components/schemas/NewPet'
    Owner:
      type: object
      properties:
        name: {type: string}
        pet:
          $ref: '#/components/schemas/NewPet'
"##;

    fn request<'a>(file: &'a HttpFile, name: &str) -> &'a Request {
        file.requests
            .iter()
            .find(|r| r.name.as_deref() == Some(name))
            .unwrap_or_else(|| {
                panic!(
                    "no request named {name}: {:?}",
                    file.requests.iter().map(|r| &r.name).collect::<Vec<_>>()
                )
            })
    }

    fn check_petstore(text: &str) {
        let imported = import_text(text).unwrap();
        assert_eq!(imported.format, Format::OpenApi);
        assert_eq!(imported.name, "Petstore");
        let file = &imported.file;
        assert_eq!(file.requests.len(), 6);
        let global = |name: &str| {
            file.globals
                .iter()
                .find(|v| v.name == name)
                .map(|v| v.value.clone())
        };
        assert_eq!(
            global("baseUrl").as_deref(),
            Some("https://api.petstore.test/v1")
        );
        assert_eq!(global("token").as_deref(), Some(""));
        assert_eq!(global("apiKey").as_deref(), Some(""));

        let list = request(file, "pets / List pets");
        assert_eq!(list.method, "GET");
        assert_eq!(list.url, "{{baseUrl}}/pets?limit=20&status=available");
        assert!(
            list.headers
                .contains(&("Authorization".into(), "Bearer {{token}}".into()))
        );
        assert!(list.headers.contains(&("X-Trace".into(), "abc".into())));

        let create = request(file, "pets / createPet");
        assert_eq!(create.method, "POST");
        assert!(
            create
                .headers
                .contains(&("Content-Type".into(), "application/json".into()))
        );
        let body: Value = serde_json::from_str(create.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["name"], "Rex");
        assert_eq!(body["tag"], "string");
        assert_eq!(body["born"], "2024-01-01");
        assert!(body.get("id").is_none());
        // The cycle NewPet -> Owner -> NewPet is cut: the nested pet is dropped.
        assert!(body["owner"].get("pet").is_none());
        assert_eq!(body["friends"], serde_json::json!([]));

        let get = request(file, "pets / Get a pet");
        assert_eq!(get.url, "{{baseUrl}}/pets/{{petId}}");
        assert_eq!(
            get.vars,
            vec![Var {
                name: "petId".into(),
                value: "7".into()
            }]
        );

        let delete = request(file, "admin / Delete a pet");
        assert!(
            delete
                .headers
                .contains(&("X-API-Key".into(), "{{apiKey}}".into()))
        );
        assert!(!delete.headers.iter().any(|(k, _)| k == "Authorization"));

        let health = request(file, "Health");
        assert!(health.headers.is_empty());

        let login = request(file, "Login");
        let body: Value = serde_json::from_str(login.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["user"], "ada");

        // Requests are grouped by tag.
        let names: Vec<&str> = file
            .requests
            .iter()
            .map(|r| r.name.as_deref().unwrap())
            .collect();
        let pets: Vec<usize> = (0..names.len())
            .filter(|i| names[*i].starts_with("pets /"))
            .collect();
        assert_eq!(pets.len(), 3);
        assert_eq!(pets[2] - pets[0], 2, "tag groups are contiguous: {names:?}");

        // And the generated .http reads back to the same requests.
        let back = parse(&to_http(file));
        assert_eq!(back.requests.len(), file.requests.len());
        assert_eq!(back.requests[0].url, file.requests[0].url);
    }

    #[test]
    fn petstore_json_imports() {
        check_petstore(PETSTORE_JSON);
    }

    #[test]
    fn petstore_yaml_imports() {
        check_petstore(PETSTORE_YAML);
    }

    #[test]
    fn json_and_yaml_give_the_same_requests() {
        let a = import_text(PETSTORE_JSON).unwrap().file;
        let b = import_text(PETSTORE_YAML).unwrap().file;
        let mut a_names: Vec<_> = a
            .requests
            .iter()
            .map(|r| (r.name.clone(), r.url.clone(), r.body.clone()))
            .collect();
        let mut b_names: Vec<_> = b
            .requests
            .iter()
            .map(|r| (r.name.clone(), r.url.clone(), r.body.clone()))
            .collect();
        a_names.sort();
        b_names.sort();
        assert_eq!(a_names, b_names);
    }

    const SWAGGER2: &str = r##"{
      "swagger": "2.0",
      "info": {"title": "Old API"},
      "host": "api.old.test", "basePath": "/v2", "schemes": ["http", "https"],
      "consumes": ["application/json"],
      "securityDefinitions": {"key": {"type": "apiKey", "in": "query", "name": "api_key"}},
      "security": [{"key": []}],
      "paths": {
        "/items/{id}": {
          "put": {
            "operationId": "putItem",
            "parameters": [
              {"name": "id", "in": "path", "required": true, "type": "string"},
              {"name": "body", "in": "body", "schema": {"$ref": "#/definitions/Item"}},
              {"name": "verbose", "in": "query", "type": "boolean", "required": true}
            ]
          }
        },
        "/form": {
          "post": {
            "consumes": ["application/x-www-form-urlencoded"],
            "parameters": [{"name": "a", "in": "formData", "type": "string", "default": "1"}]
          }
        }
      },
      "definitions": {"Item": {"type": "object", "properties": {"qty": {"type": "integer"}, "tags": {"type": "array", "items": {"type": "string"}}}}}
    }"##;

    #[test]
    fn swagger_2_builds_the_base_url_body_and_query_key() {
        let imported = import_text(SWAGGER2).unwrap();
        assert_eq!(imported.format, Format::OpenApi);
        let file = &imported.file;
        assert_eq!(file.globals[0].value, "https://api.old.test/v2");
        let put = request(file, "putItem");
        assert_eq!(put.method, "PUT");
        assert_eq!(
            put.url,
            "{{baseUrl}}/items/{{id}}?verbose=false&api_key={{apiKey}}"
        );
        assert_eq!(put.vars[0].name, "id");
        let body: Value = serde_json::from_str(put.body.as_deref().unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({"qty": 0, "tags": ["string"]}));
        let form = request(file, "POST /form");
        assert_eq!(form.body.as_deref(), Some("a=1"));
        assert!(form.headers.contains(&(
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into()
        )));
    }

    #[test]
    fn a_self_referencing_schema_does_not_loop() {
        let doc = serde_json::json!({
          "openapi": "3.0.0", "info": {"title": "t"},
          "paths": {"/n": {"post": {"requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Node"}}}}}}},
          "components": {"schemas": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/Node"}, "v": {"type": "integer"}}}}}
        });
        assert!(is_openapi(&doc));
        let (_, file) = convert(&doc);
        let body: Value = serde_json::from_str(file.requests[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({"v": 0}));
        // A $ref to nowhere is skipped, not fatal.
        assert!(
            skeleton(
                &doc,
                &serde_json::json!({"$ref": "#/nope"}),
                &mut Vec::new(),
                0
            )
            .is_none()
        );
    }

    #[test]
    fn documents_without_paths_are_not_openapi() {
        assert!(!is_openapi(&serde_json::json!({"openapi": "3.0.0"})));
        assert!(!is_openapi(&serde_json::json!({"info": {}})));
    }
}
