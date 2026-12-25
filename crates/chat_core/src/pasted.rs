//! Long text pastes. The composer keeps a very long paste as a temporary `.txt` attachment (a
//! chip) instead of filling the field; the prompt then carries the text itself, not its path, so
//! the agent gets it verbatim without having to read a file.

use std::path::Path;

/// Folder (under the system temp dir) where the composer saves pasted images and texts.
pub const PASTE_DIR: &str = "selachi-paste";

/// File name prefix of a pasted text (`pasted-text-<ts>-<seq>.txt`).
pub const PASTED_TEXT_PREFIX: &str = "pasted-text-";

/// Marker after [`PASTED_TEXT_PREFIX`] of the structure of a Dronte mention that was too long to
/// sit inside the message (`pasted-text-dronte-<token>-<ts>-<seq>.txt`).
pub const DRONTE_MARK: &str = "dronte-";

/// The `@token` of a Dronte mention attachment (for its chip), or `None` for other files.
pub fn dronte_token(path: &Path) -> Option<String> {
    if !is_pasted_text(path) {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let rest = name
        .strip_prefix(PASTED_TEXT_PREFIX)?
        .strip_prefix(DRONTE_MARK)?
        .strip_suffix(".txt")?;
    // `<token>-<ts>-<seq>`: the token itself may contain `-`.
    let mut parts = rest.rsplitn(3, '-');
    let _seq = parts.next()?;
    let _ts = parts.next()?;
    let token = parts.next().filter(|t| !t.is_empty())?;
    Some(format!("@{token}"))
}

/// File-name safe form of a mention token (`@query:clientes activos` → `query_clientes_activos`).
pub fn dronte_slug(token: &str) -> String {
    let slug: String = token
        .trim_start_matches('@')
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    if slug.is_empty() { "dronte".to_string() } else { slug }
}

/// Pasted texts larger than this stay as a path in the prompt (the agent reads the file).
pub const MAX_INLINE_BYTES: u64 = 512 * 1024;

/// Whether `path` is a text the composer saved from a long paste.
pub fn is_pasted_text(path: &Path) -> bool {
    let name_ok = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(PASTED_TEXT_PREFIX) && n.ends_with(".txt"));
    let dir_ok = path
        .parent()
        .and_then(|d| d.file_name())
        .is_some_and(|d| d == PASTE_DIR);
    name_ok && dir_ok
}

/// The content of a pasted text to inline in the prompt, or `None` when it is not one, is
/// missing or is too large.
pub fn read_inline(path: &Path) -> Option<String> {
    if !is_pasted_text(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_INLINE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// The block the prompt carries for one pasted text.
pub fn inline_block(text: &str) -> String {
    let body = text.trim_end_matches(['\r', '\n']);
    let lines = body.lines().count().max(1);
    format!("<texto_pegado lineas=\"{lines}\">\n{body}\n</texto_pegado>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn only_composer_pastes_count_as_pasted_text() {
        let tmp = std::env::temp_dir().join(PASTE_DIR);
        assert!(is_pasted_text(&tmp.join("pasted-text-1-2.txt")));
        assert!(!is_pasted_text(&tmp.join("pasted-image-1-2.png")));
        assert!(!is_pasted_text(&PathBuf::from(
            "C:/proj/pasted-text-1-2.txt"
        )));
        assert!(!is_pasted_text(&tmp.join("notes.txt")));
    }

    #[test]
    fn dronte_attachments_name_their_token() {
        let tmp = std::env::temp_dir().join(PASTE_DIR);
        let slug = dronte_slug("@query:clientes activos");
        assert_eq!(slug, "query_clientes_activos");
        let path = tmp.join(format!("{PASTED_TEXT_PREFIX}{DRONTE_MARK}{slug}-17-3.txt"));
        assert!(is_pasted_text(&path));
        assert_eq!(dronte_token(&path).as_deref(), Some("@query_clientes_activos"));
        let path = tmp.join(format!("{PASTED_TEXT_PREFIX}{DRONTE_MARK}clientes-17-3.txt"));
        assert_eq!(dronte_token(&path).as_deref(), Some("@clientes"));
        assert_eq!(dronte_token(&tmp.join("pasted-text-17-3.txt")), None);
    }

    #[test]
    fn the_inline_block_keeps_the_text_verbatim() {
        let text = "uno\r\ndos\r\n\r\ntres\r\n";
        assert_eq!(
            inline_block(text),
            "<texto_pegado lineas=\"4\">\nuno\r\ndos\r\n\r\ntres\n</texto_pegado>"
        );
    }
}
