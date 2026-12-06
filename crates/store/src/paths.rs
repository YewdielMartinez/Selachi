//! Well-known locations. Everything lives under `%APPDATA%\Selachi`.
//!
//! `SELACHI_DATA_DIR` overrides the directory (portable installs, tests, CI).

use crate::error::{Result, StoreError};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Environment variable that overrides [`app_data_dir`].
pub const DATA_DIR_ENV: &str = "SELACHI_DATA_DIR";

/// Test helpers set this to `1` so a test that forgets `SELACHI_DATA_DIR` never writes into the
/// real `%APPDATA%\Selachi` (it gets a per-process folder under the system temp dir instead).
pub const TEST_ENV: &str = "SELACHI_TEST";

/// A test build (this crate's own `cfg(test)`, or any test process whose helper set
/// [`TEST_ENV`]). Tests must never touch the real data folder: a `selachi-agent` record written
/// there shows up as a ghost "en marcha" run in the app.
fn in_test_mode() -> bool {
    cfg!(test)
        || std::env::var_os(TEST_ENV).is_some_and(|v| {
            let v = v.to_string_lossy();
            v == "1" || v.eq_ignore_ascii_case("true")
        })
        || looks_like_test_binary()
}

/// Cargo puts every test binary in `target/<profile>/deps/<crate>-<hash>.exe`. Detecting that
/// automatically keeps a test that forgot `SELACHI_DATA_DIR` (and does not call a helper) from
/// writing ghost runs into the real `%APPDATA%\Selachi`. The shipped app lives elsewhere.
fn looks_like_test_binary() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if exe
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "deps")
    {
        return true;
    }
    exe.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.rsplit_once('-'))
        .is_some_and(|(_, hash)| hash.len() >= 8 && hash.chars().all(|c| c.is_ascii_hexdigit()))
}

/// One throwaway folder per test process (shared by its parallel tests), under the system temp dir
/// and never inside the repository or `%APPDATA%\Selachi`.
fn test_data_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("selachi-test-data-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    })
    .clone()
}

/// Resolve (without creating) the app data directory.
pub fn app_data_dir_path() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os(DATA_DIR_ENV) {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    if in_test_mode() {
        return Ok(test_data_dir());
    }
    // On Windows `config_dir()` is the roaming AppData folder (%APPDATA%).
    dirs::config_dir()
        .map(|d| d.join("Selachi"))
        .ok_or(StoreError::NoDataDir)
}

/// `%APPDATA%\Selachi`, created if missing.
pub fn app_data_dir() -> Result<PathBuf> {
    let dir = app_data_dir_path()?;
    std::fs::create_dir_all(&dir).map_err(|e| StoreError::io(&dir, e))?;
    Ok(dir)
}

/// `%APPDATA%\Selachi\config.toml` (parent directory created, file not).
pub fn config_path() -> Result<PathBuf> {
    Ok(config_path_in(&app_data_dir()?))
}

/// `%APPDATA%\Selachi\state.db` (parent directory created, file not).
///
/// A separate file from `selachi.db` (owned by `agents_svc`): each crate keeps
/// its own `PRAGMA user_version` migration counter, writer and retention policy,
/// so neither can break the other's schema or block its writes.
pub fn state_db_path() -> Result<PathBuf> {
    Ok(state_db_path_in(&app_data_dir()?))
}

pub fn config_path_in(dir: &Path) -> PathBuf {
    dir.join("config.toml")
}

pub fn state_db_path_in(dir: &Path) -> PathBuf {
    dir.join("state.db")
}

/// `%APPDATA%\Selachi\scheduled.json` (parent directory created, file not).
pub fn scheduled_path() -> Result<PathBuf> {
    Ok(scheduled_path_in(&app_data_dir()?))
}

pub fn scheduled_path_in(dir: &Path) -> PathBuf {
    dir.join("scheduled.json")
}

/// Folder with the global subagent profiles (`*.toml`) of a data dir: `<data dir>\agents`
/// (PLAN section 21.3). Not created here.
pub fn agent_profiles_dir_in(dir: &Path) -> PathBuf {
    dir.join("agents")
}

/// `%APPDATA%\Selachi\agents` (not created): the global subagent profiles.
pub fn agent_profiles_dir() -> Result<PathBuf> {
    Ok(agent_profiles_dir_in(&app_data_dir_path()?))
}

/// `<project>\.selachi\agents` (not created): the profiles that travel with a project and override
/// the global ones by name.
pub fn project_agent_profiles_dir(project_root: &Path) -> PathBuf {
    project_root.join(".selachi").join("agents")
}

/// Folder with the global agent teams (`*.toml`) of a data dir: `<data dir>/teams` (ola 11). Their
/// roles live in `<data dir>/teams/roles`. Not created here.
pub fn teams_dir_in(dir: &Path) -> PathBuf {
    dir.join("teams")
}

/// The global agent teams, `<app data>/Selachi/teams` (not created).
pub fn teams_dir() -> Result<PathBuf> {
    Ok(teams_dir_in(&app_data_dir_path()?))
}

/// The teams that travel with a project, `<project>/.selachi/teams` (not created); they override the
/// global ones by name.
pub fn project_teams_dir(project_root: &Path) -> PathBuf {
    project_root.join(".selachi").join("teams")
}

/// Normalize a filesystem path into a comparison key: forward slashes, no
/// verbatim (`\\?\`) prefix, no trailing slash (except a bare root), lowercase
/// (Windows paths are case-insensitive).
pub fn normalize_key(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    s.to_lowercase()
}

/// Display form of a path: no verbatim prefix, no trailing separator, original
/// case preserved.
pub fn clean_display(path: &str) -> String {
    let mut s = path.trim().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    while s.len() > 1
        && (s.ends_with('\\') || s.ends_with('/'))
        && !s.ends_with(":\\")
        && !s.ends_with(":/")
    {
        s.pop();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!(normalize_key(r"C:\Users\Me\Proj\"), "c:/users/me/proj");
        assert_eq!(normalize_key(r"\\?\C:\Foo"), "c:/foo");
        assert_eq!(normalize_key(r"C:\"), "c:/");
        assert_eq!(normalize_key("/home/a/"), "/home/a");
    }

    #[test]
    fn display() {
        assert_eq!(clean_display(r"\\?\C:\Foo\"), r"C:\Foo");
        assert_eq!(clean_display(r"C:\"), r"C:\");
    }

    #[test]
    fn profile_dirs() {
        let d = Path::new(r"C:\data");
        assert_eq!(agent_profiles_dir_in(d), d.join("agents"));
        assert!(
            project_agent_profiles_dir(Path::new(r"C:\p")).ends_with(".selachi/agents")
                || project_agent_profiles_dir(Path::new(r"C:\p")).ends_with(r".selachi\agents")
        );
    }

    #[test]
    fn test_builds_never_use_the_real_data_dir() {
        // Test builds have SELACHI_TEST implied (cfg!(test)); the env override is not mutated here
        // (tests run in parallel). With no override the folder must be the throwaway temp one, not
        // `%APPDATA%\Selachi`.
        if std::env::var_os(DATA_DIR_ENV).is_none() {
            let p = app_data_dir_path().unwrap();
            let temp = std::env::temp_dir();
            assert!(
                p.starts_with(&temp),
                "{p:?} must be under the temp dir, not the real data dir"
            );
            assert!(
                !p.ends_with("Selachi") || p.starts_with(&temp),
                "{p:?} looks like the real data dir"
            );
            let created = app_data_dir().unwrap();
            assert!(created.is_dir());
        }
    }
}
