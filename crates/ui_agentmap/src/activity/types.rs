/// Events kept per run in memory.
pub const MAX_EVENTS: usize = 500;
/// Largest message text kept (the tail is kept).
pub const MAX_MESSAGE_CHARS: usize = 20_000;
/// Output lines kept per command.
pub const OUTPUT_MAX_LINES: usize = 40;
/// Output lines shown while a command is collapsed.
pub const OUTPUT_COLLAPSED_LINES: usize = 3;
/// Message lines shown while a message is collapsed.
pub const MESSAGE_COLLAPSED_LINES: usize = 3;
/// Child processes kept per external node.
pub const MAX_EXTERNAL_CHILDREN: usize = 100;

// ---------------------------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandStatus {
    Running,
    Ok,
    Failed,
    /// The run ended (or was interrupted) before the command reported back.
    Cancelled,
}

/// A command of the run (or a child process of an external agent).
#[derive(Clone, Debug, PartialEq)]
pub struct CommandEntry {
    pub command: String,
    pub status: CommandStatus,
    pub exit_code: Option<i64>,
    pub duration_ms: Option<i64>,
    /// Last lines of the output (redacted).
    pub output: String,
    /// External children only.
    pub pid: Option<u32>,
    pub cpu_pct: Option<f32>,
    pub rss_bytes: Option<u64>,
}

/// What happened with an approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalOutcome {
    /// Asked, no answer yet.
    Requested,
    /// The user allowed it.
    Allowed,
    /// The user allowed it for the rest of the profile.
    Always,
    /// The harness allowed it without asking (allowlist or `auto`).
    Auto,
    /// The harness refused it without asking (fixed blocklist).
    Blocked,
    /// The user refused it.
    Denied,
    /// Nobody answered before the run ended.
    Expired,
}

impl ApprovalOutcome {
    /// Reads the harness' word (`allowed`, `auto`, `blocked`...). A missing decision is a request.
    pub fn parse(s: Option<&str>) -> Self {
        let Some(s) = s else {
            return ApprovalOutcome::Requested;
        };
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "allowed" | "allow" | "approved" | "approve" | "yes" | "ok" => ApprovalOutcome::Allowed,
            "always" | "always_allowed" | "always_profile" | "always_run" | "allow_always" => {
                ApprovalOutcome::Always
            }
            "auto" | "auto_approved" | "allowlist" | "allowlisted" | "automatic" => {
                ApprovalOutcome::Auto
            }
            "blocked" | "block" | "blocklist" | "blocklisted" => ApprovalOutcome::Blocked,
            "denied" | "deny" | "rejected" | "reject" | "refused" | "no" => ApprovalOutcome::Denied,
            "expired" | "timeout" | "timed_out" => ApprovalOutcome::Expired,
            _ => ApprovalOutcome::Requested,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ApprovalOutcome::Requested => "Pedida",
            ApprovalOutcome::Allowed => "Permitida",
            ApprovalOutcome::Always => "Permitida siempre",
            ApprovalOutcome::Auto => "Permitida sola",
            ApprovalOutcome::Blocked => "Bloqueada",
            ApprovalOutcome::Denied => "Rechazada",
            ApprovalOutcome::Expired => "Sin respuesta",
        }
    }

    pub fn is_pending(self) -> bool {
        self == ApprovalOutcome::Requested
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ActivityKind {
    /// What the agent was asked to do (sessions read from OpenCode).
    Prompt {
        text: String,
    },
    /// What the agent says. `streaming`: it is still being written.
    Message {
        text: String,
        streaming: bool,
    },
    Command(CommandEntry),
    /// A file edit. `added` / `removed` are lines, when known.
    File {
        path: String,
        added: Option<u32>,
        removed: Option<u32>,
    },
    Approval {
        subject: String,
        outcome: ApprovalOutcome,
        mode: Option<String>,
        reason: Option<String>,
    },
}

/// One row of the feed.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityEvent {
    /// Stable across rebuilds (the list diffs on it).
    pub id: String,
    /// Unix milliseconds.
    pub t_ms: i64,
    pub kind: ActivityKind,
    /// Hash of everything that is displayed, set by the feed builder: a row repaints when it changes.
    pub sig: u64,
}

impl ActivityEvent {
    pub fn new(id: impl Into<String>, t_ms: i64, kind: ActivityKind) -> Self {
        Self {
            id: id.into(),
            t_ms,
            kind,
            sig: 0,
        }
    }
}

/// The filters of the feed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ActivityFilter {
    #[default]
    All,
    Messages,
    Commands,
    Files,
}

impl ActivityFilter {
    pub const ALL: [ActivityFilter; 4] = [
        ActivityFilter::All,
        ActivityFilter::Messages,
        ActivityFilter::Commands,
        ActivityFilter::Files,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ActivityFilter::All => "Todo",
            ActivityFilter::Messages => "Mensajes",
            ActivityFilter::Commands => "Comandos",
            ActivityFilter::Files => "Archivos",
        }
    }

    /// Approvals belong to "Comandos" (they are about commands) and to "Todo".
    pub fn matches(self, kind: &ActivityKind) -> bool {
        matches!(
            (self, kind),
            (ActivityFilter::All, _)
                | (
                    ActivityFilter::Messages,
                    ActivityKind::Message { .. } | ActivityKind::Prompt { .. }
                )
                | (
                    ActivityFilter::Commands,
                    ActivityKind::Command(_) | ActivityKind::Approval { .. }
                )
                | (ActivityFilter::Files, ActivityKind::File { .. })
        )
    }
}

/// The merged feed of a run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActivityFeed {
    /// Oldest first, at most [`MAX_EVENTS`].
    pub events: Vec<ActivityEvent>,
    /// The run is still going (new events may arrive).
    pub active: bool,
    /// Older events dropped by the cap.
    pub dropped: usize,
    /// The feed of an external (non-harness) agent: its child processes.
    pub external: bool,
}

impl ActivityFeed {
    /// Indices of the events that pass `filter`.
    pub fn visible(&self, filter: ActivityFilter) -> Vec<usize> {
        self.events
            .iter()
            .enumerate()
            .filter(|(_, e)| filter.matches(&e.kind))
            .map(|(i, _)| i)
            .collect()
    }

    /// How many events each filter shows, in [`ActivityFilter::ALL`] order.
    pub fn counts(&self) -> [usize; 4] {
        let mut out = [0; 4];
        for (i, f) in ActivityFilter::ALL.iter().enumerate() {
            out[i] = self.events.iter().filter(|e| f.matches(&e.kind)).count();
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}
