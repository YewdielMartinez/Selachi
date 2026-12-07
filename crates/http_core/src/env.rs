//! Environments from `http-env.json` (or `http-client.env.json`), the format the REST Client uses:
//!
//! ```json
//! {
//!   "$shared": { "api": "http://localhost:3000" },
//!   "dev": { "token": "..." },
//!   "prod": { "api": "https://example.com" }
//! }
//! ```
//!
//! `$shared` is merged into every environment (a value with the same name in the environment wins).

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::parse::Var;

/// Files looked up, in order, when no explicit path is given.
pub const ENV_FILE_NAMES: [&str; 2] = ["http-env.json", "http-client.env.json"];

/// File name suffix of a Postman environment export.
pub const POSTMAN_ENV_SUFFIX: &str = ".postman_environment.json";

/// Where an environment lives, which decides how it is written back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EnvKind {
    /// `http-env.json` / `http-client.env.json` (one file, several named environments).
    #[default]
    RestClient,
    /// A standalone `*.postman_environment.json`.
    Postman,
}

/// One named environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    pub name: String,
    pub vars: Vec<Var>,
    /// File it came from; `None` for an ad-hoc environment.
    pub source: Option<PathBuf>,
    pub kind: EnvKind,
}

impl Environment {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .rev()
            .find(|v| v.name == name)
            .map(|v| v.value.as_str())
    }
}

/// Every environment of a file plus the active one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environments {
    pub list: Vec<Environment>,
    pub active: Option<String>,
    /// Where they were read from; `None` when no file exists.
    pub source: Option<PathBuf>,
}

impl Environments {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.list.iter().map(|e| e.name.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The active environment, falling back to the first one.
    pub fn active_env(&self) -> Option<&Environment> {
        if let Some(name) = &self.active
            && let Some(env) = self.list.iter().find(|e| &e.name == name)
        {
            return Some(env);
        }
        self.list.first()
    }

    /// Variables of the active environment.
    pub fn active_vars(&self) -> &[Var] {
        self.active_env().map_or(&[], |e| e.vars.as_slice())
    }
}

/// Reads `path` as an environment file. Missing or malformed files give an empty result.
pub fn load_env_file(path: &Path) -> Environments {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return Environments::default(),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return Environments::default(),
    };
    let Some(object) = value.as_object() else {
        return Environments::default();
    };

    let mut shared = Vec::new();
    if let Some(entries) = object.get("$shared").and_then(serde_json::Value::as_object) {
        shared = entries
            .iter()
            .map(|(name, value)| Var {
                name: name.clone(),
                value: scalar(value),
            })
            .collect();
    }

    let mut list = Vec::new();
    for (name, value) in object {
        if name == "$shared" {
            continue;
        }
        let Some(entries) = value.as_object() else {
            continue;
        };
        let mut vars: Vec<Var> = shared.clone();
        for (var_name, var_value) in entries {
            let var = Var {
                name: var_name.clone(),
                value: scalar(var_value),
            };
            match vars.iter_mut().find(|v| v.name == var.name) {
                Some(slot) => *slot = var,
                None => vars.push(var),
            }
        }
        list.push(Environment {
            name: name.clone(),
            vars,
            source: Some(path.to_path_buf()),
            kind: EnvKind::RestClient,
        });
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));

    let active = pick_active(&list);
    Environments {
        list,
        active,
        source: Some(path.to_path_buf()),
    }
}

fn pick_active(list: &[Environment]) -> Option<String> {
    if let Some(dev) = list.iter().find(|e| e.name.eq_ignore_ascii_case("dev")) {
        return Some(dev.name.clone());
    }
    list.first().map(|e| e.name.clone())
}

fn scalar(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Finds the environment file for `dir`, walking up to the filesystem root, and reads it. When
/// `active` names one of the environments it is selected; otherwise the file's default is used.
pub fn load_environments(dir: &Path, active: Option<&str>) -> Environments {
    let mut candidate = Some(dir);
    while let Some(folder) = candidate {
        for name in ENV_FILE_NAMES {
            let path = folder.join(name);
            if path.is_file() {
                let mut envs = load_env_file(&path);
                if let Some(active) = active
                    && envs.list.iter().any(|e| e.name == active)
                {
                    envs.active = Some(active.to_string());
                }
                return envs;
            }
        }
        candidate = folder.parent();
    }
    Environments::default()
}

/// Deepest folder level walked when looking for `*.postman_environment.json`.
const ENV_MAX_DEPTH: usize = 3;

/// Whether `path` is a Postman environment export.
pub fn is_postman_env_path(path: &Path) -> bool {
    path.file_name()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|name| {
            name.to_ascii_lowercase()
                .ends_with(POSTMAN_ENV_SUFFIX)
        })
}

/// Reads one `*.postman_environment.json` (only the enabled values).
pub fn load_postman_env_file(path: &Path) -> Option<Environment> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let object = value.as_object()?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let file = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            file.to_ascii_lowercase()
                .strip_suffix(POSTMAN_ENV_SUFFIX)
                .map(str::to_string)
                .unwrap_or(file)
        });
    let mut vars = Vec::new();
    if let Some(values) = object.get("values").and_then(Value::as_array) {
        for entry in values {
            if entry.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(key) = entry.get("key").and_then(Value::as_str) else {
                continue;
            };
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            vars.push(Var {
                name: key.to_string(),
                value: scalar(entry.get("value").unwrap_or(&Value::Null)),
            });
        }
    }
    Some(Environment {
        name,
        vars,
        source: Some(path.to_path_buf()),
        kind: EnvKind::Postman,
    })
}

/// Finds every `*.postman_environment.json` under `dir` (skipping build folders).
pub fn discover_postman_env_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk_env_files(dir, 0, &mut out);
    out.sort();
    out
}

fn walk_env_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > ENV_MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            if matches!(
                name.as_str(),
                ".git" | "target" | "node_modules" | "dist" | "build" | ".next" | "vendor"
            ) {
                continue;
            }
            folders.push(path);
        } else if is_postman_env_path(&path) {
            out.push(path);
        }
    }
    for folder in folders {
        walk_env_files(&folder, depth + 1, out);
    }
}

/// REST Client environments plus the Postman environments found under `dir`. REST Client ones win
/// when a name repeats.
pub fn load_project_environments(dir: &Path, active: Option<&str>) -> Environments {
    let mut envs = load_environments(dir, active);
    for path in discover_postman_env_files(dir) {
        let Some(env) = load_postman_env_file(&path) else {
            continue;
        };
        if envs.list.iter().any(|known| known.name == env.name) {
            continue;
        }
        envs.list.push(env);
    }
    envs.list.sort_by(|a, b| a.name.cmp(&b.name));
    if envs.active.is_none() {
        envs.active = envs.list.first().map(|env| env.name.clone());
    }
    if envs.source.is_none() {
        envs.source = envs.list.first().and_then(|env| env.source.clone());
    }
    envs
}

/// Whether a variable name looks like a secret and should be masked in the panel.
pub fn looks_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["token", "key", "secret", "password", "auth"]
        .iter()
        .any(|needle| name.contains(needle))
}

/// Writes `vars` back to the file the environment came from, preserving the rest of the file.
pub fn save_environment(env: &Environment, vars: &[Var]) -> io::Result<()> {
    match &env.source {
        Some(path) if env.kind == EnvKind::Postman => save_postman_env(path, vars),
        Some(path) => save_rest_env(path, &env.name, vars),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the environment has no file to save to",
        )),
    }
}

/// Rewrites the environment object of a REST Client file (keeps `$shared` and the other
/// environments untouched).
pub fn save_rest_env(path: &Path, env_name: &str, vars: &[Var]) -> io::Result<()> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|_| "{}".to_string());
    let mut value: Value = serde_json::from_str(&text)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let root = value
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a JSON object"))?;
    let object = root
        .entry(env_name.to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "environment is not an object"))?;
    let wanted: HashSet<&str> = vars.iter().map(|var| var.name.as_str()).collect();
    object.retain(|key, _| wanted.contains(key.as_str()));
    for var in vars {
        object.insert(var.name.clone(), Value::String(var.value.clone()));
    }
    write_json(path, &value)
}

/// Rewrites the enabled `values` of a Postman environment, preserving disabled entries and every
/// other field of the file.
pub fn save_postman_env(path: &Path, vars: &[Var]) -> io::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut value: Value = serde_json::from_str(&text)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let root = value
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a JSON object"))?;
    let wanted: Vec<(&str, &str)> = vars
        .iter()
        .map(|var| (var.name.as_str(), var.value.as_str()))
        .collect();
    let values = root
        .entry("values")
        .or_insert(Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "values is not an array"))?;
    values.retain(|entry| {
        if entry.get("enabled").and_then(Value::as_bool) == Some(false) {
            return true;
        }
        entry
            .get("key")
            .and_then(Value::as_str)
            .is_some_and(|key| wanted.iter().any(|(name, _)| *name == key))
    });
    for entry in values.iter_mut() {
        if entry.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some(key) = entry.get("key").and_then(Value::as_str) else {
            continue;
        };
        if let Some((_, new_value)) = wanted.iter().find(|(name, _)| *name == key)
            && let Some(object) = entry.as_object_mut()
        {
            object.insert("value".to_string(), Value::String((*new_value).to_string()));
        }
    }
    for (name, new_value) in &wanted {
        if values.iter().any(|entry| {
            entry.get("enabled").and_then(Value::as_bool) != Some(false)
                && entry.get("key").and_then(Value::as_str) == Some(*name)
        }) {
            continue;
        }
        let mut object = Map::new();
        object.insert("key".to_string(), Value::String((*name).to_string()));
        object.insert("value".to_string(), Value::String((*new_value).to_string()));
        object.insert("enabled".to_string(), Value::Bool(true));
        values.push(Value::Object(object));
    }
    write_json(path, &value)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    text.push('\n');
    std::fs::write(path, text)
}
