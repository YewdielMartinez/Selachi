//! Selachi side of the Dronte <-> Selachi bridge (protocol `docs/puente.md`, revision 1.2).
//!
//! No GPUI, no async runtime and no database host, user or password in any type:
//! - [`message`]: protocol types (`Envelope`, `Message`, `Attachment`, `Target`, ...), an own copy
//!   of `dronte_bridge_proto::message`.
//! - [`codec`]: one UTF-8 JSON object per line, 8 MiB limit, CRLF tolerant.
//! - [`pipe`]: pipe names and the Windows named-pipe server/client primitives (protected DACL:
//!   owner and SYSTEM only).
//! - [`LinkService`]: server on `\\.\pipe\selachi-bridge-<user>` (blocking accept thread,
//!   up to 16 connections, UI work through a channel with a oneshot and a 5 s timeout) plus the
//!   on-demand client to `\\.\pipe\dronte-bridge-<user>` and the `dronte_present` state.
//! - [`LinkHost`]: trait the app implements on its UI thread.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod codec;
pub mod host;
pub mod message;
pub mod pipe;

mod client;
mod error;
mod presence;
mod requests;
mod service;

pub use codec::{decode_line, encode_line, read_message, write_message, CodecError};
pub use error::LinkError;
pub use host::{
    DronteContext, LinkHost, LinkReply, LinkRequest, NewChatRequest, ProjectLink, QueryNotice,
    UiCall,
};
pub use message::{
    error_codes, mention_status, Attachment, ContextEnvironment, EntityIssue, EntityReport,
    Envelope, Environment, FocusContext, Mention, MentionCandidate, MentionCard, Message,
    SchemaConnection, SchemaDatabase, SchemaTable, SqlIssue, SqlStatus, Target, MAX_MESSAGE_BYTES,
    PROTOCOL_VERSION,
};
pub use service::{LinkConfig, LinkService, REQUEST_TIMEOUT, UI_TIMEOUT};
