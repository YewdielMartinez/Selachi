//! Note names: they become file names, so they must be valid on Windows.

const MAX_CHARS: usize = 100;

/// Device names Windows reserves, with or without an extension.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A safe note name from what the user typed, or `None` when nothing usable is left.
///
/// Removes path separators, Windows-forbidden characters and control characters, collapses
/// spaces, drops a trailing `.md` and surrounding dots, rejects reserved device names and caps the
/// length at 100 characters.
pub fn sanitize_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .collect();
    let mut name = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    strip_md(&mut name);
    let name = name.trim_matches(|c: char| c == '.' || c == ' ');
    let name: String = name.chars().take(MAX_CHARS).collect();
    let name = name.trim_end_matches([' ', '.']).to_string();
    if name.is_empty() {
        return None;
    }
    let upper = name.to_ascii_uppercase();
    if RESERVED.contains(&upper.as_str()) {
        return None;
    }
    Some(name)
}

fn strip_md(name: &mut String) {
    let n = name.len();
    if n >= 3 && name.is_char_boundary(n - 3) && name[n - 3..].eq_ignore_ascii_case(".md") {
        name.truncate(n - 3);
        let trimmed = name.trim_end().to_string();
        *name = trimmed;
    }
}
