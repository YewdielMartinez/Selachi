//! `term_core`: a UI-agnostic terminal session engine.
//!
//! Wraps `alacritty_terminal` (its VT emulator; the ConPTY child is created by this crate so that
//! it can be born inside a Job Object, see [`SpawnOptions`]) and exposes sessions, snapshots of the
//! visible viewport with resolved colors, and xterm key encoding. No GUI dependencies.
//!
//! Shell integration: the default PowerShell is started with a script that reports its working
//! directory (OSC 7) and prompt marks (OSC 133), surfaced as [`SessionEvent::Cwd`] and
//! [`SessionEvent::CommandFinished`].
//!
//! Typical use: [`Session::spawn`], then on every [`SessionEvent::Wakeup`] call
//! [`Session::snapshot`] and repaint; forward key presses through [`encode_key`] into
//! [`Session::write`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod agent;
mod block;
mod color;
#[cfg(windows)]
mod conpty;
mod context;
mod keys;
mod osc;
mod pty_loop;
mod redact;
mod session;
mod shell;
mod snapshot;
mod tint;

pub use agent::{AgentContext, LongCommandPolicy, agent_context, should_notify};
pub use block::{AbsLine, Block, BlockId, BlockState, CommandOrigin, MAX_BLOCKS};
pub use context::{BlockSnapshot, last_failed_block, last_finished_block};
pub use color::{Palette, Rgb8, indexed_color};
pub use keys::{KeyInput, encode_key};
pub use redact::{REDACTED, redact};
pub use session::{
    DEFAULT_PARENT_PERMISSION, ENV_PARENT_PERMISSION, ENV_PARENT_TAB, JobAttachment, SelectionKind,
    Session, SessionConfig, SessionEvent, SpawnOptions, TermError, parent_env,
};
pub use shell::{
    PWSH_INTEGRATION, default_shell, install_pwsh_integration, program_exists,
    pwsh_integration_args,
};
pub use snapshot::{CellFlags, CellView, CommandInput, Selected, Snapshot};
pub use tint::{Tint, classify as classify_tint, classify_command as classify_command_tint};
