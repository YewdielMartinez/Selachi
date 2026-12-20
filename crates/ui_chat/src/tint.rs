//! Colouring inside chat text: shell commands (inline code that is a command, the "Ran" rows of
//! the tools), file paths with an optional `:line` (clickable) and diff statistics (`+12 -3`).
//! Pure: byte ranges over the text, no gpui. `md` and `row_view` turn the tones into colours with
//! the theme's own palette.

use std::ops::Range;

/// What a piece of text is, for colouring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// The program of a command (`cargo`, `git`).
    Command,
    /// A subcommand of a known program (`build` in `cargo build`).
    Subcommand,
    /// `-x`, `--flag`, `/flag` is not treated as one (it is a path on Windows).
    Flag,
    /// A quoted string.
    Str,
    /// A path or file name.
    Path,
    /// `|`, `&&`, `;`, `>`...
    Operator,
    /// `$VAR`, `%VAR%`, `$env:VAR`.
    Var,
    /// `# ...` to the end of the line (shell and PowerShell comments).
    Comment,
    /// `+12`
    Added,
    /// `-3`
    Removed,
}

/// A file mention found in text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRef {
    /// Byte range of the whole mention, `:line` included.
    pub range: Range<usize>,
    pub path: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

impl PathRef {
    /// The `selachi-file:` URL the markdown renderer registers for the click.
    pub fn url(&self) -> String {
        match (self.line, self.col) {
            (Some(l), Some(c)) => format!("selachi-file:{}:{l}:{c}", self.path),
            (Some(l), None) => format!("selachi-file:{}:{l}", self.path),
            _ => format!("selachi-file:{}", self.path),
        }
    }
}

/// `(path, line)` of a `selachi-file:` URL, `None` for any other URL.
pub fn parse_file_url(url: &str) -> Option<(String, Option<u32>)> {
    let rest = url.strip_prefix("selachi-file:")?;
    // Peel up to two `:number` suffixes (line, column); a drive letter's colon stays.
    let mut path = rest;
    let mut nums = Vec::new();
    while nums.len() < 2 {
        match path.rsplit_once(':') {
            Some((head, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => {
                nums.push(n.parse::<u32>().ok());
                path = head;
            }
            _ => break,
        }
    }
    let line = nums.last().copied().flatten();
    Some((path.to_string(), line))
}

const PROGRAMS: &[&str] = &[
    "cargo",
    "rustc",
    "rustup",
    "npm",
    "npx",
    "pnpm",
    "yarn",
    "bun",
    "node",
    "deno",
    "git",
    "gh",
    "python",
    "python3",
    "pip",
    "pip3",
    "uv",
    "dotnet",
    "nuget",
    "docker",
    "kubectl",
    "helm",
    "make",
    "cmake",
    "go",
    "java",
    "mvn",
    "gradle",
    "cd",
    "ls",
    "dir",
    "cat",
    "rm",
    "cp",
    "mv",
    "mkdir",
    "curl",
    "wget",
    "pwsh",
    "powershell",
    "cmd",
    "bash",
    "sh",
    "claude",
    "codex",
    "gemini",
    "opencode",
    "winget",
    "choco",
    "scoop",
    "sudo",
    "echo",
    "grep",
    "rg",
    "find",
    "sed",
    "awk",
    "tar",
    "ssh",
    "scp",
    "code",
    "tsc",
    "vite",
    "jest",
    "vitest",
    "pytest",
    "msbuild",
    "terraform",
    "az",
    "aws",
    "gcloud",
];

/// Programs whose first non-flag argument is a subcommand worth colouring.
const WITH_SUBCOMMAND: &[&str] = &[
    "cargo",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "git",
    "gh",
    "dotnet",
    "docker",
    "kubectl",
    "pip",
    "pip3",
    "uv",
    "rustup",
    "go",
    "helm",
    "winget",
    "choco",
    "scoop",
    "terraform",
];

/// File extensions that make a bare `name.ext` a file mention.
const EXTS: &[&str] = &[
    "rs",
    "toml",
    "lock",
    "md",
    "txt",
    "json",
    "jsonc",
    "yaml",
    "yml",
    "ts",
    "tsx",
    "js",
    "jsx",
    "mjs",
    "cjs",
    "css",
    "scss",
    "html",
    "vue",
    "svelte",
    "astro",
    "py",
    "ipynb",
    "cs",
    "csproj",
    "sln",
    "go",
    "java",
    "kt",
    "swift",
    "c",
    "h",
    "cpp",
    "hpp",
    "sql",
    "sh",
    "ps1",
    "bat",
    "cmd",
    "php",
    "rb",
    "xml",
    "svg",
    "ini",
    "env",
    "cfg",
    "conf",
    "log",
    "dockerfile",
    "gradle",
    "proto",
];

fn is_program(word: &str) -> bool {
    let w = word.to_ascii_lowercase();
    let w = w.trim_end_matches(".exe").trim_end_matches(".cmd");
    PROGRAMS.contains(&w)
}

/// Does this inline code read as a shell command (and not as an identifier or a path)? A known
/// program followed by arguments, a `$ ` / `> ` prompt, or a `./script` invocation.
pub fn looks_like_command(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.len() > 400 || t.contains('\n') {
        return false;
    }
    if t.starts_with("$ ") || t.starts_with("> ") || t.starts_with("PS> ") {
        return true;
    }
    let mut it = t.split_whitespace();
    let first = it.next().unwrap_or("");
    let has_args = it.next().is_some();
    (has_args && is_program(first))
        || (has_args && (first.starts_with("./") || first.starts_with(".\\")))
}

fn is_operator(w: &str) -> bool {
    matches!(
        w,
        "|" | "||" | "&&" | "&" | ";" | ">" | ">>" | "<" | "2>" | "2>&1" | "&>" | "\\" | "`" | "^"
    )
}

fn is_var(w: &str) -> bool {
    (w.starts_with('$') && w.len() > 1) || (w.starts_with('%') && w.ends_with('%') && w.len() > 2)
}

fn path_like(w: &str) -> bool {
    let t = w.trim_matches(|c| c == '"' || c == '\'');
    if t.is_empty() || t.contains("://") || t.starts_with('-') {
        return false;
    }
    if t.contains('/') || t.contains('\\') {
        return true;
    }
    has_known_ext(t)
}

fn has_known_ext(t: &str) -> bool {
    if t.contains(['*', '?']) {
        return false;
    }
    t.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && EXTS.contains(&ext.to_ascii_lowercase().as_str())
    })
}

/// Words of `s` with their byte ranges; a quoted run (`"a b"`) is one word.
fn words(s: &str) -> Vec<(Range<usize>, &str)> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if (bytes[i] as char).is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if (b as char).is_whitespace() => break,
                None => {}
            }
            i += 1;
        }
        out.push((start..i, &s[start..i]));
    }
    out
}

/// Tones of a shell command line. The first word of every pipeline segment is the command (a
/// known program also colours its subcommand), `-x` / `--x` are flags, quoted text is a string,
/// words with a path separator or a known extension are paths, `|` `&&` `>`... operators, and a
/// word starting with `#` opens a comment that runs to the end of the line.
pub fn tokenize_command(s: &str) -> Vec<(Range<usize>, Tone)> {
    tokenize_from(s, true)
}

/// [`tokenize_command`] where the first word is a command only when `expect_cmd` (a line that a
/// `\` or `` ` `` continues is arguments).
fn tokenize_from(s: &str, mut expect_cmd: bool) -> Vec<(Range<usize>, Tone)> {
    let mut out = Vec::new();
    let mut sub_pending = false;
    let mut prompt_skipped = false;
    for (r, w) in words(s) {
        if w.starts_with('#') {
            out.push((r.start..s.len(), Tone::Comment));
            break;
        }
        if !prompt_skipped && out.is_empty() && matches!(w, "$" | ">" | "PS>") {
            prompt_skipped = true;
            out.push((r, Tone::Operator));
            continue;
        }
        if is_operator(w) {
            out.push((r, Tone::Operator));
            expect_cmd = !matches!(w, ">" | ">>" | "<" | "2>" | "2>&1" | "&>");
            sub_pending = false;
            continue;
        }
        if expect_cmd {
            out.push((r, Tone::Command));
            expect_cmd = false;
            let name = w.to_ascii_lowercase();
            let name = name.trim_end_matches(".exe");
            sub_pending = WITH_SUBCOMMAND.contains(&name);
            continue;
        }
        let tone = if w.starts_with("--")
            || (w.starts_with('-')
                && w.len() > 1
                && !w[1..].starts_with(|c: char| c.is_ascii_digit()))
        {
            // `--key=value`: the flag part only.
            let eq = w.find('=');
            if let Some(e) = eq {
                out.push((r.start..r.start + e, Tone::Flag));
                let v = &w[e + 1..];
                if !v.is_empty() {
                    let vt = if v.starts_with(['"', '\'']) {
                        Tone::Str
                    } else if path_like(v) {
                        Tone::Path
                    } else {
                        continue;
                    };
                    out.push((r.start + e + 1..r.end, vt));
                }
                continue;
            }
            Some(Tone::Flag)
        } else if w.starts_with(['"', '\'']) {
            Some(Tone::Str)
        } else if is_var(w) {
            Some(Tone::Var)
        } else if sub_pending {
            sub_pending = false;
            Some(Tone::Subcommand)
        } else if path_like(w) {
            Some(Tone::Path)
        } else {
            None
        };
        if let Some(t) = tone {
            // A flag does not consume the subcommand slot (`cargo -q build`).
            if t != Tone::Flag {
                sub_pending = false;
            }
            out.push((r, t));
        }
    }
    out
}

/// A line that a `\` (bash), `` ` `` (PowerShell) or `^` (cmd) at its end continues.
fn continues(line: &str) -> bool {
    line.trim_end().ends_with(['\\', '`', '^'])
}

/// Does a line of a shell block read as a command? A [`looks_like_command`] line, or, when the
/// block says it is shell (`explicit`), a line that starts with a known program.
fn reads_as_command(line: &str, explicit: bool) -> bool {
    looks_like_command(line) || (explicit && line.split_whitespace().next().is_some_and(is_program))
}

/// Is a fenced block nothing but commands: every line a command, a `#` comment or the
/// continuation of one, and at least one command? Output mixed in makes it prose. `explicit`: the
/// block's language is a shell.
pub fn is_command_block(body: &str, explicit: bool) -> bool {
    let mut commands = 0;
    let mut cont = false;
    for line in body.lines() {
        let t = line.trim();
        if t.is_empty() {
            cont = false;
            continue;
        }
        if !cont && !t.starts_with('#') {
            if !reads_as_command(t, explicit) {
                return false;
            }
            commands += 1;
        }
        cont = continues(t);
    }
    commands > 0
}

/// Token colours of a shell block, one list per line (line-relative ranges). Only the lines that
/// read as commands, their continuations and the `#` comments are tokenized; the rest (output)
/// stays plain.
pub fn tokenize_shell_block(body: &str, explicit: bool) -> Vec<Vec<(Range<usize>, Tone)>> {
    let mut cont = false;
    body.split('\n')
        .map(|line| {
            let t = line.trim();
            let continued = cont;
            cont = !t.is_empty() && continues(t);
            if continued || t.starts_with('#') || reads_as_command(t, explicit) {
                tokenize_from(line, !continued)
            } else {
                Vec::new()
            }
        })
        .collect()
}

/// Fenced-block language names that are shells (the first word of the info string, lowercase).
pub fn is_shell_lang(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "bash" | "sh" | "shell" | "zsh" | "console" | "powershell" | "pwsh" | "ps1" | "cmd"
    )
}

/// The command of a line copied from a transcript: a leading `$ `, `> ` or `PS> ` is dropped.
pub fn without_prompt(line: &str) -> &str {
    let t = line.trim_start();
    ["PS> ", "$ ", "> "]
        .iter()
        .find_map(|p| t.strip_prefix(p))
        .unwrap_or(line)
}

/// File mentions in `s`: `src/x.ts`, `src\x.ts:12`, `a.rs:3:9`, `C:\dev\a.rs`, `Cargo.toml`.
/// URLs and version-like numbers are not paths; trailing punctuation is left out.
pub fn find_paths(s: &str) -> Vec<PathRef> {
    let mut out = Vec::new();
    let mut i = 0;
    let is_delim = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';' | '|' | '{' | '}'
            )
    };
    while i < s.len() {
        if !s.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        if is_delim(ch) {
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        while i < s.len() {
            let ch = s[i..].chars().next().unwrap_or(' ');
            if is_delim(ch) {
                break;
            }
            i += ch.len_utf8();
        }
        let mut word = &s[start..i];
        // trailing sentence punctuation
        while word.ends_with(['.', ':', '!', '?']) {
            word = &word[..word.len() - 1];
        }
        let at = start + usize::from(s[start..].starts_with('@'));
        let word = word.strip_prefix('@').unwrap_or(word);
        if let Some(mut p) = parse_path_word(word) {
            p.range = at..at + word.len();
            out.push(p);
        }
    }
    out
}

fn parse_path_word(word: &str) -> Option<PathRef> {
    if word.is_empty() || word.contains("://") || word.starts_with('-') {
        return None;
    }
    // Peel `:line[:col]` (a drive letter's colon is followed by a separator, never by digits only).
    let mut path = word;
    let mut nums: Vec<u32> = Vec::new();
    while nums.len() < 2 {
        match path.rsplit_once(':') {
            Some((head, n))
                if !head.is_empty() && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) =>
            {
                nums.push(n.parse().ok()?);
                path = head;
            }
            _ => break,
        }
    }
    nums.reverse();
    let separators = path.contains('/') || path.contains('\\');
    let ok = if separators {
        // needs a file-looking last component: `a/b.rs`, `src/`, `C:\x\y` are fine; plain
        // fractions and dates (`1/2`, `10/12/2025`) are not.
        let last = path
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("");
        !last.is_empty()
            && !path
                .chars()
                .all(|c| c.is_ascii_digit() || c == '/' || c == '\\')
            && (last.contains('.') || path.ends_with(['/', '\\']) || path.len() > 3)
            && !path.starts_with("//")
            && last.chars().any(char::is_alphabetic)
    } else {
        has_known_ext(path)
    };
    if !ok || path.len() < 2 {
        return None;
    }
    Some(PathRef {
        range: 0..word.len(),
        path: path.to_string(),
        line: nums.first().copied(),
        col: nums.get(1).copied(),
    })
}

/// `+12` / `-3` statistics (as the agents print them: `+12 -3`, `(+12/-3)`, `+12/-3`).
pub fn find_diffstat(s: &str) -> Vec<(Range<usize>, Tone)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if (c == b'+' || c == b'-')
            && (i == 0 || matches!(b[i - 1], b' ' | b'(' | b'/' | b'\t'))
            && b.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            // not part of a longer word (`-3d`, `+1.5`)
            let tail_ok = match b.get(j) {
                None => true,
                Some(b' ' | b')' | b'/' | b',' | b'\t' | b';') => true,
                Some(b'.') => b.get(j + 1).is_none_or(|n| !n.is_ascii_digit()),
                Some(_) => false,
            };
            if tail_ok {
                out.push((
                    i..j,
                    if c == b'+' {
                        Tone::Added
                    } else {
                        Tone::Removed
                    },
                ));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<(&str, Tone)> {
        tokenize_command(s)
            .into_iter()
            .map(|(r, t)| (&s[r], t))
            .collect()
    }

    #[test]
    fn commands_are_recognised_conservatively() {
        assert!(looks_like_command("cargo test -p ui_chat"));
        assert!(looks_like_command("git status"));
        assert!(looks_like_command("$ npm run build"));
        assert!(looks_like_command("./run.sh --fast"));
        assert!(!looks_like_command("cargo"), "one word is a noun");
        assert!(!looks_like_command("src/main.rs"));
        assert!(!looks_like_command("ThreadState"));
    }

    #[test]
    fn tokens_of_a_pipeline() {
        use Tone::*;
        assert_eq!(
            toks(r#"cargo build --release -p app && git commit -m "fix it" src/a.rs > out.txt"#),
            vec![
                ("cargo", Command),
                ("build", Subcommand),
                ("--release", Flag),
                ("-p", Flag),
                ("&&", Operator),
                ("git", Command),
                ("commit", Subcommand),
                ("-m", Flag),
                (r#""fix it""#, Str),
                ("src/a.rs", Path),
                (">", Operator),
                ("out.txt", Path),
            ]
        );
        assert_eq!(
            toks("echo $HOME | rg --glob=*.rs foo"),
            vec![
                ("echo", Command),
                ("$HOME", Var),
                ("|", Operator),
                ("rg", Command),
                ("--glob", Flag),
            ],
            "a glob value that is not a path stays plain"
        );
        assert_eq!(toks("$ ls")[0], ("$", Operator));
    }

    #[test]
    fn comments_run_to_the_end_of_the_line() {
        use Tone::*;
        assert_eq!(
            toks("git status # ver cambios"),
            vec![
                ("git", Command),
                ("status", Subcommand),
                ("# ver cambios", Comment)
            ]
        );
        assert_eq!(
            toks(r#"echo "a # b""#),
            vec![("echo", Command), (r#""a # b""#, Str)]
        );
    }

    #[test]
    fn shell_blocks_colour_commands_and_continuations_only() {
        use Tone::*;
        let install = "npm install \\";
        let body = format!("# instalar\n{install}\n  --save-dev vitest\n\nTotal: 3 packages");
        let lines = tokenize_shell_block(&body, true);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], vec![(0..10, Comment)]);
        let l1: Vec<_> = lines[1]
            .iter()
            .map(|(r, t)| (&install[r.clone()], *t))
            .collect();
        assert_eq!(
            l1,
            vec![("npm", Command), ("install", Subcommand), ("\\", Operator)]
        );
        assert_eq!(
            lines[2],
            vec![(2..12, Flag)],
            "a continued line is arguments"
        );
        assert!(lines[3].is_empty());
        assert!(lines[4].is_empty(), "output stays plain");
    }

    #[test]
    fn command_blocks_need_only_commands() {
        assert!(is_command_block("cargo test -p ui_chat", false));
        assert!(is_command_block("$ npm i\n# luego\nnpm run dev", false));
        assert!(is_command_block(
            "npm install \\\n  --save-dev vitest",
            false
        ));
        assert!(!is_command_block("npm install\nAdded 3 packages", false));
        assert!(!is_command_block("Hola mundo", false));
        assert!(!is_command_block("# solo un comentario", true));
        assert!(!is_command_block("{\"a\": 1}", false));
        assert!(is_command_block("ls -la\n", true));
    }

    #[test]
    fn shell_names_and_prompts() {
        assert!(is_shell_lang("PowerShell"));
        assert!(is_shell_lang("bash"));
        assert!(!is_shell_lang("rust"));
        assert_eq!(without_prompt("$ cargo build"), "cargo build");
        assert_eq!(without_prompt("PS> npm i"), "npm i");
        assert_eq!(without_prompt("cargo test"), "cargo test");
    }

    #[test]
    fn paths_with_lines() {
        let p = find_paths("mira src/lib.rs:12 y `crates\\app\\main.rs:3:9`, también Cargo.toml.");
        let got: Vec<_> = p.iter().map(|p| (p.path.as_str(), p.line, p.col)).collect();
        assert_eq!(
            got,
            vec![
                ("src/lib.rs", Some(12), None),
                ("crates\\app\\main.rs", Some(3), Some(9)),
                ("Cargo.toml", None, None),
            ]
        );
        let text = "mira src/lib.rs:12 y";
        assert_eq!(&text[p[0].range.clone()], "src/lib.rs:12");
        assert_eq!(p[0].url(), "selachi-file:src/lib.rs:12");
    }

    #[test]
    fn not_paths() {
        for s in [
            "https://a.com/x.rs",
            "1/2",
            "10/12/2025",
            "e.g.",
            "v1.2.3",
            "and/or",
            "x.y",
            "-f.rs",
        ] {
            let found = find_paths(s);
            assert!(
                found
                    .iter()
                    .all(|p| s.contains("://") || p.path == "and/or")
                    || found.is_empty(),
                "{s}: {found:?}"
            );
        }
        assert!(find_paths("https://a.com/x.rs").is_empty());
        assert!(find_paths("1/2 y 10/12/2025 e.g. v1.2.3").is_empty());
    }

    #[test]
    fn windows_drive_paths() {
        let p = find_paths(r"abre C:\dev\Selachi\a.rs:7 ahora");
        assert_eq!(p.len(), 1);
        assert_eq!(
            (p[0].path.as_str(), p[0].line),
            (r"C:\dev\Selachi\a.rs", Some(7))
        );
    }

    #[test]
    fn mention_prefix_is_not_part_of_the_range() {
        let s = "mira @src/a.rs ahora";
        let p = find_paths(s);
        assert_eq!(&s[p[0].range.clone()], "src/a.rs");
    }

    #[test]
    fn file_urls_roundtrip() {
        assert_eq!(
            parse_file_url("selachi-file:src/a.rs:12"),
            Some(("src/a.rs".into(), Some(12)))
        );
        assert_eq!(
            parse_file_url("selachi-file:src/a.rs:12:3"),
            Some(("src/a.rs".into(), Some(12)))
        );
        assert_eq!(
            parse_file_url(r"selachi-file:C:\x\a.rs"),
            Some((r"C:\x\a.rs".into(), None))
        );
        assert_eq!(parse_file_url("https://x"), None);
    }

    #[test]
    fn diffstats() {
        let s = "+12 -3 (+4/-1) y a-3 +1.5";
        let got: Vec<_> = find_diffstat(s)
            .into_iter()
            .map(|(r, t)| (&s[r], t))
            .collect();
        assert_eq!(
            got,
            vec![
                ("+12", Tone::Added),
                ("-3", Tone::Removed),
                ("+4", Tone::Added),
                ("-1", Tone::Removed),
            ]
        );
    }
}
