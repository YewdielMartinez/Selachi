//! Markdown editing operations for the note editor: inline marks, links, headings, lists,
//! checklists, tables and the `/` command menu.
//!
//! Everything here is pure text: the functions take the full body, the current selection (byte
//! offsets) and return an [`Edit`] describing the range to replace and where the caret (or the
//! inner selection) should end. No GPUI, no files, no clock: the host passes today's date in when a
//! command needs it.

use std::ops::Range;

/// A change to the note body produced by one editing action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// Byte range of the original text to replace.
    pub range: Range<usize>,
    /// Text that replaces `range`.
    pub text: String,
    /// Desired selection in the text **after** the replacement. An empty range is a caret; a
    /// non-empty one is the inner text that a host with a selection API should select.
    pub selection: Range<usize>,
}

impl Edit {
    pub fn new(range: Range<usize>, text: impl Into<String>, selection: Range<usize>) -> Self {
        Self {
            range,
            text: text.into(),
            selection,
        }
    }

    /// An edit that only moves the caret (no text change).
    pub fn caret_at(caret: usize) -> Self {
        Self::new(caret..caret, String::new(), caret..caret)
    }

    /// Nothing to change: the action did not apply here.
    pub fn is_noop(&self) -> bool {
        self.range.is_empty() && self.text.is_empty()
    }
}

fn clamp_range(text: &str, range: Range<usize>) -> Range<usize> {
    let len = text.len();
    let start = range.start.min(len);
    let end = range.end.min(len).max(start);
    start..end
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())]
        .rfind('\n')
        .map_or(0, |i| i + 1)
}

fn line_end(text: &str, offset: usize) -> usize {
    text[offset.min(text.len())..]
        .find('\n')
        .map_or(text.len(), |i| offset.min(text.len()) + i)
}

/// All `(start, end)` byte ranges of the lines touched by `sel`, and the block that contains them.
fn block_lines(text: &str, sel: Range<usize>) -> (Range<usize>, Vec<Range<usize>>) {
    let sel = clamp_range(text, sel);
    let start = line_start(text, sel.start);
    let probe = if sel.end > sel.start {
        sel.end - 1
    } else {
        sel.end
    };
    let end = line_end(text, probe);
    let mut lines = Vec::new();
    let mut pos = start;
    loop {
        let le = line_end(text, pos);
        lines.push(pos..le);
        if le >= end || le >= text.len() {
            break;
        }
        pos = le + 1;
    }
    (start..end, lines)
}

/// Rebuilds a block from per-line edits (disjoint, ordered) and maps the caret into the result.
fn combine_line_edits(
    text: &str,
    edits: Vec<(Range<usize>, String)>,
    caret: Option<usize>,
) -> Edit {
    let Some(first) = edits.first() else {
        return Edit::caret_at(caret.unwrap_or(0));
    };
    let start = first.0.start;
    let end = edits.last().map_or(start, |(r, _)| r.end);
    let mut out = String::new();
    let mut pos = start;
    let mut new_caret = None;
    for (range, replacement) in edits {
        if range.start > pos {
            out.push_str(&text[pos..range.start]);
        }
        let at = start + out.len();
        if let Some(c) = caret
            && new_caret.is_none()
            && c >= range.start
            && c <= range.end
        {
            new_caret = Some(at + (c - range.start).min(replacement.len()));
        }
        out.push_str(&replacement);
        pos = range.end;
    }
    if end > pos {
        out.push_str(&text[pos..end]);
    }
    let mapped = match (caret, new_caret) {
        (Some(_), Some(n)) => n,
        (Some(c), None) if c >= end => start + out.len() + (c - end),
        (Some(c), None) => c,
        (None, _) => start,
    };
    Edit::new(start..end, out, mapped..mapped)
}

// ---- inline marks -------------------------------------------------------------------------

/// Byte offsets of `mark` inside `line`, ignoring `*` that is part of a `**` run.
fn mark_offsets(line: &str, mark: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = line[from..].find(mark) {
        let at = from + rel;
        let before = line[..at].chars().next_back();
        let after = line[at + mark.len()..].chars().next();
        let overlaps_bold = mark == "*" && (before == Some('*') || after == Some('*'));
        if !overlaps_bold {
            out.push(at);
        }
        from = at + mark.len();
    }
    out
}

/// The outer `(start, end)` and inner `(start, end)` of a `open..close` pair around the selection,
/// if there is one.
fn enclosing_pair(
    text: &str,
    sel: Range<usize>,
    open: &str,
    close: &str,
) -> Option<(usize, usize, usize, usize)> {
    let sel = clamp_range(text, sel);
    if sel.is_empty() {
        let start = line_start(text, sel.start);
        let end = line_end(text, sel.start);
        let line = &text[start..end];
        let opens = mark_offsets(line, open);
        for &o in &opens {
            let after = start + o + open.len();
            if let Some(rel) = text[after..end].find(close) {
                let c = after + rel;
                if after <= sel.start && sel.start <= c {
                    return Some((start + o, c + close.len(), after, c));
                }
            }
        }
        return None;
    }
    if sel.start >= open.len()
        && text[sel.start - open.len()..sel.start] == *open
        && text.get(sel.end..sel.end + close.len()) == Some(close)
    {
        return Some((
            sel.start - open.len(),
            sel.end + close.len(),
            sel.start,
            sel.end,
        ));
    }
    if text[sel.start..sel.end].starts_with(open)
        && text[sel.start..sel.end].ends_with(close)
        && sel.end - sel.start >= open.len() + close.len()
    {
        return Some((
            sel.start,
            sel.end,
            sel.start + open.len(),
            sel.end - close.len(),
        ));
    }
    None
}

/// Toggles a symmetric inline mark (`**`, `*`, `~~`, `` ` ``): it wraps the selection (or inserts
/// the pair with the caret inside) and removes it when the text is already marked.
pub fn toggle_inline(text: &str, sel: Range<usize>, mark: &str) -> Option<Edit> {
    if let Some((outer_start, outer_end, inner_start, inner_end)) =
        enclosing_pair(text, sel.clone(), mark, mark)
    {
        let inner = text[inner_start..inner_end].to_string();
        let len = inner.len();
        return Some(Edit::new(
            outer_start..outer_end,
            inner,
            outer_start..outer_start + len,
        ));
    }
    let sel = clamp_range(text, sel);
    let inner = text[sel.start..sel.end].to_string();
    let len = inner.len();
    let new = format!("{mark}{inner}{mark}");
    let caret = sel.start + mark.len();
    Some(Edit::new(sel, new, caret..caret + len))
}

/// A run of backticks long enough to contain any run inside `body`.
fn fence_for(body: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in body.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// The fenced block around `offset`, when the caret sits inside one.
fn enclosing_fence(text: &str, offset: usize) -> Option<(usize, usize, usize, usize)> {
    let lines: Vec<(usize, usize)> = {
        let mut v = Vec::new();
        let mut pos = 0;
        loop {
            let end = line_end(text, pos);
            v.push((pos, end));
            if end >= text.len() {
                break;
            }
            pos = end + 1;
        }
        v
    };
    let mut current = 0;
    for (i, (s, e)) in lines.iter().enumerate() {
        if *s <= offset && offset <= *e {
            current = i;
            break;
        }
    }
    let opener = |line: &str| {
        let t = line.trim_start();
        let n = t.chars().take_while(|&c| c == '`').count();
        (n >= 3).then_some(n)
    };
    let mut open = None;
    for i in (0..=current).rev() {
        let line = &text[lines[i].0..lines[i].1];
        if let Some(n) = opener(line) {
            // The line must not itself be a closing fence with nothing else? Keep it simple.
            open = Some((i, n));
            break;
        }
    }
    let (open_index, n) = open?;
    let mut close = None;
    for i in (current + 1)..lines.len() {
        let line = &text[lines[i].0..lines[i].1];
        let t = line.trim();
        let count = t.chars().take_while(|&c| c == '`').count();
        if count >= n && t[count..].trim().is_empty() {
            close = Some(i);
            break;
        }
    }
    let close_index = close?;
    Some((
        lines[open_index].0,
        lines[close_index].1,
        lines[open_index].1,
        lines[close_index].0,
    ))
}

/// Toggles code: inline backticks for one line, a fenced block when the selection spans lines.
pub fn toggle_code(text: &str, sel: Range<usize>) -> Option<Edit> {
    let sel = clamp_range(text, sel);
    let spanning = text[sel.start..sel.end].contains('\n');
    if spanning {
        if let Some((outer_start, outer_end, inner_start, inner_end)) =
            enclosing_fence(text, sel.start)
        {
            let inner = text[inner_start..inner_end].trim_matches('\n').to_string();
            let len = inner.len();
            return Some(Edit::new(
                outer_start..outer_end,
                inner,
                outer_start..outer_start + len,
            ));
        }
        let fence = fence_for(&text[sel.start..sel.end]);
        let body = text[sel.start..sel.end].to_string();
        let new = format!("{fence}\n{body}\n{fence}");
        let caret = sel.start + fence.len() + 1;
        return Some(Edit::new(sel, new, caret..caret + body.len()));
    }
    if let Some((outer_start, outer_end, inner_start, inner_end)) = enclosing_fence(text, sel.start)
    {
        let inner = text[inner_start..inner_end].trim_matches('\n').to_string();
        let len = inner.len();
        return Some(Edit::new(
            outer_start..outer_end,
            inner,
            outer_start..outer_start + len,
        ));
    }
    toggle_inline(text, sel, "`")
}

// ---- links --------------------------------------------------------------------------------

/// Whether `text` looks like a URL the user would paste as a link target.
pub fn looks_like_url(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.contains(char::is_whitespace) {
        return false;
    }
    if ["http://", "https://", "mailto:", "ftp://", "www."]
        .iter()
        .any(|p| t.starts_with(p))
    {
        return true;
    }
    // A bare domain (`example.com`, `sub.example.org/path`): a dot before the first slash, at
    // least one letter on each side and no spaces.
    let head = t.split('/').next().unwrap_or(t);
    if let Some((name, tld)) = head.rsplit_once('.') {
        return !name.is_empty()
            && tld.len() >= 2
            && tld.chars().all(|c| c.is_ascii_alphabetic())
            && !name.contains('@');
    }
    false
}

/// A `[label](url)` on the caret's line that contains the selection: `(outer start, outer end,
/// label start, label end)`.
fn enclosing_link(text: &str, sel: Range<usize>) -> Option<(usize, usize, usize, usize)> {
    let sel = clamp_range(text, sel);
    let start = line_start(text, sel.start);
    let end = line_end(text, sel.end);
    let line = &text[start..end];
    let mut from = 0;
    while let Some(rel) = line[from..].find('[') {
        let open = from + rel;
        let Some(close) = line[open..].find("](") else {
            from = open + 1;
            continue;
        };
        let label_close = open + close;
        let url_start = label_close + 2;
        let Some(url_close) = line[url_start..].find(')') else {
            from = open + 1;
            continue;
        };
        let outer_end = url_start + url_close + 1;
        if open <= sel.start && sel.end <= outer_end {
            return Some((
                start + open,
                start + outer_end,
                start + open + 1,
                start + label_close,
            ));
        }
        from = outer_end;
    }
    None
}

/// `Ctrl+K`: `[texto](url)`. With a URL in the clipboard it is the target; with a URL selected it
/// becomes the target and the caret stays in the empty text. An existing link is unwrapped.
pub fn toggle_link(text: &str, sel: Range<usize>, clipboard: Option<&str>) -> Option<Edit> {
    let sel = clamp_range(text, sel);
    if let Some((outer_start, outer_end, label_start, label_end)) =
        enclosing_link(text, sel.clone())
    {
        let label = text[label_start..label_end].to_string();
        let len = label.len();
        return Some(Edit::new(
            outer_start..outer_end,
            label,
            outer_start..outer_start + len,
        ));
    }
    if !sel.is_empty() {
        let selected = &text[sel.start..sel.end];
        if looks_like_url(selected) {
            let url = selected.trim().to_string();
            let new = format!("[]({url})");
            let caret = sel.start + 1;
            return Some(Edit::new(sel, new, caret..caret));
        }
        let label = selected.to_string();
        let url = clipboard
            .filter(|c| looks_like_url(c))
            .map(|c| c.trim().to_string())
            .unwrap_or_else(|| "url".to_string());
        let new = format!("[{label}]({url})");
        let len = label.len();
        let caret = sel.start + 1;
        return Some(Edit::new(sel, new, caret..caret + len));
    }
    match clipboard.filter(|c| looks_like_url(c)) {
        Some(url) => {
            let url = url.trim();
            let new = format!("[]({url})");
            let caret = sel.start + 1;
            Some(Edit::new(sel, new, caret..caret))
        }
        None => {
            let new = "[texto](url)".to_string();
            let caret = sel.start + 1;
            Some(Edit::new(sel, new, caret..caret + "texto".len()))
        }
    }
}

/// `Ctrl+Shift+K`: `[[nota]]`. With `title` it is used; without it an empty link is inserted with
/// the caret inside. An existing link under the caret is unwrapped.
pub fn toggle_note_link(text: &str, sel: Range<usize>, title: Option<&str>) -> Option<Edit> {
    let sel = clamp_range(text, sel);
    if let Some((outer_start, outer_end, inner_start, inner_end)) =
        enclosing_pair(text, sel.clone(), "[[", "]]")
    {
        let inner = text[inner_start..inner_end].to_string();
        let len = inner.len();
        return Some(Edit::new(
            outer_start..outer_end,
            inner,
            outer_start..outer_start + len,
        ));
    }
    if !sel.is_empty() {
        let label = text[sel.start..sel.end].to_string();
        let len = label.len();
        let new = format!("[[{label}]]");
        let caret = sel.start + 2;
        return Some(Edit::new(sel, new, caret..caret + len));
    }
    let new = match title {
        Some(t) => format!("[[{t}]]"),
        None => "[[]]".to_string(),
    };
    let caret = sel.start + 2;
    Some(Edit::new(sel, new, caret..caret))
}

// ---- headings and lists -------------------------------------------------------------------

fn split_indent(line: &str) -> (&str, &str) {
    let trimmed = line.trim_start_matches([' ', '\t']);
    (&line[..line.len() - trimmed.len()], trimmed)
}

fn heading_level(rest: &str) -> Option<usize> {
    let n = rest.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&n) && rest[n..].starts_with(' ') {
        Some(n)
    } else {
        None
    }
}

fn strip_heading(rest: &str) -> &str {
    match heading_level(rest) {
        Some(n) => &rest[n + 1..],
        None => rest,
    }
}

/// `Ctrl+1..3`: toggles an ATX heading on the lines of the selection.
pub fn toggle_heading(text: &str, sel: Range<usize>, level: u8) -> Option<Edit> {
    let level = level.clamp(1, 6) as usize;
    let sel = clamp_range(text, sel);
    let caret = sel.start;
    let (_, lines) = block_lines(text, sel);
    let mut edits = Vec::new();
    for line in lines {
        let (indent, rest) = split_indent(&text[line.clone()]);
        let replacement = if heading_level(rest) == Some(level) {
            format!("{indent}{}", strip_heading(rest))
        } else {
            format!("{indent}{} {}", "#".repeat(level), strip_heading(rest))
        };
        edits.push((line, replacement));
    }
    Some(combine_line_edits(text, edits, Some(caret)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Ordered,
    Bullet,
    Task,
    Quote,
}

fn ordered_number(rest: &str) -> Option<(u32, usize)> {
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let after = &rest[digits..];
    if !after.starts_with(". ") {
        return None;
    }
    let n = rest[..digits].parse().ok()?;
    Some((n, digits + 2))
}

fn task_prefix(rest: &str) -> Option<usize> {
    for bullet in ["- ", "* "] {
        let Some(tail) = rest.strip_prefix(bullet) else {
            continue;
        };
        if tail.len() >= 3
            && (tail.starts_with("[ ] ") || tail.starts_with("[x] ") || tail.starts_with("[X] "))
        {
            return Some(bullet.len() + 4);
        }
        if tail == "[ ]" || tail == "[x]" || tail == "[X]" {
            return Some(bullet.len() + 3);
        }
    }
    None
}

fn bullet_prefix(rest: &str) -> Option<usize> {
    if rest.starts_with("- ") || rest.starts_with("* ") {
        Some(2)
    } else {
        None
    }
}

fn quote_prefix(rest: &str) -> Option<usize> {
    if rest.starts_with("> ") || rest == ">" {
        Some(if rest == ">" { 1 } else { 2 })
    } else {
        None
    }
}

/// The list/quote marker at the start of a line (`None` for ordinary text).
fn any_prefix(rest: &str) -> Option<(ListKind, usize)> {
    if let Some(n) = task_prefix(rest) {
        return Some((ListKind::Task, n));
    }
    if let Some((_, n)) = ordered_number(rest) {
        return Some((ListKind::Ordered, n));
    }
    if let Some(n) = bullet_prefix(rest) {
        return Some((ListKind::Bullet, n));
    }
    quote_prefix(rest).map(|n| (ListKind::Quote, n))
}

fn prefix_for(kind: ListKind, number: u32) -> String {
    match kind {
        ListKind::Ordered => format!("{number}. "),
        ListKind::Bullet => "- ".to_string(),
        ListKind::Task => "- [ ] ".to_string(),
        ListKind::Quote => "> ".to_string(),
    }
}

/// `Ctrl+Shift+7/8/9` and `Ctrl+Shift+.`: adds the marker to every line, or removes it when all of
/// them already have that marker.
pub fn toggle_list(text: &str, sel: Range<usize>, kind: ListKind) -> Option<Edit> {
    let sel = clamp_range(text, sel);
    let caret = sel.start;
    let (_, lines) = block_lines(text, sel);
    if lines.is_empty() {
        return None;
    }
    let all_have = lines.iter().all(|line| {
        let (_, rest) = split_indent(&text[line.clone()]);
        any_prefix(rest).is_some_and(|(k, _)| k == kind)
    });
    let mut edits = Vec::new();
    let mut number = 1;
    for line in lines {
        let (indent, rest) = split_indent(&text[line.clone()]);
        let replacement = if all_have {
            let len = any_prefix(rest).map_or(0, |(_, n)| n);
            format!("{indent}{}", &rest[len..])
        } else {
            let len = any_prefix(rest).map_or(0, |(_, n)| n);
            let prefix = prefix_for(kind, number);
            if kind == ListKind::Ordered {
                number += 1;
            }
            format!("{indent}{prefix}{}", &rest[len..])
        };
        edits.push((line, replacement));
    }
    Some(combine_line_edits(text, edits, Some(caret)))
}

/// `Tab` / `Shift+Tab` on a list: indents or outdents the lines by two spaces.
pub fn indent_list(text: &str, sel: Range<usize>, outdent: bool) -> Option<Edit> {
    let sel = clamp_range(text, sel);
    let caret = sel.start;
    let (_, lines) = block_lines(text, sel);
    if lines.is_empty() {
        return None;
    }
    let mut edits = Vec::new();
    for line in &lines {
        let (indent, rest) = split_indent(&text[line.clone()]);
        any_prefix(rest)?;
        if outdent {
            let removed = if indent.ends_with('\t') {
                1
            } else {
                indent.len().min(2)
            };
            let keep = line.start + removed;
            if removed > 0 {
                edits.push((line.start..keep, String::new()));
            }
        } else {
            edits.push((line.start..line.start, "  ".to_string()));
        }
    }
    if edits.is_empty() {
        return None;
    }
    Some(combine_line_edits(text, edits, Some(caret)))
}

/// `Enter` inside a list: starts the next item (ordered numbers go up), or removes the empty item
/// and ends the list.
pub fn continue_list(text: &str, caret: usize) -> Option<Edit> {
    let caret = caret.min(text.len());
    let start = line_start(text, caret);
    let end = line_end(text, caret);
    let line = &text[start..end];
    let (indent, rest) = split_indent(line);
    let (kind, len) = any_prefix(rest)?;
    let content = rest[len..].trim();
    if content.is_empty() {
        return Some(Edit::new(start..end, String::new(), start..start));
    }
    let marker = match kind {
        ListKind::Ordered => {
            let n = ordered_number(rest).map_or(1, |(n, _)| n);
            format!("{}. ", n + 1)
        }
        other => prefix_for(other, 1),
    };
    let new = format!("\n{indent}{marker}");
    let after = caret + new.len();
    Some(Edit::new(caret..caret, new, after..after))
}

fn flip_checkbox(rest: &str) -> Option<String> {
    let (bullet, tail) = rest
        .strip_prefix("- ")
        .map(|t| ("- ", t))
        .or_else(|| rest.strip_prefix("* ").map(|t| ("* ", t)))?;
    let bytes = tail.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'[' || bytes[2] != b']' {
        return None;
    }
    let open = match bytes[1] {
        b' ' => 'x',
        b'x' | b'X' => ' ',
        _ => return None,
    };
    Some(format!("{bullet}[{open}]{}", &tail[3..]))
}

/// `Ctrl+Enter`: flips the checkbox of the task line under the caret.
pub fn toggle_task_at(text: &str, caret: usize) -> Option<Edit> {
    let caret = caret.min(text.len());
    let start = line_start(text, caret);
    let end = line_end(text, caret);
    let line = &text[start..end];
    let (indent, rest) = split_indent(line);
    if any_prefix(rest).map(|(k, _)| k) != Some(ListKind::Task) {
        return None;
    }
    let new = format!("{indent}{}", flip_checkbox(rest)?);
    Some(Edit::new(start..end, new, start..start))
}

// ---- tables -------------------------------------------------------------------------------

fn split_row(line: &str) -> Option<Vec<String>> {
    let t = line.trim();
    let body = t.strip_prefix('|')?;
    let body = body.strip_suffix('|').unwrap_or(body);
    Some(body.split('|').map(|c| c.trim().to_string()).collect())
}

fn is_separator(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            !c.is_empty()
                && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
                && c.contains('-')
        })
}

fn raw_table_rows(block: &str) -> Vec<Vec<String>> {
    block
        .lines()
        .filter_map(split_row)
        .filter(|cells| !cells.is_empty())
        .collect()
}

/// Re-pads every cell so the pipes line up.
pub fn realign_table(block: &str) -> String {
    let rows = raw_table_rows(block);
    if rows.is_empty() {
        return block.to_string();
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![3usize; cols];
    for row in &rows {
        if is_separator(row) {
            continue;
        }
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let mut out = Vec::new();
    for row in &rows {
        let sep = is_separator(row);
        let mut cells = Vec::with_capacity(cols);
        for (i, width) in widths.iter().enumerate().take(cols) {
            let cell = row.get(i).map(String::as_str).unwrap_or("");
            let w = *width;
            if sep {
                let dashes = w.max(3);
                cells.push("-".repeat(dashes));
            } else {
                let pad = w.saturating_sub(cell.chars().count());
                cells.push(format!("{cell}{}", " ".repeat(pad)));
            }
        }
        out.push(format!("| {} |", cells.join(" | ")));
    }
    out.join("\n")
}

fn table_row_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.matches('|').count() >= 2
}

/// `(start, end, first line, last line)` of the table around `caret`, if it is on one of its rows.
fn table_block(text: &str, caret: usize) -> Option<(usize, usize, usize, usize)> {
    let caret = caret.min(text.len());
    let mut starts = Vec::new();
    let mut pos = 0;
    loop {
        let end = line_end(text, pos);
        starts.push((pos, end));
        if end >= text.len() {
            break;
        }
        pos = end + 1;
    }
    let mut current = None;
    for (i, (s, e)) in starts.iter().enumerate() {
        if *s <= caret && caret <= *e {
            current = Some(i);
            break;
        }
    }
    let mut first = current?;
    if !table_row_line(&text[starts[first].0..starts[first].1]) {
        return None;
    }
    while first > 0 && table_row_line(&text[starts[first - 1].0..starts[first - 1].1]) {
        first -= 1;
    }
    let mut last = first;
    while last + 1 < starts.len() && table_row_line(&text[starts[last + 1].0..starts[last + 1].1]) {
        last += 1;
    }
    Some((
        starts[first].0,
        starts[last].1,
        starts[first].0,
        starts[last].0,
    ))
}

/// Whether `caret` is inside a Markdown table.
pub fn in_table(text: &str, caret: usize) -> bool {
    table_block(text, caret).is_some()
}

fn cell_ranges(line: &str, base: usize) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let mut pipes: Vec<usize> = bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'|')
        .map(|(i, _)| i)
        .collect();
    if !line.trim_end().ends_with('|') {
        pipes.push(line.trim_end().len());
    }
    let mut out = Vec::new();
    for pair in pipes.windows(2) {
        let a = pair[0] + 1;
        let b = pair[1];
        let mut s = a.min(b);
        let mut e = b;
        while s < e && (bytes[s] == b' ' || bytes[s] == b'\t') {
            s += 1;
        }
        while e > s && (bytes[e - 1] == b' ' || bytes[e - 1] == b'\t') {
            e -= 1;
        }
        out.push(base + s..base + e);
    }
    out
}

/// `Tab` / `Shift+Tab` inside a table: jumps to the next or previous cell. Leaving the last cell
/// realigns the columns and places the caret after the table.
pub fn table_tab(text: &str, caret: usize, backward: bool) -> Option<Edit> {
    let (block_start, block_end, _, _) = table_block(text, caret)?;
    let mut cells: Vec<Range<usize>> = Vec::new();
    let mut pos = block_start;
    loop {
        let end = line_end(text, pos);
        let line = &text[pos..end];
        if split_row(line).is_some_and(|c| !is_separator(&c)) {
            cells.extend(cell_ranges(line, pos));
        }
        if end >= block_end {
            break;
        }
        pos = end + 1;
    }
    if cells.is_empty() {
        return None;
    }
    let mut index = 0;
    for (i, cell) in cells.iter().enumerate() {
        if caret <= cell.end {
            index = i;
            break;
        }
        index = i;
    }
    if backward {
        if index == 0 {
            return Some(Edit::caret_at(cells[0].start));
        }
        let target = cells[index - 1].start;
        return Some(Edit::caret_at(target));
    }
    if index + 1 < cells.len() {
        let target = cells[index + 1].start;
        return Some(Edit::caret_at(target));
    }
    // Last cell: leave the table, aligned.
    let block = &text[block_start..block_end];
    let aligned = realign_table(block);
    let range = block_start..block_end;
    let new_caret = block_start + aligned.len();
    let suffix = if text[block_end..].starts_with('\n') {
        String::new()
    } else {
        "\n".to_string()
    };
    let target = new_caret + suffix.len();
    Some(Edit::new(
        range,
        format!("{aligned}{suffix}"),
        target..target,
    ))
}

/// `Enter` at a table row: appends an empty row and realigns.
pub fn add_table_row(text: &str, caret: usize) -> Option<Edit> {
    let (block_start, block_end, _, _) = table_block(text, caret)?;
    let block = &text[block_start..block_end];
    let rows = raw_table_rows(block);
    if rows.is_empty() {
        return None;
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(1);
    let empty = vec![String::new(); cols];
    let mut with_row = rows;
    with_row.push(empty);
    let aligned = {
        let lines: Vec<String> = with_row
            .iter()
            .map(|row| {
                let cells: Vec<String> = (0..cols)
                    .map(|i| row.get(i).cloned().unwrap_or_default())
                    .collect();
                format!("| {} |", cells.join(" | "))
            })
            .collect();
        realign_table(&lines.join("\n"))
    };
    // Caret in the first cell of the new (last) row.
    let last_line = aligned.rfind('\n').map_or(0, |i| i + 1);
    let target = block_start + last_line + 2;
    Some(Edit::new(block_start..block_end, aligned, target..target))
}

/// A new Markdown table with `rows` lines (header included) and `cols` columns.
pub fn insert_table(text: &str, caret: usize, rows: usize, cols: usize) -> Edit {
    let rows = rows.clamp(1, 50);
    let cols = cols.clamp(1, 20);
    let header: Vec<String> = (1..=cols).map(|i| format!("Col {i}")).collect();
    let separator: Vec<String> = (0..cols).map(|_| "---".to_string()).collect();
    let mut lines = vec![
        format!("| {} |", header.join(" | ")),
        format!("| {} |", separator.join(" | ")),
    ];
    for _ in 1..rows {
        lines.push(format!("| {} |", vec![""; cols].join(" | ")));
    }
    let table = realign_table(&lines.join("\n"));
    let at = line_start(text, caret.min(text.len()));
    let prefix = if at > 0 && !text[..at].ends_with("\n\n") {
        "\n"
    } else {
        ""
    };
    let suffix = if text[at..].starts_with('\n') || text[at..].is_empty() {
        ""
    } else {
        "\n"
    };
    // The table always gets a trailing newline so the caret can leave it with End/Down.
    let suffix = if suffix.is_empty() && text[at..].is_empty() {
        "\n"
    } else {
        suffix
    };
    let selection = at + prefix.len() + 2;
    Edit::new(
        at..at,
        format!("{prefix}{table}{suffix}"),
        selection..selection,
    )
}

// ---- `/` commands -------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Heading1,
    Heading2,
    Heading3,
    Bullet,
    Task,
    Quote,
    Code,
    Table,
    Separator,
    Link,
    NoteLink,
    Today,
}

/// The commands in menu order.
pub const COMMANDS: [Command; 12] = [
    Command::Heading1,
    Command::Heading2,
    Command::Heading3,
    Command::Bullet,
    Command::Task,
    Command::Quote,
    Command::Code,
    Command::Table,
    Command::Separator,
    Command::Link,
    Command::NoteLink,
    Command::Today,
];

impl Command {
    pub fn label(self) -> &'static str {
        match self {
            Command::Heading1 => "Título 1",
            Command::Heading2 => "Título 2",
            Command::Heading3 => "Título 3",
            Command::Bullet => "Lista",
            Command::Task => "Tarea",
            Command::Quote => "Cita",
            Command::Code => "Código",
            Command::Table => "Tabla",
            Command::Separator => "Separador",
            Command::Link => "Enlace",
            Command::NoteLink => "Enlace a nota",
            Command::Today => "Fecha de hoy",
        }
    }

    fn keywords(self) -> &'static [&'static str] {
        match self {
            Command::Heading1 => &["titulo", "titulo 1", "h1", "encabezado"],
            Command::Heading2 => &["titulo", "titulo 2", "h2", "encabezado"],
            Command::Heading3 => &["titulo", "titulo 3", "h3", "encabezado"],
            Command::Bullet => &["lista", "vinetas", "puntos"],
            Command::Task => &["tarea", "check", "casilla"],
            Command::Quote => &["cita", "quote"],
            Command::Code => &["codigo", "code", "bloque"],
            Command::Table => &["tabla", "table"],
            Command::Separator => &["separador", "linea", "divisor"],
            Command::Link => &["enlace", "link", "url"],
            Command::NoteLink => &["nota", "enlace a nota", "wiki"],
            Command::Today => &["fecha", "hoy", "fecha de hoy"],
        }
    }
}

fn fold(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

/// The commands whose label or aliases contain every word of `query`, in menu order.
pub fn commands_matching(query: &str) -> Vec<Command> {
    let q = fold(query.trim());
    if q.is_empty() {
        return COMMANDS.to_vec();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    COMMANDS
        .iter()
        .copied()
        .filter(|cmd| {
            let label = fold(cmd.label());
            words
                .iter()
                .all(|w| label.contains(w) || cmd.keywords().iter().any(|k| fold(k).contains(w)))
        })
        .collect()
}

/// `(byte of the '/', query after it)` when the caret line starts with a `/` command.
pub fn slash_range(text: &str, caret: usize) -> Option<(usize, usize, String)> {
    let caret = caret.min(text.len());
    let start = line_start(text, caret);
    let line = &text[start..caret];
    let (indent, rest) = split_indent(line);
    let slash = rest.strip_prefix('/')?;
    if slash.contains('\n') {
        return None;
    }
    Some((start + indent.len(), start + line.len(), slash.to_string()))
}

/// Applies a `/` command: the typed `/query` is removed and the command acts on that spot.
/// `Table` and `NoteLink` need extra UI (a prompt / a picker) and return `None`.
pub fn apply_command(text: &str, caret: usize, command: Command, today: &str) -> Option<Edit> {
    let (slash_start, slash_end, query) = slash_range(text, caret)?;
    let line_start = line_start(text, slash_start);
    let line_end = line_end(text, slash_start);
    let rest_before = &text[line_start..slash_start];
    // `/tarea comprar`: the first word names the command, the rest is the text of the item.
    let tail = query
        .split_once(char::is_whitespace)
        .map(|(_, tail)| tail)
        .unwrap_or("");
    let line = format!("{rest_before}{tail}{}", &text[slash_end..line_end]);
    let prefix = |marker: &str| -> Edit {
        let new = format!("{marker}{line}");
        Edit::new(
            line_start..line_end,
            new.clone(),
            line_start + new.len()..line_start + new.len(),
        )
    };
    Some(match command {
        Command::Heading1 => prefix("# "),
        Command::Heading2 => prefix("## "),
        Command::Heading3 => prefix("### "),
        Command::Bullet => prefix("- "),
        Command::Task => prefix("- [ ] "),
        Command::Quote => prefix("> "),
        Command::Code => {
            let block = "```\n\n```";
            let caret = slash_start + 4;
            Edit::new(slash_start..slash_end, block, caret..caret)
        }
        Command::Separator => {
            let text = if line.trim().is_empty() {
                "---".to_string()
            } else {
                "\n---".to_string()
            };
            let caret = slash_start + text.len();
            Edit::new(slash_start..slash_end, text, caret..caret)
        }
        Command::Link => {
            let value = "[texto](url)";
            let caret = slash_start + 1;
            Edit::new(slash_start..slash_end, value, caret..caret + 5)
        }
        Command::Today => {
            let caret = slash_start + today.len();
            Edit::new(slash_start..slash_end, today.to_string(), caret..caret)
        }
        Command::Table | Command::NoteLink => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, edit: Edit) -> String {
        let mut out = String::new();
        out.push_str(&text[..edit.range.start]);
        out.push_str(&edit.text);
        out.push_str(&text[edit.range.end..]);
        out
    }

    #[test]
    fn inline_marks_wrap_and_unwrap() {
        let text = "hola mundo";
        let edit = toggle_inline(text, 0..4, "**").unwrap();
        assert_eq!(apply(text, edit.clone()), "**hola** mundo");
        assert_eq!(edit.selection, 2..6);

        let edit = toggle_inline("**hola** mundo", 2..6, "**").unwrap();
        assert_eq!(apply("**hola** mundo", edit), "hola mundo");

        let edit = toggle_inline("hola", 0..0, "*").unwrap();
        assert_eq!(apply("hola", edit.clone()), "**hola");
        assert_eq!(edit.selection, 1..1);
    }

    #[test]
    fn bold_is_not_confused_with_italic() {
        // Italic on a plain word, and italic markers inside a line are found on their own.
        let edit = toggle_inline("a *b* c", 3..4, "*").unwrap();
        assert_eq!(apply("a *b* c", edit), "a b c");
        let edit = toggle_inline("hola", 0..4, "*").unwrap();
        assert_eq!(apply("hola", edit), "*hola*");
    }

    #[test]
    fn strike_roundtrips() {
        let edit = toggle_inline("viejo", 0..5, "~~").unwrap();
        assert_eq!(apply("viejo", edit.clone()), "~~viejo~~");
        let back = toggle_inline("~~viejo~~", edit.selection, "~~").unwrap();
        assert_eq!(apply("~~viejo~~", back), "viejo");
    }

    #[test]
    fn code_inline_and_multiline() {
        let edit = toggle_code("hola", 0..4).unwrap();
        assert_eq!(apply("hola", edit), "`hola`");
        let edit = toggle_code("uno\ndos", 0..7).unwrap();
        assert_eq!(apply("uno\ndos", edit), "```\nuno\ndos\n```");
    }

    #[test]
    fn links_use_the_clipboard_and_detected_urls() {
        assert!(looks_like_url("https://example.com/x"));
        assert!(looks_like_url("example.com"));
        assert!(!looks_like_url("hola mundo"));

        let edit = toggle_link("hola", 0..4, Some("https://example.com")).unwrap();
        assert_eq!(apply("hola", edit), "[hola](https://example.com)");

        let edit = toggle_link("https://example.com", 0..19, None).unwrap();
        assert_eq!(
            apply("https://example.com", edit.clone()),
            "[](https://example.com)"
        );
        assert_eq!(edit.selection, 1..1);

        let edit = toggle_link("", 0..0, None).unwrap();
        assert_eq!(apply("", edit), "[texto](url)");

        // Repeating the shortcut inside or over an existing link removes it.
        let edit = toggle_link("[hola](https://example.com)", 6..6, None).unwrap();
        assert_eq!(apply("[hola](https://example.com)", edit), "hola");
        let edit = toggle_link("[hola](https://example.com)", 1..5, None).unwrap();
        assert_eq!(apply("[hola](https://example.com)", edit), "hola");
    }

    #[test]
    fn note_links_wrap_and_unwrap() {
        let edit = toggle_note_link("Ideas", 0..5, None).unwrap();
        assert_eq!(apply("Ideas", edit), "[[Ideas]]");
        let back = toggle_note_link("[[Ideas]]", 2..2, None).unwrap();
        assert_eq!(apply("[[Ideas]]", back), "Ideas");
        let edit = toggle_note_link("", 0..0, Some("Diario")).unwrap();
        assert_eq!(apply("", edit), "[[Diario]]");
    }

    #[test]
    fn headings_toggle_and_replace() {
        let edit = toggle_heading("hola", 0..0, 2).unwrap();
        assert_eq!(apply("hola", edit), "## hola");
        let edit = toggle_heading("## hola", 0..0, 2).unwrap();
        assert_eq!(apply("## hola", edit), "hola");
        let edit = toggle_heading("## hola", 0..0, 1).unwrap();
        assert_eq!(apply("## hola", edit), "# hola");
        let edit = toggle_heading("uno\ndos", 0..7, 1).unwrap();
        assert_eq!(apply("uno\ndos", edit), "# uno\n# dos");
    }

    #[test]
    fn lists_toggle_and_number() {
        let edit = toggle_list("uno\ndos", 0..7, ListKind::Ordered).unwrap();
        assert_eq!(apply("uno\ndos", edit), "1. uno\n2. dos");
        let edit = toggle_list("1. uno\n2. dos", 0..12, ListKind::Ordered).unwrap();
        assert_eq!(apply("1. uno\n2. dos", edit), "uno\ndos");
        let edit = toggle_list("uno", 0..3, ListKind::Task).unwrap();
        assert_eq!(apply("uno", edit), "- [ ] uno");
        let edit = toggle_list("- [ ] uno", 0..10, ListKind::Bullet).unwrap();
        assert_eq!(apply("- [ ] uno", edit), "- uno");
        let edit = toggle_list("uno", 0..3, ListKind::Quote).unwrap();
        assert_eq!(apply("uno", edit), "> uno");
    }

    #[test]
    fn indent_and_outdent_list_items() {
        let edit = indent_list("- uno", 0..0, false).unwrap();
        assert_eq!(apply("- uno", edit), "  - uno");
        let edit = indent_list("  - uno", 0..0, true).unwrap();
        assert_eq!(apply("  - uno", edit), "- uno");
        assert!(indent_list("texto", 0..0, false).is_none());
    }

    #[test]
    fn enter_continues_lists_and_ends_empty_ones() {
        let edit = continue_list("- uno", 5).unwrap();
        assert_eq!(apply("- uno", edit), "- uno\n- ");
        let edit = continue_list("1. uno", 6).unwrap();
        assert_eq!(apply("1. uno", edit), "1. uno\n2. ");
        let edit = continue_list("  - [ ] tarea", 13).unwrap();
        assert_eq!(apply("  - [ ] tarea", edit), "  - [ ] tarea\n  - [ ] ");
        let edit = continue_list("> cita", 6).unwrap();
        assert_eq!(apply("> cita", edit), "> cita\n> ");
        let edit = continue_list("- ", 2).unwrap();
        assert_eq!(apply("- ", edit), "");
        assert!(continue_list("texto", 5).is_none());
    }

    #[test]
    fn ctrl_enter_flips_the_task_under_the_caret() {
        let edit = toggle_task_at("uno\n- [ ] dos\ntres", 8).unwrap();
        assert_eq!(apply("uno\n- [ ] dos\ntres", edit), "uno\n- [x] dos\ntres");
        let edit = toggle_task_at("- [x] hecho", 2).unwrap();
        assert_eq!(apply("- [x] hecho", edit), "- [ ] hecho");
        assert!(toggle_task_at("texto", 2).is_none());
    }

    #[test]
    fn table_is_inserted_with_header_separator_and_rows() {
        let edit = insert_table("", 0, 3, 3);
        let table = apply("", edit);
        let lines: Vec<&str> = table.trim_end_matches('\n').lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("| Col 1"));
        assert!(lines[1].contains("---"));
        // Every line has the same width after realigning.
        let widths: Vec<usize> = lines.iter().map(|l| l.chars().count()).collect();
        assert!(widths.windows(2).all(|w| w[0] == w[1]));
    }

    #[test]
    fn realign_pads_every_column() {
        let aligned = realign_table("|a|bb|\n|-|-|\n|ccc|d|");
        assert_eq!(aligned, "| a   | bb  |\n| --- | --- |\n| ccc | d   |");
    }

    #[test]
    fn tab_moves_between_cells_and_out_of_the_table() {
        let table = "| a | b |\n| --- | --- |\n| c | d |";
        let first = table.find('a').unwrap();
        let edit = table_tab(table, first, false).unwrap();
        let target = edit.selection.start;
        assert_eq!(&table[target..target + 1], "b");
        // Leaving the last cell realigns and adds a newline.
        let last = table.find('d').unwrap();
        let edit = table_tab(table, last, false).unwrap();
        let out = apply(table, edit.clone());
        assert!(out.ends_with('\n'));
        assert!(out.starts_with("| a   | b   |"));
        assert_eq!(edit.selection.start, out.len());
    }

    #[test]
    fn enter_in_a_table_adds_a_row() {
        let table = "| a | b |\n| --- | --- |\n| c | d |";
        let at = table.find('c').unwrap();
        let edit = add_table_row(table, at).unwrap();
        let out = apply(table, edit);
        assert_eq!(out.lines().count(), 4);
        assert!(out.contains("|     |"));
    }

    #[test]
    fn slash_filters_commands() {
        let all = commands_matching("");
        assert_eq!(all.len(), COMMANDS.len());
        assert_eq!(commands_matching("tabla"), vec![Command::Table]);
        assert_eq!(
            commands_matching("titulo"),
            vec![Command::Heading1, Command::Heading2, Command::Heading3]
        );
        assert_eq!(commands_matching("h2"), vec![Command::Heading2]);
        assert!(commands_matching("zzz").is_empty());
    }

    #[test]
    fn slash_commands_replace_the_typed_query() {
        let edit = apply_command("/h1", 3, Command::Heading1, "2026-12-05").unwrap();
        assert_eq!(apply("/h1", edit), "# ");
        let edit = apply_command("/tarea comprar", 14, Command::Task, "2026-12-05").unwrap();
        assert_eq!(apply("/tarea comprar", edit), "- [ ] comprar");
        let edit = apply_command("/fecha", 6, Command::Today, "2026-12-05").unwrap();
        assert_eq!(apply("/fecha", edit), "2026-12-05");
        let edit = apply_command("/separador", 10, Command::Separator, "").unwrap();
        assert_eq!(apply("/separador", edit), "---");
    }

    #[test]
    fn slash_range_only_matches_a_leading_slash() {
        assert!(slash_range("hola /x", 7).is_none());
        assert_eq!(slash_range("  /ta", 5), Some((2, 5, "ta".to_string())));
        assert!(slash_range("/dos", 4).is_some());
        assert!(slash_range("/dos\nlineas", 3).is_some());
        assert!(slash_range("lineas", 6).is_none());
    }
}
