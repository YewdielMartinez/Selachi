//! "Copy as code": a [`PreparedRequest`] (variables already resolved, exactly what "copy as curl"
//! uses) as a JavaScript `fetch`, a Python `requests` call or a Rust `reqwest` snippet.
//!
//! Like the curl export this is for the user's own clipboard, so values are not masked.

use serde_json::Value;

use crate::client::PreparedRequest;

/// The languages "Copiar como…" offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeFormat {
    Fetch,
    Python,
    Reqwest,
}

impl CodeFormat {
    pub const ALL: [CodeFormat; 3] = [CodeFormat::Fetch, CodeFormat::Python, CodeFormat::Reqwest];

    pub fn label(self) -> &'static str {
        match self {
            CodeFormat::Fetch => "fetch (JavaScript)",
            CodeFormat::Python => "Python requests",
            CodeFormat::Reqwest => "Rust reqwest",
        }
    }

    pub fn generate(self, request: &PreparedRequest) -> String {
        match self {
            CodeFormat::Fetch => to_fetch(request),
            CodeFormat::Python => to_python(request),
            CodeFormat::Reqwest => to_reqwest(request),
        }
    }
}

fn body_text(request: &PreparedRequest) -> Option<String> {
    request
        .body
        .as_ref()
        .filter(|body| !body.is_empty())
        .map(|body| String::from_utf8_lossy(body).into_owned())
}

fn is_json_request(request: &PreparedRequest) -> bool {
    request.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-type") && value.to_ascii_lowercase().contains("json")
    })
}

/// The body as a JSON object/array when the request says it is JSON and it parses.
fn json_body(request: &PreparedRequest, text: &str) -> Option<Value> {
    if !is_json_request(request) {
        return None;
    }
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(|value| value.is_object() || value.is_array())
}

/// A JSON string literal, valid as a JavaScript and a Python string.
fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string())
}

fn indent_tail(text: &str, pad: &str) -> String {
    text.lines().collect::<Vec<_>>().join(&format!("\n{pad}"))
}

/// JavaScript `fetch`.
pub fn to_fetch(request: &PreparedRequest) -> String {
    let url = json_string(&request.url);
    let body = body_text(request);
    let method_is_get = request.method.eq_ignore_ascii_case("GET");
    if method_is_get && request.headers.is_empty() && body.is_none() {
        return format!(
            "const response = await fetch({url});\nconst data = await response.text();\nconsole.log(response.status, data);\n"
        );
    }
    let mut out = format!("const response = await fetch({url}, {{\n");
    out.push_str(&format!("  method: {},\n", json_string(&request.method)));
    if !request.headers.is_empty() {
        out.push_str("  headers: {\n");
        for (name, value) in &request.headers {
            out.push_str(&format!(
                "    {}: {},\n",
                json_string(name),
                json_string(value)
            ));
        }
        out.push_str("  },\n");
    }
    if let Some(body) = &body {
        let literal = match json_body(request, body) {
            Some(value) => {
                let pretty = serde_json::to_string_pretty(&value).unwrap_or_else(|_| body.clone());
                format!("JSON.stringify({})", indent_tail(&pretty, "  "))
            }
            None => json_string(body),
        };
        out.push_str(&format!("  body: {literal},\n"));
    }
    out.push_str("});\nconst data = await response.text();\nconsole.log(response.status, data);\n");
    out
}

fn python_value(value: &Value, depth: usize) -> String {
    let pad = "    ".repeat(depth + 1);
    let close = "    ".repeat(depth);
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(text) => json_string(text),
        Value::Array(items) if items.is_empty() => "[]".to_string(),
        Value::Array(items) => {
            let inner: Vec<String> = items
                .iter()
                .map(|item| format!("{pad}{},", python_value(item, depth + 1)))
                .collect();
            format!("[\n{}\n{close}]", inner.join("\n"))
        }
        Value::Object(map) if map.is_empty() => "{}".to_string(),
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{pad}{}: {},",
                        json_string(key),
                        python_value(item, depth + 1)
                    )
                })
                .collect();
            format!("{{\n{}\n{close}}}", inner.join("\n"))
        }
    }
}

/// Python `requests`.
pub fn to_python(request: &PreparedRequest) -> String {
    let mut out = String::from("import requests\n\nresponse = requests.request(\n");
    out.push_str(&format!("    {},\n", json_string(&request.method)));
    out.push_str(&format!("    {},\n", json_string(&request.url)));
    if !request.headers.is_empty() {
        out.push_str("    headers={\n");
        for (name, value) in &request.headers {
            out.push_str(&format!(
                "        {}: {},\n",
                json_string(name),
                json_string(value)
            ));
        }
        out.push_str("    },\n");
    }
    if let Some(body) = body_text(request) {
        match json_body(request, &body) {
            Some(value) => out.push_str(&format!("    json={},\n", python_value(&value, 1))),
            None => out.push_str(&format!("    data={},\n", json_string(&body))),
        }
    }
    out.push_str(")\nprint(response.status_code)\nprint(response.text)\n");
    out
}

/// A Rust string literal: raw when it is multi-line text without quotes problems, escaped
/// otherwise.
fn rust_string(text: &str) -> String {
    if text.contains('\n') && !text.contains("\"#") && !text.contains('\r') {
        return format!("r#\"{text}\"#");
    }
    format!("{text:?}")
}

fn reqwest_method(method: &str) -> String {
    let upper = method.to_ascii_uppercase();
    match upper.as_str() {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" | "TRACE" | "CONNECT" => {
            format!("reqwest::Method::{upper}")
        }
        _ => format!("reqwest::Method::from_bytes(b{:?})?", upper),
    }
}

/// Rust `reqwest` (async, inside a `tokio` runtime).
pub fn to_reqwest(request: &PreparedRequest) -> String {
    let mut out = String::from("let client = reqwest::Client::new();\nlet response = client\n");
    out.push_str(&format!(
        "    .request({}, {})\n",
        reqwest_method(&request.method),
        rust_string(&request.url)
    ));
    for (name, value) in &request.headers {
        out.push_str(&format!(
            "    .header({}, {})\n",
            rust_string(name),
            rust_string(value)
        ));
    }
    if let Some(body) = body_text(request) {
        out.push_str(&format!("    .body({})\n", rust_string(&body)));
    }
    out.push_str("    .send()\n    .await?;\nprintln!(\"{}\", response.status());\nprintln!(\"{}\", response.text().await?);\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post() -> PreparedRequest {
        PreparedRequest {
            method: "POST".into(),
            url: "https://api.test/users?id=1".into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Authorization".into(), "Bearer abc".into()),
            ],
            body: Some(br#"{"name":"Ada","tags":["a"],"ok":true,"n":null}"#.to_vec()),
        }
    }

    fn get() -> PreparedRequest {
        PreparedRequest {
            method: "GET".into(),
            url: "https://api.test/health".into(),
            headers: vec![],
            body: None,
        }
    }

    #[test]
    fn fetch_for_a_json_post() {
        let code = to_fetch(&post());
        assert!(
            code.starts_with("const response = await fetch(\"https://api.test/users?id=1\", {")
        );
        assert!(code.contains("  method: \"POST\","));
        assert!(code.contains("    \"Authorization\": \"Bearer abc\","));
        assert!(code.contains("  body: JSON.stringify({\n    \"name\": \"Ada\","));
        assert!(code.contains("console.log(response.status, data);"));
    }

    #[test]
    fn fetch_for_a_bare_get_and_a_text_body() {
        assert_eq!(
            to_fetch(&get()),
            "const response = await fetch(\"https://api.test/health\");\nconst data = await response.text();\nconsole.log(response.status, data);\n"
        );
        let text = PreparedRequest {
            method: "PUT".into(),
            url: "http://x".into(),
            headers: vec![("Content-Type".into(), "text/plain".into())],
            body: Some(b"he said \"hi\"\nbye".to_vec()),
        };
        assert!(to_fetch(&text).contains(r#"body: "he said \"hi\"\nbye","#));
    }

    #[test]
    fn python_uses_json_when_it_can() {
        let code = to_python(&post());
        assert!(code.starts_with("import requests\n\nresponse = requests.request(\n    \"POST\",\n    \"https://api.test/users?id=1\",\n"));
        assert!(code.contains("        \"Content-Type\": \"application/json\","));
        assert!(code.contains("    json={\n"));
        assert!(code.contains("        \"ok\": True,"));
        assert!(code.contains("        \"n\": None,"));
        assert!(code.contains("        \"tags\": [\n            \"a\",\n        ],"));
        assert!(code.ends_with("print(response.status_code)\nprint(response.text)\n"));
    }

    #[test]
    fn python_falls_back_to_data_for_other_bodies() {
        let mut request = post();
        request.headers = vec![("Content-Type".into(), "text/plain".into())];
        let code = to_python(&request);
        assert!(code.contains("    data=\"{\\\"name\\\":"));
        assert!(!code.contains("json="));
        let plain = to_python(&get());
        assert!(!plain.contains("headers="));
        assert!(!plain.contains("data="));
    }

    #[test]
    fn reqwest_chains_headers_and_body() {
        let code = to_reqwest(&post());
        assert!(code.starts_with("let client = reqwest::Client::new();\nlet response = client\n"));
        assert!(
            code.contains("    .request(reqwest::Method::POST, \"https://api.test/users?id=1\")\n")
        );
        assert!(code.contains("    .header(\"Authorization\", \"Bearer abc\")\n"));
        assert!(code.contains("    .body(\"{\\\"name\\\":\\\"Ada\\\""));
        assert!(code.contains("    .send()\n    .await?;"));
        let odd = PreparedRequest {
            method: "propfind".into(),
            ..get()
        };
        assert!(to_reqwest(&odd).contains("reqwest::Method::from_bytes(b\"PROPFIND\")?"));
        let multi = PreparedRequest {
            method: "POST".into(),
            url: "http://x".into(),
            headers: vec![],
            body: Some(b"a\nb".to_vec()),
        };
        assert!(to_reqwest(&multi).contains(".body(r#\"a\nb\"#)"));
    }

    #[test]
    fn the_format_list_dispatches() {
        for format in CodeFormat::ALL {
            let code = format.generate(&post());
            assert!(code.contains("api.test/users"), "{}", format.label());
        }
    }
}
