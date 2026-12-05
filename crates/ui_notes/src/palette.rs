//! The palette's quick capture: `note: texto` (or `nota: texto`) offers one row that saves the text
//! as a dated note. "Nota rápida…" is a plain host action (see [`ACTION_QUICK`]).

use panel_api::Icon;
use ui_palette::{ItemAction, PaletteEvent, PaletteItem, PaletteSource, Scope, SourceQuery};

/// Host action of the "Nota rápida…" entry: the app opens a new dated note in the project.
pub const ACTION_QUICK: &str = "notes.quick";
/// Prefix of the host action that carries the captured text: `notes.capture:<texto>`.
pub const CAPTURE_PREFIX: &str = "notes.capture:";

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
        let Some(text) = capture_text(q.text) else {
            return Vec::new();
        };
        let action = ItemAction::emit(
            "Guardar nota",
            PaletteEvent::Action(format!("{CAPTURE_PREFIX}{text}").into()),
        );
        vec![
            PaletteItem::new("notes:capture", format!("Guardar nota: {text}"), action)
                .subtitle("Con fecha, en las notas del proyecto (o en Bandeja sin proyecto)")
                .icon(Icon::Note)
                .score(1_000.0),
        ]
    }
}
