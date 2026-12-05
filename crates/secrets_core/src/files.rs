//! Finding the `.env*` files of a folder and reading them safely.

use std::io;
use std::path::{Path, PathBuf};

/// Largest `.env` file read. Real ones are a few KB; anything bigger is not an env file.
pub const MAX_ENV_BYTES: u64 = 1024 * 1024;

/// Names of the `.env` files directly inside `dir`: `.env` first, then the rest sorted. Only
/// regular files named `.env` or `.env.<something>` count (`.envrc` does not).
pub fn env_file_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name == ".env" || name.starts_with(".env."))
        .collect();
    names.sort_by(|a, b| (a != ".env", a).cmp(&(b != ".env", b)));
    Ok(names)
}

/// Templates are meant to be committed: they document the variables and hold no values.
pub fn is_template(name: &str) -> bool {
    matches!(
        name.strip_prefix(".env."),
        Some("example" | "sample" | "template" | "dist")
    )
}

/// Reads an env file as UTF-8 (lossy), refusing files above [`MAX_ENV_BYTES`].
pub fn read_env(path: &Path) -> io::Result<String> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_ENV_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "archivo demasiado grande",
        ));
    }
    Ok(String::from_utf8_lossy(&std::fs::read(path)?).into_owned())
}

/// The variables a terminal of this project starts with: `.env`, then `.env.local` over it.
/// Missing files are skipped; a broken line is skipped too (see [`crate::env_file::parse`]).
pub fn project_vars(dir: &Path) -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = Vec::new();
    for name in [".env", ".env.local"] {
        let path: PathBuf = dir.join(name);
        let Ok(text) = read_env(&path) else { continue };
        for entry in crate::env_file::parse(&text).entries {
            match vars.iter_mut().find(|(k, _)| *k == entry.key) {
                Some(slot) => slot.1 = entry.value,
                None => vars.push((entry.key, entry.value)),
            }
        }
    }
    vars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_env_files_are_listed_and_dotenv_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".env.local", ".envrc", ".env", ".env.example", "env.txt"] {
            std::fs::write(dir.path().join(name), "A=1\n").unwrap();
        }
        std::fs::create_dir(dir.path().join(".env.d")).unwrap();
        assert_eq!(
            env_file_names(dir.path()).unwrap(),
            [".env", ".env.example", ".env.local"]
        );
    }

    #[test]
    fn templates_are_recognised() {
        assert!(is_template(".env.example"));
        assert!(is_template(".env.sample"));
        assert!(!is_template(".env.local"));
        assert!(!is_template(".env"));
    }

    #[test]
    fn project_vars_layer_local_over_base() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "A=base\nB=solo-base\n").unwrap();
        std::fs::write(dir.path().join(".env.local"), "A=local\nC=solo-local\n").unwrap();
        let vars = project_vars(dir.path());
        assert_eq!(
            vars,
            vec![
                ("A".to_string(), "local".to_string()),
                ("B".to_string(), "solo-base".to_string()),
                ("C".to_string(), "solo-local".to_string()),
            ]
        );
    }
}
