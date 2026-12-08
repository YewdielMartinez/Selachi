use super::{APPROVAL_MODES, PERMISSIONS, Profile};

// ---------------------------------------------------------------------------------------------
// Limits (Delegación) and the dry run
// ---------------------------------------------------------------------------------------------

/// The Delegación limits a profile can never exceed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// `read-only | ask | accept-edits`.
    pub max_permission: String,
    pub timeout_secs: u64,
    pub max_depth: u32,
    pub daily_token_budget: u64,
    /// `[delegation] approvals`: `ask | allowlist | auto`.
    pub approvals: String,
}

impl Limits {
    /// From the `[delegation]` section of the config (`read_only` / `accept_edits` spellings accepted).
    pub fn from_delegation(d: &store::config::Delegation) -> Self {
        Self {
            max_permission: normalize_permission(&d.max_permission),
            timeout_secs: d.timeout_secs,
            max_depth: d.max_depth,
            daily_token_budget: d.daily_token_budget,
            approvals: normalize_approvals(&d.approvals).to_string(),
        }
    }
}

/// An unknown value is the careful one.
pub fn normalize_approvals(a: &str) -> &'static str {
    APPROVAL_MODES
        .iter()
        .find(|m| m.eq_ignore_ascii_case(a.trim()))
        .copied()
        .unwrap_or("ask")
}

pub fn approvals_rank(a: &str) -> usize {
    APPROVAL_MODES.iter().position(|x| *x == a).unwrap_or(0)
}

/// Spanish label of an approval mode.
pub fn approvals_label(a: &str) -> &'static str {
    match a {
        "ask" => "Preguntar",
        "allowlist" => "Solo comandos permitidos",
        "auto" => "No preguntar",
        _ => "—",
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::from_delegation(&store::config::Delegation::default())
    }
}

/// `read_only` -> `read-only`; anything above `accept-edits` (`full`) is clamped to it, an unknown
/// value to `read-only`.
pub fn normalize_permission(p: &str) -> String {
    match p.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "read-only" | "readonly" => "read-only".into(),
        "ask" => "ask".into(),
        "accept-edits" | "full" => "accept-edits".into(),
        _ => "read-only".into(),
    }
}

fn rank(p: &str) -> usize {
    PERMISSIONS.iter().position(|x| *x == p).unwrap_or(0)
}

/// The permission the run gets: the lower of the profile's and the Delegación maximum. The flag says
/// whether it was lowered.
pub fn clamp_permission(requested: &str, max: &str) -> (String, bool) {
    let req = normalize_permission(requested);
    let max = normalize_permission(max);
    if rank(&req) > rank(&max) {
        (max, true)
    } else {
        (req, false)
    }
}

/// Spanish word of a permission.
pub fn permission_label(p: &str) -> &'static str {
    match p {
        "read-only" => "Solo lectura",
        "ask" => "Preguntar",
        "accept-edits" => "Aceptar ediciones",
        "full" => "Acceso completo",
        _ => "—",
    }
}

/// What a run of the profile would really get after the Delegación limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effective {
    pub permission: String,
    pub clamped: bool,
    /// The profile asked for no worktree but `accept-edits` only runs in one.
    pub worktree: bool,
    pub worktree_forced: bool,
    pub timeout_secs: u64,
    pub timeout_clamped: bool,
    pub budget_tokens: Option<u64>,
    pub depth: u32,
    /// The approval mode: the lower of the profile's and Delegación's.
    pub approvals: String,
    pub notes: Vec<String>,
}

/// Applies the Delegación limits: the minimum wins, `accept-edits` forces a worktree.
pub fn effective(p: &Profile, limits: &Limits) -> Effective {
    let (permission, clamped) = clamp_permission(&p.permission, &limits.max_permission);
    let forced = permission == "accept-edits" && !p.worktree;
    let timeout_req = p.timeout.unwrap_or(limits.timeout_secs);
    let timeout_secs = timeout_req.min(limits.timeout_secs);
    let mut notes = Vec::new();
    if clamped {
        notes.push(format!(
            "El permiso se baja a «{}» porque Delegación no permite más.",
            permission_label(&permission)
        ));
    }
    if forced {
        notes.push("Con «Aceptar ediciones» la ejecución va siempre en un worktree propio.".into());
    }
    if timeout_secs < timeout_req {
        notes.push("El tiempo se limita al máximo de Delegación.".into());
    }
    let global = normalize_approvals(&limits.approvals);
    let approvals = match p.approvals.as_deref() {
        Some(a) if approvals_rank(a) < approvals_rank(global) => normalize_approvals(a),
        Some(a) if approvals_rank(a) > approvals_rank(global) => {
            notes.push(format!(
                "La aprobación se baja a «{}» porque Delegación no permite más.",
                approvals_label(global)
            ));
            global
        }
        _ => global,
    };
    if approvals == "allowlist" && p.allowed_commands.is_empty() {
        notes.push(
            "Sin comandos permitidos, el modo «Solo comandos permitidos» pregunta todo.".into(),
        );
    }
    if limits.daily_token_budget > 0 {
        notes.push(format!(
            "Además rige el presupuesto diario de Delegación ({} tokens).",
            limits.daily_token_budget
        ));
    }
    Effective {
        permission,
        clamped,
        worktree: p.worktree || forced,
        worktree_forced: forced,
        timeout_secs,
        timeout_clamped: timeout_secs < timeout_req,
        budget_tokens: p.budget_tokens,
        depth: limits.max_depth,
        approvals: approvals.to_string(),
        notes,
    }
}
