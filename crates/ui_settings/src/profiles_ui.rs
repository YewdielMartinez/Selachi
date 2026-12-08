//! Agentes -> Perfiles: the editor of subagent profiles (PLAN section 21.3).
//!
//! A list of the global and project profiles (with a source badge), a form with every field, a live
//! "Prompt final" preview, a dry run ("Prueba en seco": the final prompt and the limits that would
//! really apply; it runs nothing), import / export and the starter templates. Nothing is written to
//! disk without an explicit click: saving, deleting and creating the templates (which asks first).
//!
//! The permission of a profile can never exceed Delegación: options above the maximum are disabled
//! in the drop-down, and a profile that asks for more is clamped with a note. The files live where
//! PLAN says (`%APPDATA%\Selachi\agents\*.toml`, `<project>\.selachi\agents\*.toml`); the format and
//! its parser are in [`crate::profiles`] and must stay aligned with `agent_harness`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{
    AgentMark, Button, EnterMode, GhostButton, Icon, MenuItem, RowMenus, ScrollArea, Select,
    SelectEvent, SelectOption, TextField, TextFieldEvent, icon,
};

use crate::delegation_ui::DELEGATE_AGENTS;
use crate::profiles::{
    self, ContextFile, Effective, Entry, Issue, Limits, Profile, Scope, normalize_context_path,
};
use crate::ui::{self, PillTone, group, group_with_action, note, plain_row, row, status_pill};
use crate::validate::parse_number;

/// The non-empty lines of a text area: the list fields (`write_scope`, `checks`) hold one entry
/// per line, and blank lines are ignored.
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// What the editor tells the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfilesEvent {
    /// A profile was written to this file.
    Saved(PathBuf),
    /// A profile file was deleted.
    Deleted(PathBuf),
    /// "Abrir" on the memory file: the host should open it in the viewer (like a tree click).
    OpenFile(PathBuf),
    /// "Instalar perfiles…": the host runs `selachi-agent profiles init --pack <pack>`
    /// (`principales`, `especializados` or `todos`). Nothing is written by the editor itself.
    InstallProfiles(String),
}

/// The memory file of the draft and its size, read once when the draft opens or after saving.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MemoryInfo {
    path: PathBuf,
    bytes: Option<u64>,
}

/// The list rows grouped for display: "Principales", "Especializados" and "Otros" (no category),
/// each sorted by name (case-insensitive). The indices point at `entries`.
pub(crate) fn group_entries(entries: &[Entry]) -> [(&'static str, Vec<usize>); 3] {
    let mut groups: [(&'static str, Vec<usize>); 3] = [
        ("Principales", Vec::new()),
        ("Especializados", Vec::new()),
        ("Otros", Vec::new()),
    ];
    for (i, e) in entries.iter().enumerate() {
        let group = match e.profile.as_ref().ok().and_then(|p| p.category.as_deref()) {
            Some("principal") => 0,
            Some("especializado") => 1,
            _ => 2,
        };
        groups[group].1.push(i);
    }
    for (_, indices) in groups.iter_mut() {
        indices.sort_by_key(|i| entries[*i].title().to_lowercase());
    }
    groups
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Confirm {
    Delete,
    Templates(Vec<String>),
}

/// The profile being edited. Text fields live in their own entities; everything else is here.
#[derive(Clone, Debug)]
struct Draft {
    profile: Profile,
    scope: Scope,
    /// The file it was loaded from (renaming or moving it removes this one after the save).
    origin: Option<PathBuf>,
    dirty: bool,
}

struct SelectSlot {
    entity: Entity<Select>,
    options: Vec<(String, String, bool)>,
    _sub: Subscription,
}

/// The text inputs of the form.
struct Inputs {
    name: Entity<TextField>,
    description: Entity<TextField>,
    acp: Entity<TextField>,
    model: Entity<TextField>,
    timeout: Entity<TextField>,
    budget: Entity<TextField>,
    instructions: Entity<TextField>,
    allow: Entity<TextField>,
    deny: Entity<TextField>,
    /// New `allowed_commands` pattern.
    command: Entity<TextField>,
    context: Entity<TextField>,
    /// One glob per line.
    write_scope: Entity<TextField>,
    /// One check command per line.
    checks: Entity<TextField>,
    task: Entity<TextField>,
    import: Entity<TextField>,
}

const SAMPLE_TASK: &str = "Revisa el módulo de autenticación y resume los riesgos.";

pub struct ProfilesEditor {
    theme: Theme,
    data_dir: PathBuf,
    project_root: Option<PathBuf>,
    limits: Limits,
    narrow: bool,
    entries: Vec<Entry>,
    loaded: bool,
    draft: Option<Draft>,
    inputs: Inputs,
    selects: HashMap<&'static str, SelectSlot>,
    notice: Option<(String, bool)>,
    confirm: Option<Confirm>,
    /// Right-click menus of the rows of the list.
    row_menus: RowMenus,
    attempted: bool,
    show_dry_run: bool,
    show_import: bool,
    add_errors: HashMap<&'static str, String>,
    files: Option<Rc<Vec<String>>>,
    files_for: Option<PathBuf>,
    suggestions: Vec<String>,
    /// Size of the draft's memory file, read when the draft opens and after saving.
    memory_info: Option<MemoryInfo>,
    /// "Instalar perfiles…" panel with its three packs.
    show_install: bool,
    /// The models each agent itself reported (`models-catalog.json`, read off the UI thread).
    catalog: agents_driver::catalog::Catalog,
    /// The agent whose list is being asked for right now («Actualizar lista»).
    models_busy: Option<String>,
    tasks: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ProfilesEvent> for ProfilesEditor {}

mod draft;
mod dry_run;
mod form;
mod render;
mod widgets;

#[cfg(test)]
#[path = "profiles_ui_tests.rs"]
mod tests;
