//! The slash palette of the composer: finding the `/query` under the caret, ranking commands and
//! grouping them by where they come from. Pure (see `chat_core::slash` for what each command does
//! once chosen).

use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use agents_driver::{AgentKind, CommandOrigin, CommandSource, SlashCommand};

/// The `/query` being typed: the word under the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashQuery {
    /// Byte range of the token, `/` included.
    pub range: Range<usize>,
    pub query: String,
    /// The token is the first word of the message (leading spaces allowed). Only there every
    /// command is offered; further into the message the palette lists skills alone.
    pub leading: bool,
}

/// The slash token at `caret`: a `/` that starts a word (the message start, leading spaces
/// allowed, or right after whitespace), with the caret still inside that word and no further `/`
/// in it (a path is not a command).
pub fn slash_at(text: &str, caret: usize) -> Option<SlashQuery> {
    let caret = caret.min(text.len());
    if !text.is_char_boundary(caret) {
        return None;
    }
    // Start of the word the caret sits in (or right after the space before it).
    let word_start = text[..caret]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    let rest = &text[word_start..];
    if !rest.starts_with('/') {
        return None;
    }
    let word_end = word_start + rest.find(char::is_whitespace).unwrap_or(rest.len());
    if caret < word_start + 1 || caret > word_end {
        return None;
    }
    let query = &text[word_start + 1..word_end];
    if query.contains('/') {
        return None;
    }
    Some(SlashQuery {
        range: word_start..word_end,
        query: query.to_string(),
        leading: text[..word_start].trim().is_empty(),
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
    source_badge(&c.source)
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

/// One selectable row of the palette: a command from the filtered list, a prompt template, or the
/// fixed rows that live at the end of the Skills section ("add skill", "see every skill").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteEntry {
    /// Index into the filtered commands.
    Command(usize),
    /// Index into the filtered templates (the "Plantillas" section, painted last).
    Template(usize),
    /// The fixed "+ Agregar skill…" row.
    AddSkill,
    /// The fixed "Ver todas las skills…" row (opens the catalog dialog).
    Catalog,
}

/// The header of the prompt-templates section of the palette.
pub fn template_section_label() -> &'static str {
    "Plantillas"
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

/// The palette's selectable entries in display order (commands, the fixed Skills rows, then the
/// `templates` prompt templates). `fixed` adds the "add skill" / "catalog" rows of the leading
/// palette; the mid-message palette (skills only) passes `false`. The header rows are added by the
/// renderer and do not take part in the keyboard highlight.
pub fn palette_entries(items: &[SlashCommand], templates: usize, fixed: bool) -> Vec<PaletteEntry> {
    let at = add_skill_at(items);
    let mut out = Vec::with_capacity(items.len() + 2 + templates);
    let fixed_rows = |out: &mut Vec<PaletteEntry>| {
        if fixed {
            out.push(PaletteEntry::AddSkill);
            out.push(PaletteEntry::Catalog);
        }
    };
    for i in 0..items.len() {
        if i == at {
            fixed_rows(&mut out);
        }
        out.push(PaletteEntry::Command(i));
    }
    if fixed && at == items.len() {
        fixed_rows(&mut out);
    }
    for i in 0..templates {
        out.push(PaletteEntry::Template(i));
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

// ---------------------------------------------------------------------------------------------
// Skill index: names, descriptions and SKILL.md paths (chips, the catalog and `@skill:`)
// ---------------------------------------------------------------------------------------------

/// One skill found on disk: what the chat shows of it (catalog row, message chip) and the file it
/// opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillEntry {
    /// The name typed after `/` or `@skill:` (a plugin's skills are `plugin:name`).
    pub name: String,
    pub description: String,
    /// Absolute path of its `SKILL.md`.
    pub path: PathBuf,
    /// Where it comes from (the catalog's scope badge).
    pub source: CommandSource,
}

impl SkillEntry {
    /// The discrete scope badge of the catalog and the chip: `Proyecto`, `Usuario`, the plugin name
    /// (`MCP` for an MCP prompt).
    pub fn scope_badge(&self) -> String {
        if self.mcp().is_some() {
            return "MCP".into();
        }
        source_badge(&self.source)
    }

    /// The server and prompt of an MCP prompt (`/mcp__server__prompt`), `None` for a skill.
    pub fn mcp(&self) -> Option<(String, String)> {
        mcp_parts(&self.name)
    }

    /// What its chip shows: the skill's name, or `server · prompt` for an MCP prompt.
    pub fn chip_label(&self) -> String {
        match self.mcp() {
            Some((server, prompt)) => format!("{server} · {prompt}"),
            None => self.name.clone(),
        }
    }
}

/// The server and tool (or prompt) an MCP name points at: `mcp__server__tool` (Claude Code's
/// tools and prompts) or `server/tool` (Codex's MCP calls). `None` for anything else.
pub fn mcp_parts(name: &str) -> Option<(String, String)> {
    let (server, tool) = match name.strip_prefix("mcp__") {
        Some(rest) => rest.split_once("__")?,
        None => name.split_once('/')?,
    };
    let ok = |s: &str| !s.is_empty() && !s.contains(char::is_whitespace) && !s.contains('/');
    (ok(server) && ok(tool)).then(|| (server.to_string(), tool.to_string()))
}

/// The label of a command/skill source (`Proyecto`, `Usuario`, the plugin name).
pub fn source_badge(source: &CommandSource) -> String {
    match source {
        CommandSource::Project => "Proyecto".into(),
        CommandSource::User => "Usuario".into(),
        CommandSource::Plugin(name) => name.clone(),
        CommandSource::Agent => "Agente".into(),
    }
}

/// Every skill the chat knows about, deduplicated by name (project wins over user, over plugins).
#[derive(Clone, Debug, Default)]
pub struct SkillIndex {
    entries: Vec<SkillEntry>,
}

impl SkillIndex {
    pub fn entries(&self) -> &[SkillEntry] {
        &self.entries
    }

    /// The entry for `name` (case-insensitive). A bare name also finds a plugin's `plugin:name`.
    pub fn get(&self, name: &str) -> Option<&SkillEntry> {
        let want = name.trim();
        if let Some(e) = self
            .entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(want))
        {
            return Some(e);
        }
        let base = want.rsplit(':').next().unwrap_or(want);
        self.entries.iter().find(|e| {
            e.name
                .rsplit(':')
                .next()
                .is_some_and(|n| n.eq_ignore_ascii_case(base))
        })
    }

    /// Every known `/name` token in `text`, in order (the leading one and any later ones).
    #[cfg(test)]
    pub fn invocations(&self, text: &str) -> Vec<SkillUse> {
        skill_tokens(text)
            .into_iter()
            .filter_map(|token| {
                self.get(&token.name).map(|entry| SkillUse {
                    entry: entry.clone(),
                    range: token.range,
                    leading: token.leading,
                })
            })
            .collect()
    }

    /// Reads the skills of `root` (and its parents up to the repository), the user's `~/.claude`
    /// (or the Claude account's folder) and the installed plugins. Blocking: background only.
    pub fn scan(
        project_root: Option<&Path>,
        home: Option<&Path>,
        claude_dir: Option<&Path>,
    ) -> Self {
        let mut entries = Vec::new();
        if let Some(root) = project_root {
            for dir in project_skill_dirs(root, home) {
                push_skill_dir(&mut entries, &dir, &CommandSource::Project, None);
            }
        }
        let user = claude_dir
            .map(Path::to_path_buf)
            .or_else(|| home.map(|h| h.join(".claude")));
        if let Some(user) = user {
            push_skill_dir(
                &mut entries,
                &user.join("skills"),
                &CommandSource::User,
                None,
            );
            for (name, install) in plugin_roots(&user) {
                push_skill_dir(
                    &mut entries,
                    &install.join("skills"),
                    &CommandSource::Plugin(name.clone()),
                    Some(&name),
                );
            }
        }
        Self { entries }
    }
}

/// A `/name` word found in a message: the first word (`leading`) or one that follows whitespace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillToken {
    /// Byte range of the token, `/` included.
    pub range: Range<usize>,
    /// The name after the `/` (never empty and without a further `/`).
    pub name: String,
    /// The token is the first word of the message (leading spaces allowed).
    pub leading: bool,
}

/// Every `/name` word of `text`: a `/` that starts the message or follows whitespace, with a
/// non-empty name and no further `/` (a path is not a skill). Unknown names are included; the
/// caller decides which are known.
pub fn skill_tokens(text: &str) -> Vec<SkillToken> {
    let mut out = Vec::new();
    let mut leading = true;
    let mut i = 0usize;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        while i < text.len() {
            let ch = text[i..].chars().next().unwrap_or(' ');
            if ch.is_whitespace() {
                break;
            }
            i += ch.len_utf8();
        }
        let word = &text[start..i];
        if let Some(name) = word.strip_prefix('/')
            && !name.is_empty()
            && !name.contains('/')
        {
            out.push(SkillToken {
                range: start..i,
                name: name.to_string(),
                leading,
            });
        }
        leading = false;
    }
    out
}

/// A user message that invokes a skill with `/name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillUse {
    pub entry: SkillEntry,
    /// Byte range of the `/name` token, `/` included.
    pub range: Range<usize>,
    /// The token is the first word of the message.
    pub leading: bool,
}

/// The first use of each skill name, so a message repeating `/pdf` shows a single chip.
pub fn unique_skill_uses(uses: Vec<SkillUse>) -> Vec<SkillUse> {
    let mut out: Vec<SkillUse> = Vec::new();
    for u in uses {
        if out
            .iter()
            .any(|k| k.entry.name.eq_ignore_ascii_case(&u.entry.name))
        {
            continue;
        }
        out.push(u);
    }
    out
}

/// The `/name` a message starts with, when it is the first word and names no path.
#[cfg(test)]
pub fn leading_skill(text: &str) -> Option<SkillToken> {
    skill_tokens(text).into_iter().find(|t| t.leading)
}

/// `<dir>/<skill>/SKILL.md` entries of `dir`, named after the front matter (else the folder).
fn push_skill_dir(
    out: &mut Vec<SkillEntry>,
    dir: &Path,
    source: &CommandSource,
    prefix: Option<&str>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut folders: Vec<_> = rd.flatten().filter(|e| e.path().is_dir()).collect();
    folders.sort_by_key(|e| e.file_name());
    for e in folders {
        let file = e.path().join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let front = agents_driver::commands::parse_front(&text);
        let base = front
            .name
            .unwrap_or_else(|| e.file_name().to_string_lossy().into_owned());
        let name = match prefix {
            Some(p) => format!("{p}:{base}"),
            None => base,
        };
        if out.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
            continue;
        }
        out.push(SkillEntry {
            name,
            description: front.description,
            path: file,
            source: source.clone(),
        });
    }
}

/// The `.claude/skills` folders of the project chain (nearest first, up to the repository root).
fn project_skill_dirs(root: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dir = Some(root);
    while let Some(d) = dir {
        // The user's own `~/.claude/skills` is the User scope: never walk above it.
        if Some(d) == home {
            break;
        }
        out.push(d.join(".claude").join("skills"));
        if d.join(".git").exists() {
            break;
        }
        dir = d.parent();
    }
    out
}

/// Installed plugins as `(name, install folder)`: `installed_plugins.json` first, else the
/// `plugins/cache/<marketplace>/<plugin>` layout.
fn plugin_roots(claude: &Path) -> Vec<(String, PathBuf)> {
    let plugins = claude.join("plugins");
    let index = plugins.join("installed_plugins.json");
    if let Ok(text) = std::fs::read_to_string(&index)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(map) = v.get("plugins").and_then(|p| p.as_object())
    {
        let mut out: Vec<(String, PathBuf)> = map
            .iter()
            .filter_map(|(key, entries)| {
                let name = key.split('@').next().unwrap_or(key).to_string();
                let path = entries.as_array()?.first()?.get("installPath")?.as_str()?;
                Some((name, PathBuf::from(path)))
            })
            .collect();
        out.sort();
        return out;
    }
    let mut out = Vec::new();
    let Ok(markets) = std::fs::read_dir(plugins.join("cache")) else {
        return out;
    };
    let mut markets: Vec<_> = markets.flatten().filter(|e| e.path().is_dir()).collect();
    markets.sort_by_key(|e| e.file_name());
    for market in markets {
        let Ok(plugins) = std::fs::read_dir(market.path()) else {
            continue;
        };
        let mut plugins: Vec<_> = plugins.flatten().filter(|e| e.path().is_dir()).collect();
        plugins.sort_by_key(|e| e.file_name());
        for plugin in plugins {
            out.push((
                plugin.file_name().to_string_lossy().into_owned(),
                plugin.path(),
            ));
        }
    }
    out
}

/// The cached index of one root and the roots being scanned right now (so a render never scans).
#[derive(Default)]
struct SkillCache {
    loading: std::collections::HashSet<PathBuf>,
    index: HashMap<PathBuf, Arc<SkillIndex>>,
}

static SKILLS: OnceLock<Mutex<SkillCache>> = OnceLock::new();

fn skill_cache() -> &'static Mutex<SkillCache> {
    SKILLS.get_or_init(|| Mutex::new(SkillCache::default()))
}

fn skills_key(root: Option<&Path>) -> PathBuf {
    root.map(Path::to_path_buf).unwrap_or_default()
}

fn empty_index() -> Arc<SkillIndex> {
    Arc::new(SkillIndex::default())
}

/// The index known for `root` (empty until the background load finishes).
pub fn index_for(root: Option<&Path>) -> Arc<SkillIndex> {
    let key = skills_key(root);
    let guard = skill_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.index.get(&key).cloned().unwrap_or_else(empty_index)
}

/// Claims the (background) scan of `root`. `force` rescans even if a list is cached. Returns
/// `false` when another scan is already running or the cached list is enough.
pub fn begin_load(root: Option<&Path>, force: bool) -> bool {
    let key = skills_key(root);
    let mut guard = skill_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.loading.contains(&key) {
        return false;
    }
    if !force && guard.index.contains_key(&key) {
        return false;
    }
    guard.loading.insert(key);
    true
}

/// Stores a finished scan (the background thread calls it before notifying the view).
pub fn store_index(root: Option<&Path>, index: SkillIndex) {
    let key = skills_key(root);
    let mut guard = skill_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.loading.remove(&key);
    guard.index.insert(key, Arc::new(index));
}

/// Tests: put a known list in the cache without touching the disk.
#[cfg(test)]
pub fn put_index(root: Option<&Path>, index: SkillIndex) {
    store_index(root, index);
}

/// The skills that match `query` for the catalog (`name` first, then fuzzy, then description).
pub fn filter_skills(index: &SkillIndex, query: &str, limit: usize) -> Vec<SkillEntry> {
    let q = query.to_lowercase();
    let mut v: Vec<(u32, &SkillEntry)> = index
        .entries
        .iter()
        .filter_map(|e| {
            let (n, d) = (e.name.to_lowercase(), e.description.to_lowercase());
            let rank = if q.is_empty() || n == q {
                0
            } else if n.starts_with(&q) {
                1
            } else if n.contains(&q) {
                2
            } else if subsequence(&n, &q) {
                3
            } else if d.contains(&q) {
                4
            } else {
                return None;
            };
            Some((rank, e))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.name.cmp(&b.1.name)));
    v.into_iter().take(limit).map(|(_, e)| e.clone()).collect()
}

/// The `skill:<name>` entries the `@skill:` picker lists for `query`.
pub fn skill_mentions(index: &SkillIndex, query: &str, limit: usize) -> Vec<String> {
    filter_skills(index, query, limit)
        .into_iter()
        .map(|e| format!("skill:{}", e.name))
        .collect()
}

/// The `SKILL.md` of `name`: from the index when known, else from the usual folders (checked on
/// demand: a click or a send, never a render).
pub fn resolve_skill_path(root: Option<&Path>, name: &str) -> Option<PathBuf> {
    if let Some(entry) = index_for(root).get(name) {
        return Some(entry.path.clone());
    }
    let base = name.rsplit(':').next().unwrap_or(name);
    let mut dirs = Vec::new();
    if let Some(root) = root {
        dirs.extend(project_skill_dirs(root, home_dir().as_deref()));
    }
    if let Some(home) = home_dir() {
        dirs.push(home.join(".claude").join("skills"));
    }
    if let Some(config) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        dirs.push(PathBuf::from(config).join("skills"));
    }
    dirs.into_iter()
        .map(|d| d.join(base).join("SKILL.md"))
        .find(|p| p.is_file())
}

/// Replaces every `@skill:<name>` token by the `@` mention of its `SKILL.md`, so the agent gets a
/// path it can read. Unknown names are kept as typed.
pub fn expand_skill_mentions(text: &str, root: Option<&Path>) -> String {
    if !text.contains("@skill:") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("@skill:") {
        let starts_word = rest[..i]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || c == '(');
        if !starts_word {
            out.push_str(&rest[..i + 7]);
            rest = &rest[i + 7..];
            continue;
        }
        let after = &rest[i + 7..];
        let len = after.find(char::is_whitespace).unwrap_or(after.len());
        let name = &after[..len];
        if name.is_empty() {
            out.push_str(&rest[..i + 7]);
            rest = &rest[i + 7..];
            continue;
        }
        out.push_str(&rest[..i]);
        match resolve_skill_path(root, name) {
            Some(path) => out.push_str(&crate::mentions::format_mention(
                &path.to_string_lossy().replace('\\', "/"),
            )),
            None => {
                out.push_str("@skill:");
                out.push_str(name);
            }
        }
        rest = &after[len..];
    }
    out.push_str(rest);
    out
}

/// The prefix of the line appended on send so the agent loads the skills cited after the first one.
pub const EXTRA_SKILLS_PREFIX: &str = "Usa también las skills: ";

/// The skill a token names, when it is known: the cached index first (it knows plugin names and
/// their paths), then the usual folders on disk.
fn known_skill(root: Option<&Path>, index: &SkillIndex, name: &str) -> Option<(String, PathBuf)> {
    if let Some(entry) = index.get(name) {
        return Some((entry.name.clone(), entry.path.clone()));
    }
    resolve_skill_path(root, name).map(|path| (name.to_string(), path))
}

/// The text to send: `@skill:` mentions expanded, plus an explicit line naming every known skill
/// after the first, with a `@` mention of its `SKILL.md`, so the agent loads them. The first word
/// stays `/name` (the only form the agents run); unknown `/words` are left as plain text.
pub fn prepare_message(text: &str, root: Option<&Path>) -> String {
    let text = expand_skill_mentions(text, root);
    let index = index_for(root);
    let tokens = skill_tokens(&text);
    let leading_name = tokens
        .iter()
        .find(|t| t.leading)
        .and_then(|t| known_skill(root, &index, &t.name))
        .map(|(name, _)| name);
    let mut seen: Vec<String> = leading_name.into_iter().collect();
    let mut extra: Vec<(String, PathBuf)> = Vec::new();
    for token in &tokens {
        if token.leading {
            continue;
        }
        let Some((name, path)) = known_skill(root, &index, &token.name) else {
            continue;
        };
        if seen.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            continue;
        }
        seen.push(name.clone());
        extra.push((name, path));
    }
    if extra.is_empty() {
        return text;
    }
    let parts: Vec<String> = extra
        .into_iter()
        .map(|(name, path)| {
            let slash = path.to_string_lossy().replace('\\', "/");
            let mention = crate::mentions::format_mention(&slash);
            format!("{name} (lee su SKILL.md: {mention})")
        })
        .collect();
    let mut out = text.trim_end().to_string();
    out.push_str("\n\n");
    out.push_str(EXTRA_SKILLS_PREFIX);
    out.push_str(&parts.join(", "));
    out
}

/// Removes the appended [`EXTRA_SKILLS_PREFIX`] line from a sent message (it is rendered as chips
/// instead). Returns `text` when the line is not there.
pub fn strip_extra_skills_line(text: &str) -> &str {
    let Some(i) = text.rfind(EXTRA_SKILLS_PREFIX) else {
        return text;
    };
    // The line is appended after a blank line; a mid-prose mention of the same phrase is kept.
    if i > 0 && !text[..i].ends_with('\n') {
        return text;
    }
    text[..i].trim_end()
}

/// The skills `text` cites that the chat can name: the on-disk `index` first (it knows the
/// `SKILL.md` path), else the skills the agent reported (`commands`, e.g. a plugin's `plugin:name`
/// the scan has not found yet or at all). Those have an empty `path`. Unknown names are skipped.
pub fn skill_uses(text: &str, index: &SkillIndex, commands: &[&[SlashCommand]]) -> Vec<SkillUse> {
    skill_tokens(text)
        .into_iter()
        .filter_map(|token| {
            let entry = index
                .get(&token.name)
                .cloned()
                .or_else(|| reported_skill(commands, &token.name))?;
            Some(SkillUse {
                entry,
                range: token.range,
                leading: token.leading,
            })
        })
        .collect()
}

/// A skill the agent reported under `name` (exact, else its bare name), as a path-less entry. An
/// MCP prompt the agent reported (`mcp__server__prompt`, exact name only) counts too, so it gets
/// a chip like a skill.
fn reported_skill(commands: &[&[SlashCommand]], name: &str) -> Option<SkillEntry> {
    let want = name.trim();
    if want.starts_with("mcp__") {
        let found = commands
            .iter()
            .flat_map(|list| list.iter())
            .find(|c| c.name.eq_ignore_ascii_case(want) && mcp_parts(&c.name).is_some())?;
        return Some(SkillEntry {
            name: found.name.clone(),
            description: found.description.clone(),
            path: PathBuf::new(),
            source: found.source.clone(),
        });
    }
    let base = want.rsplit(':').next().unwrap_or(want);
    let skills = || {
        commands
            .iter()
            .flat_map(|list| list.iter())
            .filter(|c| c.origin == CommandOrigin::Skill)
    };
    let found = skills()
        .find(|c| c.name.eq_ignore_ascii_case(want))
        .or_else(|| {
            skills().find(|c| {
                c.name
                    .rsplit(':')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case(base))
            })
        })?;
    Some(SkillEntry {
        name: found.name.clone(),
        description: found.description.clone(),
        path: PathBuf::new(),
        source: found.source.clone(),
    })
}

/// `text` without the `ranges` (the `/name` tokens of one chip), keeping the rest as typed: the
/// whitespace the token leaves behind is dropped (one separator after it, or before it at the end).
pub fn remove_skill_tokens(text: &str, ranges: &[Range<usize>]) -> String {
    let mut sorted: Vec<Range<usize>> = ranges.to_vec();
    sorted.sort_by_key(|r| r.start);
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for r in sorted {
        if r.start < last
            || r.end > text.len()
            || !text.is_char_boundary(r.start)
            || !text.is_char_boundary(r.end)
        {
            continue;
        }
        out.push_str(&text[last..r.start]);
        last = r.end;
        let before_blank = out.chars().next_back().is_none_or(char::is_whitespace);
        let mut after = text[last..].chars();
        match after.next() {
            Some(ch) if ch.is_whitespace() && before_blank => last += ch.len_utf8(),
            None if matches!(out.chars().next_back(), Some(' ' | '\t')) => {
                out.pop();
            }
            _ => {}
        }
    }
    out.push_str(&text[last..]);
    out
}

/// Removes every `range` from `text` and tidies the gaps (runs of spaces/tabs become one, the
/// ends are trimmed) so a message whose skill tokens became chips still reads naturally.
pub fn strip_skill_tokens(text: &str, ranges: &[Range<usize>]) -> String {
    if ranges.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for range in ranges {
        if range.start < last || range.end > text.len() || !text.is_char_boundary(range.start) {
            continue;
        }
        out.push_str(&text[last..range.start]);
        last = range.end;
    }
    out.push_str(&text[last..]);
    let mut tidy = String::with_capacity(out.len());
    let mut space = false;
    for ch in out.trim().chars() {
        if ch == ' ' || ch == '\t' {
            if !space {
                tidy.push(' ');
            }
            space = true;
        } else {
            tidy.push(ch);
            space = false;
        }
    }
    tidy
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

/// The best `limit` skills for `query` (the mid-message palette, where a `/` after whitespace may
/// only invoke a skill: built-in and custom commands stay start-only).
pub fn filter_skills_only(
    commands: &[SlashCommand],
    query: &str,
    limit: usize,
) -> Vec<SlashCommand> {
    let skills: Vec<SlashCommand> = commands
        .iter()
        .filter(|c| section_of(c) == Section::Skills)
        .cloned()
        .collect();
    filter_commands(&skills, query, limit)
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
    out.push(mk("plans", "Planes de este chat y de todos los hilos"));
    out.push(mk(
        agents_driver::commands::RELOAD_COMMAND,
        "Vuelve a leer las skills y comandos del disco",
    ));
    out.push(mk(
        "taste",
        "Guarda una preferencia tuya (sin texto: abre Ajustes › Taste)",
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
        assert_eq!((q.range, q.query.as_str(), q.leading), (0..4, "com", true));
        assert_eq!(slash_at("/", 1).unwrap().query, "");
        let at_space = slash_at("  /x arg", 4).unwrap();
        assert_eq!(at_space.range, 2..4);
        assert!(at_space.leading, "leading spaces still count as the start");
        // A second `/` after whitespace opens the palette too, but it is not leading.
        let later = slash_at("hola /x", 7).unwrap();
        assert_eq!(
            (later.range, later.query.as_str(), later.leading),
            (5..7, "x", false)
        );
        // caret already in the arguments, not a command at all, or a path
        assert!(slash_at("/compact now", 9).is_none());
        assert!(slash_at("/usr/bin", 4).is_none());
        assert!(slash_at("/x", 0).is_none());
        // mid-word: the query is still the whole word after the `/`
        let mid = slash_at("/com", 2).unwrap();
        assert_eq!((mid.range, mid.query.as_str()), (0..4, "com"));
        // a word with another `/` after the first char is a path, wherever it sits
        assert!(slash_at("hola /usr/bin", 9).is_none());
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
        assert_eq!(codex, ["plans", "reload-skills", "taste"]);
    }

    #[test]
    fn the_add_skill_row_sits_after_skills_and_before_mcp() {
        // No commands at all: the fixed rows are the only entries.
        assert_eq!(
            palette_entries(&[], 0, true),
            vec![PaletteEntry::AddSkill, PaletteEntry::Catalog]
        );
        // Skills only: the rows go last.
        let skills = vec![
            skill("b", CommandSource::User),
            skill("a", CommandSource::Project),
        ];
        assert_eq!(
            palette_entries(&skills, 0, true),
            vec![
                PaletteEntry::Command(0),
                PaletteEntry::Command(1),
                PaletteEntry::AddSkill,
                PaletteEntry::Catalog,
            ]
        );
        // With MCP after the skills, the rows go right before the first MCP entry.
        let mixed = vec![
            cmd("compact", "", CommandOrigin::Builtin),
            skill("a", CommandSource::Project),
            mcp("mcp__gh__x"),
        ];
        assert_eq!(
            palette_entries(&mixed, 0, true),
            vec![
                PaletteEntry::Command(0),
                PaletteEntry::Command(1),
                PaletteEntry::AddSkill,
                PaletteEntry::Catalog,
                PaletteEntry::Command(2),
            ]
        );
    }

    #[test]
    fn prompt_templates_close_the_palette_after_the_commands() {
        let items = vec![cmd("compact", "", CommandOrigin::Builtin)];
        assert_eq!(
            palette_entries(&items, 2, true),
            vec![
                PaletteEntry::Command(0),
                PaletteEntry::AddSkill,
                PaletteEntry::Catalog,
                PaletteEntry::Template(0),
                PaletteEntry::Template(1),
            ]
        );
        assert_eq!(template_section_label(), "Plantillas");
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

    /// A temp project with `skills` under the project, the user and a plugin.
    fn skill_fixture() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "sel-skills-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let write = |p: PathBuf, text: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        // The repository root: the project chain stops here (it does not walk to the real home).
        std::fs::create_dir_all(root.join(".git")).unwrap();
        write(
            root.join("proj/.claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Despliega el servicio\n---\n",
        );
        write(
            root.join("home/.claude/skills/pdf/SKILL.md"),
            "---\ndescription: Lee y revisa PDFs\n---\n",
        );
        let install = root.join("home/.claude/plugins/cache/mkt/superpowers/1.0");
        write(
            install.join("skills/brainstorm/SKILL.md"),
            "---\ndescription: Lluvia de ideas\n---\n",
        );
        write(
            root.join("home/.claude/plugins/installed_plugins.json"),
            &format!(
                r#"{{"version":2,"plugins":{{"superpowers@mkt":[{{"scope":"user","installPath":{:?}}}]}}}}"#,
                install.to_string_lossy()
            ),
        );
        root
    }

    #[test]
    fn index_reads_project_user_and_plugin_skills() {
        let root = skill_fixture();
        let proj = root.join("proj");
        let home = root.join("home");
        let index = SkillIndex::scan(Some(&proj), Some(&home), None);
        let get = |n: &str| {
            index
                .get(n)
                .cloned()
                .unwrap_or_else(|| panic!("missing {n}"))
        };
        assert_eq!(get("deploy").scope_badge(), "Proyecto");
        assert_eq!(get("pdf").description, "Lee y revisa PDFs");
        assert_eq!(get("pdf").scope_badge(), "Usuario");
        let plugin = get("superpowers:brainstorm");
        assert_eq!(plugin.scope_badge(), "superpowers");
        // A bare name still finds the plugin's skill.
        assert_eq!(get("brainstorm").name, "superpowers:brainstorm");
        assert!(
            plugin.path.ends_with("skills/brainstorm/SKILL.md"),
            "{:?}",
            plugin.path
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_filter_ranks_names_then_descriptions() {
        let index = SkillIndex {
            entries: vec![
                SkillEntry {
                    name: "deploy".into(),
                    description: "Sube el servicio".into(),
                    path: PathBuf::from("deploy/SKILL.md"),
                    source: CommandSource::Project,
                },
                SkillEntry {
                    name: "pdf".into(),
                    description: "Lee PDFs y despliega informes".into(),
                    path: PathBuf::from("pdf/SKILL.md"),
                    source: CommandSource::User,
                },
                SkillEntry {
                    name: "notes".into(),
                    description: "Toma notas".into(),
                    path: PathBuf::from("notes/SKILL.md"),
                    source: CommandSource::User,
                },
            ],
        };
        let names = |q: &str| {
            filter_skills(&index, q, 10)
                .into_iter()
                .map(|e| e.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("dep"), ["deploy"]);
        assert_eq!(names("pdf")[0], "pdf");
        assert_eq!(names("despliega"), ["pdf"]);
        assert!(names("zzz").is_empty());
        assert_eq!(filter_skills(&index, "", 2).len(), 2);
    }

    fn skill_index(names: &[(&str, &str)]) -> SkillIndex {
        SkillIndex {
            entries: names
                .iter()
                .map(|(name, path)| SkillEntry {
                    name: (*name).into(),
                    description: String::new(),
                    path: PathBuf::from(path),
                    source: CommandSource::User,
                })
                .collect(),
        }
    }

    #[test]
    fn a_message_starting_with_a_known_skill_invokes_it() {
        let index = skill_index(&[("pdf", "pdf/SKILL.md")]);
        let call = index
            .invocations("/pdf revisa esto")
            .into_iter()
            .find(|u| u.leading)
            .expect("known skill");
        assert_eq!(call.entry.name, "pdf");
        assert!(call.leading);
        assert_eq!(&"/pdf revisa esto"[call.range.end..], " revisa esto");
        assert!(index.invocations("/nope revisa").is_empty());
        assert!(!index.invocations("hola /pdf")[0].leading);
        assert!(index.invocations("/usr/bin").is_empty());
        assert!(leading_skill("/").is_none());
        assert_eq!(leading_skill("  /pdf x").unwrap().range.end, 6);
    }

    #[test]
    fn every_known_skill_token_is_extracted_in_order() {
        let index = skill_index(&[
            ("pdf", "pdf/SKILL.md"),
            ("dotnet:csharp-scripts", "csharp/SKILL.md"),
        ]);
        // Two known skills, the first leading, the second after whitespace.
        let uses = index.invocations("/pdf revisa /dotnet:csharp-scripts esto");
        let names: Vec<&str> = uses.iter().map(|u| u.entry.name.as_str()).collect();
        assert_eq!(names, ["pdf", "dotnet:csharp-scripts"]);
        assert!(uses[0].leading && !uses[1].leading);
        assert_eq!(uses[1].range, 12..34);
        // Unknown `/words` and paths are ignored.
        let uses = index.invocations("/pdf usa /usr/bin y /desconocida");
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].entry.name, "pdf");
        // A known bare plugin name still matches its `plugin:name` entry.
        let bare = index.invocations("/pdf usa /csharp-scripts");
        assert_eq!(bare.len(), 2);
        assert_eq!(bare[1].entry.name, "dotnet:csharp-scripts");
    }

    #[test]
    fn skill_tokens_split_on_whitespace_and_only_keep_slash_words() {
        let toks = skill_tokens("  /a b\t/c\n/d/e /f");
        let got: Vec<(&str, bool)> = toks.iter().map(|t| (t.name.as_str(), t.leading)).collect();
        assert_eq!(got, [("a", true), ("c", false), ("f", false)]);
        // multi-byte neighbours keep byte ranges exact
        let t = skill_tokens("ñ /é").pop().unwrap();
        assert_eq!((t.range, t.name.as_str()), (3..6, "é"));
    }

    #[test]
    fn mid_message_palette_lists_skills_only() {
        let all = vec![
            cmd("compact", "Compacta", CommandOrigin::Builtin),
            cmd("my-command", "Comando propio", CommandOrigin::Custom),
            skill("pdf", CommandSource::User),
            skill("deploy", CommandSource::Project),
            mcp("mcp__gh__create"),
        ];
        let leading = filter_commands(&all, "", 10);
        assert!(leading.iter().any(|c| c.name == "compact"));
        let mid = filter_skills_only(&all, "", 10);
        assert_eq!(
            mid.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["deploy", "pdf"],
            "only skills, no built-ins, custom commands or MCP"
        );
        assert!(filter_skills_only(&all, "com", 10).is_empty());
        assert_eq!(filter_skills_only(&all, "dep", 10)[0].name, "deploy");
    }

    #[test]
    fn the_mid_message_palette_has_no_fixed_rows_or_templates() {
        let skills = vec![skill("pdf", CommandSource::User)];
        assert_eq!(
            palette_entries(&skills, 0, false),
            vec![PaletteEntry::Command(0)]
        );
        assert_eq!(
            palette_entries(&skills, 2, false),
            vec![
                PaletteEntry::Command(0),
                PaletteEntry::Template(0),
                PaletteEntry::Template(1)
            ]
        );
    }

    #[test]
    fn skill_mentions_expand_to_the_skill_md_path() {
        let root = skill_fixture();
        let proj = root.join("proj");
        let home = root.join("home");
        let index = SkillIndex::scan(Some(&proj), Some(&home), None);
        put_index(Some(&proj), index);
        let path = proj.join(".claude/skills/deploy/SKILL.md");
        let expanded = expand_skill_mentions("usa @skill:deploy y @skill:desconocida", Some(&proj));
        let expected = format!(
            "usa @{} y @skill:desconocida",
            path.to_string_lossy().replace('\\', "/")
        );
        assert_eq!(expanded, expected);
        // Not at the start of a word: left alone.
        assert_eq!(
            expand_skill_mentions("x@skill:deploy", Some(&proj)),
            "x@skill:deploy"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sending_a_message_appends_a_line_for_the_later_skills() {
        let root = skill_fixture();
        let proj = root.join("proj");
        let home = root.join("home");
        put_index(
            Some(&proj),
            SkillIndex::scan(Some(&proj), Some(&home), None),
        );
        let out = prepare_message(
            "/deploy revisa /pdf y /superpowers:brainstorm y no /desconocida",
            Some(&proj),
        );
        assert!(
            out.starts_with("/deploy revisa /pdf y /superpowers:brainstorm y no /desconocida"),
            "the text is kept as typed: {out}"
        );
        assert!(
            out.contains("\n\nUsa también las skills: pdf (lee su SKILL.md: @"),
            "the later skills get an explicit line: {out}"
        );
        assert!(
            out.contains("superpowers:brainstorm (lee su SKILL.md: @"),
            "{out}"
        );
        assert!(
            !out.contains("deploy (lee"),
            "the first skill stays /name only"
        );
        assert!(out.contains("/desconocida"), "unknown words are plain text");
        // A single leading skill sends exactly what was typed.
        assert_eq!(
            prepare_message("/deploy mira esto", Some(&proj)),
            "/deploy mira esto"
        );
        // Repeating a skill appends it once.
        let repeated = prepare_message("/deploy /pdf /pdf /pdf fix", Some(&proj));
        assert_eq!(
            repeated.matches("pdf (lee su SKILL.md:").count(),
            1,
            "{repeated}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_bubble_hides_the_appended_line_and_turns_every_skill_into_a_chip() {
        let root = skill_fixture();
        let proj = root.join("proj");
        let home = root.join("home");
        let index = SkillIndex::scan(Some(&proj), Some(&home), None);
        put_index(Some(&proj), index.clone());
        let sent = prepare_message("/deploy revisa /pdf y /pdf esto", Some(&proj));
        assert!(sent.contains(EXTRA_SKILLS_PREFIX), "{sent}");
        let base = strip_extra_skills_line(&sent);
        assert_eq!(base, "/deploy revisa /pdf y /pdf esto");
        let uses = unique_skill_uses(index.invocations(base));
        let names: Vec<&str> = uses.iter().map(|u| u.entry.name.as_str()).collect();
        assert_eq!(
            names,
            ["deploy", "pdf"],
            "one chip per skill, no duplicates"
        );
        let ranges: Vec<Range<usize>> = index
            .invocations(base)
            .into_iter()
            .map(|u| u.range)
            .collect();
        assert_eq!(strip_skill_tokens(base, &ranges), "revisa y esto");
        let _ = std::fs::remove_dir_all(&root);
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

    #[test]
    fn multi_line_text_cites_plugin_skills_known_only_to_the_agent() {
        let text = "asa
/dotnet:dotnet-pinvoke
/dot";
        let reported = [skill(
            "dotnet:dotnet-pinvoke",
            CommandSource::Plugin("dotnet".into()),
        )];
        let none = SkillIndex::default();
        let uses = skill_uses(text, &none, &[&reported]);
        assert_eq!(uses.len(), 1, "the unfinished /dot is not a skill");
        assert_eq!(uses[0].entry.name, "dotnet:dotnet-pinvoke");
        assert_eq!(uses[0].entry.scope_badge(), "dotnet");
        assert!(!uses[0].leading);
        assert_eq!(&text[uses[0].range.clone()], "/dotnet:dotnet-pinvoke");
        // Nothing known, nothing shown.
        assert!(skill_uses(text, &none, &[]).is_empty());
        // The bare name finds the plugin skill too.
        assert_eq!(skill_uses("/dotnet-pinvoke", &none, &[&reported]).len(), 1);
    }

    #[test]
    fn a_reported_mcp_prompt_is_cited_as_a_chip() {
        let reported = [mcp("mcp__github__review")];
        let none = SkillIndex::default();
        let uses = skill_uses("/mcp__github__review 42", &none, &[&reported]);
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].entry.chip_label(), "github · review");
        assert_eq!(uses[0].entry.scope_badge(), "MCP");
        // Only the exact name: no bare-name fallback, nothing for an unreported prompt.
        assert!(skill_uses("/review", &none, &[&reported]).is_empty());
        assert!(skill_uses("/mcp__github__other", &none, &[&reported]).is_empty());
    }

    #[test]
    fn mcp_names_split_into_server_and_tool() {
        let parts = |n: &str| mcp_parts(n);
        assert_eq!(
            parts("mcp__github__create_issue"),
            Some(("github".into(), "create_issue".into()))
        );
        assert_eq!(
            parts("figma/get_file"),
            Some(("figma".into(), "get_file".into()))
        );
        assert_eq!(parts("mcp__solo"), None);
        assert_eq!(parts("Bash"), None);
        assert_eq!(parts("a/b/c"), None);
        assert_eq!(parts("/x"), None);
    }

    #[test]
    fn the_disk_index_wins_over_the_reported_skill() {
        let index = SkillIndex {
            entries: vec![SkillEntry {
                name: "pdf".into(),
                description: "d".into(),
                path: PathBuf::from("/x/SKILL.md"),
                source: CommandSource::Project,
            }],
        };
        let reported = [skill("pdf", CommandSource::User)];
        let uses = skill_uses("/pdf", &index, &[&reported]);
        assert_eq!(uses[0].entry.path, PathBuf::from("/x/SKILL.md"));
    }

    #[test]
    fn removing_a_chip_edits_the_text_cleanly() {
        let t = "asa
/dotnet:dotnet-pinvoke
/dot";
        let r = skill_tokens(t)[0].range.clone();
        assert_eq!(
            remove_skill_tokens(t, &[r]),
            "asa
/dot"
        );
        assert_eq!(
            remove_skill_tokens("/a hola", std::slice::from_ref(&(0..2))),
            "hola"
        );
        assert_eq!(
            remove_skill_tokens("hola /a", std::slice::from_ref(&(5..7))),
            "hola"
        );
        assert_eq!(
            remove_skill_tokens("uno /a dos /a", &[4..6, 11..13]),
            "uno dos"
        );
        assert_eq!(remove_skill_tokens("sin nada", &[]), "sin nada");
    }

    #[test]
    fn a_skills_only_palette_has_only_the_skills_header() {
        let items = vec![
            skill("a", CommandSource::User),
            skill("p:b", CommandSource::Plugin("p".into())),
        ];
        let counts = palette_counts(&items);
        assert_eq!(counts, vec![(Section::Skills, 2)]);
        assert_eq!(section_label(Section::Skills), "Skills");
        assert_eq!(skill_source_label(&items[0]), "Usuario");
        assert_eq!(skill_source_label(&items[1]), "p");
    }
}
