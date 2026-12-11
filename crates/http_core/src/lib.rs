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
//! * [`curl`]: "copy as curl" text for a prepared request, and reading a `curl` command back into a
//!   [`Request`].
//!
//! The parser and the substitution engine never touch the network, which keeps the tests hermetic.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod assertions;
pub mod auth;
pub mod bruno;
pub mod client;
pub mod codegen;
pub mod curl;
pub mod edit;
pub mod env;
pub mod history;
pub mod import;
pub mod openapi;
pub mod parse;
pub mod postman;
pub mod vars;
pub mod yaml;

pub use assertions::{AssertOutcome, Assertion, JsonPath, ResponseView, evaluate_all};
pub use auth::{OAuth2, Token, TokenCache};
pub use bruno::import_bruno;
pub use codegen::{CodeFormat, to_fetch, to_python, to_reqwest};
pub use edit::{set_directives, set_header};
pub use client::{ClientOptions, HttpError, HttpResult, MAX_BODY_BYTES, PreparedRequest, execute};
pub use curl::{from_curl, to_curl};
pub use env::{
    ENV_FILE_NAMES, EnvKind, Environment, Environments, discover_postman_env_files,
    is_postman_env_path, load_env_file, load_environments, load_postman_env_file,
    load_project_environments, looks_secret, save_environment, save_postman_env, save_rest_env,
};
pub use history::{History, HistoryEntry, history_path};
pub use import::{Format, Imported, import_text, to_http};
pub use parse::{HttpFile, Request, Var, parse, rewrite_globals};
pub use postman::{
    looks_like_collection_prefix, parse_collection, save_collection_variables,
};
pub use vars::{Dynamic, Resolver, build_request, build_request_with, substitute, substitute_with};

#[cfg(test)]
mod tests;
