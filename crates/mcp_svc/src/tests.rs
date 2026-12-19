//! Discovery fixtures (temp dirs for every source) and the JSON-RPC handshake driven by a fake
//! transport, so no real MCP server or network is needed.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{
    Agent, DiscoveryPaths, InspectError, Inspection, McpServer, McpSource, Transport,
};
use crate::rpc::{RpcTransport, handshake, looks_like_login};

const SECRET_CLAUDE: &str = "super-secret-claude-value";
const SECRET_HEADER: &str = "super-secret-header-value";
const SECRET_CODEX: &str = "super-secret-codex-value";
const SECRET_HEADER_2: &str = "super-secret-codex-header";
const SECRET_OC: &str = "super-secret-opencode-value";
const SECRET_OC_HEADER: &str = "super-secret-opencode-header";
const SECRET_GEM: &str = "super-secret-gemini-value";

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("proyecto");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();

    write(
        &project.join(".mcp.json"),
        r#"{
            "mcpServers": {
                "proj-local": { "command": "uvx", "args": ["srv"] }
            }
        }"#,
    );

    write(
        &home.join(".claude.json"),
        &format!(
            r#"{{
                "mcpServers": {{
                    "claude-global": {{
                        "command": "npx",
                        "args": ["-y", "pkg"],
                        "env": {{ "CLAUDE_TOKEN": "{SECRET_CLAUDE}" }}
                    }}
                }},
                "projects": {{
                    "C:\\work\\proj": {{
                        "mcpServers": {{
                            "claude-http": {{
                                "type": "http",
                                "url": "https://claude.test/mcp",
                                "headers": {{ "Authorization": "{SECRET_HEADER}" }}
                            }}
                        }}
                    }}
                }}
            }}"#
        ),
    );

    write(
        &home.join(".codex").join("config.toml"),
        &format!(
            r#"
[mcp_servers.codex-local]
command = "node"
args = ["server.js"]
env = {{ CODEX_KEY = "{SECRET_CODEX}" }}

[mcp_servers.codex-remote]
url = "https://codex.test/mcp"
http_headers = {{ "X-Api-Key" = "{SECRET_HEADER_2}" }}
bearer_token_env_var = "CODEX_BEARER"
"#
        ),
    );

    write(
        &home.join(".config").join("opencode").join("opencode.json"),
        &format!(
            r#"{{
                "mcp": {{
                    "oc-local": {{
                        "type": "local",
                        "command": ["bun", "x", "my-mcp"],
                        "environment": {{ "OC_TOKEN": "{SECRET_OC}" }}
                    }},
                    "oc-remote": {{
                        "type": "remote",
                        "url": "https://opencode.test/mcp",
                        "headers": {{ "X-Key": "{SECRET_OC_HEADER}" }}
                    }}
                }}
            }}"#
        ),
    );

    write(
        &home.join(".gemini").join("settings.json"),
        &format!(
            r#"{{
                "mcpServers": {{
                    "gemini-local": {{
                        "command": "python",
                        "args": ["-m", "srv"],
                        "env": {{ "GEM_KEY": "{SECRET_GEM}" }}
                    }}
                }}
            }}"#
        ),
    );

    Fixture {
        _tmp: tmp,
        home,
        project,
    }
}

fn find<'a>(servers: &'a [McpServer], name: &str) -> &'a McpServer {
    servers
        .iter()
        .find(|server| server.name == name)
        .unwrap_or_else(|| panic!("missing server {name}"))
}

#[test]
fn discovers_every_existing_source() {
    let f = fixture();
    let servers = crate::discover(&DiscoveryPaths::new(
        Some(f.home.clone()),
        Some(f.project.clone()),
    ));
    assert_eq!(servers.len(), 8, "{servers:#?}");

    let proj = find(&servers, "proj-local");
    assert_eq!(proj.source.agent, Agent::ClaudeCode);
    assert_eq!(proj.source.file, f.project.join(".mcp.json"));
    assert_eq!(
        proj.transport,
        Transport::Stdio {
            command: "uvx".into(),
            args: vec!["srv".into()]
        }
    );

    let global = find(&servers, "claude-global");
    assert_eq!(global.source.project, None);
    assert_eq!(global.env_keys, vec!["CLAUDE_TOKEN".to_string()]);
    assert!(global.header_keys.is_empty());

    let http = find(&servers, "claude-http");
    assert_eq!(http.source.agent, Agent::ClaudeCode);
    assert_eq!(
        http.source.project.as_deref(),
        Some(Path::new("C:\\work\\proj"))
    );
    assert_eq!(
        http.transport,
        Transport::Http {
            url: "https://claude.test/mcp".into()
        }
    );
    assert_eq!(http.header_keys, vec!["Authorization".to_string()]);

    let codex = find(&servers, "codex-local");
    assert_eq!(codex.source.agent, Agent::Codex);
    assert_eq!(codex.source.file, f.home.join(".codex").join("config.toml"));
    assert_eq!(codex.env_keys, vec!["CODEX_KEY".to_string()]);

    let codex_remote = find(&servers, "codex-remote");
    assert_eq!(
        codex_remote.transport,
        Transport::Http {
            url: "https://codex.test/mcp".into()
        }
    );
    assert_eq!(codex_remote.header_keys, vec!["X-Api-Key".to_string()]);
    assert_eq!(
        codex_remote.env_keys,
        vec!["CODEX_BEARER".to_string()],
        "the bearer token variable is a name, never its value"
    );

    let oc = find(&servers, "oc-local");
    assert_eq!(oc.source.agent, Agent::Opencode);
    assert_eq!(
        oc.transport,
        Transport::Stdio {
            command: "bun".into(),
            args: vec!["x".into(), "my-mcp".into()]
        }
    );
    assert_eq!(oc.env_keys, vec!["OC_TOKEN".to_string()]);

    let oc_remote = find(&servers, "oc-remote");
    assert_eq!(oc_remote.source.agent, Agent::Opencode);
    assert_eq!(oc_remote.header_keys, vec!["X-Key".to_string()]);

    let gemini = find(&servers, "gemini-local");
    assert_eq!(gemini.source.agent, Agent::Gemini);
    assert_eq!(gemini.env_keys, vec!["GEM_KEY".to_string()]);
}

#[test]
fn never_keeps_env_or_header_values() {
    let f = fixture();
    let servers = crate::discover(&DiscoveryPaths::new(Some(f.home), Some(f.project)));
    let debug = format!("{servers:#?}");
    for secret in [
        SECRET_CLAUDE,
        SECRET_HEADER,
        SECRET_CODEX,
        SECRET_HEADER_2,
        SECRET_OC,
        SECRET_OC_HEADER,
        SECRET_GEM,
    ] {
        assert!(
            !debug.contains(secret),
            "a secret value reached the model: {secret}"
        );
    }
}

#[test]
fn missing_and_malformed_files_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    write(&home.join(".claude.json"), "{ esto no es json");
    write(&home.join(".codex").join("config.toml"), "no = [valido");
    write(&home.join(".gemini").join("settings.json"), "[]");
    write(&project.join(".mcp.json"), "null");
    let servers = crate::discover(&DiscoveryPaths::new(Some(home), Some(project)));
    assert!(servers.is_empty());
}

#[test]
fn disabled_servers_are_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    write(
        &home.join(".claude.json"),
        r#"{"mcpServers":{
            "off": {"command":"x", "enabled": false},
            "off2": {"command":"y", "disabled": true},
            "on": {"command":"z"}
        }}"#,
    );
    let servers = crate::discover(&DiscoveryPaths::new(Some(home), None));
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].name, "on");
}

// ---------------------------------------------------------------------------
// JSON-RPC handshake with a fake transport
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeTransport {
    sent: Vec<String>,
    responses: VecDeque<String>,
}

impl FakeTransport {
    fn with(responses: Vec<Value>) -> Self {
        Self {
            sent: Vec::new(),
            responses: responses.into_iter().map(|v| v.to_string()).collect(),
        }
    }

    fn methods(&self) -> Vec<String> {
        self.sent
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|value| {
                value
                    .get("method")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    fn requests(&self) -> Vec<Value> {
        self.sent
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect()
    }
}

impl RpcTransport for FakeTransport {
    fn send_line(&mut self, line: &str) -> Result<(), String> {
        self.sent.push(line.to_string());
        Ok(())
    }

    fn next_line(&mut self, _remaining: Duration) -> Result<Option<String>, String> {
        Ok(self.responses.pop_front())
    }
}

fn response(id: u64, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn initialize(capabilities: Value) -> Value {
    response(
        1,
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": capabilities,
            "serverInfo": { "name": "fake", "version": "1.2.3" },
            "instructions": "usa estas herramientas"
        }),
    )
}

#[test]
fn handshake_lists_tools_with_pagination_and_optional_lists() {
    let mut fake = FakeTransport::with(vec![
        initialize(json!({ "tools": {}, "prompts": {}, "resources": {} })),
        response(
            10,
            json!({
                "tools": [{
                    "name": "read",
                    "description": " Lee un archivo ",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "path": { "type": "string" },
                            "limit": { "type": "integer" }
                        },
                        "required": ["path"]
                    }
                }],
                "nextCursor": "p2"
            }),
        ),
        response(
            11,
            json!({
                "tools": [{
                    "name": "search",
                    "inputSchema": {
                        "properties": {
                            "tags": { "type": "array", "items": { "type": "string" } }
                        }
                    }
                }]
            }),
        ),
        response(40, json!({ "prompts": [{ "name": "review" }] })),
        response(
            60,
            json!({ "resources": [{ "uri": "file:///a", "name": "a" }] }),
        ),
    ]);

    let inspection: Inspection = handshake(&mut fake).unwrap();
    assert_eq!(inspection.server_name.as_deref(), Some("fake"));
    assert_eq!(inspection.server_version.as_deref(), Some("1.2.3"));
    assert_eq!(
        inspection.instructions.as_deref(),
        Some("usa estas herramientas")
    );
    assert_eq!(inspection.prompts, vec!["review".to_string()]);
    assert_eq!(inspection.resources, vec!["a".to_string()]);
    assert_eq!(inspection.tools.len(), 2);

    let read = &inspection.tools[0];
    assert_eq!(read.name, "read");
    assert_eq!(read.description.as_deref(), Some("Lee un archivo"));
    assert_eq!(
        read.params,
        vec![
            crate::model::ParamInfo {
                name: "limit".into(),
                type_name: "integer".into(),
                required: false,
            },
            crate::model::ParamInfo {
                name: "path".into(),
                type_name: "string".into(),
                required: true,
            },
        ]
    );
    assert_eq!(inspection.tools[1].params[0].type_name, "array<string>");

    let methods = fake.methods();
    assert_eq!(
        methods,
        vec![
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
            "prompts/list",
            "resources/list",
        ]
    );
    let tools_requests: Vec<Value> = fake
        .requests()
        .into_iter()
        .filter(|request| request.get("method") == Some(&json!("tools/list")))
        .collect();
    assert_eq!(tools_requests[0]["params"], json!({}));
    assert_eq!(tools_requests[1]["params"], json!({ "cursor": "p2" }));
}

#[test]
fn only_tools_are_listed_when_the_server_does_not_advertise_more() {
    let mut fake = FakeTransport::with(vec![
        initialize(json!({ "tools": {} })),
        response(10, json!({ "tools": [] })),
    ]);
    let inspection = handshake(&mut fake).unwrap();
    assert!(inspection.tools.is_empty());
    assert!(inspection.prompts.is_empty());
    assert!(inspection.resources.is_empty());
    assert_eq!(
        fake.methods(),
        vec!["initialize", "notifications/initialized", "tools/list"]
    );
}

#[test]
fn a_login_wall_is_kept_apart() {
    let mut fake = FakeTransport::with(vec![json!({
        "jsonrpc": "2.0",
        "id": 1,
        "error": { "message": "server is unauthorized, please login" }
    })]);
    let error = handshake(&mut fake).unwrap_err();
    assert!(matches!(error, InspectError::RequiresLogin(_)), "{error:?}");
    assert!(looks_like_login("HTTP 401: el servidor requiere login"));
    assert!(!looks_like_login("No se pudo iniciar «npx»: not found"));
}

#[test]
fn a_closed_stream_is_an_error() {
    let mut fake = FakeTransport::default();
    let error = handshake(&mut fake).unwrap_err();
    assert!(matches!(error, InspectError::Failed(_)), "{error:?}");
}

#[test]
fn server_key_includes_file_project_and_name() {
    let server = McpServer {
        name: "demo".into(),
        source: McpSource::new(
            Agent::ClaudeCode,
            PathBuf::from("C:/home/.claude.json"),
            Some(PathBuf::from("C:/work")),
        ),
        transport: Transport::Http {
            url: "https://x".into(),
        },
        env_keys: Vec::new(),
        header_keys: Vec::new(),
        managed: None,
    };
    assert_eq!(server.key(), "C:/home/.claude.json::C:/work::demo");
}
