use super::Profile;

// ---------------------------------------------------------------------------------------------
// TOML
// ---------------------------------------------------------------------------------------------

fn escape_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", escape_basic(s))
}

fn multiline(s: &str) -> String {
    let mut body = String::with_capacity(s.len());
    for ch in s.replace("\r\n", "\n").chars() {
        match ch {
            '\\' => body.push_str("\\\\"),
            '\n' | '\t' => body.push(ch),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                body.push_str(&format!("\\u{:04X}", c as u32))
            }
            c => body.push(c),
        }
    }
    // three quotes in a row would end the string: break the run
    let body = body.replace("\"\"\"", "\"\"\\\"");
    let trailing = if body.ends_with('\n') { "" } else { "\n" };
    format!("\"\"\"\n{body}{trailing}\"\"\"")
}

fn list(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|i| quoted(i)).collect();
    format!("[{}]", parts.join(", "))
}

/// The file text of a profile (stable key order, empty optionals left out).
pub fn to_toml(p: &Profile) -> String {
    let mut out = String::new();
    out.push_str(&format!("name = {}\n", quoted(&p.name)));
    if !p.description.trim().is_empty() {
        out.push_str(&format!("description = {}\n", quoted(p.description.trim())));
    }
    out.push_str(&format!("agent = {}\n", quoted(&p.agent)));
    if let Some(m) = p.model.as_deref().filter(|m| !m.trim().is_empty()) {
        out.push_str(&format!("model = {}\n", quoted(m.trim())));
    }
    if let Some(e) = p.effort.as_deref().filter(|e| !e.trim().is_empty()) {
        out.push_str(&format!("effort = {}\n", quoted(e.trim())));
    }
    out.push_str(&format!("permission = {}\n", quoted(&p.permission)));
    out.push_str(&format!("worktree = {}\n", p.worktree));
    if let Some(t) = p.timeout {
        out.push_str(&format!("timeout = {t}\n"));
    }
    if let Some(b) = p.budget_tokens {
        out.push_str(&format!("budget_tokens = {b}\n"));
    }
    if !p.allowed_tools.is_empty() {
        out.push_str(&format!("allowed_tools = {}\n", list(&p.allowed_tools)));
    }
    if !p.denied_tools.is_empty() {
        out.push_str(&format!("denied_tools = {}\n", list(&p.denied_tools)));
    }
    if let Some(a) = p.approvals.as_deref().filter(|a| !a.trim().is_empty()) {
        out.push_str(&format!("approvals = {}\n", quoted(a.trim())));
    }
    if !p.allowed_commands.is_empty() {
        out.push_str(&format!(
            "allowed_commands = {}\n",
            list(&p.allowed_commands)
        ));
    }
    if !p.context_files.is_empty() {
        out.push_str(&format!("context_files = {}\n", list(&p.context_files)));
    }
    out.push_str(&format!("output_format = {}\n", quoted(&p.output_format)));
    if let Some(s) = p.output_schema.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("output_schema = {}\n", quoted(s.trim())));
    }
    if let Some(c) = p.category.as_deref().filter(|c| !c.trim().is_empty()) {
        out.push_str(&format!("category = {}\n", quoted(c.trim())));
    }
    if !p.write_scope.is_empty() {
        out.push_str(&format!("write_scope = {}\n", list(&p.write_scope)));
    }
    if !p.checks.is_empty() {
        out.push_str(&format!("checks = {}\n", list(&p.checks)));
    }
    if p.memory {
        out.push_str("memory = true\n");
    }
    if let Some(b) = p.wait_for_background {
        out.push_str(&format!("wait_for_background = {b}\n"));
    }
    if let Some(b) = p.agent_preamble {
        out.push_str(&format!("agent_preamble = {b}\n"));
    }
    if !p.instructions.trim().is_empty() {
        out.push_str(&format!(
            "instructions = {}\n",
            multiline(p.instructions.trim_end())
        ));
    }
    out
}

fn str_field(t: &toml::Table, key: &str) -> Result<Option<String>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(toml::Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{key}` debe ser texto")),
    }
}

fn bool_field(t: &toml::Table, key: &str) -> Result<Option<bool>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(toml::Value::Boolean(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("`{key}` debe ser true o false")),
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
            parse_duration_text(s).map(Some).ok_or_else(|| {
                format!("`timeout` no se entiende: «{s}» (usa segundos, «15m» o «90s»)")
            })
        }
        Some(_) => Err(format!("`{key}` debe ser un número")),
    }
}

/// `"15m"`, `"90s"`, `"1h"` or plain seconds.
pub fn parse_duration_text(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mult) = if let Some(n) = s.strip_suffix('h') {
        (n, 3600)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1)
    } else {
        (s.as_str(), 1)
    };
    num.trim().parse::<u64>().ok().map(|n| n * mult)
}

/// Keys a profile file may have (the harness parses with `deny_unknown_fields`).
pub const KNOWN_KEYS: [&str; 23] = [
    "name",
    "description",
    "agent",
    "model",
    "effort",
    "permission",
    "worktree",
    "timeout",
    "budget_tokens",
    "instructions",
    "allowed_tools",
    "denied_tools",
    "approvals",
    "allowed_commands",
    "context_files",
    "output_format",
    "output_schema",
    "category",
    "write_scope",
    "checks",
    "memory",
    "wait_for_background",
    "agent_preamble",
];

/// Reads a profile from the text of a `.toml` file.
pub fn from_toml(text: &str) -> Result<Profile, String> {
    let t: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| format!("TOML no válido: {}", e.message()))?;
    // Like the harness: an unknown key is an error (a typo must not silently drop a restriction).
    if let Some(k) = t.keys().find(|k| !KNOWN_KEYS.contains(&k.as_str())) {
        return Err(format!(
            "clave desconocida `{k}` (el harness rechaza los archivos con claves que no conoce)"
        ));
    }
    let d = Profile::default();
    Ok(Profile {
        name: str_field(&t, "name")?.unwrap_or_default(),
        description: str_field(&t, "description")?.unwrap_or_default(),
        agent: str_field(&t, "agent")?.unwrap_or(d.agent),
        model: str_field(&t, "model")?.filter(|m| !m.trim().is_empty()),
        effort: str_field(&t, "effort")?.filter(|m| !m.trim().is_empty()),
        permission: str_field(&t, "permission")?
            .map(|p| p.trim().to_ascii_lowercase().replace('_', "-"))
            .unwrap_or(d.permission),
        worktree: match t.get("worktree") {
            None => false,
            Some(toml::Value::Boolean(b)) => *b,
            Some(_) => return Err("`worktree` debe ser true o false".into()),
        },
        timeout: count_field(&t, "timeout")?,
        budget_tokens: count_field(&t, "budget_tokens")?,
        instructions: str_field(&t, "instructions")?
            .map(|s| s.trim_end().to_string())
            .unwrap_or_default(),
        allowed_tools: list_field(&t, "allowed_tools")?,
        denied_tools: list_field(&t, "denied_tools")?,
        approvals: str_field(&t, "approvals")?
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty()),
        allowed_commands: list_field(&t, "allowed_commands")?,
        context_files: list_field(&t, "context_files")?,
        output_format: str_field(&t, "output_format")?.unwrap_or(d.output_format),
        output_schema: str_field(&t, "output_schema")?.filter(|s| !s.trim().is_empty()),
        category: str_field(&t, "category")?
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty()),
        write_scope: list_field(&t, "write_scope")?,
        checks: list_field(&t, "checks")?,
        memory: bool_field(&t, "memory")?.unwrap_or(false),
        wait_for_background: bool_field(&t, "wait_for_background")?,
        agent_preamble: bool_field(&t, "agent_preamble")?,
    })
}

/// Explicit conversion of a Claude Code subagent (`.claude/agents/*.md`: frontmatter + body).
/// Read-only: the profile asks for `read-only` whatever the original allowed, and the user reviews it.
pub fn from_claude_md(text: &str, fallback_name: &str) -> Result<Profile, String> {
    let text = text.replace("\r\n", "\n");
    let rest = text
        .strip_prefix("---\n")
        .ok_or("El archivo no empieza con un frontmatter (---)")?;
    let (front, body) = rest
        .split_once("\n---")
        .ok_or("Falta el cierre (---) del frontmatter")?;
    let body = body.trim_start_matches('-').trim_start_matches('\n');
    let mut p = Profile {
        name: fallback_name.to_string(),
        agent: "claude".into(),
        permission: "read-only".into(),
        instructions: body.trim().to_string(),
        ..Profile::default()
    };
    for line in front.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim().trim_matches('"').trim_matches('\'').trim();
        match k.trim() {
            "name" if !v.is_empty() => p.name = v.to_string(),
            "description" => p.description = v.to_string(),
            "model" if !v.is_empty() && v != "inherit" => p.model = Some(v.to_string()),
            "tools" => {
                p.allowed_tools = v
                    .trim_matches(['[', ']'])
                    .split(',')
                    .map(|s| s.trim().trim_matches('"').to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            _ => {}
        }
    }
    Ok(p)
}

/// The text of `p` on top of an existing file: the keys the editor knows are replaced (or removed
/// when no longer set), and every other line (comments, keys of a newer format) is left untouched.
pub fn to_toml_merged(existing: &str, p: &Profile) -> String {
    let Ok(mut doc) = existing.parse::<toml_edit::DocumentMut>() else {
        return to_toml(p);
    };
    let fresh = to_toml(p);
    let Ok(new_doc) = fresh.parse::<toml_edit::DocumentMut>() else {
        return fresh;
    };
    for (key, item) in new_doc.iter() {
        doc[key] = item.clone();
    }
    for key in KNOWN_KEYS {
        if !new_doc.contains_key(key) {
            doc.remove(key);
        }
    }
    doc.to_string()
}
