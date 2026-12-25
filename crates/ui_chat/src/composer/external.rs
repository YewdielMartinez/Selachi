//! What another app of the ecosystem hands to the composer (`SendToComposer`): text for the draft
//! and attachments as chips. Nothing is sent from here, and everything is untrusted input.

use super::*;
use eco_link::Attachment;

/// Attachments taken from one request.
const MAX_EXTERNAL_FILES: usize = 20;
/// Longest attachment name kept, in characters.
const MAX_NAME_CHARS: usize = 100;

/// Normalized line ends and no control characters besides newline and tab.
fn clean_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// A file name that cannot leave its folder nor name a Windows device.
pub(crate) fn safe_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = last
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"|?*".contains(*c))
        .take(MAX_NAME_CHARS)
        .collect();
    let name = name.trim_matches(['.', ' ']);
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    if name.is_empty() {
        "adjunto".to_string()
    } else if device {
        format!("_{name}")
    } else {
        name.to_string()
    }
}

/// Text small enough to be inlined in the prompt, like a long paste.
fn inline_text(file: &Attachment) -> Option<&str> {
    let textual = file.mime.starts_with("text/")
        || matches!(
            file.mime.as_str(),
            "application/json" | "application/sql" | "application/xml"
        );
    if !textual || file.content.len() as u64 > chat_core::pasted::MAX_INLINE_BYTES {
        return None;
    }
    std::str::from_utf8(&file.content).ok()
}

/// Any other file keeps its name, in a folder of its own.
fn save_file(name: &str, content: &[u8]) -> std::io::Result<PathBuf> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = PASTE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir()
        .join(chat_core::pasted::PASTE_DIR)
        .join(format!("link-{ts}-{seq}"));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    std::fs::write(&path, content)?;
    Ok(path)
}

impl Composer {
    /// Adds `text` at the caret (a very long one as a pasted-text chip) and each attachment as a
    /// chip. Returns how many attachments (or the text) could not be saved. **Never sends.**
    pub fn receive_external(
        &mut self,
        text: &str,
        files: Vec<Attachment>,
        cx: &mut Context<Self>,
    ) -> usize {
        let mut failed = files.len().saturating_sub(MAX_EXTERNAL_FILES);
        let text = clean_text(text);
        if is_large_paste(&text) {
            match save_pasted_text(&text) {
                Ok(path) => {
                    self.pasted.insert(path.clone(), text.lines().count());
                    self.add_attachments([path], cx);
                }
                Err(e) => {
                    log::warn!("composer: failed to save received text: {e}");
                    failed += 1;
                }
            }
        } else {
            self.insert_draft_block(&text, cx);
        }
        for file in files.into_iter().take(MAX_EXTERNAL_FILES) {
            let name = safe_name(&file.name);
            let saved = match inline_text(&file) {
                Some(content) => save_pasted_text(content).inspect(|path| {
                    self.pasted.insert(path.clone(), content.lines().count());
                    self.external_names
                        .insert(path.clone(), name.clone().into());
                }),
                None => save_file(&name, &file.content),
            };
            match saved {
                Ok(path) => self.add_attachments([path], cx),
                Err(e) => {
                    log::warn!("composer: failed to save a received attachment: {e}");
                    failed += 1;
                }
            }
        }
        cx.notify();
        failed
    }

    /// The chip name of an attachment received as inline text.
    pub fn external_name(&self, path: &Path) -> Option<&str> {
        self.external_names.get(path).map(|s| s.as_ref())
    }
}
