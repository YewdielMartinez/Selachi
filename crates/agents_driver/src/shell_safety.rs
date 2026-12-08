//! Shell-command safety shared by the driver and the harness.
//!
//! * [`credential_path`] / [`credential_in_token`]: does a command-line token name a credentials file
//!   (`.env`, `.ssh\*`, `id_rsa`, `*.pem`, `.git\config`...)? The harness hard blocklist
//!   (`agent_harness::approval_policy`) and the read-only classifier below use the same rules.
//! * [`is_read_only_command`] / [`read_only_verdict`]: a strict, pure classifier that decides whether
//!   one shell command line only **inspects** the project (listing, reading, searching, git history),
//!   so a read-only agent may run it. Everything it does not understand is refused.
//!
//! # What the classifier accepts
//!
//! One or more `;`-separated pipelines. Every pipeline is `producer [| consumer]...`:
//!
//! * producers: `Get-ChildItem` (`gci`, `ls`, `dir`), `Get-Content` (`gc`, `cat`, `type`), `Select-String`
//!   (`sls`), `rg`, `grep`, `findstr`, `Test-Path`, `Get-Item` (`gi`), `Resolve-Path` (`rvpa`), `where`,
//!   `pwd` (`Get-Location`, `gl`), `Write-Output` / `Write-Host` / `echo` with literals, `head`, `tail`, `wc`
//!   and `git` (`status`, `log`, `diff`, `show`, `branch --list`, `ls-files`, `blame`, `rev-parse`);
//! * consumers (after a `|`): `Select-Object`, `Sort-Object`, `Measure-Object`, `Format-Table|List|Wide`,
//!   `Out-String`, `Select-String`, `rg`, `grep`, `findstr`, `head`, `tail`, `wc`.
//!
//! Each program has a closed list of options; an option that is not on the list (`rg --pre`, `git -c`,
//! `git log --output`, `Get-Content -Wait`, ...) refuses the whole command. Path arguments must stay inside
//! the project folder (or the read-only cargo registry sources) and never name a credentials file.
//!
//! # What it refuses
//!
//! Redirections, `&`, `&&`, `||`, script blocks and groups (`{ } ( )`), subexpressions and variables (`$`,
//! backtick, `@`, `%VAR%`), `^`, `#`, stop-parsing `--%`, new lines and every control character, non-ASCII
//! punctuation (smart quotes and en dashes are quote and dash characters for PowerShell), doubled or
//! escaped quotes (`"a"";x;""b"`, `\"`; PowerShell, bash and cmd disagree about them), single-quoted `| & < > ^`
//! (cmd.exe does not quote with `'`), programs given by path, interpreters and wrappers, anything that
//! writes, `..` in a path, UNC and device paths, drive-relative paths, alternate data streams and provider
//! paths (`env:`, `HKLM:`), Windows device names, `~`, wildcards that could match a credentials file.
//!
//! Assumptions: the command runs in PowerShell, a POSIX shell or cmd.exe, and a directory junction or
//! symlink inside the project is the user's own business (the check is lexical; it does no file I/O).

use std::path::PathBuf;

use lex::{lex, split_pipelines};
use pipeline::check_pipeline;

// ---------------------------------------------------------------------------
// The read-only classifier
// ---------------------------------------------------------------------------

/// Longest command line the classifier looks at.
pub const MAX_COMMAND_CHARS: usize = 4000;

/// Where a read-only command may look.
#[derive(Debug, Clone, Default)]
pub struct ReadScope {
    /// The project folder; relative paths resolve against it.
    pub cwd: PathBuf,
    /// Further read-only roots (none by default).
    pub roots: Vec<PathBuf>,
    /// `%USERPROFILE%\.cargo\registry\src`: `$env:USERPROFILE\.cargo\registry\src\...` (also `$HOME`,
    /// `~`, `$env:CARGO_HOME\registry\src`) is read as this folder.
    pub cargo_src: Option<PathBuf>,
}

impl ReadScope {
    /// The project folder plus the cargo registry sources found through `CARGO_HOME` /
    /// `USERPROFILE` / `HOME` (the only place outside the project a read-only agent may look at).
    pub fn for_cwd(cwd: impl Into<PathBuf>) -> ReadScope {
        let home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .or_else(|| std::env::var_os("HOME"))
                    .map(|h| PathBuf::from(h).join(".cargo"))
            });
        ReadScope {
            cwd: cwd.into(),
            roots: Vec::new(),
            cargo_src: home.map(|h| h.join("registry").join("src")),
        }
    }
}

/// Why a command is not read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// Spanish sentence, ready to show.
    pub reason: String,
    /// The command names a credentials file (a hard block, not just "not a read command").
    pub credential: bool,
}

impl Denial {
    fn new(reason: impl Into<String>) -> Denial {
        Denial {
            reason: reason.into(),
            credential: false,
        }
    }
}

type Verdict<T> = Result<T, Denial>;

fn deny<T>(reason: impl Into<String>) -> Verdict<T> {
    Err(Denial::new(reason))
}

/// `true` when `cmd` only inspects the project (see the module docs).
pub fn is_read_only_command(cmd: &str, scope: &ReadScope) -> bool {
    read_only_verdict(cmd, scope).is_ok()
}

/// [`is_read_only_command`] with the reason when it is not.
pub fn read_only_verdict(cmd: &str, scope: &ReadScope) -> Result<(), Denial> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return deny("el comando está vacío");
    }
    if cmd.ends_with('…') || cmd.ends_with("...") {
        return deny("el comando llegó cortado; no se puede comprobar completo");
    }
    if cmd.chars().count() > MAX_COMMAND_CHARS {
        return deny("el comando es demasiado largo para comprobarlo");
    }
    let text = substitute_registry(cmd, scope);
    let segments = lex(&text)?;
    let mut any = false;
    for pipeline in split_pipelines(segments) {
        any = true;
        check_pipeline(&pipeline, scope)?;
    }
    if !any {
        return deny("el comando está vacío");
    }
    Ok(())
}

const REG_MARK: &str = "SELACHIREGISTRYSRC";

/// `$env:USERPROFILE\.cargo\registry\src` & co. -> a marker word the path check resolves.
fn substitute_registry(cmd: &str, scope: &ReadScope) -> String {
    if scope.cargo_src.is_none() {
        return cmd.to_string();
    }
    let lower = cmd.to_ascii_lowercase();
    let b = lower.as_bytes();
    let is_sep = |c: u8| c == b'\\' || c == b'/';
    let mut out = String::with_capacity(cmd.len());
    let mut i = 0usize;
    while i < b.len() {
        let rest = &lower[i..];
        let prev_ok =
            i == 0 || matches!(b[i - 1], b' ' | b'\t' | b'"' | b'\'' | b',' | b'=' | b':');
        let mut matched: Option<usize> = None;
        // (prefix, segments that must follow, each preceded by a separator)
        let tails: [(&str, &[&str]); 4] = [
            ("$env:userprofile", &[".cargo", "registry", "src"]),
            ("$home", &[".cargo", "registry", "src"]),
            ("$env:cargo_home", &["registry", "src"]),
            ("~", &[".cargo", "registry", "src"]),
        ];
        if prev_ok {
            for (prefix, segs) in tails {
                if !rest.starts_with(prefix) {
                    continue;
                }
                let mut j = i + prefix.len();
                let mut ok = true;
                for seg in segs {
                    if j < b.len() && is_sep(b[j]) && lower[j + 1..].starts_with(seg) {
                        j += 1 + seg.len();
                    } else {
                        ok = false;
                        break;
                    }
                }
                // the last segment must end there (`src`, not `srcx`)
                if ok && (j >= b.len() || !(b[j].is_ascii_alphanumeric() || b[j] == b'_')) {
                    matched = Some(j);
                    break;
                }
            }
        }
        match matched {
            Some(j) => {
                out.push_str(REG_MARK);
                i = j;
            }
            None => {
                // copy one character (not byte) of the original
                let ch = cmd[i..].chars().next().unwrap_or(' ');
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

// ---- lexer ------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Tok {
    text: String,
    /// Any part of it was quoted.
    quoted: bool,
    /// It starts inside quotes: for a PowerShell cmdlet that makes it a value, never a parameter.
    lead_quoted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sep {
    Semi,
    Pipe,
    End,
}

#[derive(Debug, Clone)]
struct Seg {
    toks: Vec<Tok>,
    sep: Sep,
}

/// What an argument list contained.
#[derive(Debug, Default)]
struct Parsed {
    /// `-Filter` / `-Include` values (for the file-lister + `Select-String` rule).
    filters: Vec<String>,
    /// Number of path arguments (explicit files to read).
    paths: usize,
    /// Options seen (lowercase, as written in the spec).
    seen: Vec<String>,
}

fn num_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit())
}

fn short(s: &str) -> String {
    let t: String = s.chars().take(60).collect();
    t
}

fn cred_denial(c: String) -> Denial {
    Denial {
        reason: format!("toca {c}, que parece un archivo de credenciales"),
        credential: true,
    }
}

mod args;
mod git;
mod lex;
mod paths;
mod pipeline;
#[cfg(test)]
mod tests;

pub use paths::{credential_in_token, credential_path, wildcard_may_hit_credential};
