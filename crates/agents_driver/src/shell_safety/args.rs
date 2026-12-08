use super::*;
use super::paths::check_path;

// ---- argument grammar ----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum V {
    /// A path (checked against the scope).
    Path,
    /// A word that is not a path but may name a file (credential check only).
    Text,
    /// A regular expression or search text: not looked at.
    Pattern,
    /// A number.
    Num,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pos {
    /// No positional arguments.
    None,
    /// Paths.
    Paths,
    /// First a pattern (unless the options gave it), then paths.
    PatternThenPaths,
    /// Property names (`Name`, `Length`, `*`).
    Props,
    /// Any literal words.
    Literal,
    /// Simple program names (`where git`).
    Names,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    /// PowerShell: `-Name`, `-Name:value`, case-insensitive, exact names.
    Ps,
    /// POSIX: `-a`, `-abc` clusters, `--long`, `--long=value`, `--`.
    Posix,
    /// `findstr`: `/i`, `/c:text`.
    Slash,
}

pub(super) struct Spec {
    style: Style,
    flags: &'static [&'static str],
    values: &'static [(&'static str, V)],
    pos: Pos,
    /// Prints file contents (wildcards are checked against credential names).
    reads: bool,
    /// Accepts `-5` as a count (`head -5`, `git log -5`).
    num_flag: bool,
}

pub(super) const PS_LIST: Spec = Spec {
    style: Style::Ps,
    flags: &[
        "-recurse",
        "-rec",
        "-force",
        "-name",
        "-file",
        "-directory",
        "-hidden",
        "-readonly",
        "-system",
    ],
    values: &[
        ("-path", V::Path),
        ("-literalpath", V::Path),
        ("-filter", V::Text),
        ("-include", V::Text),
        ("-exclude", V::Text),
        ("-depth", V::Num),
    ],
    pos: Pos::Paths,
    reads: false,
    num_flag: false,
};
pub(super) const PS_CONTENT: Spec = Spec {
    style: Style::Ps,
    flags: &["-raw"],
    values: &[
        ("-path", V::Path),
        ("-literalpath", V::Path),
        ("-totalcount", V::Num),
        ("-head", V::Num),
        ("-first", V::Num),
        ("-tail", V::Num),
        ("-last", V::Num),
        ("-readcount", V::Num),
        ("-encoding", V::Text),
    ],
    pos: Pos::Paths,
    reads: true,
    num_flag: false,
};
pub(super) const PS_SELSTR: Spec = Spec {
    style: Style::Ps,
    flags: &[
        "-simplematch",
        "-casesensitive",
        "-list",
        "-notmatch",
        "-quiet",
        "-allmatches",
    ],
    values: &[
        ("-pattern", V::Pattern),
        ("-path", V::Path),
        ("-literalpath", V::Path),
        ("-context", V::Num),
        ("-encoding", V::Text),
        ("-include", V::Text),
        ("-exclude", V::Text),
    ],
    pos: Pos::PatternThenPaths,
    reads: true,
    num_flag: false,
};
pub(super) const PS_TESTPATH: Spec = Spec {
    style: Style::Ps,
    flags: &[],
    values: &[
        ("-path", V::Path),
        ("-literalpath", V::Path),
        ("-pathtype", V::Text),
    ],
    pos: Pos::Paths,
    reads: false,
    num_flag: false,
};
pub(super) const PS_GETITEM: Spec = Spec {
    style: Style::Ps,
    flags: &["-force"],
    values: &[("-path", V::Path), ("-literalpath", V::Path)],
    pos: Pos::Paths,
    reads: false,
    num_flag: false,
};
pub(super) const PS_RESOLVE: Spec = Spec {
    style: Style::Ps,
    flags: &["-relative"],
    values: &[("-path", V::Path), ("-literalpath", V::Path)],
    pos: Pos::Paths,
    reads: false,
    num_flag: false,
};
pub(super) const PS_NONE: Spec = Spec {
    style: Style::Ps,
    flags: &[],
    values: &[],
    pos: Pos::None,
    reads: false,
    num_flag: false,
};
pub(super) const PS_WRITE: Spec = Spec {
    style: Style::Ps,
    flags: &["-nonewline"],
    values: &[("-foregroundcolor", V::Text), ("-backgroundcolor", V::Text)],
    pos: Pos::Literal,
    reads: false,
    num_flag: false,
};
pub(super) const PS_SELECT: Spec = Spec {
    style: Style::Ps,
    flags: &["-unique"],
    values: &[
        ("-first", V::Num),
        ("-last", V::Num),
        ("-skip", V::Num),
        ("-index", V::Num),
        ("-expandproperty", V::Text),
        ("-property", V::Text),
    ],
    pos: Pos::Props,
    reads: false,
    num_flag: false,
};
pub(super) const PS_SORT: Spec = Spec {
    style: Style::Ps,
    flags: &["-descending", "-unique", "-casesensitive"],
    values: &[
        ("-property", V::Text),
        ("-top", V::Num),
        ("-bottom", V::Num),
    ],
    pos: Pos::Props,
    reads: false,
    num_flag: false,
};
pub(super) const PS_MEASURE: Spec = Spec {
    style: Style::Ps,
    flags: &[
        "-line",
        "-word",
        "-character",
        "-sum",
        "-average",
        "-maximum",
        "-minimum",
        "-ignorewhitespace",
    ],
    values: &[("-property", V::Text)],
    pos: Pos::Props,
    reads: false,
    num_flag: false,
};
pub(super) const PS_FORMAT: Spec = Spec {
    style: Style::Ps,
    flags: &["-autosize", "-wrap", "-hidetableheaders"],
    values: &[("-property", V::Text)],
    pos: Pos::Props,
    reads: false,
    num_flag: false,
};
pub(super) const PS_OUTSTRING: Spec = Spec {
    style: Style::Ps,
    flags: &["-stream"],
    values: &[("-width", V::Num)],
    pos: Pos::None,
    reads: false,
    num_flag: false,
};
pub(super) const PX_HEAD: Spec = Spec {
    style: Style::Posix,
    flags: &[],
    values: &[
        ("-n", V::Num),
        ("-c", V::Num),
        ("--lines", V::Num),
        ("--bytes", V::Num),
    ],
    pos: Pos::Paths,
    reads: true,
    num_flag: true,
};
pub(super) const PX_WC: Spec = Spec {
    style: Style::Posix,
    flags: &[
        "-l", "-w", "-c", "-m", "--lines", "--words", "--bytes", "--chars",
    ],
    values: &[],
    pos: Pos::Paths,
    reads: true,
    num_flag: false,
};
pub(super) const RG: Spec = Spec {
    style: Style::Posix,
    flags: &[
        "-n",
        "--line-number",
        "-N",
        "--no-line-number",
        "-i",
        "--ignore-case",
        "-S",
        "--smart-case",
        "-s",
        "--case-sensitive",
        "-w",
        "--word-regexp",
        "-F",
        "--fixed-strings",
        "-l",
        "--files-with-matches",
        "--files-without-match",
        "-c",
        "--count",
        "--count-matches",
        "-v",
        "--invert-match",
        "-o",
        "--only-matching",
        "-H",
        "--with-filename",
        "-I",
        "--no-filename",
        "--no-heading",
        "--heading",
        "-U",
        "--multiline",
        "--multiline-dotall",
        "-q",
        "--quiet",
        "--json",
        "--stats",
        "--files",
        "--column",
        "--no-messages",
        "--vimgrep",
        "--trim",
        "-x",
        "--line-regexp",
        "-a",
        "--text",
        "-P",
    ],
    values: &[
        ("-A", V::Num),
        ("--after-context", V::Num),
        ("-B", V::Num),
        ("--before-context", V::Num),
        ("-C", V::Num),
        ("--context", V::Num),
        ("-m", V::Num),
        ("--max-count", V::Num),
        ("-M", V::Num),
        ("--max-columns", V::Num),
        ("-d", V::Num),
        ("--max-depth", V::Num),
        ("-e", V::Pattern),
        ("--regexp", V::Pattern),
        ("-g", V::Text),
        ("--glob", V::Text),
        ("--iglob", V::Text),
        ("-t", V::Text),
        ("--type", V::Text),
        ("-T", V::Text),
        ("--type-not", V::Text),
        ("--color", V::Text),
    ],
    pos: Pos::PatternThenPaths,
    reads: true,
    num_flag: false,
};
pub(super) const GREP: Spec = Spec {
    style: Style::Posix,
    flags: &[
        "-n",
        "--line-number",
        "-i",
        "--ignore-case",
        "-r",
        "--recursive",
        "-l",
        "--files-with-matches",
        "-L",
        "-c",
        "--count",
        "-v",
        "--invert-match",
        "-w",
        "--word-regexp",
        "-F",
        "--fixed-strings",
        "-E",
        "--extended-regexp",
        "-H",
        "--with-filename",
        "-h",
        "--no-filename",
        "-o",
        "--only-matching",
        "-I",
        "-q",
        "--quiet",
        "-s",
        "--no-messages",
        "-x",
        "--line-regexp",
        "-a",
        "--text",
    ],
    values: &[
        ("-A", V::Num),
        ("--after-context", V::Num),
        ("-B", V::Num),
        ("--before-context", V::Num),
        ("-C", V::Num),
        ("--context", V::Num),
        ("-m", V::Num),
        ("--max-count", V::Num),
        ("-e", V::Pattern),
        ("--regexp", V::Pattern),
        ("--include", V::Text),
        ("--exclude", V::Text),
        ("--exclude-dir", V::Text),
        ("--color", V::Text),
    ],
    pos: Pos::PatternThenPaths,
    reads: true,
    num_flag: false,
};
pub(super) const FINDSTR: Spec = Spec {
    style: Style::Slash,
    flags: &[
        "/i", "/n", "/s", "/r", "/l", "/v", "/m", "/b", "/e", "/x", "/p", "/o",
    ],
    values: &[("/c", V::Pattern)],
    pos: Pos::PatternThenPaths,
    reads: true,
    num_flag: false,
};
pub(super) const WHERE: Spec = Spec {
    style: Style::Posix,
    flags: &[],
    values: &[],
    pos: Pos::Names,
    reads: false,
    num_flag: false,
};

fn check_value(kind: V, val: &str, name: &str, scope: &ReadScope, reads: bool) -> Verdict<()> {
    match kind {
        V::Num => {
            if num_ok(val) {
                Ok(())
            } else {
                deny(format!("`{name}` espera un número"))
            }
        }
        V::Path => check_path(val, scope, reads),
        V::Text => match credential_in_token(val) {
            Some(c) => Err(cred_denial(c)),
            None => Ok(()),
        },
        V::Pattern => Ok(()),
    }
}

fn prop_ok(s: &str) -> bool {
    let mut ch = s.chars();
    match ch.next() {
        Some(c) if c.is_alphabetic() || c == '_' || c == '*' => {}
        _ => return false,
    }
    s.len() <= 64
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '*'))
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn lookup<'a>(spec: &'a Spec, name: &str) -> Option<Result<(), (&'a str, V)>> {
    if spec.flags.contains(&name) {
        return Some(Ok(()));
    }
    spec.values
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(n, k)| Err((*n, *k)))
}

pub(super) fn parse_args(spec: &Spec, args: &[Tok], scope: &ReadScope) -> Verdict<Parsed> {
    let mut out = Parsed::default();
    let mut i = 0usize;
    let mut end_flags = false;
    let mut pattern_given = false;
    // positionals of `PatternThenPaths`: which one is the pattern is only known at the end
    let mut pending: Vec<String> = Vec::new();
    while i < args.len() {
        let t = &args[i];
        i += 1;
        let text = t.text.as_str();
        if spec.style == Style::Posix && !end_flags && text == "--" {
            end_flags = true;
            continue;
        }
        // A PowerShell cmdlet sees a quoted word as a value; a native program parses the text it
        // gets, quotes already removed.
        let is_flag = !end_flags
            && text.len() > 1
            && match spec.style {
                Style::Ps => text.starts_with('-') && !t.lead_quoted,
                Style::Posix => text.starts_with('-'),
                Style::Slash => text.starts_with('/') && !text.contains('\\'),
            };
        if !is_flag {
            match spec.pos {
                Pos::None => return deny(format!("argumento inesperado `{}`", short(text))),
                Pos::Paths => {
                    check_path(text, scope, spec.reads)?;
                    out.paths += 1;
                }
                Pos::PatternThenPaths => pending.push(text.to_string()),
                Pos::Props => {
                    if !prop_ok(text) {
                        return deny(format!("argumento no permitido `{}`", short(text)));
                    }
                }
                Pos::Literal => {}
                Pos::Names => {
                    if !name_ok(text) {
                        return deny(format!("argumento no permitido `{}`", short(text)));
                    }
                }
            }
            continue;
        }
        // an option
        if spec.num_flag && text[1..].bytes().all(|b| b.is_ascii_digit()) {
            if !num_ok(&text[1..]) {
                return deny("número demasiado grande");
            }
            continue;
        }
        match spec.style {
            Style::Ps | Style::Slash => {
                let (name, val) = match text.split_once(':') {
                    Some((n, v)) => (n.to_lowercase(), Some(v.to_string())),
                    None => (text.to_lowercase(), None),
                };
                match lookup(spec, &name) {
                    Some(Ok(())) => {
                        if val.is_some() {
                            return deny(format!("la opción `{name}` no lleva valor"));
                        }
                        out.seen.push(name);
                    }
                    Some(Err((n, kind))) => {
                        let v = match val {
                            Some(v) => v,
                            // findstr takes its values attached (`/c:text`)
                            None if spec.style == Style::Slash => {
                                return deny(format!("a `{name}` le falta el valor"))
                            }
                            None => match args.get(i) {
                                Some(v) => {
                                    i += 1;
                                    v.text.clone()
                                }
                                None => return deny(format!("a `{name}` le falta el valor")),
                            },
                        };
                        check_value(kind, &v, n, scope, spec.reads)?;
                        if kind == V::Path {
                            out.paths += 1;
                        }
                        if matches!(n, "-filter" | "-include") {
                            out.filters.push(v);
                        }
                        if matches!(n, "-pattern" | "/c") {
                            pattern_given = true;
                        }
                        out.seen.push(n.to_string());
                    }
                    None => return deny(format!("la opción `{}` no está permitida", short(text))),
                }
            }
            Style::Posix => {
                if let Some(long) = text.strip_prefix("--") {
                    let (name, val) = match long.split_once('=') {
                        Some((n, v)) => (format!("--{n}"), Some(v.to_string())),
                        None => (format!("--{long}"), None),
                    };
                    match lookup(spec, &name) {
                        Some(Ok(())) => {
                            if val.is_some() {
                                return deny(format!("la opción `{name}` no lleva valor"));
                            }
                            out.seen.push(name);
                        }
                        Some(Err((n, kind))) => {
                            let v = match val {
                                Some(v) => v,
                                None => match args.get(i) {
                                    Some(v) => {
                                        i += 1;
                                        v.text.clone()
                                    }
                                    None => return deny(format!("a `{name}` le falta el valor")),
                                },
                            };
                            check_value(kind, &v, n, scope, spec.reads)?;
                            if n == "--regexp" {
                                pattern_given = true;
                            }
                            out.seen.push(n.to_string());
                        }
                        None => {
                            return deny(format!("la opción `{}` no está permitida", short(text)))
                        }
                    }
                } else {
                    // a cluster of short options: `-ni`, `-A3`, `-nA 3`
                    let mut rest = &text[1..];
                    while let Some(c) = rest.chars().next() {
                        let name = format!("-{c}");
                        rest = &rest[c.len_utf8()..];
                        match lookup(spec, &name) {
                            Some(Ok(())) => out.seen.push(name),
                            Some(Err((n, kind))) => {
                                let v = if rest.is_empty() {
                                    match args.get(i) {
                                        Some(v) => {
                                            i += 1;
                                            v.text.clone()
                                        }
                                        None => {
                                            return deny(format!("a `{name}` le falta el valor"))
                                        }
                                    }
                                } else {
                                    std::mem::take(&mut rest).to_string()
                                };
                                check_value(kind, &v, n, scope, spec.reads)?;
                                if n == "-e" {
                                    pattern_given = true;
                                }
                                out.seen.push(n.to_string());
                            }
                            None => {
                                return deny(format!(
                                    "la opción `-{c}` no está permitida en `{}`",
                                    short(text)
                                ))
                            }
                        }
                    }
                }
            }
        }
    }
    // the first positional is the pattern unless an option gave it (or the command lists files);
    // every other one is a path, wherever the options were written
    let no_pattern = pattern_given || out.seen.iter().any(|s| s == "--files");
    for (n, p) in pending.iter().enumerate() {
        if n == 0 && !no_pattern {
            continue;
        }
        check_path(p, scope, spec.reads)?;
        out.paths += 1;
    }
    Ok(out)
}
