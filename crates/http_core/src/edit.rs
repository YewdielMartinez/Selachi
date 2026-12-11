//! Line-level edits of a `.http` file for the panel's auth and assertion fields. Comments, other
//! requests and the line endings stay as they were; only the lines of one request change.

use crate::parse::{header_line, request_line};

struct Lines {
    lines: Vec<String>,
    newline: &'static str,
    trailing: bool,
}

impl Lines {
    fn split(text: &str) -> Self {
        Self {
            newline: if text.contains("\r\n") { "\r\n" } else { "\n" },
            trailing: text.ends_with('\n'),
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    fn join(&self) -> String {
        let mut out = self.lines.join(self.newline);
        if self.trailing && !self.lines.is_empty() {
            out.push_str(self.newline);
        }
        out
    }

    /// The index one past the headers of the request whose method line is `at`.
    fn headers_end(&self, at: usize) -> usize {
        let mut end = at + 1;
        while let Some(line) = self.lines.get(end) {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("###") || request_line(trimmed).is_some() {
                break;
            }
            end += 1;
        }
        end
    }

    fn is_request_at(&self, at: usize) -> bool {
        self.lines
            .get(at)
            .is_some_and(|line| request_line(line.trim()).is_some())
    }
}

/// Sets (or, with `None`, removes) the header `name` of the request whose method line is the
/// 0-based `line`. `None` when that line is not a request line.
pub fn set_header(text: &str, line: usize, name: &str, value: Option<&str>) -> Option<String> {
    let mut doc = Lines::split(text);
    if !doc.is_request_at(line) {
        return None;
    }
    let end = doc.headers_end(line);
    let existing = (line + 1..end).find(|&index| {
        let trimmed = doc.lines[index].trim_start();
        !trimmed.starts_with('#')
            && !trimmed.starts_with("//")
            && !trimmed.starts_with('@')
            && header_line(&doc.lines[index])
                .is_some_and(|(found, _)| found.eq_ignore_ascii_case(name))
    });
    let new_line = value.map(|value| format!("{name}: {}", value.replace(['\r', '\n'], " ")));
    match (existing, new_line) {
        (Some(index), Some(new_line)) => doc.lines[index] = new_line,
        (Some(index), None) => {
            doc.lines.remove(index);
        }
        (None, Some(new_line)) => doc.lines.insert(end, new_line),
        (None, None) => {}
    }
    Some(doc.join())
}

/// Replaces every `# @key ...` line of the request at `line` (under the method line or in the
/// comments right above it) with `values`, written right under the method line.
pub fn set_directives(text: &str, line: usize, key: &str, values: &[String]) -> Option<String> {
    let mut doc = Lines::split(text);
    if !doc.is_request_at(line) {
        return None;
    }
    let is_directive = |text: &str| {
        crate::parse::directive(text.trim_start()).is_some_and(|(found, _)| found == key)
    };
    let end = doc.headers_end(line);
    let mut remove: Vec<usize> = (line + 1..end)
        .filter(|&index| is_directive(&doc.lines[index]))
        .collect();
    let mut above = line;
    while above > 0 {
        let trimmed = doc.lines[above - 1].trim_start();
        if trimmed.starts_with("###") || !(trimmed.starts_with('#') || trimmed.starts_with("//")) {
            break;
        }
        above -= 1;
        if is_directive(trimmed) {
            remove.push(above);
        }
    }
    remove.sort_unstable();
    let mut insert_at = line + 1;
    for index in remove.into_iter().rev() {
        doc.lines.remove(index);
        if index <= line {
            insert_at -= 1;
        }
    }
    for (offset, value) in values.iter().enumerate() {
        let value = value.replace(['\r', '\n'], " ");
        doc.lines
            .insert(insert_at + offset, format!("# @{key} {}", value.trim()));
    }
    Some(doc.join())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    const FILE: &str = "@base = http://x\n\n### one\n# @name one\nGET {{base}}/a\nAccept: */*\n\n### two\nPOST {{base}}/b\nContent-Type: application/json\n\n{\"a\":1}\n";

    #[test]
    fn a_header_is_added_replaced_and_removed() {
        let line = parse(FILE).requests[0].line;
        let added = set_header(FILE, line, "Authorization", Some("Bearer {{token}}")).unwrap();
        let file = parse(&added);
        assert_eq!(
            file.requests[0].headers,
            vec![
                ("Accept".to_string(), "*/*".to_string()),
                ("Authorization".to_string(), "Bearer {{token}}".to_string())
            ]
        );
        assert_eq!(file.requests[1].body.as_deref(), Some("{\"a\":1}"));

        let line = parse(&added).requests[0].line;
        let replaced = set_header(&added, line, "authorization", Some("Bearer new")).unwrap();
        assert!(replaced.contains("authorization: Bearer new"));
        assert!(!replaced.contains("{{token}}"));
        let removed = set_header(&replaced, line, "Authorization", None).unwrap();
        assert_eq!(removed, FILE);
    }

    #[test]
    fn a_header_goes_before_the_body_of_the_right_request() {
        let line = parse(FILE).requests[1].line;
        let edited = set_header(FILE, line, "X-Key", Some("1")).unwrap();
        let file = parse(&edited);
        assert_eq!(file.requests[1].headers.len(), 2);
        assert_eq!(file.requests[1].body.as_deref(), Some("{\"a\":1}"));
        assert_eq!(file.requests[0].headers.len(), 1);
    }

    #[test]
    fn a_request_without_headers_gets_one() {
        let text = "GET http://x/a\n\n### b\nGET http://x/b\n";
        let edited = set_header(text, 0, "X-A", Some("1")).unwrap();
        assert_eq!(edited, "GET http://x/a\nX-A: 1\n\n### b\nGET http://x/b\n");
        assert_eq!(parse(&edited).requests[0].headers.len(), 1);
    }

    #[test]
    fn non_request_lines_are_refused_and_crlf_is_kept() {
        assert_eq!(set_header(FILE, 0, "X", Some("1")), None);
        assert_eq!(set_header(FILE, 99, "X", Some("1")), None);
        let crlf = "GET http://x\r\nA: 1\r\n";
        let edited = set_header(crlf, 0, "B", Some("2")).unwrap();
        assert_eq!(edited, "GET http://x\r\nA: 1\r\nB: 2\r\n");
    }

    #[test]
    fn assertions_are_written_under_the_method_line_and_replaced() {
        let line = parse(FILE).requests[0].line;
        let values = vec!["status == 200".to_string(), "$.ok exists".to_string()];
        let edited = set_directives(FILE, line, "assert", &values).unwrap();
        let file = parse(&edited);
        assert_eq!(file.requests[0].asserts, values);
        assert!(file.requests[1].asserts.is_empty());
        assert_eq!(file.requests[0].headers.len(), 1);

        let line = file.requests[0].line;
        let again =
            set_directives(&edited, line, "assert", &["status in 2xx".to_string()]).unwrap();
        assert_eq!(parse(&again).requests[0].asserts, vec!["status in 2xx"]);
        let cleared = set_directives(&again, line, "assert", &[]).unwrap();
        assert_eq!(cleared, FILE);
    }

    #[test]
    fn directives_above_the_method_line_are_replaced_too() {
        let text = "### a\n# @name a\n# @assert status == 201\nGET http://x\n";
        let file = parse(text);
        assert_eq!(file.requests[0].asserts, vec!["status == 201"]);
        let edited = set_directives(
            text,
            file.requests[0].line,
            "assert",
            &["status == 200".into()],
        )
        .unwrap();
        assert_eq!(parse(&edited).requests[0].asserts, vec!["status == 200"]);
        assert_eq!(parse(&edited).requests[0].name.as_deref(), Some("a"));
        assert!(!edited.contains("201"));
    }

    #[test]
    fn oauth2_lives_in_one_comment_line() {
        let oauth = crate::auth::OAuth2 {
            token_url: "{{auth}}/token".into(),
            client_id: "id".into(),
            client_secret: "{{secret}}".into(),
            scope: "a b".into(),
        };
        let edited = set_directives(FILE, 4, "oauth2", &[oauth.to_line()]).unwrap();
        assert_eq!(parse(&edited).requests[0].oauth2, Some(oauth));
        let cleared = set_directives(&edited, 4, "oauth2", &[]).unwrap();
        assert_eq!(cleared, FILE);
    }
}
