//! Slash commands known before the agent process exists.
//!
//! Claude Code only reports its commands (`system/init.slash_commands`) once a session runs, and
//! the chat starts the process on the first message. Until then the palette shows what is on disk.
//!
//! Roots per agent:
//! - Claude Code: the project folder and each parent up to the repository root
//!   (`<dir>/.claude/skills`, `<dir>/.claude/commands`), the user's `~/.claude` (or the chat's
//!   account folder, `CLAUDE_CONFIG_DIR`), and the installed plugins
//!   (`<config>/plugins/installed_plugins.json`, each plugin's `skills` and `commands`).
//! - Codex: `~/.codex/prompts/*.md`, listed as `prompts:<name>`.
//! - OpenCode: `<dir>/.opencode/command` and `~/.config/opencode/command`.
//!
//! Only names, descriptions, argument hints and the invocation flags are read from the front
//! matter. Entries with `user-invocable: false` are left out; `disable-model-invocation` is kept
//! as [`SlashCommand::model_invocable`]. Results are cached per folder and agent: a cached list is
//! reused while every folder and file it was built from keeps its modification time, so nothing is
//! re-read on each keystroke. [`invalidate`] (the `/reload-skills` command) drops the cache.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::types::{AgentKind, CommandOrigin, CommandSource, SlashCommand};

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
        source: CommandSource::Agent,
        model_invocable: true,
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

/// Name of the command that drops the discovery cache (answered by Selachi, not sent).
pub const RELOAD_COMMAND: &str = "reload-skills";

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// What the front matter of a command or skill says that matters here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Front {
    pub name: Option<String>,
    pub description: String,
    pub hint: Option<String>,
    /// `user-invocable: false` hides the entry from the user's menu.
    pub user_invocable: bool,
    /// `disable-model-invocation: true` means only the user runs it.
    pub model_invocable: bool,
}

fn yaml_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Reads the `---` front matter of a markdown file. Without one, the first line of text is the
/// description. A folded or literal description (`>` / `|`) is joined into one line.
pub fn parse_front(text: &str) -> Front {
    let mut f = Front {
        name: None,
        description: String::new(),
        hint: None,
        user_invocable: true,
        model_invocable: true,
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        f.description = lines
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        return f;
    }
    let end = lines
        .iter()
        .skip(1)
        .position(|l| l.trim() == "---")
        .map_or(lines.len(), |i| i + 1);
    let body = &lines[1..end];
    let indented = |l: &str| l.starts_with([' ', '\t']);
    let mut i = 0;
    while i < body.len() {
        let raw = body[i];
        i += 1;
        if indented(raw) || raw.trim().is_empty() || raw.starts_with('#') {
            continue;
        }
        let Some((k, v)) = raw.split_once(':') else {
            continue;
        };
        let v = v.trim().trim_matches(['"', '\'']);
        match k.trim() {
            "description" => {
                if v.is_empty() || v.starts_with(['>', '|']) {
                    let mut parts = Vec::new();
                    while i < body.len() && (indented(body[i]) || body[i].trim().is_empty()) {
                        if !body[i].trim().is_empty() {
                            parts.push(body[i].trim());
                        }
                        i += 1;
                    }
                    f.description = parts.join(" ");
                } else {
                    f.description = v.to_string();
                }
            }
            "argument-hint" | "argument_hint" => {
                f.hint = Some(v.to_string()).filter(|h| !h.is_empty());
            }
            "name" => f.name = Some(v.to_string()).filter(|n| !n.is_empty()),
            "user-invocable" | "user_invocable" if yaml_bool(v) == Some(false) => {
                f.user_invocable = false;
            }
            "disable-model-invocation" | "disable_model_invocation"
                if yaml_bool(v) == Some(true) =>
            {
                f.model_invocable = false;
            }
            _ => {}
        }
    }
    f
}

/// Where the entries of one scan go: the origin group and the name prefix (`plugin:` or
/// `prompts:`) that keeps them apart from the rest.
#[derive(Clone)]
struct Place {
    source: CommandSource,
    prefix: Option<String>,
}

impl Place {
    fn plain(source: CommandSource) -> Self {
        Self {
            source,
            prefix: None,
        }
    }
    fn named(&self, base: String) -> String {
        match &self.prefix {
            Some(p) => format!("{p}:{base}"),
            None => base,
        }
    }
}

/// Modification time of `p`, `None` when it does not exist.
fn stamp(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

#[derive(Default)]
struct Scan {
    cmds: Vec<SlashCommand>,
    /// Every folder and file the scan looked at, with its time before it was read. A change (or a
    /// file appearing) in any of them makes the cached list stale.
    stamps: Vec<(PathBuf, Option<SystemTime>)>,
}

impl Scan {
    fn watch(&mut self, p: &Path) {
        self.stamps.push((p.to_path_buf(), stamp(p)));
    }

    /// Lists `dir` sorted by name (empty when it is missing), after watching it.
    fn list(&mut self, dir: &Path) -> Vec<fs::DirEntry> {
        self.watch(dir);
        let mut v: Vec<_> = fs::read_dir(dir)
            .map(|rd| rd.flatten().collect())
            .unwrap_or_default();
        v.sort_by_key(|e| e.file_name());
        v
    }
}

/// `<root>/**/*.md` as commands; the name is the path below `root` with `:` between folders.
fn walk_commands(scan: &mut Scan, root: &Path, dir: &Path, depth: usize, place: &Place) {
    for e in scan.list(dir) {
        let p = e.path();
        if p.is_dir() {
            if depth < 3 {
                walk_commands(scan, root, &p, depth + 1, place);
            }
            continue;
        }
        if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md")) {
            continue;
        }
        let Ok(rel) = p.strip_prefix(root) else {
            continue;
        };
        let base = rel
            .with_extension("")
            .to_string_lossy()
            .replace(['\\', '/'], ":");
        scan.watch(&p);
        let f = parse_front(&fs::read_to_string(&p).unwrap_or_default());
        if !f.user_invocable {
            continue;
        }
        scan.cmds.push(SlashCommand {
            name: place.named(base),
            description: f.description,
            hint: f.hint,
            origin: CommandOrigin::Custom,
            source: place.source.clone(),
            model_invocable: f.model_invocable,
        });
    }
}

/// `<dir>/<skill>/SKILL.md`; the name is the front matter's `name`, else the folder's.
fn walk_skills(scan: &mut Scan, dir: &Path, place: &Place) {
    for e in scan.list(dir) {
        let folder = e.path();
        if !folder.is_dir() {
            continue;
        }
        let skill = folder.join("SKILL.md");
        scan.watch(&skill);
        let Ok(text) = fs::read_to_string(&skill) else {
            continue;
        };
        let f = parse_front(&text);
        if !f.user_invocable {
            continue;
        }
        let base = f
            .name
            .unwrap_or_else(|| e.file_name().to_string_lossy().into_owned());
        scan.cmds.push(SlashCommand {
            name: place.named(base),
            description: f.description,
            hint: f.hint,
            origin: CommandOrigin::Skill,
            source: place.source.clone(),
            model_invocable: f.model_invocable,
        });
    }
}

/// The project folder `cwd` and its parents up to the folder holding `.git`. Without a repository
/// only `cwd` counts. The home folder is left out: its `.claude` is the user's, not a project's.
fn project_chain(cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        if Some(d) != home {
            chain.push(d.to_path_buf());
        }
        if d.join(".git").exists() {
            return chain;
        }
        dir = d.parent();
    }
    [cwd]
        .into_iter()
        .filter(|d| Some(*d) != home)
        .map(Path::to_path_buf)
        .collect()
}

/// Plugins to scan as `(name, install folder)`. Reads `installed_plugins.json`; without it, every
/// folder under `plugins/cache/<marketplace>/<plugin>`.
fn plugin_roots(scan: &mut Scan, plugins: &Path) -> Vec<(String, PathBuf)> {
    let index = plugins.join("installed_plugins.json");
    scan.watch(&index);
    let parsed = fs::read_to_string(&index)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    if let Some(map) = parsed
        .as_ref()
        .and_then(|v| v.get("plugins"))
        .and_then(|p| p.as_object())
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
    for market in scan.list(&plugins.join("cache")) {
        if !market.path().is_dir() {
            continue;
        }
        for plugin in scan.list(&market.path()) {
            let name = plugin.file_name().to_string_lossy().into_owned();
            out.push((name, plugin.path()));
        }
    }
    out
}

/// One plugin's tree: its `skills` and `commands` folders, looked for a few levels down. Hidden
/// folders (other tools' copies, such as `.cursor/skills`) and `node_modules` are skipped.
fn walk_plugin(scan: &mut Scan, dir: &Path, name: &str, depth: usize) {
    for e in scan.list(dir) {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let folder = e.file_name().to_string_lossy().into_owned();
        if folder.starts_with('.') || folder == "node_modules" {
            continue;
        }
        let place = Place {
            source: CommandSource::Plugin(name.to_string()),
            prefix: Some(name.to_string()),
        };
        match folder.as_str() {
            "skills" => walk_skills(scan, &p, &place),
            "commands" => walk_commands(scan, &p, &p, 0, &place),
            _ if depth < 4 => walk_plugin(scan, &p, name, depth + 1),
            _ => {}
        }
    }
}

/// Built-ins of `kind` plus what is on disk for it, with the stamps that validate the list.
/// `claude_dir`: the folder Claude reads the user's skills, commands and plugins from.
fn scan(
    kind: &AgentKind,
    cwd: &Path,
    home: Option<&Path>,
    claude_dir: Option<&Path>,
) -> (Vec<SlashCommand>, Scan) {
    let mut sc = Scan::default();
    match kind {
        AgentKind::ClaudeCode => {
            for dir in project_chain(cwd, home) {
                sc.watch(&dir);
                let claude = dir.join(".claude");
                sc.watch(&claude);
                let project = Place::plain(CommandSource::Project);
                walk_commands(
                    &mut sc,
                    &claude.join("commands"),
                    &claude.join("commands"),
                    0,
                    &project,
                );
                walk_skills(&mut sc, &claude.join("skills"), &project);
            }
            if let Some(claude) = claude_dir.map(Path::to_path_buf) {
                sc.watch(&claude);
                let user = Place::plain(CommandSource::User);
                walk_commands(
                    &mut sc,
                    &claude.join("commands"),
                    &claude.join("commands"),
                    0,
                    &user,
                );
                walk_skills(&mut sc, &claude.join("skills"), &user);
                for (name, root) in plugin_roots(&mut sc, &claude.join("plugins")) {
                    sc.watch(&root);
                    walk_plugin(&mut sc, &root, &name, 0);
                }
            }
        }
        AgentKind::Codex => {
            if let Some(h) = home {
                let dir = h.join(".codex").join("prompts");
                let place = Place {
                    source: CommandSource::User,
                    prefix: Some("prompts".into()),
                };
                walk_commands(&mut sc, &dir, &dir, 0, &place);
            }
        }
        AgentKind::OpenCode => {
            let mut dirs = vec![(
                cwd.join(".opencode").join("command"),
                CommandSource::Project,
            )];
            if let Some(h) = home {
                dirs.push((
                    h.join(".config").join("opencode").join("command"),
                    CommandSource::User,
                ));
            }
            for (dir, source) in dirs {
                walk_commands(&mut sc, &dir, &dir, 0, &Place::plain(source));
            }
        }
        AgentKind::Acp { .. } => {}
    }
    let mut out = if *kind == AgentKind::ClaudeCode {
        claude_builtins()
    } else {
        Vec::new()
    };
    out.append(&mut sc.cmds);
    // First one wins: built-ins, then project (nearest first), user, plugins.
    let mut seen = HashSet::new();
    out.retain(|c| seen.insert(c.name.clone()));
    (out, sc)
}

/// A cached list and the stamps it was built from.
struct Cached {
    stamps: Vec<(PathBuf, Option<SystemTime>)>,
    cmds: Vec<SlashCommand>,
}

type CacheKey = (String, PathBuf, Option<PathBuf>, Option<PathBuf>);

static CACHE: Mutex<Option<HashMap<CacheKey, Cached>>> = Mutex::new(None);

/// The commands `kind` will have in `cwd`, read from disk (cached; see the module docs). Project
/// entries win over the user's, which win over plugins'. Empty for ACP agents, which report their
/// own list once they run.
pub fn discover(kind: &AgentKind, cwd: &Path) -> Vec<SlashCommand> {
    discover_for(kind, cwd, None)
}

/// [`discover`] for a chat of the Claude account whose `CLAUDE_CONFIG_DIR` is `claude_dir`
/// (`None`: the default `~/.claude`): its user-level skills, commands and plugins are the ones
/// listed. Other agents ignore it.
pub fn discover_for(kind: &AgentKind, cwd: &Path, claude_dir: Option<&Path>) -> Vec<SlashCommand> {
    discover_with(kind, cwd, home().as_deref(), claude_dir)
}

/// [`discover`] with the home folder given explicitly (tests use a fixture home).
pub fn discover_in(kind: &AgentKind, cwd: &Path, home: Option<&Path>) -> Vec<SlashCommand> {
    discover_with(kind, cwd, home, None)
}

/// [`discover_for`] with the home folder given explicitly.
pub fn discover_with(
    kind: &AgentKind,
    cwd: &Path,
    home: Option<&Path>,
    claude_dir: Option<&Path>,
) -> Vec<SlashCommand> {
    if matches!(kind, AgentKind::Acp { .. }) {
        return Vec::new();
    }
    let claude_dir: Option<PathBuf> = claude_dir
        .map(Path::to_path_buf)
        .or_else(|| home.map(|h| h.join(".claude")));
    let key: CacheKey = (
        format!("{kind:?}"),
        cwd.to_path_buf(),
        home.map(Path::to_path_buf),
        claude_dir.clone(),
    );
    {
        let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.as_ref().and_then(|m| m.get(&key)) {
            if hit.stamps.iter().all(|(p, t)| stamp(p) == *t) {
                return hit.cmds.clone();
            }
        }
    }
    // Scanned without holding the lock: reads can be slow on a cold disk.
    let (cmds, sc) = scan(kind, cwd, home, claude_dir.as_deref());
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(HashMap::new).insert(
        key,
        Cached {
            stamps: sc.stamps,
            cmds: cmds.clone(),
        },
    );
    cmds
}

/// Drops every cached list: the next [`discover`] reads the disk again (`/reload-skills`).
pub fn invalidate() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the system temp dir, removed by the caller.
    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sel-cmds-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn names(v: &[SlashCommand]) -> Vec<&str> {
        v.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn front_matter_fields() {
        let f = parse_front(
            "---\ndescription: \"Hace algo\"\nargument-hint: [archivo]\nname: foo\n---\ncuerpo",
        );
        assert_eq!(f.description, "Hace algo");
        assert_eq!(f.hint.as_deref(), Some("[archivo]"));
        assert_eq!(f.name.as_deref(), Some("foo"));
        assert!(f.user_invocable && f.model_invocable);
        assert_eq!(
            parse_front("# T\n\nPrimera linea").description,
            "Primera linea"
        );
    }

    #[test]
    fn invocation_flags_and_block_descriptions() {
        let f = parse_front(
            "---\nname: x\nuser-invocable: no\ndisable-model-invocation: yes\ndescription: >\n  Primera\n  segunda\nallowed-tools: Bash\n---\n",
        );
        assert!(!f.user_invocable);
        assert!(!f.model_invocable);
        assert_eq!(f.description, "Primera segunda");
        assert!(parse_front("---\nuser-invocable: true\n---").user_invocable);
    }

    #[test]
    fn project_chain_stops_at_the_repository_root() {
        let root = fixture("chain");
        let repo = root.join("repo");
        let nested = repo.join("apps").join("web");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&nested).unwrap();
        let chain = project_chain(&nested, None);
        assert_eq!(chain, vec![nested, repo.join("apps"), repo]);
        // Without a repository only the folder itself.
        let loose = root.join("loose");
        fs::create_dir_all(&loose).unwrap();
        assert_eq!(project_chain(&loose, None), vec![loose.clone()]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_roots_flags_plugins_and_nesting() {
        let root = fixture("claude");
        let repo = root.join("repo");
        let nested = repo.join("apps").join("web");
        let home = root.join("home");
        fs::create_dir_all(repo.join(".git")).unwrap();
        // Project (nearest folder) and a parent project command with the same name: nearest wins.
        write(
            &nested.join(".claude/commands/ship.md"),
            "---\ndescription: Nearest\n---",
        );
        write(&repo.join(".claude/commands/ship.md"), "Parent");
        write(
            &repo.join(".claude/commands/git/sync.md"),
            "---\ndescription: Sync\n---",
        );
        write(
            &repo.join(".claude/skills/pdf/SKILL.md"),
            "---\nname: pdf\ndescription: Lee PDFs\n---",
        );
        write(
            &repo.join(".claude/skills/hidden/SKILL.md"),
            "---\nuser-invocable: false\ndescription: Solo agente\n---",
        );
        // User skill that only the agent may run.
        write(
            &home.join(".claude/skills/auto/SKILL.md"),
            "---\ndescription: Auto\ndisable-model-invocation: true\n---",
        );
        // Plugin listed in the index, with a hidden copy that must be ignored.
        let install = root.join("cache/mkt/superpowers/5.1.0");
        write(
            &install.join("skills/brainstorm/SKILL.md"),
            "---\ndescription: Lluvia de ideas\n---",
        );
        write(
            &install.join(".cursor/skills/brainstorm/SKILL.md"),
            "---\ndescription: copy\n---",
        );
        write(&install.join("commands/plan.md"), "Plan");
        write(
            &home.join(".claude/plugins/installed_plugins.json"),
            &format!(
                r#"{{"version":2,"plugins":{{"superpowers@mkt":[{{"scope":"user","installPath":{:?}}}]}}}}"#,
                install.to_string_lossy()
            ),
        );

        let found = discover_in(&AgentKind::ClaudeCode, &nested, Some(&home));
        let by = |n: &str| found.iter().find(|c| c.name == n).cloned();
        let ship = by("ship").unwrap();
        assert_eq!(ship.description, "Nearest");
        assert_eq!(ship.source, CommandSource::Project);
        assert_eq!(by("git:sync").unwrap().origin, CommandOrigin::Custom);
        assert_eq!(by("pdf").unwrap().origin, CommandOrigin::Skill);
        assert!(
            by("hidden").is_none(),
            "user-invocable: false is not offered"
        );
        let auto = by("auto").unwrap();
        assert!(!auto.model_invocable && auto.source == CommandSource::User);
        let plugin_skill = by("superpowers:brainstorm").unwrap();
        assert_eq!(
            plugin_skill.source,
            CommandSource::Plugin("superpowers".into())
        );
        assert_eq!(
            by("superpowers:plan").unwrap().origin,
            CommandOrigin::Custom
        );
        assert_eq!(
            found
                .iter()
                .filter(|c| c.name.contains("brainstorm"))
                .count(),
            1
        );
        assert!(by("compact").is_some(), "built-ins come first");
        assert_eq!(found[0].name, "compact");
        assert!(discover_in(&AgentKind::Codex, &nested, Some(&home)).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_prompts_and_opencode_folders() {
        let root = fixture("others");
        let home = root.join("home");
        let proj = root.join("proj");
        write(
            &home.join(".codex/prompts/review.md"),
            "---\ndescription: Revisa\n---",
        );
        write(&home.join(".config/opencode/command/tldr.md"), "Resume");
        write(
            &proj.join(".opencode/command/build.md"),
            "---\ndescription: Compila\n---",
        );
        let codex = discover_in(&AgentKind::Codex, &proj, Some(&home));
        assert_eq!(names(&codex), ["prompts:review"]);
        assert_eq!(codex[0].source, CommandSource::User);
        let oc = discover_in(&AgentKind::OpenCode, &proj, Some(&home));
        assert_eq!(names(&oc), ["build", "tldr"]);
        assert_eq!(oc[0].source, CommandSource::Project);
        assert!(discover_in(
            &AgentKind::Acp {
                command: "x".into()
            },
            &proj,
            Some(&home)
        )
        .is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cache_is_reused_then_refreshed_when_a_folder_changes() {
        let root = fixture("cache");
        let home = root.join("home");
        let proj = root.join("proj");
        fs::create_dir_all(&proj).unwrap();
        write(&proj.join(".claude/commands/one.md"), "uno");
        let first = discover_in(&AgentKind::ClaudeCode, &proj, Some(&home));
        assert!(first.iter().any(|c| c.name == "one"));
        // Nothing changed: the same list comes back.
        assert_eq!(
            discover_in(&AgentKind::ClaudeCode, &proj, Some(&home)),
            first
        );
        // A new command file changes its folder's mtime: the list is read again.
        write(&proj.join(".claude/commands/two.md"), "dos");
        let second = discover_in(&AgentKind::ClaudeCode, &proj, Some(&home));
        assert!(
            second.iter().any(|c| c.name == "two"),
            "cache invalidated by mtime"
        );
        // invalidate() drops everything.
        invalidate();
        assert!(discover_in(&AgentKind::ClaudeCode, &proj, Some(&home))
            .iter()
            .any(|c| c.name == "two"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_account_folder_replaces_the_default_user_folder() {
        let root = fixture("account");
        let home = root.join("home");
        let work = root.join("work-account");
        let proj = root.join("proj");
        fs::create_dir_all(&proj).unwrap();
        write(&home.join(".claude/commands/personal.md"), "p");
        write(&work.join("commands/billing.md"), "b");
        write(&work.join("skills/audit/SKILL.md"), "---\ndescription: Audita\n---");
        write(&proj.join(".claude/commands/shared.md"), "s");

        let kind = AgentKind::ClaudeCode;
        let default = discover_with(&kind, &proj, Some(&home), None);
        assert!(default.iter().any(|c| c.name == "personal"));
        assert!(!default.iter().any(|c| c.name == "billing"));

        let acct = discover_with(&kind, &proj, Some(&home), Some(&work));
        assert!(acct.iter().any(|c| c.name == "billing" && c.source == CommandSource::User));
        assert!(acct.iter().any(|c| c.name == "audit"));
        assert!(!acct.iter().any(|c| c.name == "personal"), "the default folder is not read");
        assert!(acct.iter().any(|c| c.name == "shared"), "project entries stay");
        // Each account has its own cache entry.
        assert!(discover_with(&kind, &proj, Some(&home), None)
            .iter()
            .any(|c| c.name == "personal"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn interactive_only_names() {
        assert!(is_interactive_only("mcp"));
        assert!(!is_interactive_only("compact"));
    }
}
