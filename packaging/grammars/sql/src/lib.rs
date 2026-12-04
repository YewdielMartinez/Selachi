//! Selachi grammar plugin: SQL.
//!
//! The crate only exists to link `tree-sitter-sequel` (whose C parser defines
//! `tree_sitter_sql`) into a `cdylib` that exports that symbol; see `build.rs`.

// Keeps the grammar crate (and its static parser library) in the link.
pub use tree_sitter_sequel::LANGUAGE as GRAMMAR;
