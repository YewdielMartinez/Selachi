//! Agentes -> Equipos: the editor of roles and teams of specialised agents (ola 11).
//!
//! A list of teams and roles (global and project), a form for the one being edited, the starter
//! templates and a dry run («Prueba en seco»: each role's final prompt and the limits that would
//! really apply; it runs nothing). A role is a subagent profile plus what makes it a team member
//! (`role`, `focus`, `output`, `when`); a team lists roles and says how they run (difusión, revisión,
//! síntesis). Nothing is written without an explicit click, and the starters are examples the user
//! edits or deletes: they are only created when asked and never overwrite anything.
//!
//! Files and format: [`crate::teams`]; the harness (`agent_harness::teams`) runs them.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    Window, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{
    Button, EnterMode, GhostButton, Icon, MenuItem, RowMenus, ScrollArea, SegmentedControl, Select,
    SelectEvent, SelectOption, TextField, TextFieldEvent, icon,
};

use crate::delegation_ui::DELEGATE_AGENTS;
use crate::profiles::{self, Limits, Profile};
use crate::teams::{
    self, Entry, Issue, MODES, Role, RoleDryRun, Scope, Team, mode_label, validate_role,
    validate_team,
};
use crate::ui::{self, PillTone, group, group_with_action, note, plain_row, row, status_pill};
use crate::validate::parse_number;

/// What the editor tells the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeamsEvent {
    Saved(PathBuf),
    Deleted(PathBuf),
}

/// A starter file the host rendered (the harness owns their text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Starter {
    pub is_team: bool,
    pub name: String,
    /// File name, `tester.toml`.
    pub file: String,
    pub text: String,
}

#[derive(Clone, Debug)]
enum Item {
    Role(Role),
    Team(Team),
}

#[derive(Clone, Debug)]
struct Draft {
    item: Item,
    scope: Scope,
    origin: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Confirm {
    Delete,
    Starters(Vec<String>),
}

struct SelectSlot {
    entity: Entity<Select>,
    options: Vec<(String, String, bool)>,
    _sub: Subscription,
}

struct Inputs {
    name: Entity<TextField>,
    label: Entity<TextField>,
    description: Entity<TextField>,
    focus: Entity<TextField>,
    output: Entity<TextField>,
    when: Entity<TextField>,
    model: Entity<TextField>,
    timeout: Entity<TextField>,
    budget: Entity<TextField>,
    command: Entity<TextField>,
    concurrency: Entity<TextField>,
    task: Entity<TextField>,
}

const SAMPLE_TASK: &str = "Revisa el módulo de autenticación y resume los riesgos.";

pub struct TeamsEditor {
    theme: Theme,
    data_dir: PathBuf,
    project_root: Option<PathBuf>,
    limits: Limits,
    narrow: bool,
    roles: Vec<Entry<Role>>,
    teams: Vec<Entry<Team>>,
    profiles: Vec<Profile>,
    starters: Vec<Starter>,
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
    pending_open: Option<(String, bool)>,
    tasks: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<TeamsEvent> for TeamsEditor {}

mod draft;
mod forms;
mod list;
mod render;
mod widgets;
