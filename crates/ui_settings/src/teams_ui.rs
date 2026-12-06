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

fn field(theme: Theme, placeholder: &str, cx: &mut Context<TeamsEditor>) -> Entity<TextField> {
    let placeholder = placeholder.to_string();
    cx.new(|cx| TextField::new(theme, cx).placeholder(placeholder))
}

fn area(
    theme: Theme,
    placeholder: &str,
    lines: usize,
    cx: &mut Context<TeamsEditor>,
) -> Entity<TextField> {
    let placeholder = placeholder.to_string();
    cx.new(|cx| {
        TextField::area(theme, cx)
            .lines(lines, 14)
            .enter_mode(EnterMode::Newline)
            .placeholder(placeholder)
    })
}

impl TeamsEditor {
    /// `data_dir` is `%APPDATA%\Selachi` (the global teams live in `data_dir\teams`).
    pub fn new(theme: Theme, data_dir: impl Into<PathBuf>, cx: &mut Context<Self>) -> Self {
        let inputs = Inputs {
            name: field(theme, "Nombre", cx),
            label: field(theme, "Nombre visible, p. ej. Ciberseguridad", cx),
            description: field(theme, "Qué hace y cuándo conviene usarlo", cx),
            focus: area(theme, "Qué mira o qué hace este rol", 4, cx),
            output: area(
                theme,
                "Formato del informe: hallazgos con severidad, archivos, parches…",
                3,
                cx,
            ),
            when: field(
                theme,
                "Solo si toca estos archivos, p. ej. **/*.tsx (Enter)",
                cx,
            ),
            model: field(theme, "por defecto del agente", cx),
            timeout: field(theme, "15", cx),
            budget: field(theme, "sin límite", cx),
            command: field(
                theme,
                "Añadir comando permitido, p. ej. cargo * (Enter)",
                cx,
            ),
            concurrency: field(theme, "3", cx),
            task: cx.new(|cx| TextField::new(theme, cx).with_text(SAMPLE_TASK)),
        };
        let mut subs = Vec::new();
        for f in [
            &inputs.name,
            &inputs.label,
            &inputs.description,
            &inputs.focus,
            &inputs.output,
            &inputs.model,
            &inputs.timeout,
            &inputs.budget,
            &inputs.concurrency,
            &inputs.task,
        ] {
            subs.push(cx.subscribe(f, |_, _, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }));
        }
        for (list, f) in [
            ("when", inputs.when.clone()),
            ("allowed_commands", inputs.command.clone()),
        ] {
            subs.push(
                cx.subscribe(&f, move |this, input, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Submit) {
                        let text = input.read(cx).text().trim().to_string();
                        this.add_item(list, &text, cx);
                    }
                }),
            );
        }
        Self {
            theme,
            data_dir: data_dir.into(),
            project_root: None,
            limits: Limits::default(),
            narrow: false,
            roles: Vec::new(),
            teams: Vec::new(),
            profiles: Vec::new(),
            starters: Vec::new(),
            loaded: false,
            draft: None,
            inputs,
            selects: HashMap::new(),
            notice: None,
            confirm: None,
            row_menus: RowMenus::new(),
            attempted: false,
            show_dry_run: false,
            pending_open: None,
            tasks: Vec::new(),
            _subs: subs,
        }
    }

    // ----- host API ---------------------------------------------------------------------------

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        for f in self.all_inputs() {
            f.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        for s in self.selects.values() {
            s.entity.update(cx, |s, cx| s.set_theme(theme, cx));
        }
        cx.notify();
    }

    pub fn set_narrow(&mut self, narrow: bool, cx: &mut Context<Self>) {
        if self.narrow != narrow {
            self.narrow = narrow;
            cx.notify();
        }
    }

    pub fn set_limits(&mut self, limits: Limits, cx: &mut Context<Self>) {
        if self.limits != limits {
            self.limits = limits;
            cx.notify();
        }
    }

    /// The project the project-scoped files belong to (`None` = only global).
    pub fn set_project(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.project_root != root {
            self.project_root = root;
            self.loaded = false;
            cx.notify();
        }
    }

    /// The starter roles and teams, rendered by the harness (one copy of their text).
    pub fn set_starters(&mut self, starters: Vec<Starter>) {
        self.starters = starters;
    }

    /// Shows or hides the dry run.
    pub fn set_dry_run(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.show_dry_run != on {
            self.show_dry_run = on;
            cx.notify();
        }
    }

    /// Opens the team called `name` as soon as the folders are read (the host and the demos).
    pub fn open_team_when_loaded(&mut self, name: &str, dry_run: bool, cx: &mut Context<Self>) {
        self.pending_open = Some((name.to_string(), dry_run));
        if self.loaded {
            self.open_pending(cx);
        }
    }

    fn open_pending(&mut self, cx: &mut Context<Self>) {
        if let Some((name, dry_run)) = self.pending_open.take() {
            self.open_team(&name, cx);
            self.show_dry_run = dry_run;
        }
    }

    /// Opens the team called `name` for editing.
    pub fn open_team(&mut self, name: &str, cx: &mut Context<Self>) {
        let found = self
            .teams
            .iter()
            .find(|e| {
                e.item
                    .as_ref()
                    .is_ok_and(|t| t.name.eq_ignore_ascii_case(name))
            })
            .cloned();
        if let Some(Entry {
            scope,
            path,
            item: Ok(t),
        }) = found
        {
            self.open_draft(
                Draft {
                    item: Item::Team(t),
                    scope,
                    origin: Some(path),
                },
                cx,
            );
        }
    }

    /// Reads the folders off the UI thread (nothing is polled: the host calls this, and the editor
    /// itself after every write).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (data, project) = (self.data_dir.clone(), self.project_root.clone());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let mut roles =
                        teams::scan_roles(&teams::roles_dir(&data, Scope::Global), Scope::Global);
                    let mut tms =
                        teams::scan_teams(&teams::teams_dir(&data, Scope::Global), Scope::Global);
                    let mut profs: Vec<Profile> =
                        profiles::scan_dir(&profiles::global_dir(&data), Scope::Global)
                            .into_iter()
                            .filter_map(|e| e.profile.ok())
                            .collect();
                    if let Some(p) = project {
                        roles.extend(teams::scan_roles(
                            &teams::roles_dir(&p, Scope::Project),
                            Scope::Project,
                        ));
                        tms.extend(teams::scan_teams(
                            &teams::teams_dir(&p, Scope::Project),
                            Scope::Project,
                        ));
                        profs.extend(
                            profiles::scan_dir(&profiles::project_dir(&p), Scope::Project)
                                .into_iter()
                                .filter_map(|e| e.profile.ok()),
                        );
                    }
                    (roles, tms, profs)
                })
                .await;
            this.update(cx, |s, cx| {
                (s.roles, s.teams, s.profiles) = loaded;
                s.loaded = true;
                s.open_pending(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    fn ensure_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.loaded && self.tasks.is_empty() {
            self.reload(cx);
        }
        if self.loaded {
            self.tasks.retain(|_| false);
        }
    }

    fn all_inputs(&self) -> Vec<Entity<TextField>> {
        let i = &self.inputs;
        vec![
            i.name.clone(),
            i.label.clone(),
            i.description.clone(),
            i.focus.clone(),
            i.output.clone(),
            i.when.clone(),
            i.model.clone(),
            i.timeout.clone(),
            i.budget.clone(),
            i.command.clone(),
            i.concurrency.clone(),
            i.task.clone(),
        ]
    }

    // ----- drafts -----------------------------------------------------------------------------

    fn open_draft(&mut self, mut d: Draft, cx: &mut Context<Self>) {
        let set = |f: &Entity<TextField>, t: &str, cx: &mut Context<Self>| {
            f.update(cx, |f, cx| f.set_text(t, cx))
        };
        match &d.item {
            Item::Role(r) => {
                set(&self.inputs.name, &r.name, cx);
                set(&self.inputs.label, &r.label, cx);
                set(&self.inputs.description, &r.description, cx);
                set(&self.inputs.focus, &r.focus, cx);
                set(&self.inputs.output, &r.output, cx);
                set(&self.inputs.model, r.model.as_deref().unwrap_or(""), cx);
                set(
                    &self.inputs.timeout,
                    &r.timeout
                        .map(crate::delegation_ui::minutes_text)
                        .unwrap_or_default(),
                    cx,
                );
                set(
                    &self.inputs.budget,
                    &r.budget_tokens.map(|b| b.to_string()).unwrap_or_default(),
                    cx,
                );
            }
            Item::Team(t) => {
                set(&self.inputs.name, &t.name, cx);
                set(&self.inputs.description, &t.description, cx);
                set(
                    &self.inputs.budget,
                    &t.budget_tokens.map(|b| b.to_string()).unwrap_or_default(),
                    cx,
                );
                set(
                    &self.inputs.concurrency,
                    &t.max_concurrent.map(|n| n.to_string()).unwrap_or_default(),
                    cx,
                );
            }
        }
        for f in [&self.inputs.when, &self.inputs.command] {
            set(f, "", cx);
        }
        if d.scope == Scope::Project && self.project_root.is_none() {
            d.scope = Scope::Global;
        }
        self.draft = Some(d);
        self.attempted = false;
        self.confirm = None;
        self.show_dry_run = false;
        cx.notify();
    }

    fn new_role(&mut self, cx: &mut Context<Self>) {
        let r = Role {
            agent: Some("claude".into()),
            ..Role::default()
        };
        self.open_draft(
            Draft {
                item: Item::Role(r),
                scope: Scope::Global,
                origin: None,
            },
            cx,
        );
    }

    fn new_team(&mut self, cx: &mut Context<Self>) {
        self.open_draft(
            Draft {
                item: Item::Team(Team::default()),
                scope: Scope::Global,
                origin: None,
            },
            cx,
        );
    }

    fn select_role(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(Entry {
            scope,
            path,
            item: Ok(r),
        }) = self.roles.get(i).cloned()
        {
            self.open_draft(
                Draft {
                    item: Item::Role(r),
                    scope,
                    origin: Some(path),
                },
                cx,
            );
        }
    }

    fn select_team(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(Entry {
            scope,
            path,
            item: Ok(t),
        }) = self.teams.get(i).cloned()
        {
            self.open_draft(
                Draft {
                    item: Item::Team(t),
                    scope,
                    origin: Some(path),
                },
                cx,
            );
        }
    }

    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Draft)) {
        if let Some(d) = self.draft.as_mut() {
            f(d);
            cx.notify();
        }
    }

    fn add_item(&mut self, list: &'static str, text: &str, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let bad = match list {
            "when" => teams::when_problem(&text).map(|w| format!("«{text}» {w}.")),
            _ => profiles::command_pattern_error(&text).map(|w| format!("«{text}» {w}.")),
        };
        if let Some(msg) = bad {
            self.notice = Some((msg, true));
            cx.notify();
            return;
        }
        let input = if list == "when" {
            self.inputs.when.clone()
        } else {
            self.inputs.command.clone()
        };
        self.edit(cx, |d| {
            if let Item::Role(r) = &mut d.item {
                let v = if list == "when" {
                    &mut r.when
                } else {
                    &mut r.allowed_commands
                };
                if !v.contains(&text) {
                    v.push(text.clone());
                }
            }
        });
        input.update(cx, |f, cx| f.set_text("", cx));
        self.notice = None;
    }

    fn remove_item(&mut self, list: &'static str, i: usize, cx: &mut Context<Self>) {
        self.edit(cx, |d| {
            if let Item::Role(r) = &mut d.item {
                let v = if list == "when" {
                    &mut r.when
                } else {
                    &mut r.allowed_commands
                };
                if i < v.len() {
                    v.remove(i);
                }
            }
        });
    }

    /// The role in the form: the draft plus the text inputs.
    fn form_role(&self, cx: &App) -> Option<Role> {
        let Some(Draft {
            item: Item::Role(r),
            ..
        }) = &self.draft
        else {
            return None;
        };
        let text = |f: &Entity<TextField>| f.read(cx).text().to_string();
        let opt = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let mut r = r.clone();
        r.name = text(&self.inputs.name).trim().to_string();
        r.label = text(&self.inputs.label).trim().to_string();
        r.description = text(&self.inputs.description).trim().to_string();
        r.focus = text(&self.inputs.focus).trim_end().to_string();
        r.output = text(&self.inputs.output).trim_end().to_string();
        r.model = opt(text(&self.inputs.model));
        r.timeout = parse_number(text(&self.inputs.timeout).trim())
            .ok()
            .filter(|m| *m > 0.0)
            .map(|m| (m * 60.0) as u64);
        r.budget_tokens = text(&self.inputs.budget)
            .trim()
            .replace('_', "")
            .parse::<u64>()
            .ok();
        Some(r)
    }

    fn form_team(&self, cx: &App) -> Option<Team> {
        let Some(Draft {
            item: Item::Team(t),
            ..
        }) = &self.draft
        else {
            return None;
        };
        let text = |f: &Entity<TextField>| f.read(cx).text().to_string();
        let mut t = t.clone();
        t.name = text(&self.inputs.name).trim().to_string();
        t.description = text(&self.inputs.description).trim().to_string();
        t.budget_tokens = text(&self.inputs.budget)
            .trim()
            .replace('_', "")
            .parse::<u64>()
            .ok();
        t.max_concurrent = text(&self.inputs.concurrency).trim().parse::<usize>().ok();
        if t.mode != "review" {
            t.executor = None;
        }
        Some(t)
    }

    /// Names of the roles that exist (project replaces global by name).
    fn role_names(&self) -> Vec<String> {
        self.roles_known().into_iter().map(|r| r.name).collect()
    }

    fn roles_known(&self) -> Vec<Role> {
        let mut out: Vec<Role> = Vec::new();
        // project first so it wins
        for e in self
            .roles
            .iter()
            .filter(|e| e.scope == Scope::Project)
            .chain(self.roles.iter().filter(|e| e.scope == Scope::Global))
        {
            if let Ok(r) = &e.item
                && !out.iter().any(|x| x.name.eq_ignore_ascii_case(&r.name))
            {
                out.push(r.clone());
            }
        }
        out
    }

    fn issues(&self, cx: &App) -> Vec<Issue> {
        let Some(d) = &self.draft else {
            return Vec::new();
        };
        match &d.item {
            Item::Role(_) => {
                let Some(r) = self.form_role(cx) else {
                    return Vec::new();
                };
                let taken: Vec<String> = self
                    .roles
                    .iter()
                    .filter(|e| e.scope == d.scope && Some(&e.path) != d.origin.as_ref())
                    .filter_map(|e| e.item.as_ref().ok().map(|r| r.name.clone()))
                    .collect();
                validate_role(&r, &taken)
            }
            Item::Team(_) => {
                let Some(t) = self.form_team(cx) else {
                    return Vec::new();
                };
                let taken: Vec<String> = self
                    .teams
                    .iter()
                    .filter(|e| e.scope == d.scope && Some(&e.path) != d.origin.as_ref())
                    .filter_map(|e| e.item.as_ref().ok().map(|t| t.name.clone()))
                    .collect();
                validate_team(&t, &taken, &self.role_names())
            }
        }
    }

    fn dir_for(&self, scope: Scope, role: bool) -> Option<PathBuf> {
        let base = match scope {
            Scope::Global => self.data_dir.clone(),
            Scope::Project => self.project_root.clone()?,
        };
        Some(if role {
            teams::roles_dir(&base, scope)
        } else {
            teams::teams_dir(&base, scope)
        })
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.draft.clone() else { return };
        self.attempted = true;
        if !self.issues(cx).is_empty() {
            self.notice = Some(("Corrige los campos marcados antes de guardar.".into(), true));
            cx.notify();
            return;
        }
        let is_role = matches!(d.item, Item::Role(_));
        let Some(dir) = self.dir_for(d.scope, is_role) else {
            self.notice = Some(("No hay proyecto abierto para este ámbito.".into(), true));
            cx.notify();
            return;
        };
        let (name, text) = match &d.item {
            Item::Role(_) => {
                let mut r = self.form_role(cx).unwrap_or_default();
                // a role never asks for more than Delegación allows
                if let Some(p) = r.permission.clone() {
                    r.permission =
                        Some(profiles::clamp_permission(&p, &self.limits.max_permission).0);
                }
                let n = r.name.clone();
                (n, teams::role_to_toml(&r))
            }
            Item::Team(_) => {
                let t = self.form_team(cx).unwrap_or_default();
                (t.name.clone(), teams::team_to_toml(&t))
            }
        };
        let target = dir.join(format!("{}.toml", profiles::slug(&name)));
        if target.exists() && Some(&target) != d.origin.as_ref() {
            self.notice = Some((
                format!(
                    "Ya existe el archivo {}: usa otro nombre.",
                    target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                true,
            ));
            cx.notify();
            return;
        }
        let origin = d.origin;
        self.notice = Some(("Guardando…".into(), false));
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = teams::write_text(&dir, &name, &text)?;
                    if let Some(old) = origin
                        && old != path
                    {
                        let _ = std::fs::remove_file(old);
                    }
                    Ok::<_, std::io::Error>(path)
                })
                .await;
            this.update(cx, |s, cx| match result {
                Ok(path) => {
                    s.notice = Some((format!("Guardado en {}", path.display()), false));
                    if let Some(d) = s.draft.as_mut() {
                        d.origin = Some(path.clone());
                    }
                    s.reload(cx);
                    cx.emit(TeamsEvent::Saved(path));
                    cx.notify();
                }
                Err(e) => {
                    s.notice = Some((format!("No se pudo guardar: {e}"), true));
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        let Some(path) = self.draft.as_ref().and_then(|d| d.origin.clone()) else {
            self.draft = None;
            cx.notify();
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let p = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { std::fs::remove_file(&p) })
                .await;
            this.update(cx, |s, cx| {
                match result {
                    Ok(()) => {
                        s.draft = None;
                        s.notice = Some((format!("Se borró {}", path.display()), false));
                        s.reload(cx);
                        cx.emit(TeamsEvent::Deleted(path));
                    }
                    Err(e) => s.notice = Some((format!("No se pudo borrar: {e}"), true)),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn starter_path(&self, s: &Starter) -> PathBuf {
        let base = if s.is_team {
            teams::teams_dir(&self.data_dir, Scope::Global)
        } else {
            teams::roles_dir(&self.data_dir, Scope::Global)
        };
        base.join(&s.file)
    }

    pub(crate) fn ask_starters(&mut self, cx: &mut Context<Self>) {
        let missing: Vec<String> = self
            .starters
            .iter()
            .filter(|s| !self.starter_path(s).exists())
            .map(|s| s.name.clone())
            .collect();
        if self.starters.is_empty() {
            self.notice = Some((
                "No hay plantillas disponibles en esta compilación.".into(),
                true,
            ));
        } else if missing.is_empty() {
            self.notice = Some(("Las plantillas iniciales ya existen.".into(), false));
        } else {
            self.confirm = Some(Confirm::Starters(missing));
        }
        cx.notify();
    }

    fn create_starters(&mut self, cx: &mut Context<Self>) {
        let Some(Confirm::Starters(names)) = self.confirm.take() else {
            return;
        };
        let wanted: Vec<(PathBuf, String)> = self
            .starters
            .iter()
            .filter(|s| names.contains(&s.name))
            .map(|s| (self.starter_path(s), s.text.clone()))
            .collect();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut n = 0usize;
                    for (path, text) in &wanted {
                        // never overwrite what the user has
                        if !path.exists() {
                            if let Some(dir) = path.parent() {
                                std::fs::create_dir_all(dir)?;
                            }
                            std::fs::write(path, text)?;
                            n += 1;
                        }
                    }
                    Ok::<_, std::io::Error>(n)
                })
                .await;
            this.update(cx, |s, cx| {
                s.notice = Some(match result {
                    Ok(n) => (
                        format!("Se crearon {n} plantillas: edítalas o bórralas como quieras."),
                        false,
                    ),
                    Err(e) => (format!("No se pudieron crear: {e}"), true),
                });
                s.reload(cx);
            })
            .ok();
        }));
        cx.notify();
    }

    // ----- widgets ----------------------------------------------------------------------------

    fn btn(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &str,
        ghost: bool,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let this = cx.entity();
        let on = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            this.update(cx, |s, cx| f(s, cx));
        };
        if ghost {
            GhostButton::new(id, &self.theme, label.to_string())
                .on_click(on)
                .into_any_element()
        } else {
            Button::tonal(id, &self.theme, label.to_string())
                .on_click(on)
                .into_any_element()
        }
    }

    fn select(
        &mut self,
        cx: &mut Context<Self>,
        id: &'static str,
        options: Vec<(String, String, bool)>,
        selected: &str,
        f: impl Fn(&mut Self, &str, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let theme = self.theme;
        let to_opts = |o: &[(String, String, bool)]| -> Vec<SelectOption> {
            o.iter()
                .map(|(v, l, dis)| SelectOption::new(v.clone(), l.clone()).disabled(*dis))
                .collect()
        };
        let entity = match self.selects.get_mut(id) {
            Some(slot) => {
                if slot.options != options {
                    slot.options = options.clone();
                    slot.entity
                        .update(cx, |s, cx| s.set_options(to_opts(&options), cx));
                }
                slot.entity.update(cx, |s, cx| {
                    s.set_theme(theme, cx);
                    s.select_value(selected, cx);
                });
                slot.entity.clone()
            }
            None => {
                let entity = cx.new(|cx| {
                    Select::new(id, theme, cx)
                        .options(to_opts(&options))
                        .with_value(selected)
                        .width(240.0)
                });
                let sub = cx.subscribe(&entity, move |this, select, ev: &SelectEvent, cx| {
                    let SelectEvent::Changed(_) = ev;
                    if let Some(v) = select.read(cx).value().cloned() {
                        f(this, &v, cx);
                    }
                });
                self.selects.insert(
                    id,
                    SelectSlot {
                        entity: entity.clone(),
                        options,
                        _sub: sub,
                    },
                );
                entity
            }
        };
        entity.into_any_element()
    }

    fn input(&self, f: &Entity<TextField>, width: f32) -> AnyElement {
        div()
            .w(px(width))
            .max_w_full()
            .flex()
            .child(f.clone())
            .into_any_element()
    }

    fn chips(&self, cx: &mut Context<Self>, list: &'static str, items: &[String]) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut wrap = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0));
        for (i, item) in items.iter().enumerate() {
            let this = cx.entity();
            wrap = wrap.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(24.0))
                    .pl(px(9.0))
                    .pr(px(4.0))
                    .rounded(px(Radius::CHIP))
                    .bg(c.surface_3)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .child(SharedString::from(item.clone()))
                    .child(
                        div()
                            .id(SharedString::from(format!("team-chip-x-{list}-{i}")))
                            .size(px(16.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(Radius::CHIP))
                            .cursor_pointer()
                            .hover(|s| s.bg(c.surface_4))
                            .on_click(move |_, _, cx| {
                                this.update(cx, |s, cx| s.remove_item(list, i, cx))
                            })
                            .child(icon(Icon::Close, 12.0, c.muted)),
                    ),
            );
        }
        wrap.into_any_element()
    }
}

fn mono_preview(theme: &Theme, id: SharedString, text: &str) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    ScrollArea::new(id, theme)
        .w_full()
        .max_h(px(220.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(Radius::CONTROL))
        .bg(c.surface_2)
        .font_family(ty.mono_family)
        .text_size(px(ty.ui_size_sm))
        .text_color(c.text)
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}

fn agent_options() -> Vec<(String, String, bool)> {
    let mut v: Vec<(String, String, bool)> = vec![("".into(), "El del perfil".into(), false)];
    v.extend(
        DELEGATE_AGENTS
            .iter()
            .map(|(id, l)| ((*id).to_string(), (*l).to_string(), false)),
    );
    v
}

impl TeamsEditor {
    fn list_group(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut rows: Vec<AnyElement> = Vec::new();
        if !self.loaded {
            rows.push(plain_row(note(&t, "Leyendo los equipos…")).into_any_element());
        } else if self.teams.is_empty() && self.roles.is_empty() {
            rows.push(
                plain_row(note(
                    &t,
                    "Aún no hay equipos ni roles. Crea un rol con «Nuevo rol», agrúpalos en un equipo, o añade las plantillas (tester, backend, frontend, ciberseguridad, buenas prácticas) y edítalas a tu gusto.",
                ))
                .into_any_element(),
            );
        }
        let selected = self.draft.as_ref().and_then(|d| d.origin.clone());
        let list_row = |id: SharedString,
                        sel: bool,
                        invalid: bool,
                        lead: Icon,
                        title: String,
                        desc: String,
                        badge: AnyElement| {
            div()
                .id(id)
                .min_w_0()
                .px(px(10.0))
                .py(px(8.0))
                .mx(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .rounded(px(Radius::PILL))
                .cursor_pointer()
                .when(sel, |d| d.bg(c.surface_3))
                .when(!sel, |d| d.hover(|s| s.bg(c.surface_2)))
                .child(icon(
                    if invalid { Icon::Alert } else { lead },
                    16.0,
                    if invalid { c.error } else { c.muted },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(ty.ui_size_md))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if invalid { c.error } else { c.text })
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(SharedString::from(title)),
                        )
                        .child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(SharedString::from(desc)),
                        ),
                )
                .child(badge)
        };
        for (i, e) in self.teams.iter().enumerate() {
            let (title, desc, invalid) = match &e.item {
                Ok(tm) => (
                    tm.name.clone(),
                    format!(
                        "{} · {} rol{}",
                        mode_label(&tm.mode),
                        tm.roles.len(),
                        if tm.roles.len() == 1 { "" } else { "es" }
                    ),
                    false,
                ),
                Err(msg) => (
                    e.title(|t| t.name.clone()),
                    format!("Archivo con errores: {msg}"),
                    true,
                ),
            };
            let el = list_row(
                SharedString::from(format!("team-row-{i}")),
                selected.as_ref() == Some(&e.path),
                invalid,
                Icon::Delegate,
                title,
                desc,
                status_pill(&t, e.scope.label(), PillTone::Neutral).into_any_element(),
            )
            .on_click(cx.listener(move |s, _, _, cx| s.select_team(i, cx)));
            let menu_items = {
                let view = cx.entity();
                let v2 = view.clone();
                vec![
                    MenuItem::action("edit", "Editar")
                        .icon(Icon::Edit)
                        .on_select(move |_, cx| view.update(cx, |s, cx| s.select_team(i, cx))),
                    MenuItem::separator(),
                    MenuItem::action("delete", "Eliminar")
                        .icon(Icon::Trash)
                        .danger(true)
                        .on_select(move |_, cx| {
                            // Opens it and asks, like the trash button of its form.
                            v2.update(cx, |s, cx| {
                                s.select_team(i, cx);
                                s.confirm = Some(Confirm::Delete);
                                cx.notify();
                            });
                        }),
                ]
            };
            rows.push(self.row_menus.get(format!("team-{i}")).wrap(
                format!("ctx-team-row-{i}"),
                &t,
                menu_items,
                el,
            ));
        }
        let team_count = rows.len();
        let _ = team_count;
        for (i, e) in self.roles.iter().enumerate() {
            let (title, desc, invalid) = match &e.item {
                Ok(r) => (
                    r.shown_name().to_string(),
                    if r.description.trim().is_empty() {
                        r.focus.lines().next().unwrap_or("").to_string()
                    } else {
                        r.description.clone()
                    },
                    false,
                ),
                Err(msg) => (
                    e.title(|r| r.name.clone()),
                    format!("Archivo con errores: {msg}"),
                    true,
                ),
            };
            let el = list_row(
                SharedString::from(format!("role-row-{i}")),
                selected.as_ref() == Some(&e.path),
                invalid,
                Icon::Node,
                format!("Rol · {title}"),
                desc,
                status_pill(&t, e.scope.label(), PillTone::Neutral).into_any_element(),
            )
            .on_click(cx.listener(move |s, _, _, cx| s.select_role(i, cx)));
            let menu_items = {
                let view = cx.entity();
                let v2 = view.clone();
                vec![
                    MenuItem::action("edit", "Editar")
                        .icon(Icon::Edit)
                        .on_select(move |_, cx| view.update(cx, |s, cx| s.select_role(i, cx))),
                    MenuItem::separator(),
                    MenuItem::action("delete", "Eliminar")
                        .icon(Icon::Trash)
                        .danger(true)
                        .on_select(move |_, cx| {
                            // Opens it and asks, like the trash button of its form.
                            v2.update(cx, |s, cx| {
                                s.select_role(i, cx);
                                s.confirm = Some(Confirm::Delete);
                                cx.notify();
                            });
                        }),
                ]
            };
            rows.push(self.row_menus.get(format!("role-{i}")).wrap(
                format!("ctx-role-row-{i}"),
                &t,
                menu_items,
                el,
            ));
        }
        let actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .px(px(16.0))
            .py(px(6.0))
            .child(self.btn(cx, "teams-new-role", "Nuevo rol", true, |s, cx| {
                s.new_role(cx)
            }))
            .child(self.btn(
                cx,
                "teams-starters",
                "Plantillas iniciales",
                true,
                |s, cx| s.ask_starters(cx),
            ))
            .child(
                self.btn(cx, "teams-reload", "Volver a leer", true, |s, cx| {
                    s.reload(cx)
                }),
            );
        rows.push(actions.into_any_element());
        if let Some(Confirm::Starters(names)) = &self.confirm {
            let dir = teams::teams_dir(&self.data_dir, Scope::Global);
            let text = format!(
                "Se crearán {} archivos globales en {}: {}. Son ejemplos: edítalos o bórralos. No se sobrescribe nada.",
                names.len(),
                dir.display(),
                names.join(", ")
            );
            rows.push(
                plain_row(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            // the folder is a path: it breaks before a backslash, never inside a name
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(ty.ui_size_md))
                                .text_color(c.text)
                                .child(SharedString::from(text)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(self.btn(
                                    cx,
                                    "teams-starters-go",
                                    "Crear plantillas",
                                    false,
                                    |s, cx| s.create_starters(cx),
                                ))
                                .child(self.btn(
                                    cx,
                                    "teams-starters-no",
                                    "Cancelar",
                                    true,
                                    |s, cx| {
                                        s.confirm = None;
                                        cx.notify();
                                    },
                                )),
                        ),
                )
                .into_any_element(),
            );
        }
        let new_btn = self.btn(cx, "teams-new-team", "Nuevo equipo", false, |s, cx| {
            s.new_team(cx)
        });
        group_with_action(&t, "Equipos y roles", new_btn, rows).into_any_element()
    }

    fn scope_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let Some(d) = self.draft.clone() else {
            return div().into_any_element();
        };
        let this = cx.entity();
        let control = SegmentedControl::new(
            "team-scope",
            &t,
            [SharedString::from("Global"), SharedString::from("Proyecto")],
        )
        .selected(usize::from(d.scope == Scope::Project))
        .track(c.surface_2)
        .on_change(move |ix, _, cx| {
            this.update(cx, |s, cx| {
                let scope = if ix == 1 && s.project_root.is_some() {
                    Scope::Project
                } else {
                    Scope::Global
                };
                s.edit(cx, |d| d.scope = scope);
            })
        });
        let desc = if self.project_root.is_none() {
            "Global (%APPDATA%\\Selachi\\teams). Abre un proyecto para guardar equipos versionables.".to_string()
        } else {
            "Global: todos tus proyectos. Proyecto: .selachi\\teams, se puede versionar con git."
                .to_string()
        };
        row(
            &t,
            self.narrow,
            "Dónde se guarda",
            Some(desc.into()),
            control,
            None,
        )
        .into_any_element()
    }

    fn actions_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let has_origin = self.draft.as_ref().is_some_and(|d| d.origin.is_some());
        let mut col = div().flex().flex_col().gap(px(10.0));
        let mut buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .child(self.btn(cx, "team-save", "Guardar", false, |s, cx| s.save(cx)));
        if has_origin {
            buttons = buttons.child(self.btn(cx, "team-delete", "Borrar", true, |s, cx| {
                s.confirm = Some(Confirm::Delete);
                cx.notify();
            }));
        }
        buttons = buttons.child(self.btn(cx, "team-close", "Cerrar", true, |s, cx| {
            s.draft = None;
            cx.notify();
        }));
        col = col.child(buttons);
        if matches!(self.confirm, Some(Confirm::Delete)) {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.text)
                            .child("¿Borrar este archivo? No se puede deshacer."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(
                                self.btn(cx, "team-delete-go", "Borrar", false, |s, cx| {
                                    s.delete(cx)
                                }),
                            )
                            .child(self.btn(cx, "team-delete-no", "Cancelar", true, |s, cx| {
                                s.confirm = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        plain_row(col).into_any_element()
    }

    fn form_groups(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match self.draft.as_ref().map(|d| matches!(d.item, Item::Role(_))) {
            Some(true) => self.role_form(cx),
            Some(false) => self.team_form(cx),
            None => Vec::new(),
        }
    }

    fn role_form(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.theme;
        let narrow = self.narrow;
        let Some(role) = self.form_role(cx) else {
            return Vec::new();
        };
        let issues: Vec<Issue> = if self.attempted || !role.name.is_empty() {
            self.issues(cx)
        } else {
            self.issues(cx)
                .into_iter()
                .filter(|i| i.field != "name")
                .collect()
        };
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        let scope_row = self.scope_row(cx);
        let name = self.input(&self.inputs.name.clone(), 280.0);
        let label = self.input(&self.inputs.label.clone(), 280.0);
        let desc = self.input(&self.inputs.description.clone(), 420.0);
        let focus = self.input(&self.inputs.focus.clone(), 520.0);
        let output = self.input(&self.inputs.output.clone(), 520.0);
        let identity = group(
            &t,
            Some("Rol"),
            vec![
                scope_row,
                row(&t, narrow, "Nombre", Some("La clave que usan los equipos. Único en su carpeta.".into()), name, issue("name")).into_any_element(),
                row(&t, narrow, "Nombre visible", Some("Cómo aparece en el mapa y en los informes.".into()), label, None).into_any_element(),
                row(&t, narrow, "Descripción", None, desc, None).into_any_element(),
                row(&t, narrow, "Qué hace", Some("Su enfoque: qué revisa o qué cambia.".into()), focus, issue("focus")).into_any_element(),
                row(&t, narrow, "Cómo informa", Some("Formato del informe: hallazgos con severidad, archivos, parches propuestos…".into()), output, None).into_any_element(),
            ],
        );

        // when
        let when_chips = self.chips(cx, "when", &role.when);
        let when_input = self.input(&self.inputs.when.clone(), 420.0);
        let when_group = group(
            &t,
            Some("Cuándo participa"),
            vec![plain_row(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(note(&t, "Sin patrones participa siempre. Con patrones, solo si algún archivo tocado coincide (se omite si no)."))
                    .child(when_chips)
                    .child(when_input)
                    .children(issue("when").map(|m| div().text_size(px(t.typography.ui_size_sm)).text_color(t.colors.error).child(m))),
            )
            .into_any_element()],
        );

        // agent
        let agent_now = role.agent.clone().unwrap_or_default();
        let agent_sel = self.select(
            cx,
            "team-role-agent",
            agent_options(),
            &agent_now,
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.agent = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let mut profile_opts: Vec<(String, String, bool)> =
            vec![("".into(), "Ninguno".into(), false)];
        let mut names: Vec<String> = self.profiles.iter().map(|p| p.name.clone()).collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup();
        for n in &names {
            profile_opts.push((n.clone(), n.clone(), false));
        }
        let profile_now = role.profile.clone().unwrap_or_default();
        if !profile_now.is_empty() && !names.contains(&profile_now) {
            profile_opts.push((
                profile_now.clone(),
                format!("{profile_now} (no existe)"),
                false,
            ));
        }
        let profile_sel = self.select(
            cx,
            "team-role-profile",
            profile_opts,
            &profile_now,
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.profile = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let mut effort_opts: Vec<(String, String, bool)> =
            vec![("".into(), "Por defecto".into(), false)];
        effort_opts.extend(profiles::EFFORTS.iter().map(|e| {
            (
                (*e).to_string(),
                profiles::effort_label(e).to_string(),
                false,
            )
        }));
        let effort_sel = self.select(
            cx,
            "team-role-effort",
            effort_opts,
            role.effort.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.effort = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let max = self.limits.max_permission.clone();
        let mut perm_opts: Vec<(String, String, bool)> = vec![(
            "".into(),
            "El del perfil (solo lectura si no hay)".into(),
            false,
        )];
        for p in profiles::PERMISSIONS {
            let above = profiles::clamp_permission(p, &max).1;
            perm_opts.push((
                p.to_string(),
                profiles::permission_label(p).to_string(),
                above,
            ));
        }
        let perm_sel = self.select(
            cx,
            "team-role-permission",
            perm_opts,
            role.permission.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.permission = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let mut appr_opts: Vec<(String, String, bool)> =
            vec![("".into(), "El de Delegación".into(), false)];
        for a in profiles::APPROVAL_MODES {
            let above =
                profiles::approvals_rank(a) > profiles::approvals_rank(&self.limits.approvals);
            appr_opts.push((
                a.to_string(),
                profiles::approvals_label(a).to_string(),
                above,
            ));
        }
        let appr_sel = self.select(
            cx,
            "team-role-approvals",
            appr_opts,
            role.approvals.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Role(r) = &mut d.item {
                        r.approvals = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        let cmd_chips = self.chips(cx, "allowed_commands", &role.allowed_commands);
        let cmd_input = self.input(&self.inputs.command.clone(), 420.0);
        let model = self.input(&self.inputs.model.clone(), 240.0);
        let timeout = self.input(&self.inputs.timeout.clone(), 120.0);
        let budget = self.input(&self.inputs.budget.clone(), 160.0);
        let editing = role.permission.as_deref().is_some_and(|p| p != "read-only");
        let runtime = group(
            &t,
            Some("Cómo se ejecuta"),
            vec![
                row(&t, narrow, "Perfil de subagente", Some("Sus instrucciones, herramientas y límites se aplican al rol.".into()), profile_sel, issue("agent")).into_any_element(),
                row(&t, narrow, "Agente", Some("Obligatorio si no hay perfil.".into()), agent_sel, None).into_any_element(),
                row(&t, narrow, "Modelo", None, model, None).into_any_element(),
                row(&t, narrow, "Esfuerzo", None, effort_sel, None).into_any_element(),
                row(
                    &t,
                    narrow,
                    "Permiso",
                    Some(if editing {
                        "Un rol que edita trabaja siempre en su propio worktree. Nunca supera el permiso de quien lanza el equipo.".into()
                    } else {
                        "Los revisores van en solo lectura. Nunca supera el permiso de quien lanza el equipo.".into()
                    }),
                    perm_sel,
                    None,
                )
                .into_any_element(),
                row(&t, narrow, "Tiempo máximo (min)", None, timeout, issue("timeout")).into_any_element(),
                row(&t, narrow, "Presupuesto (tokens)", Some("De este rol; el equipo tiene el suyo.".into()), budget, issue("budget_tokens")).into_any_element(),
                row(&t, narrow, "Aprobación de comandos", None, appr_sel, None).into_any_element(),
                plain_row(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(note(&t, "Comandos aprobados sin preguntar con «Solo comandos permitidos»."))
                        .child(cmd_chips)
                        .child(cmd_input)
                        .children(issue("allowed_commands").map(|m| div().text_size(px(t.typography.ui_size_sm)).text_color(t.colors.error).child(m))),
                )
                .into_any_element(),
            ],
        );
        vec![
            identity.into_any_element(),
            when_group.into_any_element(),
            runtime.into_any_element(),
            self.actions_row(cx),
        ]
    }

    fn team_form(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let narrow = self.narrow;
        let Some(team) = self.form_team(cx) else {
            return Vec::new();
        };
        let issues: Vec<Issue> = if self.attempted || !team.name.is_empty() {
            self.issues(cx)
        } else {
            self.issues(cx)
                .into_iter()
                .filter(|i| i.field != "name")
                .collect()
        };
        let issue = |f: &str| -> Option<SharedString> {
            issues
                .iter()
                .find(|i| i.field == f)
                .map(|i| SharedString::from(i.message.clone()))
        };
        let scope_row = self.scope_row(cx);
        let name = self.input(&self.inputs.name.clone(), 280.0);
        let desc = self.input(&self.inputs.description.clone(), 420.0);
        let mode_ix = MODES.iter().position(|(m, _)| *m == team.mode).unwrap_or(0);
        let this = cx.entity();
        let mode_control =
            SegmentedControl::new("team-mode", &t, MODES.map(|(_, l)| SharedString::from(l)))
                .selected(mode_ix)
                .track(c.surface_2)
                .on_change(move |ix, _, cx| {
                    this.update(cx, |s, cx| {
                        s.edit(cx, |d| {
                            if let Item::Team(tm) = &mut d.item {
                                tm.mode = MODES[ix.min(2)].0.to_string();
                            }
                        })
                    })
                });
        let mode_desc = match team.mode.as_str() {
            "review" => "Un rol hace el cambio en su worktree y los demás revisan su diff después.",
            "synthesis" => {
                "Todos opinan en paralelo y un rol (o tú, el orquestador) junta los informes."
            }
            _ => "La misma tarea a todos los roles a la vez, cada uno desde su rol.",
        };
        let identity = group(
            &t,
            Some("Equipo"),
            vec![
                scope_row,
                row(&t, narrow, "Nombre", None, name, issue("name")).into_any_element(),
                row(&t, narrow, "Descripción", None, desc, None).into_any_element(),
                row(
                    &t,
                    narrow,
                    "Modo",
                    Some(mode_desc.into()),
                    mode_control,
                    None,
                )
                .into_any_element(),
            ],
        );

        // roles: toggles
        let known = self.roles_known();
        let mut chips = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0));
        if known.is_empty() {
            chips = chips.child(note(&t, "No hay roles todavía: crea uno con «Nuevo rol»."));
        }
        for (i, r) in known.iter().enumerate() {
            let on = team.roles.iter().any(|x| x.eq_ignore_ascii_case(&r.name));
            let name = r.name.clone();
            let this = cx.entity();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("team-role-toggle-{i}")))
                    .h(px(28.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::PILL))
                    .cursor_pointer()
                    .text_size(px(ty.ui_size_md))
                    .when(on, |d| d.bg(c.surface_4).text_color(c.text))
                    .when(!on, |d| {
                        d.bg(c.surface_2)
                            .text_color(c.muted)
                            .hover(|s| s.bg(c.surface_3))
                    })
                    .child(icon(
                        if on { Icon::Check } else { Icon::Plus },
                        12.0,
                        if on { c.text } else { c.muted },
                    ))
                    .child(SharedString::from(r.shown_name().to_string()))
                    .on_click(move |_, _, cx| {
                        let name = name.clone();
                        this.update(cx, |s, cx| {
                            s.edit(cx, |d| {
                                if let Item::Team(tm) = &mut d.item {
                                    if let Some(p) =
                                        tm.roles.iter().position(|x| x.eq_ignore_ascii_case(&name))
                                    {
                                        tm.roles.remove(p);
                                    } else {
                                        tm.roles.push(name);
                                    }
                                    let left = tm.roles.clone();
                                    if tm.executor.as_ref().is_some_and(|e| {
                                        !left.iter().any(|r| r.eq_ignore_ascii_case(e))
                                    }) {
                                        tm.executor = None;
                                    }
                                }
                            })
                        })
                    }),
            );
        }
        let mut role_rows: Vec<AnyElement> = vec![
            plain_row(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(note(
                        &t,
                        "Elige los roles del equipo; la tarea llega a cada uno.",
                    ))
                    .child(chips)
                    .children(issue("roles").map(|m| {
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.error)
                            .child(m)
                    })),
            )
            .into_any_element(),
        ];
        let team_roles: Vec<Role> = known
            .iter()
            .filter(|r| team.roles.iter().any(|x| x.eq_ignore_ascii_case(&r.name)))
            .cloned()
            .collect();
        if team.mode == "review" {
            let mut opts: Vec<(String, String, bool)> =
                vec![("".into(), "Elige uno".into(), false)];
            opts.extend(
                team_roles
                    .iter()
                    .map(|r| (r.name.clone(), r.shown_name().to_string(), false)),
            );
            let sel = self.select(
                cx,
                "team-executor",
                opts,
                team.executor.as_deref().unwrap_or(""),
                |s, v, cx| {
                    let v = v.to_string();
                    s.edit(cx, |d| {
                        if let Item::Team(tm) = &mut d.item {
                            tm.executor = Some(v).filter(|v| !v.is_empty());
                        }
                    });
                },
            );
            role_rows.push(
                row(
                    &t,
                    narrow,
                    "Ejecutor",
                    Some("El rol que hace el cambio; los demás revisan su diff.".into()),
                    sel,
                    issue("executor"),
                )
                .into_any_element(),
            );
        }
        let mut synth_opts: Vec<(String, String, bool)> = vec![(
            "".into(),
            "El orquestador que lanza el equipo".into(),
            false,
        )];
        synth_opts.extend(
            known
                .iter()
                .map(|r| (r.name.clone(), r.shown_name().to_string(), false)),
        );
        let synth_sel = self.select(
            cx,
            "team-synth",
            synth_opts,
            team.synthesizer.as_deref().unwrap_or(""),
            |s, v, cx| {
                let v = v.to_string();
                s.edit(cx, |d| {
                    if let Item::Team(tm) = &mut d.item {
                        tm.synthesizer = Some(v).filter(|v| !v.is_empty());
                    }
                });
            },
        );
        role_rows.push(
            row(
                &t,
                narrow,
                "Síntesis",
                Some("Quién junta los informes: conflictos, prioridades y qué aplicar. Un rol que no está en el equipo también vale.".into()),
                synth_sel,
                issue("synthesizer"),
            )
            .into_any_element(),
        );
        let roles_group = group(&t, Some("Roles"), role_rows);

        let conc = self.input(&self.inputs.concurrency.clone(), 100.0);
        let budget = self.input(&self.inputs.budget.clone(), 160.0);
        let limits = group(
            &t,
            Some("Límites"),
            vec![
                row(
                    &t,
                    narrow,
                    "A la vez",
                    Some("Roles en paralelo, sin pasar del máximo de Delegación.".into()),
                    conc,
                    issue("max_concurrent"),
                )
                .into_any_element(),
                row(
                    &t,
                    narrow,
                    "Presupuesto del equipo (tokens)",
                    Some("La suma de todos los roles; cada rol puede tener el suyo.".into()),
                    budget,
                    issue("budget_tokens"),
                )
                .into_any_element(),
            ],
        );

        // dry run
        let dry_toggle = self.btn(
            cx,
            "team-dry-run",
            if self.show_dry_run {
                "Ocultar prueba en seco"
            } else {
                "Prueba en seco"
            },
            true,
            |s, cx| {
                s.show_dry_run = !s.show_dry_run;
                cx.notify();
            },
        );
        let mut dry_rows: Vec<AnyElement> = Vec::new();
        if self.show_dry_run {
            let task = self.inputs.task.read(cx).text().to_string();
            let runs = teams::dry_run(&team, &known, &self.profiles, &task, &self.limits);
            dry_rows.push(plain_row(
                div().flex().flex_col().gap(px(8.0))
                    .child(note(&t, "La tarea de prueba. No se ejecuta nada: ves lo que recibiría cada rol y los límites que aplicarían."))
                    .child(self.input(&self.inputs.task.clone(), 520.0)),
            ).into_any_element());
            if runs.is_empty() {
                dry_rows.push(plain_row(note(&t, "Elige al menos un rol.")).into_any_element());
            }
            for r in &runs {
                dry_rows.push(plain_row(self.dry_run_card(r)).into_any_element());
            }
            if team.mode == "synthesis" && team.synthesizer.is_none() {
                dry_rows.push(plain_row(note(&t, "Síntesis: la hace el orquestador que lanza el equipo; recibe los informes juntos, sin una ejecución extra.")).into_any_element());
            }
        }
        let dry = group_with_action(&t, "Prueba en seco", dry_toggle, dry_rows);
        vec![
            identity.into_any_element(),
            roles_group.into_any_element(),
            limits.into_any_element(),
            dry.into_any_element(),
            self.actions_row(cx),
        ]
    }

    fn dry_run_card(&self, r: &RoleDryRun) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let line = |label: &str, value: String| -> AnyElement {
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(130.0))
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(label.to_string())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.text)
                        .child(SharedString::from(value)),
                )
                .into_any_element()
        };
        let e = &r.effective;
        let mut col = div().flex().flex_col().gap(px(6.0)).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(ty.ui_size_md))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child(SharedString::from(r.label.clone())),
                )
                .when(!r.phase.is_empty(), |d| {
                    d.child(status_pill(&t, r.phase, PillTone::Neutral))
                }),
        );
        col = col
            .child(line(
                "Permiso",
                profiles::permission_label(&e.permission).to_string(),
            ))
            .child(line(
                "Worktree",
                if e.worktree { "sí, propio" } else { "no" }.to_string(),
            ))
            .child(line(
                "Tiempo máximo",
                crate::delegation_ui::minutes_text(e.timeout_secs) + " min",
            ))
            .child(line(
                "Presupuesto",
                e.budget_tokens
                    .map_or("el de Delegación".to_string(), |b| format!("{b} tokens")),
            ))
            .child(line(
                "Aprobación",
                profiles::approvals_label(&e.approvals).to_string(),
            ));
        for n in e.notes.iter().chain(r.notes.iter()) {
            col = col.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(format!("· {n}"))),
            );
        }
        col = col.child(mono_preview(
            &t,
            SharedString::from(format!("team-dry-prompt-{}", r.role)),
            &r.prompt,
        ));
        col.into_any_element()
    }
}

impl Render for TeamsEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        self.ensure_loaded(cx);
        let list = self.list_group(cx);
        let mut col = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(20.0))
            .child(list);
        if let Some((text, err)) = self.notice.clone() {
            col = col.child(ui::banner(
                &t,
                if err { Icon::Alert } else { Icon::Check },
                if err { "No se pudo" } else { "Listo" },
                &text,
                None,
            ));
        }
        col.children(self.form_groups(cx))
    }
}
