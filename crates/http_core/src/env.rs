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

use std::path::{Path, PathBuf};

use crate::parse::Var;

/// Files looked up, in order, when no explicit path is given.
pub const ENV_FILE_NAMES: [&str; 2] = ["http-env.json", "http-client.env.json"];

/// One named environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    pub name: String,
    pub vars: Vec<Var>,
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
