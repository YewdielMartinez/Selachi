//! What the panel shows for one project: the parsed `.env*` files, their git state and the
//! comparison. Built on a background thread ([`load`]); it holds the values in memory (never
//! logged, masked on screen) because the reveal and the terminal need them.

use std::path::{Path, PathBuf};

use secrets_core::{
    Comparison, FileKeys, GapKind, GitIgnore, GitState, ParsedEnv, compare, env_file_names,
    git_state, is_template, project_vars, read_env,
};

/// One `.env*` file of the project.
#[derive(Debug)]
pub struct EnvFile {
    pub name: String,
    /// Templates (`.env.example`...) are meant to be committed.
    pub template: bool,
    /// `None` when the file could not be read.
    pub parsed: Option<ParsedEnv>,
    pub git: GitState,
}

impl EnvFile {
    pub fn value(&self, key: &str) -> Option<&str> {
        self.parsed.as_ref()?.get(key)
    }

    pub fn key_count(&self) -> usize {
        self.parsed.as_ref().map_or(0, |p| p.entries.len())
    }
}

/// A file that git would publish (or already tracks) without the user noticing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    /// Not ignored by any rule: `git add .` picks it up.
    NotIgnored,
    /// Already in the index: ignoring it is not enough, it must be removed from git.
    Tracked,
}

// No Debug: `launch_vars` holds values and must not reach a log line.
pub struct EnvSnapshot {
    pub root: PathBuf,
    pub files: Vec<EnvFile>,
    pub comparison: Comparison,
    /// The variables a terminal of this project starts with (`.env`, then `.env.local`).
    pub launch_vars: Vec<(String, String)>,
}

impl EnvSnapshot {
    /// Non-template files that git would publish. Empty outside a repository.
    pub fn risks(&self) -> Vec<(&EnvFile, Risk)> {
        self.files
            .iter()
            .filter(|f| !f.template)
            .filter_map(|f| match (f.git.tracked, f.git.ignore) {
                (true, _) => Some((f, Risk::Tracked)),
                (false, GitIgnore::NotIgnored) => Some((f, Risk::NotIgnored)),
                _ => None,
            })
            .collect()
    }

    /// Index of the reference file of the comparison, if any.
    pub fn reference_index(&self) -> Option<usize> {
        let name = self.comparison.reference.as_deref()?;
        self.files.iter().position(|f| f.name == name)
    }

    /// What the table shows for `key` in file `file` (an index into `files`).
    pub fn cell(&self, key: &str, file: usize) -> CellKind {
        let Some(f) = self.files.get(file) else {
            return CellKind::Absent;
        };
        if f.value(key).is_some() {
            let extra = self
                .comparison
                .gaps
                .iter()
                .any(|g| g.file == f.name && g.key == key && g.kind == GapKind::Extra);
            return if extra {
                CellKind::Extra
            } else {
                CellKind::Value
            };
        }
        let in_reference = self
            .reference_index()
            .and_then(|r| self.files[r].value(key))
            .is_some();
        if in_reference {
            CellKind::Missing
        } else {
            CellKind::Absent
        }
    }
}

/// Reads the project's env files and asks git about them. Blocking (filesystem and `git`): call it
/// from a background executor.
pub fn load(root: &Path) -> EnvSnapshot {
    let names = env_file_names(root).unwrap_or_default();
    let files: Vec<EnvFile> = names
        .into_iter()
        .map(|name| {
            let parsed = match read_env(&root.join(&name)) {
                Ok(text) => Some(secrets_core::parse(&text)),
                Err(e) => {
                    log::warn!("env: no se pudo leer {name}: {}", e.kind());
                    None
                }
            };
            let git = git_state(root, &name);
            EnvFile {
                template: is_template(&name),
                name,
                parsed,
                git,
            }
        })
        .collect();

    let keys: Vec<FileKeys> = files
        .iter()
        .filter_map(|f| f.parsed.as_ref().map(|p| FileKeys::new(f.name.clone(), p)))
        .collect();
    let reference = [".env.example", ".env"]
        .into_iter()
        .find(|r| files.iter().any(|f| f.name == *r));
    let comparison = compare(&keys, reference);

    EnvSnapshot {
        root: root.to_path_buf(),
        files,
        comparison,
        launch_vars: project_vars(root),
    }
}

/// What one cell of the key × file table holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    /// The file assigns the key, as the reference does (value masked).
    Value,
    /// The file assigns a key the reference does not declare ("sobra").
    Extra,
    /// The reference declares the key and this file does not ("falta").
    Missing,
    /// Neither the file nor the reference has it.
    Absent,
}
