//! Pure read-modify-write of Claude Code's `skillOverrides` setting.
//!
//! The setting lives in any Claude settings JSON (`<project>/.claude/settings.local.json` or
//! `~/.claude/settings.json`):
//!
//! ```json
//! { "skillOverrides": { "deploy": "off", "legacy-context": "name-only" } }
//! ```
//!
//! Values are `"on"` (the default when the key is absent), `"name-only"`,
//! `"user-invocable-only"` and `"off"`. Setting a skill back to `"on"` removes its key; an empty
//! `skillOverrides` object is removed too. Every other key of the settings file is preserved, and
//! writes are atomic (a temporary file in the same folder, then a rename).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

/// The key of the setting inside a Claude settings file.
pub const SETTING_KEY: &str = "skillOverrides";

/// One value of `skillOverrides` (plus the implicit default when absent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillState {
    /// Listed to the model with its description (the default; the key is omitted on disk).
    On,
    /// Only the name is listed to the model.
    NameOnly,
    /// Hidden from the model, still available in the `/` menu.
    UserInvocableOnly,
    /// Hidden from the model and from the `/` menu.
    Off,
}

impl SkillState {
    pub const fn as_str(self) -> &'static str {
        match self {
            SkillState::On => "on",
            SkillState::NameOnly => "name-only",
            SkillState::UserInvocableOnly => "user-invocable-only",
            SkillState::Off => "off",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "on" => Some(SkillState::On),
            "name-only" => Some(SkillState::NameOnly),
            "user-invocable-only" => Some(SkillState::UserInvocableOnly),
            "off" => Some(SkillState::Off),
            _ => None,
        }
    }
}

/// Reads a settings file as a JSON object. A missing (or empty) file is an empty object; anything
/// that is not a JSON object is an error so an unexpected file is never overwritten.
pub fn load_document(path: &Path) -> Result<Value, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Value::Object(Map::new())),
        Err(e) => return Err(format!("No se pudo leer {}: {e}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("JSON inválido en {}: {e}", path.display()))?;
    if !value.is_object() {
        return Err(format!("{} no contiene un objeto JSON.", path.display()));
    }
    Ok(value)
}

/// The state a skill has in one settings document (`On` when absent or unrecognised).
pub fn effective_state(document: &Value, name: &str) -> SkillState {
    document
        .get(SETTING_KEY)
        .and_then(Value::as_object)
        .and_then(|overrides| overrides.get(name))
        .and_then(Value::as_str)
        .and_then(SkillState::parse)
        .unwrap_or(SkillState::On)
}

/// The state that really applies to a project: its own override wins over the global one, and
/// `On` when neither sets it.
pub fn effective_for_project(project: &Value, global: &Value, name: &str) -> SkillState {
    let in_doc = |doc: &Value| {
        doc.get(SETTING_KEY)
            .and_then(Value::as_object)
            .and_then(|overrides| overrides.get(name))
            .and_then(Value::as_str)
            .and_then(SkillState::parse)
    };
    in_doc(project)
        .or_else(|| in_doc(global))
        .unwrap_or(SkillState::On)
}

/// The known overrides of a settings file, by skill name (`On` entries are not stored on disk so
/// they are absent from the map).
pub fn read_states(path: &Path) -> Result<BTreeMap<String, SkillState>, String> {
    let document = load_document(path)?;
    let mut out = BTreeMap::new();
    if let Some(overrides) = document.get(SETTING_KEY).and_then(Value::as_object) {
        for name in overrides.keys() {
            let state = effective_state(&document, name);
            if state != SkillState::On {
                out.insert(name.clone(), state);
            }
        }
    }
    Ok(out)
}

/// Sets one skill's state in `path` (read-modify-write, atomic).
pub fn set_state(path: &Path, name: &str, state: SkillState) -> Result<(), String> {
    set_states(path, &[(name.to_string(), state)])
}

/// Applies `changes` to `path` in one read-modify-write (atomic). Setting a skill to [`SkillState::On`]
/// removes its key; when `skillOverrides` becomes empty the setting is removed too.
pub fn set_states(path: &Path, changes: &[(String, SkillState)]) -> Result<(), String> {
    if changes.is_empty() {
        return Ok(());
    }
    let before = load_document(path)?;
    let mut document = before.clone();
    let root = document
        .as_object_mut()
        .ok_or_else(|| format!("{} no contiene un objeto JSON.", path.display()))?;
    if root.contains_key(SETTING_KEY) && !root.get(SETTING_KEY).is_some_and(Value::is_object) {
        return Err(format!(
            "«{SETTING_KEY}» en {} no es un objeto.",
            path.display()
        ));
    }
    for (name, state) in changes {
        if *state == SkillState::On {
            if let Some(Value::Object(overrides)) = root.get_mut(SETTING_KEY) {
                overrides.remove(name);
                if overrides.is_empty() {
                    root.remove(SETTING_KEY);
                }
            }
        } else {
            if !root.contains_key(SETTING_KEY) {
                root.insert(SETTING_KEY.to_string(), Value::Object(Map::new()));
            }
            let Some(Value::Object(overrides)) = root.get_mut(SETTING_KEY) else {
                return Err(format!(
                    "«{SETTING_KEY}» en {} no es un objeto.",
                    path.display()
                ));
            };
            overrides.insert(name.clone(), Value::String(state.as_str().to_string()));
        }
    }
    if document == before {
        return Ok(());
    }
    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|e| format!("No se pudo serializar {}: {e}", path.display()))?;
    text.push('\n');
    write_atomic(path, &text)
}

/// Writes `text` to a temporary file next to `path` and renames it into place.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        fs::create_dir_all(parent)
            .map_err(|e| format!("No se pudo crear {}: {e}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".{file_name}.tmp-{}-{nanos}", std::process::id());
    let tmp = match parent {
        Some(parent) => parent.join(&tmp_name),
        None => Path::new(&tmp_name).to_path_buf(),
    };
    fs::write(&tmp, text).map_err(|e| format!("No se pudo escribir {}: {e}", tmp.display()))?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("No se pudo reemplazar {}: {e}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn missing_file_is_empty_and_set_creates_a_pretty_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude").join("settings.local.json");
        assert_eq!(
            effective_state(&load_document(&path).unwrap(), "deploy"),
            SkillState::On
        );
        set_state(&path, "deploy", SkillState::Off).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\n  \"skillOverrides\": {\n    \"deploy\": \"off\"\n  }\n}"));
        assert_eq!(
            effective_state(&load_document(&path).unwrap(), "deploy"),
            SkillState::Off
        );
        assert!(
            fs::read_dir(path.parent().unwrap()).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")),
            "the temporary file is gone"
        );
    }

    #[test]
    fn other_keys_and_other_overrides_survive_and_on_removes_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{
  "model": "opus",
  "skillOverrides": {
    "deploy": "off",
    "legacy-context": "name-only",
    "weird": "custom-value"
  },
  "permissions": { "allow": ["Read"] }
}"#,
        )
        .unwrap();
        set_state(&path, "deploy", SkillState::On).unwrap();
        let doc = read(&path);
        assert_eq!(doc["model"], "opus");
        assert_eq!(doc["permissions"]["allow"][0], "Read");
        let overrides = doc[SETTING_KEY].as_object().unwrap();
        assert!(!overrides.contains_key("deploy"));
        assert_eq!(overrides["legacy-context"], "name-only");
        assert_eq!(
            overrides["weird"], "custom-value",
            "an unknown value of another skill is preserved"
        );
        set_state(&path, "legacy-context", SkillState::On).unwrap();
        // Removing the last known override still keeps the unknown one.
        let doc = read(&path);
        assert_eq!(doc[SETTING_KEY]["weird"], "custom-value");
        assert_eq!(effective_state(&doc, "legacy-context"), SkillState::On);
    }

    #[test]
    fn dropping_the_last_override_drops_the_setting_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"theme": "dark", "skillOverrides": {"deploy": "off"}}"#,
        )
        .unwrap();
        set_state(&path, "deploy", SkillState::On).unwrap();
        let doc = read(&path);
        assert_eq!(doc["theme"], "dark");
        assert!(doc.get(SETTING_KEY).is_none(), "{doc}");
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("skillOverrides")
        );
    }

    #[test]
    fn effective_values_cover_every_documented_state() {
        let doc: Value = serde_json::from_str(
            r#"{"skillOverrides":{"a":"on","b":"name-only","c":"user-invocable-only","d":"off"}}"#,
        )
        .unwrap();
        assert_eq!(effective_state(&doc, "missing"), SkillState::On);
        assert_eq!(effective_state(&doc, "a"), SkillState::On);
        assert_eq!(effective_state(&doc, "b"), SkillState::NameOnly);
        assert_eq!(effective_state(&doc, "c"), SkillState::UserInvocableOnly);
        assert_eq!(effective_state(&doc, "d"), SkillState::Off);
        for state in [
            SkillState::On,
            SkillState::NameOnly,
            SkillState::UserInvocableOnly,
            SkillState::Off,
        ] {
            assert_eq!(SkillState::parse(state.as_str()), Some(state));
        }
    }

    #[test]
    fn project_override_wins_over_global() {
        let project: Value =
            serde_json::from_str(r#"{"skillOverrides":{"deploy":"off"}}"#).unwrap();
        let global: Value =
            serde_json::from_str(r#"{"skillOverrides":{"deploy":"name-only","pdf":"off"}}"#)
                .unwrap();
        assert_eq!(
            effective_for_project(&project, &global, "deploy"),
            SkillState::Off
        );
        assert_eq!(
            effective_for_project(&project, &global, "pdf"),
            SkillState::Off
        );
        assert_eq!(
            effective_for_project(&project, &global, "other"),
            SkillState::On
        );
    }

    #[test]
    fn bulk_changes_are_one_atomic_read_modify_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude").join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"keep": true, "skillOverrides": {"old": "name-only"}}"#,
        )
        .unwrap();
        set_states(
            &path,
            &[
                ("a".into(), SkillState::Off),
                ("b".into(), SkillState::NameOnly),
                ("old".into(), SkillState::On),
            ],
        )
        .unwrap();
        let doc = read(&path);
        assert_eq!(doc["keep"], true);
        assert_eq!(doc[SETTING_KEY]["a"], "off");
        assert_eq!(doc[SETTING_KEY]["b"], "name-only");
        assert!(doc[SETTING_KEY].get("old").is_none());
        let states = read_states(&path).unwrap();
        assert_eq!(states.get("a"), Some(&SkillState::Off));
        assert_eq!(states.get("b"), Some(&SkillState::NameOnly));
        assert!(!states.contains_key("old"));
    }

    #[test]
    fn invalid_json_or_a_non_object_override_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.json");
        fs::write(&bad, "{ not json").unwrap();
        assert!(set_state(&bad, "deploy", SkillState::Off).is_err());
        assert_eq!(fs::read_to_string(&bad).unwrap(), "{ not json");
        let wrong = dir.path().join("wrong.json");
        fs::write(&wrong, r#"{"skillOverrides": "off"}"#).unwrap();
        assert!(set_state(&wrong, "deploy", SkillState::Off).is_err());
        assert_eq!(
            fs::read_to_string(&wrong).unwrap(),
            r#"{"skillOverrides": "off"}"#
        );
    }
}
