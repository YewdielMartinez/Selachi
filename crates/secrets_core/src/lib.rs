//! `secrets_core`: the shared secrets core of the Selachi ecosystem (docs/ECOSISTEMA.md 5.3 envkit
//! and 8). Pure logic, no UI:
//!
//! * [`env_file`]: parser of `.env` files (comments, `export`, quotes, multi-line values).
//! * [`compare`]: key-level comparison of `.env`, `.env.example` and `.env.local` (missing / extra).
//! * [`files`]: finding the `.env*` files of a folder, templates, and the variables a terminal
//!   of a project starts with.
//! * [`git`]: whether git ignores a file, whether it is tracked, and adding it to `.gitignore`.
//! * [`redact`]: secret redaction (reuses `store::redact`) and the masked display value.
//!
//! Values are secrets: nothing here logs them, and their `Debug` output shows lengths only.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod compare;
pub mod env_file;
pub mod files;
pub mod git;
pub mod redact;

pub use compare::{Comparison, FileKeys, Gap, GapKind, KeyRow, compare};
pub use env_file::{EnvEntry, ParseIssue, ParsedEnv, parse};
pub use files::{env_file_names, is_template, project_vars, read_env};
pub use git::{GitIgnore, GitState, append_gitignore_line, git_state, gitignore_target};
pub use redact::{MASK, redact, redact_with_env};
