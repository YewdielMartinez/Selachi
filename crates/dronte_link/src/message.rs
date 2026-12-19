//! Versioned message types of the Dronte <-> Selachi bridge.
//!
//! The wire format is specified in `docs/puente.md`: one UTF-8 JSON object per line. Every
//! message carries the protocol version (`v`), a correlation id (`id`) and a `type` tag; the
//! payload fields of [`Message`] are flattened at the top level.
//!
//! No type here can carry a database host, user name or password. Connection mentions use only
//! the connection *name*; attachment rows and queries are data the user chose to send.

use serde::{Deserialize, Serialize};

/// Major version of the bridge protocol spoken by this build.
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest JSON message accepted, excluding the line terminator.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Stable values of [`MentionCard::status`].
pub mod mention_status {
    /// The connection (or the global setting) denies mentions from Selachi.
    pub const DENIED: &str = "denied";
    /// Structure is shown, but rows require the user's permission in Selachi.
    pub const ROWS_REQUIRE_PERMISSION: &str = "rows_require_permission";
    /// Nothing matched in the local cache.
    pub const NOT_FOUND: &str = "not_found";
}

/// Stable error codes used by [`Message::Error`].
pub mod error_codes {
    pub const VERSION_MISMATCH: &str = "version_mismatch";
    pub const INVALID_MESSAGE: &str = "invalid_message";
    pub const MESSAGE_TOO_LARGE: &str = "message_too_large";
    pub const UNKNOWN_TARGET: &str = "unknown_target";
    pub const PERMISSION_DENIED: &str = "permission_denied";
    pub const BUSY: &str = "busy";
    pub const INTERNAL: &str = "internal";
}

/// Common envelope of every message. `kind` is flattened, so its `"type"` tag and payload
/// fields sit next to `v` and `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u32,
    pub id: String,
    #[serde(flatten)]
    pub kind: Message,
}

impl Envelope {
    /// Builds an envelope with the protocol version spoken by this build.
    pub fn new(id: impl Into<String>, kind: Message) -> Self {
        Envelope {
            v: PROTOCOL_VERSION,
            id: id.into(),
            kind,
        }
    }
}

/// Messages exchanged over the bridge. Requests and their replies echo the request `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// First message a peer sends after connecting (`app`, version, process id).
    Hello {
        app: String,
        version: String,
        pid: u32,
    },
    /// Answer to [`Message::Hello`] with the answering peer's own identity.
    HelloAck {
        app: String,
        version: String,
        pid: u32,
    },
    /// Liveness check.
    Ping,
    /// Answer to [`Message::Ping`].
    Pong,
    /// Ask Selachi for its open chats.
    ListTargets,
    /// Open chats of Selachi. `project` and `agent` are empty when not applicable.
    Targets { targets: Vec<Target> },
    /// Deliver an attachment to the draft of chat `target` (never sends it by itself).
    SendAttachment {
        target: String,
        attachment: Attachment,
    },
    /// Confirmation that a request was accepted.
    Ack {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// Open `sql` in a new Dronte tab. `connection` is only a suggested connection name.
    /// Receiving this never executes the SQL.
    OpenInDronte {
        sql: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
    },
    /// Ask Dronte for cards describing a mention.
    MentionQuery { mention: Mention },
    /// Cards for a mention query.
    MentionCards { cards: Vec<MentionCard> },
    /// Ask Dronte for `@` autocomplete candidates starting with `prefix`.
    MentionComplete { prefix: String },
    /// Autocomplete candidates (at most 50), sorted by label.
    MentionCandidates { candidates: Vec<MentionCandidate> },
    /// Active connection context of Dronte, sent when the active tab changes.
    ContextChanged {
        #[serde(default)]
        connection_label: String,
        #[serde(default)]
        engine: String,
        #[serde(default)]
        environment: ContextEnvironment,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
    },
    /// A long query finished while Dronte did not have focus. Errors are already masked.
    QueryFinished {
        #[serde(default)]
        label: String,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u64>,
        #[serde(default)]
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_masked: Option<String>,
    },
    /// Ask the other app to come to the front, optionally with the current context.
    Focus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<FocusContext>,
    },
    /// Selachi -> Dronte: a project was opened or focused in Selachi (rev. 1.2).
    ProjectOpened { name: String, path: String },
    /// Dronte -> Selachi: answer to [`Message::ProjectOpened`]. `connection_label` is the linked
    /// connection alias, if any; `env_file_detected` is true when Dronte found a `.env` or
    /// `appsettings.json` it can offer to turn into a connection (the user confirms in Dronte).
    ProjectLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection_label: Option<String>,
        #[serde(default)]
        environment: ContextEnvironment,
        #[serde(default)]
        env_file_detected: bool,
    },
    /// Dronte -> Selachi: open a new chat whose draft holds `prompt` and `attachment`. Never sends
    /// it; Selachi answers `ack` with the new chat id in `detail` (rev. 1.2).
    NewChat {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attachment: Option<Attachment>,
    },
    /// Selachi -> Dronte: rows for a mention, asked only after the user allowed it in Selachi.
    /// Dronte answers `mention_cards` with `rows` (sensitive columns hidden) or `status: denied`.
    MentionRows {
        mention: Mention,
        #[serde(default = "default_max_rows")]
        max_rows: u32,
    },
    /// Selachi -> Dronte: check `sql` against the local schema cache. Never executes.
    ValidateSql {
        sql: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
    },
    /// Answer to [`Message::ValidateSql`].
    SqlValidation {
        status: SqlStatus,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        issues: Vec<SqlIssue>,
    },
    /// Selachi -> Dronte: schema tree from the cache (all allowed connections, or one by alias).
    SchemaTree {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
    },
    /// Answer to [`Message::SchemaTree`]. Production connections and denied ones are left out.
    Schema { connections: Vec<SchemaConnection> },
    /// Selachi -> Dronte: compare an entity, DTO or struct against a table of the cache.
    /// `language` is e.g. `rust`, `csharp`, `typescript`, `php`, `python`, `java`.
    CheckEntity {
        code: String,
        language: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        table: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
    },
    /// Answer to [`Message::CheckEntity`].
    EntityReport {
        table: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        issues: Vec<EntityIssue>,
    },
    /// Protocol-level or request error.
    Error { code: String, message: String },
}

fn default_max_rows() -> u32 {
    50
}

/// Result of validating SQL against the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqlStatus {
    /// Every table and column was found in the cache.
    Ok,
    /// Something looks wrong (unknown name with a close suggestion, ambiguous column...).
    Warning,
    /// Syntax error or unknown table.
    Error,
    /// No connection or no cache to validate against.
    Unknown,
}

/// One problem found by [`Message::ValidateSql`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlIssue {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// A connection in [`Message::Schema`]; only its alias, never host, user or password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaConnection {
    pub label: String,
    pub engine: String,
    #[serde(default)]
    pub environment: ContextEnvironment,
    #[serde(default)]
    pub databases: Vec<SchemaDatabase>,
}

/// A database in [`SchemaConnection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaDatabase {
    pub name: String,
    #[serde(default)]
    pub tables: Vec<SchemaTable>,
}

/// A table or view in [`SchemaDatabase`]; `kind` is `table` or `view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaTable {
    pub name: String,
    pub kind: String,
}

/// One difference between an entity and its table. `kind` is `missing_in_db`,
/// `missing_in_code`, `type_mismatch` or `nullability`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityIssue {
    pub field: String,
    pub kind: String,
    pub detail: String,
}

/// Answer to [`Message::CheckEntity`]: the table it was compared against and the differences
/// found (empty when the entity matches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityReport {
    pub table: String,
    pub issues: Vec<EntityIssue>,
}

/// Environment shared with Selachi to colour its production strip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextEnvironment {
    Local,
    Testing,
    Production,
    #[default]
    Unset,
}

/// Optional context sent with a [`Message::Focus`] request. Never carries host, user or password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
}

/// One open chat of Selachi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    pub title: String,
    /// Project name or path as shown by Selachi; empty when the chat has none.
    pub project: String,
    /// Agent handling the chat; empty when unknown.
    pub agent: String,
    pub focused: bool,
}

/// Result of a query, as chosen by the user to be sent to a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub query: String,
    /// Database engine, e.g. `mysql`, `mariadb`, `postgresql`, `sqlserver`.
    pub engine: String,
    pub columns: Vec<String>,
    /// Selected rows; `None` is SQL `NULL`, `Some("")` is the empty string.
    pub rows: Vec<Vec<Option<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub environment: Environment,
}

/// Where the attached query was run. Production asks for a second confirmation on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Local,
    Production,
}

/// A mention understood by both sides: `@tabla`, `@tabla.columna`, `@conexión`,
/// `@query:nombre`, `@resultado` and `@historial`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Mention {
    Table {
        name: String,
    },
    Column {
        table: String,
        column: String,
    },
    Connection {
        name: String,
    },
    Query {
        name: String,
    },
    Result,
    History,
    /// `@diagrama:tabla`: small ER diagram around `table`, `hops` relations deep (rev. 1.2).
    Diagram {
        table: String,
        #[serde(default = "default_hops")]
        hops: u8,
    },
}

fn default_hops() -> u8 {
    1
}

/// A card shown in Selachi for a mention. `columns`/`rows`, when present, are a small preview.
/// `status` is one of [`mention_status`] when the card needs special handling in Selachi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionCard {
    pub mention: Mention,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<Vec<Option<String>>>,
    /// SVG of a small diagram for [`Mention::Diagram`] (at most 256 KiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svg: Option<String>,
}

/// One autocomplete candidate for `@` in Selachi. `label` is what follows `@` and `kind` is
/// `table`, `view`, `column`, `connection`, `query`, `result` or `history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionCandidate {
    pub mention: Mention,
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
