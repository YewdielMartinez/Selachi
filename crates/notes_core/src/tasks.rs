//! Checklists inside a note: `- [ ]`, `- [x]` and `* [ ]`.
//!
//! Fenced code blocks are skipped, so a checklist copied into a note as a sample is not offered as
//! a real task. Line numbers are 0-based and count the body's lines, the same indexing the editor
//! uses when it asks to toggle one.

use crate::note::Note;

/// One checklist item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// 0-based line in the note body.
    pub line: usize,
    /// Leading spaces (or tabs) before the bullet.
    pub indent: usize,
    pub done: bool,
    /// Text after the checkbox, without the trailing `(agente: …)` marker.
    pub text: String,
    /// Agent thread the task was assigned to, from `(agente: <hilo>)`.
    pub assigned: Option<String>,
    /// Numeric thread id parsed from the `(agente: …)` link (`selachi://thread/<id>`), when present.
    pub assigned_thread: Option<i64>,
}

/// The tasks of `note`, in order of appearance.
pub fn tasks(note: &Note) -> Vec<Task> {
    tasks_in(&note.body)
}

/// The tasks of a raw Markdown body.
pub fn tasks_in(body: &str) -> Vec<Task> {
    let mut out = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    for (line, raw) in body.split('\n').enumerate() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some((ch, n)) = fence {
            if fence_closes(raw, ch, n) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = fence_opens(raw) {
            fence = Some(open);
            continue;
        }
        if let Some((indent, done, text)) = task_parts(raw) {
            let (text, assigned, assigned_thread) = split_assigned(text);
            out.push(Task {
                line,
                indent,
                done,
                text,
                assigned,
                assigned_thread,
            });
        }
    }
    out
}

/// Flips the checkbox of the task on `line`. `false` when that line is not a task.
pub fn toggle_task(note: &mut Note, line: usize) -> bool {
    let Some(task) = tasks_in(&note.body).into_iter().find(|t| t.line == line) else {
        return false;
    };
    let Some(body) = set_task_done(&note.body, line, !task.done) else {
        return false;
    };
    note.body = body;
    true
}

/// Marks the task on `line` with `(agente: <thread>)`, replacing an older assignment.
pub fn assign(note: &mut Note, line: usize, thread: &str) -> bool {
    let thread = thread.trim();
    if thread.is_empty() || !tasks_in(&note.body).iter().any(|t| t.line == line) {
        return false;
    }
    let mut out = String::with_capacity(note.body.len());
    for (i, piece) in note.body.split_inclusive('\n').enumerate() {
        if i == line {
            let (core, ending) = split_ending(piece);
            out.push_str(without_assignment(core));
            out.push_str(" (agente: ");
            out.push_str(thread);
            out.push(')');
            out.push_str(ending);
        } else {
            out.push_str(piece);
        }
    }
    note.body = out;
    true
}

/// Marks the task on `line` with `(agente: <title>)` plus a link to its thread
/// (`selachi://thread/<id>`), replacing an older assignment. The link is what the notes panel
/// turns into an "abrir hilo" action.
pub fn assign_with_link(note: &mut Note, line: usize, title: &str, thread_id: i64) -> bool {
    let title = title.trim();
    if title.is_empty() || !tasks_in(&note.body).iter().any(|t| t.line == line) {
        return false;
    }
    let mut out = String::with_capacity(note.body.len());
    for (i, piece) in note.body.split_inclusive('\n').enumerate() {
        if i == line {
            let (core, ending) = split_ending(piece);
            out.push_str(without_assignment(core));
            out.push_str(" (agente: ");
            out.push_str(title);
            out.push_str(") [#");
            out.push_str(&thread_id.to_string());
            out.push_str("](selachi://thread/");
            out.push_str(&thread_id.to_string());
            out.push(')');
            out.push_str(ending);
        } else {
            out.push_str(piece);
        }
    }
    note.body = out;
    true
}

/// Sets the checkbox of the task on `line`; `None` when that line is not a task. Keeps CRLF.
pub fn set_task_done(body: &str, line: usize, done: bool) -> Option<String> {
    if !tasks_in(body).iter().any(|t| t.line == line) {
        return None;
    }
    let mut out = String::with_capacity(body.len());
    for (i, piece) in body.split_inclusive('\n').enumerate() {
        if i == line {
            let (core, ending) = split_ending(piece);
            out.push_str(&rewrite_checkbox(core, done)?);
            out.push_str(ending);
        } else {
            out.push_str(piece);
        }
    }
    Some(out)
}

/// `indent, done, text` of a checklist line, or `None` for anything else.
fn task_parts(line: &str) -> Option<(usize, bool, &str)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let indent = line.len() - trimmed.len();
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))?;
    let rest = rest.trim_start_matches(' ');
    let bytes = rest.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'[' || bytes[2] != b']' {
        return None;
    }
    let done = match bytes[1] {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    Some((indent, done, rest[3..].trim()))
}

fn rewrite_checkbox(line: &str, done: bool) -> Option<String> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let indent_len = line.len() - trimmed.len();
    let bullet = if trimmed.starts_with("- ") {
        "- "
    } else if trimmed.starts_with("* ") {
        "* "
    } else {
        return None;
    };
    let rest = &trimmed[bullet.len()..];
    let open = rest.find('[')?;
    let bytes = rest.as_bytes();
    if bytes.len() < open + 3 || bytes[open + 2] != b']' {
        return None;
    }
    if !matches!(bytes[open + 1], b' ' | b'x' | b'X') {
        return None;
    }
    let mut out = String::with_capacity(line.len());
    out.push_str(&line[..indent_len]);
    out.push_str(bullet);
    out.push_str(&rest[..open + 1]);
    out.push(if done { 'x' } else { ' ' });
    out.push_str(&rest[open + 2..]);
    Some(out)
}

fn split_assigned(text: &str) -> (String, Option<String>, Option<i64>) {
    let (base, thread) = split_thread_link(text);
    if let Some(start) = base.rfind("(agente:") {
        let after = &base[start + "(agente:".len()..];
        if let Some(end) = after.find(')') {
            let name = after[..end].trim();
            let tail = after[end + 1..].trim();
            if !name.is_empty() && tail.is_empty() {
                return (
                    base[..start].trim().to_string(),
                    Some(name.to_string()),
                    thread,
                );
            }
        }
    }
    (text.trim().to_string(), None, None)
}

/// Splits a trailing `[label](selachi://thread/<id>)` link off `text`.
fn split_thread_link(text: &str) -> (&str, Option<i64>) {
    let t = text.trim_end();
    if !t.ends_with(')') {
        return (text, None);
    }
    let Some(open) = t.rfind("](") else {
        return (text, None);
    };
    let url = &t[open + 2..t.len() - 1];
    let Some(id) = url
        .strip_prefix("selachi://thread/")
        .and_then(|id| id.trim().parse::<i64>().ok())
    else {
        return (text, None);
    };
    let before = &t[..open];
    let before = before
        .rfind('[')
        .map_or(before, |bracket| &before[..bracket]);
    (before.trim_end(), Some(id))
}

fn without_assignment(line: &str) -> &str {
    let (line, _thread) = split_thread_link(line);
    match line.rfind("(agente:") {
        Some(start) if line[start..].ends_with(')') => line[..start].trim_end(),
        _ => line.trim_end(),
    }
}

fn split_ending(piece: &str) -> (&str, &str) {
    if let Some(core) = piece.strip_suffix("\r\n") {
        (core, "\r\n")
    } else if let Some(core) = piece.strip_suffix('\n') {
        (core, "\n")
    } else {
        (piece, "")
    }
}

fn fence_opens(line: &str) -> Option<(char, usize)> {
    let t = line.trim_start();
    let ch = t.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let n = t.chars().take_while(|&c| c == ch).count();
    (n >= 3).then_some((ch, n))
}

fn fence_closes(line: &str, ch: char, n: usize) -> bool {
    let t = line.trim();
    let count = t.chars().take_while(|&c| c == ch).count();
    count >= n && t[count..].trim().is_empty()
}
