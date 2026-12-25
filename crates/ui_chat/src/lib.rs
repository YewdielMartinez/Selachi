//! `ui_chat`: the chat mode UI (wave 5.6, PLAN section 14). A pure view of [`chat_core`].
//!
//! | Piece | What it is |
//! |---|---|
//! | [`ChatHub`] | one entity per app: owns the `ChatStore`, pumps its `updates()`, caches the thread list, routes [`ChatEvent`]s |
//! | [`ChatTab`] / [`ChatView`] | `TabModel` for the Main zone + its body: header, virtualized conversation, plan bar, composer, new-thread screen |
//! | [`ThreadListView`] / [`ThreadsPanelProvider`] | grouped thread list (sidebar section or `PanelProvider` `"threads"`) with rename / archive / delete |
//! | [`Composer`] | field (`Enter` sends, `Shift+Enter` newline, `@` mentions), `+`, context meter, permission / model / agent pills, send-stop |
//! | [`rows`] | the pure view-model: `ThreadState` blocks to list rows, fingerprints, splices |
//!
//! | [`ChatPanel`] / [`ChatPanelProvider`] | the same chat body as a dock panel (`"chat"`: right, bottom or main zone) |
//! | [`slash`](crate::slash) palette | `/` in the composer: the agent's real commands and skills, native `/mcp` `/context` modes |
//!
//! # Integration
//!
//! ```ignore
//! // 1. Once at startup (after gpui::init): key bindings of the text field.
//! ui_chat::init(cx);
//!
//! // 2. The store. ProcessHooks bridges chat_core to proc_svc (owner per thread, see chat_core::ProcessHooks).
//! let store = chat_core::ChatStore::builder().hooks(Arc::new(MyProcessHooks::new(tracker))).open()?;
//! let hub = ui_chat::ChatHub::create(store, theme, cx);        // Entity<ChatHub>
//! hub.update(cx, |h, cx| { h.detect_agents(cx); h.set_projects(project_roots, cx); });
//!
//! // 3. Panels and tabs.
//! registry.register(ui_chat::ThreadsPanelProvider::new(hub.clone()));   // PanelProvider "threads"
//! let tab = hub.update(cx, |h, cx| h.new_thread_tab(Some(project), cx)); // TabHandle (Main zone)
//! let tab = hub.update(cx, |h, cx| h.open_thread_tab(thread_id, cx));    // existing thread
//!
//! // 4. Route what the chat asks of the host.
//! cx.subscribe(&hub, |_, ev: &ui_chat::ChatEvent, cx| match ev {
//!     ChatEvent::OpenThread(id) => shell.focus_or_add(hub.update(cx, |h, cx| h.open_thread_tab(*id, cx))),
//!     ChatEvent::NewThread { project } => shell.add_tab(hub.update(cx, |h, cx| h.new_thread_tab(project.clone(), cx))),
//!     ChatEvent::OpenInTerminal { command, cwd, .. } => shell.open_terminal_tab_running(command, cwd),
//!     ChatEvent::OpenDiff { path, cwd, .. } => viewer.open_with_diff(cwd.join(path)),
//!     ChatEvent::RestoreCheckpoint { id, .. } => confirm_then_restore(id),
//!     ChatEvent::ThreadRemoved(id) => shell.close_tab_of_thread(*id),
//!     ChatEvent::OpenAgentMap(child) => shell.show_agentmap_on(*child),
//!     ChatEvent::CopySettingsChanged(s) => shell.save_chat_copy_settings(*s), // `[chat]` in config.toml
//! }).detach();
//!
//! // 4b. A path clicked in a message or a command output (`src/x.ts:12`). `path` is absolute;
//! //     Shift+click = RevealPath, Ctrl+click = OpenInEditor. `SendToNote` / `SendToTerminal`
//! //     come from the selection menu, `NewLike` from "Nuevo chat igual que este".
//! //     (`ChatEvent` gained variants: hosts must handle them or add a catch-all.)
//! hub.update(cx, |h, cx| h.set_chat_config(&config.chat, cx)); // remember_last/default/last
//!
//! // 5. Keep the list's highlight in step with the front tab.
//! hub.update(cx, |h, cx| h.set_active_thread(Some(thread_id), cx));
//! ```
//!
//! In the unified sidebar (wave 5.10) the thread rows are the *tab rows* of each space (the shell
//! paints `ChatTab`'s `TabInfo`); [`ThreadListView`] is the standalone version of the same list.
//!
//! Zero idle cost: no timers. A `ThreadUpdate` only notifies the views of that thread; a hidden
//! thread reads nothing (rows are built when painted).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#![allow(clippy::too_many_arguments)]

mod chat_view;
mod columns;
mod compare;
mod composer;
mod context_meter;
pub mod copy;
mod copy_ui;
mod dronte;
mod dronte_cards;
mod dronte_mentions;
mod dronte_sql;
mod dronte_table;
mod dronte_table_view;
mod find_bar;
mod hub;
pub mod limit_card;
mod lineage;
mod md;
mod md_table_resize;
mod memory;
mod mentions;
mod options;
mod panel;
mod paths;
mod permission;
mod plans_panel;
mod questions;
mod resume_card;
mod row_view;
pub mod rows;
pub mod slash;
mod status_bar;
mod tab;
mod taste_ui;
mod templates;
mod thread_list;
mod thumb;
pub mod tint;
mod util;
mod viewer;
mod welcome;
mod when_picker;
mod widgets;

mod artifacts;
mod turn_summary;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use chat_view::{ChatView, ChatViewEvent, DraftSpec, READING_WIDTH_XL, ViewMode, XL_FROM};
pub use when_picker::{WHEN_PICKER_W, WhenEvent, WhenPicker};
pub use columns::{ColumnSet, ColumnsView, MAX_COLUMNS};
pub use compare::{
    CompareOutcome, CompareSpec, CompareView, MIN_AGENTS, RunMetrics, RunSnapshot, RunSummary,
    StartedRun, collect_metrics, load_diff, merge_plan, prepare_runs, summarize,
};
pub use composer::{
    ButtonMode, Composer, ComposerEvent, ComposerState, Popup, Preview, button_mode,
    clipboard_files, is_image_path,
};
pub use dronte::{
    DraggedTable, DronteApi, DronteClient, DronteDiagram, DronteIssue, DrontePresence,
    DronteReport, contains_entity, diagram_mentions, dronte_origin_label, entity_block_language,
    entity_language, issue_kind_label, production_strip_text, rows_chip_label,
};
pub use hub::{
    ApiRequestKind, ChatEvent, ChatEventBus, ChatHub, DraftPrefill, ExportFormat, FilesReady,
    LimitOptions, LimitOptionsChanged, ModelsReady, PathAction, ScheduleGlobal, SchedulesChanged,
    pending_for_thread,
};
pub use lineage::{
    COLLAPSE_AFTER, DelegationRun, ExternalNote, MAX_NEST_DEPTH, RunState, children_of,
    delegation_cost, delegation_line, external_note_line, files_label, nest, run_state_label,
    subagents_summary, task_title_of, visible_rows,
};
pub use md::{MdBody, ParsedMd, dronte_sql_block, parse_markdown, render_md, render_md_selectable};
pub use memory::{DEFAULT_CAP_BYTES as MEMORY_CAP_BYTES, MemorySource};
pub use mentions::{MentionQuery, filter_files, mention_at, walk_files};
pub use options::{
    AgentOption, ChatStart, EFFORTS, ModelOption, PERMISSION_ORDER, agent_from_name, agent_mark,
    agent_name, claude_catalog, default_agents, effort_label, efforts_for, model_effort_label,
    model_label, models_for, permission_from_key, permission_hint, permission_key,
    permission_label, pretty_model,
};
pub use panel::{CHAT_PANEL_ID, ChatPanel, ChatPanelEvent, ChatPanelProvider};
pub use tab::ChatTab;
pub use thread_list::{
    DeleteDialog, GroupKey, GroupMode, ListItem, PANEL_ID as THREADS_PANEL_ID, ThreadListView,
    ThreadsPanelProvider, build_items, subtitle,
};
pub use util::{format_cost, format_duration_ms, format_tokens, read_branch};
pub use widgets::menu_row;

gpui::actions!(ui_chat, [ReopenClosedThread, FindInThread]);

/// Registers the key bindings of the shared text field (`ui_kit::init`). Idempotent; call once at startup.
pub fn init(cx: &mut gpui::App) {
    ui_kit::init(cx);
    cx.bind_keys([
        // Scoped to the thread list so it does not shadow the app's own ctrl-shift-t elsewhere.
        gpui::KeyBinding::new(
            "ctrl-shift-t",
            ReopenClosedThread,
            Some(thread_list::KEY_CONTEXT),
        ),
        // Scoped to the chat body: the terminal and the other viewers keep their own Ctrl+F.
        gpui::KeyBinding::new("ctrl-f", FindInThread, Some(find_bar::KEY_CONTEXT)),
    ]);
}

/// SVGs this crate wants from the user (`assets/icons/<file>`, 16x16 grid, white fill or
/// `currentColor`) and where each is used. Placeholders (marked `TODO-SVG` in the code) stand in
/// until they exist.
pub fn needed_svgs() -> &'static [(&'static str, &'static str)] {
    &[
        (
            "attach.svg",
            "attach files: the + menu entry (placeholder: files.svg)",
        ),
        (
            "chevron-up.svg",
            "plan bar and popovers that open upwards (placeholder: chevron-right / chevron-down)",
        ),
    ]
}
