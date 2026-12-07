//! Claude Code keeps credentials, settings and sessions under `CLAUDE_CONFIG_DIR` (default
//! `~/.claude`). Two helpers for living with several such folders (one per account): carrying a
//! session over to another folder, and sharing the user's settings with it.
//!
//! Nothing here ever reads or copies `.credentials.json`.

use std::io;
use std::path::{Path, PathBuf};

/// The default account's folder (`~/.claude`).
pub fn default_config_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".claude"))
}

/// Files and folders [`share_settings`] carries over. The credentials are deliberately not here.
const SHARED_FILES: &[&str] = &["CLAUDE.md", "settings.json"];
const SHARED_DIRS: &[&str] = &["skills", "agents", "commands"];

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Copies the session `session_id` from the config folder `from` to `to`: its transcript
/// (`projects/<encoded-cwd>/<id>.jsonl`) and the folder next to it (`<id>/`: subagents, tool
/// results) when there is one. The project folder is found by looking for the transcript, so the
/// way Claude encodes the working directory is never re-derived. Copies, never moves: the
/// original account keeps its history. `Ok(false)`: `from` has no such session (nothing to carry).
pub fn copy_session(from: &Path, to: &Path, session_id: &str) -> io::Result<bool> {
    // The id becomes a file name: refuse anything that could leave the projects folder.
    if session_id.is_empty() || session_id.contains(['/', '\\', '.']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid session id"));
    }
    let projects = from.join("projects");
    let Ok(dirs) = std::fs::read_dir(&projects) else {
        return Ok(false);
    };
    for dir in dirs.flatten() {
        let transcript = dir.path().join(format!("{session_id}.jsonl"));
        if !transcript.is_file() {
            continue;
        }
        let dest = to.join("projects").join(dir.file_name());
        std::fs::create_dir_all(&dest)?;
        std::fs::copy(&transcript, dest.join(format!("{session_id}.jsonl")))?;
        let side = dir.path().join(session_id);
        if side.is_dir() {
            copy_dir(&side, &dest.join(session_id))?;
        }
        return Ok(true);
    }
    Ok(false)
}

/// Copies the user's `CLAUDE.md`, `settings.json`, `skills/`, `agents/` and `commands/` from the
/// default folder `from` into the account folder `to`, so both feel the same. Existing files are
/// overwritten (the default account is the source of truth); what `from` lacks is skipped.
pub fn share_settings(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for f in SHARED_FILES {
        let src = from.join(f);
        if src.is_file() {
            std::fs::copy(&src, to.join(f))?;
        }
    }
    for d in SHARED_DIRS {
        let src = from.join(d);
        if src.is_dir() {
            copy_dir(&src, &to.join(d))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let p = std::env::temp_dir().join(format!("selachi_acct_{name}_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn a_session_is_copied_with_its_folder_and_the_original_stays() {
        let root = scratch("copy");
        let (a, b) = (root.join("a"), root.join("b"));
        let proj = a.join("projects").join("C--work-app");
        write(&proj.join("s1.jsonl"), "{\"x\":1}\n");
        write(&proj.join("s1").join("subagents").join("agent.jsonl"), "sub");
        write(&proj.join("other.jsonl"), "no");

        assert!(copy_session(&a, &b, "s1").unwrap());
        let dest = b.join("projects").join("C--work-app");
        assert_eq!(std::fs::read_to_string(dest.join("s1.jsonl")).unwrap(), "{\"x\":1}\n");
        assert_eq!(
            std::fs::read_to_string(dest.join("s1/subagents/agent.jsonl")).unwrap(),
            "sub"
        );
        assert!(!dest.join("other.jsonl").exists(), "only the chosen session travels");
        assert!(proj.join("s1.jsonl").is_file(), "copied, not moved");

        assert!(!copy_session(&a, &b, "missing").unwrap());
        assert!(copy_session(&a, &b, "../x").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sharing_settings_never_carries_credentials() {
        let root = scratch("share");
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("CLAUDE.md"), "rules");
        write(&a.join("settings.json"), "{}");
        write(&a.join("skills/pdf/SKILL.md"), "skill");
        write(&a.join("commands/ship.md"), "cmd");
        write(&a.join(".credentials.json"), "SECRET");
        write(&b.join("settings.json"), "old");

        share_settings(&a, &b).unwrap();
        assert_eq!(std::fs::read_to_string(b.join("settings.json")).unwrap(), "{}");
        assert_eq!(std::fs::read_to_string(b.join("CLAUDE.md")).unwrap(), "rules");
        assert!(b.join("skills/pdf/SKILL.md").is_file() && b.join("commands/ship.md").is_file());
        assert!(!b.join(".credentials.json").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
