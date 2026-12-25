//! The chat UI over a real `ChatStore` with a FAKE agent driver (no processes, no model calls):
//! a scripted Claude-like session (thinking, an explored group, streamed Markdown, a command, an
//! edit, an approval, plan 0/4 to 2/4, usage) for screenshots and manual testing.
//!
//! ```text
//! cargo run -p ui_chat --example chat_demo --release -- [dark|light] [options]
//!
//!   --scene thread|approval|streaming|empty|list|failed|limit|near   what to show (default thread);
//!                                                          limit: the weekly limit ended the turn (the card);
//!                                                          near: a window at 93 % (the composer chip)
//!   --size WxH                                             window size (default 1280x800)
//!   --side-panel PX                                        reserve a right panel of PX logical px
//!   --side-panel-late                                      add that panel after the compose (stale-width repro)
//!   --no-sidebar                                           hide the thread list column
//!   --width-class compact|regular                          class the sidebar list is built for
//!   --popup model|effort|permission|agent|info|schedule|slash  open that composer menu (no clicks needed)
//!   --skills N                                             with --popup slash: list N synthetic skills (scroll test)
//!   --sections N                                           with --popup slash: Comandos + N skills + MCP (headers)
//!   --skill-dialog                                         open the "Agregar skill" dialog
//!   --drop                                                 show the "Soltar para mencionar" drop highlight
//!   --select text|menu                                    force a text selection (and the copy menu) without input
//!   --long N                                               a long synthetic thread of about N rows (thinking, explored,
//!                                                          Markdown, 2 commands with big output, edit, footer per turn)
//!   --out-bytes B                                          size of each command output with --long (default 50000)
//!   --scroll-through                                       paint every row once (as scrolling down through the thread would)
//!   --expand-all                                           expand every row (as clicking each would)
//!   --images N                                             attach N synthetic 3840x2160 PNGs to the composer
//!   --ctx-window N                                         the agent reports a window of N tokens (the context chip)
//!   --no-auto-compact                                      Claude auto-compaction off (the chip offers the button)
//!   --models-many                                          the OpenCode model picker lists 23 models (two providers, names, prices)
//!   --agent opencode                                       with --scene empty: the new chat starts on OpenCode (for --popup model)
//!   --compose-file F                                       prefill the composer with the text of file F (the advice hints)
//!   --secret-warning                                       prefill a fake credential and ask to send (the secret warning)
//!   --static-list                                          paint the conversation in one scroll column (screenshots)
//!   --queue-hover                                          with --scene queue: show the first row's actions as if hovered
//! ```
//!
//! Memory bench (docs/olas/ola-9.md 9C): `bench/chat-ram.ps1`, which runs `--long N --scroll-through`.
//!
//! Scenes: `thread` a finished session; `approval` the same session stopped at a permission
//! request (click Permitir / Rechazar / Siempre: the fake continues); `streaming` the live
//! session, played in real time; `empty` the "¿Qué construimos?" screen; `list` many threads in
//! every state, with the first one open.

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../src/fake.rs"]
mod fake;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use agents_driver::{
    AgentEvent, AgentKind, AgentStatus, CommandOrigin, ContextReport, McpServerInfo,
    PermissionMode, SlashCommand, TaskState, ToolKind,
};
use chat_core::{ChatStore, ThreadId, ThreadSpec, ThreadStatus};
use fake::{FactoryHandle, FakeFactory, Step};
use gpui::{
    App, Application, Bounds, Context, Entity, IntoElement, Render, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};
use panel_api::{TabHandle, WidthClass};
use serde_json::json;
use theme::{Mode, Theme};
use ui_chat::{ChatEvent, ChatHub, ThreadListView, ThreadsPanelProvider};
use ui_kit::{Card, CardTone, Icon, Logo, Pill};

/// Context window the fake agent reports (`--ctx-window N`): a small one shows the context chip.
static CTX_WINDOW: AtomicU64 = AtomicU64::new(1_000_000);

const MODEL: &str = "claude-opus-5-5";
const TEXT_1: &str = "Voy a revisar el lexer: el problema está en cómo `skip_comment` cierra el comentario en el primer `*/`.\n\nHice un cambio pequeño, contando la profundidad:\n\n```rust\nfn skip_comment(&mut self) {\n    let mut depth = 1;\n    while depth > 0 {\n        match (self.bump(), self.peek()) {\n            ('/', '*') => depth += 1,\n            ('*', '/') => depth -= 1,\n            _ => {}\n        }\n    }\n}\n```\n\nEl plan:\n\n1. Leer el lexer actual\n2. Contar la profundidad de `/* */`\n3. Añadir tests de comentarios anidados\n4. Ejecutar `cargo test`\n";
const TEXT_2: &str = "Listo. Los comentarios anidados ya se cierran donde toca y los **14 tests** pasan. Añadí dos casos nuevos en `lexer.rs`:\n\n- `/* a /* b */ c */` se consume entero\n- un comentario sin cerrar da el error `UnterminatedComment`\n\nPara repetirlo: `cargo test -p parser --release -- --nocapture`. El cambio está en crates/parser/src/lexer.rs:88 (+14 -3) y los tests nuevos en tests/nested.rs:12:5.\n";

fn plan(done: usize, in_progress: bool) -> AgentEvent {
    let items = [
        "Leer el lexer actual",
        "Contar la profundidad de /* */",
        "Añadir tests de comentarios anidados",
        "Ejecutar cargo test",
    ];
    AgentEvent::Plan {
        tasks: items
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let st = if i < done {
                    TaskState::Done
                } else if i == done && in_progress {
                    TaskState::InProgress
                } else {
                    TaskState::Pending
                };
                ((*t).to_string(), st)
            })
            .collect(),
    }
}

fn call(id: &str, kind: ToolKind, title: &str, input: serde_json::Value) -> AgentEvent {
    AgentEvent::ToolCall {
        id: id.into(),
        kind,
        title: title.into(),
        input_json: input,
    }
}

fn result(id: &str, ok: bool, summary: &str) -> AgentEvent {
    AgentEvent::ToolResult {
        id: id.into(),
        ok,
        summary: summary.into(),
    }
}

fn deltas(text: &str, chunk: usize, delay: u64) -> Vec<Step> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(chunk)
        .map(|c| {
            Step::after(
                delay,
                AgentEvent::Text {
                    text: c.iter().collect(),
                    delta: true,
                },
            )
        })
        .collect()
}

/// The full scripted session. `pace` scales every pause (0 = instant); `stop_at_approval` leaves
/// the thread waiting for the user.
fn session(pace: u64, stop_at_approval: bool) -> Vec<Step> {
    let d = |ms: u64| ms * pace;
    let mut s = vec![
        Step::now(AgentEvent::SessionStarted { session_id: "demo-session".into(), model: Some(MODEL.into()) }),
        Step::now(AgentEvent::Commands {
            commands: vec![
                SlashCommand::new("compact", "Compacta la conversación para liberar contexto", CommandOrigin::Builtin),
                SlashCommand {
                    source: agents_driver::CommandSource::Project,
                    ..SlashCommand::new("review", "Revisa los cambios de la rama", CommandOrigin::Custom)
                },
                SlashCommand {
                    source: agents_driver::CommandSource::User,
                    hint: Some("[archivo]".into()),
                    ..SlashCommand::new("pdf", "Lee y resume archivos PDF", CommandOrigin::Skill)
                },
                SlashCommand {
                    source: agents_driver::CommandSource::Plugin("staging-kit".into()),
                    ..SlashCommand::new("staging-kit:deploy", "Publica a staging", CommandOrigin::Plugin)
                },
            ],
            terminal_only: vec!["doctor".into()],
        }),
        Step::now(AgentEvent::McpServers {
            servers: vec![
                McpServerInfo { name: "github".into(), status: "connected".into(), tools: vec!["issues".into(), "pulls".into(), "search".into()], error: None },
                McpServerInfo { name: "postgres".into(), status: "failed".into(), tools: vec![], error: Some("connection refused".into()) },
                McpServerInfo { name: "figma".into(), status: "needs-auth".into(), tools: vec![], error: None },
            ],
        }),
        Step::now(AgentEvent::Context(ContextReport {
            used: 84_000,
            max: 1_000_000,
            categories: vec![
                ("Messages".into(), 52_000),
                ("System prompt".into(), 14_000),
                ("MCP tools".into(), 9_500),
                ("Memory files".into(), 4_200),
            ],
        })),
        Step::now(AgentEvent::Status(AgentStatus::Working)),
        Step::after(d(500), AgentEvent::Thinking { text: "El usuario quiere comentarios anidados. Primero miro el lexer y cómo se cierran hoy los comentarios.".into(), delta: false }),
        Step::after(d(400), call("t1", ToolKind::Other("LS".into()), "crates/parser", json!({"path": "crates/parser"}))),
        Step::after(d(200), result("t1", true, "src/  tests/  Cargo.toml")),
        Step::after(d(300), call("t2", ToolKind::Search, "fn skip_comment", json!({"pattern": "fn skip_comment"}))),
        Step::after(d(200), result("t2", true, "crates/parser/src/lexer.rs:88")),
        Step::after(d(300), call("t3", ToolKind::Search, "UnterminatedComment", json!({"pattern": "UnterminatedComment"}))),
        Step::after(d(200), result("t3", true, "2 coincidencias")),
        Step::after(d(300), call("t4", ToolKind::Read, "crates/parser/src/lexer.rs", json!({"file_path": "crates/parser/src/lexer.rs"}))),
        Step::after(d(200), result("t4", true, "212 líneas")),
        Step::after(d(300), plan(0, false)),
    ];
    s.extend(deltas(TEXT_1, 14, d(22)));
    s.extend([
        Step::after(d(300), plan(2, true)),
        Step::after(d(300), call("t5", ToolKind::Edit, "crates/parser/src/lexer.rs", json!({
            "file_path": "crates/parser/src/lexer.rs",
            "old_string": "fn skip_comment(&mut self) {\n    while self.bump() != '*' || self.peek() != '/' {}\n}",
            "new_string": "fn skip_comment(&mut self) {\n    let mut depth = 1;\n    while depth > 0 {\n        match (self.bump(), self.peek()) {\n            ('/', '*') => depth += 1,\n            ('*', '/') => depth -= 1,\n            _ => {}\n        }\n    }\n}"
        }))),
        Step::after(d(300), result("t5", true, "ok")),
        Step::after(d(300), call("t6", ToolKind::Command, "cargo test -p parser", json!({"command": "cargo test -p parser"}))),
        Step::after(d(1400), result("t6", true, "running 14 tests\ntest lexer::line_comments ... ok\ntest lexer::block_comments ... ok\ntest lexer::nested_comments ... ok\ntest lexer::unterminated_comment ... ok\n...\ntest result: ok. 14 passed; 0 failed")),
    ]);
    if stop_at_approval {
        s.extend([
            Step::after(
                d(300),
                AgentEvent::ApprovalRequest {
                    id: "req-1".into(),
                    tool: "Bash".into(),
                    detail: "cargo clippy -p parser -- -D warnings".into(),
                },
            ),
            Step::after(d(50), AgentEvent::Status(AgentStatus::WaitingForInput)),
        ]);
        return s;
    }
    s.extend(finish(pace));
    s
}

/// The tail of the session: plan 4/4, closing text, usage, Done.
/// The agents the limit card offers in the demo (the app finds the real ones).
fn demo_alternatives() -> Vec<chat_core::limit::Alternative> {
    vec![
        chat_core::limit::Alternative {
            agent: AgentKind::Codex,
            model: None,
            used_percent: Some(12.0),
        },
        chat_core::limit::Alternative {
            agent: AgentKind::OpenCode,
            model: Some("DeepSeek Flash".into()),
            used_percent: None,
        },
    ]
}

fn finish(pace: u64) -> Vec<Step> {
    let d = |ms: u64| ms * pace;
    let mut s = vec![
        Step::after(d(200), AgentEvent::Status(AgentStatus::Working)),
        Step::after(d(200), plan(3, true)),
    ];
    s.extend(deltas(TEXT_2, 16, d(22)));
    s.extend([
        Step::after(d(200), plan(4, false)),
        Step::after(
            d(100),
            AgentEvent::Usage {
                input: 58_000,
                output: 2_100,
                cache_create: 0,
                cache_read: 20_000,
                cost_usd: Some(0.12),
                context_window: Some(CTX_WINDOW.load(Ordering::Relaxed)),
            },
        ),
        Step::after(d(100), AgentEvent::Status(AgentStatus::Done)),
    ]);
    s
}

/// A cargo-like output of about `bytes` bytes, different for every `(turn, n)`.
fn big_output(turn: usize, n: usize, bytes: usize) -> String {
    let mut out = String::with_capacity(bytes + 160);
    let mut k = 0usize;
    while out.len() < bytes {
        out.push_str(&format!(
            "   Compiling dep-{turn}-{n}-{k} v0.{}.{} (C:\\work\\project\\crates\\dep-{k})  warning: unused variable `x{k}`\n",
            k % 9,
            k % 31
        ));
        k += 1;
    }
    out
}

/// One synthetic turn of the long thread (9 rows): thinking, explored group, Markdown with a code
/// block, two commands with big outputs, an edit, closing text and usage.
fn long_turn(i: usize, out_bytes: usize) -> Vec<Step> {
    let mut s = Vec::new();
    if i == 0 {
        s.push(Step::now(AgentEvent::SessionStarted {
            session_id: "long".into(),
            model: Some(MODEL.into()),
        }));
    }
    s.push(Step::now(AgentEvent::Status(AgentStatus::Working)));
    s.push(Step::now(AgentEvent::Thinking {
        text: format!(
            "Paso {i}: reviso el módulo {i} y compruebo cómo interactúa con el resto del parser. "
        )
        .repeat(12),
        delta: false,
    }));
    for k in 0..3 {
        let id = format!("e{i}-{k}");
        s.push(Step::now(call(
            &id,
            ToolKind::Read,
            &format!("crates/mod{i}/src/f{k}.rs"),
            json!({"file_path": format!("crates/mod{i}/src/f{k}.rs")}),
        )));
        s.push(Step::now(result(&id, true, "212 líneas")));
    }
    s.push(Step::now(AgentEvent::Text {
        text: format!(
            "## Módulo {i}\n\nEl problema está en `skip_comment`: cierra el comentario en el primer `*/`. **Cambio** propuesto:\n\n```rust\nfn skip_comment_{i}(&mut self) {{\n    let mut depth = 1;\n    while depth > 0 {{\n        match (self.bump(), self.peek()) {{\n            ('/', '*') => depth += 1,\n            ('*', '/') => depth -= 1,\n            _ => {{}}\n        }}\n    }}\n}}\n```\n\n- primero contar la profundidad\n- luego añadir tests\n- por último ejecutar `cargo test`\n\nVer [la documentación](https://example.com/{i}) para más detalles.\n"
        ),
        delta: false,
    }));
    for n in 0..2 {
        let id = format!("c{i}-{n}");
        let cmd = format!("cargo test -p mod{i} -- --nocapture {n}");
        s.push(Step::now(call(
            &id,
            ToolKind::Command,
            &cmd,
            json!({"command": cmd}),
        )));
        s.push(Step::now(result(&id, true, &big_output(i, n, out_bytes))));
    }
    let id = format!("w{i}");
    s.push(Step::now(call(&id, ToolKind::Edit, &format!("crates/mod{i}/src/lexer.rs"), json!({
        "file_path": format!("crates/mod{i}/src/lexer.rs"),
        "old_string": "fn skip_comment(&mut self) {\n    while self.bump() != '*' || self.peek() != '/' {}\n}",
        "new_string": "fn skip_comment(&mut self) {\n    let mut depth = 1;\n    while depth > 0 {\n        self.bump();\n    }\n}"
    }))));
    s.push(Step::now(result(&id, true, "ok")));
    s.push(Step::now(AgentEvent::Text {
        text: format!("Listo con el módulo {i}: los tests pasan."),
        delta: false,
    }));
    s.push(Step::now(AgentEvent::Usage {
        input: 58_000,
        output: 2_100,
        cache_create: 0,
        cache_read: 20_000,
        cost_usd: Some(0.12),
        context_window: Some(CTX_WINDOW.load(Ordering::Relaxed)),
    }));
    s.push(Step::now(AgentEvent::Status(AgentStatus::Done)));
    s
}

/// What the fake agent answers, by the prompt it receives.
fn script(
    pace: u64,
    stop_at_approval: bool,
    out_bytes: usize,
) -> impl Fn(usize, &str) -> Vec<Step> + Send + Sync + 'static {
    move |_, prompt| {
        if let Some(i) = prompt
            .strip_prefix("[long ")
            .and_then(|r| r.split(']').next())
            .and_then(|n| n.parse::<usize>().ok())
        {
            long_turn(i, out_bytes)
        } else if prompt.starts_with("[limit]") {
            // The weekly window is full: the CLI says so, then the turn fails with the reset time.
            let reset = store::now_ms() / 1000 + 29 * 3600; // 1 d 5 h from now
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "Empiezo con la migración de las pestañas: primero la barra de título…"
                        .into(),
                    delta: true,
                }),
                Step::now(AgentEvent::RateLimits {
                    windows: vec![
                        agents_driver::RateWindow {
                            name: "five_hour".into(),
                            used_percent: 38.0,
                            window_mins: Some(300),
                            resets_at: Some(store::now_ms() / 1000 + 2 * 3600),
                        },
                        agents_driver::RateWindow {
                            name: "seven_day".into(),
                            used_percent: 100.0,
                            window_mins: Some(10_080),
                            resets_at: Some(reset),
                        },
                    ],
                }),
                Step::now(AgentEvent::Status(AgentStatus::Error(format!(
                    "Claude AI usage limit reached|{reset}"
                )))),
            ]
        } else if prompt.starts_with("[near]") {
            // The weekly window is at 93 %: the composer chip, no card (the turn still ends).
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::RateLimits {
                    windows: vec![
                        agents_driver::RateWindow {
                            name: "five_hour".into(),
                            used_percent: 41.0,
                            window_mins: Some(300),
                            resets_at: Some(store::now_ms() / 1000 + 2 * 3600),
                        },
                        agents_driver::RateWindow {
                            name: "seven_day".into(),
                            used_percent: 93.0,
                            window_mins: Some(10_080),
                            resets_at: Some(store::now_ms() / 1000 + 29 * 3600),
                        },
                    ],
                }),
                Step::now(AgentEvent::Text {
                    text: "Revisado: la sesión caduca por inactividad y el token se renueva en cada turno.".into(),
                    delta: true,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        } else if prompt.starts_with("[working]") {
            vec![
                Step::now(AgentEvent::SessionStarted {
                    session_id: "w".into(),
                    model: Some(MODEL.into()),
                }),
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "Estoy migrando las pestañas…".into(),
                    delta: true,
                }),
            ]
        } else if prompt.starts_with("[waiting]") {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::ApprovalRequest {
                    id: "w1".into(),
                    tool: "Bash".into(),
                    detail: "git push origin main".into(),
                }),
                Step::now(AgentEvent::Status(AgentStatus::WaitingForInput)),
            ]
        } else if prompt.starts_with("[quick]") {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "Hecho.".into(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        } else if prompt.starts_with("Refactoriza") {
            session(pace, stop_at_approval)
        } else {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::after(
                    pace * 400,
                    AgentEvent::Text {
                        text: "Entendido. Esto es una respuesta de la demo (sin modelo real)."
                            .into(),
                        delta: false,
                    },
                ),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        }
    }
}

struct Seed {
    title: &'static str,
    project: &'static str,
    agent: AgentKind,
    model: Option<&'static str>,
    kind: &'static str,
    age_min: i64,
}

fn seeds() -> Vec<Seed> {
    let s = |title, project, agent: AgentKind, model, kind, age_min| Seed {
        title,
        project,
        agent,
        model,
        kind,
        age_min,
    };
    vec![
        s(
            "Migrar pestañas a la sidebar",
            "selachi",
            AgentKind::ClaudeCode,
            Some("claude-opus-5-5"),
            "[working]",
            0,
        ),
        s(
            "Revisar el workflow de release",
            "selachi",
            AgentKind::Codex,
            Some("gpt-5-codex"),
            "[waiting]",
            0,
        ),
        s(
            "Corregir el scroll del visor",
            "melon-mind",
            AgentKind::ClaudeCode,
            Some("claude-sonnet-5"),
            "[quick]",
            49,
        ),
        s(
            "Añadir pruebas a tasks_svc",
            "selachi",
            AgentKind::ClaudeCode,
            Some("claude-opus-5-5"),
            "[quick]",
            120,
        ),
        s(
            "Explicar el módulo de OSC 133",
            "selachi",
            AgentKind::OpenCode,
            None,
            "[quick]",
            300,
        ),
        s(
            "Dockerizar el sitio",
            "stepbro-website",
            AgentKind::ClaudeCode,
            Some("claude-sonnet-5"),
            "[quick]",
            60 * 26,
        ),
        s(
            "Bump de dependencias",
            "stepbro-website",
            AgentKind::Codex,
            Some("gpt-5-codex"),
            "[quick]",
            60 * 50,
        ),
        s(
            "Migración de la base de datos",
            "melon-mind",
            AgentKind::ClaudeCode,
            Some("claude-haiku-4-5"),
            "[quick]",
            60 * 24 * 3,
        ),
    ]
}

fn make_project(root: &Path, name: &str) -> PathBuf {
    let p = root.join(name);
    let _ = std::fs::create_dir_all(p.join("src"));
    let _ = std::fs::write(p.join("src").join("main.rs"), "fn main() {}\n");
    let _ = std::fs::write(p.join("README.md"), "# demo\n");
    let _ = std::fs::write(p.join("Cargo.toml"), "[package]\nname = \"demo\"\n");
    // The paths the scripted assistant mentions, so they exist and paint as links.
    let _ = std::fs::create_dir_all(p.join("crates").join("parser").join("src"));
    let _ = std::fs::create_dir_all(p.join("tests"));
    let _ = std::fs::write(
        p.join("crates").join("parser").join("src").join("lexer.rs"),
        "fn skip_comment() {}\n",
    );
    let _ = std::fs::write(
        p.join("tests").join("nested.rs"),
        "// nested comment test\n",
    );
    p
}

/// The model list OpenCode prints (`opencode models --verbose`) for a picker screenshot: two
/// providers, names and prices as the CLI gives them.
fn opencode_models_many() -> Vec<agents_driver::ModelInfo> {
    let free = [
        ("opencode/big-pickle", "Big Pickle", 200_000u64),
        (
            "opencode/deepseek-v4.1-flash-free",
            "DeepSeek V4.1 Flash Free",
            1_048_576,
        ),
        ("opencode/flint-40b-free", "Flint 40B Free", 131_072),
        ("opencode/hy4-flash-free", "HY4 Flash Free", 262_144),
        ("opencode/iceman-free", "Iceman Free", 200_000),
        (
            "opencode/mimo-v2.6-flash-free",
            "MiMo V2.6 Flash Free",
            1_048_576,
        ),
        (
            "opencode/nemotron-3.5-lightning-free",
            "Nemotron 3.5 Lightning Free",
            1_048_576,
        ),
        (
            "opencode/nemotron-3.5-super-vl-free",
            "Nemotron 3.5 Super VL Free",
            262_144,
        ),
        (
            "opencode/seaglass-alpha-free",
            "Seaglass Alpha Free",
            131_072,
        ),
        (
            "opencode/subq-savant-1.4-free",
            "Subq Savant 1.4 Free",
            200_000,
        ),
        (
            "opencode/tidepool-alpha-free",
            "Tidepool Alpha Free",
            200_000,
        ),
    ];
    let paid = [
        (
            "opencode-go/beam-contributor",
            "Beam Contributor",
            1_048_576u64,
            None,
        ),
        (
            "opencode-go/claude-haiku-5-5",
            "Claude Haiku 5.5",
            200_000,
            Some("$0.10 / $0.50 por M"),
        ),
        (
            "opencode-go/deepseek-v4-pro",
            "DeepSeek V4 Pro",
            1_048_576,
            Some("$0.66 / $1.98 por M"),
        ),
        (
            "opencode-go/deepseek-v4.1-flash",
            "DeepSeek V4.1 Flash",
            1_048_576,
            Some("$0.15 / $0.60 por M"),
        ),
        (
            "opencode-go/gemini-4-argon",
            "Gemini 4 Argon",
            1_048_576,
            None,
        ),
        (
            "opencode-go/glm-5.3",
            "GLM 5.3",
            200_000,
            Some("$0.60 / $2.20 por M"),
        ),
        (
            "opencode-go/glm-5.4",
            "GLM 5.4",
            200_000,
            Some("$0.70 / $2.40 por M"),
        ),
        ("opencode-go/gpt-5.6-luna", "GPT 5.6 Luna", 400_000, None),
        ("opencode-go/kimi-k3", "Kimi K3", 262_144, None),
        ("opencode-go/minimax-m3", "MiniMax M3", 1_000_000, None),
        ("opencode-go/qwen3.8-max", "Qwen 3.8 Max", 262_144, None),
        ("opencode-go/step-5", "Step 5", 131_072, None),
    ];
    let detail = |context, free, price: Option<&str>, beta| agents_driver::ModelDetail {
        context: Some(context),
        free,
        price: price.map(str::to_string),
        beta,
    };
    free.iter()
        .map(|(id, name, ctx)| (id, name, *ctx, true, None, false))
        .chain(paid.iter().map(|(id, name, ctx, price)| {
            (id, name, *ctx, false, *price, *id == "opencode-go/step-5")
        }))
        .map(
            |(id, name, ctx, free, price, beta)| agents_driver::ModelInfo {
                id: id.to_string(),
                label: name.to_string(),
                efforts: Vec::new(),
                default_effort: None,
                detail: detail(ctx, free, price, beta),
            },
        )
        .collect()
}

fn arg_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

struct Host {
    theme: Theme,
    tab: TabHandle,
    list: Option<Entity<ThreadListView>>,
    /// Right panel width reserved next to the chat (0 = none), to reproduce a narrow chat zone.
    side_panel: f32,
    log: String,
    project: PathBuf,
}

impl Render for Host {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let info = self.tab.info(cx);
        let titlebar = div()
            .h(px(40.0))
            .flex_none()
            .px(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(Logo::new(t.mode).size(22.0))
            .child({
                let mut p = Pill::new("tab", &t)
                    .active(true)
                    .label(info.title.to_string());
                p = match &info.icon {
                    panel_api::TabIcon::Brand(name) => {
                        p.brand(ui_kit::AgentMark::from_name(name).path())
                    }
                    panel_api::TabIcon::Kind(i) => p.icon(*i),
                };
                p
            })
            .child(Pill::new("tab2", &t).icon(Icon::Terminal).label("terminal"));
        let sidebar = self.list.clone().map(|l| {
            div()
                .w(px(300.0))
                .h_full()
                .flex_none()
                .rounded(px(16.0))
                .bg(c.surface_1)
                .overflow_hidden()
                .child(l)
        });
        let main = Card::new(&t)
            .tone(CardTone::Base, &t)
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(self.tab.content(cx));
        let side = (self.side_panel > 0.0).then(|| {
            div()
                .w(px(self.side_panel))
                .h_full()
                .flex_none()
                .min_w_0()
                .rounded(px(16.0))
                .bg(c.surface_1)
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child("Panel lateral"),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .child("Contenido del panel derecho que deja al chat una zona más estrecha que la ventana."),
                )
        });
        let status = div()
            .h(px(28.0))
            .flex_none()
            .px(px(16.0))
            .flex()
            .items_center()
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .child(self.log.clone());
        div()
            .size_full()
            .bg(c.bg)
            .text_color(c.text)
            .font_family(ty.ui_family)
            .flex()
            .flex_col()
            .child(titlebar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(px(8.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .children(sidebar)
                    .child(main)
                    .children(side),
            )
            .child(status)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |n: &str| args.iter().any(|a| a == n);
    let mode = if flag("light") {
        Mode::Light
    } else {
        Mode::Dark
    };
    let scene = arg_value(&args, "--scene").unwrap_or("thread").to_owned();
    let (w, h) = arg_value(&args, "--size")
        .and_then(|s| s.split_once('x'))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .unwrap_or((1280.0f32, 800.0f32));
    let sidebar = !flag("--no-sidebar") && !matches!(scene.as_str(), "empty" | "failed");
    let side_panel: f32 = arg_value(&args, "--side-panel")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    let side_panel_late = flag("--side-panel-late");
    let queue_hover = flag("--queue-hover");
    let compact = arg_value(&args, "--width-class") == Some("compact");
    let popup: Option<String> = arg_value(&args, "--popup").map(str::to_string);
    let skills: usize = arg_value(&args, "--skills")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // `--sections N`: the `/` palette with Comandos + N skills + MCP (headers and origin tags).
    let sections: usize = arg_value(&args, "--sections")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // `--drop`: show the "Soltar para mencionar" highlight without a real drag.
    let drop_hint = flag("--drop");
    // `--skill-dialog`: open the "Agregar skill" dialog (no clicks needed).
    let skill_dialog = flag("--skill-dialog");
    let select: Option<String> = arg_value(&args, "--select").map(str::to_string);
    let static_list = flag("--static-list");
    let long_rows: usize = arg_value(&args, "--long")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let out_bytes: usize = arg_value(&args, "--out-bytes")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50_000);
    let scroll_through = flag("--scroll-through");
    let expand_all = flag("--expand-all");
    if let Some(w) = arg_value(&args, "--ctx-window").and_then(|v| v.parse::<u64>().ok()) {
        CTX_WINDOW.store(w, Ordering::Relaxed);
    }
    let no_auto_compact = flag("--no-auto-compact");
    // `--models-many`: the OpenCode picker gets a long list; `--agent opencode`: a new chat starts on it.
    let models_many = flag("--models-many");
    let demo_agent_opencode = arg_value(&args, "--agent") == Some("opencode");
    // The text to type (a file: spaces and line breaks survive; a long paste is just a big file).
    let secret_warning = flag("--secret-warning");
    let compose: Option<String> = arg_value(&args, "--compose-file")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .or_else(|| {
            secret_warning.then(|| {
                // AWS's published example key: a fake value that only matches the rule's shape.
                "configura aws_access_key_id = AKIAIOSFODNN7EXAMPLE".to_string()
            })
        });
    let images: usize = arg_value(&args, "--images")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let open_viewer = flag("--open-viewer");
    let open_export = flag("--open-export");
    let pin_one = flag("--pinned");
    let archive_one = flag("--archived");

    let tmp = std::env::temp_dir().join(format!("selachi-chat-demo-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let projects: Vec<PathBuf> = ["selachi", "melon-mind", "stepbro-website"]
        .iter()
        .map(|n| make_project(&tmp, n))
        .collect();

    let pace = if scene == "streaming" || scene == "queue" {
        1
    } else {
        0
    };
    let stop_at_approval = scene == "approval";
    let factory = FakeFactory::new(script(pace, stop_at_approval, out_bytes));
    *factory.on_approve.lock().unwrap_or_else(|p| p.into_inner()) = {
        let mut v = vec![Step::now(AgentEvent::Status(AgentStatus::Working))];
        v.extend(finish(1));
        v
    };
    let store = ChatStore::builder()
        .path(tmp.join("chat.db"))
        .factory(Arc::new(FactoryHandle(factory)))
        .open()
        .expect("open chat store");

    // The main thread of the scene: the scripted session.
    let main_project = projects[0].clone();
    let mut main_id: Option<ThreadId> = None;
    if matches!(
        scene.as_str(),
        "thread" | "approval" | "streaming" | "list" | "queue" | "limit" | "near"
    ) {
        let mut spec = ThreadSpec::new(&main_project, AgentKind::ClaudeCode);
        spec.model = Some(MODEL.into());
        spec.permission = PermissionMode::AcceptEdits;
        let rec = store.create_thread(spec).expect("create thread");
        let rt = store.open(rec.id).expect("open thread");
        if long_rows > 0 {
            // 9 rows per turn; each turn waits for its answer before the next one starts.
            let turns = long_rows.div_ceil(9);
            for i in 0..turns {
                let _ = rt.send(format!("[long {i}] módulo {i}"), Vec::new());
                let want = 2 * (i + 1);
                rt.wait_for(Duration::from_secs(60), |s| {
                    s.status == ThreadStatus::Done && s.messages.len() >= want
                });
            }
            eprintln!(
                "chat_demo: --long {long_rows}: {} messages",
                rt.with_state(|s| s.messages.len())
            );
        } else if scene != "streaming" && scene != "queue" {
            let prompt = if scene == "limit" {
                "[limit] Migra las pestañas a la barra nueva"
            } else if scene == "near" {
                "[near] Revisa el módulo de sesiones"
            } else {
                "Refactoriza el parser para que soporte comentarios anidados y añade tests"
            };
            let _ = rt.send(prompt, Vec::new());
            let want_status = if stop_at_approval {
                ThreadStatus::WaitingForInput
            } else if scene == "limit" {
                ThreadStatus::Error
            } else {
                ThreadStatus::Done
            };
            rt.wait_for(Duration::from_secs(20), |s| s.status == want_status);
        }
        main_id = Some(rec.id);
    }

    // The other threads of the list, one per state.
    if scene == "list" {
        let mut to_close = Vec::new();
        for seed in seeds() {
            let mut spec = ThreadSpec::new(
                projects
                    .iter()
                    .find(|p| p.ends_with(seed.project))
                    .cloned()
                    .unwrap_or_else(|| main_project.clone()),
                seed.agent.clone(),
            );
            spec.model = seed.model.map(str::to_string);
            spec.title = Some(seed.title.to_string());
            let rec = store.create_thread(spec).expect("create seed thread");
            let rt = store.open(rec.id).expect("open seed thread");
            let _ = rt.send(format!("{} {}", seed.kind, seed.title), Vec::new());
            let want = match seed.kind {
                "[working]" => ThreadStatus::Working,
                "[waiting]" => ThreadStatus::WaitingForInput,
                _ => ThreadStatus::Done,
            };
            rt.wait_for(Duration::from_secs(10), |s| s.status == want);
            if seed.kind == "[quick]" {
                to_close.push((rec.id, seed.age_min));
            }
        }
        // Age the finished threads (a closed runtime reads its row from the database).
        let db = tmp.join("chat.db");
        store.flush().ok();
        for (id, _) in &to_close {
            store.close_thread(*id);
        }
        store.flush().ok();
        if let Ok(conn) = rusqlite::Connection::open(&db) {
            let now = chat_core::now_ms();
            for (id, age) in &to_close {
                let _ = conn.execute(
                    "UPDATE threads SET updated = ?1 WHERE id = ?2",
                    rusqlite::params![now - age * 60_000, id.0],
                );
            }
        }
    }

    // Pin / archive seeds for the screenshots (`--pinned`, `--archived`).
    if pin_one || archive_one {
        if let Ok(list) = store.list_threads(&chat_core::ThreadFilter::default()) {
            if pin_one && let Some(first) = list.first() {
                store.pin_thread(first.id, true).ok();
            }
            if archive_one && let Some(last) = list.last() {
                store.archive_thread(last.id, true).ok();
            }
        }
        store.flush().ok();
    }

    // Synthetic 4K screenshots (real, big PNGs).
    let image_paths: Vec<PathBuf> = (0..images)
        .map(|i| {
            let path = tmp.join(format!("shot-{i}.png"));
            let img = image::RgbaImage::from_fn(3840, 2160, |x, y| {
                image::Rgba([(x ^ y) as u8, (x / 7 + i as u32) as u8, (y / 5) as u8, 255])
            });
            img.save(&path).expect("write png");
            path
        })
        .collect();

    Application::new().with_assets(ui_kit::Assets).run(move |cx: &mut App| {
        if let Err(e) = cx.text_system().add_fonts(theme::fonts::embedded()) {
            eprintln!("fonts: {e}");
        }
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        ui_chat::init(cx);
        let theme = Theme::for_mode(mode);
        let hub = ChatHub::create(store, theme, cx);
        hub.update(cx, |h, cx| {
            h.set_projects(projects.clone(), cx);
            h.set_default_project(Some(main_project.clone()));
            if models_many {
                h.set_models(&AgentKind::OpenCode, opencode_models_many(), cx);
            }
            if no_auto_compact {
                let mut cfg = std::collections::BTreeMap::new();
                cfg.insert("claude".to_string(), store::config::AutoCompact { enabled: false, at_percent: 75 });
                h.set_auto_compact(&cfg);
            }
        });
        let tab = hub.update(cx, |h, cx| match main_id {
            Some(id) => h.open_thread_tab(id, cx),
            None => h.new_thread_tab(Some(main_project.clone()), cx),
        });
        if let Some(id) = main_id {
            hub.update(cx, |h, cx| h.set_active_thread(Some(id), cx));
        }
        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        let streaming = scene == "streaming";
        let queue_scene = scene == "queue";
        let _ = cx.open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() }, move |window, cx| {
            let list = sidebar.then(|| {
                let hub = hub.clone();
                cx.new(|cx| ThreadListView::new(hub, theme, if compact { WidthClass::Compact } else { WidthClass::Regular }, cx))
            });
            let host = cx.new(|cx| {
                let _ = ThreadsPanelProvider::new(hub.clone());
                let side = if side_panel_late { 0.0 } else { side_panel };
                let host = Host { theme, tab: tab.clone(), list, side_panel: side, log: "Host: los eventos del chat se anotan aquí".into(), project: main_project.clone() };
                cx.subscribe(&hub.clone(), |this: &mut Host, hub, ev: &ChatEvent, cx| {
                    this.log = format!("Host recibe: {ev:?}");
                    match ev {
                        ChatEvent::OpenThread(id) => this.tab = hub.update(cx, |h, cx| h.open_thread_tab(*id, cx)),
                        ChatEvent::NewThread { project } => {
                            let p = project.clone().or_else(|| Some(this.project.clone()));
                            this.tab = hub.update(cx, |h, cx| h.new_thread_tab(p, cx));
                        }
                        // The host's job in the app: which agents can take over. Here, fixed answers.
                        ChatEvent::LimitReached { thread, hit } => {
                            let options = ui_chat::LimitOptions {
                                detected_ms: hit.detected_ms,
                                alternatives: demo_alternatives(),
                            };
                            hub.update(cx, |h, cx| h.set_limit_options(*thread, options, cx));
                        }
                        _ => {}
                    }
                    cx.notify();
                })
                .detach();
                host
            });
            if side_panel_late {
                // Open the side panel AFTER the composer already painted its text: the repro of the
                // stale wrap width (the field keeps wrapping at the old, wider chat zone).
                let host = host.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(1500)).await;
                        let _ = cx.update(|_, cx| {
                            host.update(cx, |h, cx| {
                                h.side_panel = side_panel;
                                cx.notify();
                            });
                        });
                    })
                    .detach();
            }
            if static_list {
                // Screenshots: the conversation as one scroll column (the virtualized `list`
                // paints on its own surface, which PrintWindow does not always capture).
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(250)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let view = t.read(cx).view().clone();
                                view.update(cx, |v, cx| v.debug_static_rows(true, cx));
                            }
                        });
                    })
                    .detach();
            }
            if let Some(spec) = select.clone() {
                // `--select` forces a selection (and, with `menu`, the copy menu) after the first
                // frame, without any pointer input.
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(700)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let view = t.read(cx).view().clone();
                                view.update(cx, |v, cx| v.debug_select((0, 20), (4, 12), spec == "menu", cx));
                            }
                        });
                    })
                    .detach();
            }
            if scroll_through || expand_all || !image_paths.is_empty() {
                // Memory bench: attach the images, expand every row, paint every row once.
                let tab = tab.clone();
                let image_paths = image_paths.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(800)).await;
                        let view = cx
                            .update(|_, cx| tab.downcast::<ui_chat::ChatTab>().map(|t| t.read(cx).view().clone()))
                            .ok()
                            .flatten();
                        let Some(view) = view else { return };
                        if !image_paths.is_empty() {
                            let _ = cx.update(|_, cx| view.update(cx, |v, cx| v.debug_attach(image_paths.clone(), cx)));
                        }
                        if expand_all {
                            let _ = cx.update(|_, cx| view.update(cx, |v, cx| v.debug_expand_all(cx)));
                        }
                        if scroll_through {
                            let mut ix = 0usize;
                            loop {
                                cx.background_executor().timer(Duration::from_millis(15)).await;
                                let more = cx
                                    .update(|_, cx| view.update(cx, |v, cx| v.debug_reveal(ix, cx)))
                                    .unwrap_or(false);
                                if !more {
                                    break;
                                }
                                ix += 2;
                            }
                            let groups = cx.update(|_, cx| view.read(cx).selection_group_count()).unwrap_or(0);
                            eprintln!("chat_demo: scrolled through {ix} rows; {groups} selection groups alive");
                        }
                    })
                    .detach();
            }
            if let Some(name) = popup.clone() {
                // Open a composer menu after the first frame (`--popup model|effort|permission|agent`).
                let tab = tab.clone();
                let demo_project = main_project.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(500)).await;
                        let _ = cx.update(|window, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let view = t.read(cx).view().clone();
                                if demo_agent_opencode {
                                    let draft = ui_chat::DraftPrefill {
                                        project: Some(demo_project.clone()),
                                        agent: AgentKind::OpenCode,
                                        model: None,
                                        text: String::new(),
                                        attachments: Vec::new(),
                                    };
                                    view.update(cx, |v, cx| v.prefill_draft(draft, window, cx));
                                }
                                if name == "slash" && sections > 0 {
                                    let composer = view.read(cx).composer().clone();
                                    composer.update(cx, |c, cx| c.debug_slash_sections(sections, cx));
                                    let again = composer.clone();
                                    window.on_next_frame(move |_, cx| {
                                        again.update(cx, |c, cx| c.debug_reveal_slash(cx));
                                    });
                                } else if name == "slash" && skills > 0 {
                                    let composer = view.read(cx).composer().clone();
                                    composer.update(cx, |c, cx| c.debug_slash_many(skills, cx));
                                    // The list is created and revealed in one frame; the rows are
                                    // laid out after it, so reveal the highlighted one once more.
                                    let again = composer.clone();
                                    window.on_next_frame(move |_, cx| {
                                        again.update(cx, |c, cx| c.debug_reveal_slash(cx));
                                    });
                                } else {
                                    view.update(cx, |v, cx| v.open_composer_popup(&name, cx));
                                }
                            }
                        });
                    })
                    .detach();
            }
            if skill_dialog {
                // Open the "Agregar skill" dialog after the first frame.
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(600)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let composer = t.read(cx).view().read(cx).composer().clone();
                                composer.update(cx, |c, cx| c.debug_open_skill_dialog(cx));
                            }
                        });
                    })
                    .detach();
            }
            if drop_hint {
                // Show the internal drop-zone highlight without a real drag.
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(700)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let composer = t.read(cx).view().read(cx).composer().clone();
                                composer.update(cx, |c, cx| c.debug_show_drop_hint(cx));
                            }
                        });
                    })
                    .detach();
            }
            if let Some(text) = compose.clone() {
                // Prefill the composer after the first frame (the advice hints show up).
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(900)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let view = t.read(cx).view().clone();
                                view.update(cx, |v, cx| {
                                    v.debug_compose(&text, cx);
                                    if secret_warning {
                                        let composer = v.composer().clone();
                                        composer.update(cx, |c, cx| c.submit(cx));
                                    }
                                });
                            }
                        });
                    })
                    .detach();
            }
            if streaming {
                // Type the prompt and send it, as a user would.
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(600)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let view = t.read(cx).view().clone();
                                view.update(cx, |v, cx| {
                                    v.send("Refactoriza el parser para que soporte comentarios anidados y añade tests".into(), Vec::new(), cx);
                                });
                            }
                        });
                    })
                    .detach();
            }
            if queue_scene {
                // Start one turn and send two more while it runs: they wait in the queue.
                let tab = tab.clone();
                let hover_first = queue_hover;
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(600)).await;
                        let view = cx
                            .update(|_, cx| tab.downcast::<ui_chat::ChatTab>().map(|t| t.read(cx).view().clone()))
                            .ok()
                            .flatten();
                        let Some(view) = view else { return };
                        let _ = cx.update(|_, cx| {
                            view.update(cx, |v, cx| {
                                v.send("Refactoriza el parser para que soporte comentarios anidados".into(), Vec::new(), cx);
                            })
                        });
                        cx.background_executor().timer(Duration::from_millis(350)).await;
                        let _ = cx.update(|_, cx| {
                            view.update(cx, |v, cx| {
                                v.send("Añade tests de comentarios anidados".into(), Vec::new(), cx);
                                v.send("Actualiza el CHANGELOG".into(), Vec::new(), cx);
                            })
                        });
                        if hover_first {
                            cx.background_executor().timer(Duration::from_millis(250)).await;
                            let _ = cx.update(|_, cx| {
                                view.update(cx, |v, cx| v.debug_hover_first_queue(cx));
                            });
                        }
                    })
                    .detach();
            }
            if open_viewer {
                // Open the image viewer on the first attached 4K screenshot.
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(1500)).await;
                        let _ = cx.update(|window, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let view = t.read(cx).view().clone();
                                view.update(cx, |v, cx| v.debug_open_viewer(0, window, cx));
                            }
                        });
                    })
                    .detach();
            }
            if open_export {
                // Open the thread's "Exportar" menu.
                let tab = tab.clone();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(900)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(t) = tab.downcast::<ui_chat::ChatTab>() {
                                let view = t.read(cx).view().clone();
                                view.update(cx, |v, cx| v.debug_open_export(cx));
                            }
                        });
                    })
                    .detach();
            }
            host
        });
        cx.activate(true);
    });
}
