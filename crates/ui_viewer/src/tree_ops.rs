//! Filesystem operations behind the file tree's "Nuevo", "Renombrar" and "Eliminar" actions.
//!
//! Everything here is plain Rust (no gpui), so the validation rules and the disk effects are
//! unit-tested against a temporary directory. The panel only runs these functions on the
//! background executor and refreshes the tree with the result, so a slow disk never blocks a
//! frame.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// Characters Windows forbids in a file or folder name. `/` and `\` are separators, so they are
/// never valid inside one name either.
pub const FORBIDDEN: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Validates one file or folder name and returns it trimmed, or the Spanish message the tree
/// shows inline under the row.
pub fn validate_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("El nombre no puede estar vacío".into());
    }
    if name.chars().any(|c| c == '\0' || FORBIDDEN.contains(&c)) {
        return Err("El nombre no puede contener / \\ : * ? \" < > |".into());
    }
    if name == "." || name == ".." {
        return Err("Nombre no válido".into());
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("El nombre no puede terminar en punto o espacio".into());
    }
    Ok(name.to_owned())
}

/// Splits a create path such as `sub/dir/a.txt` into validated names. Empty segments (`a//b`, a
/// leading or trailing `/`) are rejected.
pub fn validate_rel_path(rel: &str) -> Result<Vec<String>, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Err("El nombre no puede estar vacío".into());
    }
    let mut parts = Vec::new();
    for part in rel.split('/') {
        if part.is_empty() {
            return Err("Ruta no válida".into());
        }
        parts.push(validate_name(part)?);
    }
    Ok(parts)
}

fn join(base: &Path, parts: &[String]) -> PathBuf {
    parts.iter().fold(base.to_path_buf(), |path, name| path.join(name))
}

/// The absolute path a new entry would have, after checking that it does not exist yet and that
/// no intermediate folder is actually a file. Validation only: nothing is created.
pub fn new_path(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let parts = validate_rel_path(rel)?;
    let target = join(base, &parts);
    if target.exists() {
        return Err("Ya existe un archivo o carpeta con ese nombre".into());
    }
    for i in 1..parts.len() {
        let ancestor = join(base, &parts[..i]);
        if ancestor.exists() && !ancestor.is_dir() {
            return Err("Ya existe un archivo con ese nombre".into());
        }
    }
    Ok(target)
}

/// The target of renaming `from` to `new_name`, after checking that the name is valid, that the
/// source still exists and that nothing is clobbered. Renaming to the same name is allowed (the
/// caller treats it as a cancel).
pub fn validate_rename(from: &Path, new_name: &str) -> Result<PathBuf, String> {
    let name = validate_name(new_name)?;
    let Some(parent) = from.parent() else {
        return Err("No se puede renombrar esa ruta".into());
    };
    let target = parent.join(&name);
    if target == from {
        return Ok(target);
    }
    if !from.exists() {
        return Err("El archivo ya no existe".into());
    }
    if target.exists() {
        return Err("Ya existe un archivo o carpeta con ese nombre".into());
    }
    Ok(target)
}

fn invalid_input(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Creates an empty file at `base/rel` (`rel` may contain `/` so missing folders are created
/// first). Never overwrites: an existing target is an error.
pub fn create_file(base: &Path, rel: &str) -> io::Result<PathBuf> {
    let target = new_path(base, rel).map_err(invalid_input)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;
    Ok(target)
}

/// Creates the folder at `base/rel`, including any missing parents (`sub/dir`).
pub fn create_dir(base: &Path, rel: &str) -> io::Result<PathBuf> {
    let target = new_path(base, rel).map_err(invalid_input)?;
    fs::create_dir_all(&target)?;
    Ok(target)
}

/// Renames `from` to `new_name` inside its own folder without clobbering an existing entry.
pub fn rename(from: &Path, new_name: &str) -> io::Result<PathBuf> {
    let target = validate_rename(from, new_name).map_err(invalid_input)?;
    if target == from {
        return Ok(target);
    }
    fs::rename(from, &target)?;
    Ok(target)
}

/// Deletes `path`: a file, or a folder with everything inside it.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    }
}

/// Whether `path` is a folder with at least one entry (the tree always asks before removing one).
pub fn dir_has_entries(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "x").unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "x").unwrap();
        dir
    }

    #[test]
    fn names_are_trimmed_and_forbidden_characters_rejected() {
        assert_eq!(validate_name("  nota.txt  ").unwrap(), "nota.txt");
        assert!(validate_name("   ").is_err());
        for bad in [
            "a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", ".", "..", "final.",
        ] {
            assert!(validate_name(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn create_paths_allow_subfolders_but_never_escape_the_base() {
        assert_eq!(
            validate_rel_path("sub/dir/a.txt").unwrap(),
            ["sub", "dir", "a.txt"]
        );
        for bad in ["", "a//b", "/a", "a/", "../a", "a/./b"] {
            assert!(validate_rel_path(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn creating_a_file_builds_the_missing_subfolders() {
        let p = project();
        let created = create_file(p.path(), "nuevo/sub/a.txt").unwrap();
        assert_eq!(created, p.path().join("nuevo/sub/a.txt"));
        assert!(created.is_file());
        assert_eq!(std::fs::read_to_string(&created).unwrap(), "");
    }

    #[test]
    fn creating_a_folder_builds_nested_directories() {
        let p = project();
        let created = create_dir(p.path(), "a/b/c").unwrap();
        assert_eq!(created, p.path().join("a/b/c"));
        assert!(created.is_dir());
    }

    #[test]
    fn nothing_is_overwritten() {
        let p = project();
        assert!(create_file(p.path(), "README.md").is_err());
        assert!(create_dir(p.path(), "src").is_err());
        let error = create_file(p.path(), "src/main.rs/x.txt").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn rename_moves_the_entry_and_refuses_to_clobber() {
        let p = project();
        let from = p.path().join("README.md");
        let to = rename(&from, "LEEME.md").unwrap();
        assert_eq!(to, p.path().join("LEEME.md"));
        assert!(to.is_file());
        assert!(!from.exists());

        // The old name is free again; the current one is taken.
        assert!(rename(&to, "README.md").unwrap().is_file());
        let error = rename(&p.path().join("README.md"), "src/main.rs").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(p.path().join("src/main.rs").exists());

        // Renaming to the same name is a no-op.
        assert_eq!(
            rename(&p.path().join("README.md"), "README.md").unwrap(),
            p.path().join("README.md")
        );

        let missing = rename(&p.path().join("nope.txt"), "otro.txt").unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn remove_deletes_files_and_folder_trees() {
        let p = project();
        remove(&p.path().join("README.md")).unwrap();
        assert!(!p.path().join("README.md").exists());
        assert!(dir_has_entries(&p.path().join("src")));
        remove(&p.path().join("src")).unwrap();
        assert!(!p.path().join("src").exists());
        let missing = remove(&p.path().join("src")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn empty_folders_are_reported_as_empty() {
        let p = project();
        std::fs::create_dir_all(p.path().join("vacia")).unwrap();
        assert!(!dir_has_entries(&p.path().join("vacia")));
        assert!(dir_has_entries(p.path()));
        assert!(!dir_has_entries(&p.path().join("no-existe")));
    }
}
