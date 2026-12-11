//! Writing an import to the project: `<project>/http/<name>.http`, never overwriting. Pure file
//! logic (run on the background executor by the panel) so it is unit-tested without a window.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use http_core::{Imported, import_text, to_http};

/// Largest file the importer reads (HAR files from a browser can be big).
const MAX_IMPORT_BYTES: u64 = 32 * 1024 * 1024;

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

    #[test]
    fn errors_are_spanish_and_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let error = import_into(dir.path(), "hola").unwrap_err();
        assert!(error.contains("formato"));
        assert!(!dir.path().join("http").exists());
        assert!(import_file(dir.path(), &dir.path().join("nope.json")).is_err());
    }
}
