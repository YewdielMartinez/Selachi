//! Parser for `.env` files (dotenv dialect).
//!
//! Supported: `#` comments (whole line), blank lines, `export KEY=value`, unquoted values with a
//! trailing ` # comment`, `'single'` quotes (literal), `"double"` quotes (`\n \t \r \" \\`
//! escapes) and quoted values that span several lines. A repeated key keeps its last value and
//! keeps the position of its first appearance.
//!
//! Problems do not stop the parse: they are collected as [`ParseIssue`]s with the line where they
//! start. Values are never put in an issue message.

/// One `KEY=value` pair.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvEntry {
    pub key: String,
    pub value: String,
    /// 1-based line where the key appears.
    pub line: usize,
}

// Values are secrets: the debug output shows the key and the length only.
impl std::fmt::Debug for EnvEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvEntry")
            .field("key", &self.key)
            .field("value_len", &self.value.len())
            .field("line", &self.line)
            .finish()
    }
}

/// A line the parser could not read as an assignment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseIssue {
    pub line: usize,
    pub message: String,
}

/// The result of [`parse`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedEnv {
    /// Unique keys in order of first appearance; the value is the last one assigned.
    pub entries: Vec<EnvEntry>,
    /// Keys assigned more than once (each name once, in order of the second assignment).
    pub duplicates: Vec<String>,
    pub issues: Vec<ParseIssue>,
}

impl ParsedEnv {
    /// The keys, in file order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.key.as_str())
    }

    /// The value of `key`, if the file assigns it.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| e.value.as_str())
    }
}

/// Parses the text of a `.env` file.
pub fn parse(text: &str) -> ParsedEnv {
    let mut out = ParsedEnv::default();
    let mut rest = text;
    let mut line_no = 0usize;

    while !rest.is_empty() {
        let (raw, used) = next_line(rest);
        rest = &rest[used..];
        line_no += 1;
        let start = line_no;

        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let body = strip_export(line);
        let Some(eq) = body.find('=') else {
            out.issues.push(ParseIssue {
                line: start,
                message: "línea sin «=»".into(),
            });
            continue;
        };
        let key = body[..eq].trim();
        if !valid_key(key) {
            out.issues.push(ParseIssue {
                line: start,
                message: "nombre de variable no válido".into(),
            });
            continue;
        }
        let value_src = body[eq + 1..].trim_start();
        let value = match value_src.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                let mut raw_value = String::new();
                let mut piece = &value_src[1..];
                let mut closed = false;
                loop {
                    if let Some(end) = closing_quote(piece, quote) {
                        raw_value.push_str(&piece[..end]);
                        closed = true;
                        break;
                    }
                    raw_value.push_str(piece);
                    if rest.is_empty() {
                        break;
                    }
                    let (next, used) = next_line(rest);
                    rest = &rest[used..];
                    line_no += 1;
                    raw_value.push('\n');
                    piece = next;
                }
                if !closed {
                    out.issues.push(ParseIssue {
                        line: start,
                        message: "comilla sin cerrar hasta el final del archivo".into(),
                    });
                }
                if quote == '"' {
                    unescape_double(&raw_value)
                } else {
                    raw_value
                }
            }
            _ => strip_inline_comment(value_src).trim_end().to_string(),
        };

        match out.entries.iter_mut().find(|e| e.key == key) {
            Some(existing) => {
                existing.value = value;
                if !out.duplicates.iter().any(|d| d == key) {
                    out.duplicates.push(key.to_string());
                }
            }
            None => out.entries.push(EnvEntry {
                key: key.to_string(),
                value,
                line: start,
            }),
        }
    }
    out
}

/// The first line of `text` without its terminator, and how many bytes it used (with the `\n`).
fn next_line(text: &str) -> (&str, usize) {
    match text.find('\n') {
        Some(i) => (text[..i].trim_end_matches('\r'), i + 1),
        None => (text.trim_end_matches('\r'), text.len()),
    }
}

fn strip_export(line: &str) -> &str {
    match line.strip_prefix("export") {
        Some(after) if after.starts_with(char::is_whitespace) => after.trim_start(),
        _ => line,
    }
}

fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Index of the quote that closes a quoted value; a `"` escaped by a backslash does not count.
fn closing_quote(piece: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in piece.char_indices() {
        if quote == '"' && escaped {
            escaped = false;
        } else if quote == '"' && c == '\\' {
            escaped = true;
        } else if c == quote {
            return Some(i);
        }
    }
    None
}

fn unescape_double(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Unquoted values end at a ` #` (whitespace, then `#`).
fn strip_inline_comment(value: &str) -> &str {
    let bytes = value.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'#' && (bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') {
            return &value[..i];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value<'a>(p: &'a ParsedEnv, key: &str) -> &'a str {
        p.get(key).expect("key present")
    }

    #[test]
    fn comments_blanks_and_plain_pairs() {
        let p = parse("# cabecera\n\nAPI_HOST=example.test\n  PORT = 8080  \n");
        assert_eq!(p.keys().collect::<Vec<_>>(), ["API_HOST", "PORT"]);
        assert_eq!(value(&p, "API_HOST"), "example.test");
        assert_eq!(value(&p, "PORT"), "8080");
        assert!(p.issues.is_empty());
    }

    #[test]
    fn export_prefix_is_optional() {
        let p = parse("export ZONE=norte\nexport\tMODE=dev\nexporter=no");
        assert_eq!(value(&p, "ZONE"), "norte");
        assert_eq!(value(&p, "MODE"), "dev");
        assert_eq!(value(&p, "exporter"), "no");
    }

    #[test]
    fn quotes_are_removed_and_double_quotes_unescape() {
        let p = parse("A='uno dos'\nB=\"con \\\"comillas\\\"\\tfin\"\nC=\"x\" # resto");
        assert_eq!(value(&p, "A"), "uno dos");
        assert_eq!(value(&p, "B"), "con \"comillas\"\tfin");
        assert_eq!(value(&p, "C"), "x");
    }

    #[test]
    fn single_quotes_are_literal() {
        let p = parse(r"RAW='a\nb'");
        assert_eq!(value(&p, "RAW"), r"a\nb");
    }

    #[test]
    fn quoted_values_span_lines() {
        let text = "CERT=\"linea uno\nlinea dos\"\nNEXT=ok\n";
        let p = parse(text);
        assert_eq!(value(&p, "CERT"), "linea uno\nlinea dos");
        assert_eq!(value(&p, "NEXT"), "ok");
        assert_eq!(p.entries[1].line, 3, "line numbers count the continuation");
        assert!(p.issues.is_empty());
    }

    #[test]
    fn unclosed_quote_is_reported_and_keeps_the_rest() {
        let p = parse("OPEN='sin fin\nMAS=1\n");
        assert_eq!(p.issues.len(), 1);
        assert_eq!(p.issues[0].line, 1);
        assert_eq!(value(&p, "OPEN"), "sin fin\nMAS=1");
        assert!(p.get("MAS").is_none());
    }

    #[test]
    fn inline_comment_only_after_whitespace() {
        let p = parse("URL=http://x/#frag\nHASH=abc # nota\nTAB=val\t#nota");
        assert_eq!(value(&p, "URL"), "http://x/#frag");
        assert_eq!(value(&p, "HASH"), "abc");
        assert_eq!(value(&p, "TAB"), "val");
    }

    #[test]
    fn empty_value_is_a_value() {
        let p = parse("EMPTY=\nQUOTED=\"\"");
        assert_eq!(value(&p, "EMPTY"), "");
        assert_eq!(value(&p, "QUOTED"), "");
    }

    #[test]
    fn duplicates_keep_last_value_and_first_position() {
        let p = parse("A=1\nB=2\nA=3\n");
        assert_eq!(p.keys().collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!(value(&p, "A"), "3");
        assert_eq!(p.duplicates, ["A"]);
    }

    #[test]
    fn bad_lines_become_issues_without_values() {
        let p = parse("SIN_IGUAL\n1BAD=x\nOK=y\n");
        assert_eq!(p.issues.len(), 2);
        assert_eq!(p.issues[0].line, 1);
        assert_eq!(p.issues[1].line, 2);
        assert!(!p.issues[1].message.contains('x'));
        assert_eq!(value(&p, "OK"), "y");
    }

    #[test]
    fn crlf_line_endings() {
        let p = parse("A=1\r\nB=\"dos\"\r\n");
        assert_eq!(value(&p, "A"), "1");
        assert_eq!(value(&p, "B"), "dos");
    }

    #[test]
    fn debug_never_prints_the_value() {
        let p = parse("TOKEN=valor-de-prueba-no-real");
        let shown = format!("{:?}", p.entries[0]);
        assert!(!shown.contains("valor-de-prueba"));
        assert!(shown.contains("value_len"));
    }
}
