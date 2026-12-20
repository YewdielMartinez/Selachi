//! Smart tint: which parts of a line of terminal output deserve a subtle colour.
//!
//! [`classify`] looks at the text of one row (no state between rows, so the result can be cached
//! by the row's content hash) and says, per byte, whether it is an error, a warning, a success, a
//! secondary detail or something clickable (path, URL). The renderer applies the answer **only
//! to cells the program left uncoloured** (see `CellFlags::default_fg`), so an ANSI colour set by
//! the program is never overridden.
//!
//! Recognised: keywords at the start of a line or as tokens (`error`, `Error:`, `ERR!`, `FAILED`,
//! `fatal`, `warning`, `WARN`, `deprecated`, `PASS`, `ok`, `Done`, `✓`, `✗`...), file paths with
//! `:line:col`, URLs, git status and diff markers, durations and sizes, HTTP status codes in
//! request logs, stack-trace frames (PHP, Node, Rust, Python, Go) and the conventions of
//! Composer, `php artisan`, PHPUnit, npm / pnpm, Vitest, `tsc` and `cargo`.
//!
//! Typed commands ([`classify_command`]) are a separate entry point: the caller knows where the
//! command starts (after the prompt, from the shell's OSC 133 `B` mark), so the words of the line
//! are read as a command line instead: the program, its subcommands, flags and quoted arguments.
//! Numbers, ids and plain arguments keep the text colour.
//!
//! Cost: one pass over the tokens of the line, no regular expressions and no allocation besides
//! the token list; rows without any word-like content return immediately.

mod classify;
mod helpers;
mod rules;

#[cfg(test)]
mod tests;

pub use classify::*;

type Tok = (usize, usize);

struct Classifier<'a> {
    text: &'a str,
    out: &'a mut Vec<Option<Tint>>,
    toks: &'a [Tok],
}

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// Extensions that make a bare `name.ext` (no folder, no line number) look like a file.
const KNOWN_EXT: [&str; 41] = [
    "rs", "php", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "java", "json", "toml",
    "yaml", "yml", "md", "css", "scss", "html", "vue", "svelte", "astro", "ps1", "sh", "bat",
    "cmd", "cs", "cpp", "c", "h", "rb", "xml", "sql", "env", "ini", "lock", "kt", "swift", "dart",
    "twig", "dll",
];

const ERRNO: [&str; 13] = [
    "ENOENT",
    "EACCES",
    "EPERM",
    "EADDRINUSE",
    "ECONNREFUSED",
    "ECONNRESET",
    "ETIMEDOUT",
    "ELIFECYCLE",
    "EEXIST",
    "ENOTFOUND",
    "ERESOLVE",
    "EISDIR",
    "ENOTDIR",
];
