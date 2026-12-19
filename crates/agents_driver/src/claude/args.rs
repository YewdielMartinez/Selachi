use serde_json::{json, Value};

use crate::types::*;

use super::ReqKind;

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

/// CLI arguments for `cfg` (without the executable).
pub fn build_args(cfg: &ThreadConfig) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]
    .map(String::from)
    .to_vec();
    if let Some(m) = &cfg.model {
        a.extend(["--model".into(), m.clone()]);
    }
    if let Some(e) = cfg.effort.as_deref().filter(|e| EFFORT_LEVELS.contains(e)) {
        a.extend(["--effort".into(), e.to_string()]);
    }
    match cfg.permission_mode {
        PermissionMode::Full => a.push("--dangerously-skip-permissions".into()),
        mode => {
            let pm = match mode {
                PermissionMode::Ask => "default",
                PermissionMode::AcceptEdits => "acceptEdits",
                PermissionMode::ReadOnly => "plan",
                PermissionMode::Full => unreachable!(),
            };
            a.extend(["--permission-mode".into(), pm.into()]);
        }
    }
    // Route approvals to us as control_request messages instead of auto-denying. Also in `Full`:
    // without a prompt tool `-p` drops `AskUserQuestion` from the session (verified live, 2.1.x),
    // so the agent asks in plain text; bypass still runs every other tool without a request.
    a.extend(["--permission-prompt-tool".into(), "stdio".into()]);
    if let Some(s) = &cfg.resume_session {
        a.extend(["--resume".into(), s.clone()]);
    }
    // Recent models omit thinking text unless asked (blocks arrive with `"thinking":""`, so the
    // "Pensamiento" row stayed empty). An explicit `--thinking-display` in extra_args wins.
    if !cfg.extra_args.iter().any(|x| x.starts_with("--thinking-display")) {
        a.extend(["--thinking-display".into(), "summarized".into()]);
    }
    a.extend(cfg.extra_args.iter().cloned());
    a
}


pub(super) fn control_body(req: &ControlRequest) -> (ReqKind, Value) {
    match req {
        // `summary`: answered from the last response's usage, no token-count API calls.
        ControlRequest::ContextUsage => (
            ReqKind::Context,
            json!({ "subtype": "get_context_usage", "detail": "summary" }),
        ),
        ControlRequest::McpStatus => (ReqKind::McpStatus, json!({ "subtype": "mcp_status" })),
        ControlRequest::McpReconnect(name) => (
            ReqKind::McpAction,
            json!({ "subtype": "mcp_reconnect", "serverName": name }),
        ),
        ControlRequest::McpToggle { server, enabled } => (
            ReqKind::McpAction,
            json!({ "subtype": "mcp_toggle", "serverName": server, "enabled": enabled }),
        ),
        ControlRequest::SetMode(mode) => (
            ReqKind::SetMode,
            json!({ "subtype": "set_permission_mode", "mode": mode }),
        ),
    }
}

pub(crate) fn user_message_json(text: &str) -> Value {
    let mut content = vec![json!({ "type": "text", "text": text })];
    for img in crate::images::extract_attached_images(text) {
        if matches!(
            img.mime_type,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        ) {
            content.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": img.mime_type,
                    "data": img.base64,
                }
            }));
        }
    }
    json!({
        "type": "user",
        "message": { "role": "user", "content": content }
    })
}

