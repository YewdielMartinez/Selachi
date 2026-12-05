//! Instant fuzzy search over titles and bodies.

use crate::note::Note;

/// Fuzzy score of `needle` in `hay` (case-insensitive subsequence). Consecutive characters and
/// matches at the start of a word score more; a plain substring scores most. `None` when the
/// needle is not a subsequence of the haystack.
pub fn fuzzy_score(needle: &str, hay: &str) -> Option<u32> {
    let n: Vec<char> = needle.to_lowercase().chars().collect();
    if n.is_empty() {
        return Some(0);
    }
    let h: Vec<char> = hay.to_lowercase().chars().collect();
    let mut score: u32 = 0;
    let mut ni = 0;
    let mut prev_match: Option<usize> = None;
    for (hi, &hc) in h.iter().enumerate() {
        if ni == n.len() {
            break;
        }
        if hc != n[ni] {
            continue;
        }
        score += 10;
        if prev_match.is_some_and(|p| p + 1 == hi) {
            score += 6;
        }
        let word_start = hi == 0 || !h[hi - 1].is_alphanumeric();
        if word_start {
            score += 8;
        }
        prev_match = Some(hi);
        ni += 1;
    }
    if ni < n.len() {
        return None;
    }
    if h.windows(n.len()).any(|w| w == n.as_slice()) {
        score += 50;
    }
    Some(score)
}

/// Positions (in iteration order) of the notes that match `query`, best first. Every word of the query must match the
/// title (weighted twice) or the body. An empty query keeps every note in its order.
pub fn search<'a>(notes: impl IntoIterator<Item = &'a Note>, query: &str) -> Vec<usize> {
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return (0..notes.into_iter().count()).collect();
    }
    let mut scored: Vec<(usize, u32)> = Vec::new();
    'notes: for (i, note) in notes.into_iter().enumerate() {
        let mut total = 0u32;
        for word in &words {
            let title = fuzzy_score(word, &note.title).map(|s| s * 2);
            let body = fuzzy_score(word, &note.body);
            match title.into_iter().chain(body).max() {
                Some(best) => total += best,
                None => continue 'notes,
            }
        }
        scored.push((i, total));
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.into_iter().map(|(i, _)| i).collect()
}
