//! Selachi grammar plugin: Makefile.
//!
//! The crate only exists to link `tree-sitter-make` (whose C parser defines
//! `tree_sitter_make`) into a `cdylib` that exports that symbol; see `build.rs`.

// Keeps the grammar crate (and its static parser library) in the link.
pub use tree_sitter_make::LANGUAGE as GRAMMAR;
