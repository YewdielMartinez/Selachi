use super::*;
use super::paths::{check_path, credential_in_token};

// ---- git ---------------------------------------------------------------------------

/// `(name, takes a value)`; a value may follow as the next word only for [`GIT_SEPARATE`].
const GIT_COMMON: &[&str] = &[
    "--oneline",
    "--stat",
    "--shortstat",
    "--numstat",
    "--summary",
    "--name-only",
    "--name-status",
    "--graph",
    "--decorate",
    "--no-decorate",
    "--all",
    "--no-merges",
    "--merges",
    "--first-parent",
    "--reverse",
    "--follow",
    "-p",
    "--patch",
    "-u",
    "--no-patch",
    "--no-color",
    "--abbrev-commit",
    "--no-abbrev-commit",
    "--full-history",
    "--left-right",
    "--date-order",
    "--topo-order",
    "--author-date-order",
    "-i",
    "--regexp-ignore-case",
    "--invert-grep",
    "--branches",
    "--tags",
    "--remotes",
    "--cached",
    "--staged",
    "--check",
    "-w",
    "--ignore-all-space",
    "-b",
    "--ignore-space-change",
    "--ignore-blank-lines",
    "--minimal",
    "--patience",
    "--histogram",
    "--color-words",
    "-m",
    "--find-renames",
    "--find-copies",
    "-r",
    "--root",
    "--no-renames",
    "--name",
    "--stat-count",
    "--cc",
    "--textconv-never",
];
/// `--name=value` or `--name value`.
const GIT_SEPARATE: &[&str] = &[
    "-n",
    "--max-count",
    "--skip",
    "--since",
    "--until",
    "--after",
    "--before",
    "--author",
    "--committer",
    "-S",
    "-G",
    "-U",
    "--grep",
    "--diff-filter",
];
/// Only `--name=value`.
const GIT_EQ: &[&str] = &[
    "--stat",
    "--format",
    "--pretty",
    "--date",
    "--abbrev",
    "--stat-width",
    "--unified",
    "--color",
    "--decorate",
    "--word-diff",
    "--stat-name-width",
    "--relative-date",
    "--find-renames",
    "--find-copies",
    "--sort",
    "--exit-code",
    "--ignore-submodules",
    "--dirstat",
    "--abbrev-commit",
];
const GIT_STATUS: &[&str] = &[
    "-s",
    "--short",
    "-b",
    "--branch",
    "--porcelain",
    "--long",
    "-u",
    "--untracked-files",
    "--ignored",
    "--no-ahead-behind",
    "--show-stash",
    "-z",
    "--no-renames",
    "--renames",
];
const GIT_BRANCH: &[&str] = &[
    "--list",
    "-l",
    "-a",
    "--all",
    "-r",
    "--remotes",
    "-v",
    "-vv",
    "--verbose",
    "--show-current",
    "--no-color",
    "--color",
    "--sort",
    "--format",
    "-i",
    "--ignore-case",
    "--abbrev",
    "--no-abbrev",
];
const GIT_LSFILES: &[&str] = &[
    "-c",
    "--cached",
    "-o",
    "--others",
    "-m",
    "--modified",
    "-d",
    "--deleted",
    "-s",
    "--stage",
    "-i",
    "--ignored",
    "--exclude-standard",
    "--full-name",
    "-z",
    "--directory",
    "--no-empty-directory",
];
const GIT_BLAME: &[&str] = &[
    "-w",
    "-M",
    "-C",
    "-e",
    "--show-email",
    "-p",
    "--porcelain",
    "--line-porcelain",
    "-l",
    "-t",
    "-f",
    "--show-name",
    "-n",
    "--show-number",
    "-s",
    "--root",
    "--date",
    "--abbrev",
];
const GIT_REVPARSE: &[&str] = &[
    "--show-toplevel",
    "--git-dir",
    "--is-inside-work-tree",
    "--abbrev-ref",
    "--short",
    "--verify",
    "-q",
    "--quiet",
    "--symbolic-full-name",
    "--show-prefix",
    "--show-cdup",
    "--is-bare-repository",
    "--git-common-dir",
    "--absolute-git-dir",
];

fn git_flag_allowed(sub: &str, name: &str) -> bool {
    match sub {
        "log" | "show" | "diff" => {
            GIT_COMMON.contains(&name) || GIT_SEPARATE.contains(&name) || GIT_EQ.contains(&name)
        }
        "status" => GIT_STATUS.contains(&name),
        "branch" => GIT_BRANCH.contains(&name),
        "ls-files" => GIT_LSFILES.contains(&name),
        "blame" => GIT_BLAME.contains(&name) || name == "-L",
        "rev-parse" => GIT_REVPARSE.contains(&name),
        _ => false,
    }
}

fn git_value_flag(sub: &str, name: &str) -> Option<bool> {
    // Some(true): separate value allowed, Some(false): only `=value`, None: no value
    if matches!(sub, "log" | "show" | "diff") {
        if GIT_SEPARATE.contains(&name) {
            return Some(true);
        }
        if GIT_EQ.contains(&name) {
            return Some(false);
        }
    }
    match (sub, name) {
        ("blame", "-L") => Some(true),
        ("blame", "--date" | "--abbrev") => Some(false),
        ("branch", "--sort" | "--format" | "--color" | "--abbrev") => Some(false),
        ("status", "--porcelain" | "-u" | "--untracked-files" | "--ignored") => Some(false),
        ("rev-parse", "--short" | "--abbrev-ref") => Some(false),
        _ => None,
    }
}


pub(super) fn check_git(args: &[Tok], scope: &ReadScope) -> Verdict<Parsed> {
    let mut i = 0usize;
    // global options: only --no-pager
    while i < args.len() && args[i].text.starts_with('-') {
        if args[i].text == "--no-pager" {
            i += 1;
        } else {
            return deny(format!(
                "la opción global de git `{}` no está permitida",
                short(&args[i].text)
            ));
        }
    }
    let Some(sub_tok) = args.get(i) else {
        return deny("git sin subcomando");
    };
    let sub = sub_tok.text.to_lowercase();
    i += 1;
    if !matches!(
        sub.as_str(),
        "status" | "log" | "diff" | "show" | "branch" | "ls-files" | "blame" | "rev-parse"
    ) {
        return deny(format!(
            "`git {}` no es un comando de consulta permitido",
            short(&sub)
        ));
    }
    let mut out = Parsed::default();
    let mut end_flags = false;
    let mut list_mode = false;
    let mut positionals: Vec<&str> = Vec::new();
    while i < args.len() {
        let text = args[i].text.as_str();
        i += 1;
        if !end_flags && text == "--" {
            end_flags = true;
            continue;
        }
        if end_flags || !text.starts_with('-') || text.len() < 2 {
            positionals.push(text);
            continue;
        }
        // `-5`
        if matches!(sub.as_str(), "log" | "show" | "diff")
            && text[1..].bytes().all(|b| b.is_ascii_digit())
        {
            if !num_ok(&text[1..]) {
                return deny("número demasiado grande");
            }
            continue;
        }
        let (name, attached): (String, Option<String>) = if let Some(long) = text.strip_prefix("--")
        {
            match long.split_once('=') {
                Some((n, v)) => (format!("--{n}"), Some(v.to_string())),
                None => (text.to_string(), None),
            }
        } else if git_flag_allowed(&sub, text) {
            (text.to_string(), None)
        } else {
            // `-n5`, `-Sfoo`, `-U3`, `-L10`: a short option with its value attached
            match (text.get(..2), text.get(2..)) {
                (Some(opt), Some(val)) if git_value_flag(&sub, opt).is_some() => {
                    (opt.to_string(), Some(val.to_string()))
                }
                _ => {
                    return deny(format!(
                        "la opción `{}` de `git {sub}` no está permitida",
                        short(text)
                    ))
                }
            }
        };
        if !git_flag_allowed(&sub, &name) {
            return deny(format!(
                "la opción `{}` de `git {sub}` no está permitida",
                short(text)
            ));
        }
        match git_value_flag(&sub, &name) {
            None => {
                if attached.is_some() {
                    return deny(format!("la opción `{name}` no lleva valor"));
                }
            }
            Some(separate) => {
                let v = match attached {
                    Some(v) => Some(v),
                    None if separate => match args.get(i) {
                        Some(v) => {
                            i += 1;
                            Some(v.text.clone())
                        }
                        None => return deny(format!("a `{name}` le falta el valor")),
                    },
                    None => None,
                };
                if let Some(v) = v {
                    if let Some(c) = credential_in_token(&v) {
                        return Err(cred_denial(c));
                    }
                    if v.split(['/', '\\']).any(|c| c == "..") {
                        return deny("el valor de la opción usa `..` en una ruta");
                    }
                    if matches!(name.as_str(), "-n" | "--max-count" | "--skip" | "-U")
                        && !num_ok(&v)
                    {
                        return deny(format!("`{name}` espera un número"));
                    }
                }
            }
        }
        if matches!(name.as_str(), "--list" | "-l") {
            list_mode = true;
        }
        out.seen.push(name);
    }
    if sub == "branch" && !positionals.is_empty() && !list_mode {
        return deny("`git branch <nombre>` crearía una rama");
    }
    for text in positionals {
        // `rev:path` names a file of that revision
        if let Some((left, right)) = text.split_once(':') {
            if left.len() >= 2 {
                if let Some(c) = credential_in_token(left) {
                    return Err(cred_denial(c));
                }
                check_path(right, scope, true)?;
                out.paths += 1;
                continue;
            }
        }
        // a revision (`HEAD~3`, `main..feature`) or a path: both stay inside the project
        check_path(text, scope, true)?;
        out.paths += 1;
    }
    Ok(out)
}
