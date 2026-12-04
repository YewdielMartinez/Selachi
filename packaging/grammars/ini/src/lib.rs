//! Selachi grammar plugin: INI.
//!
//! The crate only exists to link `tree-sitter-ini` (whose C parser defines
//! `tree_sitter_ini`) into a `cdylib` that exports that symbol; see `build.rs`.

// Keeps the grammar crate (and its static parser library) in the link.
pub use tree_sitter_ini::LANGUAGE as GRAMMAR;
