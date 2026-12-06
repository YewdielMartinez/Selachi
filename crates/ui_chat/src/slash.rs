//! The slash palette of the composer: finding the `/query` under the caret, ranking commands and
//! grouping them by where they come from. Pure (see `chat_core::slash` for what each command does
//! once chosen).

use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use agents_driver::{AgentKind, CommandOrigin, CommandSource, SlashCommand};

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

/// `q`'s characters appear in `name` in the same order (`prv` matches `preview`).
fn subsequence(name: &str, q: &str) -> bool {
    let mut chars = name.chars();
    q.chars().all(|qc| chars.any(|nc| nc == qc))
}

/// Match tier of `c` for `q` (lower is better), `None` when it does not match at all.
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
    } else if subsequence(&n, q) {
        Some(3)
    } else if d.contains(q) {
        Some(4)
    } else {
        None
    }
}

/// The top-level section of the palette a command is listed under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    /// The agent's built-ins, custom commands and plugin commands.
    Commands,
    /// Skills, from the project, the user or a plugin.
    Skills,
    /// MCP prompts and tools the agent exposes (`mcp__server__prompt`).
    Mcp,
}

/// What section a command belongs to. MCP prompts are recognised by the `mcp__` prefix the
/// agents use; skills by their origin; everything else is a command.
pub fn section_of(c: &SlashCommand) -> Section {
    if c.name.starts_with("mcp__") {
        Section::Mcp
    } else if c.origin == CommandOrigin::Skill {
        Section::Skills
    } else {
        Section::Commands
    }
}

/// The header of a section in the palette.
pub fn section_label(s: Section) -> &'static str {
    match s {
        Section::Commands => "Comandos",
        Section::Skills => "Skills",
        Section::Mcp => "MCP",
    }
}

fn section_rank(s: Section) -> u8 {
    match s {
        Section::Commands => 0,
        Section::Skills => 1,
        Section::Mcp => 2,
    }
}

/// Where a skill comes from, ordered project → user → plugin → agent, with the plugin name so
/// plugins stay together and sorted.
fn skill_source_rank(c: &SlashCommand) -> (u8, String) {
    match &c.source {
        CommandSource::Project => (0, String::new()),
        CommandSource::User => (1, String::new()),
        CommandSource::Plugin(name) => (2, name.clone()),
        CommandSource::Agent => (3, String::new()),
    }
}

/// The discrete label shown on the right of a skill row (its origin).
pub fn skill_source_label(c: &SlashCommand) -> String {
    match &c.source {
        CommandSource::Project => "Proyecto".into(),
        CommandSource::User => "Usuario".into(),
        CommandSource::Plugin(name) => name.clone(),
        CommandSource::Agent => "Agente".into(),
    }
}

/// The sort key that keeps `filter_commands` grouped by section (and, inside Skills, by origin):
/// the section, its sub-order and the plugin name when it has one. It is a *stable* sort, so the
/// ranking already applied (best match first, then name) is kept inside each section.
fn sort_key(c: &SlashCommand) -> (u8, u8, String) {
    let section = section_of(c);
    let (sub, sub_name) = match section {
        // Commands keep the match ranking (the section is already their group).
        Section::Commands | Section::Mcp => (0, String::new()),
        Section::Skills => skill_source_rank(c),
    };
    (section_rank(section), sub, sub_name)
}

/// How many entries each section of a `filter_commands` result holds, in the order the sections
/// are listed (the result is already grouped by section). Kept for callers that want the labels;
/// the palette itself uses [`palette_counts`], which also lists an empty `Skills` section.
#[allow(dead_code)]
pub fn section_counts(items: &[SlashCommand]) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for c in items {
        let label = section_label(section_of(c)).to_string();
        match out.last_mut() {
            Some((name, count)) if *name == label => *count += 1,
            _ => out.push((label, 1)),
        }
    }
    out
}

/// The sections the palette paints, in order, with their entry counts. `Skills` is always listed
/// (even with zero entries) because it holds the fixed "add skill" row; the other sections only
/// appear when they have entries.
pub fn palette_counts(items: &[SlashCommand]) -> Vec<(Section, usize)> {
    let mut counts = [
        (Section::Commands, 0usize),
        (Section::Skills, 0),
        (Section::Mcp, 0),
    ];
    for c in items {
        let ix = match section_of(c) {
            Section::Commands => 0,
            Section::Skills => 1,
            Section::Mcp => 2,
        };
        counts[ix].1 += 1;
    }
    counts
        .into_iter()
        .filter(|(s, n)| *s == Section::Skills || *n > 0)
        .collect()
}

/// One selectable row of the palette: a command from the filtered list, or the fixed "add skill"
/// action that lives at the end of the Skills section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteEntry {
    /// Index into the filtered commands.
    Command(usize),
    /// The fixed "+ Agregar skill…" row.
    AddSkill,
}

/// Where the "add skill" row goes: after the Skills section, before the first MCP entry (or at the
/// end when there is no MCP). The palette lists commands grouped by section, so this is simply the
/// position of the first non-MCP entry that is MCP.
pub fn add_skill_at(items: &[SlashCommand]) -> usize {
    items
        .iter()
        .take_while(|c| section_of(c) != Section::Mcp)
        .count()
}

/// The palette's selectable entries in display order (commands plus the fixed "add skill" row).
/// The header rows are added by the renderer and do not take part in the keyboard highlight.
pub fn palette_entries(items: &[SlashCommand]) -> Vec<PaletteEntry> {
    let at = add_skill_at(items);
    let mut out = Vec::with_capacity(items.len() + 1);
    for i in 0..items.len() {
        if i == at {
            out.push(PaletteEntry::AddSkill);
        }
        out.push(PaletteEntry::Command(i));
    }
    if at == items.len() {
        out.push(PaletteEntry::AddSkill);
    }
    out
}

/// Where a skill the user creates is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillScope {
    /// `<project>/.claude/skills`.
    Project,
    /// `<home>/.claude/skills`.
    User,
}

/// The folder a skill of `scope` lives in (`.claude/skills`), when the root it needs is known.
pub fn skill_dir(
    scope: SkillScope,
    project_root: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    match scope {
        SkillScope::Project => project_root.map(|r| r.join(".claude").join("skills")),
        SkillScope::User => home.map(|h| h.join(".claude").join("skills")),
    }
}

/// The user's home folder, as the command discovery understands it (`USERPROFILE` or `HOME`).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// A folder-safe slug for the skill's name: lowercase alphanumerics, everything else folded into
/// single hyphens, no leading or trailing hyphen.
pub fn skill_slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let slug = out.trim_matches('-').to_string();
    if slug.is_empty() {
        "skill".into()
    } else {
        slug
    }
}

fn yaml_string(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace(['\n', '\r'], " ")
    )
}

/// The contents of a `SKILL.md`: `name`/`description` front matter (name = the slug) and the
/// instructions as the body.
pub fn skill_markdown(slug: &str, description: &str, instructions: &str) -> String {
    format!(
        "---\nname: {slug}\ndescription: {}\n---\n\n{}\n",
        yaml_string(description),
        instructions.trim_end()
    )
}

/// Writes `<dir>/<slug>/SKILL.md` and returns the file. Refuses to overwrite an existing skill.
pub fn write_skill(
    dir: &Path,
    name: &str,
    description: &str,
    instructions: &str,
) -> io::Result<PathBuf> {
    let slug = skill_slug(name);
    let folder = dir.join(&slug);
    let file = folder.join("SKILL.md");
    if file.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Ya existe una skill en {}", file.display()),
        ));
    }
    std::fs::create_dir_all(&folder)?;
    std::fs::write(&file, skill_markdown(&slug, description, instructions))?;
    Ok(file)
}

/// The best `limit` commands for `query` (case-insensitive; names first, then fuzzy names, then
/// descriptions). They are listed group by group, so the palette can put a header above each.
pub fn filter_commands(commands: &[SlashCommand], query: &str, limit: usize) -> Vec<SlashCommand> {
    let q = query.to_lowercase();
    let mut v: Vec<(u32, &SlashCommand)> = commands
        .iter()
        .filter_map(|c| rank(c, &q).map(|r| (r, c)))
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.name.cmp(&b.1.name)));
    let mut out: Vec<SlashCommand> = v.into_iter().take(limit).map(|(_, c)| c.clone()).collect();
    out.sort_by_cached_key(sort_key);
    out
}

/// What Selachi answers natively for `agent` (listed in the palette next to the agent's own
/// commands, so `/mcp` and `/context` are found by typing like the rest).
pub fn native_commands(agent: &AgentKind) -> Vec<SlashCommand> {
    let mk = |n: &str, d: &str| SlashCommand::new(n, d, CommandOrigin::Builtin);
    let mut out = match agent {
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
    };
    out.push(mk(
        agents_driver::commands::RELOAD_COMMAND,
        "Vuelve a leer las skills y comandos del disco",
    ));
    out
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
    fn ranking_prefers_names_then_fuzzy_names_then_descriptions() {
        let all = vec![
            cmd("review", "Revisa un PR", CommandOrigin::Builtin),
            cmd("pdf", "Lee y revisa PDFs", CommandOrigin::Skill),
            cmd("preview", "x", CommandOrigin::Custom),
            cmd("rev", "x", CommandOrigin::Custom),
            cmd("prompt-verify", "x", CommandOrigin::Custom),
        ];
        let names = |q: &str| {
            filter_commands(&all, q, 10)
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("rev")[..3], ["rev", "review", "preview"]);
        assert_eq!(
            names("rev").last().unwrap(),
            "pdf",
            "description match is last"
        );
        assert_eq!(
            names("prv"),
            ["preview", "prompt-verify"],
            "fuzzy name match"
        );
        assert_eq!(names("zzz"), Vec::<String>::new());
        assert_eq!(filter_commands(&all, "", 2).len(), 2);
    }

    fn skill(n: &str, source: CommandSource) -> SlashCommand {
        SlashCommand {
            source,
            ..cmd(n, "", CommandOrigin::Skill)
        }
    }

    fn mcp(n: &str) -> SlashCommand {
        SlashCommand {
            source: CommandSource::Agent,
            ..cmd(n, "", CommandOrigin::Plugin)
        }
    }

    #[test]
    fn sections_are_commands_then_skills_then_mcp() {
        // Deliberately out of order: the palette groups by section, not by how they came in.
        let all = vec![
            mcp("mcp__gh__create_issue"),
            skill("deploy", CommandSource::Project),
            cmd("compact", "", CommandOrigin::Builtin),
            skill("notes", CommandSource::User),
            cmd("my-command", "", CommandOrigin::Custom),
        ];
        let got = filter_commands(&all, "", 10);
        let sections: Vec<Section> = got.iter().map(section_of).collect();
        assert_eq!(
            sections,
            [
                Section::Commands,
                Section::Commands,
                Section::Skills,
                Section::Skills,
                Section::Mcp,
            ]
        );
        // Built-ins before custom commands inside Comandos.
        assert_eq!(got[0].name, "compact");
        assert_eq!(got[1].name, "my-command");
    }

    #[test]
    fn skills_are_ordered_by_their_origin() {
        let all = vec![
            skill("from-caveman", CommandSource::Plugin("caveman".into())),
            skill("notes", CommandSource::User),
            skill("deploy", CommandSource::Project),
            skill("from-alpha", CommandSource::Plugin("alpha".into())),
        ];
        let got = filter_commands(&all, "", 10);
        assert_eq!(
            got.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["deploy", "notes", "from-alpha", "from-caveman"]
        );
        assert_eq!(skill_source_label(&got[0]), "Proyecto");
        assert_eq!(skill_source_label(&got[1]), "Usuario");
        assert_eq!(skill_source_label(&got[2]), "alpha");
        assert_eq!(skill_source_label(&got[3]), "caveman");
    }

    #[test]
    fn sections_report_their_entry_count_in_list_order() {
        let all = vec![
            skill("beta", CommandSource::User),
            skill("alfa", CommandSource::Project),
            mcp("mcp__a__x"),
            mcp("mcp__b__y"),
            cmd("gamma", "", CommandOrigin::Builtin),
        ];
        let got = filter_commands(&all, "", 10);
        assert_eq!(
            section_counts(&got),
            vec![
                ("Comandos".to_string(), 1),
                ("Skills".to_string(), 2),
                ("MCP".to_string(), 2),
            ]
        );
        assert!(section_counts(&[]).is_empty());
    }

    #[test]
    fn filtering_keeps_the_sections_grouped() {
        let all = vec![
            cmd("compact", "", CommandOrigin::Builtin),
            skill("review", CommandSource::Project),
            mcp("mcp__gh__review"),
        ];
        let got = filter_commands(&all, "rev", 10);
        assert_eq!(
            got.iter().map(section_of).collect::<Vec<_>>(),
            [Section::Skills, Section::Mcp]
        );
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
        assert!(p.iter().any(|c| c.name == "reload-skills"));
        let codex: Vec<String> = palette(&AgentKind::Codex, &[], &[])
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(codex, ["reload-skills"]);
    }

    #[test]
    fn the_add_skill_row_sits_after_skills_and_before_mcp() {
        // No commands at all: the fixed row is the only entry.
        assert_eq!(palette_entries(&[]), vec![PaletteEntry::AddSkill]);
        // Skills only: the row goes last.
        let skills = vec![
            skill("b", CommandSource::User),
            skill("a", CommandSource::Project),
        ];
        assert_eq!(
            palette_entries(&skills),
            vec![
                PaletteEntry::Command(0),
                PaletteEntry::Command(1),
                PaletteEntry::AddSkill,
            ]
        );
        // With MCP after the skills, the row goes right before the first MCP entry.
        let mixed = vec![
            cmd("compact", "", CommandOrigin::Builtin),
            skill("a", CommandSource::Project),
            mcp("mcp__gh__x"),
        ];
        assert_eq!(
            palette_entries(&mixed),
            vec![
                PaletteEntry::Command(0),
                PaletteEntry::Command(1),
                PaletteEntry::AddSkill,
                PaletteEntry::Command(2),
            ]
        );
    }

    #[test]
    fn the_skills_section_is_always_painted() {
        assert_eq!(
            palette_counts(&[]),
            vec![(Section::Skills, 0)],
            "Skills shows even with zero entries"
        );
        let items = filter_commands(
            &[
                cmd("compact", "", CommandOrigin::Builtin),
                skill("a", CommandSource::Project),
            ],
            "zzz",
            10,
        );
        assert!(items.is_empty());
        assert_eq!(palette_counts(&items), vec![(Section::Skills, 0)]);
        let items = filter_commands(
            &[skill("a", CommandSource::Project), mcp("mcp__x__y")],
            "",
            10,
        );
        assert_eq!(
            palette_counts(&items),
            vec![(Section::Skills, 1), (Section::Mcp, 1)]
        );
    }

    #[test]
    fn skill_slugs_are_folder_safe() {
        assert_eq!(skill_slug("Mi Skill!"), "mi-skill");
        assert_eq!(skill_slug("  ya--existe  "), "ya-existe");
        assert_eq!(skill_slug("A/B C"), "a-b-c");
        assert_eq!(skill_slug("!!!"), "skill");
    }

    #[test]
    fn creating_a_skill_writes_its_skill_md() {
        let root = std::env::temp_dir().join(format!(
            "sel-skill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join(".claude").join("skills");
        let file = write_skill(&dir, "Mi Skill", "Hace una cosa: útil", "Paso 1\nPaso 2").unwrap();
        assert_eq!(file, dir.join("mi-skill").join("SKILL.md"));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("---\nname: mi-skill\n"));
        assert!(text.contains("description: \"Hace una cosa: útil\""));
        assert!(text.contains("Paso 1\nPaso 2"));
        // The front matter is round-trippable by the command discovery.
        let front = agents_driver::commands::parse_front(&text);
        assert_eq!(front.name.as_deref(), Some("mi-skill"));
        assert_eq!(front.description, "Hace una cosa: útil");
        // A second skill with the same name is refused instead of overwritten.
        assert!(write_skill(&dir, "Mi Skill", "otra", "").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
