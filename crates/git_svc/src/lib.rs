//! `git_svc`: UI-agnostic git service for Selachi.
//!
//! State is read through the real `git` CLI (`status --porcelain=v2 -z --branch`, `log`,
//! `diff`), so user config, hooks and fsmonitor are respected. Actions are typed
//! ([`GitAction`]) and expose their exact argv so the UI can run them visibly in a terminal;
//! non-interactive ones can also be run directly with [`Repo::run`]. [`Repo::watch`] provides a
//! debounced, notification-based (no polling) change stream.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod action;
mod checkpoint;
mod commits;
mod conflict;
mod draft;
mod error;
mod exec;
mod gh;
pub mod gitignore;
mod history;
mod hunk;
mod pathutil;
mod repo;
mod repos;
mod review;
mod stash;
mod status;
mod watch;
mod worktree;

pub use action::{valid_branch_name, CommandOutput, GitAction, Preflight};
pub use checkpoint::{
    Checkpoint, CheckpointChange, DeltaKind, RestoreMode, RestorePlan, RestoreReport,
};
pub use commits::{parse_log, Commit};
pub use conflict::{
    operation_state, parse_conflicts, resolve, resolve_text, Choice, ConflictBlock,
    ConflictOperation, OperationState,
};
pub use draft::{
    cap_and_redact, detect_language, draft_prompt, split_message, DraftInput, DraftKind, Lang,
    MAX_DIFF_BYTES, RECENT_SUBJECTS,
};
pub use error::{Error, Result};
pub use gh::{
    checks, clean_log, create_pr_fill, failed_check_log, gh_available, parse_check_url,
    parse_checks, parse_pr_list, parse_time, pick_pr, pr_create_fill_argv, pr_for_branch,
    tail_lines, Check, CheckBucket, CheckConclusion, CheckStatus, CheckTotals, GhClient,
    Mergeable, NewPr, PrInfo, PrState, ReviewDecision, MAX_LOG_BYTES,
};
pub use gitignore::GitignoreMode;
pub use history::{
    check_rev, compare_refs, file_diff_between, parse_log_entries, parse_name_status,
    parse_numstat_z, parse_refs, summarize_numstat, Branch, CommitDetail, CommitFile,
    CommitFileStatus, CompareMode, Comparison, LogEntry, LogQuery, RefKind, RefLabel,
    WorkingTreeStat, COMPARE_COMMITS, COMPARE_FILES, MAX_FILE_BYTES,
};
pub use hunk::{hunk_count, hunk_patch, parse_hunk_header, HunkRange};
pub use repo::{merge_argv, merge_branch, Repo};
pub use repos::{
    list_repos, project_repos, scan_roots, summarize, RepoFilter, RepoSummary, ScanRoot, DEFAULT_SCAN_DEPTH,
};
pub use review::{
    parse_inline_comments, parse_pr_discussion, InlineComment, PrDiscussionItem, PrReviews,
    ReviewKind,
};
pub use stash::{parse_stash_list, stash_push_args, StashEntry};
pub use status::{parse_status, ChangeKind, FileChange, RepoStatus};
pub use watch::WatchHandle;
pub use worktree::{
    validate_worktree_name, worktree_main_root, CreatedWorktree, Editor, NewWorktree, Worktree,
    WorktreeLocation,
};
