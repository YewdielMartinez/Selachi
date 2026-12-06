//! `http_core`: the shared HTTP core of the Selachi ecosystem (docs/ECOSISTEMA.md 5.5 API Runner
//! and 8). Pure logic, no UI:
//!
//! * [`parse`]: `.http` / `.rest` files in the VS Code REST Client shape (requests split by
//!   `###`, `# @name`, method + URL, headers, body, `@var = value`).
//! * [`env`]: `http-env.json` / `http-client.env.json` environments (with `$shared`).
//! * [`vars`]: `{{var}}`, `{{$timestamp}}`, `{{$guid}}` and `{{$randomInt a b}}` substitution,
//!   including recursive variables, plus turning a parsed request into a [`PreparedRequest`].
//! * [`client`]: a small cancellable client (rustls, whole-request timeout, bounded redirects and a
//!   10 MB response cap). No request is ever made here outside [`client::execute`].
//! * [`history`]: the local run log, with every `Authorization` value masked before it reaches the
//!   disk (and [`secrets_core::redact`] applied on top).
//! * [`curl`]: "copy as curl" text for a prepared request.
//!
//! The parser and the substitution engine never touch the network, which keeps the tests hermetic.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod client;
pub mod curl;
pub mod env;
pub mod history;
pub mod parse;
pub mod vars;

pub use client::{ClientOptions, HttpError, HttpResult, MAX_BODY_BYTES, PreparedRequest, execute};
pub use curl::to_curl;
pub use env::{ENV_FILE_NAMES, Environment, Environments, load_env_file, load_environments};
pub use history::{History, HistoryEntry, history_path};
pub use parse::{HttpFile, Request, Var, parse};
pub use vars::{Dynamic, Resolver, build_request, build_request_with, substitute, substitute_with};

#[cfg(test)]
mod tests;
