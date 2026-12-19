//! Mini table of a Dronte result (M4): parsing of `<data>/dronte/attachments/*.md`, TSV copy and
//! the compact sortable table painted inside a chat message. All the heavy work (reading,
//! parsing, sorting, TSV) happens when the row is built or when a button is clicked, never per
//! frame; at most [`MAX_VISIBLE_ROWS`] rows are painted.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// Rows painted at most in one mini table.
pub const MAX_VISIBLE_ROWS: usize = 50;

#[cfg(test)]
pub(crate) static PARSE_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static SORT_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// A parsed Dronte attachment or a `mention_rows` answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DronteTable {
    pub path: Option<PathBuf>,
    pub query: String,
    pub engine: Option<String>,
    pub environment: Option<String>,
    pub note: Option<String>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

/// Sort/order of one mini table kept by the chat view across frames.
#[derive(Clone, Debug, Default)]
pub struct TableState {
    /// `(column, ascending)` of the last clicked header.
    pub sort: Option<(usize, bool)>,
    /// Row indices in display order (`None`/empty = natural order).
    pub order: Vec<usize>,
}

impl TableState {
    /// Order after clicking `column`: same column flips direction, a new column starts ascending.
    pub fn toggle(&mut self, table: &DronteTable, column: usize) {
        if column >= table.columns.len() {
            return;
        }
        let ascending = match self.sort {
            Some((c, asc)) if c == column => !asc,
            _ => true,
        };
        self.sort = Some((column, ascending));
        self.order = table.sorted_indices(column, ascending);
    }
}

impl DronteTable {
    /// Parses a Dronte attachment `.md` when `path` lives under `.../dronte/attachments/`.
    pub fn from_attachment(path: &Path) -> Option<Self> {
        if !is_dronte_attachment_path(path) {
            return None;
        }
        let text = std::fs::read_to_string(path).ok()?;
        #[cfg(test)]
        PARSE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut table = parse_dronte_markdown(&text)?;
        table.path = Some(path.to_path_buf());
        Some(table)
    }

    /// Rows `mention_rows` returned for a card, with its columns; `path` is `None`.
    pub fn from_card(card: &crate::dronte::MentionCard) -> Option<Self> {
        if card.rows.is_empty() && card.columns.is_empty() {
            return None;
        }
        Some(Self {
            path: None,
            query: String::new(),
            engine: None,
            environment: None,
            note: card.subtitle.clone(),
            columns: card.columns.clone(),
            rows: card.rows.clone(),
        })
    }

    /// Stable tag for debug selectors: the attachment file stem, or `card`.
    pub fn tag(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "card".to_string())
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    }

    /// Text of one cell (`NULL` for SQL NULL).
    pub fn cell_text(&self, row: usize, column: usize) -> &str {
        match self
            .rows
            .get(row)
            .and_then(|r| r.get(column))
            .and_then(|c| c.as_deref())
        {
            Some(text) => text,
            None if self.is_null(row, column) => "NULL",
            None => "",
        }
    }

    /// Whether `(row, column)` is SQL NULL (missing cells count as NULL too).
    pub fn is_null(&self, row: usize, column: usize) -> bool {
        self.rows
            .get(row)
            .and_then(|r| r.get(column))
            .is_none_or(Option::is_none)
    }

    /// TSV of every row (header included). Fields with tabs, newlines or quotes are quoted and
    /// `NULL` is the word `NULL`, like Dronte's grid copy.
    pub fn tsv(&self) -> String {
        let mut out = String::new();
        out.push_str(
            &self
                .columns
                .iter()
                .map(|c| tsv_field(c))
                .collect::<Vec<_>>()
                .join("\t"),
        );
        for (r, _row) in self.rows.iter().enumerate() {
            out.push('\n');
            let cells: Vec<String> = (0..self.columns.len())
                .map(|c| tsv_field(self.cell_text(r, c)))
                .collect();
            out.push_str(&cells.join("\t"));
        }
        out
    }

    /// Row indices sorted by `column` (NULLs last in both directions; ties keep original order).
    pub fn sorted_indices(&self, column: usize, ascending: bool) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        order.sort_by(|&a, &b| {
            let na = self.is_null(a, column);
            let nb = self.is_null(b, column);
            match (na, nb) {
                (true, true) => a.cmp(&b),
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => {
                    let ta = self.cell_text(a, column).to_lowercase();
                    let tb = self.cell_text(b, column).to_lowercase();
                    let ord = match (ta.parse::<f64>(), tb.parse::<f64>()) {
                        (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
                        _ => ta.cmp(&tb),
                    };
                    let ord = if ascending { ord } else { ord.reverse() };
                    ord.then(a.cmp(&b))
                }
            }
        });
        order
    }

    /// Stable hash of the table content (row cache keys / tests).
    pub fn content_hash(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.columns.hash(&mut h);
        self.rows.hash(&mut h);
        h.finish()
    }
}

fn tsv_field(text: &str) -> String {
    if text.contains(['\t', '\n', '\r', '"']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// True for the `.md` files Dronte writes under `<data>/dronte/attachments/`.
pub fn is_dronte_attachment_path(path: &Path) -> bool {
    let is_md = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"));
    if !is_md {
        return false;
    }
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    parts
        .windows(2)
        .any(|w| w[0] == "dronte" && w[1] == "attachments")
}

/// Parses the Markdown written by `attachment_markdown` (`# Resultado de Dronte`, query fence,
/// note and result table). Returns `None` when no result table is present.
pub fn parse_dronte_markdown(text: &str) -> Option<DronteTable> {
    let mut engine = None;
    let mut environment = None;
    let mut query = String::new();
    let mut note = None;
    let mut table_lines: Vec<String> = Vec::new();
    let mut section = "";
    let mut in_sql = false;
    let mut in_note = false;
    let mut in_result = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if in_sql {
            if trimmed == "```" {
                in_sql = false;
            } else {
                if !query.is_empty() {
                    query.push('\n');
                }
                query.push_str(line);
            }
            continue;
        }
        if trimmed.starts_with("## ") {
            section = trimmed;
            in_note = section.starts_with("## Nota");
            in_result = section.starts_with("## Resultado");
            continue;
        }
        if trimmed == "```sql" && section.starts_with("## Consulta") {
            in_sql = true;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- **Motor:**") {
            engine = Some(rest.trim().to_string());
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- **Entorno:**") {
            environment = Some(rest.trim().to_string());
            continue;
        }
        if in_note {
            if !trimmed.is_empty() {
                let n = note.get_or_insert_with(String::new);
                if !n.is_empty() {
                    n.push('\n');
                }
                n.push_str(trimmed);
            }
            continue;
        }
        if in_result && trimmed.starts_with('|') {
            table_lines.push(trimmed.to_string());
        }
    }
    if table_lines.is_empty() {
        return None;
    }
    let parsed: Vec<Vec<String>> = table_lines.iter().map(|l| split_md_row(l)).collect();
    let columns = parsed.first()?.clone();
    let mut rows = Vec::new();
    for (i, cells) in parsed.into_iter().enumerate().skip(1) {
        if i == 1 && is_separator_row(&cells) {
            continue;
        }
        let row: Vec<Option<String>> = (0..columns.len())
            .map(|c| match cells.get(c).map(String::as_str) {
                None | Some("NULL") => None,
                Some(text) => Some(unescape_cell(text)),
            })
            .collect();
        rows.push(row);
    }
    Some(DronteTable {
        path: None,
        query: query.trim_end().to_string(),
        engine,
        environment,
        note,
        columns,
        rows,
    })
}

fn is_separator_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':'))
}

fn split_md_row(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '|' => {
                cells.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn unescape_cell(text: &str) -> String {
    text.replace("<br>", "\n")
}

#[cfg(test)]
#[path = "dronte_table_tests.rs"]
mod tests;
