//! `.gitignore` entries: append a pattern for a file, folder or extension, and stop tracking a
//! path without deleting it from disk.
//!
//! Everything here works on the repository root's `.gitignore` (the one git reads from the top of
//! the work tree). The file is created when missing, the existing line ending is preserved and a
//! final newline is added before appending when the file did not have one.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::exec::{run_git, LOCAL_TIMEOUT};

/// What the user chose in "Añadir a .gitignore".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitignoreMode {
    /// `/relative/path`: that exact file.
    File,
    /// `/relative/folder/`: everything under that folder.
    Folder,
    /// `*.ext`: every file with that extension.
    Extension,
}

impl GitignoreMode {
    /// Spoken label for the UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "Este archivo",
            Self::Folder => "Esta carpeta",
            Self::Extension => "Todos los de esta extensión",
        }
    }
}

/// The pattern [`add`] writes for `path`.
pub fn pattern(repo_root: &Path, path: &Path, mode: GitignoreMode) -> Result<String> {
    let rel = relative_slashes(repo_root, path)?;
    let pattern = match mode {
        GitignoreMode::File => format!("/{rel}"),
        GitignoreMode::Folder => format!("/{}/", rel.trim_end_matches('/')),
        GitignoreMode::Extension => {
            let ext = Path::new(rel.as_str())
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| !e.is_empty())
                .ok_or_else(|| {
                    Error::InvalidArgument(format!(
                        "`{}` no tiene extensión que ignorar",
                        path.display()
                    ))
                })?;
            format!("*.{ext}")
        }
    };
    Ok(pattern)
}

/// Appends `pattern` to `<repo_root>/.gitignore`, creating the file when missing. Returns `true`
/// when a line was written and `false` when it was already there.
pub fn add(repo_root: &Path, path: &Path, mode: GitignoreMode) -> Result<bool> {
    let pattern = pattern(repo_root, path, mode)?;
    let file = repo_root.join(".gitignore");

    let existing = match fs::read(&file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if existing.lines().any(|line| line.trim() == pattern) {
        return Ok(false);
    }

    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out.push_str(&pattern);
    out.push_str(eol);
    fs::write(&file, out.as_bytes())?;
    Ok(true)
}

/// `git rm --cached -- <path>`: stops tracking a path but keeps it on disk. A folder is removed
/// recursively from the index (`-r`).
pub fn untrack(repo_root: &Path, path: &Path) -> Result<()> {
    let rel = relative_slashes(repo_root, path)?;
    let mut args: Vec<std::ffi::OsString> = ["rm", "--cached", "--quiet", "--"]
        .iter()
        .map(Into::into)
        .collect();
    if repo_root.join(&rel).is_dir() {
        args.insert(1, "-r".into());
    }
    args.push(rel.into());
    let raw = run_git(repo_root, &args, LOCAL_TIMEOUT)?;
    if raw.success() {
        Ok(())
    } else {
        Err(Error::Git {
            args: format!("rm --cached -- {}", path.display()),
            code: raw.code,
            stderr: raw.stderr_string(),
        })
    }
}

/// `git ls-files --error-unmatch -- <path>`: `true` when the path is in the index (tracked).
pub fn is_tracked(repo_root: &Path, path: &Path) -> Result<bool> {
    let rel = relative_slashes(repo_root, path)?;
    let args: Vec<std::ffi::OsString> = ["ls-files", "--error-unmatch", "--", rel.as_str()]
        .iter()
        .map(Into::into)
        .collect();
    let raw = run_git(repo_root, &args, LOCAL_TIMEOUT)?;
    match raw.code {
        Some(0) => Ok(true),
        Some(1) | Some(128) => Ok(false),
        _ => Err(Error::Git {
            args: format!("ls-files --error-unmatch -- {rel}"),
            code: raw.code,
            stderr: raw.stderr_string(),
        }),
    }
}

/// `git check-ignore -q -- <path>`: `true` when the path is ignored by git.
pub fn is_ignored(repo_root: &Path, path: &Path) -> Result<bool> {
    let rel = relative_slashes(repo_root, path)?;
    let args: Vec<std::ffi::OsString> = ["check-ignore", "-q", "--", rel.as_str()]
        .iter()
        .map(Into::into)
        .collect();
    let raw = run_git(repo_root, &args, LOCAL_TIMEOUT)?;
    match raw.code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Git {
            args: format!("check-ignore -q -- {rel}"),
            code: raw.code,
            stderr: raw.stderr_string(),
        }),
    }
}

/// `path` relative to `repo_root`, with `/` separators. Relative input is taken from the root.
fn relative_slashes(repo_root: &Path, path: &Path) -> Result<String> {
    let root = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo_root.join(path)
    };
    let abs = std::fs::canonicalize(&abs).unwrap_or(abs);
    let rel = abs.strip_prefix(&root).map_err(|_| {
        Error::InvalidArgument(format!(
            "`{}` no está dentro del repositorio `{}`",
            path.display(),
            repo_root.display()
        ))
    })?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    if rel.is_empty() {
        return Err(Error::InvalidArgument(
            "no se puede ignorar la raíz del repositorio".into(),
        ));
    }
    Ok(rel)
}

/// A relative path with `/` separators; used by the UI to name the pattern before running git.
pub fn display_relative(repo_root: &Path, path: &Path) -> Option<String> {
    relative_slashes(repo_root, path).ok()
}

/// The folder a row stands for: the folder itself, or the parent of a file.
pub fn folder_of(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        Some(path.to_path_buf())
    } else {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_use_slashes_and_extension() {
        let root = Path::new("C:/proj");
        let file = root.join("src").join("main.rs");
        assert_eq!(
            pattern(root, &file, GitignoreMode::File).unwrap(),
            "/src/main.rs"
        );
        assert_eq!(
            pattern(root, &root.join("target"), GitignoreMode::Folder).unwrap(),
            "/target/"
        );
        assert_eq!(
            pattern(root, &file, GitignoreMode::Extension).unwrap(),
            "*.rs"
        );
        assert!(pattern(root, &root.join("Makefile"), GitignoreMode::Extension).is_err());
    }

    #[test]
    fn folder_of_files_and_dirs() {
        assert_eq!(
            folder_of(Path::new("C:/proj/src/main.rs")),
            Some(PathBuf::from("C:/proj/src"))
        );
    }
}
