//! `ChatStore`: the entry point of the chat model. Creates, lists, opens, archives and deletes
//! threads; owns `chat.db` and the shared services (driver factory, process hooks, prices).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agents_svc::PricingTable;
use futures::channel::mpsc::UnboundedReceiver;
use parking_lot::Mutex;

use crate::db::{default_db_path, ChatDb, NewThread, ThreadSearchHit};
use crate::error::{ChatError, Result};
use crate::hooks::{DefaultDriverFactory, DriverFactory, ProcessHooks};
use crate::model::{
    now_ms, path_key, Archived, ForkOrigin, ThreadFilter, ThreadGroups, ThreadId, ThreadLink,
    ThreadRecord, ThreadSpec, ThreadStatus,
};
use crate::plans::{sort_newest_first, thread_plans, PlanSummary};
use crate::rewind::{fork_title, rewind_point, RewindPoint};
use crate::runtime::{decode_messages, SessionNote, Shared, ThreadRuntime, ThreadUpdate};
use crate::state::{Changed, CostPolicy};

/// Configure and open a [`ChatStore`].
#[derive(Default)]
pub struct ChatStoreBuilder {
    path: Option<PathBuf>,
    factory: Option<Arc<dyn DriverFactory>>,
    hooks: Option<Arc<dyn ProcessHooks>>,
    pricing: Option<PricingTable>,
    policy: CostPolicy,
    keep_busy: bool,
    live_save: Option<std::time::Duration>,
    session_note: Option<SessionNote>,
}

impl ChatStoreBuilder {
    /// Database file (default: `%APPDATA%\Selachi\chat.db`, or `SELACHI_DATA_DIR`).
    pub fn path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// How agents are spawned (default: [`DefaultDriverFactory`], the real CLIs).
    pub fn factory(mut self, factory: Arc<dyn DriverFactory>) -> Self {
        self.factory = Some(factory);
        self
    }

    /// Process-ownership callbacks (`proc_svc` owners), see [`ProcessHooks`].
    pub fn hooks(mut self, hooks: Arc<dyn ProcessHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// Price table for estimated costs (default: the embedded `agents_svc` table).
    pub fn pricing(mut self, pricing: PricingTable) -> Self {
        self.pricing = Some(pricing);
        self
    }

    pub fn cost_policy(mut self, policy: CostPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Do not reset threads that look busy (`working` / `waiting`) to `idle` when opening. For a
    /// second process that shares `chat.db` with the app (the agent harness CLI): the default
    /// reset assumes this process is the only one running agents.
    pub fn keep_busy_status(mut self) -> Self {
        self.keep_busy = true;
        self
    }

    /// Also save the assistant message while it is being written, at most once per `every`
    /// (default: only when the turn ends). For the agent harness: the app shows a delegated thread
    /// from the database, so without this it stays empty until the agent finishes.
    pub fn live_save(mut self, every: std::time::Duration) -> Self {
        self.live_save = Some(every);
        self
    }

    /// A standing instruction added to the session context of new agent sessions (the tasks note
    /// of the Quetzal server). Asked once per session, never per message.
    pub fn session_note(mut self, note: SessionNote) -> Self {
        self.session_note = Some(note);
        self
    }

    pub fn open(self) -> Result<ChatStore> {
        let path = match self.path {
            Some(p) => p,
            None => default_db_path()?,
        };
        let db = ChatDb::open_with(&path, !self.keep_busy)?;
        let factory = self
            .factory
            .unwrap_or_else(|| Arc::new(DefaultDriverFactory));
        let pricing = Arc::new(self.pricing.unwrap_or_else(PricingTable::embedded));
        let mut shared = Shared::new(
            db,
            factory,
            self.hooks,
            pricing,
            self.policy,
            self.live_save,
        );
        shared.session_note = self.session_note;
        Ok(ChatStore {
            inner: Arc::new(StoreInner {
                shared: Arc::new(shared),
                runtimes: Mutex::new(HashMap::new()),
            }),
        })
    }
}

struct StoreInner {
    shared: Arc<Shared>,
    runtimes: Mutex<HashMap<ThreadId, ThreadRuntime>>,
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        let rts: Vec<ThreadRuntime> = self.runtimes.lock().drain().map(|(_, r)| r).collect();
        for rt in rts {
            rt.close();
        }
    }
}

/// Handle to the chat database and its live threads. Cheap to clone.
#[derive(Clone)]
pub struct ChatStore {
    inner: Arc<StoreInner>,
}

impl std::fmt::Debug for ChatStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatStore")
            .field("db", &self.inner.shared.db)
            .finish()
    }
}

/// What deleting a thread would do to its worktree (see [`ChatStore::delete_preview`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreePreview {
    pub path: PathBuf,
    /// The directory is still on disk.
    pub exists: bool,
    pub branch: Option<String>,
    /// Uncommitted changes (`None`: could not be determined).
    pub dirty: Option<bool>,
    /// Human-readable warnings from git (uncommitted files, unpushed commits, lock...).
    pub warnings: Vec<String>,
    /// `git diff --stat` of what would be lost.
    pub diff_stat: Option<String>,
    /// Ask the user before removing it.
    pub requires_confirmation: bool,
}

/// Answer of [`ChatStore::delete_preview`]: show it, then call `delete_thread`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletePreview {
    pub thread: ThreadRecord,
    pub message_count: usize,
    /// `None` when the thread has no worktree.
    pub worktree: Option<WorktreePreview>,
}

/// Options of [`ChatStore::delete_thread`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeleteOptions {
    /// Also remove the thread's worktree directory (the branch is always kept). Only with the
    /// user's confirmation.
    pub remove_worktree: bool,
    /// Remove a dirty or locked worktree anyway (discards uncommitted changes).
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteReport {
    pub worktree_removed: bool,
    /// Branch left behind by a removed worktree.
    pub branch_kept: Option<String>,
}

impl ChatStore {
    pub fn builder() -> ChatStoreBuilder {
        ChatStoreBuilder::default()
    }

    /// Open `chat.db` at `path` with the default services (real agent CLIs, no process hooks).
    pub fn open_at(path: impl Into<PathBuf>) -> Result<ChatStore> {
        Self::builder().path(path).open()
    }

    /// Open `%APPDATA%\Selachi\chat.db` (`SELACHI_DATA_DIR` overrides the directory).
    pub fn open_default() -> Result<ChatStore> {
        Self::builder().open()
    }

    pub fn db_path(&self) -> &Path {
        self.inner.shared.db.path()
    }

    /// Stream of [`ThreadUpdate`]s for every thread (coalesced: at most one per 16 ms per
    /// thread). Each call returns an independent receiver.
    pub fn updates(&self) -> UnboundedReceiver<ThreadUpdate> {
        self.inner.shared.subscribe()
    }

    fn announce(&self, id: ThreadId, status: ThreadStatus) {
        self.inner.shared.publish(ThreadUpdate {
            thread_id: id,
            revision: 0,
            status,
            changed: Changed {
                list: true,
                ..Changed::default()
            },
        });
    }

    // ----- create ----------------------------------------------------------

    /// Create a thread. With `spec.use_worktree` a git worktree `selachi/<slug>` is created first
    /// (`NotAGitRepo` if the project is not a repository) and the agent will run inside it.
    pub fn create_thread(&self, spec: ThreadSpec) -> Result<ThreadRecord> {
        if !spec.project_root.is_dir() {
            return Err(ChatError::Invalid(format!(
                "project folder not found: {}",
                spec.project_root.display()
            )));
        }
        let title = spec
            .title
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let worktree_path = if spec.use_worktree {
            Some(create_worktree(&spec.project_root, &title)?)
        } else {
            None
        };
        let id = self.inner.shared.db.insert_thread(NewThread {
            spec,
            title,
            worktree_path,
        })?;
        let rec = self
            .inner
            .shared
            .db
            .get_thread(id)?
            .ok_or_else(|| ChatError::NotFound(format!("thread {id}")))?;
        self.announce(id, rec.status);
        Ok(rec)
    }

    // ----- delegation lineage ----------------------------------------------

    /// Delegation lineage of a thread (`None`: unknown thread). See [`ThreadLink`].
    pub fn thread_link(&self, id: ThreadId) -> Result<Option<ThreadLink>> {
        self.inner.shared.db.get_link(id)
    }

    /// Direct children of `parent` (the threads it delegated), newest first, with live status.
    pub fn children(&self, parent: ThreadId) -> Result<Vec<ThreadRecord>> {
        let ids = self.inner.shared.db.list_children(parent)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = self.get_thread(id)? {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// Every delegated thread (archived included) with its lineage, newest first.
    pub fn delegated_threads(&self) -> Result<Vec<(ThreadRecord, ThreadLink)>> {
        let rows = self.inner.shared.db.list_delegated()?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, link) in rows {
            if let Some(t) = self.get_thread(id)? {
                out.push((t, link));
            }
        }
        Ok(out)
    }

    // ----- read ------------------------------------------------------------

    pub fn get_thread(&self, id: ThreadId) -> Result<Option<ThreadRecord>> {
        if let Some(rt) = self.inner.runtimes.lock().get(&id) {
            return Ok(Some(rt.record()));
        }
        self.inner.shared.db.get_thread(id)
    }

    /// The Claude account folder (`CLAUDE_CONFIG_DIR`) of a thread; `None` = the default account
    /// (or no such thread).
    pub fn thread_config_dir(&self, id: ThreadId) -> Option<String> {
        self.inner.shared.db.thread_config_dir(id).ok().flatten()
    }

    /// Threads matching `filter`, newest first. Open threads report their live status and
    /// metadata.
    pub fn list_threads(&self, filter: &ThreadFilter) -> Result<Vec<ThreadRecord>> {
        let mut all = self.inner.shared.db.list_threads()?;
        {
            let rts = self.inner.runtimes.lock();
            for t in &mut all {
                if let Some(rt) = rts.get(&t.id) {
                    *t = rt.record();
                }
            }
        }
        let want_project = filter.project.as_deref().map(path_key);
        all.retain(|t| {
            (match filter.archived {
                Archived::Exclude => !t.archived,
                Archived::Only => t.archived,
                Archived::Include => true,
            }) && want_project
                .as_ref()
                .is_none_or(|p| *p == path_key(&t.project_root))
                && filter.status.is_none_or(|s| s == t.status)
                && filter.group.is_none_or(|g| g == t.group())
        });
        all.sort_by_key(|t| std::cmp::Reverse((t.pinned, t.updated_ms, t.id)));
        Ok(all)
    }

    /// [`Self::list_threads`] split into Working / Waiting / Settled for the sidebar.
    pub fn grouped_threads(&self, filter: &ThreadFilter) -> Result<ThreadGroups> {
        Ok(ThreadGroups::from_threads(&self.list_threads(filter)?))
    }

    /// Threads whose title or message text matches `query` (empty = every thread, up to `limit`),
    /// newest first, with their message count. Archived threads are included. Open threads report
    /// their live status.
    pub fn search_threads(&self, query: &str, limit: usize) -> Result<Vec<ThreadSearchHit>> {
        let mut hits = self.inner.shared.db.search_threads(query, limit)?;
        {
            let rts = self.inner.runtimes.lock();
            for hit in &mut hits {
                if let Some(rt) = rts.get(&hit.thread.id) {
                    hit.thread = rt.record();
                }
            }
        }
        Ok(hits)
    }

    /// The plans agents proposed (`ExitPlanMode`), newest first, optionally of one thread
    /// (`scope`) and filtered by `query` (case-insensitive substring over the plan title and
    /// text and the thread title; empty = all). Open threads are read from memory (a plan still
    /// waiting in a live turn is not persisted yet), the rest from `chat.db`.
    pub fn list_plans(&self, scope: Option<ThreadId>, query: &str) -> Result<Vec<PlanSummary>> {
        let live: Vec<ThreadRuntime> = self
            .inner
            .runtimes
            .lock()
            .values()
            .filter(|rt| !rt.is_closed() && scope.is_none_or(|s| s == rt.id()))
            .cloned()
            .collect();
        let mut out = Vec::new();
        for rt in &live {
            let rec = rt.record();
            out.extend(rt.with_state(|s| thread_plans(&rec, &s.messages)));
        }
        let db = &self.inner.shared.db;
        for id in db.plan_thread_ids(scope)? {
            if live.iter().any(|rt| rt.id() == id) {
                continue;
            }
            let Some(rec) = db.get_thread(id)? else { continue };
            out.extend(thread_plans(&rec, &decode_messages(db.load_messages(id)?)));
        }
        out.retain(|p| p.matches(query));
        sort_newest_first(&mut out);
        Ok(out)
    }

    // ----- open / close ----------------------------------------------------

    /// The live runtime of a thread, loading its messages from the database the first time.
    /// Opening costs no thread and no process: the agent starts on the first `send`.
    pub fn open(&self, id: ThreadId) -> Result<ThreadRuntime> {
        let mut rts = self.inner.runtimes.lock();
        if let Some(rt) = rts.get(&id) {
            if !rt.is_closed() {
                return Ok(rt.clone());
            }
        }
        let rec = self
            .inner
            .shared
            .db
            .get_thread(id)?
            .ok_or_else(|| ChatError::NotFound(format!("thread {id}")))?;
        let rt = ThreadRuntime::load(self.inner.shared.clone(), rec)?;
        rts.insert(id, rt.clone());
        Ok(rt)
    }

    /// The runtime of a thread **only if it is already in memory** (never reads the database).
    /// What a passive observer (the agent map) uses: a thread nobody opened has no live state.
    pub fn loaded(&self, id: ThreadId) -> Option<ThreadRuntime> {
        self.inner
            .runtimes
            .lock()
            .get(&id)
            .filter(|rt| !rt.is_closed())
            .cloned()
    }

    /// Bring an open thread up to date with what another process wrote to the database (see
    /// [`ThreadRuntime`]). `false` when it is not open, nothing changed or it runs in this process.
    /// Blocks on the database: call it off the UI thread.
    pub fn sync_external(&self, id: ThreadId) -> Result<bool> {
        match self.loaded(id) {
            Some(rt) => rt.sync_from_db(),
            None => Ok(false),
        }
    }

    /// Close the runtime of a thread (stops its agent). The thread stays in the database.
    pub fn close_thread(&self, id: ThreadId) {
        let rt = self.inner.runtimes.lock().remove(&id);
        if let Some(rt) = rt {
            rt.close();
            self.announce(id, ThreadStatus::Idle);
        }
    }

    /// Rename a thread.
    pub fn rename_thread(&self, id: ThreadId, title: &str) -> Result<()> {
        let title = title.trim().to_string();
        self.inner.shared.db.set_title(id, title.clone())?;
        self.inner.shared.db.flush()?;
        if let Some(rt) = self.inner.runtimes.lock().get(&id) {
            rt.set_title(&title);
        }
        let status = self
            .get_thread(id)?
            .map_or(ThreadStatus::Idle, |t| t.status);
        self.announce(id, status);
        Ok(())
    }

    /// Archive (hide from the sidebar, stop the agent) or restore a thread. Archiving a pinned
    /// thread also unpins it.
    pub fn archive_thread(&self, id: ThreadId, archived: bool) -> Result<()> {
        if archived {
            self.close_thread(id);
        }
        self.inner.shared.db.set_archived(id, archived)?;
        self.inner.shared.db.flush()?;
        if let Some(rt) = self.inner.runtimes.lock().get(&id) {
            rt.set_pinned(false);
        }
        self.announce(id, ThreadStatus::Idle);
        Ok(())
    }

    /// Create a new, unarchived thread from a `selachi-chat/1` document produced by
    /// [`crate::export_json`]. Its title gets the `(importado) ` prefix.
    pub fn import_json(&self, json: &str) -> Result<ThreadRecord> {
        let conv = crate::export::import_json(json)?;
        let root = if conv.project_root.is_dir() {
            conv.project_root
        } else {
            std::env::current_dir()?
        };
        let mut spec = ThreadSpec::new(root, conv.agent);
        spec.title = Some(crate::export::imported_title(&conv.title));
        spec.model = conv.model;
        spec.effort = conv.effort;
        spec.permission = conv.permission;
        let rec = self.create_thread(spec)?;
        for m in &conv.messages {
            self.inner
                .shared
                .db
                .upsert_message(rec.id, crate::state::message_write(m))?;
        }
        if let Some(plan) = conv.plan {
            if let Ok(json) = serde_json::to_string(&plan) {
                self.inner.shared.db.save_plan(rec.id, json)?;
            }
        }
        self.inner.shared.db.flush()?;
        self.get_thread(rec.id)?
            .ok_or_else(|| ChatError::NotFound(format!("thread {}", rec.id)))
    }

    /// Pin a thread to the top of the sidebar («Fijadas») or unpin it.
    pub fn pin_thread(&self, id: ThreadId, pinned: bool) -> Result<()> {
        self.inner.shared.db.set_pinned(id, pinned)?;
        self.inner.shared.db.flush()?;
        if let Some(rt) = self.inner.runtimes.lock().get(&id) {
            rt.set_pinned(pinned);
        }
        let status = self
            .get_thread(id)?
            .map_or(ThreadStatus::Idle, |t| t.status);
        self.announce(id, status);
        Ok(())
    }

    // ----- fork / rewind ---------------------------------------------------

    /// Where a thread was forked from (`None`: not a fork).
    pub fn fork_origin(&self, id: ThreadId) -> Result<Option<ForkOrigin>> {
        self.inner.shared.db.get_fork_origin(id)
    }

    /// "Bifurcar desde aquí": create a new thread with the history of `source` up to `seq`
    /// (inclusive). The original is untouched. Same project, agent, model, effort, permission and
    /// Claude account; when the source runs in a worktree the fork gets its own one (`fork_title`
    /// names it). The fork gets no agent session, so its first turn seeds the agent with the
    /// copied history.
    pub fn fork_thread(&self, source: ThreadId, seq: u32) -> Result<ThreadRecord> {
        let rec = self
            .get_thread(source)?
            .ok_or_else(|| ChatError::NotFound(format!("thread {source}")))?;
        self.inner.shared.db.flush()?;
        let stored = self.inner.shared.db.load_messages(source)?;
        let copied: Vec<crate::db::StoredMessage> =
            stored.into_iter().filter(|m| m.seq <= seq).collect();
        let Some(last) = copied.last() else {
            return Err(ChatError::Invalid(format!(
                "el hilo no tiene mensajes hasta {seq}"
            )));
        };
        if last.seq != seq {
            return Err(ChatError::NotFound(format!("mensaje {seq}")));
        }
        let mut spec = ThreadSpec::new(rec.project_root.clone(), rec.agent.clone());
        spec.title = Some(fork_title(&rec));
        spec.model = rec.model.clone();
        spec.effort = rec.effort.clone();
        spec.permission = rec.permission;
        spec.config_dir = self.thread_config_dir(source);
        spec.use_worktree = rec.worktree_path.is_some();
        spec.checkpoint_before_turn = rec.checkpoint_before_turn;
        spec.fork = Some(ForkOrigin {
            thread: source,
            seq,
        });
        let fork = self.create_thread(spec)?;
        for m in &copied {
            let mut message = crate::state::message_from_row(
                m.seq,
                m.role,
                m.created_ms,
                &m.content_json,
                m.usage_json.as_deref(),
                m.cost_usd,
                m.cost_source.as_deref(),
            );
            // The source checkpoints belong to its worktree: the fork takes its own before each
            // turn instead of pointing at refs it cannot restore.
            message.checkpoint = None;
            self.inner
                .shared
                .db
                .upsert_message(fork.id, crate::state::message_write(&message))?;
        }
        self.inner.shared.db.set_reseed_pending(fork.id, true)?;
        self.inner.shared.db.flush()?;
        self.get_thread(fork.id)?
            .ok_or_else(|| ChatError::NotFound(format!("thread {}", fork.id)))
    }

    /// What "Restaurar hasta aquí" at `seq` would do (the prompt, its checkpoint and how many
    /// messages would be dropped). `NotFound` when `seq` is not a user message of `id`.
    pub fn rewind_target(&self, id: ThreadId, seq: u32) -> Result<RewindPoint> {
        if let Some(rt) = self.inner.runtimes.lock().get(&id) {
            if rt.status().is_busy() {
                return Err(ChatError::Invalid(
                    "no se puede rebobinar mientras el agente trabaja; interrúmpelo primero".into(),
                ));
            }
        }
        self.inner.shared.db.flush()?;
        let messages = decode_messages(self.inner.shared.db.load_messages(id)?);
        rewind_point(&messages, seq)
            .ok_or_else(|| ChatError::NotFound(format!("mensaje de usuario {seq}")))
    }

    // ----- delete ----------------------------------------------------------

    /// What deleting `id` involves: message count and, for a worktree thread, its path, branch,
    /// dirty state and git's warnings. Show this and ask before `delete_thread` with
    /// `remove_worktree`.
    pub fn delete_preview(&self, id: ThreadId) -> Result<DeletePreview> {
        let thread = self
            .get_thread(id)?
            .ok_or_else(|| ChatError::NotFound(format!("thread {id}")))?;
        let message_count = self.inner.shared.db.message_count(id)?;
        let worktree = thread
            .worktree_path
            .as_ref()
            .map(|wt| preview_worktree(&thread.project_root, wt));
        Ok(DeletePreview {
            thread,
            message_count,
            worktree,
        })
    }

    /// Delete a thread and its history (cascade). The agent is stopped first. The worktree is
    /// removed only with `opts.remove_worktree`; a dirty or locked one additionally needs
    /// `opts.force` (otherwise this fails and the thread is kept).
    pub fn delete_thread(&self, id: ThreadId, opts: DeleteOptions) -> Result<DeleteReport> {
        let thread = self
            .get_thread(id)?
            .ok_or_else(|| ChatError::NotFound(format!("thread {id}")))?;
        let rt = self.inner.runtimes.lock().remove(&id);
        if let Some(rt) = rt {
            rt.close();
        }
        let mut report = DeleteReport {
            worktree_removed: false,
            branch_kept: None,
        };
        if let (true, Some(wt)) = (opts.remove_worktree, thread.worktree_path.as_ref()) {
            let repo = git_svc::Repo::discover(&thread.project_root)?
                .ok_or_else(|| ChatError::NotAGitRepo(thread.project_root.clone()))?;
            let branch = repo
                .worktrees()?
                .into_iter()
                .find(|w| path_key(&w.path) == path_key(wt))
                .and_then(|w| w.branch);
            repo.remove_worktree(wt, opts.force)?;
            report.worktree_removed = true;
            report.branch_kept = branch;
        }
        self.inner.shared.db.delete_thread(id)?;
        self.announce(id, ThreadStatus::Idle);
        Ok(report)
    }

    // ----- lifecycle -------------------------------------------------------

    /// Block until everything queued is committed to `chat.db`.
    pub fn flush(&self) -> Result<()> {
        self.inner.shared.db.flush()
    }

    /// Close every open thread (stopping all agents) and flush. Also happens when the last
    /// clone of the store is dropped.
    pub fn shutdown(&self) {
        let rts: Vec<ThreadRuntime> = self.inner.runtimes.lock().drain().map(|(_, r)| r).collect();
        for rt in rts {
            rt.close();
        }
        if let Err(e) = self.flush() {
            log::warn!("chat_core: flush on shutdown failed: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Worktrees
// ---------------------------------------------------------------------------

/// `"Arregla el parser (v2)"` -> `"arregla-el-parser-v2"`: ASCII, lowercase, hyphens, <= 40 chars.
pub fn slugify(title: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for c in title.chars() {
        let c = match c {
            'á' | 'à' | 'ä' | 'â' | 'Á' | 'À' | 'Ä' | 'Â' => 'a',
            'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'Ó' | 'Ò' | 'Ö' | 'Ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
            'ñ' | 'Ñ' => 'n',
            other => other,
        };
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed: String = out.trim_matches('-').chars().take(40).collect();
    trimmed.trim_end_matches('-').to_string()
}

fn base36(mut n: u64) -> String {
    const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut s = Vec::new();
    while n > 0 {
        s.push(D[(n % 36) as usize]);
        n /= 36;
    }
    s.reverse();
    String::from_utf8_lossy(&s).into_owned()
}

/// Worktree short name for a thread title: the slug, or `hilo-<time>` when untitled or the slug
/// is not a valid worktree name.
pub fn worktree_name(title: &str) -> String {
    let slug = slugify(title);
    let name = if slug.is_empty() {
        format!("hilo-{}", base36((now_ms() / 1000) as u64))
    } else {
        slug
    };
    if git_svc::validate_worktree_name(&name).is_ok() {
        name
    } else {
        format!("hilo-{name}")
    }
}

fn create_worktree(project_root: &Path, title: &str) -> Result<PathBuf> {
    let repo = git_svc::Repo::discover(project_root)?
        .ok_or_else(|| ChatError::NotAGitRepo(project_root.to_path_buf()))?;
    let base = worktree_name(title);
    let mut last_err = None;
    for n in 1..=20 {
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        match repo.create_worktree(&git_svc::NewWorktree::new(&name)) {
            Ok(wt) => return Ok(wt.path),
            Err(git_svc::Error::InvalidArgument(m))
                if m.contains("already exists") || m.contains("already a worktree") =>
            {
                last_err = Some(git_svc::Error::InvalidArgument(m));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(last_err
        .map(ChatError::from)
        .unwrap_or_else(|| ChatError::Invalid("could not find a free worktree name".into())))
}

fn preview_worktree(project_root: &Path, wt: &Path) -> WorktreePreview {
    let mut p = WorktreePreview {
        path: wt.to_path_buf(),
        exists: wt.is_dir(),
        branch: None,
        dirty: None,
        warnings: Vec::new(),
        diff_stat: None,
        requires_confirmation: false,
    };
    let repo = match git_svc::Repo::discover(project_root) {
        Ok(Some(r)) => r,
        _ => {
            p.warnings
                .push("no se pudo abrir el repositorio del proyecto".into());
            p.requires_confirmation = p.exists;
            return p;
        }
    };
    if let Ok(list) = repo.worktrees() {
        p.branch = list
            .into_iter()
            .find(|w| path_key(&w.path) == path_key(wt))
            .and_then(|w| w.branch);
    }
    if p.exists {
        p.dirty = repo.worktree_is_dirty(wt).ok();
    }
    match repo.preflight_remove_worktree(wt) {
        Ok(pf) => {
            p.warnings = pf.warnings;
            p.diff_stat = pf.diff_stat;
            p.requires_confirmation = pf.requires_confirmation || p.dirty == Some(true);
        }
        Err(e) => {
            p.warnings.push(e.to_string());
            p.requires_confirmation = true;
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slugify("Arregla el parser (v2)"), "arregla-el-parser-v2");
        assert_eq!(slugify("  ¡Añadir pestañas! "), "anadir-pestanas");
        assert_eq!(slugify("---"), "");
        assert_eq!(slugify(&"a".repeat(100)).len(), 40);
        assert!(worktree_name("").starts_with("hilo-"));
        assert_eq!(worktree_name("Fix: login"), "fix-login");
        // reserved device name on Windows -> prefixed
        assert_eq!(worktree_name("con"), "hilo-con");
    }
}
