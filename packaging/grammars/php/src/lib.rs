//! Selachi grammar plugin: PHP.
//!
//! The crate only exists to link `tree-sitter-php` (whose C parser defines
//! `tree_sitter_php`) into a `cdylib` that exports that symbol; see `build.rs`.
//!
//! `tree-sitter-php` ships two grammars: `php` (a whole `.php` file: HTML text with
//! `<?php ... ?>` islands, the text nodes are injected as HTML) and `php_only` (bare PHP
//! code without the open tag, for hosts that embed PHP inside another language). Selachi
//! opens `.php` files, so the plugin is the full `php` grammar.

// Keeps the grammar crate (and its static parser library) in the link.
pub use tree_sitter_php::LANGUAGE_PHP as GRAMMAR;
