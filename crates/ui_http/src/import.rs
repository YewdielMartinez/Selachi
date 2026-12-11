//! Writing an import to the project: `<project>/http/<name>.http`, never overwriting. Pure file
//! logic (run on the background executor by the panel) so it is unit-tested without a window.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use http_core::{Imported, import_text, to_http};

/// Largest file the importer reads (HAR files from a browser can be big).
const MAX_IMPORT_BYTES: u64 = 32 * 1024 * 1024;

/// Largest `.bru` file read.
const MAX_BRU_BYTES: u64 = 2 * 1024 * 1024;
/// `.bru` files read from one import, and how deep the folders go.
const MAX_BRU_FILES: usize = 2000;
const MAX_BRU_DEPTH: usize = 12;

/// What the panel shows after a successful import.
#[derive(Debug, Clone)]
pub struct ImportOutcome {
    pub path: PathBuf,
    pub requests: usize,
    pub variables: usize,
    pub format: &'static str,
}

impl ImportOutcome {
    /// The status line, e.g. `Importadas 12 peticiones (colección de Postman) en http/api.http.`
    pub fn message(&self, root: &Path) -> String {
        let shown = self
            .path
            .strip_prefix(root)
            .unwrap_or(&self.path)
            .to_string_lossy()
            .replace('\\', "/");
        let what = match (self.requests, self.variables) {
            (0, vars) => format!("{vars} variables"),
            (1, _) => "1 petición".to_string(),
            (n, _) => format!("{n} peticiones"),
        };
        format!("Importadas {what} ({}) en {shown}.", self.format)
    }
}

/// A file-system safe base name: letters, digits, `-`, `_` and `.`; spaces become `-`.
pub fn sanitize_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else if (ch.is_whitespace() || matches!(ch, '.' | '/' | '\\' | ':'))
            && !out.ends_with('-')
        {
            out.push('-');
        }
    }
    let out = out
        .trim_matches(['-', '_'])
        .chars()
        .take(60)
        .collect::<String>();
    if out.is_empty() {
        "importado".to_string()
    } else {
        out
    }
}

/// Converts `text` and writes it under `root/http/`. The error is a Spanish message.
pub fn import_into(root: &Path, text: &str) -> Result<ImportOutcome, String> {
    let imported = import_text(text)?;
    write_import(root, &imported)
}

/// Reads `source` (size-capped) and imports it into `root`.
pub fn import_file(root: &Path, source: &Path) -> Result<ImportOutcome, String> {
    let meta = std::fs::metadata(source)
        .map_err(|error| format!("No se pudo abrir el archivo: {error}"))?;
    if meta.len() > MAX_IMPORT_BYTES {
        return Err("El archivo es demasiado grande para importarlo (máx. 32 MB).".to_string());
    }
    let bytes =
        std::fs::read(source).map_err(|error| format!("No se pudo leer el archivo: {error}"))?;
    let text =
        String::from_utf8(bytes).map_err(|_| "El archivo no es texto UTF-8 válido.".to_string())?;
    import_into(root, &text)
}

/// Imports what the file picker returned: one collection file, or Bruno (`.bru`) files and/or
/// folders (searched recursively; the folders inside become `Carpeta / Petición`).
pub fn import_paths(root: &Path, paths: &[PathBuf]) -> Result<ImportOutcome, String> {
    if let [single] = paths
        && single.is_file()
        && !is_bru(single)
    {
        return import_file(root, single);
    }
    let mut files: Vec<(String, String)> = Vec::new();
    let mut name = String::new();
    for path in paths {
        if path.is_dir() {
            if paths.len() == 1 {
                name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
            }
            collect_bru(path, path, 0, &mut files);
        } else if is_bru(path)
            && let Some(text) = read_small(path)
        {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            files.push((file_name, text));
        }
    }
    let imported = http_core::import_bruno(&name, &files)?;
    write_import(root, &imported)
}

fn is_bru(path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bru"))
}

fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_BRU_BYTES {
        return None;
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

/// `.bru` files under `dir`, with their path relative to `base` (`/` separated).
fn collect_bru(base: &Path, dir: &Path, depth: usize, out: &mut Vec<(String, String)>) {
    if depth > MAX_BRU_DEPTH || out.len() >= MAX_BRU_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            if !matches!(name.as_str(), ".git" | "node_modules" | "target") {
                collect_bru(base, &path, depth + 1, out);
            }
        } else if is_bru(&path)
            && let Some(text) = read_small(&path)
            && let Ok(relative) = path.strip_prefix(base)
        {
            out.push((relative.to_string_lossy().replace('\\', "/"), text));
        }
        if out.len() >= MAX_BRU_FILES {
            return;
        }
    }
}

fn write_import(root: &Path, imported: &Imported) -> Result<ImportOutcome, String> {
    let dir = root.join("http");
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("No se pudo crear la carpeta http/: {error}"))?;
    let base = sanitize_name(&imported.name);
    let text = to_http(&imported.file);
    for n in 1..=999u32 {
        let file_name = if n == 1 {
            format!("{base}.http")
        } else {
            format!("{base}-{n}.http")
        };
        let path = dir.join(file_name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(text.as_bytes())
                    .map_err(|error| format!("No se pudo escribir el archivo: {error}"))?;
                return Ok(ImportOutcome {
                    path,
                    requests: imported.file.requests.len(),
                    variables: imported.file.globals.len(),
                    format: imported.format.label(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("No se pudo escribir el archivo: {error}")),
        }
    }
    Err("Ya hay demasiados archivos importados con ese nombre.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitised() {
        assert_eq!(sanitize_name("Mi API / v2"), "Mi-API-v2");
        assert_eq!(sanitize_name("  "), "importado");
        assert_eq!(sanitize_name("../../etc"), "etc");
        assert_eq!(sanitize_name("api.test"), "api-test");
    }

    #[test]
    fn imports_never_overwrite_and_count_requests() {
        let dir = tempfile::tempdir().unwrap();
        let curl = "curl https://api.test/x";
        let first = import_into(dir.path(), curl).unwrap();
        let second = import_into(dir.path(), curl).unwrap();
        assert_eq!(first.path, dir.path().join("http").join("api-test.http"));
        assert!(second.path.to_string_lossy().ends_with("api-test-2.http"));
        assert_eq!(first.requests, 1);
        assert!(
            first
                .message(dir.path())
                .starts_with("Importadas 1 petición (comando curl)")
        );
        let text = std::fs::read_to_string(&second.path).unwrap();
        assert!(text.contains("GET https://api.test/x"));
    }

    fn bru(name: &str, seq: u32) -> String {
        format!(
            "meta {{\n  name: {name}\n  seq: {seq}\n}}\n\nget {{\n  url: https://api.test/{name}\n}}\n"
        )
    }

    #[test]
    fn a_bruno_folder_becomes_one_http_file_with_its_subfolders() {
        let project = tempfile::tempdir().unwrap();
        let collection = tempfile::tempdir().unwrap();
        let base = collection.path().join("Mi API");
        std::fs::create_dir_all(base.join("users")).unwrap();
        std::fs::create_dir_all(base.join("node_modules")).unwrap();
        std::fs::write(base.join("Ping.bru"), bru("Ping", 1)).unwrap();
        std::fs::write(base.join("users").join("List.bru"), bru("List", 1)).unwrap();
        std::fs::write(base.join("node_modules").join("Skip.bru"), bru("Skip", 1)).unwrap();
        std::fs::write(base.join("bruno.json"), "{}").unwrap();

        let outcome = import_paths(project.path(), &[base]).unwrap();
        assert_eq!(outcome.requests, 2);
        assert_eq!(outcome.format, "petición de Bruno");
        assert_eq!(outcome.path, project.path().join("http").join("Mi-API.http"));
        let text = std::fs::read_to_string(&outcome.path).unwrap();
        assert!(text.contains("# @name Ping"));
        assert!(text.contains("# @name users / List"));
        assert!(!text.contains("Skip"));
    }

    #[test]
    fn several_bru_files_import_together_and_other_files_alone() {
        let project = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let a = source.path().join("a.bru");
        let b = source.path().join("b.bru");
        std::fs::write(&a, bru("A", 1)).unwrap();
        std::fs::write(&b, bru("B", 2)).unwrap();
        let outcome = import_paths(project.path(), &[a.clone(), b]).unwrap();
        assert_eq!(outcome.requests, 2);

        let curl = source.path().join("req.txt");
        std::fs::write(&curl, "curl https://api.test/z").unwrap();
        let outcome = import_paths(project.path(), &[curl]).unwrap();
        assert_eq!(outcome.format, "comando curl");

        // A single .bru file is a Bruno import too, named after the request.
        let outcome = import_paths(project.path(), &[a]).unwrap();
        assert_eq!(outcome.requests, 1);
        assert!(import_paths(project.path(), &[source.path().join("nope.bru")]).is_err());
    }

    #[test]
    fn errors_are_spanish_and_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let error = import_into(dir.path(), "hola").unwrap_err();
        assert!(error.contains("formato"));
        assert!(!dir.path().join("http").exists());
        assert!(import_file(dir.path(), &dir.path().join("nope.json")).is_err());
    }
}
