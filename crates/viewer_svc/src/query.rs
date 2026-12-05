//! Filtro tipo `jq` para JSON y NDJSON: un subconjunto escrito a mano (sin dependencias nuevas).
//!
//! Sintaxis, con `|` entre etapas:
//!
//! * `.`                  el valor entero
//! * `.a.b`, `."a-b"`     campos (inexistente = `null`)
//! * `.[0]`, `.a[-1]`     índices, negativos desde el final (fuera de rango = nada)
//! * `.[]`, `.a[]`        todos los hijos de un array u objeto
//! * `["a-b"]`            clave entre corchetes (es el mismo formato que las rutas que muestra la vista)
//! * `select(<ruta>)`     conserva el valor si la ruta da algo que no sea `null` ni `false`
//! * `select(<ruta> OP <literal>)`, con OP en `== != < <= > >=` y literal `"texto"`, número,
//!   `true`, `false` o `null`
//!
//! Tipos incompatibles (pedir `.campo` a un número, `[]` a un texto) no producen resultados en
//! lugar de error, para que un filtro sobre un NDJSON heterogéneo siga funcionando.
//! No hay funciones (`map`, `length`...), arrays ni aritmética: se devuelve error.

use std::cmp::Ordering;

use serde_json::Value;

use crate::structured::Format;

/// Resultados guardados por consulta. Más allá, `QueryOutcome::total` sigue contando.
pub const MAX_HITS: usize = 5000;
const PREVIEW_CHARS: usize = 200;

/// One step of a value's path, as shown to the user (`$.items[2].name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSeg {
    Key(String),
    Index(usize),
}

/// `$` followed by `.key`, `["odd key"]` and `[index]` segments.
pub fn format_path(segs: &[PathSeg]) -> String {
    let mut out = String::from("$");
    for seg in segs {
        match seg {
            PathSeg::Index(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
            PathSeg::Key(k) if is_ident(k) => {
                out.push('.');
                out.push_str(k);
            }
            PathSeg::Key(k) => {
                out.push('[');
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(']');
            }
        }
    }
    out
}

fn is_ident(k: &str) -> bool {
    let mut chars = k.chars();
    matches!(chars.next(), Some(c) if is_ident_start(c)) && chars.all(is_ident_char)
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[derive(Debug, Clone, PartialEq)]
enum Step {
    Key(String),
    Index(i64),
    Iter,
}

#[derive(Debug, Clone, PartialEq)]
enum Lit {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Path(Vec<Step>),
    Select(Vec<Step>, Option<(Op, Lit)>),
}

/// A parsed filter.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    stages: Vec<Stage>,
}

/// One output of a filter: where it sits in the document and the value itself.
#[derive(Debug, Clone)]
pub struct Match<'a> {
    pub path: Vec<PathSeg>,
    pub value: &'a Value,
}

static NULL: Value = Value::Null;

impl Query {
    /// Parses a filter. Errors are short Spanish sentences with the position.
    pub fn parse(src: &str) -> Result<Query, String> {
        if src.trim().is_empty() {
            return Err("escribe un filtro, por ejemplo .items[] | select(.ok == true)".into());
        }
        let mut p = Parser {
            c: src.chars().collect(),
            i: 0,
        };
        let mut stages = vec![p.stage()?];
        loop {
            p.ws();
            if !p.eat('|') {
                break;
            }
            stages.push(p.stage()?);
        }
        p.ws();
        match p.peek() {
            None => Ok(Query { stages }),
            Some(c) => p.err(&format!("carácter no esperado '{c}'")),
        }
    }

    /// Runs the filter over `input`. Values are borrowed from it; paths are built on the way.
    pub fn run<'a>(&self, input: &'a Value) -> Vec<Match<'a>> {
        let mut items = vec![Match {
            path: Vec::new(),
            value: input,
        }];
        for stage in &self.stages {
            items = match stage {
                Stage::Path(steps) => apply(steps, items),
                Stage::Select(steps, cond) => items
                    .into_iter()
                    .filter(|m| keep(steps, cond.as_ref(), m.value))
                    .collect(),
            };
        }
        items
    }
}

fn apply<'a>(steps: &[Step], mut items: Vec<Match<'a>>) -> Vec<Match<'a>> {
    for step in steps {
        let mut next = Vec::with_capacity(items.len());
        for m in items {
            step_into(step, m, &mut next);
        }
        items = next;
    }
    items
}

fn with_seg(path: &[PathSeg], seg: PathSeg) -> Vec<PathSeg> {
    let mut p = path.to_vec();
    p.push(seg);
    p
}

fn step_into<'a>(step: &Step, m: Match<'a>, out: &mut Vec<Match<'a>>) {
    let Match { path, value } = m;
    match (step, value) {
        (Step::Key(k), Value::Object(map)) => out.push(Match {
            path: with_seg(&path, PathSeg::Key(k.clone())),
            value: map.get(k).unwrap_or(&NULL),
        }),
        (Step::Key(k), Value::Null) => out.push(Match {
            path: with_seg(&path, PathSeg::Key(k.clone())),
            value: &NULL,
        }),
        (Step::Index(i), Value::Array(items)) => {
            if let Some(j) = resolve_index(*i, items.len()) {
                out.push(Match {
                    path: with_seg(&path, PathSeg::Index(j)),
                    value: &items[j],
                });
            }
        }
        (Step::Index(_), Value::Null) => out.push(Match { path, value: &NULL }),
        (Step::Iter, Value::Array(items)) => {
            for (j, v) in items.iter().enumerate() {
                out.push(Match {
                    path: with_seg(&path, PathSeg::Index(j)),
                    value: v,
                });
            }
        }
        (Step::Iter, Value::Object(map)) => {
            for (k, v) in map.iter() {
                out.push(Match {
                    path: with_seg(&path, PathSeg::Key(k.clone())),
                    value: v,
                });
            }
        }
        // Incompatible types produce nothing (see the module docs).
        _ => {}
    }
}

fn resolve_index(i: i64, len: usize) -> Option<usize> {
    let idx = if i < 0 {
        len.checked_sub(i.unsigned_abs() as usize)?
    } else {
        usize::try_from(i).ok()?
    };
    (idx < len).then_some(idx)
}

fn keep(steps: &[Step], cond: Option<&(Op, Lit)>, v: &Value) -> bool {
    let outs = apply(
        steps,
        vec![Match {
            path: Vec::new(),
            value: v,
        }],
    );
    match cond {
        None => outs
            .iter()
            .any(|m| !matches!(m.value, Value::Null | Value::Bool(false))),
        Some((op, lit)) => outs.iter().any(|m| compare(*op, m.value, lit)),
    }
}

fn ordering(v: &Value, lit: &Lit) -> Option<Ordering> {
    match (v, lit) {
        (Value::Number(n), Lit::Num(x)) => n.as_f64()?.partial_cmp(x),
        (Value::String(s), Lit::Str(t)) => Some(s.as_str().cmp(t.as_str())),
        (Value::Bool(a), Lit::Bool(b)) => Some(a.cmp(b)),
        (Value::Null, Lit::Null) => Some(Ordering::Equal),
        _ => None,
    }
}

fn compare(op: Op, v: &Value, lit: &Lit) -> bool {
    let o = ordering(v, lit);
    match op {
        Op::Eq => o == Some(Ordering::Equal),
        Op::Ne => o != Some(Ordering::Equal),
        Op::Lt => o == Some(Ordering::Less),
        Op::Le => matches!(o, Some(Ordering::Less | Ordering::Equal)),
        Op::Gt => o == Some(Ordering::Greater),
        Op::Ge => matches!(o, Some(Ordering::Greater | Ordering::Equal)),
    }
}

// ---- parser ------------------------------------------------------------------------------------

struct Parser {
    c: Vec<char>,
    i: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.i += 1;
        }
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn err<T>(&self, msg: &str) -> Result<T, String> {
        Err(format!("{msg} (posición {})", self.i + 1))
    }

    /// Consumes the keyword `w` when it is not the start of a longer name.
    fn word(&mut self, w: &str) -> bool {
        let n = w.chars().count();
        let same = w
            .chars()
            .enumerate()
            .all(|(k, ch)| self.c.get(self.i + k) == Some(&ch));
        let boundary = !self.c.get(self.i + n).is_some_and(|c| is_ident_char(*c));
        if same && boundary {
            self.i += n;
            true
        } else {
            false
        }
    }

    fn stage(&mut self) -> Result<Stage, String> {
        self.ws();
        if self.word("select") {
            self.ws();
            if !self.eat('(') {
                return self.err("se esperaba '(' después de select");
            }
            let steps = self.path()?;
            self.ws();
            let cond = match self.op() {
                Some(op) => {
                    self.ws();
                    Some((op, self.literal()?))
                }
                None => None,
            };
            self.ws();
            if !self.eat(')') {
                return self.err("se esperaba ')' para cerrar select");
            }
            return Ok(Stage::Select(steps, cond));
        }
        if self.peek().is_some_and(char::is_alphabetic) {
            return self.err("función no soportada: solo rutas y select(...)");
        }
        Ok(Stage::Path(self.path()?))
    }

    fn op(&mut self) -> Option<Op> {
        let two =
            |p: &Parser, a: char, b: char| p.c.get(p.i) == Some(&a) && p.c.get(p.i + 1) == Some(&b);
        let (op, len) = if two(self, '=', '=') {
            (Op::Eq, 2)
        } else if two(self, '!', '=') {
            (Op::Ne, 2)
        } else if two(self, '<', '=') {
            (Op::Le, 2)
        } else if two(self, '>', '=') {
            (Op::Ge, 2)
        } else if self.peek() == Some('<') {
            (Op::Lt, 1)
        } else if self.peek() == Some('>') {
            (Op::Gt, 1)
        } else {
            return None;
        };
        self.i += len;
        Some(op)
    }

    fn path(&mut self) -> Result<Vec<Step>, String> {
        self.ws();
        // `$` is accepted as the root too, so a path copied from the viewer pastes as a filter.
        let rooted = self.eat('$');
        if !rooted && !self.eat('.') {
            return self.err("se esperaba una ruta que empiece por '.' (ej. .items[0].name)");
        }
        let mut steps = Vec::new();
        // The first key may follow the dot directly: `.a`, `."a-b"`. `.` alone is the identity.
        if !rooted {
            match self.peek() {
                Some('"') => steps.push(Step::Key(self.string()?)),
                Some(c) if is_ident_start(c) => steps.push(Step::Key(self.ident())),
                _ => {}
            }
        }
        loop {
            match self.peek() {
                Some('[') => {
                    self.i += 1;
                    steps.push(self.bracket()?);
                }
                Some('.')
                    if self
                        .c
                        .get(self.i + 1)
                        .is_some_and(|c| is_ident_start(*c) || *c == '"') =>
                {
                    self.i += 1;
                    steps.push(if self.peek() == Some('"') {
                        Step::Key(self.string()?)
                    } else {
                        Step::Key(self.ident())
                    });
                }
                _ => return Ok(steps),
            }
        }
    }

    /// After `[`: `]`, `"key"`, or an integer index (negative counts from the end).
    fn bracket(&mut self) -> Result<Step, String> {
        self.ws();
        let step = match self.peek() {
            Some(']') => {
                self.i += 1;
                return Ok(Step::Iter);
            }
            Some('"') => Step::Key(self.string()?),
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let start = self.i;
                self.i += 1;
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
                let text: String = self.c[start..self.i].iter().collect();
                match text.parse::<i64>() {
                    Ok(n) => Step::Index(n),
                    Err(_) => return self.err("índice no válido"),
                }
            }
            _ => return self.err("dentro de [] va un índice, una \"clave\" o nada"),
        };
        self.ws();
        if !self.eat(']') {
            return self.err("se esperaba ']'");
        }
        Ok(step)
    }

    fn ident(&mut self) -> String {
        let start = self.i;
        while self.peek().is_some_and(is_ident_char) {
            self.i += 1;
        }
        self.c[start..self.i].iter().collect()
    }

    fn string(&mut self) -> Result<String, String> {
        if !self.eat('"') {
            return self.err("se esperaba una cadena entre comillas");
        }
        let mut out = String::new();
        loop {
            let Some(ch) = self.peek() else {
                return self.err("cadena sin cerrar");
            };
            self.i += 1;
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.peek() else {
                        return self.err("cadena sin cerrar");
                    };
                    self.i += 1;
                    out.push(match esc {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                }
                c => out.push(c),
            }
        }
    }

    fn literal(&mut self) -> Result<Lit, String> {
        match self.peek() {
            Some('"') => Ok(Lit::Str(self.string()?)),
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let start = self.i;
                self.i += 1;
                while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
                    self.i += 1;
                }
                let text: String = self.c[start..self.i].iter().collect();
                match text.parse::<f64>() {
                    Ok(n) => Ok(Lit::Num(n)),
                    Err(_) => self.err("número no válido"),
                }
            }
            _ if self.word("true") => Ok(Lit::Bool(true)),
            _ if self.word("false") => Ok(Lit::Bool(false)),
            _ if self.word("null") => Ok(Lit::Null),
            _ => self.err("se esperaba un literal: \"texto\", número, true, false o null"),
        }
    }
}

// ---- running over a document --------------------------------------------------------------------

/// A filter result as the viewer lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryHit {
    /// `$.items[2].name`
    pub path: String,
    /// Compact JSON of the value, cut to 200 characters.
    pub preview: String,
}

/// What a filter produced: the first [`MAX_HITS`] results and how many there are in total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryOutcome {
    pub hits: Vec<QueryHit>,
    pub total: usize,
}

/// Parses `bytes` in `format` (JSON is strict here: no comments) and runs `query` over it.
/// For NDJSON the input is the array of the lines, so `.[] | select(.level == "error")` works.
pub fn query_bytes(format: Format, bytes: &[u8], query: &str) -> Result<QueryOutcome, String> {
    let q = Query::parse(query)?;
    let doc = match format {
        Format::Json => serde_json::from_slice::<Value>(bytes)
            .map_err(|e| format!("el filtro necesita JSON sin comentarios: {e}"))?,
        Format::Ndjson => ndjson_value(bytes)?,
        Format::Toml | Format::Yaml => {
            return Err("el filtro solo funciona con JSON y NDJSON".into());
        }
    };
    let matches = q.run(&doc);
    let total = matches.len();
    let hits = matches
        .iter()
        .take(MAX_HITS)
        .map(|m| QueryHit {
            path: format_path(&m.path),
            preview: preview(m.value),
        })
        .collect();
    Ok(QueryOutcome { hits, total })
}

fn ndjson_value(bytes: &[u8]) -> Result<Value, String> {
    let mut items = Vec::new();
    for (n, line) in bytes.split(|&b| b == b'\n').enumerate() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let v =
            serde_json::from_slice::<Value>(line).map_err(|e| format!("línea {}: {e}", n + 1))?;
        items.push(v);
    }
    Ok(Value::Array(items))
}

fn preview(v: &Value) -> String {
    let s = serde_json::to_string(v).unwrap_or_default();
    if s.chars().count() <= PREVIEW_CHARS {
        return s;
    }
    let mut cut: String = s.chars().take(PREVIEW_CHARS).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const DOC: &str = r#"{
        "name": "selachi",
        "items": [
            {"id": 1, "ok": true, "tags": ["a", "b"]},
            {"id": 2, "ok": false, "tags": []},
            {"id": 3, "ok": true, "tags": ["c"]}
        ],
        "a-b": {"deep": {"x": 7}},
        "nil": null
    }"#;

    fn run(q: &str, json: &str) -> Vec<(String, Value)> {
        let doc: Value = serde_json::from_str(json).unwrap();
        let q = Query::parse(q).unwrap();
        q.run(&doc)
            .into_iter()
            .map(|m| (format_path(&m.path), m.value.clone()))
            .collect()
    }

    fn outs(q: &str) -> Vec<String> {
        run(q, DOC).into_iter().map(|(p, _)| p).collect()
    }

    #[test]
    fn identity_and_fields() {
        assert_eq!(outs("."), vec!["$"]);
        assert_eq!(outs(".name"), vec!["$.name"]);
        assert_eq!(run(".name", DOC)[0].1, Value::String("selachi".into()));
        assert_eq!(outs(r#"."a-b".deep.x"#), vec!["$[\"a-b\"].deep.x"]);
        assert_eq!(outs(r#"."a-b".deep"#), vec!["$[\"a-b\"].deep"]);
        assert_eq!(outs(r#".["a-b"]["deep"]"#), vec!["$[\"a-b\"].deep"]);
        assert_eq!(outs("$.items[0].id"), vec!["$.items[0].id"]);
        assert_eq!(outs("$"), vec!["$"]);
    }

    #[test]
    fn missing_field_is_null_and_null_has_no_children() {
        let r = run(".missing", DOC);
        assert_eq!(r, vec![("$.missing".to_string(), Value::Null)]);
        assert!(outs(".nil.x").len() == 1);
    }

    #[test]
    fn indexes_negative_and_out_of_range() {
        assert_eq!(outs(".items[0].id"), vec!["$.items[0].id"]);
        assert_eq!(outs(".items[-1].id"), vec!["$.items[2].id"]);
        assert_eq!(outs(".items[9]"), Vec::<String>::new());
        assert_eq!(outs(".items[-9]"), Vec::<String>::new());
        assert_eq!(outs(".[0]"), Vec::<String>::new());
    }

    #[test]
    fn iteration_over_arrays_and_objects() {
        assert_eq!(
            outs(".items[].id"),
            vec!["$.items[0].id", "$.items[1].id", "$.items[2].id"]
        );
        assert_eq!(outs(r#"."a-b"[]"#), vec!["$[\"a-b\"].deep"]);
        assert_eq!(outs(".items[0].tags[]").len(), 2);
    }

    #[test]
    fn select_truthiness_and_comparisons() {
        assert_eq!(
            outs(".items[] | select(.ok) | .id"),
            vec!["$.items[0].id", "$.items[2].id"]
        );
        assert_eq!(outs(".items[] | select(.id == 2)"), vec!["$.items[1]"]);
        assert_eq!(outs(".items[] | select(.id >= 2) | .id").len(), 2);
        assert_eq!(outs(".items[] | select(.id != 1)").len(), 2);
        assert_eq!(
            outs(r#".items[] | select(.tags[0] == "c")"#),
            vec!["$.items[2]"]
        );
        assert_eq!(outs(".items[] | select(.ok == false)").len(), 1);
        // A missing key is null, so it equals null (as in jq).
        assert_eq!(outs(".items[] | select(.nil == null)").len(), 3);
        assert_eq!(outs(".items[] | select(.ok == null)").len(), 0);
        assert_eq!(outs(".items[] | select(.missing == null)").len(), 3);
        assert_eq!(outs(r#"."a-b".deep | select(.x < 10)"#).len(), 1);
        assert_eq!(outs(r#"."a-b".deep | select(.x > 10)"#).len(), 0);
    }

    #[test]
    fn incompatible_types_are_skipped_not_errors() {
        // `.name` is a string: `.x` on it yields nothing, `[]` on it nothing.
        assert_eq!(outs(".name.x"), Vec::<String>::new());
        assert_eq!(outs(".name[]"), Vec::<String>::new());
        // A string compared with a number is simply not equal.
        assert_eq!(outs(".items[] | select(.id == \"1\")").len(), 0);
        assert_eq!(outs(".items[] | select(.id != \"1\")").len(), 3);
    }

    #[test]
    fn syntax_errors_say_where() {
        for bad in [
            "",
            "   ",
            ".a[",
            ".a[x]",
            "select(.a",
            "map(.a)",
            "name",
            ".a | ",
            ".a ) ",
            "select(.a ==)",
            ".a[-]",
        ] {
            let err = Query::parse(bad).expect_err(bad);
            assert!(!err.is_empty(), "empty message for {bad:?}");
        }
        let err = Query::parse(".a[").unwrap_err();
        assert!(err.contains("posición"), "{err}");
        assert!(Query::parse("map(.a)")
            .unwrap_err()
            .contains("no soportada"));
    }

    #[test]
    fn format_path_quotes_odd_keys_and_round_trips_through_the_parser() {
        let segs = vec![
            PathSeg::Key("items".into()),
            PathSeg::Index(2),
            PathSeg::Key("a-b c".into()),
            PathSeg::Key("9lives".into()),
        ];
        let text = format_path(&segs);
        assert_eq!(text, "$.items[2][\"a-b c\"][\"9lives\"]");
        // The displayed path is a valid filter that finds the same node.
        let doc: Value =
            serde_json::from_str(r#"{"items":[{},{},{"a-b c":{"9lives":5}}]}"#).unwrap();
        let found = Query::parse(&text).unwrap().run(&doc);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].value, &Value::from(5));
        assert_eq!(format_path(&[]), "$");
    }

    #[test]
    fn query_bytes_json_and_errors() {
        let out =
            query_bytes(Format::Json, DOC.as_bytes(), ".items[] | select(.ok) | .id").unwrap();
        assert_eq!(out.total, 2);
        assert_eq!(out.hits[0].path, "$.items[0].id");
        assert_eq!(out.hits[0].preview, "1");
        // Comments are refused by the filter (the tree still shows them).
        assert!(query_bytes(Format::Json, b"{ // c\n}", ".").is_err());
        assert!(query_bytes(Format::Toml, b"a = 1", ".").is_err());
        assert!(query_bytes(Format::Json, DOC.as_bytes(), "bogus(").is_err());
    }

    #[test]
    fn ndjson_lines_are_the_rows() {
        let nd = b"{\"level\":\"info\",\"msg\":\"a\"}\n\n{\"level\":\"error\",\"msg\":\"b\"}\r\n{\"level\":\"error\",\"msg\":\"c\"}";
        let out = query_bytes(
            Format::Ndjson,
            nd,
            r#".[] | select(.level == "error") | .msg"#,
        )
        .unwrap();
        assert_eq!(out.total, 2);
        assert_eq!(out.hits[0].path, "$[1].msg");
        assert_eq!(out.hits[0].preview, "\"b\"");
        assert_eq!(out.hits[1].path, "$[2].msg");
    }

    #[test]
    fn ndjson_bad_line_names_the_line() {
        let err = query_bytes(Format::Ndjson, b"{\"a\":1}\n{nope}\n", ".").unwrap_err();
        assert!(err.starts_with("línea 2"), "{err}");
    }

    #[test]
    fn previews_are_cut_and_hits_are_capped() {
        let long = format!("[\"{}\"]", "x".repeat(500));
        let out = query_bytes(Format::Json, long.as_bytes(), ".").unwrap();
        assert!(out.hits[0].preview.chars().count() == PREVIEW_CHARS + 1);
        assert!(out.hits[0].preview.ends_with('…'));

        let many: String = (0..(MAX_HITS + 10)).map(|i| format!("{i}\n")).collect();
        let out = query_bytes(Format::Ndjson, many.as_bytes(), ".[]").unwrap();
        assert_eq!(out.total, MAX_HITS + 10);
        assert_eq!(out.hits.len(), MAX_HITS);
    }
}
