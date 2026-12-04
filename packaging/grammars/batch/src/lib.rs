//! Selachi grammar plugin: Batch.
//!
//! The crate only exists to link `tree-sitter-batch` (whose C parser defines
//! `tree_sitter_batch`) into a `cdylib` that exports that symbol; see `build.rs`.

// Keeps the grammar crate (and its static parser library) in the link.
pub use tree_sitter_batch::LANGUAGE as GRAMMAR;
