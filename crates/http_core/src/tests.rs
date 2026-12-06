//! Hermetic tests: the parser, the substitution engine, environments, the client against a local
//! `TcpListener`, the history masking and curl export. No test opens a network connection beyond
//! `127.0.0.1`.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread;

use crate::client::{ClientOptions, HttpError, PreparedRequest, execute};
use crate::curl::to_curl;
use crate::env::{load_env_file, load_environments};
use crate::history::{HISTORY_FILE, History, HistoryEntry};
use crate::parse::{Var, parse, parse as parse_file};
use crate::vars::{Dynamic, Resolver, build_request_with, substitute_with};

#[test]
fn parses_several_requests_with_names_headers_and_body() {
    let text = r#"
@base = http://localhost:3000

# @name health
GET {{base}}/health

### create user
# @name create_user
POST {{base}}/users
Content-Type: application/json
X-Token: abc

{ "name": "Ada" }
"#;
    let file = parse_file(text);
    assert_eq!(file.globals.len(), 1);
    assert_eq!(file.globals[0].name, "base");
    assert_eq!(file.requests.len(), 2);

    let health = &file.requests[0];
    assert_eq!(health.method, "GET");
    assert_eq!(health.url, "{{base}}/health");
    assert_eq!(health.name.as_deref(), Some("health"));
    assert_eq!(health.line, 4);
    assert!(health.body.is_none());

    let create = &file.requests[1];
    assert_eq!(create.method, "POST");
    assert_eq!(create.name.as_deref(), Some("create_user"));
    assert_eq!(
        create.headers,
        vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("X-Token".to_string(), "abc".to_string()),
        ]
    );
    assert_eq!(create.body.as_deref(), Some("{ \"name\": \"Ada\" }"));
}

#[test]
fn request_variables_and_separator_titles_are_read() {
    let text = "### list users\nGET {{host}}/users\n@host = http://api\n";
    let file = parse_file(text);
    assert_eq!(file.requests.len(), 1);
    let request = &file.requests[0];
    assert_eq!(request.name.as_deref(), Some("list users"));
    assert_eq!(request.vars.len(), 1);
    assert_eq!(request.vars[0].name, "host");
}

#[test]
fn body_keeps_hash_lines_verbatim() {
    let text = "POST http://x\nContent-Type: text/plain\n\n# not a comment\nvalue\n";
    let file = parse_file(text);
    assert_eq!(
        file.requests[0].body.as_deref(),
        Some("# not a comment\nvalue")
    );
}

#[test]
fn display_name_falls_back_to_method_and_path() {
    let file = parse("GET http://example.com/a/b?q=1\n");
    assert_eq!(file.requests[0].display_name(), "GET /a/b");
    assert_eq!(file.requests[0].url, "http://example.com/a/b?q=1");
}

#[test]
fn variables_resolve_recursively_and_unknown_ones_stay_literal() {
    let vars = vec![
        ("host".to_string(), "http://localhost".to_string()),
        ("path".to_string(), "{{segment}}/x".to_string()),
        ("segment".to_string(), "api".to_string()),
    ];
    let out = substitute_with("{{host}}/{{path}}?u={{missing}}", &vars, &Dynamic::now());
    assert_eq!(out, "http://localhost/api/x?u={{missing}}");
}

#[test]
fn a_variable_cycle_terminates() {
    let vars = vec![
        ("a".to_string(), "{{b}}".to_string()),
        ("b".to_string(), "{{a}}".to_string()),
    ];
    let out = substitute_with("{{a}}", &vars, &Dynamic::now());
    assert!(!out.is_empty());
}

#[test]
fn dynamic_values_are_deterministic_with_a_fixed_clock() {
    let dynamic = Dynamic::fixed(1_700_000_000, 7, "00000000-0000-4000-8000-000000000000");
    assert_eq!(
        substitute_with("{{$timestamp}}", &[], &dynamic),
        "1700000000"
    );
    assert_eq!(
        substitute_with("{{$guid}}", &[], &dynamic),
        "00000000-0000-4000-8000-000000000000"
    );
    assert_eq!(
        substitute_with("{{$randomInt 1 3}}", &[], &dynamic),
        "2",
        "1 + 7 % 3"
    );
    assert_eq!(
        substitute_with("{{$randomInt 20 10}}", &[], &dynamic),
        "17",
        "the range may be reversed; 10 + 7 % 11"
    );
}

#[test]
fn build_request_substitutes_url_headers_and_body() {
    let file = parse(
        "@host = http://api\n# @name x\nPOST {{host}}/users\nX-Who: {{who}}\n\n{\"id\":\"{{id}}\"}\n",
    );
    let request = &file.requests[0];
    let request_vars = vec![
        Var {
            name: "who".to_string(),
            value: "ada".to_string(),
        },
        Var {
            name: "id".to_string(),
            value: "42".to_string(),
        },
    ];
    let resolver = Resolver::new(&file.globals, &[], &request_vars);
    let prepared = build_request_with(request, &resolver, &Dynamic::fixed(0, 0, "g"));
    assert_eq!(prepared.url, "http://api/users");
    assert_eq!(prepared.headers[0].1, "ada");
    assert_eq!(
        String::from_utf8(prepared.body.unwrap()).unwrap(),
        "{\"id\":\"42\"}"
    );
    let _ = request.vars;
}

#[test]
fn environments_merge_shared_values_and_pick_dev() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("http-client.env.json");
    std::fs::write(
        &path,
        r#"{
            "$shared": { "api": "http://shared" },
            "dev": { "token": "dev-token" },
            "prod": { "api": "https://prod.example" }
        }"#,
    )
    .unwrap();

    let envs = load_env_file(&path);
    assert_eq!(envs.list.len(), 2);
    assert_eq!(envs.active.as_deref(), Some("dev"), "dev is the default");
    let dev = envs.active_env().unwrap();
    assert_eq!(dev.get("api"), Some("http://shared"));
    assert_eq!(dev.get("token"), Some("dev-token"));
    let prod = envs.list.iter().find(|e| e.name == "prod").unwrap();
    assert_eq!(prod.get("api"), Some("https://prod.example"));
}

#[test]
fn environments_are_found_from_a_subfolder() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("src").join("deep");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        dir.path().join("http-env.json"),
        r#"{ "staging": { "api": "http://staging" } }"#,
    )
    .unwrap();
    let envs = load_environments(&sub, None);
    assert_eq!(envs.active.as_deref(), Some("staging"));
    assert_eq!(envs.active_vars()[0].value, "http://staging");
}

fn serve(response: Vec<u8>) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(&response);
        let _ = stream.flush();
    });
    (format!("http://{addr}/hello"), handle)
}

#[test]
fn executes_against_a_local_server() {
    let body = b"{\"ok\":true}";
    let mut response = Vec::new();
    response.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
    response.extend_from_slice(b"Content-Type: application/json\r\n");
    response.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    response.extend_from_slice(b"Connection: close\r\n\r\n");
    response.extend_from_slice(body);
    let (url, server) = serve(response);

    let request = PreparedRequest {
        method: "GET".to_string(),
        url,
        headers: vec![("Accept".to_string(), "application/json".to_string())],
        body: None,
    };
    let result = execute(&request, &ClientOptions::default(), &AtomicBool::new(false)).unwrap();
    server.join().unwrap();

    assert_eq!(result.status, 200);
    assert_eq!(result.body_text(), "{\"ok\":true}");
    assert!(result.is_json());
    assert_eq!(result.size(), body.len() as u64);
    assert!(
        result
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    );
}

#[test]
fn a_body_over_the_cap_is_rejected() {
    let mut response = Vec::new();
    response.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
    response.extend_from_slice(b"Connection: close\r\n\r\n");
    response.extend_from_slice(&vec![b'x'; 4096]);
    let (url, server) = serve(response);

    let request = PreparedRequest {
        method: "GET".to_string(),
        url,
        headers: Vec::new(),
        body: None,
    };
    let options = ClientOptions {
        max_body: 100,
        ..ClientOptions::default()
    };
    let error = execute(&request, &options, &AtomicBool::new(false)).unwrap_err();
    server.join().unwrap();
    assert!(matches!(error, HttpError::TooLarge { cap: 100 }));
}

#[test]
fn cancelling_before_the_request_never_connects() {
    let cancel = AtomicBool::new(true);
    let request = PreparedRequest {
        method: "GET".to_string(),
        url: "http://127.0.0.1:1/never".to_string(),
        headers: Vec::new(),
        body: None,
    };
    assert_eq!(
        execute(&request, &ClientOptions::default(), &cancel),
        Err(HttpError::Cancelled)
    );
    assert!(cancel.load(Ordering::Relaxed));
}

#[test]
fn history_masks_authorization_values() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(dir.path());
    history
        .record(HistoryEntry {
            timestamp: 1,
            method: "GET".to_string(),
            url: "http://x/users?token=abc".to_string(),
            name: Some("users".to_string()),
            file: Some("api.http".to_string()),
            status: Some(200),
            elapsed_ms: 12,
            size: 3,
            error: None,
            request_headers: vec![
                (
                    "Authorization".to_string(),
                    "Bearer super-secret-0123456789".to_string(),
                ),
                ("Accept".to_string(), "application/json".to_string()),
            ],
            response_headers: Vec::new(),
        })
        .unwrap();

    let text = std::fs::read_to_string(dir.path().join(HISTORY_FILE)).unwrap();
    assert!(!text.contains("super-secret-0123456789"));
    assert!(text.contains(secrets_core::MASK));

    let reloaded = History::open(dir.path());
    assert_eq!(reloaded.entries().len(), 1);
    assert_eq!(
        reloaded.entries()[0].request_headers[0].1,
        secrets_core::MASK
    );
    assert_eq!(
        reloaded.entries()[0].request_headers[1].1,
        "application/json",
        "ordinary headers are kept"
    );
}

#[test]
fn history_is_capped_and_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = History::open(dir.path());
    for timestamp in 0..(crate::history::HISTORY_CAP + 5) {
        history
            .record(HistoryEntry {
                timestamp: timestamp as i64,
                method: "GET".to_string(),
                url: "http://x".to_string(),
                name: None,
                file: None,
                status: Some(200),
                elapsed_ms: 1,
                size: 0,
                error: None,
                request_headers: Vec::new(),
                response_headers: Vec::new(),
            })
            .unwrap();
    }
    let reloaded = History::open(dir.path());
    assert_eq!(reloaded.entries().len(), crate::history::HISTORY_CAP);
    assert_eq!(
        reloaded.entries()[0].timestamp,
        (crate::history::HISTORY_CAP + 4) as i64
    );
}

#[test]
fn curl_export_quotes_values() {
    let request = PreparedRequest {
        method: "POST".to_string(),
        url: "http://x/a?b=1".to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: Some(br#"{"name":"O'Brien"}"#.to_vec()),
    };
    let curl = to_curl(&request);
    assert!(curl.starts_with("curl -X POST 'http://x/a?b=1'"));
    assert!(curl.contains("-H 'Content-Type: application/json'"));
    assert!(curl.contains(r#"'{"name":"O'\''Brien"}'"#));
}

#[test]
fn an_empty_file_has_no_requests() {
    let file = parse("   \n\n# only comments\n");
    assert!(file.requests.is_empty());
    assert!(file.globals.is_empty());
}
