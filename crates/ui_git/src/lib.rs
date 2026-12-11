//! `ui_git`: the git panel (PLAN section 7, backlog A8 worktrees and A10 checkpoints).
//!
//! * [`GitModel`]: the entity the app owns. Reads the repository through `git_svc` on the
//!   background executor, **only while the panel is visible** (the `Repo::watch` handle is
//!   dropped when it is hidden), with one read in flight and one queued. Sensitive operations go
//!   through a preflight card and an explicit confirmation ([`Gate`]).
//! * [`GitPanelProvider`]: the `PanelProvider` with id `"git"` for the right, sidebar and main
//!   zones. Compact widths collapse to tabs (Cambios | Historial | Checkpoints).
//! * [`GitPanelEvent`]: what the panel asks of the host (run a command in a terminal, open a
//!   file or a diff, send a diff to an agent, a worktree was picked).
//! * [`HistoryEvent`]: a second event type of the model (subscribe next to `GitPanelEvent`) with
//!   what the history browser and the branch explorer ask that `GitPanelEvent` has no variant for:
//!   open a commit or a comparison in a review tab (`ui_review::ReviewSource::{Commit, Compare}`).
//!   Opening a file "as it was in that commit" needs no host code: a copy is written under
//!   [`rev_dir`] and the host receives the usual `GitPanelEvent::OpenFile`.
//! * [`thumbnail`]: the 1-bit wireframe for the layout panel.
//!
//! # Integration
//!
//! ```ignore
//! ui_git::init(cx);                                   // binds the text field keys, once
//! let git = cx.new(|_| ui_git::GitModel::new());
//! registry.register(ui_git::GitPanelProvider::new(git.clone()));
//! cx.subscribe(&git, |_, ev: &ui_git::GitPanelEvent, cx| match ev {
//!     GitPanelEvent::RunInTerminal { argv, cwd } => { /* open a tab / type the command */ }
//!     GitPanelEvent::OpenFile { path, line } => { /* viewer */ }
//!     GitPanelEvent::OpenDiff { path } => { /* viewer diff */ }
//!     GitPanelEvent::AskAgent { context_markdown } => { /* agent composer (redact secrets) */ }
//!     GitPanelEvent::WorktreeSelected { path } => { /* optional: cd the terminal */ }
//! }).detach();
//! cx.subscribe(&git, |_, ev: &ui_git::HistoryEvent, cx| match ev {
//!     HistoryEvent::OpenCommitDiff { root, hash, path } => { /* ReviewSource::Commit, select `path` */ }
//!     HistoryEvent::OpenCompareDiff { root, base, target, mode, path } => { /* ReviewSource::Compare */ }
//! }).detach();
//! ```
//!
//! The model follows the project root the shell passes in `PanelCtx` (`project_root`, else
//! `cwd`). Visibility is implicit (a painted view is a visible panel; dropping the last view
//! hides it) or explicit with [`GitModel::set_visible`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod cmd;
mod data;
mod diffview;
mod fmt;
mod gate;
mod graph;
mod model;
mod pr;
mod sections;
mod view;
mod widgets;

pub use cmd::{GitOp, Slot, commit_message, stage_argv, unstage_argv};
pub use data::{DiffTarget, GitData, HISTORY_LEN, rev_dir, revision_to_open};
pub use diffview::{DiffPreview, DiffRow, FileDiff, PreviewLine, parse_unified};
pub use gate::{Gate, Outcome, Review, ReviewLine, translate_warning};
pub use graph::{GraphRow, Lane};
pub use model::{
    BranchesState, CheckpointFiles, CheckpointView, CommitState, CommitView, CompareState,
    CompareView, ConflictState, DiffSlot, DiffState, DraftAgent, DraftReady, ExecMode, FOCUS_REFRESH, Fetch,
    GitModel, GitPanelEvent, GitignoreConfirm, HistoryEvent, HistoryState, Load, MAX_LOADED,
    OpFinished, PAGE, RefsSig, RepoEvent, RepoLoad, RepoSources, ReposState, ReviewsView, Stats,
    StashView, WATCH_DEBOUNCE,
};
pub use pr::{
    FOCUS_STALE, MAX_FAILED_SENT, PrCreate, PrCreated, PrQuery, PrSnapshot, PrSummary, PrTone,
    PrTrigger, PrView, check_glyph, discussion_markdown, display_command, failed_checks_markdown,
    focus_refresh_due, format_duration, inline_comment_markdown, query_pr, refresh_after,
    summarize,
};
// Types of `git_svc` that appear in this crate's API.
pub use git_svc::{
    Check, Choice, ConflictBlock, ConflictOperation, DraftKind, GhClient, GitignoreMode,
    InlineComment, NewPr, OperationState, PrDiscussionItem, PrInfo, PrReviews, StashEntry,
    draft_prompt, split_message,
};
pub use sections::{FileRow, Section, build_sections};
pub use view::{
    GitPanel, GitPanelProvider, Layout, PANEL_ID, Tab, WIDE_FROM_PX, gitignore_menu_items, init,
    layout_for, path_budget, pr_pill, thumbnail,
};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_pr;

#[cfg(test)]
mod tests_history;

#[cfg(test)]
mod tests_repos;

#[cfg(test)]
mod tests_conflicts;

#[cfg(test)]
mod tests_stash;

#[cfg(test)]
mod tests_reviews;
