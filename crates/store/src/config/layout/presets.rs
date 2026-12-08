use serde::{Deserialize, Deserializer, Serialize, Serializer};

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BuiltinPreset {
    #[default]
    Terminal,
    /// herdr: spaces/projects + agents in a sidebar.
    Espacios,
    /// Orca: project -> worktree -> agent tree, vertical tabs, split panes.
    Orquestador,
    /// T3 Code: threads grouped by status, context panel on the right.
    Chat,
    /// Only the terminal; chrome appears on edge hover.
    Zen,
    /// Shell v2 (Odla style): one full-height glass sidebar with the spaces (projects and
    /// worktrees) and their tabs nested as rows, quick actions on top and a usage footer; no
    /// rail, no top tabs; the panel buttons live at the right of the titlebar. Default of new
    /// installs (existing configs keep their preset).
    EspaciosUnificados,
}

impl BuiltinPreset {
    pub const ALL: [BuiltinPreset; 6] = [
        BuiltinPreset::EspaciosUnificados,
        BuiltinPreset::Terminal,
        BuiltinPreset::Espacios,
        BuiltinPreset::Orquestador,
        BuiltinPreset::Chat,
        BuiltinPreset::Zen,
    ];

    /// The id used in `config.toml`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Espacios => "espacios",
            Self::Orquestador => "orquestador",
            Self::Chat => "chat",
            Self::Zen => "zen",
            Self::EspaciosUnificados => "espacios_unificados",
        }
    }

    /// Case-insensitive lookup by id.
    pub fn from_id(s: &str) -> Option<Self> {
        let s = s.trim();
        Self::ALL
            .into_iter()
            .find(|p| p.id().eq_ignore_ascii_case(s))
    }
}

/// Which preset a layout starts from. Serialized as a plain string: one of the
/// built-in ids, or the name of a `[[layout.custom_presets]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PresetId {
    Builtin(BuiltinPreset),
    Custom(String),
}

impl Default for PresetId {
    fn default() -> Self {
        PresetId::Builtin(BuiltinPreset::Terminal)
    }
}

impl PresetId {
    /// Built-in ids win over custom names; an empty string is the default preset.
    pub fn parse(s: &str) -> PresetId {
        let s = s.trim();
        if s.is_empty() {
            return PresetId::default();
        }
        match BuiltinPreset::from_id(s) {
            Some(b) => PresetId::Builtin(b),
            None => PresetId::Custom(s.to_string()),
        }
    }

    /// The string written to `config.toml`.
    pub fn as_str(&self) -> &str {
        match self {
            PresetId::Builtin(b) => b.id(),
            PresetId::Custom(n) => n,
        }
    }
}

impl From<BuiltinPreset> for PresetId {
    fn from(b: BuiltinPreset) -> Self {
        PresetId::Builtin(b)
    }
}

impl Serialize for PresetId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PresetId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(PresetId::parse(&String::deserialize(d)?))
    }
}
