//! The palette's quick capture (`note: texto` / `nota: texto`) and the "send selection to a note"
//! picker. "Nota rápida…" and "Enviar selección a nota…" are plain host actions.

use panel_api::Icon;
use ui_palette::{ItemAction, PaletteEvent, PaletteItem, PaletteSource, Scope, SourceQuery};

/// Host action of the "Nota rápida…" entry: the app opens a new dated note in the project.
pub const ACTION_QUICK: &str = "notes.quick";
/// Host action of "Atajos de Markdown": the app shows the notes shortcuts sheet.
pub const ACTION_SHORTCUTS: &str = "notes.shortcuts";
/// Prefix of the host action that carries the captured text: `notes.capture:<texto>`.
pub const CAPTURE_PREFIX: &str = "notes.capture:";
/// Host action: open the "send selection to a note" picker with the selected text.
pub const ACTION_SEND_SELECTION: &str = "notes.send_selection";
/// A picker row picks an existing note (the title follows): `notes.send:<title>`.
pub const SEND_PREFIX: &str = "notes.send:";
/// A picker row creates a note derived from the text: `notes.send_new:`.
pub const SEND_NEW_PREFIX: &str = "notes.send_new:";
/// Name of the default note: `inbox.md` ("Bandeja" in the UI).
pub const DEFAULT_NOTE: &str = "inbox";

/// What the host should do with the selection after the picker closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteTarget {
    /// Append to `inbox.md`.
    Inbox,
    /// Append to the note with this title (created when missing).
    Existing(String),
    /// Create a new note whose name is derived from the text.
    New,
}

/// A note name derived from the selection for [`NoteTarget::New`]: its first non-empty line,
/// capped at 48 characters. It may still be sanitized when the note is created.
pub fn derived_name(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Nota");
    let line =
        line.trim_start_matches(|c: char| matches!(c, '#' | '>' | '-' | '*') || c.is_whitespace());
    let name: String = line.chars().take(48).collect();
    let name = name.trim_matches(|c: char| c == ' ' || c == '.');
    if name.is_empty() {
        "Nota".to_string()
    } else {
        name.to_string()
    }
}

/// Reads the target of a [`PaletteEvent::Action`] produced by [`SendToNoteSource`].
pub fn parse_send_action(action: &str) -> Option<NoteTarget> {
    if action.starts_with(SEND_NEW_PREFIX) {
        return Some(NoteTarget::New);
    }
    let rest = action.strip_prefix(SEND_PREFIX)?;
    if rest.is_empty() {
        Some(NoteTarget::Inbox)
    } else {
        Some(NoteTarget::Existing(rest.to_string()))
    }
}

/// The text after `note:` / `nota:` (any case), when it is not empty.
pub fn capture_text(raw: &str) -> Option<&str> {
    let t = raw.trim_start();
    let rest = ["note:", "nota:"].iter().find_map(|p| {
        t.get(..p.len())
            .filter(|head| head.eq_ignore_ascii_case(p))
            .map(|_| &t[p.len()..])
    })?;
    let rest = rest.trim();
    (!rest.is_empty()).then_some(rest)
}

/// Offers "Guardar nota: …" for a `note:` query.
pub struct NotesSource;

impl PaletteSource for NotesSource {
    fn id(&self) -> &'static str {
        "notes"
    }

    fn title(&self) -> &'static str {
        "Notas"
    }

    fn scopes(&self) -> &'static [Scope] {
        &[]
    }

    fn empty_limit(&self) -> usize {
        0
    }

    fn query(&self, q: &SourceQuery<'_>) -> Vec<PaletteItem> {
        let needle = q.text.trim().to_lowercase();
        let wants_help = needle.contains("atajos") || needle.contains("markdown");
        let mut items = Vec::new();
        if wants_help {
            items.push(
                PaletteItem::new(
                    "notes:shortcuts",
                    "Atajos de Markdown",
                    ItemAction::emit("Ver atajos", PaletteEvent::Action(ACTION_SHORTCUTS.into())),
                )
                .subtitle("La lista completa de atajos del editor de notas")
                .icon(Icon::Keyboard)
                .score(950.0),
            );
        }
        let Some(text) = capture_text(q.text) else {
            return items;
        };
        let action = ItemAction::emit(
            "Guardar nota",
            PaletteEvent::Action(format!("{CAPTURE_PREFIX}{text}").into()),
        );
        items.push(
            PaletteItem::new("notes:capture", format!("Guardar nota: {text}"), action)
                .subtitle("Con fecha, en las notas del proyecto (o en Bandeja sin proyecto)")
                .icon(Icon::Note)
                .score(1_000.0),
        );
        items
    }
}

/// The "Enviar selección a nota…" picker: Bandeja, the most recent notes and a new note.
///
/// Register it as the only source of the temporary palette the host opens for a selection (or add
/// it normally; it only answers while the query looks like "enviar" / "nota").
pub struct SendToNoteSource {
    recent: Vec<String>,
}

impl SendToNoteSource {
    /// `recent` is the titles of the notes to offer after Bandeja, newest first (at most 8 kept).
    pub fn new(recent: Vec<String>) -> Self {
        let mut recent = recent;
        recent.truncate(8);
        Self { recent }
    }
}

impl PaletteSource for SendToNoteSource {
    fn id(&self) -> &'static str {
        "notes-send"
    }

    fn title(&self) -> &'static str {
        "Enviar a nota"
    }

    fn scopes(&self) -> &'static [Scope] {
        &[]
    }

    fn empty_limit(&self) -> usize {
        10
    }

    fn query(&self, q: &SourceQuery<'_>) -> Vec<PaletteItem> {
        let needle = q.text.trim().to_lowercase();
        let wants = needle.is_empty()
            || needle.contains("nota")
            || needle.contains("enviar")
            || needle.contains("bandeja");
        if !wants && q.scope == Scope::All {
            return Vec::new();
        }
        let hit = |title: &str| needle.is_empty() || title.to_lowercase().contains(&needle);
        let mut items = Vec::new();
        if hit("Bandeja") {
            items.push(
                PaletteItem::new(
                    "notes-send:inbox",
                    "Bandeja",
                    ItemAction::emit("Enviar a nota", PaletteEvent::Action(SEND_PREFIX.into())),
                )
                .subtitle("Añadir al final de inbox.md")
                .icon(Icon::Note)
                .score(900.0),
            );
        }
        for (i, title) in self.recent.iter().enumerate() {
            if !hit(title) {
                continue;
            }
            items.push(
                PaletteItem::new(
                    format!("notes-send:{i}"),
                    title.clone(),
                    ItemAction::emit(
                        "Enviar a nota",
                        PaletteEvent::Action(format!("{SEND_PREFIX}{title}").into()),
                    ),
                )
                .icon(Icon::Note)
                .score(800.0 - i as f32),
            );
        }
        if hit("Nueva nota") {
            items.push(
                PaletteItem::new(
                    "notes-send:new",
                    "Nueva nota…",
                    ItemAction::emit(
                        "Enviar a nueva nota",
                        PaletteEvent::Action(SEND_NEW_PREFIX.into()),
                    ),
                )
                .subtitle("El nombre se deriva del texto")
                .icon(Icon::Plus)
                .score(700.0),
            );
        }
        items
    }
}
