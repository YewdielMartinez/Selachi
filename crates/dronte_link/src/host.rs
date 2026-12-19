//! Types shared between the pipe threads and the UI thread.
//!
//! [`LinkHost`] is implemented by the app (on its UI thread). A pipe thread that needs the UI
//! pushes a [`UiCall`] through an unbounded channel and waits on a oneshot with a timeout; the
//! UI calls [`UiCall::dispatch`], which runs the matching [`LinkHost`] method and sends the
//! reply back.

use std::sync::mpsc::SyncSender;

use crate::message::{Attachment, ContextEnvironment, FocusContext, Message, Target};

/// Result of asking Dronte to link a project (answer to `project_opened`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectLink {
    /// Alias of the connection linked to the project, if any.
    pub connection_label: Option<String>,
    /// Environment of that connection (`unset` when there is no link).
    pub environment: ContextEnvironment,
    /// Dronte found connection data (`.env`, `appsettings.json`) it can offer to import.
    pub env_file_detected: bool,
}

/// Request from Dronte to open a new chat in Selachi with a prepared draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChatRequest {
    pub title: String,
    pub project: Option<String>,
    pub agent: Option<String>,
    pub prompt: Option<String>,
    pub attachment: Option<Attachment>,
}

/// Active connection context Dronte shared with Selachi (`context_changed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DronteContext {
    pub connection_label: String,
    pub engine: String,
    pub environment: ContextEnvironment,
    pub database: Option<String>,
}

/// Notice that a long query finished in Dronte (`query_finished`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryNotice {
    pub label: String,
    pub duration_ms: u64,
    pub rows: Option<u64>,
    pub ok: bool,
    /// Error already masked by Dronte (never carries credentials or literals).
    pub error_masked: Option<String>,
}

/// Requests that must run on the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkRequest {
    ListTargets,
    SendAttachment {
        target: String,
        attachment: Attachment,
    },
    NewChat(NewChatRequest),
    ContextChanged(DronteContext),
    QueryFinished(QueryNotice),
    Focus {
        context: Option<FocusContext>,
    },
}

impl LinkRequest {
    /// Human-readable name, for logs and diagnostics.
    pub fn name(&self) -> &'static str {
        match self {
            LinkRequest::ListTargets => "list_targets",
            LinkRequest::SendAttachment { .. } => "send_attachment",
            LinkRequest::NewChat(_) => "new_chat",
            LinkRequest::ContextChanged(_) => "context_changed",
            LinkRequest::QueryFinished(_) => "query_finished",
            LinkRequest::Focus { .. } => "focus",
        }
    }
}

/// Answer the UI gives to a [`LinkRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkReply {
    Targets(Vec<Target>),
    Ack {
        detail: Option<String>,
    },
    Error {
        /// One of [`crate::error_codes`], e.g. `unknown_target` or `permission_denied`.
        code: String,
        message: String,
    },
}

impl LinkReply {
    /// Convenience for an `ack` without detail.
    pub fn ok() -> Self {
        LinkReply::Ack { detail: None }
    }

    /// Convenience for an `ack` with a detail line.
    pub fn ack(detail: impl Into<String>) -> Self {
        LinkReply::Ack {
            detail: Some(detail.into()),
        }
    }

    /// Convenience for a protocol error.
    pub fn error(code: &str, message: impl Into<String>) -> Self {
        LinkReply::Error {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

/// A pending request handed to the UI thread. Dropping it unanswered makes the waiting pipe
/// thread report `error internal`.
#[derive(Debug)]
pub struct UiCall {
    request: LinkRequest,
    reply: SyncSender<LinkReply>,
}

impl UiCall {
    pub(crate) fn new(request: LinkRequest) -> (Self, std::sync::mpsc::Receiver<LinkReply>) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        (UiCall { request, reply: tx }, rx)
    }

    /// What the UI is asked to do.
    pub fn request(&self) -> &LinkRequest {
        &self.request
    }

    /// Runs the matching [`LinkHost`] method and sends its reply to the waiting pipe thread.
    pub fn dispatch(self, host: &mut dyn LinkHost) {
        let reply = match &self.request {
            LinkRequest::ListTargets => LinkReply::Targets(host.list_targets()),
            LinkRequest::SendAttachment { target, attachment } => {
                host.send_attachment(target, attachment.clone())
            }
            LinkRequest::NewChat(request) => host.new_chat(request.clone()),
            LinkRequest::ContextChanged(context) => {
                host.context_changed(context.clone());
                LinkReply::ok()
            }
            LinkRequest::QueryFinished(notice) => {
                host.query_finished(notice.clone());
                LinkReply::ok()
            }
            LinkRequest::Focus { context } => {
                host.focus(context.clone());
                LinkReply::ok()
            }
        };
        self.answer(reply);
    }

    /// Sends an explicit reply (for UIs that handle requests without [`LinkHost`]).
    pub fn answer(self, reply: LinkReply) {
        let _ = self.reply.send(reply);
    }
}

/// UI side of the bridge: the app implements this trait and runs it on its UI thread.
pub trait LinkHost {
    /// Open chats of Selachi, in display order.
    fn list_targets(&mut self) -> Vec<Target>;
    /// Puts the attachment in the draft of `target` (never sends it). Answers `ack` or an
    /// `error` (`unknown_target`, `permission_denied` when the user cancels a production result).
    fn send_attachment(&mut self, target: &str, attachment: Attachment) -> LinkReply;
    /// Opens a new chat with the draft prepared (`ack` with the new chat id in `detail`).
    fn new_chat(&mut self, request: NewChatRequest) -> LinkReply;
    /// Dronte's active connection context changed.
    fn context_changed(&mut self, context: DronteContext);
    /// A long query finished in Dronte.
    fn query_finished(&mut self, notice: QueryNotice);
    /// Dronte asks Selachi to come to the front, optionally with a SQL snippet to offer.
    fn focus(&mut self, context: Option<FocusContext>);
}

/// Builds the [`Message`] reply for `request` from the UI's `reply`.
pub(crate) fn message_for(request: &LinkRequest, reply: LinkReply) -> Message {
    match reply {
        LinkReply::Targets(targets) => match request {
            LinkRequest::ListTargets => Message::Targets { targets },
            _ => internal_error(request),
        },
        LinkReply::Ack { detail } => match request {
            LinkRequest::SendAttachment { .. } | LinkRequest::NewChat(_) => Message::Ack { detail },
            LinkRequest::ContextChanged(_)
            | LinkRequest::QueryFinished(_)
            | LinkRequest::Focus { .. } => Message::Ack { detail },
            LinkRequest::ListTargets => internal_error(request),
        },
        LinkReply::Error { code, message } => Message::Error { code, message },
    }
}

pub(crate) fn internal_error(request: &LinkRequest) -> Message {
    Message::Error {
        code: crate::message::error_codes::INTERNAL.to_string(),
        message: format!("respuesta inesperada para {}", request.name()),
    }
}
