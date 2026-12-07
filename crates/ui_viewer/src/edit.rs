//! Light editing of text files (PLAN section 13 no longer says "ver, no editar" for small texts).
//!
//! The pure half of the editor: the document model that keeps the original text, the line ending
//! and the BOM so a save writes the file back the way it was, the on-disk stamp used to notice
//! that the file changed while it was open, and the atomic write (temp file in the same directory
//! + rename). The view half lives in [`crate::viewer`] on top of the kit's `TextArea`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Largest file the viewer edits in place (bigger texts still open read-only).
pub const MAX_EDIT_BYTES: u64 = 1024 * 1024;

/// Line ending a file was saved with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    /// The line ending of `raw`: CRLF when the first break is `\r\n`, LF otherwise (a file with
    /// no breaks keeps LF).
    pub fn detect(raw: &[u8]) -> Self {
        match raw.iter().position(|b| *b == b'\n') {
            Some(i) if i > 0 && raw[i - 1] == b'\r' => Self::Crlf,
            _ => Self::Lf,
        }
    }
}

/// UTF-8 byte-order mark.
pub const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Whether `raw` starts with a UTF-8 BOM.
pub fn has_bom(raw: &[u8]) -> bool {
    raw.starts_with(&BOM)
}

/// Converts every line break to `\n` (the text area works in LF).
pub fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The editable document: the text as opened (normalized to LF), its line ending and BOM.
///
/// The view feeds it every change of the text area, so `is_dirty` and the bytes to write are
/// always derived from the same source.
#[derive(Clone, Debug)]
pub struct EditDoc {
    original: String,
    text: String,
    eol: LineEnding,
    bom: bool,
}

impl EditDoc {
    /// Builds the model from the file's raw bytes (line ending and BOM) and its decoded text.
    /// `text` may still carry the BOM or CRLF: both are normalized away here.
    pub fn new(raw: &[u8], text: &str) -> Self {
        let text = normalize(text.strip_prefix('\u{feff}').unwrap_or(text));
        Self {
            original: text.clone(),
            text,
            eol: LineEnding::detect(raw),
            bom: has_bom(raw),
        }
    }

    /// The text in the text area (LF breaks).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the current text (the text area emitted `Changed`).
    pub fn set_text(&mut self, text: &str) {
        self.text = normalize(text);
    }

    /// The file differs from what was opened.
    pub fn is_dirty(&self) -> bool {
        self.text != self.original
    }

    /// The bytes to write: the current text with the original line ending and BOM.
    pub fn to_bytes(&self) -> Vec<u8> {
        let body = match self.eol {
            LineEnding::Lf => self.text.as_str().to_owned(),
            LineEnding::Crlf => self.text.replace('\n', "\r\n"),
        };
        let mut out = Vec::with_capacity(body.len() + if self.bom { BOM.len() } else { 0 });
        if self.bom {
            out.extend_from_slice(&BOM);
        }
        out.extend_from_slice(body.as_bytes());
        out
    }
}

/// What the file looked like when it was opened: length and modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

impl DiskStamp {
    /// Reads the current stamp of `path`.
    pub fn capture(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    /// The file changed on disk since `self` was captured (length, or mtime when both are known).
    pub fn changed_since(&self, other: &Self) -> bool {
        if self.len != other.len {
            return true;
        }
        match (self.modified, other.modified) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        }
    }
}

/// The range that `Shift+Tab` removes: the leading tab or up to four spaces of the caret's line.
/// Empty when the line starts with something else (or with fewer than one space).
pub fn outdent_range(text: &str, caret: usize) -> std::ops::Range<usize> {
    let at = caret.min(text.len());
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let rest = &text[start..];
    let mut n = 0;
    if rest.starts_with('\t') {
        n = 1;
    } else {
        while n < 4 && rest.as_bytes().get(n) == Some(&b' ') {
            n += 1;
        }
    }
    start..start + n
}

/// Counter for the temp file names (two saves in the same nanosecond still differ).
static TMP: AtomicU64 = AtomicU64::new(0);

fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let n = TMP.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".{name}.selachi-{}-{nanos}-{n}.tmp", std::process::id()))
}

/// Writes `bytes` to `path` atomically: a temp file in the same directory, then a rename over the
/// target. On Windows `rename` refuses to replace an existing file, so the old one is moved aside
/// first and restored if the switch fails.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_path(path);
    let result = write_tmp(&tmp, bytes).and_then(|()| replace(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_tmp(tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn replace(tmp: &Path, path: &Path) -> io::Result<()> {
    match fs::rename(tmp, path) {
        Ok(()) => Ok(()),
        Err(first) if cfg!(windows) => {
            // Move the old file aside so a failed switch can put it back.
            let backup = tmp.with_extension("bak");
            match fs::rename(path, &backup) {
                Ok(()) => match fs::rename(tmp, path) {
                    Ok(()) => {
                        let _ = fs::remove_file(&backup);
                        Ok(())
                    }
                    Err(e) => {
                        let _ = fs::rename(&backup, path);
                        Err(e)
                    }
                },
                Err(_) => Err(first),
            }
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_and_lf_roundtrip() {
        let crlf = EditDoc::new(b"a\r\nb\r\n", "a\r\nb\r\n");
        assert_eq!(crlf.eol, LineEnding::Crlf);
        assert_eq!(crlf.text(), "a\nb\n");
        assert!(!crlf.is_dirty());
        assert_eq!(crlf.to_bytes(), b"a\r\nb\r\n");

        let lf = EditDoc::new(b"a\nb", "a\nb");
        assert_eq!(lf.eol, LineEnding::Lf);
        assert_eq!(lf.to_bytes(), b"a\nb");
        assert_eq!(LineEnding::detect(b""), LineEnding::Lf);
    }

    #[test]
    fn bom_is_stripped_from_the_text_and_written_back() {
        let raw = [&BOM[..], b"a\r\nb"].concat();
        let doc = EditDoc::new(&raw, "\u{feff}a\r\nb");
        assert!(doc.bom);
        assert_eq!(doc.text(), "a\nb");
        assert_eq!(doc.to_bytes(), raw);
    }

    #[test]
    fn dirty_tracks_the_edits_and_line_endings_are_kept() {
        let mut doc = EditDoc::new(b"x\r\ny\r\n", "x\r\ny\r\n");
        assert!(!doc.is_dirty());
        doc.set_text("x\r\nz\r\n");
        assert!(doc.is_dirty());
        assert_eq!(doc.text(), "x\nz\n");
        assert_eq!(doc.to_bytes(), b"x\r\nz\r\n");
        doc.set_text("x\ny\n");
        assert!(!doc.is_dirty());
    }

    #[test]
    fn disk_stamp_sees_a_size_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.env");
        fs::write(&path, "A=1\n").unwrap();
        let before = DiskStamp::capture(&path).unwrap();
        assert!(!before.changed_since(&DiskStamp::capture(&path).unwrap()));
        fs::write(&path, "A=12\n").unwrap();
        assert!(before.changed_since(&DiskStamp::capture(&path).unwrap()));
    }

    #[test]
    fn atomic_write_replaces_the_file_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.toml");
        fs::write(&path, "old\n").unwrap();
        write_atomic(&path, b"new\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new\n");
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("selachi"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn atomic_write_creates_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.txt");
        write_atomic(&path, b"hello").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"hello");
    }

    #[test]
    fn outdent_removes_a_tab_or_up_to_four_spaces() {
        assert_eq!(outdent_range("\tabc", 3), 0..1);
        assert_eq!(outdent_range("    abc", 6), 0..4);
        assert_eq!(outdent_range("  abc", 4), 0..2);
        assert_eq!(outdent_range("abc", 2), 0..0);
        // The line of the caret, not the start of the text.
        assert_eq!(outdent_range("a\n    b", 7), 2..6);
        assert_eq!(outdent_range("a\nb", 3), 2..2);
    }
}
