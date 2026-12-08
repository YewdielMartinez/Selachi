use serde_json::Value;

use crate::proc::truncate;

use super::protocol::{s, PermOption};

/// `allow_once` / `reject_once` first, then the `*_always` variant, then any option of that
/// polarity. With `always`, the `*_always` option is preferred.
pub(super) fn pick_option(options: &[PermOption], allow: bool, always: bool) -> Option<String> {
    let (once, forever, prefix) = if allow {
        ("allow_once", "allow_always", "allow")
    } else {
        ("reject_once", "reject_always", "reject")
    };
    let order = if always {
        [forever, once]
    } else {
        [once, forever]
    };
    for k in order {
        if let Some(o) = options.iter().find(|o| o.kind == k) {
            return Some(o.id.clone());
        }
    }
    options
        .iter()
        .find(|o| o.kind.starts_with(prefix))
        .map(|o| o.id.clone())
}

pub(super) fn chunk_text(u: &Value) -> Option<String> {
    let c = u.get("content")?;
    match s(c, "type") {
        Some("text") => s(c, "text").map(str::to_string),
        Some("resource_link") => s(c, "name")
            .or_else(|| s(c, "uri"))
            .map(|n| format!("[{n}]")),
        _ => None,
    }
}

/// The command line a permission request is about. The raw input is what will run: when it is
/// there it wins over the title (a title that disagrees is just a label), and a raw input that is
/// not text (an argv array) cannot be checked, so there is no command. Without raw input the title
/// is the command (agents such as Antigravity put the whole command line in it).
pub(super) fn permission_command(tc: &Value) -> Option<String> {
    const KEYS: [&str; 4] = ["command", "cmd", "commandLine", "script"];
    if let Some(inp) = tc.get("rawInput").filter(|v| v.is_object()) {
        if KEYS.iter().any(|k| inp.get(*k).is_some()) {
            return KEYS
                .iter()
                .find_map(|k| s(inp, k))
                .map(str::to_string)
                .filter(|c| !c.trim().is_empty());
        }
    }
    s(tc, "title")
        .map(str::to_string)
        .filter(|c| !c.trim().is_empty())
}

/// One-line, content-free-ish description of what a permission is about.
pub(super) fn permission_detail(tc: &Value) -> String {
    let title = s(tc, "title").unwrap_or("");
    if let Some(inp) = tc.get("rawInput").filter(|v| v.is_object()) {
        for k in [
            "command",
            "cmd",
            "filepath",
            "filePath",
            "file_path",
            "path",
            "pattern",
            "url",
            "query",
        ] {
            if let Some(v) = s(inp, k) {
                return truncate(&format!("{title}: {v}"), 400);
            }
        }
    }
    if let Some(p) = tc
        .get("locations")
        .and_then(Value::as_array)
        .and_then(|l| l.first())
        .and_then(|l| s(l, "path"))
    {
        return truncate(&format!("{title}: {p}"), 400);
    }
    truncate(title, 400)
}

pub(super) fn tool_summary(u: &Value, ok: bool) -> String {
    if let Some(items) = u.get("content").and_then(Value::as_array) {
        for it in items {
            match s(it, "type") {
                Some("content") => {
                    if let Some(t) = it
                        .get("content")
                        .and_then(|c| s(c, "text"))
                        .filter(|t| !t.trim().is_empty())
                    {
                        return truncate(t.trim(), 300);
                    }
                }
                Some("diff") => {
                    if let Some(p) = s(it, "path") {
                        return truncate(&format!("edited {p}"), 300);
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(out) = u.get("rawOutput") {
        if let Some(t) = out.as_str() {
            return truncate(t.trim(), 300);
        }
        for k in ["output", "stdout", "error", "message"] {
            if let Some(t) = s(out, k).filter(|t| !t.trim().is_empty()) {
                return truncate(t.trim(), 300);
            }
        }
    }
    if let Some(t) = s(u, "title") {
        return truncate(t, 300);
    }
    (if ok { "completed" } else { "failed" }).to_string()
}
