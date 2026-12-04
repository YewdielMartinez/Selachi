//! The slash palette of the composer: finding the `/query` under the caret and ranking commands.
//! Pure (see `chat_core::slash` for what each command does once chosen).

use std::ops::Range;

use agents_driver::{AgentKind, CommandOrigin, SlashCommand};

/// The `/query` being typed: the first word of the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashQuery {
    /// Byte range of the token, `/` included.
    pub range: Range<usize>,
    pub query: String,
}

/// The slash token at `caret`: the message starts with `/` (leading spaces allowed), the caret is
/// still inside that first word and the word has no further `/` (a path is not a command).
pub fn slash_at(text: &str, caret: usize) -> Option<SlashQuery> {
    let caret = caret.min(text.len());
    if !text.is_char_boundary(caret) {
        return None;
    }
    let start = text.len() - text.trim_start().len();
    let rest = &text[start..];
    let word_end = start + rest.find(char::is_whitespace).unwrap_or(rest.len());
    if caret < start + 1 || caret > word_end || !rest.starts_with('/') {
        return None;
    }
    let query = &text[start + 1..word_end];
    if query.contains('/') {
        return None;
    }
    Some(SlashQuery {
        range: start..word_end,
        query: query.to_string(),
    })
}

fn rank(c: &SlashCommand, q: &str) -> Option<u32> {
    if q.is_empty() {
        return Some(match c.origin {
            CommandOrigin::Builtin => 0,
            CommandOrigin::Skill => 1,
            CommandOrigin::Custom => 2,
            CommandOrigin::Plugin => 3,
        });
    }
    let (n, d) = (c.name.to_lowercase(), c.description.to_lowercase());
    if n == q {
        Some(0)
    } else if n.starts_with(q) {
        Some(1)
    } else if n.contains(q) {
        Some(2)
    } else if d.contains(q) {
        Some(3)
    } else {
        None
    }
}

/// The best `limit` commands for `query` (case-insensitive; names first, then descriptions).
pub fn filter_commands(commands: &[SlashCommand], query: &str, limit: usize) -> Vec<SlashCommand> {
    let q = query.to_lowercase();
    let mut v: Vec<(u32, &SlashCommand)> = commands
        .iter()
        .filter_map(|c| rank(c, &q).map(|r| (r, c)))
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.name.cmp(&b.1.name)));
    v.into_iter().take(limit).map(|(_, c)| c.clone()).collect()
}

/// What Selachi answers natively for `agent` (listed in the palette next to the agent's own
/// commands, so `/mcp` and `/context` are found by typing like the rest).
pub fn native_commands(agent: &AgentKind) -> Vec<SlashCommand> {
    let mk = |n: &str, d: &str| SlashCommand::new(n, d, CommandOrigin::Builtin);
    match agent {
        AgentKind::ClaudeCode => vec![
            mk("mcp", "Servidores MCP y su estado"),
            mk("context", "Uso de la ventana de contexto"),
            mk("permissions", "Cambiar el modo de permisos"),
            mk("model", "Cambiar de modelo"),
            mk(
                "remote-control",
                "No disponible en el chat (solo en la terminal de Claude Code)",
            ),
        ],
        AgentKind::Codex => Vec::new(),
        _ => vec![
            mk("mode", "Cambiar el modo del agente"),
            mk("model", "Cambiar de modelo"),
        ],
    }
}

/// The palette's list: the agent's commands (or the ones found on disk before it starts) plus
/// the native ones that are not already there.
pub fn palette(
    agent: &AgentKind,
    reported: &[SlashCommand],
    discovered: &[SlashCommand],
) -> Vec<SlashCommand> {
    let base = if reported.is_empty() {
        discovered
    } else {
        reported
    };
    let mut out: Vec<SlashCommand> = base.to_vec();
    for n in native_commands(agent) {
        if !out.iter().any(|c| c.name == n.name) {
            out.push(n);
        }
    }
    out
}

/// Short tag of a command's origin for the palette row.
pub fn origin_label(o: CommandOrigin) -> &'static str {
    match o {
        CommandOrigin::Builtin => "",
        CommandOrigin::Skill => "skill",
        CommandOrigin::Custom => "comando",
        CommandOrigin::Plugin => "plugin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(n: &str, d: &str, o: CommandOrigin) -> SlashCommand {
        SlashCommand::new(n, d, o)
    }

    #[test]
    fn token_under_the_caret() {
        let q = slash_at("/com", 4).unwrap();
        assert_eq!((q.range, q.query.as_str()), (0..4, "com"));
        assert_eq!(slash_at("/", 1).unwrap().query, "");
        assert_eq!(slash_at("  /x arg", 4).unwrap().range, 2..4);
        // caret already in the arguments, or not a command at all
        assert!(slash_at("/compact now", 9).is_none());
        assert!(slash_at("hola /x", 7).is_none());
        assert!(slash_at("/usr/bin", 4).is_none());
        assert!(slash_at("/x", 0).is_none());
    }

    #[test]
    fn ranking_prefers_names_then_descriptions() {
        let all = vec![
            cmd("review", "Revisa un PR", CommandOrigin::Builtin),
            cmd("pdf", "Lee y revisa PDFs", CommandOrigin::Skill),
            cmd("preview", "x", CommandOrigin::Custom),
            cmd("rev", "x", CommandOrigin::Custom),
        ];
        let names = |q: &str| {
            filter_commands(&all, q, 10)
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("rev"), ["rev", "review", "preview", "pdf"]);
        assert_eq!(names("zzz"), Vec::<String>::new());
        assert_eq!(names("")[0], "review", "built-ins first on an empty query");
        assert_eq!(filter_commands(&all, "", 2).len(), 2);
    }

    #[test]
    fn palette_merges_native_entries_once() {
        let reported = vec![cmd("mcp", "del agente", CommandOrigin::Custom)];
        let p = palette(
            &AgentKind::ClaudeCode,
            &reported,
            &[cmd("old", "", CommandOrigin::Custom)],
        );
        assert_eq!(p.iter().filter(|c| c.name == "mcp").count(), 1);
        assert!(p.iter().any(|c| c.name == "context"));
        assert!(
            !p.iter().any(|c| c.name == "old"),
            "reported list wins over disk"
        );
        let p = palette(
            &AgentKind::ClaudeCode,
            &[],
            &[cmd("old", "", CommandOrigin::Custom)],
        );
        assert!(p.iter().any(|c| c.name == "old"));
        assert!(palette(&AgentKind::Codex, &[], &[]).is_empty());
    }
}
