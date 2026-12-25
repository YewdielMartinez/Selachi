//! What the composer pills offer: agents, models and permission modes. Pure.

use agents_driver::{AgentKind, ModelInfo, PermissionMode};
use gpui::SharedString;
use ui_kit::AgentMark;

/// An agent the user can start or switch to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentOption {
    pub kind: AgentKind,
    pub label: SharedString,
    /// The CLI was found on this machine (greyed out and not selectable otherwise).
    pub available: bool,
    pub version: Option<String>,
}

impl AgentOption {
    pub fn new(kind: AgentKind) -> Self {
        Self {
            label: chat_core::agent_label(&kind).into(),
            kind,
            available: true,
            version: None,
        }
    }

    pub fn mark(&self) -> AgentMark {
        agent_mark(&self.kind)
    }
}

/// Agents offered before detection finishes (or when the host gives none).
pub fn default_agents() -> Vec<AgentOption> {
    vec![
        AgentOption::new(AgentKind::ClaudeCode),
        AgentOption::new(AgentKind::Codex),
        AgentOption::new(AgentKind::OpenCode),
    ]
}

/// The mark of an agent kind.
pub fn agent_mark(kind: &AgentKind) -> AgentMark {
    match kind {
        AgentKind::ClaudeCode => AgentMark::Claude,
        AgentKind::Codex => AgentMark::Codex,
        AgentKind::OpenCode => AgentMark::OpenCode,
        AgentKind::Acp { command } => AgentMark::from_name(command),
    }
}

/// Name of the agent for the `TabIcon::Brand` and `group_by = agent`.
pub fn agent_name(kind: &AgentKind) -> &'static str {
    match kind {
        AgentKind::ClaudeCode => "claude",
        AgentKind::Codex => "codex",
        AgentKind::OpenCode => "opencode",
        AgentKind::Acp { .. } => "acp",
    }
}

/// The agent by the name used in `[chat]` / the picker (`claude`, `codex`, `opencode`, ...).
/// Unknown names fall back to Claude Code (the config is user-editable).
pub fn agent_from_name(name: &str) -> AgentKind {
    match name.trim().to_ascii_lowercase().as_str() {
        "codex" => AgentKind::Codex,
        "opencode" | "open-code" => AgentKind::OpenCode,
        _ => AgentKind::ClaudeCode,
    }
}

/// Stable key of a permission mode in `[chat]` (`ask`, `accept_edits`, `read_only`, `full`).
pub fn permission_key(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "ask",
        PermissionMode::AcceptEdits => "accept_edits",
        PermissionMode::ReadOnly => "read_only",
        PermissionMode::Full => "full",
    }
}

/// See [`permission_key`]; unknown keys fall back to `Ask`.
pub fn permission_from_key(key: &str) -> PermissionMode {
    match key.trim().to_ascii_lowercase().as_str() {
        "accept_edits" | "acceptedits" | "accept-edits" => PermissionMode::AcceptEdits,
        "read_only" | "readonly" | "read-only" => PermissionMode::ReadOnly,
        "full" => PermissionMode::Full,
        _ => PermissionMode::Ask,
    }
}

/// What a new chat starts with: agent, model, effort and permission (see
/// [`store::config::ChatStartConfig`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatStart {
    pub agent: AgentKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: PermissionMode,
}

impl ChatStart {
    /// The values in the shape the config stores.
    pub fn to_store(&self) -> store::config::ChatStartConfig {
        store::config::ChatStartConfig {
            agent: agent_name(&self.agent).to_string(),
            model: self.model.clone().unwrap_or_default(),
            effort: self.effort.clone().unwrap_or_default(),
            permission: permission_key(self.permission).to_string(),
        }
    }

    /// Reads a stored configuration. `None` when it is empty (nothing remembered).
    pub fn from_store(c: &store::config::ChatStartConfig) -> Option<Self> {
        if c.is_empty() {
            return None;
        }
        let non_empty = |s: &str| {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_string())
        };
        Some(Self {
            agent: agent_from_name(&c.agent),
            model: non_empty(&c.model),
            effort: non_empty(&c.effort),
            permission: permission_from_key(&c.permission),
        })
    }
}

/// A model the agent accepts (`--model <id>`): what to pass and what to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
}

/// Claude Code's models: (full id passed to `--model`, name shown, alias the CLI also accepts).
/// `claude --help`: "--model: an alias for the latest model (e.g. 'fable', 'opus', 'sonnet') or a
/// model's full name". We pass the full id and show the versioned name.
/// Newest first: `pretty_model` maps a bare alias to the first entry of its family.
const CLAUDE_MODELS: [(&str, &str, &str); 6] = [
    ("claude-opus-5-6", "Opus 5.6", "opus"),
    ("claude-sonnet-5-6", "Sonnet 5.6", "sonnet"),
    ("claude-opus-5-5", "Opus 5.5", "opus"),
    ("claude-sonnet-5-5", "Sonnet 5.5", "sonnet"),
    ("claude-haiku-5-5", "Haiku 5.5", "haiku"),
    ("claude-fable-5-2", "Fable 5.2", "fable"),
];

/// Claude Code's fixed catalogue as picker models: the CLI cannot list them, so the hub is seeded
/// with this list (otherwise the picker would show only the default row for Claude).
pub fn claude_catalog() -> Vec<ModelInfo> {
    CLAUDE_MODELS
        .iter()
        .map(|(id, label, _)| ModelInfo {
            id: (*id).to_string(),
            label: (*label).to_string(),
            efforts: Vec::new(),
            default_effort: None,
            detail: Default::default(),
        })
        .collect()
}

/// Models listed for an agent: Claude's fixed catalogue; for every other agent what it told us
/// (`catalog`: Codex `model/list`, ACP `session/new`, see `agents_driver::probe_models`). Empty
/// until the agent answered: the picker then offers the default and a free-text field.
pub fn models_for(kind: &AgentKind, catalog: &[ModelInfo]) -> Vec<ModelOption> {
    match kind {
        AgentKind::ClaudeCode => CLAUDE_MODELS
            .iter()
            .map(|(id, label, _)| ModelOption {
                id: (*id).to_string(),
                label: (*label).to_string(),
            })
            .collect(),
        _ => catalog
            .iter()
            .map(|m| ModelOption {
                id: m.id.clone(),
                label: m.label.clone(),
            })
            .collect(),
    }
}

/// `claude-opus-5-5` -> `Opus 5.5`; the alias `opus` -> `Opus 5.6` (the catalogue's latest);
/// `claude-opus-4-5-20251101` -> `Opus 4.5`; `claude-3-5-sonnet-20241022` -> `Sonnet 3.5`;
/// anything else is returned as is.
pub fn pretty_model(id: &str) -> String {
    let id = id.trim();
    let lower = id.to_ascii_lowercase();
    let bare = lower.strip_prefix("claude-").unwrap_or(&lower);
    let bare = bare.split('[').next().unwrap_or(bare);
    if let Some((_, label, _)) = CLAUDE_MODELS.iter().find(|(full, _, alias)| {
        *full == lower.split('[').next().unwrap_or(&lower) || *alias == bare
    }) {
        return (*label).to_string();
    }
    let mut family = None;
    let mut nums: Vec<&str> = Vec::new();
    for part in bare.split('-') {
        match part {
            "opus" | "sonnet" | "haiku" | "fable" => family = Some(part),
            p if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() && p.len() < 6 => {
                nums.push(p)
            }
            _ => {}
        }
    }
    match family {
        Some(f) => {
            let mut name = f[..1].to_ascii_uppercase() + &f[1..];
            if !nums.is_empty() {
                name.push(' ');
                name.push_str(&nums.join("."));
            }
            name
        }
        None => id.to_string(),
    }
}

/// Effort levels in menu order: (value stored and passed to the agent, label).
pub const EFFORTS: [(&str, &str); 5] = [
    ("low", "Bajo"),
    ("medium", "Medio"),
    ("high", "Alto"),
    ("xhigh", "Muy alto"),
    ("max", "Máx"),
];

/// Label of an effort value (`high` -> `Alto`); unknown values are shown as they are.
pub fn effort_label(effort: &str) -> String {
    EFFORTS
        .iter()
        .find(|(v, _)| *v == effort)
        .map_or_else(|| effort.to_string(), |(_, l)| (*l).to_string())
}

/// The efforts to offer for `kind` + `model`; **empty = the agent has no such knob** (the pill is
/// hidden). Claude: all five. Codex: what the model lists (its `xhigh` is our "Muy alto"; "Máx"
/// is Claude's / Antigravity's), else low..xhigh. Antigravity (`agy`): all five. OpenCode and other
/// ACP agents: none.
pub fn efforts_for(
    kind: &AgentKind,
    model: Option<&str>,
    catalog: &[ModelInfo],
) -> Vec<(&'static str, &'static str)> {
    if !agents_driver::supports_effort(kind) {
        return Vec::new();
    }
    if *kind == AgentKind::Codex {
        let listed: Vec<&str> = model
            .and_then(|m| catalog.iter().find(|c| c.id == m))
            .map(|m| m.efforts.iter().map(String::as_str).collect())
            .unwrap_or_default();
        return EFFORTS
            .iter()
            .copied()
            .filter(|(v, _)| *v != "max" && (listed.is_empty() || listed.contains(v)))
            .collect();
    }
    EFFORTS.to_vec()
}

/// `Opus 5.5 · Alto` (the model alone without an effort).
pub fn model_effort_label(model: Option<&str>, effort: Option<&str>) -> Option<String> {
    let m = model.filter(|m| !m.trim().is_empty()).map(pretty_model);
    let e = effort.filter(|e| !e.is_empty()).map(effort_label);
    match (m, e) {
        (Some(m), Some(e)) => Some(format!("{m} · {e}")),
        (Some(m), None) => Some(m),
        (None, Some(e)) => Some(e),
        (None, None) => None,
    }
}

/// Label of a model (`Opus 5.5`, `glm-5.4`): the id without its provider, prettified when it is a
/// Claude name. `opencode-go/claude-haiku-5-5` -> `Haiku 5.5`.
pub fn model_label(model: Option<&str>) -> String {
    match model {
        Some(m) if !m.trim().is_empty() => pretty_model(model_name(m)),
        _ => "Modelo".to_string(),
    }
}

/// The model part of an id: `opencode-go/glm-5.4` -> `glm-5.4`. An id without a provider is returned
/// whole.
pub fn model_name(id: &str) -> &str {
    id.split_once('/').map_or(id, |(_, m)| m)
}

/// The provider of an id: `opencode-go/glm-5.4` -> `opencode-go`; `None` without one.
pub fn provider_of(id: &str) -> Option<&str> {
    id.split_once('/').map(|(p, _)| p).filter(|p| !p.is_empty())
}

/// Heading of a provider group. OpenCode's two plans have their own names.
pub fn provider_title(provider: &str) -> String {
    match provider {
        "opencode" => "OpenCode Zen".into(),
        "opencode-go" => "OpenCode Go".into(),
        p => p.to_string(),
    }
}

/// `200000` -> `200K`, `1048576` -> `1M`, `131072` -> `131K`.
pub fn fmt_context(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let m = tokens as f64 / 1_000_000.0;
        if (m - m.round()).abs() < 0.05 {
            format!("{}M", m.round() as u64)
        } else {
            format!("{m:.1}M")
        }
    } else if tokens >= 1000 {
        format!("{}K", (tokens as f64 / 1000.0).round() as u64)
    } else {
        tokens.to_string()
    }
}

/// One model line of the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickRow {
    /// What the agent lists (`opencode-go/glm-5.4`); this is what gets passed back.
    pub id: String,
    /// The name without the provider (`glm-5.4`).
    pub title: String,
    /// What adds to the name: context, free or price, beta. `None` when there is nothing to add.
    pub subtitle: Option<String>,
    pub pinned: bool,
    /// The agent's default for this agent, as the user set it.
    pub default: bool,
}

/// A heading and its rows: `Fijados`, `Recientes`, or one provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickGroup {
    pub header: String,
    pub rows: Vec<PickRow>,
}

/// What a model line adds to its name, if anything.
fn pick_subtitle(d: &agents_driver::ModelDetail) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(c) = d.context {
        parts.push(format!("{} contexto", fmt_context(c)));
    }
    if d.free {
        parts.push("gratis".into());
    } else if let Some(p) = &d.price {
        parts.push(p.clone());
    }
    if d.beta {
        parts.push("beta".into());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Providers in picker order: OpenCode Zen, OpenCode Go, then the rest by name.
fn provider_order(p: &str) -> (u8, String) {
    let rank = match p {
        "opencode" => 0,
        "opencode-go" => 1,
        _ => 2,
    };
    (rank, p.to_string())
}

/// The picker's groups for `catalog` (what the agent listed), the user's `prefs` and the text typed
/// in the search field.
///
/// With nothing typed: `Fijados` (starred, in the order they were starred), `Recientes` (the last
/// used), then one group per provider with all the models. Typing keeps only the provider groups,
/// with the matches ranked by [`ui_kit::fuzzy_match`] inside each group. A starred or recent id the
/// agent no longer lists is left out.
pub fn picker_groups(
    catalog: &[ModelInfo],
    prefs: &store::AgentModelPrefs,
    query: &str,
) -> Vec<PickGroup> {
    let query = query.trim();
    let row = |m: &ModelInfo| PickRow {
        id: m.id.clone(),
        title: model_name(&m.id).to_string(),
        subtitle: pick_subtitle(&m.detail),
        pinned: prefs.pinned.contains(&m.id),
        default: prefs.default_model() == Some(m.id.as_str()),
    };
    let find = |id: &String| catalog.iter().find(|m| m.id == *id);
    let mut groups = Vec::new();
    if query.is_empty() {
        let pinned: Vec<PickRow> = prefs.pinned.iter().filter_map(find).map(row).collect();
        if !pinned.is_empty() {
            groups.push(PickGroup {
                header: "Fijados".into(),
                rows: pinned,
            });
        }
        let recent: Vec<PickRow> = prefs.recent.iter().filter_map(find).map(row).collect();
        if !recent.is_empty() {
            groups.push(PickGroup {
                header: "Recientes".into(),
                rows: recent,
            });
        }
    }
    // (score, model): the score ranks a search, and is 0 for the plain list
    let mut hits: Vec<(i32, &ModelInfo)> = catalog
        .iter()
        .filter_map(|m| {
            if query.is_empty() {
                return Some((0, m));
            }
            ui_kit::fuzzy_match(query, &m.id).map(|f| (f.score, m))
        })
        .collect();
    if !query.is_empty() {
        hits.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    }
    let mut by_provider: std::collections::BTreeMap<(u8, String), Vec<&ModelInfo>> =
        std::collections::BTreeMap::new();
    for (_, m) in hits {
        let p = provider_of(&m.id).unwrap_or("").to_string();
        by_provider.entry(provider_order(&p)).or_default().push(m);
    }
    for ((_, p), models) in by_provider {
        let all_free = models.iter().all(|m| m.detail.free);
        let mut header = if p.is_empty() {
            "Modelos".to_string()
        } else {
            provider_title(&p)
        };
        if all_free {
            header.push_str(" · gratis");
        }
        groups.push(PickGroup {
            header,
            rows: models.into_iter().map(row).collect(),
        });
    }
    groups
}

/// The permission pills in menu order.
pub const PERMISSION_ORDER: [PermissionMode; 4] = [
    PermissionMode::Ask,
    PermissionMode::AcceptEdits,
    PermissionMode::ReadOnly,
    PermissionMode::Full,
];

pub fn permission_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "Preguntar",
        PermissionMode::AcceptEdits => "Aceptar ediciones",
        PermissionMode::ReadOnly => "Solo lectura",
        PermissionMode::Full => "Completo",
    }
}

/// One line for the menu; `Full` carries the warning.
pub fn permission_hint(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "Pide permiso antes de editar o ejecutar.",
        PermissionMode::AcceptEdits => "Edita archivos sin preguntar; pregunta para ejecutar.",
        PermissionMode::ReadOnly => "Solo lee y planifica; no edita ni ejecuta.",
        PermissionMode::Full => {
            "Cuidado: ejecuta y edita todo sin pedir permiso (equivale a --dangerously-skip-permissions). Úsalo solo en repos de confianza."
        }
    }
}

pub fn is_dangerous(mode: PermissionMode) -> bool {
    mode == PermissionMode::Full
}

/// How long ago, in words, for a time in Unix ms: `hace 20 s`, `hace 3 min`, `hace 2 h`.
pub fn ago_label(ms: i64) -> String {
    let s = (ms.max(0) / 1000) as u64;
    if s < 60 {
        format!("hace {s} s")
    } else if s < 3600 {
        format!("hace {} min", s / 60)
    } else {
        format!("hace {} h", s / 3600)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picker_lists_claudes_fixed_models() {
        let groups = picker_groups(&claude_catalog(), &store::AgentModelPrefs::default(), "");
        let ids: Vec<&str> = groups
            .iter()
            .flat_map(|g| g.rows.iter().map(|r| r.id.as_str()))
            .collect();
        assert!(ids.contains(&"claude-opus-5-5"), "{ids:?}");
        assert!(ids.contains(&"claude-sonnet-5-5"), "{ids:?}");
    }

    #[test]
    fn model_names_are_prettified() {
        assert_eq!(pretty_model("claude-opus-4-5-20251101"), "Opus 4.5");
        assert_eq!(pretty_model("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(pretty_model("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(pretty_model("claude-fable-5-2"), "Fable 5.2");
        assert_eq!(
            pretty_model("opus"),
            "Opus 5.6",
            "aliases show the version they resolve to"
        );
        assert_eq!(pretty_model("opus[1m]"), "Opus 5.6");
        assert_eq!(pretty_model("claude-haiku-5-5-20260101"), "Haiku 5.5");
        assert_eq!(pretty_model("gpt-5-codex"), "gpt-5-codex");
        assert_eq!(model_label(None), "Modelo");
        assert_eq!(model_label(Some("sonnet")), "Sonnet 5.6");
    }

    #[test]
    fn agents_and_permissions() {
        assert_eq!(agent_mark(&AgentKind::ClaudeCode), AgentMark::Claude);
        assert_eq!(
            agent_mark(&AgentKind::Acp {
                command: "\"C:/x/gemini.exe\" --acp".into()
            }),
            AgentMark::Gemini
        );
        assert_eq!(default_agents().len(), 3);
        let claude = models_for(&AgentKind::ClaudeCode, &[]);
        assert_eq!(
            claude.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            ["Opus 5.6", "Sonnet 5.6", "Opus 5.5", "Sonnet 5.5", "Haiku 5.5", "Fable 5.2"]
        );
        assert_eq!(claude[0].id, "claude-opus-5-6");
        assert!(models_for(&AgentKind::Codex, &[]).is_empty());
        let cat = [ModelInfo {
            id: "gpt-5.6".into(),
            label: "GPT-5.6".into(),
            efforts: vec!["low".into(), "high".into()],
            default_effort: None,
            detail: Default::default(),
        }];
        assert_eq!(models_for(&AgentKind::Codex, &cat)[0].label, "GPT-5.6");
        assert!(is_dangerous(PermissionMode::Full));
        assert!(permission_hint(PermissionMode::Full).contains("dangerously"));
        assert_eq!(PERMISSION_ORDER.len(), 4);
        assert_eq!(
            permission_label(PermissionMode::AcceptEdits),
            "Aceptar ediciones"
        );
    }

    #[test]
    fn effort_pill_only_where_the_agent_has_the_knob() {
        let all = |k: &AgentKind| {
            efforts_for(k, None, &[])
                .iter()
                .map(|(v, _)| *v)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            all(&AgentKind::ClaudeCode),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(all(&AgentKind::Codex), ["low", "medium", "high", "xhigh"]);
        assert!(all(&AgentKind::OpenCode).is_empty());
        assert!(
            all(&AgentKind::Acp {
                command: "gemini --acp".into()
            })
            .is_empty()
        );
        assert_eq!(
            all(&AgentKind::Acp {
                command: "agy acp".into()
            })
            .len(),
            5
        );
        // Codex narrows to what the chosen model lists.
        let cat = [ModelInfo {
            id: "m".into(),
            label: "M".into(),
            efforts: vec!["low".into(), "high".into()],
            default_effort: None,
            detail: Default::default(),
        }];
        let v: Vec<_> = efforts_for(&AgentKind::Codex, Some("m"), &cat)
            .iter()
            .map(|(v, _)| *v)
            .collect();
        assert_eq!(v, ["low", "high"]);
    }

    #[test]
    fn model_and_effort_read_as_one_label() {
        assert_eq!(
            model_effort_label(Some("claude-opus-5-5"), Some("high")).as_deref(),
            Some("Opus 5.5 · Alto")
        );
        assert_eq!(
            model_effort_label(Some("claude-opus-5-5"), None).as_deref(),
            Some("Opus 5.5")
        );
        assert_eq!(model_effort_label(None, None), None);
        assert_eq!(effort_label("xhigh"), "Muy alto");
        assert_eq!(effort_label("max"), "Máx");
    }

    fn info(id: &str, free: bool, context: Option<u64>, price: Option<&str>) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            label: id.into(),
            efforts: Vec::new(),
            default_effort: None,
            detail: agents_driver::ModelDetail {
                context,
                free,
                price: price.map(str::to_string),
                beta: false,
            },
        }
    }

    fn catalog() -> Vec<ModelInfo> {
        vec![
            info(
                "opencode-go/glm-5.4",
                false,
                Some(200_000),
                Some("$0.66 / $1.98 por M"),
            ),
            info("opencode/big-pickle", true, Some(200_000), None),
            info(
                "opencode/nemotron-3.5-lightning-free",
                true,
                Some(1_048_576),
                None,
            ),
            info(
                "opencode-go/deepseek-v4.1-flash",
                false,
                Some(1_048_576),
                Some("$0.15 / $0.60 por M"),
            ),
            info("opencode-go/deepseek-v4-pro", false, None, None),
        ]
    }

    #[test]
    fn names_drop_the_provider_and_nothing_repeats_the_id() {
        assert_eq!(
            model_name("opencode-go/deepseek-v4.1-flash"),
            "deepseek-v4.1-flash"
        );
        assert_eq!(model_name("gpt-5.6"), "gpt-5.6");
        assert_eq!(provider_of("opencode/big-pickle"), Some("opencode"));
        assert_eq!(provider_of("gpt-5.6"), None);
        assert_eq!(provider_title("opencode"), "OpenCode Zen");
        assert_eq!(provider_title("opencode-go"), "OpenCode Go");
        assert_eq!(
            model_label(Some("opencode-go/deepseek-v4.1-flash")),
            "deepseek-v4.1-flash"
        );
        assert_eq!(
            model_label(Some("opencode-go/claude-haiku-5-5")),
            "Haiku 5.5"
        );
        assert_eq!(fmt_context(200_000), "200K");
        assert_eq!(fmt_context(1_048_576), "1M");
        assert_eq!(fmt_context(131_072), "131K");
        let groups = picker_groups(&catalog(), &store::AgentModelPrefs::default(), "");
        for g in &groups {
            for r in &g.rows {
                assert_ne!(r.subtitle.as_deref(), Some(r.id.as_str()));
                assert!(!r.title.contains('/'), "{}", r.title);
            }
        }
        let first = &groups[0];
        assert_eq!(first.header, "OpenCode Zen · gratis");
        assert_eq!(first.rows[0].title, "big-pickle");
        assert_eq!(
            first.rows[0].subtitle.as_deref(),
            Some("200K contexto · gratis")
        );
        let go = &groups[1];
        assert_eq!(go.header, "OpenCode Go");
        assert_eq!(
            go.rows[0].subtitle.as_deref(),
            Some("200K contexto · $0.66 / $1.98 por M")
        );
        // a model with nothing to add has no subtitle
        assert_eq!(go.rows[2].subtitle, None);
    }

    #[test]
    fn search_filters_by_name_and_provider_and_keeps_the_groups() {
        let prefs = store::AgentModelPrefs::default();
        let g = picker_groups(&catalog(), &prefs, "deepseek");
        let mut titles: Vec<&str> = g
            .iter()
            .flat_map(|g| g.rows.iter())
            .map(|r| r.title.as_str())
            .collect();
        titles.sort();
        assert_eq!(titles, ["deepseek-v4-pro", "deepseek-v4.1-flash"]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].header, "OpenCode Go");
        // the provider name is searchable too
        let g = picker_groups(&catalog(), &prefs, "zen");
        assert!(g.is_empty(), "no model is named zen: {g:?}");
        let g = picker_groups(&catalog(), &prefs, "opencode/big");
        assert_eq!(g[0].rows[0].id, "opencode/big-pickle");
        // nothing matches: no groups at all
        assert!(picker_groups(&catalog(), &prefs, "zzz").is_empty());
    }

    #[test]
    fn pinned_and_recent_lead_and_default_is_marked() {
        let mut prefs = store::AgentModelPrefs::default();
        prefs.toggle_pin("opencode-go/glm-5.4");
        prefs.note_used("opencode/big-pickle");
        prefs.note_used("opencode-go/deepseek-v4-pro");
        prefs.default = "opencode-go/deepseek-v4.1-flash".into();
        // an id that is no longer listed is left out
        prefs.toggle_pin("gone/model");
        let g = picker_groups(&catalog(), &prefs, "");
        let headers: Vec<&str> = g.iter().map(|g| g.header.as_str()).collect();
        assert_eq!(&headers[..2], ["Fijados", "Recientes"]);
        assert_eq!(g[0].rows.len(), 1);
        assert!(g[0].rows[0].pinned);
        // the most recent first
        assert_eq!(g[1].rows[0].id, "opencode-go/deepseek-v4-pro");
        assert_eq!(g[1].rows[1].id, "opencode/big-pickle");
        let flat = g.iter().flat_map(|g| g.rows.iter());
        assert!(
            flat.clone()
                .any(|r| r.default && r.id == "opencode-go/deepseek-v4.1-flash")
        );
        // while typing the pinned and recent groups are gone
        let typed = picker_groups(&catalog(), &prefs, "glm");
        assert!(typed.iter().all(|g| g.header != "Fijados"));
    }

    #[test]
    fn start_config_round_trips_through_the_store_shape() {
        let start = ChatStart {
            agent: AgentKind::Codex,
            model: Some("gpt-5-codex".into()),
            effort: Some("high".into()),
            permission: PermissionMode::AcceptEdits,
        };
        let stored = start.to_store();
        assert_eq!(
            (
                stored.agent.as_str(),
                stored.model.as_str(),
                stored.effort.as_str(),
                stored.permission.as_str()
            ),
            ("codex", "gpt-5-codex", "high", "accept_edits")
        );
        assert_eq!(ChatStart::from_store(&stored), Some(start));
        // Empty strings mean "the agent's default" / "not set".
        let bare = store::config::ChatStartConfig {
            agent: "opencode".into(),
            ..Default::default()
        };
        let parsed = ChatStart::from_store(&bare).unwrap();
        assert_eq!(parsed.agent, AgentKind::OpenCode);
        assert_eq!(parsed.model, None);
        assert_eq!(parsed.permission, PermissionMode::Ask);
        // A fully empty entry is ignored.
        assert_eq!(
            ChatStart::from_store(&store::config::ChatStartConfig::default()),
            None
        );
        assert_eq!(permission_key(PermissionMode::ReadOnly), "read_only");
        assert_eq!(permission_from_key("FULL"), PermissionMode::Full);
    }
}
