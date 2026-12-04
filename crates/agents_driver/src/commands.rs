//! Slash commands known before the agent process exists.
//!
//! Claude Code only reports its commands (`system/init.slash_commands`) once a session runs, and
//! the chat starts the process on the first message. Until then the palette shows what is on disk:
//! the user's and the project's custom commands (`.claude/commands/**/*.md`, name = path with `:`
//! between folders) and skills (`.claude/skills/<name>/SKILL.md`), plus the few built-ins that work
//! without a terminal. When `init` arrives the agent's own list replaces this one.
//!
//! Only names, descriptions and argument hints are read from the files' front matter; nothing else.

use std::path::{Path, PathBuf};

use crate::types::{AgentKind, CommandOrigin, SlashCommand};

/// Built-ins of Claude Code that run in `-p` stream-json mode (print their output or compact the
/// session). The rest of its built-ins open an interactive panel (`/mcp`, `/config`, `/model`...)
/// and the CLI itself answers "isn't available in this environment": [`is_interactive_only`].
pub fn claude_builtins() -> Vec<SlashCommand> {
    [
        (
            "compact",
            "Compacta la conversación para liberar contexto",
            Some("[instrucciones]"),
        ),
        ("context", "Muestra el uso de la ventana de contexto", None),
        ("cost", "Muestra el coste y los tokens de la sesión", None),
        ("init", "Crea un CLAUDE.md para el proyecto", None),
    ]
    .into_iter()
    .map(|(n, d, h)| SlashCommand {
        name: n.into(),
        description: d.into(),
        hint: h.map(str::to_string),
        origin: CommandOrigin::Builtin,
    })
    .collect()
}

/// Claude Code commands that open a TUI panel and cannot run headless. Selachi answers some of
/// them natively (`/mcp`, `/context`, modes, `/model`); the rest get a clear message instead of
/// being sent to the agent just to bounce.
pub const CLAUDE_INTERACTIVE_ONLY: &[&str] = &[
    "mcp",
    "config",
    "settings",
    "model",
    "permissions",
    "allowed-tools",
    "login",
    "logout",
    "doctor",
    "ide",
    "memory",
    "agents",
    "hooks",
    "plugin",
    "plugins",
    "resume",
    "rewind",
    "theme",
    "vim",
    "terminal-setup",
    "statusline",
    "output-style",
    "bashes",
    "tasks",
    "remote-control",
    "rc",
    "install-github-app",
    "pr-comments",
    "export",
    "help",
    "status",
    "exit",
    "quit",
];

/// Is `name` (no slash) a Claude command that cannot run in a stream-json session?
pub fn is_interactive_only(name: &str) -> bool {
    CLAUDE_INTERACTIVE_ONLY.contains(&name)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// `(description, argument-hint, name)` from the `---` front matter of a markdown file.
fn front_matter(text: &str) -> (String, Option<String>, Option<String>) {
    let mut desc = String::new();
    let mut hint = None;
    let mut name = None;
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        // No front matter: the first non-empty line is the best description there is.
        let first = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("");
        return (first.chars().take(120).collect(), None, None);
    }
    for l in lines {
        let l = l.trim();
        if l == "---" {
            break;
        }
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim().trim_matches(['"', '\'']).to_string();
        match k.trim() {
            "description" => desc = v,
            "argument-hint" | "argument_hint" => hint = Some(v).filter(|h| !h.is_empty()),
            "name" => name = Some(v).filter(|n| !n.is_empty()),
            _ => {}
        }
    }
    (desc, hint, name)
}

fn read_commands(dir: &Path, out: &mut Vec<SlashCommand>) {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<SlashCommand>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() && depth < 3 {
                walk(root, &p, depth + 1, out);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md")) {
                let Ok(rel) = p.strip_prefix(root) else {
                    continue;
                };
                let name = rel
                    .with_extension("")
                    .to_string_lossy()
                    .replace(['\\', '/'], ":");
                let text = std::fs::read_to_string(&p).unwrap_or_default();
                let (description, hint, _) = front_matter(&text);
                out.push(SlashCommand {
                    name,
                    description,
                    hint,
                    origin: CommandOrigin::Custom,
                });
            }
        }
    }
    walk(dir, dir, 0, out);
}

fn read_skills(dir: &Path, out: &mut Vec<SlashCommand>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let skill = e.path().join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&skill) else {
            continue;
        };
        let (description, hint, name) = front_matter(&text);
        out.push(SlashCommand {
            name: name.unwrap_or_else(|| e.file_name().to_string_lossy().into_owned()),
            description,
            hint,
            origin: CommandOrigin::Skill,
        });
    }
}

/// The commands the agent will have, read from disk. Project entries win over the user's.
/// Empty for agents that do not take slash commands through their protocol until they report them
/// (ACP agents list theirs in `available_commands_update`).
pub fn discover(kind: &AgentKind, cwd: &Path) -> Vec<SlashCommand> {
    if *kind != AgentKind::ClaudeCode {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut bases = vec![cwd.join(".claude")];
    if let Some(h) = home() {
        bases.push(h.join(".claude"));
    }
    for base in &bases {
        read_commands(&base.join("commands"), &mut found);
        read_skills(&base.join("skills"), &mut found);
    }
    let mut out = claude_builtins();
    for c in found {
        if !out.iter().any(|o| o.name == c.name) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter_fields() {
        let t = "---\ndescription: \"Hace algo\"\nargument-hint: [archivo]\nname: foo\n---\ncuerpo";
        assert_eq!(
            front_matter(t),
            (
                "Hace algo".into(),
                Some("[archivo]".into()),
                Some("foo".into())
            )
        );
        assert_eq!(front_matter("# T\n\nPrimera linea").0, "Primera linea");
    }

    #[test]
    fn discovers_project_commands_and_skills() {
        let dir = std::env::temp_dir().join(format!("sel-cmds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cmds = dir.join(".claude/commands/git");
        std::fs::create_dir_all(&cmds).unwrap();
        std::fs::write(cmds.join("sync.md"), "---\ndescription: Sync\n---\nx").unwrap();
        std::fs::write(dir.join(".claude/commands/ship.md"), "Publica todo").unwrap();
        let sk = dir.join(".claude/skills/pdf");
        std::fs::create_dir_all(&sk).unwrap();
        std::fs::write(
            sk.join("SKILL.md"),
            "---\nname: pdf\ndescription: Lee PDFs\n---\n",
        )
        .unwrap();
        let found = discover(&AgentKind::ClaudeCode, &dir);
        let by = |n: &str| found.iter().find(|c| c.name == n).cloned();
        assert_eq!(by("git:sync").unwrap().description, "Sync");
        assert_eq!(by("ship").unwrap().origin, CommandOrigin::Custom);
        assert_eq!(by("pdf").unwrap().origin, CommandOrigin::Skill);
        assert!(by("compact").is_some());
        assert!(discover(&AgentKind::Codex, &dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_only_names() {
        assert!(is_interactive_only("mcp"));
        assert!(!is_interactive_only("compact"));
    }
}
