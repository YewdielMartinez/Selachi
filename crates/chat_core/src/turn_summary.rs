//! End-of-turn summary computed **locally** from the events of one turn (no model call).
//!
//! The card that paints it lives in `ui_chat`; this module is pure so the selection rules
//! (files with +/−, commands with their exit status, detected test runs, pending tasks, images)
//! are tested without a UI. It complements [`crate::resume`]: that one summarizes where a whole
//! thread stopped, this one what a single turn did.
//!
//! [`summarize_turn`] returns `None` when the turn did nothing worth reporting, so the view can
//! hide the card without extra guesses.

use serde_json::Value;

use crate::state::{touched_paths, Message, Plan, ToolRun, ToolStatus};

/// One file the turn changed and, when the tool input says enough to count, its lines.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileChange {
    pub path: String,
    pub adds: Option<usize>,
    pub dels: Option<usize>,
}

/// One non-test command the turn ran.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommandRun {
    pub command: String,
    /// The tool call finished without an error.
    pub ok: bool,
    /// Exit code parsed from the tool output, when it reported one.
    pub exit: Option<i32>,
    pub duration_ms: Option<i64>,
}

/// A detected test command (`cargo test`, `npm test`, `pytest`...).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TestRun {
    pub command: String,
    pub ok: bool,
    /// `N passed` / `N ok` parsed from the output, when present.
    pub passed: Option<usize>,
    /// `N failed` / `N failing` parsed from the output, when present.
    pub failed: Option<usize>,
}

impl TestRun {
    /// `Some(true)` when the output says how many failed, `None` when it does not.
    pub fn all_passed(&self) -> Option<bool> {
        self.failed.map(|f| f == 0).or_else(|| self.ok.then_some(true))
    }
}

/// What a single turn did, ready for the summary card.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct TurnSummary {
    pub files: Vec<FileChange>,
    pub commands: Vec<CommandRun>,
    pub tests: Vec<TestRun>,
    /// Checklist items that are still pending at the end of the turn.
    pub pending: Vec<String>,
    /// Local image/screenshot paths the turn's tools produced.
    pub images: Vec<String>,
}

impl TurnSummary {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.commands.is_empty()
            && self.tests.is_empty()
            && self.pending.is_empty()
            && self.images.is_empty()
    }

    /// Any command or test failed.
    pub fn has_failure(&self) -> bool {
        self.commands.iter().any(|c| !c.ok) || self.tests.iter().any(|t| !t.ok)
    }
}

/// Summarizes the **last turn** of `messages` (from the last user message to the end) plus the
/// pending items of the thread's checklist. `None` when there is nothing to report.
pub fn summarize_last_turn(messages: &[Message], plan: Option<&Plan>) -> Option<TurnSummary> {
    let turn = last_turn(messages);
    summarize_turn(turn, plan)
}

/// The messages of the last turn: everything from the last user message on (the whole thread when
/// it has no user message yet).
pub fn last_turn(messages: &[Message]) -> &[Message] {
    let start = messages
        .iter()
        .rposition(|m| m.role == crate::model::Role::User)
        .unwrap_or(0);
    &messages[start..]
}

/// Summarizes the events in `turn`.
pub fn summarize_turn(turn: &[Message], plan: Option<&Plan>) -> Option<TurnSummary> {
    let mut summary = TurnSummary::default();
    for m in turn {
        for run in m.tool_runs() {
            collect_run(run, &mut summary);
        }
    }
    if let Some(plan) = plan {
        summary.pending = plan
            .open_items()
            .map(|i| i.text.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
    }
    (!summary.is_empty()).then_some(summary)
}

fn collect_run(run: &ToolRun, out: &mut TurnSummary) {
    match run.class {
        crate::state::ToolClass::Edit => {
            let counts = diff_counts(run);
            for path in touched_paths(run) {
                let path = path.trim().to_string();
                if path.is_empty() {
                    continue;
                }
                match out.files.iter_mut().find(|f| f.path == path) {
                    Some(f) => {
                        if let Some((a, d)) = counts {
                            f.adds = Some(f.adds.unwrap_or(0) + a);
                            f.dels = Some(f.dels.unwrap_or(0) + d);
                        }
                    }
                    None => out.files.push(FileChange {
                        path,
                        adds: counts.map(|(a, _)| a),
                        dels: counts.map(|(_, d)| d),
                    }),
                }
            }
        }
        crate::state::ToolClass::Command => {
            let command = command_text(run);
            if command.trim().is_empty() {
                return;
            }
            let text = run.summary.as_deref().unwrap_or("");
            let ok = run.status == ToolStatus::Ok;
            if is_test_command(&command) {
                let (passed, failed) = test_counts(text);
                out.tests.push(TestRun {
                    command,
                    ok: ok && failed.unwrap_or(0) == 0,
                    passed,
                    failed,
                });
            } else {
                out.commands.push(CommandRun {
                    command,
                    ok,
                    exit: exit_code(text).or(if ok { Some(0) } else { None }),
                    duration_ms: run.duration_ms(),
                });
            }
        }
        _ => {}
    }
    images_in(&run.title, &mut out.images);
    if let Some(s) = &run.summary {
        images_in(s, &mut out.images);
    }
    value_images(&run.input, &mut out.images);
}

/// Image paths held as whole strings in a tool input (`file_path`, `path`...).
fn value_images(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => {
            let s = s.trim();
            if is_image_path(s) && !out.iter().any(|p| p == s) {
                out.push(s.to_string());
            }
        }
        Value::Array(a) => a.iter().for_each(|v| value_images(v, out)),
        Value::Object(o) => o.values().for_each(|v| value_images(v, out)),
        _ => {}
    }
}

/// The command line of a command run (`input.command` string or argv array), else its title.
pub fn command_text(run: &ToolRun) -> String {
    if let Some(s) = run.input.get("command").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(Value::Array(a)) = run.input.get("command") {
        let parts: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }
    run.title.clone()
}

/// Test runners we recognize in a command line.
const TEST_MARKERS: &[&str] = &[
    "cargo test",
    "cargo nextest",
    "npm test",
    "npm run test",
    "pnpm test",
    "pnpm run test",
    "yarn test",
    "bun test",
    "pytest",
    "py.test",
    "dotnet test",
    "go test",
    "mvn test",
    "mvnw test",
    "gradle test",
    "gradlew test",
    "jest",
    "vitest",
    "rspec",
    "rake test",
    "rails test",
    "phpunit",
    "artisan test",
    "swift test",
    "xcodebuild test",
];

/// Does this command line look like a test run?
pub fn is_test_command(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    TEST_MARKERS.iter().any(|m| lower.contains(m))
}

/// `(passed, failed)` parsed from typical runner output (`12 passed; 1 failed`).
pub fn test_counts(text: &str) -> (Option<usize>, Option<usize>) {
    let passed = count_before(text, &["passed", "passing", "ok"]);
    let failed = count_before(text, &["failed", "failing", "failure", "failures"]);
    (passed, failed)
}

/// The last number written right before one of `words` (`"12 passed"` -> 12).
fn count_before(text: &str, words: &[&str]) -> Option<usize> {
    let mut found = None;
    for line in text.lines() {
        let mut last: Option<usize> = None;
        for raw in line.split_whitespace() {
            let token = raw.trim_matches(|c: char| !c.is_alphanumeric());
            let lower = token.to_ascii_lowercase();
            if let Some(n) = last {
                if words.contains(&lower.as_str()) {
                    found = Some(n);
                }
            }
            last = token.parse::<usize>().ok();
        }
    }
    found
}

/// Exit code named by `exit code: 1`, `exit status 2` or `(código 1)` in a command output.
pub fn exit_code(text: &str) -> Option<i32> {
    let lower = text.to_ascii_lowercase();
    for marker in ["exit code", "exit status", "código de salida", "code:"] {
        let Some(at) = lower.find(marker) else {
            continue;
        };
        let rest = &lower[at + marker.len()..];
        let rest = rest.trim_start_matches([' ', ':', '=', '(']);
        let digits: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        if let Ok(code) = digits.parse::<i32>() {
            return Some(code);
        }
    }
    None
}

/// A value that looks like an image file path.
fn is_image_path(s: &str) -> bool {
    let s = s.trim_matches(['"', '\'', '`', '(', ')', ',', ';']);
    let lower = s.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".webp", ".gif"]
        .iter()
        .any(|ext| lower.ends_with(ext))
        && s.len() > 4
}

fn is_image_token(tok: &str) -> bool {
    let t = tok.trim_matches([
        '"', '\'', '`', '(', ')', ',', ';', '{', '}', '[', ']', ':',
    ]);
    is_image_path(t) && (t.contains('/') || t.contains('\\') || t.len() > 6)
}

/// Adds the image-looking paths named in `text` to `out` (once each).
fn images_in(text: &str, out: &mut Vec<String>) {
    for tok in text.split_whitespace() {
        if is_image_token(tok) {
            let path = tok
                .trim_matches([
                    '"', '\'', '`', '(', ')', ',', ';', '{', '}', '[', ']', ':',
                ])
                .to_string();
            if !out.iter().any(|p| p == &path) {
                out.push(path);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Line counts of an edit (shared with the chat rows: no duplicate logic)
// ---------------------------------------------------------------------------

fn line_count(s: &str) -> usize {
    if s.is_empty() { 0 } else { s.lines().count() }
}

/// `(added, removed)` lines between two texts, ignoring the unchanged head and tail.
fn replace_counts(old: &str, new: &str) -> (usize, usize) {
    let o: Vec<&str> = old.lines().collect();
    let n: Vec<&str> = new.lines().collect();
    let head = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
    let tail = o[head..]
        .iter()
        .rev()
        .zip(n[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (n.len() - head - tail, o.len() - head - tail)
}

fn unified_counts(diff: &str) -> (usize, usize) {
    let mut adds = 0;
    let mut dels = 0;
    for l in diff.lines() {
        if l.starts_with("+++") || l.starts_with("---") {
            continue;
        }
        if l.starts_with('+') {
            adds += 1;
        } else if l.starts_with('-') {
            dels += 1;
        }
    }
    (adds, dels)
}

fn counts_of(v: &Value, depth: usize) -> Option<(usize, usize)> {
    if depth > 3 {
        return None;
    }
    match v {
        Value::Object(o) => {
            if let (Some(Value::String(old)), Some(Value::String(new))) =
                (o.get("old_string"), o.get("new_string"))
            {
                return Some(replace_counts(old, new));
            }
            if let Some(Value::String(c)) = o.get("content") {
                return Some((line_count(c), 0));
            }
            for k in ["diff", "unified_diff"] {
                if let Some(Value::String(d)) = o.get(k) {
                    return Some(unified_counts(d));
                }
            }
            let mut total: Option<(usize, usize)> = None;
            for k in ["edits", "changes", "files"] {
                if let Some(x) = o.get(k) {
                    if let Some((a, d)) = counts_of(x, depth + 1) {
                        let t = total.get_or_insert((0, 0));
                        t.0 += a;
                        t.1 += d;
                    }
                }
            }
            total
        }
        Value::Array(a) => {
            let mut total: Option<(usize, usize)> = None;
            for x in a {
                if let Some((ad, de)) = counts_of(x, depth + 1) {
                    let t = total.get_or_insert((0, 0));
                    t.0 += ad;
                    t.1 += de;
                }
            }
            total
        }
        _ => None,
    }
}

/// `(+added, -removed)` of an edit, when the tool input says enough to count.
pub fn diff_counts(run: &ToolRun) -> Option<(usize, usize)> {
    counts_of(&run.input, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;
    use crate::state::{Block, PlanItem, ToolClass};
    use agents_driver::{TaskState, ToolKind};
    use serde_json::json;

    fn message(role: Role, blocks: Vec<Block>) -> Message {
        Message {
            seq: 0,
            role,
            created_ms: 0,
            blocks,
            usage: None,
            cost: None,
            attachments: Vec::new(),
            checkpoint: None,
            streaming: false,
        }
    }

    fn run(kind: ToolKind, class: ToolClass, title: &str, input: Value) -> ToolRun {
        ToolRun {
            id: "t".into(),
            kind,
            class,
            title: title.into(),
            input,
            status: ToolStatus::Ok,
            summary: None,
            started_ms: 0,
            finished_ms: Some(1),
        }
    }

    #[test]
    fn test_commands_are_detected() {
        for c in [
            "cargo test -p chat_core",
            "npm test",
            "pnpm run test:unit",
            "pytest -q",
            "go test ./...",
            "dotnet test",
            "npx vitest run",
        ] {
            assert!(is_test_command(c), "{c}");
        }
        assert!(!is_test_command("cargo build"));
        assert!(!is_test_command("npm install"));
    }

    #[test]
    fn counts_and_exit_codes_are_parsed() {
        assert_eq!(test_counts("12 passed; 0 failed"), (Some(12), Some(0)));
        assert_eq!(
            test_counts("test result: ok. 3 passed; 1 failed"),
            (Some(3), Some(1))
        );
        assert_eq!(test_counts("no summary"), (None, None));
        assert_eq!(exit_code("Exit code: 2"), Some(2));
        assert_eq!(exit_code("exit status 1"), Some(1));
        assert_eq!(exit_code("todo bien"), None);
    }

    #[test]
    fn a_turn_with_files_commands_tests_and_pending_is_summarized() {
        let edit = ToolRun {
            status: ToolStatus::Ok,
            summary: None,
            ..run(
                ToolKind::Edit,
                ToolClass::Edit,
                "src/lib.rs",
                json!({"file_path": "src/lib.rs", "old_string": "a\nb", "new_string": "a\nB\nC"}),
            )
        };
        let mut cmd = run(
            ToolKind::Command,
            ToolClass::Command,
            "cargo build",
            json!({"command": "cargo build"}),
        );
        cmd.summary = Some("Exit code: 0".into());
        let mut test = run(
            ToolKind::Command,
            ToolClass::Command,
            "cargo test",
            json!({"command": "cargo test"}),
        );
        test.summary = Some("test result: ok. 7 passed; 0 failed".into());
        let shot = run(
            ToolKind::Read,
            ToolClass::File,
            "leer",
            json!({"file_path": "C:/tmp/shot.png"}),
        );
        let turn = vec![
            message(Role::User, vec![Block::Text { text: "hazlo".into() }]),
            message(
                Role::Assistant,
                vec![
                    Block::Tool(edit),
                    Block::Command(cmd),
                    Block::Command(test),
                    Block::Tool(shot),
                ],
            ),
        ];
        let plan = Plan {
            items: vec![
                PlanItem {
                    text: "listo".into(),
                    state: TaskState::Done,
                },
                PlanItem {
                    text: "pasar clippy".into(),
                    state: TaskState::Pending,
                },
            ],
        };
        let s = summarize_turn(&turn, Some(&plan)).unwrap();
        assert_eq!(s.files.len(), 1);
        assert_eq!(s.files[0].path, "src/lib.rs");
        assert_eq!((s.files[0].adds, s.files[0].dels), (Some(2), Some(1)));
        assert_eq!(s.commands.len(), 1);
        assert_eq!(s.commands[0].command, "cargo build");
        assert_eq!(s.commands[0].exit, Some(0));
        assert_eq!(s.tests.len(), 1);
        assert_eq!(s.tests[0].passed, Some(7));
        assert_eq!(s.tests[0].failed, Some(0));
        assert!(s.tests[0].all_passed().unwrap());
        assert_eq!(s.pending, vec!["pasar clippy"]);
        assert_eq!(s.images, vec!["C:/tmp/shot.png"]);
    }

    #[test]
    fn a_failing_test_is_marked_failed_even_when_the_command_reported_ok() {
        let mut test = run(
            ToolKind::Command,
            ToolClass::Command,
            "pytest",
            json!({"command": "pytest"}),
        );
        test.summary = Some("1 failed, 4 passed".into());
        let turn = vec![message(
            Role::Assistant,
            vec![Block::Command(test)],
        )];
        let s = summarize_turn(&turn, None).unwrap();
        assert_eq!(s.tests[0].failed, Some(1));
        assert_eq!(s.tests[0].passed, Some(4));
        assert!(!s.tests[0].ok);
        assert!(s.has_failure());
    }

    #[test]
    fn an_empty_turn_has_no_summary() {
        let turn = vec![message(
            Role::Assistant,
            vec![Block::Text { text: "hola".into() }],
        )];
        assert_eq!(summarize_turn(&turn, None), None);
    }

    #[test]
    fn last_turn_starts_at_the_last_user_message() {
        let msgs = vec![
            message(Role::User, vec![Block::Text { text: "uno".into() }]),
            message(Role::Assistant, vec![]),
            message(Role::User, vec![Block::Text { text: "dos".into() }]),
            message(Role::Assistant, vec![]),
        ];
        assert_eq!(last_turn(&msgs).len(), 2);
    }

    #[test]
    fn diff_counts_understand_the_known_tools() {
        let r = |input: Value| run(ToolKind::Edit, ToolClass::Edit, "t", input);
        assert_eq!(diff_counts(&r(json!({"content": "a\nb\nc\n"}))), Some((3, 0)));
        assert_eq!(
            diff_counts(&r(json!({"old_string": "x", "new_string": "x"}))),
            Some((0, 0))
        );
        assert_eq!(diff_counts(&r(json!({"file_path": "a"}))), None);
    }
}
