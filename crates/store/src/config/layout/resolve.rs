use super::presets::{BuiltinPreset, PresetId};
use super::types::*;
use super::wireframe::{wireframe, WireRect};
use crate::config::{panel_spec, Config, Panels};
use crate::paths::normalize_key;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// serde adapter: `Option<PanelId>` <-> string (`"none"` = no panel).
mod slot {
    use super::super::types::PanelId;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<PanelId>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(v.as_ref().map_or("none", PanelId::as_str))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PanelId>, D::Error> {
        Ok(PanelId::parse_slot(&String::deserialize(d)?))
    }
}

/// Same, for an override (`None` = not overridden, `Some(None)` = force hidden).
mod slot_override {
    use super::slot;
    use super::super::types::PanelId;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Option<PanelId>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(inner) => slot::serialize(inner, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<PanelId>>, D::Error> {
        Ok(Some(PanelId::parse_slot(&String::deserialize(d)?)))
    }
}

// ---------------------------------------------------------------------------
// Resolved layout
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarLayout {
    pub side: SidebarSide,
    /// Clamped to [`SIDEBAR_MIN_WIDTH`]..=[`SIDEBAR_MAX_WIDTH`].
    pub width_px: u16,
    /// Ordered; a section that is absent is off.
    pub sections: Vec<SidebarSection>,
    pub group_by: GroupBy,
    /// Unified sidebar: "Nueva pestaña" and "Buscar" at the top.
    pub show_actions: bool,
    /// Unified sidebar: a row of small buttons, one per registered panel.
    pub panel_icons: bool,
    /// Unified sidebar: the tabs are rows nested inside their space (project / worktree).
    pub nested_tabs: bool,
    /// Unified sidebar: compact usage meter and the settings button at the bottom.
    pub footer_usage: bool,
    /// Unified sidebar: the «Lanzador» list under each project. Filled from the top-level
    /// `[sidebar] show_launchers` (not from the layout overrides); the sidebar paints it only
    /// when it is on.
    pub show_launchers: bool,
    /// Rows show the model (and the branch) as a second line.
    pub row_model: bool,
    /// Rows show the elapsed time.
    pub row_time: bool,
}

impl Default for SidebarLayout {
    fn default() -> Self {
        Self {
            side: SidebarSide::Hidden,
            width_px: 240,
            sections: vec![SidebarSection::Projects],
            group_by: GroupBy::None,
            show_actions: false,
            panel_icons: false,
            nested_tabs: false,
            footer_usage: false,
            show_launchers: false,
            row_model: true,
            row_time: true,
        }
    }
}

/// The titlebar's right side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TitlebarLayout {
    /// Buttons at the right of the titlebar, in order: ids of right panels (`"git"`, `"files"`,
    /// `"procs"`, `"usage"`, `"attention"`...) plus `"review"` (opens the review tab) and
    /// `"layout"` (the layout popover). Ids nobody registered are skipped when drawing.
    pub panel_buttons: Vec<PanelId>,
}

impl Default for TitlebarLayout {
    /// Only the layout popover button: the classic presets keep their rail for the panels.
    fn default() -> Self {
        Self {
            panel_buttons: vec![PanelId::new(panel_ids::LAYOUT)],
        }
    }
}

impl TitlebarLayout {
    /// Every button of [`DEFAULT_TITLEBAR_BUTTONS`] (the unified preset).
    pub fn all_buttons() -> Self {
        Self {
            panel_buttons: DEFAULT_TITLEBAR_BUTTONS.iter().map(PanelId::new).collect(),
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.panel_buttons.iter().any(|p| p.as_str() == id)
    }
}

/// A complete, concrete layout: what the shell renders. Defaults equal the
/// `terminal` preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedLayout {
    pub tabs_position: TabsPosition,
    /// With `tabs_position = sidebar`: also draw the tab strip along the top ("Pestañas arriba
    /// también"). Off by default: the sidebar is then the only list of tabs.
    #[serde(default)]
    pub tabs_also_top: bool,
    pub sidebar: SidebarLayout,
    pub titlebar: TitlebarLayout,
    pub rail: RailVisibility,
    /// Id of the panel docked on the right; `None` = no right panel.
    #[serde(with = "slot")]
    pub right_panel: Option<PanelId>,
    pub bottom_bar: BottomBar,
    pub splits: Splits,
    pub density: Density,
    /// 0 (opaque) ..= 100 (most translucent) sidebar (Mica/Acrylic).
    pub sidebar_translucency: u8,
    pub breadcrumb: bool,
    pub reduced_motion: bool,
    /// Zen mode: the chrome is hidden and revealed on edge hover. Forces the
    /// sidebar, rail and bottom bar hidden; tabs (if not `hidden`) are only
    /// shown while revealed.
    pub zen: bool,
}

impl Default for ResolvedLayout {
    fn default() -> Self {
        Self::builtin(BuiltinPreset::Terminal)
    }
}

impl ResolvedLayout {
    /// The built-in preset table (see docs/PLAN.md §17).
    pub fn builtin(preset: BuiltinPreset) -> Self {
        use SidebarSection as S;
        let base = ResolvedLayout {
            tabs_position: TabsPosition::Top,
            tabs_also_top: false,
            sidebar: SidebarLayout::default(),
            titlebar: TitlebarLayout::default(),
            rail: RailVisibility::Visible,
            right_panel: None,
            bottom_bar: BottomBar::Compact,
            splits: Splits::Single,
            density: Density::Comfortable,
            sidebar_translucency: 0,
            breadcrumb: false,
            reduced_motion: false,
            zen: false,
        };
        let sidebar = |width_px, sections: &[S], group_by| SidebarLayout {
            side: SidebarSide::Left,
            width_px,
            sections: sections.to_vec(),
            group_by,
            ..SidebarLayout::default()
        };
        match preset {
            BuiltinPreset::Terminal => base,
            BuiltinPreset::Espacios => ResolvedLayout {
                // The tabs live in the sidebar (its "Pestañas" section): a strip on top would
                // list them a second time.
                tabs_position: TabsPosition::Sidebar,
                sidebar: sidebar(240, &[S::Spaces, S::Projects, S::Agents], GroupBy::Project),
                splits: Splits::TwoVertical,
                ..base
            },
            BuiltinPreset::Orquestador => ResolvedLayout {
                tabs_position: TabsPosition::Sidebar,
                sidebar: sidebar(
                    300,
                    &[S::Projects, S::Worktrees, S::Agents],
                    GroupBy::Project,
                ),
                bottom_bar: BottomBar::Full,
                splits: Splits::OneAndTwoStacked,
                density: Density::Compact,
                ..base
            },
            BuiltinPreset::Chat => ResolvedLayout {
                tabs_position: TabsPosition::Sidebar,
                sidebar: sidebar(280, &[S::Threads, S::Projects], GroupBy::Status),
                rail: RailVisibility::Hidden,
                right_panel: Some(PanelId::new(panel_ids::CONTEXT)),
                ..base
            },
            BuiltinPreset::Zen => ResolvedLayout {
                rail: RailVisibility::Hidden,
                bottom_bar: BottomBar::Hidden,
                zen: true,
                ..base
            },
            BuiltinPreset::EspaciosUnificados => ResolvedLayout {
                tabs_position: TabsPosition::Sidebar,
                sidebar: SidebarLayout {
                    show_actions: true,
                    // The panel buttons live at the right of the titlebar; the icon row of the
                    // sidebar would show them twice (still configurable).
                    panel_icons: false,
                    nested_tabs: true,
                    footer_usage: true,
                    ..sidebar(260, &[S::Spaces], GroupBy::Project)
                },
                titlebar: TitlebarLayout::all_buttons(),
                rail: RailVisibility::Hidden,
                breadcrumb: false,
                ..base
            },
        }
    }

    /// Whether the sidebar paints tabs as rows: nested in its spaces (`nested_tabs`, whatever
    /// `tabs_position` says) or in its own section when `tabs_position = sidebar`.
    pub fn tabs_in_sidebar_rows(&self) -> bool {
        self.sidebar.nested_tabs || self.tabs_position == TabsPosition::Sidebar
    }

    /// Whether the tab strip along the top of the main area is drawn. `sidebar_visible` is
    /// whether the sidebar column is on screen; `narrow` is the xs breakpoint.
    ///
    /// The tabs are never listed twice: while the visible sidebar paints them as rows the strip
    /// stays off, except for the explicit "Pestañas arriba también" copy of a plain sidebar
    /// (`tabs_position = sidebar`). Without such rows the strip shows for `tabs_position = top`,
    /// and on narrow windows always (so a hidden sidebar never leaves the tabs unreachable).
    pub fn tab_strip_shown(&self, sidebar_visible: bool, narrow: bool) -> bool {
        if sidebar_visible && self.tabs_in_sidebar_rows() {
            return self.tabs_also_top
                && self.tabs_position == TabsPosition::Sidebar
                && !self.sidebar.nested_tabs;
        }
        self.tabs_position == TabsPosition::Top || narrow
    }

    /// Drops the references to panels that are switched off: a right panel that is disabled
    /// falls back to "Ninguno" and its titlebar buttons disappear. Configured ids that are not
    /// panels of this version (a plugin of another install) are left alone.
    pub fn drop_disabled_panels(&mut self, panels: &Panels) {
        if let Some(id) = &self.right_panel {
            if panel_spec(id.as_str()).is_some() && !panels.enabled(id.as_str()) {
                self.right_panel = None;
            }
        }
        self.titlebar
            .panel_buttons
            .retain(|id| panel_spec(id.as_str()).is_none() || panels.enabled(id.as_str()));
    }

    /// Preset by id. A [`PresetId::Custom`] cannot be resolved without the
    /// config and falls back to `terminal`; use [`LayoutConfig::resolve`] for those.
    pub fn preset(id: &PresetId) -> Self {
        match id {
            PresetId::Builtin(b) => Self::builtin(*b),
            PresetId::Custom(_) => Self::default(),
        }
    }

    /// Correct invalid combinations in place and describe each correction.
    ///
    /// * `width_px` and `sidebar_translucency` are clamped; duplicate sections removed.
    /// * `zen`: sidebar, rail and bottom bar are forced hidden and tabs cannot be
    ///   in the (hidden) sidebar.
    /// * otherwise: `tabs_position = sidebar` needs a visible sidebar (forced
    ///   `left`), and a hidden rail needs a visible sidebar (else the rail is
    ///   forced visible so the window is never left without navigation).
    /// * a visible sidebar with no sections gets `projects`.
    pub fn normalize(&mut self) -> Vec<String> {
        let mut w = Vec::new();
        let sb = &mut self.sidebar;

        let width = sb.width_px.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        if width != sb.width_px {
            w.push(format!(
                "sidebar.width_px = {} is outside {SIDEBAR_MIN_WIDTH}..={SIDEBAR_MAX_WIDTH}; using {width}",
                sb.width_px
            ));
            sb.width_px = width;
        }
        if self.sidebar_translucency > TRANSLUCENCY_MAX {
            w.push(format!(
                "sidebar_translucency = {} is outside 0..={TRANSLUCENCY_MAX}; using {TRANSLUCENCY_MAX}",
                self.sidebar_translucency
            ));
            self.sidebar_translucency = TRANSLUCENCY_MAX;
        }
        let mut buttons: Vec<PanelId> = Vec::with_capacity(self.titlebar.panel_buttons.len());
        for b in &self.titlebar.panel_buttons {
            if b.as_str().is_empty() || b.as_str() == "none" {
                continue;
            }
            if buttons.contains(b) {
                w.push(format!(
                    "titlebar.panel_buttons lists \"{}\" more than once; keeping the first",
                    b.as_str()
                ));
            } else {
                buttons.push(b.clone());
            }
        }
        self.titlebar.panel_buttons = buttons;
        let mut seen = Vec::with_capacity(sb.sections.len());
        for s in &sb.sections {
            if seen.contains(s) {
                w.push(format!(
                    "sidebar.sections lists {s:?} more than once; keeping the first"
                ));
            } else {
                seen.push(*s);
            }
        }
        sb.sections = seen;

        if self.zen {
            // Zen means "chrome hidden", so this is enforced silently; set
            // `zen = false` to get the zones back.
            sb.side = SidebarSide::Hidden;
            self.rail = RailVisibility::Hidden;
            self.bottom_bar = BottomBar::Hidden;
            if self.tabs_position == TabsPosition::Sidebar {
                self.tabs_position = TabsPosition::Top;
            }
        } else {
            if self.tabs_position == TabsPosition::Sidebar && sb.side == SidebarSide::Hidden {
                w.push("tabs_position = \"sidebar\" needs a visible sidebar; sidebar.side set to \"left\"".into());
                sb.side = SidebarSide::Left;
            }
            if self.rail == RailVisibility::Hidden && sb.side == SidebarSide::Hidden {
                w.push("rail = \"hidden\" needs a visible sidebar; rail set to \"visible\"".into());
                self.rail = RailVisibility::Visible;
            }
        }
        if sb.side != SidebarSide::Hidden && sb.sections.is_empty() {
            w.push("the sidebar has no sections; showing \"projects\"".into());
            sb.sections.push(SidebarSection::Projects);
        }
        w
    }

    /// Zones for a preset thumbnail. See [`wireframe`].
    pub fn wireframe(&self) -> Vec<WireRect> {
        wireframe(self)
    }
}

// ---------------------------------------------------------------------------
// Overrides
// ---------------------------------------------------------------------------

/// Sparse sidebar changes. Absent fields keep the preset's value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side: Option<SidebarSide>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_px: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sections: Option<Vec<SidebarSection>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<GroupBy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_icons: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nested_tabs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footer_usage: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_model: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_time: Option<bool>,
}

impl SidebarOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Sparse titlebar changes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TitlebarOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_buttons: Option<Vec<PanelId>>,
}

impl TitlebarOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Sparse changes on top of a preset: only what the user touched is stored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tabs_position: Option<TabsPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tabs_also_top: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar: Option<SidebarOverrides>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub titlebar: Option<TitlebarOverrides>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rail: Option<RailVisibility>,
    /// `Some(None)` forces the panel off (`right_panel = "none"`).
    #[serde(skip_serializing_if = "Option::is_none", with = "slot_override")]
    pub right_panel: Option<Option<PanelId>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottom_bar: Option<BottomBar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub splits: Option<Splits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub density: Option<Density>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar_translucency: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub breadcrumb: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduced_motion: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zen: Option<bool>,
}

impl LayoutOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Write every field that is set into `layout` (no validation).
    pub fn apply(&self, layout: &mut ResolvedLayout) {
        if let Some(v) = self.tabs_position {
            layout.tabs_position = v;
        }
        if let Some(v) = self.tabs_also_top {
            layout.tabs_also_top = v;
        }
        if let Some(sb) = &self.sidebar {
            if let Some(v) = sb.side {
                layout.sidebar.side = v;
            }
            if let Some(v) = sb.width_px {
                layout.sidebar.width_px = v;
            }
            if let Some(v) = &sb.sections {
                layout.sidebar.sections = v.clone();
            }
            if let Some(v) = sb.group_by {
                layout.sidebar.group_by = v;
            }
            let flags = [
                (sb.show_actions, &mut layout.sidebar.show_actions),
                (sb.panel_icons, &mut layout.sidebar.panel_icons),
                (sb.nested_tabs, &mut layout.sidebar.nested_tabs),
                (sb.footer_usage, &mut layout.sidebar.footer_usage),
                (sb.row_model, &mut layout.sidebar.row_model),
                (sb.row_time, &mut layout.sidebar.row_time),
            ];
            for (v, slot) in flags {
                if let Some(v) = v {
                    *slot = v;
                }
            }
        }
        if let Some(v) = self
            .titlebar
            .as_ref()
            .and_then(|t| t.panel_buttons.as_ref())
        {
            layout.titlebar.panel_buttons = v.clone();
        }
        if let Some(v) = self.rail {
            layout.rail = v;
        }
        if let Some(v) = &self.right_panel {
            layout.right_panel = v.clone();
        }
        if let Some(v) = self.bottom_bar {
            layout.bottom_bar = v;
        }
        if let Some(v) = self.splits {
            layout.splits = v;
        }
        if let Some(v) = self.density {
            layout.density = v;
        }
        if let Some(v) = self.sidebar_translucency {
            layout.sidebar_translucency = v;
        }
        if let Some(v) = self.breadcrumb {
            layout.breadcrumb = v;
        }
        if let Some(v) = self.reduced_motion {
            layout.reduced_motion = v;
        }
        if let Some(v) = self.zen {
            layout.zen = v;
        }
    }

    /// The smallest set of overrides that turns `base` into `target`.
    pub fn diff(base: &ResolvedLayout, target: &ResolvedLayout) -> Self {
        fn changed<T: PartialEq + Clone>(a: &T, b: &T) -> Option<T> {
            (a != b).then(|| b.clone())
        }
        let sidebar = SidebarOverrides {
            side: changed(&base.sidebar.side, &target.sidebar.side),
            width_px: changed(&base.sidebar.width_px, &target.sidebar.width_px),
            sections: changed(&base.sidebar.sections, &target.sidebar.sections),
            group_by: changed(&base.sidebar.group_by, &target.sidebar.group_by),
            show_actions: changed(&base.sidebar.show_actions, &target.sidebar.show_actions),
            panel_icons: changed(&base.sidebar.panel_icons, &target.sidebar.panel_icons),
            nested_tabs: changed(&base.sidebar.nested_tabs, &target.sidebar.nested_tabs),
            footer_usage: changed(&base.sidebar.footer_usage, &target.sidebar.footer_usage),
            row_model: changed(&base.sidebar.row_model, &target.sidebar.row_model),
            row_time: changed(&base.sidebar.row_time, &target.sidebar.row_time),
        };
        let titlebar = TitlebarOverrides {
            panel_buttons: changed(&base.titlebar.panel_buttons, &target.titlebar.panel_buttons),
        };
        LayoutOverrides {
            tabs_position: changed(&base.tabs_position, &target.tabs_position),
            tabs_also_top: changed(&base.tabs_also_top, &target.tabs_also_top),
            sidebar: (!sidebar.is_empty()).then_some(sidebar),
            titlebar: (!titlebar.is_empty()).then_some(titlebar),
            rail: changed(&base.rail, &target.rail),
            right_panel: changed(&base.right_panel, &target.right_panel),
            bottom_bar: changed(&base.bottom_bar, &target.bottom_bar),
            splits: changed(&base.splits, &target.splits),
            density: changed(&base.density, &target.density),
            sidebar_translucency: changed(&base.sidebar_translucency, &target.sidebar_translucency),
            breadcrumb: changed(&base.breadcrumb, &target.breadcrumb),
            reduced_motion: changed(&base.reduced_motion, &target.reduced_motion),
            zen: changed(&base.zen, &target.zen),
        }
    }
}

// ---------------------------------------------------------------------------
// Config section
// ---------------------------------------------------------------------------

/// A user-defined preset: a name plus a complete layout (its fields sit next to
/// `name` in the TOML table).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomPreset {
    pub name: String,
    #[serde(flatten)]
    pub layout: ResolvedLayout,
}

impl CustomPreset {
    /// A standalone TOML document (to share a preset).
    pub fn export_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    /// Parse a document produced by [`CustomPreset::export_toml`].
    pub fn import_toml(text: &str) -> Result<Self, String> {
        let p: CustomPreset = toml::from_str(text).map_err(|e| e.to_string())?;
        if p.name.trim().is_empty() {
            return Err("a preset needs a non-empty name".into());
        }
        Ok(p)
    }
}

/// Overrides that apply to every working directory under `path`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectLayoutOverride {
    pub path: String,
    #[serde(skip_serializing_if = "LayoutOverrides::is_empty")]
    pub overrides: LayoutOverrides,
}

/// The `[layout]` section of `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub preset: PresetId,
    /// Global tweaks on top of the preset.
    pub overrides: LayoutOverrides,
    pub custom_presets: Vec<CustomPreset>,
    pub project_overrides: Vec<ProjectLayoutOverride>,
}

impl LayoutConfig {
    /// A custom preset by name (case-insensitive). Names equal to a built-in id never match.
    pub fn custom_preset(&self, name: &str) -> Option<&CustomPreset> {
        let name = name.trim();
        if BuiltinPreset::from_id(name).is_some() {
            return None;
        }
        self.custom_presets
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(name))
    }

    /// The raw (unvalidated, no overrides) layout of `id`, or `None` for an
    /// unknown custom name.
    pub fn preset_layout(&self, id: &PresetId) -> Option<ResolvedLayout> {
        match id {
            PresetId::Builtin(b) => Some(ResolvedLayout::builtin(*b)),
            PresetId::Custom(n) => self.custom_preset(n).map(|p| p.layout.clone()),
        }
    }

    /// Preset + global overrides, validated.
    pub fn resolve(&self) -> ResolvedLayout {
        self.resolve_checked(None).0
    }

    /// Preset + global overrides + matching project overrides, validated.
    pub fn resolve_for(&self, cwd: &Path) -> ResolvedLayout {
        self.resolve_checked(Some(cwd)).0
    }

    /// Like [`resolve`](Self::resolve) / [`resolve_for`](Self::resolve_for), also
    /// returning what had to be corrected.
    pub fn resolve_checked(&self, cwd: Option<&Path>) -> (ResolvedLayout, Vec<String>) {
        let mut warnings = Vec::new();
        let mut layout = match self.preset_layout(&self.preset) {
            Some(l) => l,
            None => {
                warnings.push(format!(
                    "preset \"{}\" is not defined in [[layout.custom_presets]]; using \"terminal\"",
                    self.preset.as_str()
                ));
                ResolvedLayout::default()
            }
        };
        self.overrides.apply(&mut layout);
        if let Some(cwd) = cwd {
            for entry in self.matching_projects(cwd) {
                entry.overrides.apply(&mut layout);
            }
        }
        warnings.extend(layout.normalize());
        (layout, warnings)
    }

    /// `project_overrides` whose path is a prefix (on a path-component boundary,
    /// case-insensitive, `/` and `\` equivalent) of `cwd`, least specific first.
    fn matching_projects(&self, cwd: &Path) -> Vec<&ProjectLayoutOverride> {
        let cwd = normalize_key(&cwd.to_string_lossy());
        let mut hits: Vec<(String, &ProjectLayoutOverride)> = self
            .project_overrides
            .iter()
            .filter_map(|e| {
                let key = normalize_key(&e.path);
                (!key.is_empty() && is_path_prefix(&key, &cwd)).then_some((key, e))
            })
            .collect();
        hits.sort_by_key(|(k, _)| k.len()); // stable: file order breaks ties
        hits.into_iter().map(|(_, e)| e).collect()
    }

    /// Every correction needed anywhere in this section (global, each custom
    /// preset, each project override). Empty = nothing to fix.
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.extend(self.resolve_checked(None).1);
        for (i, p) in self.custom_presets.iter().enumerate() {
            let name = p.name.trim();
            if name.is_empty() {
                out.push(format!(
                    "custom_presets[{i}] has no name and can not be selected"
                ));
                continue;
            }
            if BuiltinPreset::from_id(name).is_some() {
                out.push(format!(
                    "custom preset \"{name}\" is shadowed by the built-in preset of the same name"
                ));
            }
            if self.custom_presets[..i]
                .iter()
                .any(|q| q.name.trim().eq_ignore_ascii_case(name))
            {
                out.push(format!(
                    "custom preset \"{name}\" is defined more than once; the first wins"
                ));
            }
            let mut l = p.layout.clone();
            out.extend(
                l.normalize()
                    .into_iter()
                    .map(|m| format!("custom preset \"{name}\": {m}")),
            );
        }
        for (i, e) in self.project_overrides.iter().enumerate() {
            if normalize_key(&e.path).is_empty() {
                out.push(format!(
                    "project_overrides[{i}] has an empty path and is ignored"
                ));
                continue;
            }
            let (_, ws) = self.resolve_checked(Some(Path::new(&e.path)));
            let global = self.resolve_checked(None).1;
            out.extend(
                ws.into_iter()
                    .filter(|m| !global.contains(m))
                    .map(|m| format!("project \"{}\": {m}", e.path)),
            );
        }
        out
    }

    /// Switch preset and drop the global overrides, so the preset shows as designed.
    pub fn select_preset(&mut self, id: PresetId) {
        self.preset = id;
        self.overrides = LayoutOverrides::default();
    }

    /// Make `self.resolve()` equal `target` by storing only the difference from
    /// the current preset as global overrides. (Project overrides still apply on top.)
    pub fn set_resolved(&mut self, target: &ResolvedLayout) {
        let base = self.preset_layout(&self.preset).unwrap_or_default();
        self.overrides = LayoutOverrides::diff(&base, target);
    }

    /// Save `layout` as a custom preset (replacing one with the same name) and select it.
    pub fn save_custom_preset(&mut self, name: &str, layout: ResolvedLayout) {
        let name = name.trim().to_string();
        let preset = CustomPreset {
            name: name.clone(),
            layout,
        };
        match self
            .custom_presets
            .iter_mut()
            .find(|p| p.name.trim().eq_ignore_ascii_case(&name))
        {
            Some(slot) => *slot = preset,
            None => self.custom_presets.push(preset),
        }
        self.select_preset(PresetId::parse(&name));
    }

    /// Set the overrides for exactly this project path (replacing an entry with
    /// the same normalized path); empty overrides remove the entry.
    pub fn set_project_overrides(&mut self, path: &str, overrides: LayoutOverrides) {
        let key = normalize_key(path);
        self.project_overrides
            .retain(|e| normalize_key(&e.path) != key);
        if !overrides.is_empty() {
            self.project_overrides.push(ProjectLayoutOverride {
                path: path.trim().to_string(),
                overrides,
            });
        }
    }
}

/// `prefix` equals `path` or is one of its parent directories (both normalized keys).
fn is_path_prefix(prefix: &str, path: &str) -> bool {
    if path == prefix {
        return true;
    }
    match path.strip_prefix(prefix) {
        Some(rest) => prefix.ends_with('/') || rest.starts_with('/'),
        None => false,
    }
}

impl Config {
    /// The layout for a terminal whose working directory is `cwd`, with the panels that are off
    /// dropped (a right panel that is disabled falls back to "Ninguno").
    pub fn layout_for(&self, cwd: &Path) -> ResolvedLayout {
        let mut layout = self.layout.resolve_for(cwd);
        layout.sidebar.show_launchers = self.sidebar.show_launchers;
        layout.drop_disabled_panels(&self.panels);
        layout
    }

    /// The layout without any per-project override, with disabled panels dropped.
    pub fn global_layout(&self) -> ResolvedLayout {
        let mut layout = self.layout.resolve();
        layout.sidebar.show_launchers = self.sidebar.show_launchers;
        layout.drop_disabled_panels(&self.panels);
        layout
    }

    /// Replace the `[layout]` section. Call [`Config::save`] to persist it
    /// (comments in the file are preserved).
    pub fn set_layout(&mut self, layout: LayoutConfig) {
        self.layout = layout;
    }

    /// Corrections the layout needed, ready to show to the user.
    pub fn layout_warnings(&self) -> Vec<String> {
        self.layout
            .warnings()
            .into_iter()
            .map(|m| format!("layout: {m}"))
            .collect()
    }
}

/// Did anything under `[layout]` change between two configs? Lets the UI
/// re-layout only on hot reloads that touched the layout.
pub fn layout_changed(old: &Config, new: &Config) -> bool {
    old.layout != new.layout || old.sidebar != new.sidebar
}
