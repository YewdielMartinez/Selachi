use super::toml::{from_toml, to_toml, to_toml_merged};
use super::{Profile, Scope};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------------
// Names and paths
// ---------------------------------------------------------------------------------------------

/// File stem for a profile name (`"Revisor de seguridad"` -> `revisor-de-seguridad`).
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in name.trim().chars() {
        let ch = match ch {
            'á' | 'à' | 'ä' | 'â' | 'Á' => 'a',
            'é' | 'è' | 'ë' | 'ê' | 'É' => 'e',
            'í' | 'ì' | 'ï' | 'î' | 'Í' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'Ó' => 'o',
            'ú' | 'ù' | 'ü' | 'û' | 'Ú' => 'u',
            'ñ' | 'Ñ' => 'n',
            c => c,
        };
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "perfil".into() } else { out }
}

/// Global profiles folder: `<data dir>\agents`.
pub fn global_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("agents")
}

/// Project profiles folder: `<project>\.selachi\agents`.
pub fn project_dir(project_root: &Path) -> PathBuf {
    project_root.join(".selachi").join("agents")
}

/// The project that contains `cwd`: the nearest folder with `.git` or `.selachi`, else `cwd`.
pub fn find_project_root(cwd: &Path) -> PathBuf {
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        if dir.join(".git").exists() || dir.join(".selachi").exists() {
            return dir.to_path_buf();
        }
        cur = dir.parent();
    }
    cwd.to_path_buf()
}

/// A profile found on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub scope: Scope,
    pub path: PathBuf,
    /// The parsed profile, or what is wrong with the file.
    pub profile: Result<Profile, String>,
}

impl Entry {
    pub fn title(&self) -> String {
        match &self.profile {
            Ok(p) if !p.name.trim().is_empty() => p.name.clone(),
            _ => self
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }
}

/// Reads every `*.toml` of `dir`, sorted by file name. A missing folder is empty.
pub fn scan_dir(dir: &Path, scope: Scope) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("toml"))
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let profile = std::fs::read_to_string(&path)
                .map_err(|e| format!("no se pudo leer: {e}"))
                .and_then(|t| from_toml(&t));
            Entry {
                scope,
                path,
                profile,
            }
        })
        .collect()
}

/// Writes `p` as `<dir>/<slug>.toml` (atomically: temp file + rename). Returns the path.
pub fn write_profile(dir: &Path, p: &Profile) -> std::io::Result<PathBuf> {
    write_profile_merging(dir, p, None)
}

/// Like [`write_profile`], but when `existing` is given the file is rewritten over it with
/// `toml_edit`: comments and keys a newer version may add survive. A missing or unparsable
/// `existing` falls back to the plain writer.
pub fn write_profile_merging(
    dir: &Path,
    p: &Profile,
    existing: Option<&str>,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let name = format!("{}.toml", slug(&p.name));
    let path = dir.join(&name);
    let tmp = dir.join(format!("{name}.tmp"));
    let text = match existing {
        Some(t) => to_toml_merged(t, p),
        None => to_toml(p),
    };
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// `<project>/.selachi/memory/<slug>.md` (same path as `agent_harness::profiles::memory`).
pub fn memory_path(project_root: &Path, profile_name: &str) -> PathBuf {
    project_root
        .join(".selachi")
        .join("memory")
        .join(format!("{}.md", slug(profile_name)))
}

/// Relative files of the project for the context picker: bounded depth and count, skipping
/// hidden folders, `target`, `node_modules` and the like. Always inside `root`.
pub fn project_files(root: &Path, limit: usize) -> Vec<String> {
    const SKIP: [&str; 8] = [
        "target",
        "node_modules",
        "dist",
        "build",
        "bin",
        "obj",
        "vendor",
        "__pycache__",
    ];
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth < 4 && !SKIP.contains(&name.as_str()) {
                    stack.push((e.path(), depth + 1));
                }
            } else if ft.is_file()
                && let Ok(rel) = e.path().strip_prefix(root)
            {
                out.push(rel.to_string_lossy().replace('\\', "/"));
                if out.len() >= limit {
                    out.sort();
                    return out;
                }
            }
        }
    }
    out.sort();
    out
}
