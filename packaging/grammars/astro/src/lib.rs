//! Selachi grammar plugin: Astro.
//!
//! The crate only exists to link `tree-sitter-astro-next` (whose C parser defines
//! `tree_sitter_astro`) into a `cdylib` that exports that symbol; see `build.rs`.
//!
//! An `.astro` file is HTML with a `---` TypeScript frontmatter, `{expressions}`, and
//! `<script>` / `<style>` islands. The plugin's injections hand those to the TypeScript
//! plugin and to the compiled-in CSS grammar.

// Keeps the grammar crate (and its static parser library) in the link.
pub use tree_sitter_astro_next::LANGUAGE as GRAMMAR;
