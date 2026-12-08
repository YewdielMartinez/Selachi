use super::*;

// ---------------------------------------------------------------------------
// Credential-looking paths
// ---------------------------------------------------------------------------

const CREDENTIAL_NAMES: &[&str] = &[
    ".env",
    ".npmrc",
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".pgpass",
    ".credentials.json",
    "credentials.json",
    "auth.json",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "secrets.json",
    "secrets.yml",
    "secrets.yaml",
    "secrets.toml",
];
const CREDENTIAL_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg", ".azure", ".kube"];
const CREDENTIAL_EXTS: &[&str] = &[".pem", ".pfx", ".p12", ".ppk", ".key"];
const TEMPLATE_SUFFIXES: &[&str] = &[".example", ".sample", ".template", ".dist", ".defaults"];

/// File names a wildcard is tried against (see [`wildcard_may_hit_credential`]).
const WILDCARD_PROBES: &[&str] = &[
    ".env",
    ".env.local",
    ".npmrc",
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".pgpass",
    ".credentials.json",
    "credentials.json",
    "auth.json",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "secrets.json",
    "secrets.yml",
    "secrets.yaml",
    "secrets.toml",
    "server.pem",
    "server.key",
    "cert.pfx",
    "cert.p12",
    "key.ppk",
];

/// The credential-looking thing `token` names, if it does.
pub fn credential_path(token: &str) -> Option<String> {
    let mut t = token.trim().trim_matches(['"', '\'']).to_lowercase();
    // `--flag=path`
    if t.starts_with('-') {
        t = t.split_once('=')?.1.trim_matches(['"', '\'']).to_string();
    }
    let t = t.replace('\\', "/");
    let comps: Vec<&str> = t.split('/').filter(|c| !c.is_empty()).collect();
    let last = comps.last()?;
    if let Some(d) = comps.iter().find(|c| CREDENTIAL_DIRS.contains(c)) {
        return Some(format!("`{d}`"));
    }
    if CREDENTIAL_NAMES.contains(last) {
        return Some(format!("`{last}`"));
    }
    if last.starts_with(".env.") && !TEMPLATE_SUFFIXES.iter().any(|s| last.ends_with(s)) {
        return Some(format!("`{last}`"));
    }
    if CREDENTIAL_EXTS.iter().any(|e| last.ends_with(e)) && last.len() > 4 {
        return Some(format!("`{last}`"));
    }
    // `.git/config` can hold `https://user:token@host/...` remotes
    if comps.windows(2).any(|w| w[0] == ".git" && w[1] == "config") {
        return Some("`.git/config`".to_string());
    }
    None
}

/// [`credential_path`] on the token and on the pieces a `rev:path`, `--flag=path` or `a,b` hides.
pub fn credential_in_token(token: &str) -> Option<String> {
    if let Some(c) = credential_path(token) {
        return Some(c);
    }
    for sep in [':', '=', ','] {
        for piece in token.split(sep) {
            if piece.len() < token.len() {
                if let Some(c) = credential_path(piece) {
                    return Some(c);
                }
            }
        }
    }
    None
}

/// Plain glob (`*`, `?`), case-insensitive.
fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Could the wildcard component `pattern` match the name of a credentials file?
pub fn wildcard_may_hit_credential(pattern: &str) -> bool {
    WILDCARD_PROBES.iter().any(|n| glob(pattern, n))
}

fn wildcard_may_hit_credential_dir(pattern: &str) -> bool {
    CREDENTIAL_DIRS.iter().any(|n| glob(pattern, n))
}

// ---- paths -------------------------------------------------------------------

const DEVICE_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "conin", "conout", "clock", "com1", "com2", "com3", "com4", "com5",
    "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8",
    "lpt9",
];

fn norm_comps(s: &str) -> Vec<String> {
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    s.replace('/', "\\")
        .split('\\')
        .filter(|c| !c.is_empty())
        .map(|c| c.to_lowercase())
        .collect()
}

fn is_wild(c: &str) -> bool {
    c.contains(['*', '?'])
}

/// Is the path argument `raw` inside the project (or another allowed root) and not a credentials file?
pub(super) fn check_path(raw: &str, scope: &ReadScope, reads_content: bool) -> Verdict<()> {
    // not trimmed: a trailing space is part of a Windows name and is refused below
    let t = raw;
    if t.is_empty() {
        return Ok(());
    }
    if let Some(c) = credential_in_token(t) {
        return Err(Denial {
            reason: format!("toca {c}, que parece un archivo de credenciales"),
            credential: true,
        });
    }
    let (mut comps, from_registry) = if let Some(rest) = t.strip_prefix(REG_MARK) {
        let Some(src) = &scope.cargo_src else {
            return deny("la ruta usa una variable que no se puede resolver");
        };
        if !rest.is_empty() && !rest.starts_with(['\\', '/']) {
            return deny("la ruta no es válida");
        }
        let mut v = norm_comps(&src.to_string_lossy());
        v.extend(norm_comps(rest));
        (v, true)
    } else {
        (Vec::new(), false)
    };
    if !from_registry {
        if t.starts_with('~') {
            return deny("la ruta usa ~ (carpeta personal), fuera del proyecto");
        }
        if t.starts_with("\\\\") || t.starts_with("//") {
            return deny("es una ruta de red o de dispositivo (\\\\ o //)");
        }
        // a colon is only the drive letter's
        let b = t.as_bytes();
        let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
        let colons = t.matches(':').count();
        if colons > usize::from(drive) {
            return deny("la ruta usa : (flujos alternativos o proveedores como env: o HKLM:)");
        }
        let norm = t.replace('/', "\\");
        if drive {
            if b.len() == 2 || b[2] != b'\\' && b[2] != b'/' {
                return deny("la ruta es relativa a una unidad (C:algo)");
            }
            comps = norm_comps(&norm);
        } else if norm.starts_with('\\') {
            return deny("la ruta empieza por \\ sin unidad, fuera del proyecto");
        } else {
            comps = norm_comps(&scope.cwd.to_string_lossy());
            comps.extend(norm_comps(&norm));
        }
    }
    // component rules, on the part that came from the argument
    for c in norm_comps(t.strip_prefix(REG_MARK).unwrap_or(t)) {
        if c == ".." {
            return deny("la ruta usa `..`");
        }
        if c != "." && (c.ends_with('.') || c.ends_with(' ')) {
            return deny("un componente de la ruta acaba en punto o espacio");
        }
        let stem = c.split('.').next().unwrap_or("");
        if DEVICE_NAMES.contains(&stem) {
            return deny("la ruta nombra un dispositivo de Windows (CON, NUL, COM1...)");
        }
    }
    let comps: Vec<String> = comps.into_iter().filter(|c| c != ".").collect();
    let mut roots: Vec<Vec<String>> = vec![norm_comps(&scope.cwd.to_string_lossy())];
    roots.extend(scope.roots.iter().map(|r| norm_comps(&r.to_string_lossy())));
    if let Some(src) = &scope.cargo_src {
        if from_registry {
            roots.push(norm_comps(&src.to_string_lossy()));
        }
    }
    if !roots
        .iter()
        .any(|r| !r.is_empty() && comps.len() >= r.len() && comps[..r.len()] == r[..])
    {
        return deny("la ruta queda fuera del proyecto");
    }
    if reads_content {
        let parts: Vec<&str> = t
            .split(['\\', '/'])
            .filter(|c| !c.is_empty() && is_wild(c))
            .collect();
        let last = t.rsplit(['\\', '/']).find(|c| !c.is_empty()).unwrap_or("");
        for w in &parts {
            let hit = if *w == last {
                wildcard_may_hit_credential(w) || wildcard_may_hit_credential_dir(w)
            } else {
                w.starts_with('.') && wildcard_may_hit_credential_dir(w)
            };
            if hit {
                return Err(Denial {
                    reason: format!(
                        "el comodín `{w}` podría coincidir con un archivo de credenciales"
                    ),
                    credential: true,
                });
            }
        }
    }
    Ok(())
}
