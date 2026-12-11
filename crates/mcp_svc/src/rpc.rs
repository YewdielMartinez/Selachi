//! On-demand inspection: an MCP JSON-RPC handshake (`initialize` → `notifications/initialized` →
//! `tools/list`, plus `prompts/list` / `resources/list` when advertised) over stdio or HTTP.
//!
//! Nothing here runs until the UI asks for one server. The stdio child is always reaped (process
//! tree included) at the end, and every read is bounded by [`INSPECT_TIMEOUT`]. Errors that look
//! like an authentication wall are reported as [`InspectError::RequiresLogin`].

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use agents_driver::proc::{command_for, resolve_executable};
use http_core::{ClientOptions, PreparedRequest, execute};
use serde_json::{Value, json};

use crate::model::{InspectError, Inspection, McpServer, ParamInfo, ToolInfo, Transport};

/// Whole-inspection deadline (all the round trips together).
pub const INSPECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Cap on the bytes read from a child's stdout (a runaway server must not exhaust memory).
const MAX_STREAM_BYTES: u64 = 8 * 1024 * 1024;
/// Protocol versions tried in order (the second one lets older servers negotiate).
const PROTOCOLS: [&str; 2] = ["2025-06-18", "2024-11-05"];
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The JSON-RPC side of a transport. The stdio implementation writes/reads the child's pipes; the
/// HTTP one POSTs each message; the tests use an in-memory fake.
pub(crate) trait RpcTransport {
    fn send_line(&mut self, line: &str) -> Result<(), String>;
    /// Next available line, `Ok(None)` on EOF, `Err` on timeout or transport failure.
    fn next_line(&mut self, remaining: Duration) -> Result<Option<String>, String>;
}

/// Inspects `server`. Blocking: callers run it on a background executor.
pub fn inspect(server: &McpServer) -> Result<Inspection, InspectError> {
    match &server.transport {
        Transport::Stdio { command, args } => {
            inspect_stdio(command, args, server.source.project.as_deref())
        }
        Transport::Http { url } => {
            let mut transport = HttpTransport::new(url.clone());
            handshake(&mut transport)
        }
    }
}

// ---------------------------------------------------------------------------
// stdio
// ---------------------------------------------------------------------------

fn inspect_stdio(
    command: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
) -> Result<Inspection, InspectError> {
    if command.trim().is_empty() {
        return Err(InspectError::Failed("El servidor no tiene comando.".into()));
    }
    let mut cmd = spawn_command(command, args);
    if let Some(dir) = cwd.filter(|dir| dir.is_dir()) {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|error| {
        classify(format!("No se pudo iniciar «{command}»: {error}"))
    })?;
    let pid = child.id();

    let Some(stdin) = child.stdin.take() else {
        kill_tree(pid, &mut child);
        return Err(InspectError::Failed(
            "El proceso no acepta entrada estándar.".into(),
        ));
    };
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        kill_tree(pid, &mut child);
        return Err(InspectError::Failed(
            "El proceso no entrega salida estándar.".into(),
        ));
    };

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout.take(MAX_STREAM_BYTES));
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = line.trim_end_matches(['\r', '\n']).to_string();
                    if tx.send(text).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut transport = StdioTransport {
        stdin: Some(stdin),
        lines: rx,
        deadline: Instant::now() + INSPECT_TIMEOUT,
    };
    let outcome = handshake(&mut transport);
    // Closing stdin is the polite goodbye; the tree kill is unconditional so a lingering server
    // (or the language runtime behind it) never outlives the inspection.
    drop(transport);
    kill_tree(pid, &mut child);
    outcome
}

struct StdioTransport {
    stdin: Option<std::process::ChildStdin>,
    lines: Receiver<String>,
    deadline: Instant,
}

impl RpcTransport for StdioTransport {
    fn send_line(&mut self, line: &str) -> Result<(), String> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err("El proceso ya no acepta entrada.".into());
        };
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .map_err(|error| format!("No se pudo escribir al servidor: {error}"))
    }

    fn next_line(&mut self, remaining: Duration) -> Result<Option<String>, String> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(timeout_message());
        }
        let wait = remaining.min(self.deadline.saturating_duration_since(now));
        match self.lines.recv_timeout(wait) {
            Ok(line) => Ok(Some(line)),
            Err(RecvTimeoutError::Disconnected) => Ok(None),
            Err(RecvTimeoutError::Timeout) => Err(timeout_message()),
        }
    }
}

fn timeout_message() -> String {
    format!("tiempo agotado ({} s)", INSPECT_TIMEOUT.as_secs())
}

/// Builds the child command: on Windows a bare `npx` / `uvx` is resolved through PATH and
/// PATHEXT (and a `.cmd` shim through `cmd.exe`), with no console window.
fn spawn_command(command: &str, args: &[String]) -> Command {
    let mut cmd = match resolve_executable(command) {
        Some(exe) => command_for(&exe),
        None => {
            let mut cmd = Command::new(command);
            hide_window(&mut cmd);
            cmd
        }
    };
    cmd.args(args);
    cmd
}

fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

#[cfg(windows)]
fn kill_tree(pid: u32, child: &mut Child) {
    let _ = proc_svc::terminate_tree(pid, Duration::ZERO);
    let _ = child.wait();
}

#[cfg(not(windows))]
fn kill_tree(_pid: u32, child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

// ---------------------------------------------------------------------------
// HTTP (Streamable HTTP transport, best effort with a buffered client)
// ---------------------------------------------------------------------------

struct HttpTransport {
    url: String,
    session: Option<String>,
    queue: VecDeque<String>,
}

impl HttpTransport {
    fn new(url: String) -> Self {
        Self {
            url,
            session: None,
            queue: VecDeque::new(),
        }
    }

    fn post(&mut self, request: &Value) -> Result<Vec<Value>, String> {
        let body = serde_json::to_vec(request).map_err(|error| error.to_string())?;
        let mut headers = vec![
            ("content-type".to_string(), "application/json".to_string()),
            (
                "accept".to_string(),
                "application/json, text/event-stream".to_string(),
            ),
        ];
        if let Some(session) = &self.session {
            headers.push(("mcp-session-id".to_string(), session.clone()));
        }
        let prepared = PreparedRequest {
            method: "POST".to_string(),
            url: self.url.clone(),
            headers,
            body: Some(body),
        };
        let options = ClientOptions {
            timeout: INSPECT_TIMEOUT,
            ..ClientOptions::default()
        };
        let cancel = AtomicBool::new(false);
        let response = execute(&prepared, &options, &cancel)
            .map_err(|error| error.to_string())?;
        if response.status == 401 || response.status == 403 {
            return Err(format!(
                "HTTP {}: el servidor requiere login",
                response.status
            ));
        }
        if response.status >= 400 {
            let snippet: String = response.body_text().chars().take(300).collect();
            return Err(format!("HTTP {}: {snippet}", response.status));
        }
        if let Some(session) = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("mcp-session-id"))
            .map(|(_, value)| value.clone())
            .filter(|value| !value.is_empty())
        {
            self.session = Some(session);
        }
        Ok(parse_body(&response.headers, &response.body))
    }
}

impl RpcTransport for HttpTransport {
    fn send_line(&mut self, line: &str) -> Result<(), String> {
        let request: Value =
            serde_json::from_str(line).map_err(|error| format!("JSON-RPC no válido: {error}"))?;
        let is_notification = request.get("id").is_none();
        let responses = self.post(&request)?;
        if is_notification {
            return Ok(());
        }
        for response in responses {
            self.queue.push_back(response.to_string());
        }
        Ok(())
    }

    fn next_line(&mut self, _remaining: Duration) -> Result<Option<String>, String> {
        Ok(self.queue.pop_front())
    }
}

fn parse_body(headers: &[(String, String)], body: &[u8]) -> Vec<Value> {
    let text = String::from_utf8_lossy(body);
    let content_type = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
        .unwrap_or_default();
    if content_type.to_ascii_lowercase().contains("text/event-stream")
        || text.lines().any(|line| line.starts_with("data:"))
    {
        return sse_values(&text);
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Array(items)) => items,
        Ok(value) => vec![value],
        Err(_) => Vec::new(),
    }
}

fn sse_values(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut data = String::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !data.is_empty() {
                if let Ok(value) = serde_json::from_str::<Value>(&data) {
                    match value {
                        Value::Array(items) => out.extend(items),
                        other => out.push(other),
                    }
                }
                data.clear();
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The handshake
// ---------------------------------------------------------------------------

/// Runs the MCP handshake against `transport`. Exposed inside the crate so the tests can drive it
/// with a fake transport instead of a real process.
pub(crate) fn handshake(transport: &mut dyn RpcTransport) -> Result<Inspection, InspectError> {
    let deadline = Instant::now() + INSPECT_TIMEOUT;

    let mut initialized = None;
    let mut first_error: Option<String> = None;
    for (index, protocol) in PROTOCOLS.iter().enumerate() {
        let id = index as u64 + 1;
        let params = json!({
            "protocolVersion": protocol,
            "capabilities": {},
            "clientInfo": {
                "name": "Selachi",
                "version": env!("CARGO_PKG_VERSION"),
            },
        });
        match rpc_call(transport, id, "initialize", params, deadline) {
            Ok(result) => {
                initialized = Some(result);
                break;
            }
            Err(error) => {
                // An authentication wall will not improve with another protocol version.
                if looks_like_login(&error) {
                    return Err(InspectError::RequiresLogin(error));
                }
                if first_error.is_none() {
                    first_error = Some(error);
                }
                if Instant::now() >= deadline {
                    break;
                }
            }
        }
    }
    let initialized = initialized
        .ok_or_else(|| classify(first_error.unwrap_or_else(|| "sin respuesta".into())))?;

    let capabilities = initialized
        .get("capabilities")
        .cloned()
        .unwrap_or(Value::Null);
    let server_info = initialized.get("serverInfo");
    let server_name = server_info
        .and_then(|info| info.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let server_version = server_info
        .and_then(|info| info.get("version"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let instructions = initialized
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_string);

    notify(transport, "notifications/initialized")?;

    let tool_items =
        list_all(transport, 10, "tools/list", "tools", deadline).map_err(classify)?;
    let tools = tool_items.iter().filter_map(tool_info).collect();

    let prompts = if has_capability(&capabilities, "prompts") {
        list_all(transport, 40, "prompts/list", "prompts", deadline)
            .map(|items| names(&items, &["name"]))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let resources = if has_capability(&capabilities, "resources") {
        list_all(transport, 60, "resources/list", "resources", deadline)
            .map(|items| names(&items, &["name", "uri"]))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok(Inspection {
        server_name,
        server_version,
        instructions,
        tools,
        prompts,
        resources,
    })
}

fn has_capability(capabilities: &Value, name: &str) -> bool {
    capabilities
        .as_object()
        .is_some_and(|object| object.get(name).is_some_and(|value| !value.is_null()))
}

fn names(items: &[Value], fields: &[&str]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| {
            fields
                .iter()
                .find_map(|field| item.get(*field).and_then(Value::as_str))
                .map(str::to_string)
        })
        .collect()
}

fn notify(transport: &mut dyn RpcTransport, method: &str) -> Result<(), InspectError> {
    let message = json!({ "jsonrpc": "2.0", "method": method });
    transport
        .send_line(&message.to_string())
        .map_err(InspectError::Failed)
}

fn rpc_call(
    transport: &mut dyn RpcTransport,
    id: u64,
    method: &str,
    params: Value,
    deadline: Instant,
) -> Result<Value, String> {
    let request = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    transport.send_line(&request.to_string())?;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout_message());
        }
        let Some(line) = transport.next_line(remaining)? else {
            return Err("El servidor cerró la conexión.".into());
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            // Servers sometimes print logs on the same stream; ignore what is not JSON-RPC.
            continue;
        };
        if message.get("id") != Some(&json!(id)) {
            continue;
        }
        if let Some(error) = message.get("error") {
            let text = error
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| error.to_string(), str::to_string);
            return Err(format!("{method}: {text}"));
        }
        return Ok(message.get("result").cloned().unwrap_or(Value::Null));
    }
}

fn list_all(
    transport: &mut dyn RpcTransport,
    mut id: u64,
    method: &str,
    key: &str,
    deadline: Instant,
) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..32 {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let result = rpc_call(transport, id, method, params, deadline)?;
        id += 1;
        if let Some(page) = result.get(key).and_then(Value::as_array) {
            items.extend(page.iter().cloned());
        }
        match result.get("nextCursor").and_then(Value::as_str) {
            Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
            _ => return Ok(items),
        }
    }
    Ok(items)
}

fn tool_info(value: &Value) -> Option<ToolInfo> {
    let name = value.get("name").and_then(Value::as_str)?.to_string();
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let schema = value
        .get("inputSchema")
        .or_else(|| value.get("input_schema"));
    let required: HashSet<&str> = schema
        .and_then(|schema| schema.get("required"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut params = Vec::new();
    if let Some(properties) = schema
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object)
    {
        for (param_name, param) in properties {
            params.push(ParamInfo {
                name: param_name.clone(),
                type_name: param_type(param),
                required: required.contains(param_name.as_str()),
            });
        }
    }
    params.sort_by(|a, b| a.name.cmp(&b.name));
    Some(ToolInfo {
        name,
        description,
        params,
    })
}

fn param_type(param: &Value) -> String {
    let raw = param
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            param
                .get("anyOf")
                .and_then(Value::as_array)
                .and_then(|options| options.iter().find_map(|option| option.get("type")))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "any".to_string());
    if raw == "array" {
        return match param
            .get("items")
            .and_then(|items| items.get("type"))
            .and_then(Value::as_str)
        {
            Some(item) => format!("array<{item}>"),
            None => raw,
        };
    }
    raw
}

fn classify(message: String) -> InspectError {
    if looks_like_login(&message) {
        InspectError::RequiresLogin(message)
    } else {
        InspectError::Failed(message)
    }
}

/// Whether a transport error is really an authentication wall.
pub fn looks_like_login(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    [
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "oauth",
        "login",
        "log in",
        "sign in",
        "not authenticated",
        "requires authentication",
        "authentication required",
        "requiere login",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}
