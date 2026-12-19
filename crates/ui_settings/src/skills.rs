//! The skills found on disk for Ajustes › Skills: the project chain, the user's `~/.claude` and
//! the installed plugins. It reuses the composer's scanner (`ui_chat::slash::SkillIndex::scan`),
//! so the settings screen lists exactly the same skills as the `/` palette and the catalog.

use std::path::{Path, PathBuf};

use agents_driver::CommandSource;

/// Where a skill comes from (the settings badge and whether it can be toggled here).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillOrigin {
    /// `<project>/.claude/skills` (or a parent folder up to the repository root).
    Project,
    /// `~/.claude/skills` (the user's own).
    User,
    /// An installed plugin's `skills` folder: listed read-only, managed from the plugin.
    Plugin,
}

impl SkillOrigin {
    /// The badge shown on the row: `Proyecto`, `Usuario` or `Plugin`.
    pub fn badge(self) -> &'static str {
        match self {
            SkillOrigin::Project => "Proyecto",
            SkillOrigin::User => "Usuario",
            SkillOrigin::Plugin => "Plugin",
        }
    }

    pub fn is_plugin(self) -> bool {
        self == SkillOrigin::Plugin
    }

    fn rank(self) -> u8 {
        match self {
            SkillOrigin::Project => 0,
            SkillOrigin::User => 1,
            SkillOrigin::Plugin => 2,
        }
    }
}

/// One skill shown in Ajustes › Skills.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillItem {
    /// The name typed after `/` (a plugin skill is `plugin:name`).
    pub name: String,
    pub description: String,
    pub origin: SkillOrigin,
    /// Plugin short name when `origin` is [`SkillOrigin::Plugin`].
    pub plugin: Option<String>,
    /// Absolute path of its `SKILL.md`.
    pub path: PathBuf,
}

/// The user's home folder (`USERPROFILE` or `HOME`), as the command discovery understands it.
pub fn home_dir() -> Option<PathBuf> {
    ui_chat::slash::home_dir()
}

/// Scans every skill visible to a Claude session of `project_root` with `home` and `claude_dir`
/// (`~/.claude`, or a Claude account's folder), using the composer's scan. Blocking: reads every
/// `SKILL.md`.
pub fn scan_skills(
    project_root: Option<&Path>,
    home: Option<&Path>,
    claude_dir: Option<&Path>,
) -> Vec<SkillItem> {
    let index = ui_chat::slash::SkillIndex::scan(project_root, home, claude_dir);
    let mut entries: Vec<SkillItem> = index
        .entries()
        .iter()
        .map(|entry| {
            let (origin, plugin) = match &entry.source {
                CommandSource::Project => (SkillOrigin::Project, None),
                CommandSource::User | CommandSource::Agent => (SkillOrigin::User, None),
                CommandSource::Plugin(name) => (SkillOrigin::Plugin, Some(name.clone())),
            };
            SkillItem {
                name: entry.name.clone(),
                description: entry.description.trim().to_string(),
                origin,
                plugin,
                path: entry.path.clone(),
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        a.origin
            .rank()
            .cmp(&b.origin.rank())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        write(
            &root.join("proj/.claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Despliega el servicio\n---\n",
        );
        // Same name as the project's: the project wins and the user copy is deduplicated.
        write(
            &root.join("home/.claude/skills/deploy/SKILL.md"),
            "---\ndescription: Copia de usuario\n---\n",
        );
        write(
            &root.join("home/.claude/skills/pdf/SKILL.md"),
            "---\ndescription: Lee y revisa PDFs\n---\n",
        );
        let install = root.join("home/.claude/plugins/cache/mkt/superpowers/1.0");
        write(
            &install.join("skills/brainstorm/SKILL.md"),
            "---\ndescription: Lluvia de ideas\n---\n",
        );
        write(
            &root.join("home/.claude/plugins/installed_plugins.json"),
            &format!(
                r#"{{"version":2,"plugins":{{"superpowers@mkt":[{{"scope":"user","installPath":{:?}}}]}}}}"#,
                install.to_string_lossy()
            ),
        );
        dir
    }

    #[test]
    fn scan_lists_project_user_and_plugin_skills_with_origins() {
        let dir = fixture();
        let root = dir.path();
        let proj = root.join("proj");
        let home = root.join("home");
        let claude = home.join(".claude");
        let skills = scan_skills(Some(&proj), Some(&home), Some(&claude));
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["deploy", "pdf", "superpowers:brainstorm"]);
        let by = |name: &str| skills.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by("deploy").origin, SkillOrigin::Project);
        assert_eq!(by("deploy").description, "Despliega el servicio");
        assert_eq!(by("deploy").origin.badge(), "Proyecto");
        assert_eq!(by("pdf").origin, SkillOrigin::User);
        assert_eq!(by("pdf").origin.badge(), "Usuario");
        let plugin = by("superpowers:brainstorm");
        assert_eq!(plugin.origin, SkillOrigin::Plugin);
        assert_eq!(plugin.origin.badge(), "Plugin");
        assert_eq!(plugin.plugin.as_deref(), Some("superpowers"));
        assert!(plugin.origin.is_plugin());
    }

    #[test]
    fn scan_without_a_project_still_reads_the_user_and_plugins() {
        let dir = fixture();
        let home = dir.path().join("home");
        let claude = home.join(".claude");
        let skills = scan_skills(None, Some(&home), Some(&claude));
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["deploy", "pdf", "superpowers:brainstorm"]);
        assert_eq!(skills[0].origin, SkillOrigin::User);
        assert_eq!(skills[0].description, "Copia de usuario");
    }
}
