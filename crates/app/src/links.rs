//! Ctrl+click paths in terminal output (PLAN section 13), and `http://` / `https://` URLs.
//!
//! While Ctrl or Shift is held and the pointer moves, the hovered row is scanned with
//! `viewer_svc::find_paths` and for URLs; the matches are cached by the row's content hash (plus
//! the working directory they were resolved against), and whether a path candidate exists on disk
//! is asked lazily with one `stat` the first time the pointer is over it. URLs need no disk check.
//! Nothing runs without a modifier, so the idle and the normal-typing cost is zero.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use term_core::CellView;
use viewer_svc::{PathMatch, Resolved};

/// Most rows kept in the cache (a screen is ~50; scrolling through history stays bounded).
const CACHE_ROWS: usize = 512;

/// A path under the pointer that exists on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkHit {
    /// Columns to underline, `start..end` (end exclusive).
    pub cols: Range<usize>,
    pub path: PathBuf,
    pub is_dir: bool,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

/// A URL under the pointer, opened in the default browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlHit {
    /// Columns to underline, `start..end` (end exclusive).
    pub cols: Range<usize>,
    pub url: String,
}

/// What the pointer is over: an existing path or a URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Path(LinkHit),
    Url(UrlHit),
}

impl Link {
    pub fn cols(&self) -> Range<usize> {
        match self {
            Self::Path(hit) => hit.cols.clone(),
            Self::Url(hit) => hit.cols.clone(),
        }
    }
}

struct RowMatch {
    cols: Range<usize>,
    found: PathMatch,
    /// `None` = not asked yet; `Some(None)` = does not exist.
    resolved: Option<Option<Resolved>>,
}

/// The candidates of one row: URLs (no disk check) and path candidates.
struct RowMatches {
    urls: Vec<UrlHit>,
    paths: Vec<RowMatch>,
}

impl RowMatches {
    fn scan(cells: &[CellView], cwd: &Path) -> Self {
        let row = RowText::of(cells);
        let urls = find_urls(&row.text)
            .into_iter()
            .map(|(bytes, url)| UrlHit {
                cols: row.cols(&bytes),
                url,
            })
            .collect();
        let paths = viewer_svc::find_paths(&row.text, cwd)
            .into_iter()
            .map(|m| RowMatch {
                cols: row.cols(&m.range),
                found: m,
                resolved: None,
            })
            .collect();
        Self { urls, paths }
    }
}

/// The text of a row and where each character sits.
struct RowText {
    text: String,
    /// `(byte offset, column)` of every character, in order.
    starts: Vec<(usize, usize)>,
    /// Column right after the last character.
    end_col: usize,
}

impl RowText {
    fn of(cells: &[CellView]) -> Self {
        let mut text = String::with_capacity(cells.len());
        let mut starts = Vec::with_capacity(cells.len());
        let mut end_col = 0;
        for (col, cell) in cells.iter().enumerate() {
            if cell.flags.wide_spacer {
                continue;
            }
            starts.push((text.len(), col));
            text.push(if cell.ch.is_control() { ' ' } else { cell.ch });
            end_col = col + if cell.flags.wide { 2 } else { 1 };
        }
        Self {
            text,
            starts,
            end_col,
        }
    }

    /// Column of the character that starts at (or first after) byte `b`.
    fn col_at(&self, b: usize) -> usize {
        let i = self.starts.partition_point(|(off, _)| *off < b);
        self.starts.get(i).map_or(self.end_col, |(_, c)| *c)
    }

    fn cols(&self, bytes: &Range<usize>) -> Range<usize> {
        self.col_at(bytes.start)..self.col_at(bytes.end)
    }
}

/// Per-row match cache of one terminal.
#[derive(Default)]
pub struct LinkCache {
    rows: HashMap<u64, RowMatches>,
}

impl LinkCache {
    /// The URL or the existing path under column `col` of a row whose cells are `cells`.
    pub fn hit(
        &mut self,
        row_hash: u64,
        cells: &[CellView],
        col: usize,
        cwd: &Path,
    ) -> Option<Link> {
        if self.rows.len() > CACHE_ROWS {
            self.rows.clear();
        }
        let key = row_hash ^ cwd_hash(cwd).rotate_left(17);
        let row = self
            .rows
            .entry(key)
            .or_insert_with(|| RowMatches::scan(cells, cwd));
        if let Some(url) = row.urls.iter().find(|u| u.cols.contains(&col)) {
            return Some(Link::Url(url.clone()));
        }
        let m = row.paths.iter_mut().find(|m| m.cols.contains(&col))?;
        let resolved = m
            .resolved
            .get_or_insert_with(|| m.found.resolve())
            .clone()?;
        Some(Link::Path(LinkHit {
            cols: m.cols.clone(),
            path: resolved.path,
            is_dir: resolved.is_dir,
            line: m.found.line,
            col: m.found.col,
        }))
    }
}

/// `http://` and `https://` URLs in `text`, as byte ranges with the trailing punctuation cut off
/// (`(see http://x.dev).` gives `http://x.dev`).
fn find_urls(text: &str) -> Vec<(Range<usize>, String)> {
    // ASCII lowercasing keeps every byte offset, so the ranges index `text` as well.
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(start) = ["https://", "http://"]
        .iter()
        .filter_map(|p| lower[from..].find(p).map(|i| from + i))
        .min()
    {
        let raw = lower[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
            .unwrap_or(lower.len() - start);
        from = start + raw;
        let url = trim_url(&text[start..start + raw]);
        let scheme = if lower[start..].starts_with("https://") {
            8
        } else {
            7
        };
        if url.len() > scheme {
            out.push((start..start + url.len(), url.to_string()));
        }
    }
    out
}

/// `url` without the punctuation that ends a sentence rather than the URL. A closing bracket is
/// cut only when it has no opening partner inside the URL.
fn trim_url(url: &str) -> &str {
    let mut s = url;
    while let Some(c) = s.chars().last() {
        let cut = match c {
            ')' => s.matches('(').count() < s.matches(')').count(),
            ']' => s.matches('[').count() < s.matches(']').count(),
            '}' => s.matches('{').count() < s.matches('}').count(),
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            _ => false,
        };
        if !cut {
            break;
        }
        s = &s[..s.len() - c.len_utf8()];
    }
    s
}

fn cwd_hash(p: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use term_core::{CellFlags, Rgb8};

    use super::*;

    fn cells(s: &str) -> Vec<CellView> {
        let mut out = Vec::new();
        for ch in s.chars() {
            let wide = ch as u32 > 0x2E80;
            out.push(CellView {
                ch,
                fg: Rgb8::default(),
                bg: Rgb8::default(),
                flags: CellFlags {
                    wide,
                    ..CellFlags::default()
                },
            });
            if wide {
                out.push(CellView {
                    ch: ' ',
                    fg: Rgb8::default(),
                    bg: Rgb8::default(),
                    flags: CellFlags {
                        wide_spacer: true,
                        ..CellFlags::default()
                    },
                });
            }
        }
        out
    }

    #[test]
    fn finds_an_existing_file_with_line_and_columns() {
        let dir = std::env::temp_dir().join(format!("selachi-links-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.rs"), "fn main() {}\n").unwrap();
        let line = "error: bad  main.rs:12:5  here";
        let row = cells(line);
        let mut cache = LinkCache::default();
        let start = line.find("main.rs").unwrap();
        let Some(Link::Path(hit)) = cache.hit(1, &row, start + 2, &dir) else {
            panic!("a path");
        };
        assert_eq!((hit.line, hit.col, hit.is_dir), (Some(12), Some(5), false));
        assert_eq!(hit.cols, start..start + "main.rs:12:5".len());
        assert_eq!(hit.path, dir.join("main.rs"));
        // Outside the match, and a path that does not exist, give nothing.
        assert!(cache.hit(1, &row, 2, &dir).is_none());
        let missing = cells("see nope.rs:3");
        assert!(cache.hit(2, &missing, 5, &dir).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn finds_urls_and_strips_trailing_punctuation() {
        let text =
            "  Local:   http://localhost:4330/, see (https://example.com/a_(b)). 'http://x.dev/p'.";
        let urls = find_urls(text);
        let got: Vec<&str> = urls.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(
            got,
            [
                "http://localhost:4330/",
                "https://example.com/a_(b)",
                "http://x.dev/p",
            ]
        );
        for (range, url) in &urls {
            assert_eq!(&text[range.clone()], url);
        }
        // A bare scheme is not a URL.
        assert!(find_urls("see http:// and https://.").is_empty());
    }

    #[test]
    fn a_url_under_the_pointer_is_found_without_the_disk() {
        let line = "  Local: http://localhost:4330  ";
        let row = cells(line);
        let mut cache = LinkCache::default();
        let start = line.find("http").unwrap();
        let Some(Link::Url(hit)) = cache.hit(3, &row, start + 4, Path::new(".")) else {
            panic!("a url");
        };
        assert_eq!(hit.url, "http://localhost:4330");
        assert_eq!(hit.cols, start..start + hit.url.len());
        assert!(cache.hit(3, &row, 1, Path::new(".")).is_none());
    }

    #[test]
    fn columns_account_for_wide_characters() {
        let row = cells("日本 a.toml");
        let rt = RowText::of(&row);
        // "日本" takes 4 columns, then a space: `a.toml` starts at column 5.
        let b = rt.text.find("a.toml").unwrap();
        assert_eq!(rt.col_at(b), 5);
        assert_eq!(rt.end_col, 11);
    }

    #[test]
    fn a_directory_is_reported_as_such() {
        let dir = std::env::temp_dir();
        let row = cells(&format!("cd {}", dir.display()));
        let mut cache = LinkCache::default();
        if let Some(Link::Path(hit)) = cache.hit(9, &row, 5, &dir) {
            assert!(hit.is_dir);
        }
    }
}
