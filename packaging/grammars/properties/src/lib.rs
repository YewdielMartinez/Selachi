//! Selachi grammar plugin: Properties.
//!
//! The crate only exists to link `tree-sitter-properties` (whose C parser defines
//! `tree_sitter_properties`) into a `cdylib` that exports that symbol; see `build.rs`.

// Keeps the grammar crate (and its static parser library) in the link.
pub use tree_sitter_properties::LANGUAGE as GRAMMAR;
