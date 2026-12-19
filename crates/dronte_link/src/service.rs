//! `LinkService`: Selachi's server pipe for Dronte plus the on-demand client to Dronte.
//!
//! * Server: one accept thread blocks in `ConnectNamedPipe` (zero cost while idle). Each
//!   connection runs on its own thread; up to [`MAX_CONNECTIONS`] at once, the rest get `busy`.
//!   `hello` → `hello_ack`, `ping` → `pong`; UI-bound requests go to the UI thread through an
//!   unbounded channel and the answer comes back on a oneshot with a timeout ([`LinkConfig::ui_timeout`],
//!   5 s by default). A timeout answers `error` with `code: "internal"`.
//! * Client: every call connects on demand to Dronte's pipe, says `hello`, sends one request and
//!   waits for its reply with a deadline. No polling; a missing pipe is [`LinkError::DronteAbsent`].
//! * Presence (`dronte_present`): derived from Dronte's last hello / connection close and from
//!   the outcome of outgoing requests, never from probing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};

use crate::client;
use crate::host::{
    message_for, DronteContext, LinkReply, LinkRequest, NewChatRequest, ProjectLink, QueryNotice,
    UiCall,
};
use crate::message::{
    error_codes, Envelope, Mention, MentionCandidate, MentionCard, Message, SqlIssue, SqlStatus,
};
use crate::pipe::{current_pipe_name, current_selachi_pipe_name, serve, Connection, ServerHandle};
use crate::presence::Presence;
use crate::{CodecError, LinkError};

/// Time the UI has to answer a request before the pipe thread replies `error internal`.
pub const UI_TIMEOUT: Duration = Duration::from_secs(5);
/// Deadline of one outgoing request to Dronte (handshake included).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Pipe names, identity and timeouts of a [`LinkService`].
#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// Pipe this side serves (`\\.\pipe\selachi-bridge-<user>`).
    pub server_pipe: String,
    /// Pipe Dronte serves (`\\.\pipe\dronte-bridge-<user>`).
    pub dronte_pipe: String,
    /// App name sent in `hello` / `hello_ack` (`selachi`).
    pub app: String,
    /// Version sent in `hello` / `hello_ack`.
    pub version: String,
    /// How long the UI has to answer a request.
    pub ui_timeout: Duration,
    /// Deadline of one outgoing request to Dronte.
    pub request_timeout: Duration,
}

impl LinkConfig {
    /// Pipes for the current Windows user and default identity.
    pub fn for_current_user() -> Self {
        Self {
            server_pipe: current_selachi_pipe_name(),
            dronte_pipe: current_pipe_name(),
            app: "selachi".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            ui_timeout: UI_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
        }
    }

    /// Defaults over explicit pipe names (tests use unique names, never the user's pipes).
    pub fn with_pipes(server_pipe: impl Into<String>, dronte_pipe: impl Into<String>) -> Self {
        Self {
            server_pipe: server_pipe.into(),
            dronte_pipe: dronte_pipe.into(),
            ..Self::for_current_user()
        }
    }
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self::for_current_user()
    }
}

struct Inner {
    config: LinkConfig,
    presence: Arc<Presence>,
    calls: UnboundedSender<UiCall>,
    next_id: AtomicU64,
}

/// The Selachi side of the bridge: started once by the app when «Conexión con Dronte» is on.
pub struct LinkService {
    inner: Arc<Inner>,
    server: Mutex<Option<ServerHandle>>,
    active: Arc<Active>,
    calls: Mutex<Option<UnboundedReceiver<UiCall>>>,
}

/// Connections currently being served, so [`LinkService::stop`] can cancel their blocked reads
/// instead of leaving their threads alive until the peer hangs up.
#[derive(Default)]
struct Active {
    stopping: std::sync::atomic::AtomicBool,
    next: AtomicU64,
    connections: Mutex<Vec<(u64, crate::pipe::ConnectionCanceller)>>,
}

impl Active {
    fn register(&self, canceller: crate::pipe::ConnectionCanceller) -> Option<u64> {
        let mut list = self.lock();
        if self.stopping.load(Ordering::SeqCst) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        list.push((id, canceller));
        Some(id)
    }

    fn unregister(&self, id: u64) {
        self.lock().retain(|(n, _)| *n != id);
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let taken: Vec<_> = std::mem::take(&mut *self.lock());
        for (_, canceller) in taken {
            canceller.cancel();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(u64, crate::pipe::ConnectionCanceller)>> {
        self.connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl LinkService {
    /// Starts serving `config.server_pipe` right away (the first instance is created here so an
    /// occupied name is reported). The accept thread then blocks in `ConnectNamedPipe`.
    pub fn start(config: LinkConfig) -> Result<Self, LinkError> {
        let (calls_tx, calls_rx) = unbounded();
        let presence = Arc::new(Presence::default());
        let inner = Arc::new(Inner {
            config,
            presence,
            calls: calls_tx,
            next_id: AtomicU64::new(1),
        });
        let active = Arc::new(Active::default());
        let path = inner.config.server_pipe.clone();
        let handler = Arc::clone(&inner);
        let conns = Arc::clone(&active);
        let server = serve(&path, move |conn| {
            let Some(id) = conns.register(conn.canceller()) else {
                return Ok(());
            };
            handle_connection(conn, &handler);
            conns.unregister(id);
            Ok(())
        })
        .map_err(|source| LinkError::Start {
            path: path.clone(),
            source,
        })?;
        Ok(Self {
            inner,
            server: Mutex::new(Some(server)),
            active,
            calls: Mutex::new(Some(calls_rx)),
        })
    }

    /// Takes the channel of UI calls (once). The app awaits it on its UI thread and answers each
    /// call with [`UiCall::dispatch`] or [`UiCall::answer`].
    pub fn take_calls(&self) -> Option<UnboundedReceiver<UiCall>> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Path of the server pipe.
    pub fn server_pipe(&self) -> &str {
        &self.inner.config.server_pipe
    }

    /// Path of Dronte's pipe.
    pub fn dronte_pipe(&self) -> &str {
        &self.inner.config.dronte_pipe
    }

    /// Whether Dronte was last seen connected (from its hello, or the last request outcome).
    pub fn dronte_present(&self) -> bool {
        self.inner.presence.is_present()
    }

    /// Current `dronte_present` immediately, then one item per change.
    pub fn presence_changes(&self) -> UnboundedReceiver<bool> {
        self.inner.presence.subscribe()
    }

    /// Stops serving: wakes the thread blocked in `ConnectNamedPipe`, cancels the I/O of every
    /// open connection (so their threads end too) and marks Dronte absent. Safe to call through
    /// an `Arc<LinkService>`; dropping the service does the same.
    pub fn stop(&self) {
        self.shutdown();
    }

    fn shutdown(&self) {
        self.inner.presence.dronte_gone();
        self.active.stop();
        let server = self
            .server
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(server) = server {
            server.stop();
        }
    }

    // ------------------------------------------------------------------------------------
    // Client towards Dronte
    // ------------------------------------------------------------------------------------

    /// Sends `kind` to Dronte on demand and returns its reply message (the one whose `id`
    /// echoes the request). Never executes SQL: it is a pure transport call.
    pub fn request(&self, kind: Message) -> Result<Message, LinkError> {
        let inner = &self.inner;
        let n = inner.next_id.fetch_add(1, Ordering::Relaxed);
        let hello_id = format!("selachi-hello-{n}");
        let request_id = format!("selachi-req-{n}");
        let result = client::exchange(
            &inner.config.dronte_pipe,
            &inner.config.app,
            &inner.config.version,
            &hello_id,
            &request_id,
            kind,
            inner.config.request_timeout,
        );
        // A protocol `error` reply still proves Dronte is there; anything else is a failure.
        let present = matches!(&result, Ok(_) | Err(LinkError::Remote { .. }));
        inner.presence.client_settled(present);
        result
    }

    /// Asks Dronte to open `sql` in a new tab. `connection` is only a suggested alias.
    pub fn open_in_dronte(&self, sql: &str, connection: Option<String>) -> Result<(), LinkError> {
        let reply = self.request(Message::OpenInDronte {
            sql: sql.to_string(),
            connection,
        })?;
        match reply {
            Message::Ack { .. } => Ok(()),
            other => Err(LinkError::UnexpectedReply(format!(
                "se esperaba ack a open_in_dronte y llegó {other:?}"
            ))),
        }
    }

    /// Asks Dronte to come to the front.
    pub fn focus(&self) -> Result<(), LinkError> {
        let reply = self.request(Message::Focus { context: None })?;
        match reply {
            Message::Ack { .. } => Ok(()),
            other => Err(LinkError::UnexpectedReply(format!(
                "se esperaba ack a focus y llegó {other:?}"
            ))),
        }
    }

    /// Tells Dronte a project was opened in Selachi and returns its link (if any).
    pub fn project_opened(&self, name: &str, path: &str) -> Result<ProjectLink, LinkError> {
        let reply = self.request(Message::ProjectOpened {
            name: name.to_string(),
            path: path.to_string(),
        })?;
        project_link_from(reply)
    }

    /// `@` autocomplete from Dronte's local cache (`mention_complete` → `mention_candidates`).
    pub fn mention_complete(&self, prefix: &str) -> Result<Vec<MentionCandidate>, LinkError> {
        let reply = self.request(Message::MentionComplete {
            prefix: prefix.to_string(),
        })?;
        match reply {
            Message::MentionCandidates { candidates } => Ok(candidates),
            other => Err(LinkError::UnexpectedReply(format!(
                "se esperaba mention_candidates y llegó {other:?}"
            ))),
        }
    }

    /// Card of one mention (`mention_query` → `mention_cards`). Never requests rows by itself.
    pub fn mention_query(&self, mention: &Mention) -> Result<MentionCard, LinkError> {
        let reply = self.request(Message::MentionQuery {
            mention: mention.clone(),
        })?;
        let mut cards = mention_cards_from(reply)?;
        if let Some(card) = cards.drain(..).next() {
            return Ok(card);
        }
        Ok(MentionCard {
            mention: mention.clone(),
            title: String::new(),
            subtitle: None,
            detail: None,
            status: Some(crate::message::mention_status::NOT_FOUND.to_string()),
            columns: Vec::new(),
            rows: Vec::new(),
            svg: None,
        })
    }

    /// Rows of a mention (`mention_rows` → `mention_cards`). Only call after the user allowed it.
    pub fn mention_rows(
        &self,
        mention: &Mention,
        max_rows: u32,
    ) -> Result<Vec<MentionCard>, LinkError> {
        let reply = self.request(Message::MentionRows {
            mention: mention.clone(),
            max_rows,
        })?;
        mention_cards_from(reply)
    }

    /// Checks SQL against Dronte's schema cache (`validate_sql` → `sql_validation`). Never executes.
    pub fn validate_sql(
        &self,
        sql: &str,
        connection: Option<String>,
    ) -> Result<(SqlStatus, Vec<SqlIssue>), LinkError> {
        let reply = self.request(Message::ValidateSql {
            sql: sql.to_string(),
            connection,
        })?;
        match reply {
            Message::SqlValidation { status, issues } => Ok((status, issues)),
            other => Err(LinkError::UnexpectedReply(format!(
                "se esperaba sql_validation y llegó {other:?}"
            ))),
        }
    }
}

fn mention_cards_from(reply: Message) -> Result<Vec<MentionCard>, LinkError> {
    match reply {
        Message::MentionCards { cards } => Ok(cards),
        other => Err(LinkError::UnexpectedReply(format!(
            "se esperaban mention_cards y llegó {other:?}"
        ))),
    }
}

fn project_link_from(reply: Message) -> Result<ProjectLink, LinkError> {
    match reply {
        Message::ProjectLink {
            connection_label,
            environment,
            env_file_detected,
        } => Ok(ProjectLink {
            connection_label,
            environment,
            env_file_detected,
        }),
        other => Err(LinkError::UnexpectedReply(format!(
            "se esperaba project_link y llegó {other:?}"
        ))),
    }
}

impl Drop for LinkService {
    fn drop(&mut self) {
        self.shutdown();
        self.active.stop();
    }
}

// ------------------------------------------------------------------------------------
// Server connection loop
// ------------------------------------------------------------------------------------

fn handle_connection(conn: &mut Connection, inner: &Inner) {
    let mut said_hello = false;
    let mut is_dronte = false;
    loop {
        let envelope = match conn.receive() {
            Ok(Some(envelope)) => envelope,
            Ok(None) => break,
            Err(error) => {
                send_codec_error(conn, &error);
                break;
            }
        };
        let Envelope { id, kind, .. } = envelope;
        match kind {
            Message::Hello { app, .. } => {
                said_hello = true;
                if app == "dronte" && !is_dronte {
                    is_dronte = true;
                    inner.presence.dronte_hello();
                }
                let reply = Envelope::new(
                    id,
                    Message::HelloAck {
                        app: inner.config.app.clone(),
                        version: inner.config.version.clone(),
                        pid: std::process::id(),
                    },
                );
                if conn.send(&reply).is_err() {
                    break;
                }
            }
            _ if !said_hello => {
                let _ = conn.send_error(
                    &id,
                    error_codes::INVALID_MESSAGE,
                    "the first message must be hello",
                );
                break;
            }
            Message::Ping => {
                if conn.send(&Envelope::new(id, Message::Pong)).is_err() {
                    break;
                }
            }
            Message::ListTargets => {
                if !answer_from_ui(conn, inner, id, LinkRequest::ListTargets) {
                    break;
                }
            }
            Message::SendAttachment { target, attachment } => {
                let request = LinkRequest::SendAttachment { target, attachment };
                if !answer_from_ui(conn, inner, id, request) {
                    break;
                }
            }
            Message::NewChat {
                title,
                project,
                agent,
                prompt,
                attachment,
            } => {
                let request = LinkRequest::NewChat(NewChatRequest {
                    title,
                    project,
                    agent,
                    prompt,
                    attachment,
                });
                if !answer_from_ui(conn, inner, id, request) {
                    break;
                }
            }
            Message::ContextChanged {
                connection_label,
                engine,
                environment,
                database,
            } => {
                let request = LinkRequest::ContextChanged(DronteContext {
                    connection_label,
                    engine,
                    environment,
                    database,
                });
                if !answer_from_ui(conn, inner, id, request) {
                    break;
                }
            }
            Message::QueryFinished {
                label,
                duration_ms,
                rows,
                ok,
                error_masked,
            } => {
                let request = LinkRequest::QueryFinished(QueryNotice {
                    label,
                    duration_ms,
                    rows,
                    ok,
                    error_masked,
                });
                if !answer_from_ui(conn, inner, id, request) {
                    break;
                }
            }
            Message::Focus { context } => {
                if !answer_from_ui(conn, inner, id, LinkRequest::Focus { context }) {
                    break;
                }
            }
            _ => {
                if conn
                    .send_error(
                        &id,
                        error_codes::INVALID_MESSAGE,
                        "unexpected message for the Selachi side",
                    )
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    if is_dronte {
        inner.presence.dronte_closed();
    }
}

/// Hands `request` to the UI thread and writes its reply. Returns `false` when the connection
/// broke while sending.
fn answer_from_ui(conn: &mut Connection, inner: &Inner, id: String, request: LinkRequest) -> bool {
    let reply = match ask_ui(inner, request.clone()) {
        Some(reply) => message_for(&request, reply),
        None => Message::Error {
            code: error_codes::INTERNAL.to_string(),
            message: format!("la interfaz no respondió a tiempo a {}", request.name()),
        },
    };
    conn.send(&Envelope::new(id, reply)).is_ok()
}

fn ask_ui(inner: &Inner, request: LinkRequest) -> Option<LinkReply> {
    let (call, rx) = UiCall::new(request);
    if inner.calls.unbounded_send(call).is_err() {
        return None;
    }
    rx.recv_timeout(inner.config.ui_timeout).ok()
}

fn send_codec_error(conn: &mut Connection, error: &CodecError) {
    let code = match error {
        CodecError::VersionMismatch { .. } => error_codes::VERSION_MISMATCH,
        CodecError::TooLarge { .. } => error_codes::MESSAGE_TOO_LARGE,
        _ => error_codes::INVALID_MESSAGE,
    };
    let _ = conn.send_error("0", code, &error.to_string());
}
