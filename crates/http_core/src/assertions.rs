//! Simple per-request assertions, stored in the `.http` file as `# @assert ...` comment lines (so
//! the file stays valid for every other tool) and checked against the response.
//!
//! ```text
//! status == 200            status != 404          status >= 200
//! status in 2xx            status in 200-204,301  time < 500        (milliseconds)
//! $.data.items[0].id == 5  $.ok exists            $.err missing
//! $.items[*].name contains Ada                    $.name == "Ada"
//! header content-type contains json               header x-id exists
//! body contains hello
//! ```
//!
//! The path language is a small JSONPath subset written by hand: `$`, `.key`, `['key']`, `[0]` and
//! the wildcards `[*]` / `.*`. A path that selects several values passes `==` / `contains` / the
//! ordering operators when any of them does, and `!=` when none of them equals the value.
//! Values are JSON literals (`5`, `true`, `null`, `"text"`) or bare text.

use serde_json::Value;

/// What an assertion is checked against.
#[derive(Debug, Clone, Copy)]
pub struct ResponseView<'a> {
    pub status: u16,
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    pub elapsed_ms: u64,
}

/// The verdict of one assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssertOutcome {
    /// The assertion text as written.
    pub source: String,
    pub passed: bool,
    /// Spanish explanation (what was received, or why the assertion is invalid).
    pub detail: String,
}

/// Checks every assertion; an invalid one fails with the reason in `detail`.
pub fn evaluate_all(sources: &[String], response: &ResponseView<'_>) -> Vec<AssertOutcome> {
    let mut parsed_body: Option<Option<Value>> = None;
    sources
        .iter()
        .map(|source| {
            let (passed, detail) = match Assertion::parse(source) {
                Ok(assertion) => assertion.check(response, &mut parsed_body),
                Err(error) => (false, error),
            };
            AssertOutcome {
                source: source.clone(),
                passed,
                detail,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    fn from_op(op: &str) -> Option<Self> {
        Some(match op {
            "==" | "=" | "eq" => Cmp::Eq,
            "!=" | "ne" => Cmp::Ne,
            "<" | "lt" => Cmp::Lt,
            "<=" | "le" => Cmp::Le,
            ">" | "gt" => Cmp::Gt,
            ">=" | "ge" => Cmp::Ge,
            _ => return None,
        })
    }

    fn numbers(self, left: f64, right: f64) -> bool {
        match self {
            Cmp::Eq => left == right,
            Cmp::Ne => left != right,
            Cmp::Lt => left < right,
            Cmp::Le => left <= right,
            Cmp::Gt => left > right,
            Cmp::Ge => left >= right,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum TextTest {
    Exists,
    Missing,
    Contains(String),
    Cmp(Cmp, String),
}

#[derive(Debug, Clone, PartialEq)]
enum JsonTest {
    Exists,
    Missing,
    Contains(Value, String),
    Cmp(Cmp, Value, String),
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Status(Cmp, u64),
    StatusIn(Vec<(u16, u16)>),
    Time(Cmp, u64),
    Header(String, TextTest),
    Body(TextTest),
    Json(JsonPath, JsonTest),
}

/// A parsed assertion.
#[derive(Debug, Clone, PartialEq)]
pub struct Assertion(Kind);

impl Assertion {
    pub fn parse(source: &str) -> Result<Self, String> {
        let text = source.trim();
        let (word, rest) = split_word(text);
        match word {
            "status" => parse_status(rest),
            "time" => {
                let (op, value) = split_word(rest);
                let cmp = Cmp::from_op(op).ok_or_else(|| format!("Operador no válido: «{op}»."))?;
                let ms: u64 = value
                    .trim()
                    .trim_end_matches("ms")
                    .trim()
                    .parse()
                    .map_err(|_| "El tiempo debe ser un número de milisegundos.".to_string())?;
                Ok(Assertion(Kind::Time(cmp, ms)))
            }
            "header" => {
                let (name, rest) = split_word(rest);
                if name.is_empty() {
                    return Err("Falta el nombre de la cabecera.".to_string());
                }
                Ok(Assertion(Kind::Header(
                    name.to_ascii_lowercase(),
                    parse_text_test(rest)?,
                )))
            }
            "body" => Ok(Assertion(Kind::Body(parse_text_test(rest)?))),
            _ if text.starts_with('$') => {
                let (path, rest) = split_path(text);
                let path = JsonPath::parse(path)?;
                Ok(Assertion(Kind::Json(path, parse_json_test(rest)?)))
            }
            _ => {
                Err("Aserción no reconocida: usa status, time, header, body o $.ruta.".to_string())
            }
        }
    }

    fn check(
        &self,
        response: &ResponseView<'_>,
        body_json: &mut Option<Option<Value>>,
    ) -> (bool, String) {
        match &self.0 {
            Kind::Status(cmp, expected) => (
                cmp.numbers(f64::from(response.status), *expected as f64),
                format!("estado recibido: {}", response.status),
            ),
            Kind::StatusIn(ranges) => (
                ranges
                    .iter()
                    .any(|(low, high)| (*low..=*high).contains(&response.status)),
                format!("estado recibido: {}", response.status),
            ),
            Kind::Time(cmp, expected) => (
                cmp.numbers(response.elapsed_ms as f64, *expected as f64),
                format!("tiempo: {} ms", response.elapsed_ms),
            ),
            Kind::Header(name, test) => {
                let found: Vec<&str> = response
                    .headers
                    .iter()
                    .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.as_str())
                    .collect();
                if found.is_empty() {
                    return (
                        matches!(test, TextTest::Missing),
                        "la cabecera no está".into(),
                    );
                }
                let value = found.join(", ");
                (
                    text_passes(test, Some(&value)),
                    format!("valor: {}", short(&value)),
                )
            }
            Kind::Body(test) => {
                let body = String::from_utf8_lossy(response.body);
                (
                    text_passes(test, Some(&body)),
                    format!("{} bytes", response.body.len()),
                )
            }
            Kind::Json(path, test) => {
                let root =
                    body_json.get_or_insert_with(|| serde_json::from_slice(response.body).ok());
                let Some(root) = root else {
                    return (false, "la respuesta no es JSON".to_string());
                };
                let selected = path.select(root);
                json_passes(test, &selected)
            }
        }
    }
}

fn text_passes(test: &TextTest, value: Option<&str>) -> bool {
    match (test, value) {
        (TextTest::Exists, v) => v.is_some(),
        (TextTest::Missing, v) => v.is_none(),
        (TextTest::Contains(needle), Some(v)) => v
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase()),
        (TextTest::Cmp(Cmp::Eq, expected), Some(v)) => v.trim() == expected,
        (TextTest::Cmp(Cmp::Ne, expected), Some(v)) => v.trim() != expected,
        _ => false,
    }
}

fn json_passes(test: &JsonTest, selected: &[&Value]) -> (bool, String) {
    if selected.is_empty() {
        return (
            matches!(test, JsonTest::Missing),
            "la ruta no existe".to_string(),
        );
    }
    let shown = selected
        .iter()
        .take(3)
        .map(|value| short(&value.to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    let detail = format!("valor: {shown}");
    let passed = match test {
        JsonTest::Exists => true,
        JsonTest::Missing => false,
        JsonTest::Contains(expected, raw) => selected.iter().any(|value| match value {
            Value::String(text) => text.contains(raw.as_str()),
            Value::Array(items) => items.iter().any(|item| json_eq(item, expected, raw)),
            Value::Object(map) => map.contains_key(raw.as_str()),
            _ => false,
        }),
        JsonTest::Cmp(Cmp::Eq, expected, raw) => {
            selected.iter().any(|value| json_eq(value, expected, raw))
        }
        JsonTest::Cmp(Cmp::Ne, expected, raw) => {
            !selected.iter().any(|value| json_eq(value, expected, raw))
        }
        JsonTest::Cmp(cmp, expected, raw) => {
            let right = expected.as_f64().or_else(|| raw.parse().ok());
            match right {
                Some(right) => selected
                    .iter()
                    .filter_map(|value| value.as_f64())
                    .any(|left| cmp.numbers(left, right)),
                None => false,
            }
        }
    };
    (passed, detail)
}

fn json_eq(value: &Value, expected: &Value, raw: &str) -> bool {
    if let (Some(a), Some(b)) = (value.as_f64(), expected.as_f64()) {
        return a == b;
    }
    if value == expected {
        return true;
    }
    matches!(value, Value::String(text) if text == raw)
}

fn short(text: &str) -> String {
    const MAX: usize = 60;
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(MAX).collect();
    cut.push('…');
    cut
}

fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (text, ""),
    }
}

/// Splits `$.a['x y'][0] == 5` into the path and the rest (spaces inside brackets/quotes stay).
fn split_path(text: &str) -> (&str, &str) {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    for (at, ch) in text.char_indices() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') if depth > 0 => quote = Some(ch),
            (None, '[') => depth += 1,
            (None, ']') => depth = depth.saturating_sub(1),
            (None, c) if c.is_whitespace() && depth == 0 => {
                return (&text[..at], text[at..].trim());
            }
            _ => {}
        }
    }
    (text, "")
}

fn parse_status(rest: &str) -> Result<Assertion, String> {
    let (op, value) = split_word(rest);
    if op == "in" {
        let mut ranges = Vec::new();
        for item in value.split(',') {
            let item = item.trim().to_ascii_lowercase();
            let range = if let Some(class) = item.strip_suffix("xx") {
                let class: u16 = class
                    .parse()
                    .ok()
                    .filter(|c| (1..=5).contains(c))
                    .ok_or("Clase de estado no válida (usa 2xx).")?;
                (class * 100, class * 100 + 99)
            } else if let Some((low, high)) = item.split_once('-') {
                let low = low
                    .trim()
                    .parse()
                    .map_err(|_| "Rango de estados no válido.")?;
                let high = high
                    .trim()
                    .parse()
                    .map_err(|_| "Rango de estados no válido.")?;
                (low, high)
            } else {
                let code: u16 = item.parse().map_err(|_| "Código de estado no válido.")?;
                (code, code)
            };
            ranges.push(range);
        }
        if ranges.is_empty() {
            return Err("Falta el estado esperado.".to_string());
        }
        return Ok(Assertion(Kind::StatusIn(ranges)));
    }
    let cmp = Cmp::from_op(op).ok_or_else(|| format!("Operador no válido: «{op}»."))?;
    let code: u64 = value
        .parse()
        .map_err(|_| "El estado debe ser un número (por ejemplo 200).".to_string())?;
    Ok(Assertion(Kind::Status(cmp, code)))
}

fn parse_text_test(rest: &str) -> Result<TextTest, String> {
    let (op, value) = split_word(rest);
    match op {
        "exists" => Ok(TextTest::Exists),
        "missing" => Ok(TextTest::Missing),
        "contains" if !value.is_empty() => Ok(TextTest::Contains(unquote(value))),
        _ => match Cmp::from_op(op) {
            Some(cmp @ (Cmp::Eq | Cmp::Ne)) if !value.is_empty() => {
                Ok(TextTest::Cmp(cmp, unquote(value)))
            }
            _ => Err(
                "Usa «contains texto», «== texto», «!= texto», «exists» o «missing».".to_string(),
            ),
        },
    }
}

fn parse_json_test(rest: &str) -> Result<JsonTest, String> {
    let (op, value) = split_word(rest);
    let literal = |text: &str| {
        let parsed =
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_string()));
        (parsed, unquote(text))
    };
    match op {
        "exists" => Ok(JsonTest::Exists),
        "missing" => Ok(JsonTest::Missing),
        "contains" if !value.is_empty() => {
            let (parsed, raw) = literal(value);
            Ok(JsonTest::Contains(parsed, raw))
        }
        _ => match Cmp::from_op(op) {
            Some(cmp) if !value.is_empty() => {
                let (parsed, raw) = literal(value);
                Ok(JsonTest::Cmp(cmp, parsed, raw))
            }
            _ => Err(
                "Usa «== valor», «!= valor», «< valor», «contains valor», «exists» o «missing»."
                    .to_string(),
            ),
        },
    }
}

fn unquote(text: &str) -> String {
    let text = text.trim();
    if text.len() >= 2
        && ((text.starts_with('"') && text.ends_with('"'))
            || (text.starts_with('\'') && text.ends_with('\'')))
    {
        return text[1..text.len() - 1].to_string();
    }
    text.to_string()
}

// ------------------------------------------------------------------------------------------
// JSONPath-lite
// ------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Key(String),
    Index(usize),
    Wildcard,
}

/// `$`, `.key`, `['key']`, `[n]`, `[*]` and `.*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPath {
    segments: Vec<Segment>,
}

impl JsonPath {
    pub fn parse(text: &str) -> Result<Self, String> {
        let invalid = || format!("Ruta JSON no válida: «{text}».");
        let rest = text.trim().strip_prefix('$').ok_or_else(invalid)?;
        let chars: Vec<char> = rest.chars().collect();
        let mut segments = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '.' => {
                    i += 1;
                    let start = i;
                    while i < chars.len() && !matches!(chars[i], '.' | '[') {
                        i += 1;
                    }
                    let key: String = chars[start..i].iter().collect();
                    match key.as_str() {
                        "" => return Err(invalid()),
                        "*" => segments.push(Segment::Wildcard),
                        _ => segments.push(Segment::Key(key)),
                    }
                }
                '[' => {
                    i += 1;
                    let start = i;
                    let quote = chars.get(i).copied().filter(|c| matches!(c, '\'' | '"'));
                    if let Some(q) = quote {
                        i += 1;
                        let key_start = i;
                        while i < chars.len() && chars[i] != q {
                            i += 1;
                        }
                        if i >= chars.len() || chars.get(i + 1) != Some(&']') {
                            return Err(invalid());
                        }
                        segments.push(Segment::Key(chars[key_start..i].iter().collect()));
                        i += 2;
                    } else {
                        while i < chars.len() && chars[i] != ']' {
                            i += 1;
                        }
                        if i >= chars.len() {
                            return Err(invalid());
                        }
                        let inner: String = chars[start..i].iter().collect();
                        i += 1;
                        match inner.trim() {
                            "*" => segments.push(Segment::Wildcard),
                            index => {
                                segments.push(Segment::Index(index.parse().map_err(|_| invalid())?))
                            }
                        }
                    }
                }
                _ => return Err(invalid()),
            }
        }
        Ok(Self { segments })
    }

    /// The values the path selects (several with a wildcard, none when it does not exist).
    pub fn select<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        let mut current = vec![root];
        for segment in &self.segments {
            let mut next = Vec::new();
            for value in current {
                match (segment, value) {
                    (Segment::Key(key), Value::Object(map)) => next.extend(map.get(key)),
                    (Segment::Index(index), Value::Array(items)) => next.extend(items.get(*index)),
                    (Segment::Wildcard, Value::Array(items)) => next.extend(items.iter()),
                    (Segment::Wildcard, Value::Object(map)) => next.extend(map.values()),
                    _ => {}
                }
            }
            if next.is_empty() {
                return next;
            }
            current = next;
        }
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn headers() -> Vec<(String, String)> {
        vec![
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("X-Id".into(), "abc".into()),
        ]
    }

    fn run(source: &str, status: u16, body: &str) -> AssertOutcome {
        let headers = headers();
        let view = ResponseView {
            status,
            headers: &headers,
            body: body.as_bytes(),
            elapsed_ms: 120,
        };
        evaluate_all(&[source.to_string()], &view).remove(0)
    }

    #[test]
    fn jsonpath_selects_keys_indexes_and_wildcards() {
        let doc = json!({"data":{"items":[{"id":5,"n":"a"},{"id":6,"n":"b"}]},"a b":1});
        let sel = |p: &str| JsonPath::parse(p).unwrap().select(&doc);
        assert_eq!(sel("$.data.items[0].id"), vec![&json!(5)]);
        assert_eq!(sel("$.data.items[*].n"), vec![&json!("a"), &json!("b")]);
        assert_eq!(sel("$['a b']"), vec![&json!(1)]);
        assert_eq!(sel("$.data.items[7]"), Vec::<&Value>::new());
        assert_eq!(sel("$.data.*").len(), 1);
        assert_eq!(sel("$").len(), 1);
        assert!(sel("$.nope.deeper").is_empty());
    }

    #[test]
    fn invalid_paths_are_rejected() {
        for bad in ["data", "$.", "$.a[", "$.a[x]", "$[\"a]", "$a"] {
            assert!(JsonPath::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn status_assertions() {
        assert!(run("status == 200", 200, "").passed);
        assert!(!run("status == 200", 404, "").passed);
        assert!(run("status != 500", 200, "").passed);
        assert!(run("status >= 200", 201, "").passed);
        assert!(run("status in 2xx", 204, "").passed);
        assert!(!run("status in 2xx", 301, "").passed);
        assert!(run("status in 200-204,301", 301, "").passed);
        assert!(run("status in 404", 404, "").passed);
        let failed = run("status == 200", 500, "");
        assert_eq!(failed.detail, "estado recibido: 500");
        assert!(!run("status == x", 200, "").passed);
        assert!(!run("status in 9xx", 200, "").passed);
    }

    #[test]
    fn json_assertions() {
        let body =
            r#"{"ok":true,"data":{"items":[{"id":5,"name":"Ada"},{"id":7,"name":"Bob"}],"n":2.0}}"#;
        assert!(run("$.data.items[0].id == 5", 200, body).passed);
        assert!(!run("$.data.items[0].id == 6", 200, body).passed);
        assert!(run("$.data.items[*].id == 7", 200, body).passed);
        assert!(run("$.data.n == 2", 200, body).passed);
        assert!(run("$.ok == true", 200, body).passed);
        assert!(run("$.ok exists", 200, body).passed);
        assert!(!run("$.nope exists", 200, body).passed);
        assert!(run("$.nope missing", 200, body).passed);
        assert!(run("$.data.items[1].name == \"Bob\"", 200, body).passed);
        assert!(run("$.data.items[1].name == Bob", 200, body).passed);
        assert!(run("$.data.items[*].name contains Ada", 200, body).passed);
        assert!(run("$.data.items[0].name contains Ad", 200, body).passed);
        assert!(run("$.data.items[0].id < 10", 200, body).passed);
        assert!(!run("$.data.items[0].id > 10", 200, body).passed);
        assert!(run("$.data.items[0].id != 9", 200, body).passed);
        assert!(!run("$.nope != 9", 200, body).passed);
        let not_json = run("$.a == 1", 200, "<html>");
        assert!(!not_json.passed);
        assert_eq!(not_json.detail, "la respuesta no es JSON");
        assert_eq!(run("$.data.items[0].id == 6", 200, body).detail, "valor: 5");
    }

    #[test]
    fn header_body_and_time_assertions() {
        assert!(run("header content-type contains json", 200, "").passed);
        assert!(run("header Content-Type contains JSON", 200, "").passed);
        assert!(!run("header content-type contains xml", 200, "").passed);
        assert!(run("header x-id == abc", 200, "").passed);
        assert!(run("header x-id exists", 200, "").passed);
        assert!(!run("header x-nope exists", 200, "").passed);
        assert!(run("header x-nope missing", 200, "").passed);
        assert!(run("body contains hello", 200, "say hello").passed);
        assert!(run("time < 500", 200, "").passed);
        assert!(!run("time < 100ms", 200, "").passed);
    }

    #[test]
    fn unknown_assertions_fail_with_a_reason() {
        let outcome = run("something odd", 200, "");
        assert!(!outcome.passed);
        assert!(outcome.detail.contains("no reconocida"));
        assert!(!run("$.a ~ 1", 200, "{}").passed);
        assert!(!run("header", 200, "").passed);
    }

    #[test]
    fn evaluate_all_keeps_order_and_source() {
        let headers = headers();
        let view = ResponseView {
            status: 200,
            headers: &headers,
            body: b"{\"a\":1}",
            elapsed_ms: 1,
        };
        let out = evaluate_all(
            &["status == 200".to_string(), "$.a == 2".to_string()],
            &view,
        );
        assert_eq!(out.len(), 2);
        assert!(out[0].passed && !out[1].passed);
        assert_eq!(out[1].source, "$.a == 2");
    }
}
