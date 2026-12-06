//! Keyboard actions of the notes editor and the editor-side implementation of [`notes_core::Edit`]s.
//!
//! The text editor is the kit's [`TextField`](ui_kit::TextField). Formatting actions replace a range
//! and then restore the [`Edit`]'s inner selection with `TextField::set_selection`, so a wrapped
//! word stays selected (Notion / Obsidian). `Enter` / `Tab` / `Shift+Tab` do not rebind field
//! actions: they go through `TextField::on_key_intercept`, which runs before the field and can
//! consume the key. The bindings live in their own context (`NotesEditor > MkTextField`) so they
//! only apply while the note editor has the focus; `install_keys` also guarantees they are added
//! after the kit's, which is what makes the local shortcuts win over the app's global ones.

use std::any::TypeId;
use std::collections::HashSet;

use gpui::{App, Context, Entity, KeyBinding};
use notes_core::Edit;
use ui_kit::TextField;

/// Key context of the editor's wrapper; the kit adds its own `MkTextField` below it.
pub const WRAPPER_CONTEXT: &str = "NotesEditor";
/// Full key context the bindings match: the wrapper then the kit's text field.
pub const CONTEXT: &str = "NotesEditor > MkTextField";

pub mod act {
    use gpui::actions;

    actions!(
        notes_md,
        [
            Bold,
            Italic,
            Strike,
            InlineCode,
            Link,
            NoteLink,
            Heading1,
            Heading2,
            Heading3,
            OrderedList,
            BulletList,
            TaskList,
            Quote,
            ToggleTask,
            Table,
            Paste,
            Shortcuts,
        ]
    );
}

struct KeysReady;
impl gpui::Global for KeysReady {}

fn bindings() -> Vec<KeyBinding> {
    use act::*;
    let c = Some(CONTEXT);
    vec![
        KeyBinding::new("ctrl-b", Bold, c),
        KeyBinding::new("ctrl-i", Italic, c),
        KeyBinding::new("ctrl-shift-x", Strike, c),
        KeyBinding::new("ctrl-e", InlineCode, c),
        KeyBinding::new("ctrl-k", Link, c),
        KeyBinding::new("ctrl-shift-k", NoteLink, c),
        KeyBinding::new("ctrl-1", Heading1, c),
        KeyBinding::new("ctrl-2", Heading2, c),
        KeyBinding::new("ctrl-3", Heading3, c),
        KeyBinding::new("ctrl-shift-7", OrderedList, c),
        KeyBinding::new("ctrl-shift-8", BulletList, c),
        KeyBinding::new("ctrl-shift-9", TaskList, c),
        KeyBinding::new("ctrl-shift-.", Quote, c),
        KeyBinding::new("ctrl-enter", ToggleTask, c),
        KeyBinding::new("ctrl-alt-t", Table, c),
        KeyBinding::new("ctrl-v", Paste, c),
    ]
}

fn action_ids() -> HashSet<TypeId> {
    use act::*;
    [
        TypeId::of::<Bold>(),
        TypeId::of::<Italic>(),
        TypeId::of::<Strike>(),
        TypeId::of::<InlineCode>(),
        TypeId::of::<Link>(),
        TypeId::of::<NoteLink>(),
        TypeId::of::<Heading1>(),
        TypeId::of::<Heading2>(),
        TypeId::of::<Heading3>(),
        TypeId::of::<OrderedList>(),
        TypeId::of::<BulletList>(),
        TypeId::of::<TaskList>(),
        TypeId::of::<Quote>(),
        TypeId::of::<ToggleTask>(),
        TypeId::of::<Table>(),
        TypeId::of::<Paste>(),
        TypeId::of::<Shortcuts>(),
    ]
    .into_iter()
    .collect()
}

/// Registers the editor shortcuts. Idempotent: it removes its own previous bindings and adds them
/// again, so they stay after the app's global ones (a config change rebinds globals later).
pub fn install_keys(cx: &mut App) {
    ui_kit::init(cx);
    if !cx.has_global::<KeysReady>() {
        cx.set_global(KeysReady);
    }
    let ours = action_ids();
    {
        let keymap = cx.key_bindings();
        let mut keymap = keymap.borrow_mut();
        let keep: Vec<KeyBinding> = keymap
            .bindings()
            .filter(|b| !ours.contains(&b.action().as_any().type_id()))
            .cloned()
            .collect();
        keymap.clear();
        keymap.add_bindings(keep);
    }
    cx.bind_keys(bindings());
}

/// Applies `edit` to the field: replaces the text (when there is one) and then restores the
/// desired selection, so a wrapped word stays selected instead of collapsing to a caret.
pub fn apply_edit<T: 'static>(editor: &Entity<TextField>, edit: Edit, cx: &mut Context<T>) {
    editor.update(cx, |field, cx| {
        if !edit.is_noop() {
            field.replace_range(edit.range, &edit.text, cx);
        }
        field.set_selection(edit.selection, cx);
    });
}

/// Points `edit.selection` at the literal `url` placeholder of a `[texto](url)` link, so the user
/// can type the target right away (Ctrl+K with no URL in the clipboard or in the selection).
pub fn select_url_placeholder(edit: &mut Edit) {
    if let Some(pos) = edit.text.rfind("(url)") {
        let start = edit.range.start + pos + 1;
        edit.selection = start..start + "url".len();
    }
}

/// Reads the text and the selection of `editor` without cloning the text twice.
pub fn state(editor: &Entity<TextField>, cx: &App) -> (String, std::ops::Range<usize>) {
    let field = editor.read(cx);
    (field.text().to_string(), field.selection())
}

/// The note-link query under the caret: `Some((start of `[[`, query))` when the caret is after an
/// unmatched `[[` on its line.
pub fn note_link_query(text: &str, caret: usize) -> Option<(usize, String)> {
    let caret = caret.min(text.len());
    let line_start = text[..caret].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[line_start..caret];
    let open = line.rfind("[[")?;
    let query = &line[open + 2..];
    if query.contains("]]") {
        return None;
    }
    Some((line_start + open, query.to_string()))
}
