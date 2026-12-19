//! Live SQL block validation (M4): one `validate_sql` per block text, on the background executor,
//! cached by the hash of the SQL. The Markdown renderer only reads the cache (no work per frame).

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::collections::hash_map::Entry;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use gpui::Context;
use viewer_svc::MdBlock;

use crate::chat_view::ChatView;
use crate::dronte::{SqlIssue, SqlStatus};
use crate::md::{ParsedMd, dronte_sql_block};

/// What the cache knows about one SQL block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlCheck {
    /// A `validate_sql` request is in flight.
    Pending,
    /// Dronte could not answer (absent, timeout, error): no dot.
    Unknown,
    /// Answer of Dronte.
    Ready(SqlStatus, Vec<SqlIssue>),
}

static CACHE: OnceLock<Mutex<HashMap<u64, SqlCheck>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<u64, SqlCheck>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Hash of the SQL text used as cache key.
pub fn sql_hash(sql: &str) -> u64 {
    let mut h = DefaultHasher::new();
    sql.hash(&mut h);
    h.finish()
}

/// Cached state of `sql`, if any (read during render, cheap).
pub fn cached_sql(sql: &str) -> Option<SqlCheck> {
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&sql_hash(sql))
        .cloned()
}

#[cfg(test)]
pub fn forget_sql(sql: &str) {
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&sql_hash(sql));
}

/// Every SQL code block of a parsed message, in document order, as `(hash, text)`. Quotes and list
/// items are walked too.
pub fn visible_sql_blocks(parsed: &ParsedMd) -> Vec<(u64, String)> {
    fn walk(blocks: &[MdBlock], out: &mut Vec<(u64, String)>) {
        for block in blocks {
            match block {
                MdBlock::CodeBlock { lang, text } if dronte_sql_block(lang.as_deref()) => {
                    let sql = text.trim_end_matches('\n').to_string();
                    out.push((sql_hash(&sql), sql));
                }
                MdBlock::Quote(inner) => walk(inner, out),
                MdBlock::List { items, .. } => {
                    for item in items {
                        walk(&item.blocks, out);
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&parsed.blocks, &mut out);
    out
}

impl ChatView {
    /// Called only while a `RowKind::Text` row is being painted (so its blocks are visible): asks
    /// Dronte to validate each SQL block not in the cache yet, once, off the UI thread.
    pub(crate) fn ensure_sql_validations(&mut self, parsed: &ParsedMd, cx: &mut Context<Self>) {
        if !crate::dronte::present(cx) {
            return;
        }
        let Some(client) = crate::dronte::client(cx) else {
            return;
        };
        for (hash, sql) in visible_sql_blocks(parsed) {
            let inserted = {
                let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
                match map.entry(hash) {
                    Entry::Occupied(_) => false,
                    Entry::Vacant(slot) => {
                        slot.insert(SqlCheck::Pending);
                        true
                    }
                }
            };
            if !inserted {
                continue;
            }
            let client = client.clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { client.validate_sql(&sql, None) })
                    .await;
                let check = match result {
                    Ok((status, issues)) => SqlCheck::Ready(status, issues),
                    Err(_) => SqlCheck::Unknown,
                };
                cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(hash, check);
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
    }
}

/// One-line tooltip for a validation result (`None` for `Unknown`).
pub fn validation_tip(status: SqlStatus, issues: &[SqlIssue]) -> Option<String> {
    match status {
        SqlStatus::Unknown => None,
        SqlStatus::Ok => Some("SQL válido según la caché de Dronte".to_string()),
        SqlStatus::Warning | SqlStatus::Error => {
            let head = if status == SqlStatus::Warning {
                "Aviso de Dronte"
            } else {
                "Error de Dronte"
            };
            if issues.is_empty() {
                Some(head.to_string())
            } else {
                let lines: Vec<String> = issues
                    .iter()
                    .map(|issue| {
                        match issue.suggestion.as_deref().filter(|s| !s.trim().is_empty()) {
                            Some(s) => format!("· {} (sugerencia: {s})", issue.message),
                            None => format!("· {}", issue.message),
                        }
                    })
                    .collect();
                Some(format!("{head}\n{}", lines.join("\n")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_stable_and_tools_summarize_issues() {
        assert_eq!(sql_hash("SELECT 1"), sql_hash("SELECT 1"));
        assert_ne!(sql_hash("SELECT 1"), sql_hash("SELECT 2"));
        let issues = vec![SqlIssue {
            message: "columna desconocida".into(),
            suggestion: Some("nombre".into()),
        }];
        let tip = validation_tip(SqlStatus::Warning, &issues).unwrap();
        assert!(tip.contains("columna desconocida"));
        assert!(tip.contains("sugerencia: nombre"));
        assert!(validation_tip(SqlStatus::Ok, &[]).is_some());
        assert!(
            validation_tip(SqlStatus::Error, &issues)
                .unwrap()
                .contains("Error")
        );
        assert!(validation_tip(SqlStatus::Unknown, &issues).is_none());
    }
}
