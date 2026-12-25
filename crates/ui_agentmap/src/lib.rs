//! `ui_agentmap`: the subagent map (PLAN section 21.2), the view of the delegation harness.
//!
//! * [`AgentMapModel`]: the entity the app owns. Builds a forest (orchestrator -> delegations ->
//!   their delegations) from the chat threads and their delegation links (`chat_core`) and from the
//!   run registry the harness writes in `%APPDATA%\Selachi\agent-runs`. It is **event-driven**: a
//!   `store::DirWatcher` on that folder plus the chat store's update stream, both active only while
//!   a view is attached. With the map closed it holds nothing and does nothing.
//! * [`AgentMapView`] + [`AgentMapPanelProvider`] (id `agentmap`, zones Main and Right): a compact
//!   vertical tree by default, an optional graph (columns by depth, connectors painted with quads),
//!   an optional timeline (Gantt bars that show the parallelism) and an optional **plan board**
//!   (the tasks of `<agent-runs>/plans/<id>.json` in four columns; empty until the harness writes
//!   one). Rows are virtualized and the plan board is a static grid: no continuous animations,
//!   nothing repaints unless the record changed.
//! * The inspector (click a node): the exact prompt the orchestrator sent (redacted), the limits that
//!   applied, who launched it, the transcript, the diff, the approvals and the actions. Actions are
//!   [`AgentMapEvent`]s; the map runs nothing. The plan board reuses that rule: it emits
//!   [`AgentMapEvent::StartPlan`] (draft), [`AgentMapEvent::CancelPlan`] (in flight),
//!   [`AgentMapEvent::ApplyPlan`] (done), [`AgentMapEvent::OpenPlanFolder`] and
//!   [`AgentMapEvent::AcceptLessons`] (a task with `## Lecciones`); the host does the work.
//!
//! ```ignore
//! // once, at startup
//! let source = Arc::new(ui_agentmap::ChatStoreSource::new(chat_store.clone()));
//! let runs_dir = store::paths::app_data_dir()?.join("agent-runs");
//! let map = cx.new(|_| AgentMapModel::new(source, runs_dir));
//! registry.register(AgentMapPanelProvider::new(map.clone()));
//! cx.subscribe(&map, |_, ev: &AgentMapEvent, cx| { /* OpenThread, OpenDiff, Cancel, Retry... */ }).detach();
//!
//! // from a "Delegó en…" row, the sidebar icon or the palette:
//! map.update(cx, |m, cx| m.open_run(child_thread_id, cx));   // + show the "agentmap" panel
//! // from a thread / tab that has not delegated yet: m.set_root(Some(NodeKey::Thread(id)), cx)
//! ```
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod activity;
mod activity_ui;
mod camera;
mod events;
mod events_log;
mod fmt;
mod graph_ui;
mod inspector;
mod model;
mod organize;
mod parts;
mod plan_ui;
mod plans;
mod prefs;
mod registry;
mod source;
mod subagent_ui;
mod subagents;
mod team_ui;
mod teams;
mod title;
mod toolbar;
mod tree;
mod tree_ui;
mod view;

pub use activity::{
    ActivityEvent, ActivityFeed, ActivityFilter, ActivityKind, ApprovalOutcome, CommandEntry,
    CommandStatus, ExternalChild, LiveHint, LiveTrack, MAX_EVENTS, MAX_EXTERNAL_CHILDREN,
    build_feed, chat_events, external_feed, external_live_line, live_hint, live_line, log_events,
    session_feed,
};
pub use events::AgentMapEvent;
pub use events_log::{LogBatch, LogEvent, LogReader, parse_line};
pub use inspector::{
    Available, EXTERNAL_EXPLANATION, RETRY_AGENTS, available, decision_label, external_facts,
    external_facts_with_meta, limit_rows, permission_label,
};
pub use model::{
    ACTIVITY_DEBOUNCE, AgentMapModel, CHAT_DEBOUNCE, InspectorTab, MapChanged, NodeDetail,
    PrefsChanged, ProfileSeed, PromptInfo, PromptSource, WATCH_DEBOUNCE,
};
pub use organize::{
    Dir, GroupHeader, LaneRow, ListRow, Query, Scope, cleanup_mask, combine_masks, filter_counts,
    filter_counts_in, group_collapse_id, keep_flags, list_rows, nav_target, node_collapse_id,
    node_matches, other_project_count, project_groups, project_sections, roots_in_project,
    scope_nodes, scope_nodes_in, scope_totals, scope_totals_in, timeline_lanes,
};
pub use plans::{
    MAX_PLAN_BYTES, MAX_PLANS, PLAN_ID_PREFIX, PlanAttempt, PlanCheck, PlanColumn, PlanDiffStat,
    PlanRecord, PlanStatus, PlanTask, TaskState, columns_of, order_newest, read_plans,
};
pub use prefs::{
    CLEANUP_GRACE_CHOICES, GroupBy, HIDE_OLDER_CHOICES, MAX_COLLAPSED, MapPrefs, MapSession,
    Placement as MapPlacement, SortBy, StatusFilter, cleanup_grace_label, hide_older_label,
};
pub use registry::{ApprovalEntry, DiffStatInfo, ResultInfo, RunInfo, RunStatus, read_runs};
pub use source::{ChatStoreSource, SessionSource};
pub use subagents::{
    CallState, ChildRow, SubAgentDetail, TimelineRow, badges as subagent_badges, key_of as subagent_key,
    node_status as subagent_status, subagent_detail, tool_label,
};
pub use teams::{
    RoleState, SynthesisInfo, TeamEntryInfo, TeamInfo, TeamState, TeamTag, read_teams,
};
pub use title::{
    MAX_TITLE_CHARS, TitleInput, external_title, meaningful_sentence, strip_agent_prefix,
    task_title,
};
pub use tree::{
    Bar, ExternalMeta, ExternalProc, Forest, ForestInput, GraphLayout, MAX_EXTERNAL_PER_SESSION,
    MapNode, NodeKey, NodeKind, NodeStatus, Placed, ProjectFilter, Row, Timeline, Totals,
    agent_display, agent_id, build_forest, derive_status, graph_layout, graph_layout_of,
    graph_layout_sections, node_project, project_key, project_label, resolve_project, timeline,
    timeline_of, visible_rows,
};
pub use view::{
    AgentMapPanelProvider, AgentMapView, INSPECTOR_WIDTH, MAP_ICON, MapMode, PANEL_ID, SPLIT_FROM,
    thumbnail,
};

#[cfg(test)]
mod tests;
