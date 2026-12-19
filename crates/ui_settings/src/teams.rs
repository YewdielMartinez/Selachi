//! Teams of specialised agents (ola 11): the data model of the editor, the TOML reader / writer, the
//! validation, the dry run (each role's final prompt and effective limits) and nothing else. Pure
//! (no gpui): everything here is unit-tested.
//!
//! # File format (must stay aligned with `agent_harness::teams`)
//!
//! * roles: `%APPDATA%\Selachi\teams\roles\*.toml` and `<project>\.selachi\teams\roles\*.toml`
//! * teams: `%APPDATA%\Selachi\teams\*.toml` and `<project>\.selachi\teams\*.toml`
//!
//! Unknown keys are an error, exactly like the harness: a typo must not silently drop a restriction.
//! The starter roles and teams are not here: the host injects the harness' own (`TeamsEditor::set_starters`),
//! so there is a single copy of their text.

use std::path::{Path, PathBuf};

use crate::profiles::{self, Effective, Limits, Profile};

pub use crate::profiles::Scope;

/// Teams modes.
pub const MODES: [(&str, &str); 3] = [
    ("broadcast", "Difusión"),
    ("review", "Revisión"),
    ("synthesis", "Síntesis"),
];
/// Longest `focus` / `output`.
pub const MAX_TEXT: usize = 16_000;
/// Most roles one team lists.
pub const MAX_ROLES: usize = 12;

/// A role: a profile plus what makes it a team member.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Role {
    pub name: String,
    /// Visible name (empty = the name).
    pub label: String,
    pub description: String,
    pub focus: String,
    pub output: String,
    pub when: Vec<String>,
    pub profile: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `read-only | ask | accept-edits`; `None` = the profile's, else read-only.
    pub permission: Option<String>,
    pub worktree: Option<bool>,
    /// Seconds.
    pub timeout: Option<u64>,
    pub budget_tokens: Option<u64>,
    pub approvals: Option<String>,
    pub allowed_commands: Vec<String>,
}

impl Role {
    pub fn shown_name(&self) -> &str {
        if self.label.trim().is_empty() {
            &self.name
        } else {
            &self.label
        }
    }
}

/// A team: roles plus how they run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Team {
    pub name: String,
    pub description: String,
    /// `broadcast | review | synthesis`.
    pub mode: String,
    pub roles: Vec<String>,
    pub executor: Option<String>,
    pub synthesizer: Option<String>,
    pub max_concurrent: Option<usize>,
    pub budget_tokens: Option<u64>,
}

impl Default for Team {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            mode: "broadcast".into(),
            roles: Vec::new(),
            executor: None,
            synthesizer: None,
            max_concurrent: None,
            budget_tokens: None,
        }
    }
}

pub fn mode_label(mode: &str) -> &'static str {
    MODES
        .iter()
        .find(|(m, _)| *m == mode)
        .map(|(_, l)| *l)
        .unwrap_or("Difusión")
}

// ---------------------------------------------------------------------------------------------
// TOML
// ---------------------------------------------------------------------------------------------

fn quoted(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn list(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|i| quoted(i))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn multiline(key: &str, text: &str, out: &mut String) {
    let t = text.trim_end();
    if t.is_empty() {
        return;
    }
    let literal_ok = t.contains('\n')
        && !t.contains("'''")
        && !t.ends_with('\'')
        && !t.chars().any(|c| c.is_control() && c != '\n' && c != '\t');
    if literal_ok {
        out.push_str(&format!("{key} = '''\n{}\n'''\n", t.replace("\r\n", "\n")));
    } else {
        out.push_str(&format!("{key} = {}\n", quoted(t)));
    }
}

/// The file text of a role (stable key order, empty optionals left out).
pub fn role_to_toml(r: &Role) -> String {
    let mut out = String::new();
    out.push_str(&format!("name = {}\n", quoted(&r.name)));
    if !r.label.trim().is_empty() {
        out.push_str(&format!("role = {}\n", quoted(r.label.trim())));
    }
    if !r.description.trim().is_empty() {
        out.push_str(&format!("description = {}\n", quoted(r.description.trim())));
    }
    for (k, v) in [
        ("profile", &r.profile),
        ("agent", &r.agent),
        ("model", &r.model),
        ("effort", &r.effort),
        ("permission", &r.permission),
        ("approvals", &r.approvals),
    ] {
        if let Some(v) = v.as_deref().filter(|v| !v.trim().is_empty()) {
            out.push_str(&format!("{k} = {}\n", quoted(v.trim())));
        }
    }
    if let Some(w) = r.worktree {
        out.push_str(&format!("worktree = {w}\n"));
    }
    if let Some(t) = r.timeout {
        out.push_str(&format!("timeout = {t}\n"));
    }
    if let Some(b) = r.budget_tokens {
        out.push_str(&format!("budget_tokens = {b}\n"));
    }
    if !r.allowed_commands.is_empty() {
        out.push_str(&format!(
            "allowed_commands = {}\n",
            list(&r.allowed_commands)
        ));
    }
    if !r.when.is_empty() {
        out.push_str(&format!("when = {}\n", list(&r.when)));
    }
    multiline("focus", &r.focus, &mut out);
    multiline("output", &r.output, &mut out);
    out
}

/// The file text of a team.
pub fn team_to_toml(t: &Team) -> String {
    let mut out = String::new();
    out.push_str(&format!("name = {}\n", quoted(&t.name)));
    if !t.description.trim().is_empty() {
        out.push_str(&format!("description = {}\n", quoted(t.description.trim())));
    }
    out.push_str(&format!("mode = {}\n", quoted(&t.mode)));
    out.push_str(&format!("roles = {}\n", list(&t.roles)));
    for (k, v) in [("executor", &t.executor), ("synthesizer", &t.synthesizer)] {
        if let Some(v) = v.as_deref().filter(|v| !v.trim().is_empty()) {
            out.push_str(&format!("{k} = {}\n", quoted(v.trim())));
        }
    }
    if let Some(n) = t.max_concurrent {
        out.push_str(&format!("max_concurrent = {n}\n"));
    }
    if let Some(b) = t.budget_tokens {
        out.push_str(&format!("budget_tokens = {b}\n"));
    }
    out
}

fn str_field(t: &toml::Table, key: &str) -> Result<Option<String>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(toml::Value::String(s)) => Ok(Some(s.clone()).filter(|s| !s.trim().is_empty())),
        Some(_) => Err(format!("`{key}` debe ser texto")),
    }
}

fn list_field(t: &toml::Table, key: &str) -> Result<Vec<String>, String> {
    match t.get(key) {
        None => Ok(Vec::new()),
        Some(toml::Value::Array(a)) => a
            .iter()
            .map(|v| match v {
                toml::Value::String(s) => Ok(s.clone()),
                _ => Err(format!("`{key}` solo admite textos")),
            })
            .collect(),
        Some(_) => Err(format!("`{key}` debe ser una lista de textos")),
    }
}

fn count_field(t: &toml::Table, key: &str) -> Result<Option<u64>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(toml::Value::Integer(n)) if *n >= 0 => Ok(Some(*n as u64)),
        Some(toml::Value::Integer(_)) => Err(format!("`{key}` no puede ser negativo")),
        Some(toml::Value::String(s)) if key == "timeout" => {
            profiles::parse_duration_text(s).map(Some).ok_or_else(|| {
                format!("`timeout` no se entiende: «{s}» (usa segundos, «15m» o «90s»)")
            })
        }
        Some(_) => Err(format!("`{key}` debe ser un número")),
    }
}

fn table(text: &str, known: &[&str]) -> Result<toml::Table, String> {
    let t: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| format!("TOML no válido: {}", e.message()))?;
    if let Some(k) = t.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(format!(
            "clave desconocida `{k}` (el harness rechaza los archivos con claves que no conoce)"
        ));
    }
    Ok(t)
}

const ROLE_KEYS: [&str; 16] = [
    "name",
    "role",
    "description",
    "focus",
    "output",
    "when",
    "profile",
    "agent",
    "model",
    "effort",
    "permission",
    "worktree",
    "timeout",
    "budget_tokens",
    "approvals",
    "allowed_commands",
];
const TEAM_KEYS: [&str; 8] = [
    "name",
    "description",
    "mode",
    "roles",
    "executor",
    "synthesizer",
    "max_concurrent",
    "budget_tokens",
];

pub fn role_from_toml(text: &str) -> Result<Role, String> {
    let t = table(text, &ROLE_KEYS)?;
    Ok(Role {
        name: str_field(&t, "name")?.unwrap_or_default(),
        label: str_field(&t, "role")?.unwrap_or_default(),
        description: str_field(&t, "description")?.unwrap_or_default(),
        focus: str_field(&t, "focus")?
            .map(|s| s.trim_end().to_string())
            .unwrap_or_default(),
        output: str_field(&t, "output")?
            .map(|s| s.trim_end().to_string())
            .unwrap_or_default(),
        when: list_field(&t, "when")?,
        profile: str_field(&t, "profile")?,
        agent: str_field(&t, "agent")?,
        model: str_field(&t, "model")?,
        effort: str_field(&t, "effort")?.map(|e| e.trim().to_ascii_lowercase()),
        permission: str_field(&t, "permission")?.map(|p| profiles::normalize_permission(&p)),
        worktree: match t.get("worktree") {
            None => None,
            Some(toml::Value::Boolean(b)) => Some(*b),
            Some(_) => return Err("`worktree` debe ser true o false".into()),
        },
        timeout: count_field(&t, "timeout")?,
        budget_tokens: count_field(&t, "budget_tokens")?,
        approvals: str_field(&t, "approvals")?.map(|a| a.trim().to_ascii_lowercase()),
        allowed_commands: list_field(&t, "allowed_commands")?,
    })
}

pub fn team_from_toml(text: &str) -> Result<Team, String> {
    let t = table(text, &TEAM_KEYS)?;
    Ok(Team {
        name: str_field(&t, "name")?.unwrap_or_default(),
        description: str_field(&t, "description")?.unwrap_or_default(),
        mode: str_field(&t, "mode")?
            .map(|m| m.trim().to_ascii_lowercase())
            .unwrap_or_else(|| "broadcast".into()),
        roles: list_field(&t, "roles")?,
        executor: str_field(&t, "executor")?,
        synthesizer: str_field(&t, "synthesizer")?,
        max_concurrent: count_field(&t, "max_concurrent")?.map(|n| n as usize),
        budget_tokens: count_field(&t, "budget_tokens")?,
    })
}

// ---------------------------------------------------------------------------------------------
// Folders
// ---------------------------------------------------------------------------------------------

/// `<data dir>\teams` / `<project>\.selachi\teams`.
pub fn teams_dir(base: &Path, scope: Scope) -> PathBuf {
    match scope {
        Scope::Global => base.join("teams"),
        Scope::Project => base.join(".selachi").join("teams"),
    }
}

/// `<teams dir>\roles`.
pub fn roles_dir(base: &Path, scope: Scope) -> PathBuf {
    teams_dir(base, scope).join("roles")
}

/// A role or team found on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<T> {
    pub scope: Scope,
    pub path: PathBuf,
    /// The parsed item, or what is wrong with the file.
    pub item: Result<T, String>,
}

impl<T> Entry<T> {
    pub fn title(&self, name_of: impl Fn(&T) -> String) -> String {
        match &self.item {
            Ok(i) if !name_of(i).trim().is_empty() => name_of(i),
            _ => self
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }
}

fn scan<T>(dir: &Path, scope: Scope, parse: impl Fn(&str) -> Result<T, String>) -> Vec<Entry<T>> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("toml"))
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let item = std::fs::read_to_string(&path)
                .map_err(|e| format!("no se pudo leer: {e}"))
                .and_then(|t| parse(&t));
            Entry { scope, path, item }
        })
        .collect()
}

pub fn scan_roles(dir: &Path, scope: Scope) -> Vec<Entry<Role>> {
    scan(dir, scope, role_from_toml)
}

pub fn scan_teams(dir: &Path, scope: Scope) -> Vec<Entry<Team>> {
    scan(dir, scope, team_from_toml)
}

/// Writes `text` as `<dir>/<slug of name>.toml` (atomically: temp file + rename). Returns the path.
pub fn write_text(dir: &Path, name: &str, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let slug = profiles::slug(name);
    let path = dir.join(format!("{slug}.toml"));
    let tmp = dir.join(format!("{slug}.toml.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

// ---------------------------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------------------------

/// One thing wrong with a form (`field` names the input).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub field: &'static str,
    pub message: String,
}

fn issue(field: &'static str, message: impl Into<String>) -> Issue {
    Issue {
        field,
        message: message.into(),
    }
}

/// A `when` glob: relative, no `..`, no drive.
pub fn when_problem(p: &str) -> Option<&'static str> {
    let t = p.trim();
    if t.is_empty() {
        return Some("está vacío");
    }
    if t.chars().count() > 200 {
        return Some("tiene más de 200 caracteres");
    }
    let n = t.replace('\\', "/");
    if n.starts_with('/') || n.contains(':') {
        return Some("debe ser relativo al proyecto (sin unidad ni «/» inicial)");
    }
    if n.split('/').any(|s| s == "..") {
        return Some("no puede contener «..»");
    }
    None
}

/// What is wrong with a role. `taken` are the names already used by other roles of the same folder.
pub fn validate_role(r: &Role, taken: &[String]) -> Vec<Issue> {
    let mut out = Vec::new();
    let name = r.name.trim();
    if name.is_empty() {
        out.push(issue("name", "Ponle un nombre al rol."));
    } else if name.chars().count() > 64 {
        out.push(issue("name", "Máximo 64 caracteres."));
    } else if taken.iter().any(|t| t.eq_ignore_ascii_case(name)) {
        out.push(issue(
            "name",
            "Ya hay un rol con ese nombre en esta carpeta.",
        ));
    }
    if r.focus.trim().is_empty() {
        out.push(issue("focus", "Cuenta qué mira o qué hace este rol."));
    }
    if r.focus.chars().count() > MAX_TEXT || r.output.chars().count() > MAX_TEXT {
        out.push(issue(
            "focus",
            format!("El texto no puede pasar de {MAX_TEXT} caracteres."),
        ));
    }
    if r.profile.is_none() && r.agent.is_none() {
        out.push(issue("agent", "Elige un agente o un perfil de subagente."));
    }
    for w in &r.when {
        if let Some(why) = when_problem(w) {
            out.push(issue("when", format!("«{w}» {why}.")));
        }
    }
    if r.budget_tokens == Some(0) {
        out.push(issue(
            "budget_tokens",
            "El presupuesto debe ser de al menos 1 token.",
        ));
    }
    if r.timeout == Some(0) {
        out.push(issue("timeout", "El tiempo debe ser mayor que cero."));
    }
    for c in &r.allowed_commands {
        if let Some(why) = profiles::command_pattern_error(c) {
            out.push(issue("allowed_commands", format!("«{c}» {why}.")));
        }
    }
    out
}

/// What is wrong with a team. `roles` are the names of the roles that exist.
pub fn validate_team(t: &Team, taken: &[String], roles: &[String]) -> Vec<Issue> {
    let mut out = Vec::new();
    let name = t.name.trim();
    if name.is_empty() {
        out.push(issue("name", "Ponle un nombre al equipo."));
    } else if taken.iter().any(|x| x.eq_ignore_ascii_case(name)) {
        out.push(issue(
            "name",
            "Ya hay un equipo con ese nombre en esta carpeta.",
        ));
    }
    if t.roles.is_empty() {
        out.push(issue("roles", "Elige al menos un rol."));
    }
    if t.roles.len() > MAX_ROLES {
        out.push(issue(
            "roles",
            format!("Un equipo tiene como máximo {MAX_ROLES} roles."),
        ));
    }
    for r in t.roles.iter().chain(t.synthesizer.iter()) {
        if !roles.iter().any(|x| x.eq_ignore_ascii_case(r)) {
            out.push(issue("roles", format!("El rol «{r}» no existe.")));
        }
    }
    if t.mode == "review" {
        match &t.executor {
            None => out.push(issue(
                "executor",
                "En una revisión, elige el rol que hace el cambio.",
            )),
            Some(e) if !t.roles.iter().any(|r| r.eq_ignore_ascii_case(e)) => out.push(issue(
                "executor",
                "El ejecutor tiene que ser uno de los roles del equipo.",
            )),
            _ => {}
        }
        if t.roles.len() < 2 {
            out.push(issue(
                "roles",
                "Una revisión necesita al ejecutor y al menos un revisor.",
            ));
        }
    }
    if let (Some(s), Some(e)) = (&t.synthesizer, &t.executor)
        && s.eq_ignore_ascii_case(e)
        && t.mode == "review"
    {
        out.push(issue(
            "synthesizer",
            "La síntesis no puede hacerla el ejecutor.",
        ));
    }
    if let Some(n) = t.max_concurrent
        && !(1..=8).contains(&n)
    {
        out.push(issue("max_concurrent", "La concurrencia va de 1 a 8."));
    }
    if t.budget_tokens == Some(0) {
        out.push(issue(
            "budget_tokens",
            "El presupuesto debe ser de al menos 1 token.",
        ));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Dry run
// ---------------------------------------------------------------------------------------------

/// A duration in words: «20 minutos», «90 segundos», «2 min 30 s».
fn duration_words(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} minutos", secs / 60)
    } else if secs > 60 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else {
        format!("{secs} segundos")
    }
}

/// The limits the run enforces, as the prompt tells them (same layout as the harness).
fn limits_block(timeout: Option<u64>, budget_tokens: Option<u64>) -> String {
    if timeout.is_none() && budget_tokens.is_none() {
        return String::new();
    }
    let mut s = String::from("\n## Límites de esta ejecución\n");
    if let Some(t) = timeout {
        s.push_str(&format!("- Tiempo máximo: {}.\n", duration_words(t)));
    }
    if let Some(b) = budget_tokens {
        s.push_str(&format!("- Presupuesto de tokens: {b}.\n"));
    }
    s.push_str(
        "Usa los recursos que la tarea necesite; si el tiempo se acaba, deja el trabajo en un estado \
         coherente y di qué falta.\n",
    );
    s
}

/// The prompt a role gets. **Same layout as `agent_harness::teams::engine::role_prompt`**: the app
/// crate keeps the two equal with a parity test. `budget_tokens` is the role's share of the team's
/// budget, when the team has one.
pub fn role_prompt(
    team_name: &str,
    role: &Role,
    task: &str,
    extra: Option<&str>,
    budget_tokens: Option<u64>,
) -> String {
    let output = if role.output.trim().is_empty() {
        "Un informe claro en Markdown: hallazgos o cambios, archivos afectados y siguientes pasos."
    } else {
        role.output.trim()
    };
    let mut s = format!(
        "Eres «{}» en el equipo «{}». Respondes desde tu rol; otros roles cubren el resto.\n\n## Tu rol\n{}\n\n## Formato del informe\n{}\n\n## Tarea\n{}\n",
        role.shown_name(),
        team_name,
        role.focus.trim(),
        output,
        task.trim()
    );
    s.push_str(&limits_block(role.timeout, budget_tokens));
    if let Some(x) = extra.map(str::trim).filter(|x| !x.is_empty()) {
        s.push('\n');
        s.push_str(x);
        s.push('\n');
    }
    s
}

/// What the dry run shows for one role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleDryRun {
    pub role: String,
    pub label: String,
    /// «Ejecutor», «Revisor», «Síntesis» or empty.
    pub phase: &'static str,
    pub prompt: String,
    pub effective: Effective,
    /// What the harness cannot know yet or what is wrong (a profile that does not exist...).
    pub notes: Vec<String>,
}

/// A profile stand-in for `effective`: the role's own fields over its profile's.
fn stand_in(role: &Role, profile: Option<&Profile>) -> Profile {
    let mut p = profile.cloned().unwrap_or_default();
    if let Some(a) = &role.agent {
        p.agent = a.clone();
    }
    if let Some(perm) = &role.permission {
        p.permission = perm.clone();
    }
    if let Some(w) = role.worktree {
        p.worktree = p.worktree || w;
    }
    if let Some(t) = role.timeout {
        p.timeout = Some(p.timeout.map_or(t, |x| x.min(t)));
    }
    if let Some(b) = role.budget_tokens {
        p.budget_tokens = Some(p.budget_tokens.map_or(b, |x| x.min(b)));
    }
    if let Some(a) = &role.approvals {
        p.approvals = Some(a.clone());
    }
    for c in &role.allowed_commands {
        if !p.allowed_commands.contains(c) {
            p.allowed_commands.push(c.clone());
        }
    }
    p
}

/// The share of the team's budget a role gets, exactly like `allocate_budget` with nothing spent.
fn role_share(team: &Team, role: &Role, planned: u64) -> Option<u64> {
    match team.budget_tokens {
        Some(total) => {
            let share = total.div_ceil(planned.max(1));
            Some(role.budget_tokens.unwrap_or(share).min(total))
        }
        None => role.budget_tokens,
    }
}

/// The dry run of a team over the roles and profiles that exist. Nothing is run.
pub fn dry_run(
    team: &Team,
    roles: &[Role],
    profiles_known: &[Profile],
    task: &str,
    limits: &Limits,
) -> Vec<RoleDryRun> {
    let find = |n: &str| roles.iter().find(|r| r.name.eq_ignore_ascii_case(n));
    let synth = team.synthesizer.as_deref().and_then(find);
    let mut order: Vec<(&Role, &'static str, Option<&'static str>)> = Vec::new();
    let exec = team.executor.as_deref().filter(|_| team.mode == "review");
    if let Some(e) = exec.and_then(find) {
        order.push((e, "Ejecutor", None));
    }
    for n in &team.roles {
        let Some(r) = find(n) else { continue };
        if exec.is_some_and(|e| e.eq_ignore_ascii_case(&r.name))
            || synth.is_some_and(|s| s.name == r.name)
        {
            continue;
        }
        if team.mode == "review" {
            order.push((r, "Revisor", Some(
                "## Cambio que revisas\n(aquí irán el informe del ejecutor y su diff cuando termine)",
            )));
        } else {
            order.push((r, "", None));
        }
    }
    if let Some(s) = synth {
        order.push((s, "Síntesis", Some(
            "## Informes de los roles\n(aquí irán los informes de los demás roles cuando terminen)",
        )));
    } else if team.mode == "synthesis" {
        // the orchestrator merges: no run
    }
    let planned = order.len().max(1) as u64;
    order
        .into_iter()
        .map(|(role, phase, extra)| {
            let profile = role.profile.as_deref().and_then(|n| {
                profiles_known
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(n))
            });
            let mut notes = Vec::new();
            if role.profile.is_some() && profile.is_none() {
                notes.push(format!(
                    "El perfil «{}» no existe: la ejecución se rechazaría.",
                    role.profile.as_deref().unwrap_or("")
                ));
            }
            let mut p = stand_in(role, profile);
            if let Some(total) = team.budget_tokens {
                let share = total.div_ceil(planned);
                p.budget_tokens = Some(p.budget_tokens.map_or(share, |b| b.min(total)));
            }
            let mut eff = profiles::effective(&p, limits);
            if eff.permission != "read-only" {
                eff.worktree = true;
                eff.worktree_forced = true;
            }
            let body = role_prompt(
                &team.name,
                role,
                task,
                extra,
                role_share(team, role, planned),
            );
            let prompt = match profile {
                Some(pr) => profiles::final_prompt(pr, &body, &[]),
                None => {
                    store::redact(&format!(
                        "{}\n\n=== TASK ===\n{body}",
                        profiles::PROBLEMS_BLOCK
                    ))
                    .text
                }
            };
            RoleDryRun {
                role: role.name.clone(),
                label: role.shown_name().to_string(),
                phase,
                prompt,
                effective: eff,
                notes,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str) -> Role {
        Role {
            name: name.into(),
            focus: format!("mira {name}"),
            agent: Some("codex".into()),
            ..Role::default()
        }
    }

    #[test]
    fn role_and_team_files_round_trip_and_reject_typos() {
        let r = Role {
            label: "Tester".into(),
            description: "d".into(),
            output: "findings".into(),
            when: vec!["**/*.rs".into()],
            permission: Some("accept-edits".into()),
            worktree: Some(true),
            timeout: Some(900),
            budget_tokens: Some(5),
            approvals: Some("allowlist".into()),
            allowed_commands: vec!["cargo *".into()],
            focus: "línea uno\nlínea dos".into(),
            ..role("tester")
        };
        assert_eq!(role_from_toml(&role_to_toml(&r)).unwrap(), r);
        let t = Team {
            name: "T".into(),
            mode: "review".into(),
            roles: vec!["a".into(), "b".into()],
            executor: Some("a".into()),
            synthesizer: Some("c".into()),
            max_concurrent: Some(2),
            budget_tokens: Some(9),
            description: "x".into(),
        };
        assert_eq!(team_from_toml(&team_to_toml(&t)).unwrap(), t);
        assert!(
            role_from_toml("name=\"a\"\npermision=\"x\"\n")
                .unwrap_err()
                .contains("permision")
        );
        assert!(
            team_from_toml("name=\"a\"\nrole=\"x\"\n")
                .unwrap_err()
                .contains("clave desconocida")
        );
        assert!(
            role_from_toml("name = ")
                .unwrap_err()
                .contains("TOML no válido")
        );
        assert_eq!(
            role_from_toml("name=\"a\"\ntimeout=\"15m\"\n")
                .unwrap()
                .timeout,
            Some(900)
        );
    }

    #[test]
    fn validation_says_what_to_change() {
        let issues = validate_role(&Role::default(), &[]);
        let fields: Vec<&str> = issues.iter().map(|i| i.field).collect();
        assert!(fields.contains(&"name") && fields.contains(&"focus") && fields.contains(&"agent"));
        let mut r = role("x");
        r.when = vec!["../x".into(), "".into()];
        r.allowed_commands = vec!["a; b".into()];
        r.budget_tokens = Some(0);
        assert_eq!(validate_role(&r, &["X".into()]).len(), 5);
        assert!(validate_role(&role("ok"), &[]).is_empty());
        let roles: Vec<String> = vec!["a".into(), "b".into()];
        let team = |mode: &str, execu: Option<&str>| Team {
            name: "T".into(),
            mode: mode.into(),
            roles: vec!["a".into(), "b".into()],
            executor: execu.map(String::from),
            ..Team::default()
        };
        assert!(validate_team(&team("broadcast", None), &[], &roles).is_empty());
        assert_eq!(
            validate_team(&team("review", None), &[], &roles)[0].field,
            "executor"
        );
        assert!(
            validate_team(&team("review", Some("z")), &[], &roles)
                .iter()
                .any(|i| i.field == "executor")
        );
        assert!(validate_team(&team("review", Some("a")), &[], &roles).is_empty());
        let mut t = team("broadcast", None);
        t.roles = vec!["a".into(), "ghost".into()];
        t.max_concurrent = Some(99);
        let v = validate_team(&t, &["t".into()], &roles);
        assert!(v.iter().any(|i| i.message.contains("ghost")));
        assert!(v.iter().any(|i| i.field == "max_concurrent"));
        assert!(v.iter().any(|i| i.field == "name"));
    }

    #[test]
    fn the_dry_run_shows_prompts_and_limits_for_each_role() {
        let roles = vec![
            Role {
                permission: Some("accept-edits".into()),
                ..role("backend")
            },
            role("tester"),
            Role {
                profile: Some("Nope".into()),
                agent: None,
                ..role("ghost")
            },
        ];
        let team = Team {
            name: "Equipo".into(),
            mode: "review".into(),
            roles: vec!["tester".into(), "backend".into(), "ghost".into()],
            executor: Some("backend".into()),
            budget_tokens: Some(900),
            ..Team::default()
        };
        let limits = Limits::default();
        let runs = dry_run(&team, &roles, &[], "arregla el login", &limits);
        assert_eq!(
            runs.iter().map(|r| r.role.as_str()).collect::<Vec<_>>(),
            ["backend", "tester", "ghost"]
        );
        assert_eq!(runs[0].phase, "Ejecutor");
        assert!(
            runs[0]
                .prompt
                .contains("Eres «backend» en el equipo «Equipo»")
                && runs[0].prompt.contains("arregla el login")
        );
        assert!(
            runs[0].effective.worktree,
            "an editing role has its own worktree"
        );
        assert_eq!(runs[0].effective.budget_tokens, Some(300));
        assert_eq!(runs[1].phase, "Revisor");
        assert!(runs[1].prompt.contains("cuando termine"));
        assert_eq!(runs[1].effective.permission, "read-only");
        assert!(runs[2].notes[0].contains("«Nope» no existe"));
        // the permission never exceeds Delegación
        let strict = Limits {
            max_permission: "read-only".into(),
            ..Limits::default()
        };
        let runs = dry_run(&team, &roles, &[], "t", &strict);
        assert_eq!(runs[0].effective.permission, "read-only");
        assert!(runs[0].effective.clamped);
        // a synthesizer works at the end and is not in the fan-out
        let mut t2 = team;
        t2.mode = "synthesis".into();
        t2.executor = None;
        t2.synthesizer = Some("tester".into());
        let runs = dry_run(&t2, &roles, &[], "t", &limits);
        assert_eq!(runs.last().unwrap().role, "tester");
        assert_eq!(runs.last().unwrap().phase, "Síntesis");
        assert_eq!(runs.iter().filter(|r| r.role == "tester").count(), 1);
    }

    #[test]
    fn folders_are_scanned_and_written_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let rd = roles_dir(dir.path(), Scope::Global);
        let td = teams_dir(dir.path(), Scope::Global);
        let p = write_text(&rd, "Seguridad web", &role_to_toml(&role("Seguridad web"))).unwrap();
        assert!(p.ends_with("seguridad-web.toml"));
        std::fs::write(rd.join("broken.toml"), "name = \"x\"\nbogus = 1\n").unwrap();
        write_text(
            &td,
            "Eq",
            &team_to_toml(&Team {
                name: "Eq".into(),
                roles: vec!["Seguridad web".into()],
                ..Team::default()
            }),
        )
        .unwrap();
        let roles = scan_roles(&rd, Scope::Global);
        assert_eq!(roles.len(), 2);
        assert!(roles.iter().any(|e| e.item.is_err()));
        assert_eq!(
            scan_teams(&td, Scope::Global).len(),
            1,
            "the roles folder is not scanned as teams"
        );
        assert!(scan_roles(&dir.path().join("nope"), Scope::Global).is_empty());
        assert_eq!(
            roles_dir(Path::new("C:/p"), Scope::Project),
            Path::new("C:/p/.selachi/teams/roles")
        );
    }
}
