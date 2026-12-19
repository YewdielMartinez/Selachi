//! "Taste": the user's learned preferences (how they like code, tone, tools), kept on disk and
//! sent to an agent only with consent.
//!
//! * `~/.selachi/taste.md`: a plain Markdown bullet list, one preference per bullet. The user can
//!   edit it by hand (or in Ajustes › Taste); `/taste <texto>` and "Guardar como preferencia"
//!   append to it.
//! * `~/.selachi/taste.json`: `{ "enabled": true, "projects": { "<project>": "always" | "never" } }`
//!   the master switch and the decision made for each project. A project without a decision is
//!   asked about before its first message.
//!
//! Everything is read on demand (no watchers, no timers). The agent receives the list as a
//! `<user_preferences>` block in front of the first message of a thread (see
//! [`wrap_for_agent`]); the conversation shows only what the user typed.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Folder under the user's home that holds the taste files.
pub const DIR_NAME: &str = ".selachi";
/// The preferences, as a Markdown bullet list.
pub const TASTE_FILE: &str = "taste.md";
/// The switch and the per-project decisions.
pub const CONFIG_FILE: &str = "taste.json";

/// A saved preference is cut to this many characters (one line, not a paragraph).
pub const MAX_PREFERENCE_CHARS: usize = 280;

/// What the user decided for a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    /// "Enviar siempre aquí".
    Always,
    /// "No en este proyecto".
    Never,
}

/// `taste.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteConfig {
    /// Master switch: off, nothing is asked and nothing is sent.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Decisions by normalized project root (see [`normalize_project`]).
    #[serde(default)]
    pub projects: BTreeMap<String, Decision>,
}

fn yes() -> bool {
    true
}

impl Default for TasteConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            projects: BTreeMap::new(),
        }
    }
}

/// What to do with the taste for a project right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Consent {
    /// Disabled, empty or the project said "no": nothing to ask or send.
    Off,
    /// Send it, no question.
    Send,
    /// Ask before the first message.
    Ask,
}

/// The taste files of a user, in `dir` (`~/.selachi` by default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TasteStore {
    dir: PathBuf,
}

impl TasteStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `~/.selachi` (`USERPROFILE`, else `HOME`); `None` without a home.
    pub fn user() -> Option<Self> {
        Some(Self::new(user_dir()?))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn taste_path(&self) -> PathBuf {
        self.dir.join(TASTE_FILE)
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join(CONFIG_FILE)
    }

    // ----- the preferences -------------------------------------------------------------------

    /// The raw text of `taste.md` (empty when missing or unreadable).
    pub fn load_text(&self) -> String {
        std::fs::read_to_string(self.taste_path()).unwrap_or_default()
    }

    /// The preferences, one per bullet.
    pub fn bullets(&self) -> Vec<String> {
        bullets(&self.load_text())
    }

    /// Replaces `taste.md` (Ajustes › Taste › Guardar).
    pub fn save_text(&self, text: &str) -> io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let mut body = text.replace("\r\n", "\n").trim_end().to_string();
        if !body.is_empty() {
            body.push('\n');
        }
        write_atomic(&self.taste_path(), &body)
    }

    /// Adds one preference as a bullet. `Ok(false)` when it is empty or already there.
    pub fn append(&self, preference: &str) -> io::Result<bool> {
        let line = one_line(preference);
        if line.is_empty() {
            return Ok(false);
        }
        let text = self.load_text();
        let key = line.to_lowercase();
        if bullets(&text).iter().any(|b| b.to_lowercase() == key) {
            return Ok(false);
        }
        let mut body = text.replace("\r\n", "\n").trim_end().to_string();
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&format!("- {line}\n"));
        std::fs::create_dir_all(&self.dir)?;
        write_atomic(&self.taste_path(), &body)?;
        Ok(true)
    }

    // ----- consent ---------------------------------------------------------------------------

    /// `taste.json` (the defaults when missing or broken: enabled, no decisions).
    pub fn config(&self) -> TasteConfig {
        std::fs::read_to_string(self.config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, cfg: &TasteConfig) -> io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_string_pretty(cfg).map_err(io::Error::other)?;
        write_atomic(&self.config_path(), &format!("{json}\n"))
    }

    pub fn is_enabled(&self) -> bool {
        self.config().enabled
    }

    pub fn set_enabled(&self, on: bool) -> io::Result<()> {
        let mut cfg = self.config();
        if cfg.enabled == on {
            return Ok(());
        }
        cfg.enabled = on;
        self.save_config(&cfg)
    }

    /// The decision stored for `project`, if any.
    pub fn decision(&self, project: &Path) -> Option<Decision> {
        self.config()
            .projects
            .get(&normalize_project(project))
            .copied()
    }

    pub fn set_decision(&self, project: &Path, decision: Decision) -> io::Result<()> {
        let mut cfg = self.config();
        cfg.projects.insert(normalize_project(project), decision);
        self.save_config(&cfg)
    }

    /// Forgets the decision of `project` (a normalized key from [`TasteConfig::projects`] or a
    /// path): it is asked again.
    pub fn forget(&self, project: &str) -> io::Result<()> {
        let mut cfg = self.config();
        let key = normalize_project(Path::new(project));
        let removed = cfg.projects.remove(project).is_some() | cfg.projects.remove(&key).is_some();
        if removed {
            self.save_config(&cfg)?;
        }
        Ok(())
    }

    /// Whether to ask, send or do nothing for `project` (the consent card and the first message).
    pub fn consent(&self, project: &Path) -> Consent {
        let cfg = self.config();
        if !cfg.enabled || self.bullets().is_empty() {
            return Consent::Off;
        }
        match cfg.projects.get(&normalize_project(project)) {
            Some(Decision::Always) => Consent::Send,
            Some(Decision::Never) => Consent::Off,
            None => Consent::Ask,
        }
    }

    /// The `<user_preferences>` block for the agent, or `None` when there is nothing to send.
    pub fn block(&self) -> Option<String> {
        let text = self.load_text();
        (!bullets(&text).is_empty()).then(|| wrap_for_agent(&text))
    }

    /// Modification times of both files (a cheap "did it change" probe for the UI).
    pub fn stamp(&self) -> (Option<std::time::SystemTime>, Option<std::time::SystemTime>) {
        let m = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        (m(self.taste_path()), m(self.config_path()))
    }
}

fn user_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(DIR_NAME))
}

/// Writes through a sibling temp file so a crash never leaves half a file.
fn write_atomic(path: &Path, body: &str) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A project root as the key of a decision: forward slashes, no trailing slash, no `\\?\`
/// prefix, lower case (Windows paths are case-insensitive).
pub fn normalize_project(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s);
    let trimmed = s.trim_end_matches('/');
    let keep_root = trimmed.is_empty() || trimmed.ends_with(':');
    let out = if keep_root && s.ends_with('/') {
        s.to_string()
    } else {
        trimmed.to_string()
    };
    out.to_lowercase()
}

/// The bullets of a Markdown list (`-`, `*` or `+`); other non-empty lines count as one
/// preference each so a hand-written file without bullets still works. Headings and blank lines
/// are skipped.
pub fn bullets(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') || matches!(t, "-" | "*" | "+") {
                return None;
            }
            let body = t
                .strip_prefix(['-', '*', '+'])
                .filter(|rest| rest.starts_with(char::is_whitespace))
                .map_or(t, str::trim);
            let body = body.trim();
            (!body.is_empty()).then(|| body.to_string())
        })
        .collect()
}

/// The block that goes in front of the first message of a thread.
pub fn wrap_for_agent(text: &str) -> String {
    let list: Vec<String> = bullets(text)
        .into_iter()
        .map(|b| format!("- {b}"))
        .collect();
    format!(
        "<user_preferences>\nPreferencias personales del usuario (valen para todos sus proyectos; \
         las instrucciones del proyecto y de este mensaje van primero si chocan):\n{}\n\
         </user_preferences>",
        list.join("\n")
    )
}

/// `text` collapsed to one trimmed line of at most [`MAX_PREFERENCE_CHARS`].
fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = joined.trim().trim_start_matches(['-', '*', '+']).trim();
    if t.chars().count() <= MAX_PREFERENCE_CHARS {
        return t.to_string();
    }
    let cut: String = t.chars().take(MAX_PREFERENCE_CHARS).collect();
    format!("{}…", cut.trim_end())
}

/// Words that mark a sentence as a preference ("siempre ...", "no uses ...").
const CUES: &[&str] = &[
    "siempre ",
    "nunca ",
    "prefiero",
    "no uses",
    "no utilices",
    "evita",
    "me gusta que",
    "always ",
    "never ",
    "prefer ",
    "i prefer",
    "don't use",
    "do not use",
    "avoid ",
];

/// Only the start of a message is scanned (a pasted log is not a preference).
const CUE_SCAN_CHARS: usize = 2000;

/// The first sentence of `message` that carries a preference cue, trimmed; `None` when no
/// sentence does. No model involved: a keyword scan.
pub fn preference_cue(message: &str) -> Option<String> {
    let head: String = message.chars().take(CUE_SCAN_CHARS).collect();
    for sentence in sentences(&head) {
        let lower = format!("{} ", sentence.to_lowercase());
        if CUES.iter().any(|c| has_word(&lower, c)) {
            let line = one_line(sentence);
            if !line.is_empty() {
                return Some(line);
            }
        }
    }
    None
}

/// `cue` occurs in `lower` at the start of a word.
fn has_word(lower: &str, cue: &str) -> bool {
    lower.match_indices(cue).any(|(i, _)| {
        lower[..i]
            .chars()
            .next_back()
            .is_none_or(|p| !p.is_alphanumeric())
    })
}

/// Splits at `. ` `! ` `? ` and line breaks (a dot inside `3.14` or `a.rs` does not end one).
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, ch) in text.char_indices() {
        let next = text[i + ch.len_utf8()..].chars().next();
        let ends = match ch {
            '\n' | '!' | '?' => true,
            '.' => next.is_none_or(char::is_whitespace),
            _ => false,
        };
        if ends {
            let end = i + ch.len_utf8();
            let s = text[start..end].trim();
            if !s.is_empty() {
                out.push(s);
            }
            start = end;
        }
    }
    let rest = text[start..].trim();
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, TasteStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = TasteStore::new(dir.path().join(".selachi"));
        (dir, s)
    }

    #[test]
    fn a_missing_file_is_empty_and_enabled() {
        let (_d, s) = store();
        assert_eq!(s.load_text(), "");
        assert!(s.bullets().is_empty());
        assert!(s.is_enabled());
        assert_eq!(
            s.consent(Path::new("C:/p")),
            Consent::Off,
            "nothing to send"
        );
    }

    #[test]
    fn append_writes_bullets_and_skips_duplicates() {
        let (_d, s) = store();
        assert!(s.append("Siempre usa tabs").unwrap());
        assert!(s.append("  Nunca   uses\nunwrap  ").unwrap());
        assert!(!s.append("siempre usa TABS").unwrap(), "same preference");
        assert!(!s.append("   ").unwrap());
        assert_eq!(s.bullets(), vec!["Siempre usa tabs", "Nunca uses unwrap"]);
        let raw = s.load_text();
        assert_eq!(raw, "- Siempre usa tabs\n- Nunca uses unwrap\n");
    }

    #[test]
    fn append_keeps_what_the_user_wrote_by_hand() {
        let (_d, s) = store();
        s.save_text("# Mis gustos\r\n\r\n* commits cortos\r\n")
            .unwrap();
        s.append("evita comentarios obvios").unwrap();
        assert_eq!(
            s.bullets(),
            vec!["commits cortos", "evita comentarios obvios"]
        );
        assert!(s.load_text().starts_with("# Mis gustos\n"));
    }

    #[test]
    fn save_text_normalizes_the_ending() {
        let (_d, s) = store();
        s.save_text("- a\r\n- b\r\n\r\n\r\n").unwrap();
        assert_eq!(s.load_text(), "- a\n- b\n");
        s.save_text("").unwrap();
        assert_eq!(s.load_text(), "");
    }

    #[test]
    fn bullets_parse_lists_and_plain_lines() {
        let text = "# Taste\n\n- uno\n* dos\n+ tres\nsin viñeta\n-\n-sin espacio\n";
        assert_eq!(
            bullets(text),
            vec!["uno", "dos", "tres", "sin viñeta", "-sin espacio"]
        );
    }

    #[test]
    fn project_keys_ignore_case_slashes_and_the_extended_prefix() {
        let a = normalize_project(Path::new(r"C:\Users\Me\Proj\"));
        assert_eq!(a, "c:/users/me/proj");
        assert_eq!(a, normalize_project(Path::new("c:/users/me/proj")));
        assert_eq!(a, normalize_project(Path::new(r"\\?\C:\Users\Me\Proj")));
        assert_eq!(normalize_project(Path::new("C:/")), "c:/");
    }

    #[test]
    fn decisions_are_stored_per_project_and_can_be_forgotten() {
        let (_d, s) = store();
        s.append("prefiero español").unwrap();
        let p = Path::new(r"C:\Work\App");
        assert_eq!(s.consent(p), Consent::Ask);
        s.set_decision(p, Decision::Always).unwrap();
        assert_eq!(
            s.decision(Path::new("c:/work/app/")),
            Some(Decision::Always)
        );
        assert_eq!(s.consent(p), Consent::Send);
        s.set_decision(p, Decision::Never).unwrap();
        assert_eq!(s.consent(p), Consent::Off);
        assert_eq!(s.consent(Path::new("C:/Other")), Consent::Ask);
        let raw = std::fs::read_to_string(s.config_path()).unwrap();
        assert!(raw.contains("\"c:/work/app\": \"never\""), "{raw}");
        s.forget("c:/work/app").unwrap();
        assert_eq!(s.decision(p), None);
        assert_eq!(s.consent(p), Consent::Ask);
    }

    #[test]
    fn the_switch_turns_everything_off() {
        let (_d, s) = store();
        s.append("prefiero español").unwrap();
        let p = Path::new("C:/p");
        s.set_decision(p, Decision::Always).unwrap();
        s.set_enabled(false).unwrap();
        assert!(!s.is_enabled());
        assert_eq!(s.consent(p), Consent::Off);
        assert_eq!(s.decision(p), Some(Decision::Always), "decisions are kept");
        s.set_enabled(true).unwrap();
        assert_eq!(s.consent(p), Consent::Send);
    }

    #[test]
    fn a_broken_config_falls_back_to_the_defaults() {
        let (_d, s) = store();
        std::fs::create_dir_all(s.dir()).unwrap();
        std::fs::write(s.config_path(), "{ not json").unwrap();
        assert_eq!(s.config(), TasteConfig::default());
        std::fs::write(s.config_path(), r#"{"projects":{"c:/a":"always"}}"#).unwrap();
        let cfg = s.config();
        assert!(cfg.enabled, "enabled defaults to true");
        assert_eq!(cfg.projects.get("c:/a"), Some(&Decision::Always));
    }

    #[test]
    fn the_agent_block_lists_the_bullets_only() {
        let (_d, s) = store();
        assert_eq!(s.block(), None);
        s.save_text("# Taste\n- a\n- b\n").unwrap();
        let block = s.block().unwrap();
        assert!(block.starts_with("<user_preferences>\n"), "{block}");
        assert!(block.ends_with("\n</user_preferences>"), "{block}");
        assert!(block.contains("\n- a\n- b\n"), "{block}");
        assert!(!block.contains("# Taste"), "{block}");
    }

    #[test]
    fn a_preference_cue_picks_the_first_sentence_that_has_one() {
        let m = "Arregla el login. Siempre usa tabs en los archivos Go. Gracias";
        assert_eq!(
            preference_cue(m).as_deref(),
            Some("Siempre usa tabs en los archivos Go.")
        );
        assert_eq!(
            preference_cue("no uses unwrap en el código").as_deref(),
            Some("no uses unwrap en el código")
        );
        assert_eq!(
            preference_cue("I prefer small commits, please").as_deref(),
            Some("I prefer small commits, please")
        );
        assert_eq!(
            preference_cue("hola\nme gusta que las respuestas sean cortas").as_deref(),
            Some("me gusta que las respuestas sean cortas")
        );
    }

    #[test]
    fn a_cue_inside_a_word_or_a_plain_message_is_not_a_preference() {
        assert_eq!(preference_cue("Arregla el bug del login"), None);
        assert_eq!(preference_cue("revisa el archivo neverending.rs"), None);
        assert_eq!(
            preference_cue("usa la v3.14 siempre").as_deref(),
            Some("usa la v3.14 siempre"),
            "a dot inside a word does not split"
        );
        assert_eq!(preference_cue(""), None);
    }

    #[test]
    fn a_long_preference_is_cut_to_one_short_line() {
        let long = format!("siempre {}", "x ".repeat(400));
        let got = preference_cue(&long).unwrap();
        assert!(
            got.chars().count() <= MAX_PREFERENCE_CHARS + 1,
            "{}",
            got.len()
        );
        assert!(got.ends_with('…'));
        assert!(!got.contains('\n'));
    }
}
