//! Reading a conversation out: a readable Markdown transcript, a handoff pack for another agent
//! or person, and a versioned JSON document that can be imported back.
//!
//! Everything that leaves this module goes through the same redactor `chat.db` uses
//! (`store::redact`), and the Markdown outputs show the user's home directory as `~`. The pack
//! reuses [`crate::handoff`] for its summary instead of duplicating that logic.

use std::path::PathBuf;

use agents_driver::{AgentKind, PermissionMode};
use serde::{Deserialize, Serialize};

use crate::error::{ChatError, Result};
use crate::handoff::{build_handoff, files_touched, last_user_goal, HandoffInput};
use crate::model::{
    agent_from_db, agent_label, agent_to_db, permission_from_db, permission_to_db, Role,
    ThreadRecord, UNTITLED,
};
use crate::state::{
    redact_text, redacted_block, truncate_chars, Block, CheckpointRef, Message, MessageCost,
    MessageUsage, Plan, PlanItem, ToolRun, ToolStatus,
};

/// Value of the `format` field of [`export_json`].
pub const JSON_FORMAT: &str = "selachi-chat/1";

/// Longest assistant answer shown in the header of the handoff pack.
pub const MAX_LAST_ANSWER_CHARS: usize = 4000;
/// Messages kept in the transcript at the end of the handoff pack.
pub const PACK_TRANSCRIPT_MESSAGES: usize = 10;
/// Longest transcript at the end of the handoff pack.
pub const PACK_TRANSCRIPT_CHARS: usize = 6000;

/// What the exporters need: the thread metadata and its folded conversation.
pub struct Conversation<'a> {
    pub record: &'a ThreadRecord,
    pub messages: &'a [Message],
    pub plan: Option<&'a Plan>,
}

impl<'a> Conversation<'a> {
    pub fn new(record: &'a ThreadRecord, messages: &'a [Message], plan: Option<&'a Plan>) -> Self {
        Self {
            record,
            messages,
            plan,
        }
    }
}

// ---------------------------------------------------------------------------
// Markdown
// ---------------------------------------------------------------------------

/// Readable transcript: title, agent/model, date, every message with its author, one line per
/// tool block and attachments as paths.
pub fn export_markdown(c: &Conversation<'_>) -> String {
    let rec = c.record;
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", rec.display_title()));
    out.push_str(&format!("- **Agente:** {}\n", agent_label(&rec.agent)));
    if let Some(model) = rec.model.as_deref().filter(|m| !m.is_empty()) {
        out.push_str(&format!("- **Modelo:** {model}\n"));
    }
    out.push_str(&format!("- **Fecha:** {}\n", fmt_ms(rec.created_ms)));
    out.push_str(&format!(
        "- **Proyecto:** {}\n",
        tilde(&rec.project_root.to_string_lossy())
    ));
    out.push_str("\n---\n");
    render_messages(c, None, &mut out);
    // Trailing whitespace is noise in a pasted document.
    finish(out.trim_end())
}

fn render_messages(c: &Conversation<'_>, limit: Option<usize>, out: &mut String) {
    let msgs = tail(c.messages, limit);
    for m in msgs {
        if m.blocks.is_empty() && m.attachments.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "\n### {} · {}\n\n",
            role_label(m.role),
            fmt_ms(m.created_ms)
        ));
        render_blocks(m, out);
        if !m.attachments.is_empty() {
            out.push_str("\n**Adjuntos:**\n");
            for p in &m.attachments {
                out.push_str(&format!("- {}\n", tilde(&p.to_string_lossy())));
            }
        }
    }
}

fn render_blocks(m: &Message, out: &mut String) {
    for b in &m.blocks {
        match b {
            Block::Text { text } => {
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                out.push_str(text);
                out.push_str("\n\n");
            }
            Block::Thinking(_) => {}
            Block::Explored(g) => {
                out.push_str(&format!("- {}\n", explore_line(g)));
            }
            Block::Command(r) => {
                out.push_str(&format!("- {}\n", tool_line("comando", r)));
            }
            Block::Tool(r) => {
                out.push_str(&format!("- {}\n", tool_line(kind_label(r), r)));
            }
            Block::Approval(a) => {
                out.push_str(&format!(
                    "- Aprobación `{}`: {} [{}]\n",
                    a.tool,
                    first_line(&a.detail, 160),
                    approval_label(a.state)
                ));
            }
        }
    }
}

fn explore_line(g: &crate::state::ExploreGroup) -> String {
    let c = g.counts();
    let mut parts = Vec::new();
    if c.lists > 0 {
        parts.push(format!("{} listado(s)", c.lists));
    }
    if c.searches > 0 {
        parts.push(format!("{} búsqueda(s)", c.searches));
    }
    if c.files > 0 {
        parts.push(format!("{} archivo(s)", c.files));
    }
    format!("Explorado: {}", parts.join(", "))
}

fn tool_line(kind: &str, r: &ToolRun) -> String {
    let mut s = format!(
        "{kind} `{}` · {}",
        first_line(&r.title, 120),
        status_label(r.status)
    );
    if let Some(summary) = r.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        s.push_str(&format!(" — {}", first_line(summary, 120)));
    }
    s
}

fn kind_label(r: &ToolRun) -> &'static str {
    match r.class {
        crate::state::ToolClass::List => "listar",
        crate::state::ToolClass::Search => "buscar",
        crate::state::ToolClass::File => "leer",
        crate::state::ToolClass::Edit => "editar",
        crate::state::ToolClass::Command => "comando",
        crate::state::ToolClass::Web => "web",
        crate::state::ToolClass::Task => "tarea",
        crate::state::ToolClass::Other => "herramienta",
    }
}

fn status_label(s: ToolStatus) -> &'static str {
    match s {
        ToolStatus::Running => "en curso",
        ToolStatus::Ok => "ok",
        ToolStatus::Failed => "falló",
        ToolStatus::Cancelled => "cancelado",
    }
}

fn approval_label(s: crate::state::ApprovalState) -> &'static str {
    use crate::state::ApprovalState as A;
    match s {
        A::Pending => "pendiente",
        A::Allowed => "permitida",
        A::Denied => "denegada",
        A::AlwaysAllowed => "permitida siempre",
        A::Expired => "caducada",
    }
}

fn role_label(r: Role) -> &'static str {
    match r {
        Role::User => "Usuario",
        Role::Assistant => "Asistente",
        Role::System => "Sistema",
    }
}

// ---------------------------------------------------------------------------
// Handoff pack
// ---------------------------------------------------------------------------

/// Markdown to paste into another agent (or hand to another person): header «Contexto de una
/// conversación previa», goal, summary, where it stopped, files, failed commands, the last
/// assistant answer and a trimmed transcript.
pub fn export_handoff_pack(c: &Conversation<'_>) -> String {
    let rec = c.record;
    let mut out = String::new();
    out.push_str("# Contexto de una conversación previa\n\n");
    out.push_str(
        "Documento generado por Selachi para continuar este trabajo en otro agente o con otra \
         persona. Revisa el estado real del repositorio (git status y git diff) antes de seguir.\n\n",
    );
    out.push_str(&format!("- **Título:** {}\n", rec.display_title()));
    out.push_str(&format!(
        "- **Agente anterior:** {}\n",
        agent_label(&rec.agent)
    ));
    if let Some(model) = rec.model.as_deref().filter(|m| !m.is_empty()) {
        out.push_str(&format!("- **Modelo:** {model}\n"));
    }
    out.push_str(&format!("- **Fecha:** {}\n", fmt_ms(rec.created_ms)));
    out.push_str(&format!(
        "- **Proyecto:** {}\n",
        tilde(&rec.project_root.to_string_lossy())
    ));

    out.push_str("\n## Objetivo\n\n");
    match last_user_goal(c.messages) {
        Some(goal) => {
            for line in truncate_chars(goal.trim(), 800).lines() {
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
        }
        None => out.push_str("(sin mensajes del usuario)\n"),
    }

    out.push_str("\n## Resumen\n\n");
    let summary = build_handoff(&HandoffInput {
        from: &rec.agent,
        to: &rec.agent,
        to_model: None,
        messages: c.messages,
        plan: c.plan,
    });
    match summary {
        Some(s) => {
            out.push_str(&s);
            out.push('\n');
        }
        None => out.push_str("(todavía no hay nada que resumir)\n"),
    }

    out.push_str("\n## En qué se quedó\n\n");
    let mut wrote_something = false;
    if let Some(plan) = c.plan {
        let open: Vec<_> = plan.open_items().collect();
        if !open.is_empty() {
            out.push_str("Tareas abiertas:\n");
            for item in open {
                out.push_str(&format!("- {}\n", item.text));
            }
            wrote_something = true;
        }
    }
    if let Some(last) = last_assistant(c.messages) {
        if wrote_something {
            out.push('\n');
        }
        out.push_str(&truncate_chars(last.trim(), 900));
        out.push('\n');
        wrote_something = true;
    }
    if !wrote_something {
        out.push_str("(el asistente no llegó a responder)\n");
    }

    out.push_str("\n## Archivos tocados\n\n");
    let files = files_touched(c.messages);
    if files.is_empty() {
        out.push_str("- ninguno todavía\n");
    } else {
        for f in &files {
            out.push_str(&format!("- `{}`\n", tilde(f)));
        }
    }

    out.push_str("\n## Comandos que fallaron\n\n");
    let failed: Vec<&ToolRun> = c
        .messages
        .iter()
        .flat_map(Message::tool_runs)
        .filter(|r| r.status == ToolStatus::Failed)
        .collect();
    if failed.is_empty() {
        out.push_str("- ninguno\n");
    } else {
        for r in failed {
            out.push_str(&format!("- `{}`", first_line(&r.title, 160)));
            if let Some(s) = r.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                out.push_str(&format!(" — {}", first_line(s, 160)));
            }
            out.push('\n');
        }
    }

    out.push_str("\n## Última respuesta del asistente\n\n");
    match last_assistant(c.messages) {
        Some(last) => {
            out.push_str(&truncate_chars(last.trim(), MAX_LAST_ANSWER_CHARS));
            out.push('\n');
        }
        None => out.push_str("(sin respuesta del asistente)\n"),
    }

    out.push_str("\n## Transcripción (recortada)\n");
    let mut transcript = String::new();
    render_messages(c, Some(PACK_TRANSCRIPT_MESSAGES), &mut transcript);
    out.push_str(&truncate_chars(
        transcript.trim_end(),
        PACK_TRANSCRIPT_CHARS,
    ));
    out.push('\n');

    finish(out.trim_end())
}

fn last_assistant(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .map(Message::plain_text)
        .filter(|t| !t.trim().is_empty())
}

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct JsonDoc {
    format: String,
    thread: JsonThread,
    #[serde(default)]
    messages: Vec<JsonMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan: Option<Plan>,
}

#[derive(Debug, Serialize, Deserialize)]
struct JsonThread {
    title: String,
    agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    permission: String,
    project_root: String,
    created_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct JsonMessage {
    seq: u32,
    role: String,
    created_ms: i64,
    #[serde(default)]
    blocks: Vec<Block>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage: Option<MessageUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost: Option<MessageCost>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<CheckpointRef>,
}

/// Versioned JSON (`selachi-chat/1`), redacted and with the full block structure so
/// [`import_json`] can rebuild the thread.
pub fn export_json(c: &Conversation<'_>) -> String {
    let rec = c.record;
    let doc = JsonDoc {
        format: JSON_FORMAT.into(),
        thread: JsonThread {
            title: redact_text(&rec.title),
            agent: agent_to_db(&rec.agent),
            model: rec.model.as_deref().map(redact_text),
            effort: rec.effort.as_deref().map(redact_text),
            permission: permission_to_db(rec.permission).into(),
            project_root: redact_text(&rec.project_root.to_string_lossy()),
            created_ms: rec.created_ms,
        },
        messages: c
            .messages
            .iter()
            .map(|m| JsonMessage {
                seq: m.seq,
                role: m.role.as_str().into(),
                created_ms: m.created_ms,
                blocks: m.blocks.iter().map(redacted_block).collect(),
                usage: m.usage,
                cost: m.cost,
                attachments: m
                    .attachments
                    .iter()
                    .map(|p| PathBuf::from(redact_text(&p.to_string_lossy())))
                    .collect(),
                checkpoint: m.checkpoint.clone().map(|cp| CheckpointRef {
                    id: redact_text(&cp.id),
                    label: redact_text(&cp.label),
                }),
            })
            .collect(),
        plan: c.plan.map(redacted_plan),
    };
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
}

/// A conversation read back from [`export_json`], ready to be inserted as a new thread.
#[derive(Debug, Clone)]
pub struct ImportedConversation {
    pub title: String,
    pub project_root: PathBuf,
    pub agent: AgentKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: PermissionMode,
    pub messages: Vec<Message>,
    pub plan: Option<Plan>,
}

/// Parse and validate a [`JSON_FORMAT`] document.
pub fn import_json(json: &str) -> Result<ImportedConversation> {
    let doc: JsonDoc = serde_json::from_str(json)
        .map_err(|e| ChatError::Invalid(format!("JSON de conversación no válido: {e}")))?;
    if doc.format != JSON_FORMAT {
        return Err(ChatError::Invalid(format!(
            "formato desconocido: {} (se esperaba {JSON_FORMAT})",
            doc.format
        )));
    }
    let mut messages: Vec<Message> = doc
        .messages
        .into_iter()
        .map(|m| Message {
            seq: m.seq,
            role: Role::parse(&m.role),
            created_ms: m.created_ms,
            blocks: m.blocks,
            usage: m.usage,
            cost: m.cost,
            attachments: m.attachments,
            checkpoint: m.checkpoint,
            streaming: false,
        })
        .collect();
    messages.sort_by_key(|m| m.seq);
    Ok(ImportedConversation {
        title: doc.thread.title,
        project_root: PathBuf::from(doc.thread.project_root),
        agent: agent_from_db(&doc.thread.agent),
        model: doc.thread.model,
        effort: doc.thread.effort,
        permission: permission_from_db(&doc.thread.permission),
        messages,
        plan: doc.plan,
    })
}

fn redacted_plan(plan: &Plan) -> Plan {
    Plan {
        items: plan
            .items
            .iter()
            .map(|i| PlanItem {
                text: redact_text(&i.text),
                state: i.state,
            })
            .collect(),
    }
}

/// Title for an imported thread: `«(importado) …»`.
pub fn imported_title(title: &str) -> String {
    let title = title.trim();
    if title.is_empty() || title == UNTITLED {
        "(importado)".into()
    } else {
        format!("(importado) {title}")
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Redact secrets and show the user's home directory as `~`.
fn finish(s: &str) -> String {
    let redacted = redact_text(s);
    format!("{}\n", home_replace(&redacted))
}

fn first_line(s: &str, max: usize) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    tilde(&truncate_chars(line, max))
}

fn tail<T>(items: &[T], limit: Option<usize>) -> &[T] {
    match limit {
        Some(n) if items.len() > n => &items[items.len() - n..],
        _ => items,
    }
}

/// `1500000000000` -> `2017-07-14 02:40 UTC`.
fn fmt_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02} UTC")
}

/// Howard Hinnant's `civil_from_days` (proleptic Gregorian, days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Replace the user's home directory with `~` (both `\` and `/` spellings, case-insensitive).
pub fn home_replace(s: &str) -> String {
    let Some(home) = user_home() else {
        return s.to_string();
    };
    let mut out = s.to_string();
    let mut needles = vec![home.clone()];
    let forward = home.replace('\\', "/");
    if forward != home {
        needles.push(forward);
    }
    for needle in needles {
        if needle.len() < 3 {
            continue;
        }
        let needle_lower = needle.to_ascii_lowercase();
        loop {
            let lower = out.to_ascii_lowercase();
            let Some(at) = lower.find(&needle_lower) else {
                break;
            };
            out.replace_range(at..at + needle.len(), "~");
        }
    }
    out
}

fn tilde(s: &str) -> String {
    home_replace(s)
}

fn user_home() -> Option<String> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    let s = home
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ThreadId, ThreadLink, ThreadStatus};
    use agents_driver::ToolKind;
    use serde_json::json;

    fn record(title: &str) -> ThreadRecord {
        ThreadRecord {
            id: ThreadId(7),
            title: title.into(),
            project_root: PathBuf::from("C:/proj"),
            worktree_path: None,
            agent: AgentKind::ClaudeCode,
            model: Some("claude-sonnet-5-5".into()),
            effort: None,
            permission: PermissionMode::Ask,
            status: ThreadStatus::Done,
            created_ms: 1_700_000_000_000,
            updated_ms: 1_700_000_060_000,
            agent_session_id: None,
            archived: false,
            pinned: false,
            checkpoint_before_turn: false,
            link: ThreadLink::default(),
        }
    }

    fn msg(seq: u32, role: Role, created_ms: i64, blocks: Vec<Block>) -> Message {
        Message {
            seq,
            role,
            created_ms,
            blocks,
            usage: None,
            cost: None,
            attachments: vec![],
            checkpoint: None,
            streaming: false,
        }
    }

    fn text(t: &str) -> Block {
        Block::Text { text: t.into() }
    }

    fn run(id: &str, class: crate::state::ToolClass, title: &str, status: ToolStatus) -> ToolRun {
        ToolRun {
            id: id.into(),
            kind: ToolKind::Command,
            class,
            title: title.into(),
            input: json!({ "command": title }),
            status,
            summary: None,
            started_ms: 0,
            finished_ms: Some(10),
        }
    }

    fn conversation() -> (ThreadRecord, Vec<Message>) {
        let rec = record("Arregla el parser");
        let messages = vec![
            msg(
                0,
                Role::User,
                1_700_000_000_000,
                vec![text("Arregla el parser de CSV")],
            ),
            msg(
                1,
                Role::Assistant,
                1_700_000_010_000,
                vec![
                    text("Voy a mirar el parser."),
                    Block::Explored(crate::state::ExploreGroup {
                        runs: vec![
                            run(
                                "a",
                                crate::state::ToolClass::File,
                                "src/parser.rs",
                                ToolStatus::Ok,
                            ),
                            run(
                                "b",
                                crate::state::ToolClass::Search,
                                "unwrap",
                                ToolStatus::Ok,
                            ),
                        ],
                    }),
                    Block::Command(run(
                        "c",
                        crate::state::ToolClass::Command,
                        "cargo test",
                        ToolStatus::Failed,
                    )),
                ],
            ),
        ];
        (rec, messages)
    }

    #[test]
    fn markdown_has_header_messages_and_one_line_tools() {
        let (rec, messages) = conversation();
        let md = export_markdown(&Conversation::new(&rec, &messages, None));
        assert!(md.starts_with("# Arregla el parser\n"));
        assert!(md.contains("- **Agente:** Claude Code"));
        assert!(md.contains("- **Modelo:** claude-sonnet-5-5"));
        assert!(md.contains("### Usuario · 2023-11-14 22:13 UTC"));
        assert!(md.contains("Arregla el parser de CSV"));
        assert!(md.contains("### Asistente · 2023-11-14 22:13 UTC"));
        assert!(md.contains("- Explorado: 1 búsqueda(s), 1 archivo(s)"));
        assert!(md.contains("- comando `cargo test` · falló"));
        // One line per tool block.
        assert_eq!(md.lines().filter(|l| l.contains("cargo test")).count(), 1);
    }

    #[test]
    fn handoff_pack_has_every_section() {
        let (rec, messages) = conversation();
        let pack = export_handoff_pack(&Conversation::new(&rec, &messages, None));
        for heading in [
            "# Contexto de una conversación previa",
            "## Objetivo",
            "## Resumen",
            "## En qué se quedó",
            "## Archivos tocados",
            "## Comandos que fallaron",
            "## Última respuesta del asistente",
            "## Transcripción (recortada)",
        ] {
            assert!(pack.contains(heading), "missing {heading}");
        }
        assert!(pack.contains("> Arregla el parser de CSV"));
        assert!(pack.contains("Voy a mirar el parser."));
        assert!(pack.contains("- `cargo test`"));
    }

    #[test]
    fn json_roundtrip_keeps_the_conversation() {
        let (rec, messages) = conversation();
        let json = export_json(&Conversation::new(&rec, &messages, None));
        assert!(json.contains("\"format\": \"selachi-chat/1\""));
        let imported = import_json(&json).unwrap();
        assert_eq!(imported.title, "Arregla el parser");
        assert_eq!(imported.agent, AgentKind::ClaudeCode);
        assert_eq!(imported.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(imported.messages.len(), 2);
        assert_eq!(imported.messages[0].role, Role::User);
        assert_eq!(
            imported.messages[0].plain_text(),
            "Arregla el parser de CSV"
        );
        assert!(matches!(imported.messages[1].blocks[1], Block::Explored(_)));
        assert_eq!(
            imported_title(&imported.title),
            "(importado) Arregla el parser"
        );
    }

    #[test]
    fn json_rejects_other_formats_and_redacts_secrets() {
        assert!(import_json("{\"format\":\"otro/9\"}").is_err());
        assert!(import_json("no json").is_err());
        let rec = record("Token ghp_abcdefghijklmnopqrstuvwxyz0123456789");
        let messages = vec![msg(
            0,
            Role::User,
            0,
            vec![text("usa ghp_abcdefghijklmnopqrstuvwxyz0123456789")],
        )];
        let md = export_markdown(&Conversation::new(&rec, &messages, None));
        assert!(!md.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
        let json = export_json(&Conversation::new(&rec, &messages, None));
        assert!(!json.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
    }

    #[test]
    fn home_paths_become_tilde() {
        if let Some(home) = user_home() {
            let rec = record("x");
            let messages = vec![msg(
                0,
                Role::User,
                0,
                vec![text(&format!("{home}\\proj\\a.rs"))],
            )];
            let md = export_markdown(&Conversation::new(&rec, &messages, None));
            assert!(md.contains("~/proj/a.rs") || md.contains("~\\proj\\a.rs"));
            assert!(!md.contains(&home));
        }
    }

    #[test]
    fn dates_are_utc_proleptic_gregorian() {
        assert_eq!(fmt_ms(0), "1970-01-01 00:00 UTC");
        assert_eq!(fmt_ms(1_700_000_000_000), "2023-11-14 22:13 UTC");
        assert_eq!(fmt_ms(-86_400_000), "1969-12-31 00:00 UTC");
    }
}
