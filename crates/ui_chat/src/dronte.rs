//! Dronte bridge hooks of the chat UI.
//!
//! `ui_chat` does not own the bridge: the app installs a [`DronteClient`] global (the running
//! `LinkService`) and flips [`DrontePresence`]. Everything here only paints or asks what it is
//! given.
//! - [`DrontePresence`]: a gpui global with a shared flag the app flips when Dronte connects or
//!   goes away. SQL code blocks read it to enable «Abrir en Dronte» and the live validation dot.
//! - [`DronteClient`]: requests to Dronte (`mention_complete`, `mention_query`, `mention_rows`,
//!   `validate_sql`, `open_in_dronte`) always run on the background executor.
//! - [`production_strip_text`]: the one wording of the thin red strip over the composer.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, Global};

pub use dronte_link::{
    Mention, MentionCandidate, MentionCard, SqlIssue, SqlStatus, mention_status,
};

/// Shared presence flag (`dronte_present` of the link). The app owns one `Arc` and installs it
/// with `cx.set_global(DrontePresence(arc))`; without the global Dronte is simply absent.
#[derive(Clone, Default)]
pub struct DrontePresence(Arc<AtomicBool>);

impl Global for DrontePresence {}

impl DrontePresence {
    /// A flag that starts absent, ready to be shared with the app.
    pub fn new() -> Self {
        Self::default()
    }

    /// Wraps the flag the app already owns (so both read and write the same `AtomicBool`).
    pub fn shared(flag: Arc<AtomicBool>) -> Self {
        Self(flag)
    }

    /// Current value.
    pub fn present(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Updates the flag (called from the app when its link reports a change).
    pub fn set(&self, present: bool) {
        self.0.store(present, Ordering::Relaxed);
    }
}

/// Blocking requests the chat UI makes to Dronte. Implemented by `dronte_link::LinkService`;
/// tests may inject a fake. Methods are called on a background executor thread only.
pub trait DronteApi: Send + Sync + 'static {
    fn mention_complete(&self, prefix: &str) -> Result<Vec<MentionCandidate>, String>;
    fn mention_query(&self, mention: &Mention) -> Result<MentionCard, String>;
    fn mention_rows(&self, mention: &Mention, max_rows: u32) -> Result<Vec<MentionCard>, String>;
    fn validate_sql(
        &self,
        sql: &str,
        connection: Option<String>,
    ) -> Result<(SqlStatus, Vec<SqlIssue>), String>;
    fn open_in_dronte(&self, sql: &str, connection: Option<String>) -> Result<(), String>;
}

impl DronteApi for dronte_link::LinkService {
    fn mention_complete(&self, prefix: &str) -> Result<Vec<MentionCandidate>, String> {
        dronte_link::LinkService::mention_complete(self, prefix).map_err(|e| e.to_string())
    }

    fn mention_query(&self, mention: &Mention) -> Result<MentionCard, String> {
        dronte_link::LinkService::mention_query(self, mention).map_err(|e| e.to_string())
    }

    fn mention_rows(&self, mention: &Mention, max_rows: u32) -> Result<Vec<MentionCard>, String> {
        dronte_link::LinkService::mention_rows(self, mention, max_rows).map_err(|e| e.to_string())
    }

    fn validate_sql(
        &self,
        sql: &str,
        connection: Option<String>,
    ) -> Result<(SqlStatus, Vec<SqlIssue>), String> {
        dronte_link::LinkService::validate_sql(self, sql, connection).map_err(|e| e.to_string())
    }

    fn open_in_dronte(&self, sql: &str, connection: Option<String>) -> Result<(), String> {
        dronte_link::LinkService::open_in_dronte(self, sql, connection).map_err(|e| e.to_string())
    }
}

/// The running Dronte client, installed by the app as a gpui global. Missing global or `None`
/// means Dronte is not configured: no requests and no section in the `@` picker.
#[derive(Clone, Default)]
pub struct DronteClient(Option<Arc<dyn DronteApi>>);

impl Global for DronteClient {}

impl DronteClient {
    /// No client (Dronte absent or link off).
    pub fn none() -> Self {
        Self(None)
    }

    /// Wraps the link service the app already owns.
    pub fn from_service(service: Option<Arc<dronte_link::LinkService>>) -> Self {
        Self(service.map(|s| s as Arc<dyn DronteApi>))
    }

    /// Wraps any [`DronteApi`] (tests use a `LinkService` against a fake pipe server).
    #[allow(dead_code)]
    pub fn from_api(api: Arc<dyn DronteApi>) -> Self {
        Self(Some(api))
    }

    /// The client, if any.
    pub fn api(&self) -> Option<Arc<dyn DronteApi>> {
        self.0.clone()
    }
}

/// The installed Dronte client, if any.
pub(crate) fn client(cx: &App) -> Option<Arc<dyn DronteApi>> {
    cx.try_global::<DronteClient>()?.api()
}

/// Whether Dronte is available right now (false without the global: tests, or link off).
pub(crate) fn present(cx: &App) -> bool {
    cx.try_global::<DrontePresence>()
        .is_some_and(|p| p.present())
}

/// Payload of a table dragged from the «Base de datos» panel to the composer: dropping it inserts
/// the `@tabla` mention in the draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedTable {
    pub name: String,
}

/// Header label of a chat created by Dronte's `new_chat`: «Desde Dronte» plus the connection alias
/// of the linked project when known.
pub fn dronte_origin_label(alias: Option<&str>) -> String {
    match alias.map(str::trim).filter(|a| !a.is_empty()) {
        Some(alias) => format!("Desde Dronte · {alias}"),
        None => "Desde Dronte".to_string(),
    }
}

/// One difference between a code entity and its table (`check_entity`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DronteIssue {
    pub field: String,
    /// `missing_in_db`, `missing_in_code`, `type_mismatch` or `nullability`.
    pub kind: String,
    pub detail: String,
}

/// Report of «Comprobar contra la base (Dronte)» shown as a card in the chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DronteReport {
    pub table: String,
    pub issues: Vec<DronteIssue>,
}

/// Spanish label of an [`DronteIssue::kind`].
pub fn issue_kind_label(kind: &str) -> &'static str {
    match kind {
        "missing_in_db" => "Falta en la base",
        "missing_in_code" => "Falta en el código",
        "type_mismatch" => "Tipo distinto",
        "nullability" => "Nulabilidad distinta",
        _ => "Diferencia",
    }
}

impl DronteReport {
    /// The entity matches its table.
    pub fn matches(&self) -> bool {
        self.issues.is_empty()
    }

    /// One-line summary: «Coincide con <tabla>» or the number of differences.
    pub fn headline(&self) -> String {
        if self.matches() {
            format!("Coincide con {}", self.table)
        } else if self.issues.len() == 1 {
            format!("{} · 1 diferencia", self.table)
        } else {
            format!("{} · {} diferencias", self.table, self.issues.len())
        }
    }

    /// Markdown put in the chat draft by «Enviar al borrador».
    pub fn to_markdown(&self) -> String {
        let mut out = format!("### Comprobación de entidad · `{}`\n\n", self.table);
        if self.issues.is_empty() {
            out.push_str(&format!(
                "La entidad coincide con la tabla `{}`.\n",
                self.table
            ));
            return out;
        }
        for issue in &self.issues {
            out.push_str(&format!(
                "- **{}** (`{}`): {}\n",
                issue_kind_label(&issue.kind),
                issue.field,
                issue.detail
            ));
        }
        out
    }
}

/// Diagram card of a `@diagrama:tabla` mention with its SVG already written to `svg_path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DronteDiagram {
    pub table: String,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub svg_path: PathBuf,
}

impl DronteDiagram {
    /// «Diagrama · <tabla>» (or the title Dronte gave it).
    pub fn heading(&self) -> String {
        match self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            Some(title) => title.to_string(),
            None => format!("Diagrama · {}", self.table),
        }
    }
}

/// First word of a code block's language, lowercased.
fn lang_word(lang: Option<&str>) -> String {
    lang.unwrap_or("")
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Dronte `check_entity` language of a code block, if the language is one of the entity
/// languages (`rust`, `csharp`/`cs`, `typescript`/`ts`, `php`, `python`/`py`, `java`).
pub fn entity_language(lang: Option<&str>) -> Option<&'static str> {
    match lang_word(lang).as_str() {
        "rust" => Some("rust"),
        "csharp" | "cs" | "c#" => Some("csharp"),
        "typescript" | "ts" => Some("typescript"),
        "php" => Some("php"),
        "python" | "py" => Some("python"),
        "java" => Some("java"),
        _ => None,
    }
}

/// Whether `code` declares an entity (struct, class, record or interface) for `language`.
pub fn contains_entity(language: &str, code: &str) -> bool {
    let keywords: &[&str] = match language {
        "rust" => &["struct"],
        "csharp" => &["class", "record", "struct"],
        "typescript" => &["class", "interface"],
        "php" | "python" | "java" => &["class"],
        _ => return false,
    };
    code.lines().any(|line| {
        let clean = line.trim_start();
        if clean.starts_with("//") || clean.starts_with('#') && language != "csharp" {
            // Rust/Python/PHP comments are not declarations (C# attributes start with `[`).
            if !(language == "rust" && clean.starts_with("#[")) {
                return false;
            }
        }
        let words: Vec<&str> = line
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .collect();
        words.iter().enumerate().any(|(i, w)| {
            keywords.contains(&w.to_ascii_lowercase().as_str())
                && words.get(i + 1).is_some_and(|next| {
                    next.chars()
                        .next()
                        .is_some_and(|c| c.is_alphabetic() || c == '_')
                })
        })
    })
}

/// Tables mentioned as `@diagrama:<tabla>` in a message (in order, without duplicates).
pub fn diagram_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("@diagrama:") {
        let after = &rest[pos + "@diagrama:".len()..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .collect();
        let name = name.trim_matches('.').to_string();
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
        rest = after;
    }
    out
}

/// Dronte language for a code block that declares an entity; `None` when the block is not an
/// entity in a supported language.
pub fn entity_block_language(lang: Option<&str>, code: &str) -> Option<&'static str> {
    let language = entity_language(lang)?;
    contains_entity(language, code).then_some(language)
}

/// Text of the thin red strip shown above the composer for a production connection.
pub fn production_strip_text(alias: &str) -> String {
    format!("Dronte: producción · {alias}")
}

/// Chip label of a Dronte result attachment («Dronte · N filas»).
pub fn rows_chip_label(rows: usize) -> String {
    if rows == 1 {
        "Dronte · 1 fila".to_string()
    } else {
        format!("Dronte · {rows} filas")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_short_and_spanish() {
        assert_eq!(
            production_strip_text("Producción"),
            "Dronte: producción · Producción"
        );
        assert_eq!(rows_chip_label(0), "Dronte · 0 filas");
        assert_eq!(rows_chip_label(1), "Dronte · 1 fila");
        assert_eq!(rows_chip_label(42), "Dronte · 42 filas");
        let flag = DrontePresence::new();
        assert!(!flag.present());
        flag.set(true);
        assert!(flag.present());
    }

    #[test]
    fn dronte_labels_are_short_and_spanish() {
        assert_eq!(dronte_origin_label(None), "Desde Dronte");
        assert_eq!(dronte_origin_label(Some("  ")), "Desde Dronte");
        assert_eq!(
            dronte_origin_label(Some("Local facturación")),
            "Desde Dronte · Local facturación"
        );
        assert_eq!(issue_kind_label("missing_in_db"), "Falta en la base");
        assert_eq!(issue_kind_label("missing_in_code"), "Falta en el código");
        assert_eq!(issue_kind_label("type_mismatch"), "Tipo distinto");
        assert_eq!(issue_kind_label("nullability"), "Nulabilidad distinta");
        assert_eq!(issue_kind_label("otra"), "Diferencia");
        let clean = DronteReport {
            table: "clientes".into(),
            issues: Vec::new(),
        };
        assert_eq!(clean.headline(), "Coincide con clientes");
        assert_eq!(
            clean.to_markdown(),
            "### Comprobación de entidad · `clientes`

La entidad coincide con la tabla `clientes`.
"
        );
        let one = DronteReport {
            table: "clientes".into(),
            issues: vec![DronteIssue {
                field: "email".into(),
                kind: "missing_in_db".into(),
                detail: "no existe".into(),
            }],
        };
        assert_eq!(one.headline(), "clientes · 1 diferencia");
        assert!(
            one.to_markdown()
                .contains("**Falta en la base** (`email`): no existe")
        );
    }

    #[test]
    fn entity_languages_and_declarations() {
        assert_eq!(entity_language(Some("rust")), Some("rust"));
        assert_eq!(entity_language(Some("CSharp")), Some("csharp"));
        assert_eq!(entity_language(Some("cs")), Some("csharp"));
        assert_eq!(entity_language(Some("ts")), Some("typescript"));
        assert_eq!(entity_language(Some("py")), Some("python"));
        assert_eq!(entity_language(Some("php")), Some("php"));
        assert_eq!(entity_language(Some("java")), Some("java"));
        assert_eq!(entity_language(Some("sql")), None);
        assert_eq!(entity_language(Some("rust extra")), Some("rust"));
        assert_eq!(
            entity_block_language(Some("rust"), "struct Cliente { id: i64 }"),
            Some("rust")
        );
        assert_eq!(entity_block_language(Some("rust"), "fn main() {}"), None);
        assert_eq!(
            entity_block_language(Some("rust"), "// struct Cliente"),
            None
        );
        assert_eq!(
            entity_block_language(Some("cs"), "public class Pedido { }"),
            Some("csharp")
        );
        assert_eq!(
            entity_block_language(Some("ts"), "export interface Cliente { id: number }"),
            Some("typescript")
        );
        assert_eq!(
            entity_block_language(
                Some("python"),
                "class Pedido(Base):
    pass"
            ),
            Some("python")
        );
        assert_eq!(entity_block_language(Some("sql"), "SELECT 1"), None);
    }

    #[test]
    fn diagram_mentions_are_read_from_a_message() {
        assert_eq!(
            diagram_mentions("mira @diagrama:clientes y @diagrama:pedidos."),
            vec!["clientes".to_string(), "pedidos".to_string()]
        );
        assert_eq!(
            diagram_mentions("@diagrama:clientes otra vez @diagrama:clientes"),
            vec!["clientes".to_string()]
        );
        assert!(diagram_mentions("sin mencion @diagrama:").is_empty());
        assert!(diagram_mentions("@diagrama: no").is_empty());
    }
}
