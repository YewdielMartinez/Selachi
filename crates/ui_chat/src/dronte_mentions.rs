//! Pure logic of Dronte `@` mentions in the composer: finding the inserted fichas in the text,
//! turning a mention card into compact Markdown for the agent and the rows-permission question.
//! No GPUI and no I/O here (requests live in the composer and run on the background executor).

use std::ops::Range;

use crate::dronte::{Mention, MentionCard, mention_status};

/// One inserted Dronte mention found in the message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionHit {
    /// Byte range of the whole `@...` token in the text.
    pub range: Range<usize>,
    /// The token as inserted (`@clientes`, `@query:clientes activos`, ...).
    pub token: String,
    pub mention: Mention,
}

fn starts_word(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '{' | '>' | '"' | '\''))
}

fn ends_word(text: &str, at: usize) -> bool {
    text[at..].chars().next().is_none_or(|c| {
        c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '}' | '.' | ':' | '?' | '!')
    })
}

/// Every occurrence of the known Dronte tokens (`token -> mention`) in `text`, in byte order.
/// Longer tokens win at the same position (`@clientes.nombre` before `@clientes`).
pub fn find_mentions(text: &str, fichas: &[(String, Mention)]) -> Vec<MentionHit> {
    let mut tokens: Vec<&(String, Mention)> = fichas
        .iter()
        .filter(|(token, _)| token.starts_with('@') && token.len() > 1)
        .collect();
    tokens.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        if ch != '@' || !starts_word(text, i) {
            i += ch.len_utf8();
            continue;
        }
        let mut matched = None;
        for (token, mention) in &tokens {
            let end = i + token.len();
            if text[i..].starts_with(token.as_str())
                && text.is_char_boundary(end)
                && ends_word(text, end)
            {
                matched = Some((end, (*token).clone(), (*mention).clone()));
                break;
            }
        }
        if let Some((end, token, mention)) = matched {
            out.push(MentionHit {
                range: i..end,
                token,
                mention,
            });
            i = end;
        } else {
            i += ch.len_utf8();
        }
    }
    out
}

/// Ranges of every known token in `text` (for the composer's chip highlight).
pub fn token_ranges(text: &str, tokens: &[String]) -> Vec<Range<usize>> {
    let dummy: Vec<(String, Mention)> = tokens
        .iter()
        .filter(|t| t.starts_with('@'))
        .cloned()
        .map(|t| (t, Mention::Result))
        .collect();
    find_mentions(text, &dummy)
        .into_iter()
        .map(|hit| hit.range)
        .collect()
}

/// Applies replacements (sorted, non-overlapping ranges) from right to left.
pub fn apply_replacements(text: &str, mut replacements: Vec<(Range<usize>, String)>) -> String {
    replacements.sort_by_key(|(r, _)| r.start);
    let mut out = text.to_string();
    for (range, value) in replacements.into_iter().rev() {
        if range.end <= out.len()
            && out.is_char_boundary(range.start)
            && out.is_char_boundary(range.end)
            && range.start <= range.end
        {
            out.replace_range(range, &value);
        }
    }
    out
}

fn escape_cell(cell: &str) -> String {
    cell.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

/// Compact Markdown table of `rows` under `columns` (`NULL` for SQL NULL).
pub fn rows_markdown(columns: &[String], rows: &[Vec<Option<String>>]) -> String {
    let width = columns
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    out.push('|');
    for i in 0..width {
        out.push(' ');
        out.push_str(&escape_cell(
            columns.get(i).map(String::as_str).unwrap_or(""),
        ));
        out.push_str(" |");
    }
    out.push('\n');
    out.push_str(&format!("|{}|\n", vec![" --- "; width].join("|")));
    for row in rows {
        out.push('|');
        for i in 0..width {
            let cell = match row.get(i).and_then(|c| c.as_deref()) {
                Some(text) => escape_cell(text),
                None => "NULL".to_string(),
            };
            out.push(' ');
            out.push_str(&cell);
            out.push_str(" |");
        }
        out.push('\n');
    }
    out.trim_end_matches('\n').to_string()
}

/// Compact Markdown structure of a mention card (never requests rows by itself). If the card
/// already carries `rows` (the answer to `mention_rows`) they are appended as a table.
pub fn structure_markdown(token: &str, card: &MentionCard) -> String {
    let mut out = String::new();
    let bare = token.strip_prefix('@').unwrap_or(token);
    out.push_str(&format!("**{token}**"));
    if !card.title.trim().is_empty() && !card.title.eq_ignore_ascii_case(bare) {
        out.push_str(&format!(" · {}", card.title.trim()));
    }
    if let Some(subtitle) = card
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str(&format!(" — {subtitle}"));
    }
    if let Some(detail) = card
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push('\n');
        out.push_str(detail);
    }
    if !card.columns.is_empty() {
        out.push_str(&format!("\nColumnas: {}", card.columns.join(", ")));
    }
    if let Some(status) = card.status.as_deref() {
        match status {
            mention_status::DENIED => out.push_str("\nEstado: denegado"),
            mention_status::NOT_FOUND => out.push_str("\nEstado: no encontrado"),
            mention_status::ROWS_REQUIRE_PERMISSION => {
                out.push_str("\nEstado: filas requieren permiso")
            }
            _ => {}
        }
    }
    if !card.rows.is_empty() {
        let table = rows_markdown(&card.columns, &card.rows);
        if !table.is_empty() {
            out.push('\n');
            out.push_str(&table);
        }
    }
    out
}

/// Number of rows announced by a card (`3 filas · ...` in `detail`, else in `title`).
pub fn announced_rows(card: &MentionCard) -> Option<usize> {
    for text in [card.detail.as_deref(), Some(card.title.as_str())]
        .into_iter()
        .flatten()
    {
        let mut digits = String::new();
        let mut rest = "";
        for (i, ch) in text.char_indices() {
            if ch.is_ascii_digit() {
                digits.push(ch);
                rest = &text[i + ch.len_utf8()..];
            } else if !digits.is_empty() {
                break;
            }
        }
        if rest.trim_start().to_lowercase().starts_with("fila")
            && let Ok(n) = digits.parse::<usize>()
        {
            return Some(n);
        }
    }
    None
}

/// Text of the mk_ui dialog for a card whose rows require permission.
/// «¿Incluir N filas de <resultado> en el mensaje?»
pub fn rows_question(card: &MentionCard) -> String {
    let title = card.title.trim();
    let title = if title.is_empty() {
        "el resultado"
    } else {
        title
    };
    match announced_rows(card) {
        Some(n) => format!("¿Incluir {n} filas de {title} en el mensaje?"),
        None => format!("¿Incluir las filas de {title} en el mensaje?"),
    }
}

/// Lines above which a mention's structure travels as an attachment (a chip in the message)
/// instead of being written into the text (a 105-column table would bury the user's words).
pub const INLINE_MAX_LINES: usize = 6;

/// Structure (and approved rows) of hit `i` as Markdown, or `None` when its card is missing.
fn mention_value(
    hit: &MentionHit,
    card: Option<&MentionCard>,
    rows: Option<&Vec<Vec<Option<String>>>>,
) -> Option<String> {
    let card = card?;
    let mut value = structure_markdown(&hit.token, card);
    if let Some(extra_rows) = rows.filter(|rows| !rows.is_empty()) {
        let table = rows_markdown(&card.columns, extra_rows);
        if !table.is_empty() {
            value.push('\n');
            value.push_str(&table);
        }
    }
    Some(value)
}

fn missing_hint(hit: &MentionHit) -> String {
    format!(
        "No se pudo consultar Dronte para {}; se dejó tal cual.",
        hit.token
    )
}

/// Expands every Dronte mention of `text` with the structure of its card. `rows[i]` are the rows
/// the user approved for hit `i` (only after «Incluir»). Returns the rewritten text and one hint
/// per mention whose card could not be obtained (its token is kept).
#[cfg(test)]
pub fn expand_mentions(
    text: &str,
    hits: &[MentionHit],
    cards: &[Option<MentionCard>],
    rows: &[Option<Vec<Vec<Option<String>>>>],
) -> (String, Vec<String>) {
    let (text, blocks, hints) = split_mentions(text, hits, cards, rows, usize::MAX);
    debug_assert!(blocks.is_empty());
    (text, hints)
}

/// One mention structure that leaves the text to travel as an attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionBlock {
    pub token: String,
    pub markdown: String,
}

/// Like [`expand_mentions`], but a structure longer than `max_lines` lines stays out of the text:
/// its token is kept where the user wrote it and the structure comes back as a [`MentionBlock`]
/// (the composer sends it as an attachment, so the message reads as written). The same token
/// mentioned twice yields one block.
pub fn split_mentions(
    text: &str,
    hits: &[MentionHit],
    cards: &[Option<MentionCard>],
    rows: &[Option<Vec<Vec<Option<String>>>>],
    max_lines: usize,
) -> (String, Vec<MentionBlock>, Vec<String>) {
    let mut replacements = Vec::new();
    let mut blocks: Vec<MentionBlock> = Vec::new();
    let mut hints = Vec::new();
    for (i, hit) in hits.iter().enumerate() {
        let card = cards.get(i).and_then(Option::as_ref);
        let extra = rows.get(i).and_then(Option::as_ref);
        let Some(value) = mention_value(hit, card, extra) else {
            hints.push(missing_hint(hit));
            continue;
        };
        if value.lines().count() > max_lines {
            if !blocks.iter().any(|b| b.token == hit.token) {
                blocks.push(MentionBlock {
                    token: hit.token.clone(),
                    markdown: value,
                });
            }
            continue;
        }
        replacements.push((hit.range.clone(), value));
    }
    (apply_replacements(text, replacements), blocks, hints)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Mention {
        Mention::Table {
            name: "clientes".into(),
        }
    }

    fn column() -> Mention {
        Mention::Column {
            table: "clientes".into(),
            column: "nombre".into(),
        }
    }

    fn card(mention: Mention, status: Option<&str>) -> MentionCard {
        MentionCard {
            mention,
            title: "clientes".into(),
            subtitle: Some("local · facturacion".into()),
            detail: Some("VARCHAR(120), admite NULL".into()),
            status: status.map(str::to_string),
            columns: Vec::new(),
            rows: Vec::new(),
            svg: None,
        }
    }

    #[test]
    fn finds_inserted_tokens_with_boundaries_and_longest_first() {
        let fichas = vec![
            ("@clientes".to_string(), table()),
            ("@clientes.nombre".to_string(), column()),
            (
                "@query:clientes activos".to_string(),
                Mention::Query {
                    name: "clientes activos".into(),
                },
            ),
        ];
        let text = "mira @clientes.nombre y @clientes, luego @query:clientes activos.";
        let hits = find_mentions(text, &fichas);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].token, "@clientes.nombre");
        assert_eq!(hits[1].token, "@clientes");
        assert_eq!(hits[2].token, "@query:clientes activos");
        assert_eq!(&text[hits[2].range.clone()], "@query:clientes activos");
        // A prefix of a longer word is not a mention, nor inside an email.
        assert!(find_mentions("a@clientes", &fichas).is_empty());
        assert!(find_mentions("@clientesx", &fichas).is_empty());
        assert_eq!(
            token_ranges("@clientes y @clientes", &["@clientes".into()]).len(),
            2
        );
    }

    #[test]
    fn structure_markdown_is_compact_and_has_title_subtitle_detail_and_columns() {
        let mut c = card(column(), None);
        c.title = "clientes.nombre".into();
        let md = structure_markdown("@clientes.nombre", &c);
        assert!(md.contains("**@clientes.nombre**"));
        assert!(md.contains("local · facturacion"));
        assert!(md.contains("VARCHAR(120), admite NULL"));
        let denied = structure_markdown("@clientes", &card(table(), Some("denied")));
        assert!(denied.contains("Estado: denegado"));
    }

    #[test]
    fn question_uses_the_announced_row_count_and_asks_only_when_needed() {
        let mut c = card(Mention::Result, Some("rows_require_permission"));
        c.title = "Último resultado".into();
        c.detail = Some("3 filas · 2 columnas. Las filas requieren permiso.".into());
        assert_eq!(announced_rows(&c), Some(3));
        assert_eq!(
            rows_question(&c),
            "¿Incluir 3 filas de Último resultado en el mensaje?"
        );
        c.detail = Some("sin número".into());
        assert_eq!(announced_rows(&c), None);
        assert_eq!(
            rows_question(&c),
            "¿Incluir las filas de Último resultado en el mensaje?"
        );
    }

    #[test]
    fn expansion_appends_rows_only_when_given_and_marks_nulls() {
        let fichas = vec![("@clientes".to_string(), table())];
        let text = "revisa @clientes hoy";
        let hits = find_mentions(text, &fichas);
        let mut c = card(table(), None);
        c.columns = vec!["id".into(), "nombre".into()];
        let (structure_only, hints) = expand_mentions(text, &hits, &[Some(c.clone())], &[None]);
        assert!(hints.is_empty());
        assert!(structure_only.contains("**@clientes**"));
        assert!(!structure_only.contains("| id | nombre |"));
        let extra = vec![
            vec![Some("2".into()), None],
            vec![Some("1".into()), Some("Ana".into())],
        ];
        let (with_rows, _) = expand_mentions(text, &hits, &[Some(c)], &[Some(extra)]);
        assert!(with_rows.contains("| id | nombre |"));
        assert!(with_rows.contains("| 2 | NULL |"));
        assert!(with_rows.contains("| 1 | Ana |"));
        let (kept, hints) = expand_mentions(text, &hits, &[None], &[None]);
        assert_eq!(kept, text);
        assert_eq!(hints.len(), 1);
    }

    #[test]
    fn long_structures_leave_the_text_and_short_ones_stay_inline() {
        let fichas = vec![
            ("@clientes".to_string(), table()),
            ("@clientes.nombre".to_string(), column()),
        ];
        let text = "En la tabla @clientes obtener precio y revisar @clientes.nombre antes, @clientes";
        let hits = find_mentions(text, &fichas);
        assert_eq!(hits.len(), 3);
        let mut big = card(table(), None);
        big.detail = Some(
            std::iter::once("Tabla · 105 columnas".to_string())
                .chain((0..105).map(|i| format!("col{i} varchar(10) NULL")))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let mut small = card(column(), None);
        small.title = "clientes.nombre".into();
        let cards = vec![Some(big.clone()), Some(small), Some(big)];
        let (out, blocks, hints) =
            split_mentions(text, &hits, &cards, &[None, None, None], INLINE_MAX_LINES);
        assert!(hints.is_empty());
        // The user's sentence is intact: the table token stays, only the column is expanded.
        assert!(out.starts_with("En la tabla @clientes obtener precio"), "{out}");
        assert!(out.ends_with(", @clientes"), "{out}");
        assert!(out.contains("**@clientes.nombre**"));
        assert!(!out.contains("col7 varchar"));
        assert_eq!(blocks.len(), 1, "one block per token");
        assert_eq!(blocks[0].token, "@clientes");
        assert!(blocks[0].markdown.contains("col104 varchar(10) NULL"));
    }
}
