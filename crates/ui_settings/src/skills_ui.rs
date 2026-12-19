//! Ajustes › Skills: every skill of the project, the user and the installed plugins, with a
//! three-state control (Activa / Solo nombre / Desactivada) written to Claude Code's
//! `skillOverrides` setting in the chosen scope.
//!
//! * `Este proyecto` edits `<project>/.claude/settings.local.json`.
//! * `Global` edits `~/.claude/settings.json`.
//!
//! Plugin skills are listed read-only (Claude ignores `skillOverrides` for them). The list is
//! virtualized ([`VirtualList`]) so hundreds of skills stay cheap to render.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, div,
    px,
};
use theme::Theme;
use ui_kit::{Button, SegmentedControl, VirtualList};

use crate::skill_overrides::{self, SkillState};
use crate::skills::{self, SkillItem};
use crate::ui::{self, PillTone, plain_row, row, status_pill};
use crate::view::SettingsView;

/// Height of one skill row in the virtualized list.
pub(crate) const SKILL_ROW_HEIGHT: f32 = 60.0;
/// Maximum height of the list before it scrolls inside the settings page.
const LIST_MAX_HEIGHT: f32 = 420.0;

/// The note under the section (exact copy).
pub const SKILLS_NOTE: &str =
    "Solo aplica a Claude. Los cambios se aplican en la siguiente sesión del agente.";
/// Why plugin skills have no control.
pub const PLUGIN_NOTE: &str =
    "Las skills de plugins no se ven afectadas por estos ajustes: se gestionan desde sus plugins.";

const SCOPE_PROJECT: &str = "Este proyecto";
const SCOPE_GLOBAL: &str = "Global";
const STATE_LABELS: [&str; 3] = ["Activa", "Solo nombre", "Desactivada"];

/// Where the overrides are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillScope {
    /// `<project>/.claude/settings.local.json`.
    Project,
    /// `~/.claude/settings.json`.
    Global,
}

impl SkillScope {
    fn label(self) -> &'static str {
        match self {
            SkillScope::Project => SCOPE_PROJECT,
            SkillScope::Global => SCOPE_GLOBAL,
        }
    }
}

fn state_index(state: SkillState) -> usize {
    match state {
        SkillState::On => 0,
        SkillState::NameOnly => 1,
        SkillState::UserInvocableOnly | SkillState::Off => 2,
    }
}

fn state_from_segment(ix: usize) -> SkillState {
    match ix {
        0 => SkillState::On,
        1 => SkillState::NameOnly,
        _ => SkillState::Off,
    }
}

/// Data of the Skills section (scanned once when the section is first opened).
pub(crate) struct SkillsState {
    pub project_root: Option<PathBuf>,
    /// The Claude config folder (`~/.claude`), where user skills/plugins and `settings.json` live.
    pub claude_dir: Option<PathBuf>,
    pub scope: SkillScope,
    pub loaded: bool,
    pub entries: Vec<SkillItem>,
    pub project_states: BTreeMap<String, SkillState>,
    pub global_states: BTreeMap<String, SkillState>,
    pub error: Option<String>,
}

impl SkillsState {
    pub(crate) fn new(project_root: Option<PathBuf>, claude_dir: Option<PathBuf>) -> Self {
        let claude_dir = claude_dir.or_else(|| skills::home_dir().map(|h| h.join(".claude")));
        let scope = if project_root.is_some() {
            SkillScope::Project
        } else {
            SkillScope::Global
        };
        Self {
            project_root,
            claude_dir,
            scope,
            loaded: false,
            entries: Vec::new(),
            project_states: BTreeMap::new(),
            global_states: BTreeMap::new(),
            error: None,
        }
    }

    pub(crate) fn project_settings_path(&self) -> Option<PathBuf> {
        self.project_root
            .as_ref()
            .map(|root| root.join(".claude").join("settings.local.json"))
    }

    pub(crate) fn global_settings_path(&self) -> Option<PathBuf> {
        self.claude_dir
            .as_ref()
            .map(|dir| dir.join("settings.json"))
    }

    fn scope_states(&self, scope: SkillScope) -> &BTreeMap<String, SkillState> {
        match scope {
            SkillScope::Project => &self.project_states,
            SkillScope::Global => &self.global_states,
        }
    }

    fn scope_states_mut(&mut self, scope: SkillScope) -> &mut BTreeMap<String, SkillState> {
        match scope {
            SkillScope::Project => &mut self.project_states,
            SkillScope::Global => &mut self.global_states,
        }
    }

    /// The value written in `scope` for `name` (absent = `On`).
    pub(crate) fn state_for(&self, scope: SkillScope, name: &str) -> SkillState {
        self.scope_states(scope)
            .get(name)
            .copied()
            .unwrap_or(SkillState::On)
    }
}

impl SettingsView {
    /// Reads the skills and both settings files once, the first time Skills is opened.
    pub(crate) fn ensure_skills(&mut self, cx: &mut Context<Self>) {
        if self.skills.loaded {
            return;
        }
        self.skills.loaded = true;
        let claude_dir = self.skills.claude_dir.clone();
        let project_root = self.skills.project_root.clone();
        let home = claude_dir
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(skills::home_dir);
        self.skills.entries = skills::scan_skills(
            project_root.as_deref(),
            home.as_deref(),
            claude_dir.as_deref(),
        );
        let mut errors = Vec::new();
        if let Some(path) = self.skills.project_settings_path() {
            match skill_overrides::read_states(&path) {
                Ok(states) => self.skills.project_states = states,
                Err(e) => errors.push(e),
            }
        }
        if let Some(path) = self.skills.global_settings_path() {
            match skill_overrides::read_states(&path) {
                Ok(states) => self.skills.global_states = states,
                Err(e) => errors.push(e),
            }
        }
        self.skills.error = (!errors.is_empty()).then(|| errors.join(" · "));
        cx.notify();
    }

    pub(crate) fn set_skills_scope(&mut self, scope: SkillScope, cx: &mut Context<Self>) {
        self.skills.scope = scope;
        self.skills.error = None;
        cx.notify();
    }

    pub(crate) fn set_skill_state(
        &mut self,
        name: &str,
        state: SkillState,
        scope: SkillScope,
        cx: &mut Context<Self>,
    ) {
        self.apply_skill_changes(scope, &[(name.to_string(), state)], cx);
    }

    /// "Desactivar todas las de usuario": every user skill (`~/.claude/skills`) to `off`.
    pub(crate) fn disable_user_skills(&mut self, scope: SkillScope, cx: &mut Context<Self>) {
        let changes: Vec<(String, SkillState)> = self
            .skills
            .entries
            .iter()
            .filter(|e| e.origin == skills::SkillOrigin::User)
            .map(|e| (e.name.clone(), SkillState::Off))
            .collect();
        self.apply_skill_changes(scope, &changes, cx);
    }

    /// "Activar todas": every non-plugin skill back to `on` (removes its override key).
    pub(crate) fn enable_all_skills(&mut self, scope: SkillScope, cx: &mut Context<Self>) {
        let changes: Vec<(String, SkillState)> = self
            .skills
            .entries
            .iter()
            .filter(|e| !e.origin.is_plugin())
            .map(|e| (e.name.clone(), SkillState::On))
            .collect();
        self.apply_skill_changes(scope, &changes, cx);
    }

    fn apply_skill_changes(
        &mut self,
        scope: SkillScope,
        changes: &[(String, SkillState)],
        cx: &mut Context<Self>,
    ) {
        let path = match scope {
            SkillScope::Project => self.skills.project_settings_path(),
            SkillScope::Global => self.skills.global_settings_path(),
        };
        let Some(path) = path else {
            self.skills.error = Some(match scope {
                SkillScope::Project => {
                    "No hay un proyecto abierto: abre una pestaña en un proyecto o usa «Global»."
                        .to_string()
                }
                SkillScope::Global => {
                    "No se encontró la carpeta de configuración de Claude (~/.claude).".to_string()
                }
            });
            cx.notify();
            return;
        };
        match skill_overrides::set_states(&path, changes) {
            Ok(()) => {
                self.skills.error = None;
                let states = self.skills.scope_states_mut(scope);
                for (name, state) in changes {
                    if *state == SkillState::On {
                        states.remove(name);
                    } else {
                        states.insert(name.clone(), *state);
                    }
                }
            }
            Err(e) => self.skills.error = Some(e),
        }
        cx.notify();
    }

    pub(crate) fn skills_section(
        &mut self,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let scope = self.skills.scope;
        let scope_ix = match scope {
            SkillScope::Project => 0,
            SkillScope::Global => 1,
        };
        let scope_control = self.segmented(
            cx,
            "skills-scope",
            [SCOPE_PROJECT, SCOPE_GLOBAL],
            scope_ix,
            |s, ix, cx| {
                let scope = if ix == 0 {
                    SkillScope::Project
                } else {
                    SkillScope::Global
                };
                if scope == SkillScope::Project && s.skills.project_root.is_none() {
                    s.skills.error = Some(
                        "No hay un proyecto abierto: abre una pestaña en un proyecto o usa «Global»."
                            .to_string(),
                    );
                    cx.notify();
                    return;
                }
                s.set_skills_scope(scope, cx);
            },
        );
        let scope_path = match scope {
            SkillScope::Project => self.skills.project_settings_path(),
            SkillScope::Global => self.skills.global_settings_path(),
        };
        let path_text = scope_path
            .as_ref()
            .map(|p| format!("Se escribe en {}.", p.display()))
            .unwrap_or_else(|| "No se encontró la carpeta de configuración de Claude.".into());
        let scope_desc: SharedString = format!(
            "Cada fila muestra el valor efectivo de este ámbito ({}). {path_text}",
            scope.label()
        )
        .into();

        let search = self.field(
            "skills_search",
            |_| String::new(),
            "Buscar por nombre o descripción…",
            false,
            cx,
        );
        let query = self.field_text("skills_search", cx).trim().to_lowercase();
        let states = self.skills.scope_states(scope).clone();
        let total = self.skills.entries.len();
        let off = self
            .skills
            .entries
            .iter()
            .filter(|e| {
                !e.origin.is_plugin() && self.skills.state_for(scope, &e.name) == SkillState::Off
            })
            .count();
        let filtered: Vec<SkillItem> = self
            .skills
            .entries
            .iter()
            .filter(|e| {
                query.is_empty()
                    || e.name.to_lowercase().contains(&query)
                    || e.description.to_lowercase().contains(&query)
                    || e.origin.badge().to_lowercase().contains(&query)
                    || e.plugin
                        .as_deref()
                        .is_some_and(|p| p.to_lowercase().contains(&query))
            })
            .cloned()
            .collect();
        let user_count = self
            .skills
            .entries
            .iter()
            .filter(|e| e.origin == skills::SkillOrigin::User)
            .count();
        let toggleable = self
            .skills
            .entries
            .iter()
            .filter(|e| !e.origin.is_plugin())
            .count();

        let counter = format!(
            "{total} {} · {off} desactivadas",
            if total == 1 { "skill" } else { "skills" }
        );
        let disable_user =
            Button::tonal("skills-disable-user", &t, "Desactivar todas las de usuario")
                .disabled(user_count == 0)
                .on_click(cx.listener(|s, _, _, cx| {
                    let scope = s.skills.scope;
                    s.disable_user_skills(scope, cx);
                }));
        let enable_all = Button::tonal("skills-enable-all", &t, "Activar todas")
            .disabled(toggleable == 0)
            .on_click(cx.listener(|s, _, _, cx| {
                let scope = s.skills.scope;
                s.enable_all_skills(scope, cx);
            }));
        let controls = plain_row(
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(px(10.0))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .child(div().w(px(340.0)).max_w_full().flex_none().child(search)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .child(SharedString::from(counter)),
                        )
                        .child(disable_user)
                        .child(enable_all),
                ),
        )
        .into_any_element();

        let mut blocks: Vec<AnyElement> = Vec::new();
        blocks.push(
            ui::group(
                &t,
                Some("Ajustes"),
                vec![
                    row(&t, narrow, "Ámbito", Some(scope_desc), scope_control, None)
                        .into_any_element(),
                    controls,
                ],
            )
            .into_any_element(),
        );
        if let Some(err) = self.skills.error.clone() {
            blocks.push(
                div()
                    .px(px(4.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.error)
                    .child(SharedString::from(err))
                    .into_any_element(),
            );
        }

        let list_group = if self.skills.entries.is_empty() {
            ui::group(
                &t,
                Some("Listado"),
                vec![
                    plain_row(ui::note(
                        &t,
                        "No se encontraron skills en este proyecto ni en tu usuario.",
                    ))
                    .into_any_element(),
                ],
            )
        } else if filtered.is_empty() {
            ui::group(
                &t,
                Some("Listado"),
                vec![
                    plain_row(ui::note(
                        &t,
                        format!("Ninguna skill coincide con «{}».", query.trim()),
                    ))
                    .into_any_element(),
                ],
            )
        } else {
            let entries = Rc::new(filtered);
            let states = Rc::new(states);
            let count = entries.len();
            let height = (count as f32 * SKILL_ROW_HEIGHT).min(LIST_MAX_HEIGHT);
            let view = cx.entity();
            let theme = t;
            let list = VirtualList::new(
                "skills-list",
                count,
                SKILL_ROW_HEIGHT,
                move |range, _, _| {
                    range
                        .map(|ix| {
                            let item = &entries[ix];
                            let state = if item.origin.is_plugin() {
                                SkillState::On
                            } else {
                                states.get(&item.name).copied().unwrap_or(SkillState::On)
                            };
                            skill_row(&theme, view.clone(), item, state, scope)
                        })
                        .collect::<Vec<AnyElement>>()
                },
            )
            .w_full()
            .h(px(height))
            .show_position_pill(false);
            ui::group(&t, Some("Listado"), vec![list.into_any_element()])
        };
        blocks.push(list_group.into_any_element());
        blocks.push(ui::note(&t, SKILLS_NOTE).into_any_element());
        blocks.push(ui::note(&t, PLUGIN_NOTE).into_any_element());
        blocks
    }
}

/// One row of the list: name + origin badge, one-line description with ellipsis, and the
/// three-state control (or "Solo lectura" for plugin skills).
fn skill_row(
    theme: &Theme,
    view: Entity<SettingsView>,
    item: &SkillItem,
    state: SkillState,
    scope: SkillScope,
) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    let name_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .min_w_0()
        .w_full()
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(ty.ui_size_md))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.text)
                .child(SharedString::from(item.name.clone())),
        )
        .child(
            div()
                .flex_none()
                .child(status_pill(theme, item.origin.badge(), PillTone::Neutral)),
        );
    let mut text = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(name_row);
    let description = item.description.trim();
    if !description.is_empty() {
        text = text.child(
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(SharedString::from(description.to_string())),
        );
    }
    let control: AnyElement = if item.origin.is_plugin() {
        div()
            .flex_none()
            .whitespace_nowrap()
            .text_size(px(ty.ui_size_xs))
            .text_color(c.muted)
            .child(SharedString::from("Solo lectura"))
            .into_any_element()
    } else {
        let name = item.name.clone();
        let seg = SegmentedControl::new(format!("skill-state-{name}"), theme, STATE_LABELS)
            .compact(true)
            .selected(state_index(state))
            .track(theme.colors.surface_2)
            .on_change(move |ix, _, cx| {
                let state = state_from_segment(ix);
                view.update(cx, |s, cx| {
                    s.set_skill_state(&name, state, scope, cx);
                });
            });
        div().flex_none().child(seg).into_any_element()
    };
    div()
        .h(px(SKILL_ROW_HEIGHT))
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .child(text)
        .child(control)
        .into_any_element()
}
