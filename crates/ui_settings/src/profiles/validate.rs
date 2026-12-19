use super::{
    AGENT_IDS, APPROVAL_MODES, CATEGORIES, EFFORTS, MAX_ALLOWED_COMMANDS, MAX_CHECK_CHARS,
    MAX_CHECKS, MAX_CONTEXT_FILES, MAX_INSTRUCTIONS, OUTPUT_FORMATS, PERMISSIONS, Profile,
};
use std::collections::BTreeSet;
use std::path::Path;

// ---------------------------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------------------------

/// A problem with one field of a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// `name`, `agent`, `timeout`...
    pub field: &'static str,
    pub message: String,
}

fn issue(field: &'static str, message: impl Into<String>) -> Issue {
    Issue {
        field,
        message: message.into(),
    }
}

/// Whether `path` is a safe project-relative path: no drive, no leading slash, no `..`.
pub fn context_path_error(path: &str) -> Option<&'static str> {
    let p = path.trim();
    if p.is_empty() {
        return Some("La ruta está vacía.");
    }
    let norm = p.replace('\\', "/");
    if norm.starts_with('/') || norm.starts_with("//") || norm.chars().nth(1) == Some(':') {
        return Some("Debe ser una ruta relativa al proyecto.");
    }
    if norm.split('/').any(|c| c == "..") {
        return Some("No puede salir de la carpeta del proyecto (..).");
    }
    None
}

/// Turns what the user picked or typed into the stored form: forward slashes, relative to
/// `project_root` when it is an absolute path inside it. `None` when it points outside.
pub fn normalize_context_path(input: &str, project_root: Option<&Path>) -> Option<String> {
    let p = input.trim().replace('\\', "/");
    if let Some(root) = project_root {
        let root_s = root.to_string_lossy().replace('\\', "/");
        let root_s = root_s.trim_end_matches('/');
        if p.len() > root_s.len()
            && p[..root_s.len()].eq_ignore_ascii_case(root_s)
            && p[root_s.len()..].starts_with('/')
        {
            return Some(p[root_s.len() + 1..].to_string());
        }
    }
    context_path_error(&p).is_none().then_some(p)
}

/// Why an `allowed_commands` pattern cannot be used (same rules as the harness: a command that chains
/// or redirects never matches the allowlist).
pub fn command_pattern_error(c: &str) -> Option<&'static str> {
    let t = c.trim();
    if t.is_empty() || t.chars().count() > 200 || t.chars().any(|ch| ch.is_control()) {
        return Some("escribe un patrón de comando (1 a 200 caracteres, sin saltos de línea).");
    }
    if t.contains([';', '|', '&', '>', '<', '`']) || t.contains("$(") {
        return Some(
            "no puede llevar ; | & > < ` ni $(: un comando encadenado o con redirección nunca se aprueba solo.",
        );
    }
    if t.trim_matches(['*', '?', ' ']).is_empty() {
        return Some("casaría con todo; nombra el programa (por ejemplo `cargo *`).");
    }
    None
}

/// Why a `write_scope` glob cannot be used: it must stay inside the project (relative, no `..`).
pub fn glob_error(glob: &str) -> Option<&'static str> {
    let g = glob.trim().replace('\\', "/");
    if g.is_empty() {
        return Some("Escribe un patrón de ruta (glob).");
    }
    if g.starts_with('/') || g.chars().nth(1) == Some(':') {
        return Some("Debe ser relativa al proyecto (sin C:\\ ni /).");
    }
    if g.split('/').any(|c| c == "..") {
        return Some("No puede salir de la carpeta del proyecto (..).");
    }
    None
}

/// Why a `checks` command cannot be used (Selachi runs it itself; chains are allowed).
pub fn check_error(cmd: &str) -> Option<String> {
    let c = cmd.trim();
    if c.is_empty() {
        return Some("Un check no puede estar vacío.".into());
    }
    if c.chars().count() > MAX_CHECK_CHARS {
        return Some(format!("Máximo {MAX_CHECK_CHARS} caracteres por check."));
    }
    None
}

/// Every problem of `p`. `taken` are the names of the other profiles of the same scope.
pub fn validate(p: &Profile, taken: &[String]) -> Vec<Issue> {
    let mut v = Vec::new();
    let name = p.name.trim();
    if name.is_empty() {
        v.push(issue("name", "Escribe un nombre."));
    } else if name.chars().count() > 64 {
        v.push(issue("name", "Máximo 64 caracteres."));
    } else if name
        .chars()
        .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
    {
        v.push(issue("name", "No uses \\ / : * ? \" < > | en el nombre."));
    } else if taken.iter().any(|t| t.trim().eq_ignore_ascii_case(name)) {
        v.push(issue(
            "name",
            "Ya existe un perfil con ese nombre en este ámbito.",
        ));
    }
    let agent_ok = AGENT_IDS.contains(&p.agent.as_str())
        || p.agent
            .strip_prefix("acp:")
            .is_some_and(|c| !c.trim().is_empty());
    if !agent_ok {
        v.push(issue(
            "agent",
            "Elige un agente (claude, codex, opencode, gemini, agy) o acp:<comando>.",
        ));
    }
    if let Some(e) = p.effort.as_deref()
        && !EFFORTS.contains(&e)
    {
        v.push(issue(
            "effort",
            "Esfuerzo no válido (low, medium, high, xhigh o max).",
        ));
    }
    if p.permission == "full" {
        v.push(issue(
            "permission",
            "El acceso completo no se puede delegar. Elige accept-edits como máximo.",
        ));
    } else if !PERMISSIONS.contains(&p.permission.as_str()) {
        v.push(issue(
            "permission",
            "Permiso no válido (read-only, ask o accept-edits).",
        ));
    }
    if let Some(t) = p.timeout
        && !(10..=86_400).contains(&t)
    {
        v.push(issue("timeout", "Entre 10 segundos y 24 horas."));
    }
    if p.budget_tokens == Some(0) {
        v.push(issue(
            "budget_tokens",
            "Usa un número mayor que 0, o déjalo vacío para no limitar.",
        ));
    }
    if !OUTPUT_FORMATS.contains(&p.output_format.as_str()) {
        v.push(issue(
            "output_format",
            "Formato no válido (text, json o diff).",
        ));
    }
    let category = p.category.as_deref().map(|c| c.trim().to_ascii_lowercase());
    if let Some(c) = category.as_deref()
        && !CATEGORIES.contains(&c)
    {
        v.push(issue(
            "category",
            "Categoría no válida (principal o especializado).",
        ));
    }
    if let Some((bad, why)) = p
        .write_scope
        .iter()
        .find_map(|g| glob_error(g).map(|w| (g, w)))
    {
        v.push(issue("write_scope", format!("«{bad}»: {why}")));
    }
    if p.checks.len() > MAX_CHECKS {
        v.push(issue("checks", format!("Máximo {MAX_CHECKS} checks.")));
    }
    if let Some((bad, why)) = p.checks.iter().find_map(|c| check_error(c).map(|w| (c, w))) {
        v.push(issue("checks", format!("«{bad}»: {why}")));
    }
    if p.instructions.chars().count() > MAX_INSTRUCTIONS {
        v.push(issue(
            "instructions",
            format!("Máximo {MAX_INSTRUCTIONS} caracteres."),
        ));
    }
    let allow: BTreeSet<String> = p
        .allowed_tools
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    if let Some(both) = p
        .denied_tools
        .iter()
        .find(|t| allow.contains(&t.to_ascii_lowercase()))
    {
        v.push(issue(
            "denied_tools",
            format!("«{both}» está a la vez permitida y prohibida."),
        ));
    }
    if let Some(a) = p.approvals.as_deref()
        && !APPROVAL_MODES.contains(&a)
    {
        v.push(issue(
            "approvals",
            "Modo no válido (ask, allowlist o auto).",
        ));
    }
    if p.allowed_commands.len() > MAX_ALLOWED_COMMANDS {
        v.push(issue(
            "allowed_commands",
            format!("Máximo {MAX_ALLOWED_COMMANDS} comandos permitidos."),
        ));
    }
    if let Some((bad, why)) = p
        .allowed_commands
        .iter()
        .find_map(|c| command_pattern_error(c).map(|w| (c, w)))
    {
        v.push(issue("allowed_commands", format!("«{bad}»: {why}")));
    }
    if p.context_files.len() > MAX_CONTEXT_FILES {
        v.push(issue(
            "context_files",
            format!("Máximo {MAX_CONTEXT_FILES} archivos de contexto."),
        ));
    }
    if let Some(bad) = p
        .context_files
        .iter()
        .find(|f| context_path_error(f).is_some())
    {
        v.push(issue(
            "context_files",
            format!(
                "«{bad}»: {}",
                context_path_error(bad).unwrap_or("ruta no válida")
            ),
        ));
    }
    if let Some(glob) = p
        .context_files
        .iter()
        .find(|f| f.contains('*') || f.contains('?'))
    {
        v.push(issue(
            "context_files",
            format!("«{glob}»: no se admiten comodines, lista los archivos."),
        ));
    }
    if let Some(bad) = p
        .allowed_tools
        .iter()
        .chain(p.denied_tools.iter())
        .find(|t| t.trim().is_empty() || t.len() > 200 || t.trim().starts_with('-'))
    {
        v.push(issue(
            "allowed_tools",
            format!("«{bad}» no es un nombre de herramienta válido (no puede empezar con `-`)."),
        ));
    }
    if let Some(s) = p.output_schema.as_deref().filter(|s| !s.trim().is_empty()) {
        if p.output_format != "json" {
            v.push(issue(
                "output_schema",
                "El esquema solo se usa con el formato JSON.",
            ));
        } else if context_path_error(s).is_some() {
            v.push(issue(
                "output_schema",
                "Ruta relativa a la carpeta del perfil, sin salir de ella.",
            ));
        }
    }
    v
}
