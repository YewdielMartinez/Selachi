//! The saved launchers and their file. A launcher is a command with a folder: `npm run dev` in a
//! React project, `dotnet watch run` in an API, an `aws ssm start-session ...` tunnel that belongs
//! to no project. Pure (no gpui): the host decides how a launcher is run.
//!
//! `launchers.json` (in the app data folder) holds the list. It is written atomically on every
//! change and a file that cannot be read is moved aside (`.bad`), never overwritten. Environment
//! values are stored as the user typed them: do not keep secrets there.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Longest launcher name shown on a row and used as the tab title.
pub const MAX_NAME_LEN: usize = 60;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launcher {
    /// Stable id (`0` = not saved yet; [`LauncherFile::upsert`] assigns one).
    pub id: u64,
    /// Row label and title of the terminal tab it opens.
    pub name: String,
    /// One line typed at the shell prompt.
    pub command: String,
    /// Folder it runs in. `None` = the project folder (or the default folder for a global one). A
    /// relative path is relative to the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Extra environment variables of the terminal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<(String, String)>,
    /// The project it belongs to; `None` = global (AWS tunnels and the like).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
}

impl Launcher {
    /// The folder the terminal starts in, or `None` for the app's default folder.
    pub fn resolved_cwd(&self) -> Option<PathBuf> {
        match (&self.cwd, &self.project) {
            (Some(c), Some(p)) if c.is_relative() => Some(p.join(c)),
            (Some(c), _) => Some(c.clone()),
            (None, p) => p.clone(),
        }
    }

    /// Why this launcher cannot be saved, in the words of the form.
    pub fn problem(&self) -> Option<&'static str> {
        let name = self.name.trim();
        if name.is_empty() {
            return Some("Escribe un nombre.");
        }
        if name.chars().count() > MAX_NAME_LEN || name.chars().any(char::is_control) {
            return Some("El nombre es demasiado largo o tiene caracteres de control.");
        }
        let command = self.command.trim();
        if command.is_empty() {
            return Some("Escribe el comando.");
        }
        if command.contains(['\n', '\r']) {
            return Some("El comando debe ser una sola línea.");
        }
        if self
            .env
            .iter()
            .any(|(k, _)| k.is_empty() || k.contains(['=', ' ']))
        {
            return Some("Una variable de entorno tiene un nombre no válido.");
        }
        None
    }

    /// The launcher is listed under the project `root` (it is its project, or `root` is inside it).
    pub fn belongs_to(&self, root: &Path) -> bool {
        self.project.as_deref().is_some_and(|p| is_within(root, p))
    }

    /// Whether it starts `command` in `cwd` (a suggestion that is already saved).
    pub fn same_job(&self, command: &str, cwd: &Path) -> bool {
        self.command.trim() == command
            && self
                .resolved_cwd()
                .is_some_and(|c| is_within(&c, cwd) && is_within(cwd, &c))
    }
}

/// Path components, lowercased and separator-agnostic (Windows paths compare that way).
fn keys(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['\\', '/'])
        .filter(|c| !c.is_empty() && *c != ".")
        .map(str::to_lowercase)
        .collect()
}

/// `path` is `root` or inside it.
pub fn is_within(path: &Path, root: &Path) -> bool {
    let (p, r) = (keys(path), keys(root));
    !r.is_empty() && p.len() >= r.len() && p[..r.len()] == r[..]
}

/// `KEY=VALUE` per line (blank lines and `#` comments skipped; the first `=` splits).
pub fn parse_env(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// The inverse of [`parse_env`], for the form.
pub fn format_env(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Serialize, Deserialize)]
struct Doc {
    version: u32,
    #[serde(default)]
    launchers: Vec<Launcher>,
}

/// The list on disk. In memory it is a plain `Vec`; every mutation saves.
#[derive(Clone, Debug, Default)]
pub struct LauncherFile {
    path: PathBuf,
    items: Vec<Launcher>,
}

impl LauncherFile {
    /// `<data dir>\launchers.json`; a list that never touches the disk when the folder is unknown.
    pub fn open_default() -> Self {
        match store::paths::app_data_dir() {
            Ok(dir) => Self::open_or_quarantine(&dir.join("launchers.json")),
            Err(e) => {
                log::warn!("launchers: no data folder, the list will not be saved: {e}");
                Self::default()
            }
        }
    }

    /// Loads `path` (a missing file is an empty list).
    pub fn open(path: &Path) -> io::Result<Self> {
        let items = match std::fs::read_to_string(path) {
            Ok(text) => {
                serde_json::from_str::<Doc>(&text)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
                    .launchers
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            path: path.to_path_buf(),
            items,
        })
    }

    /// Like [`open`](Self::open); an unreadable file is moved to `launchers.json.bad` first so the
    /// next save does not destroy it.
    pub fn open_or_quarantine(path: &Path) -> Self {
        Self::open(path).unwrap_or_else(|e| {
            log::warn!("launchers.json unreadable, starting empty: {e}");
            let mut bad = path.as_os_str().to_owned();
            bad.push(".bad");
            let _ = std::fs::rename(path, PathBuf::from(bad));
            Self {
                path: path.to_path_buf(),
                items: Vec::new(),
            }
        })
    }

    pub fn items(&self) -> &[Launcher] {
        &self.items
    }

    pub fn get(&self, id: u64) -> Option<&Launcher> {
        self.items.iter().find(|l| l.id == id)
    }

    /// Saves `launcher` (a new one when its id is `0` or unknown) and returns its id.
    pub fn upsert(&mut self, mut launcher: Launcher) -> io::Result<u64> {
        launcher.name = launcher.name.trim().to_string();
        launcher.command = launcher.command.trim().to_string();
        match self
            .items
            .iter_mut()
            .find(|l| l.id == launcher.id && l.id != 0)
        {
            Some(slot) => *slot = launcher.clone(),
            None => {
                launcher.id = self.items.iter().map(|l| l.id).max().unwrap_or(0) + 1;
                self.items.push(launcher.clone());
            }
        }
        self.save()?;
        Ok(launcher.id)
    }

    pub fn remove(&mut self, id: u64) -> io::Result<()> {
        let before = self.items.len();
        self.items.retain(|l| l.id != id);
        if self.items.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// Writes the list atomically (temp file + rename). A list with no path is a no-op.
    pub fn save(&self) -> io::Result<()> {
        use std::io::Write;
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(&Doc {
            version: 1,
            launchers: self.items.clone(),
        })
        .map_err(io::Error::other)?;
        let mut tmp = self.path.as_os_str().to_owned();
        tmp.push(format!(".tmp{}", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let written = (|| {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &self.path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }
}
