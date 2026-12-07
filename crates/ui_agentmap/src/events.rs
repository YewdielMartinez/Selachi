//! What the map tells the host. The map never runs anything itself: every action of the inspector
//! is one of these events and the host does the work (and shows its own preview / confirmation
//! where the action changes files).

use chat_core::ThreadId;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentMapEvent {
    /// Open the child's thread (its transcript) as a chat tab.
    OpenThread(ThreadId),
    /// "Ver diff": show the diff of the run's worktree (run id).
    OpenDiff(String),
    /// Stop the run (the user already confirmed in the inspector). The host writes the cancel marker.
    Cancel(String),
    /// Run it again with `agent` (and `model` when it is the same agent): the user confirmed.
    Retry {
        run_id: String,
        agent: String,
        model: Option<String>,
    },
    /// Continue a finished run with another `agent` / `model`: the same task and its handoff (last
    /// message, files touched, where it stopped) go to the new run, linked as its continuation.
    Continue {
        run_id: String,
        agent: String,
        model: Option<String>,
    },
    /// Open the run's worktree folder (in the viewer or the file manager).
    OpenWorktree(PathBuf),
    /// Bring the run's changes to the project. The host shows the preview (`apply` plan) and asks.
    ApplyChanges(String),
    /// "Duplicar como perfil": the host opens Ajustes -> Agentes -> Perfiles with a new profile
    /// seeded from this run (see `AgentMapModel::profile_seed`).
    DuplicateAsProfile(String),
    /// Stop an external (non-harness) agent process subtree (user already confirmed inline).
    StopExternal(u32),
    /// Open/focus the Processes panel on this PID.
    OpenInProcesses(u32),
    /// Copy the redacted command line of an external agent process.
    CopyCommand(String),
    /// "Abrir log": open the file the external agent's command redirects to (`> ruta.log`).
    OpenLog(PathBuf),
    /// «Abrir en pestaña»: move the map from the right dock to a tab of the main zone.
    OpenInTab,
    /// «Acoplar a la derecha»: move the map from its tab back to the right dock.
    DockRight,
    /// Cancel a whole team run (its team run id): the user confirmed. The host writes the team's
    /// cancel marker and every role is cancelled.
    CancelTeam(String),
    /// Start a plan that is still a draft (`status = draft`): the host runs `plan start <id>`.
    StartPlan(String),
    /// Cancel a plan in flight: the host writes the plan's cancel marker and its live runs stop.
    CancelPlan(String),
    /// Bring the plan's whole worktree diff to the project. The host shows its confirmation first.
    ApplyPlan(String),
    /// Open the folder that holds the plan record (`<agent-runs>/plans`), or the plan's project.
    OpenPlanFolder(String),
    /// Save the `## Lecciones` of a finished task into the profile's memory file. Only the user can
    /// ask for it: the plan engine never writes memory on its own.
    AcceptLessons { plan_id: String, task_id: String },
}
