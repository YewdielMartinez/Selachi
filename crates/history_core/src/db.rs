//! The history database: `%APPDATA%\Selachi\history.db`.
//!
//! One writer thread owns the only write connection; [`HistoryDb::record`] queues and returns.
//! Reads use a separate read-only connection, so searching never waits for a write to commit.
//! Run [`HistoryDb::flush`] when a test (or a management action) needs read-your-writes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;
use rusqlite::{Connection, params, params_from_iter};
use store::paths::{clean_display, normalize_key};
use term_core::CommandOrigin;

/// Longest command kept (longer text is a pasted blob, not a command).
pub const MAX_COMMAND_LEN: usize = 4096;
/// Default row cap; older rows are pruned after every [`PRUNE_EVERY`] inserts.
pub const DEFAULT_MAX_ROWS: usize = 50_000;
const PRUNE_EVERY: u64 = 128;
/// Two runs of the same command in the same row within this window are the same interaction
/// (some integrations report `C`/`D` twice).
const DEDUP_WINDOW_MS: i64 = 5_000;
/// Search looks at most at this many recent matching rows.
const MAX_CANDIDATES: i64 = 20_000;
/// Fuzzy fallback looks at most at this many recent rows.
const MAX_FUZZY_ROWS: i64 = 12_000;
/// How long the writer waits for more work before sleeping.
const BATCH_WINDOW: Duration = Duration::from_millis(20);

type Op = Box<dyn FnOnce(&Connection) -> Result<()> + Send>;

struct Inner {
    tx: Option<Sender<Op>>,
    thread: Option<JoinHandle<()>>,
    reader: Mutex<Connection>,
    path: PathBuf,
    writes: AtomicU64,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Cheaply cloneable handle to the history database.
#[derive(Clone)]
pub struct HistoryDb {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for HistoryDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryDb")
            .field("path", &self.inner.path)
            .finish()
    }
}

/// A command to record.
#[derive(Debug, Clone, Default)]
pub struct NewCommand {
    pub command: String,
    pub cwd: String,
    /// Repository / project root the command belongs to (display form).
    pub project: Option<String>,
    /// Unix ms when it started. `None` = now.
    pub started_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<i64>,
    /// Tab label (what the sidebar shows).
    pub tab: Option<String>,
    pub session_id: Option<String>,
    /// Who started it (`User` unless the app says otherwise, see `term_core::CommandOrigin`).
    pub origin: CommandOrigin,
}

impl NewCommand {
    pub fn new(command: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            cwd: cwd.into(),
            ..Self::default()
        }
    }
}

/// Which runs a search keeps, by who started them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OriginFilter {
    /// Every run.
    #[default]
    All,
    /// Only the runs the user started ("Míos").
    User,
    /// Runs started by an agent, the chat or a task ("Agentes").
    Agents,
}

/// Filters of the history search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryFilter {
    /// Only the runs started by this kind of origin.
    pub origin: OriginFilter,
    /// Only commands run in this project (git root / project folder).
    pub project: Option<String>,
    /// Only commands whose last run failed.
    pub failed_only: bool,
    /// Only runs since local midnight.
    pub today: bool,
    /// Prefer rows run in this folder (a boost, not a filter).
    pub cwd: Option<String>,
}

impl HistoryFilter {
    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn origin(mut self, origin: OriginFilter) -> Self {
        self.origin = origin;
        self
    }
}

/// One distinct command in the results (aggregated over all its runs).
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub command: String,
    pub count: u32,
    pub last_started_ms: i64,
    pub last_cwd: String,
    pub last_project: Option<String>,
    pub last_tab: Option<String>,
    pub last_exit_code: Option<i32>,
    pub last_duration_ms: Option<i64>,
    /// Who started its most recent run (within the filter).
    pub last_origin: CommandOrigin,
    /// It was run at least once in the project passed to [`HistoryFilter::project`].
    pub ran_in_project: bool,
    pub score: f64,
}

/// History error (small and self-contained: the UI only shows it).
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("i/o en {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("el hilo de escritura del historial no está disponible")]
    WriterClosed,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] store::StoreError),
}

pub type Result<T> = std::result::Result<T, HistoryError>;

/// Unix milliseconds now.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `%APPDATA%\Selachi\history.db` (parent created).
pub fn default_path() -> Result<PathBuf> {
    Ok(store::paths::app_data_dir()?.join("history.db"))
}

impl HistoryDb {
    /// Open (creating and migrating) `%APPDATA%\Selachi\history.db`.
    pub fn open_default() -> Result<HistoryDb> {
        Self::open(&default_path()?)
    }

    /// Open (creating and migrating) the database at `path`.
    pub fn open(path: &Path) -> Result<HistoryDb> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir).map_err(|e| HistoryError::Io {
                path: dir.to_path_buf(),
                source: e,
            })?;
        }
        let mut writer = Connection::open(path)?;
        writer.busy_timeout(Duration::from_secs(5))?;
        writer.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        writer.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&mut writer)?;

        let reader = Connection::open(path)?;
        reader.busy_timeout(Duration::from_secs(5))?;
        reader.pragma_update(None, "query_only", "ON")?;

        let (tx, rx) = channel::<Op>();
        let thread = std::thread::Builder::new()
            .name("selachi-history".into())
            .spawn(move || writer_loop(writer, rx))
            .map_err(|e| HistoryError::Io {
                path: path.to_path_buf(),
                source: e,
            })?;

        Ok(HistoryDb {
            inner: Arc::new(Inner {
                tx: Some(tx),
                thread: Some(thread),
                reader: Mutex::new(reader),
                path: path.to_path_buf(),
                writes: AtomicU64::new(0),
            }),
        })
    }

    /// Queue a command. Sensitive-looking, empty, space-prefixed and over-long commands are
    /// silently skipped; consecutive duplicates are folded. Returns as soon as it is queued.
    pub fn record(&self, cmd: NewCommand) -> Result<()> {
        if !should_record(&cmd.command) {
            return Ok(());
        }
        let started = cmd.started_ms.unwrap_or_else(now_ms);
        let cwd = clean_display(&cmd.cwd);
        let project = cmd.project.as_deref().map(clean_display);
        let command = cmd.command.trim_end().to_string();
        let row = StoredCommand {
            started_ms: started,
            command,
            cwd,
            project,
            exit_code: cmd.exit_code,
            duration_ms: cmd.duration_ms,
            tab: cmd.tab,
            session_id: cmd.session_id,
            origin: cmd.origin,
        };
        let writes = {
            // The atomic lives in `Inner`; the closure needs an owned handle to it, so the
            // counter is bumped before queueing (an approximation is enough for pruning).
            self.inner.writes.fetch_add(1, Ordering::Relaxed) + 1
        };
        let prune = writes.is_multiple_of(PRUNE_EVERY);
        self.exec(move |conn| {
            insert_row(conn, &row)?;
            if prune {
                prune_rows(conn, DEFAULT_MAX_ROWS)?;
            }
            Ok(())
        })
    }

    /// Delete the oldest rows above `max_rows`. Blocks until done (management action / tests).
    pub fn prune(&self, max_rows: usize) -> Result<usize> {
        let deleted = Arc::new(AtomicU64::new(0));
        let out = deleted.clone();
        self.exec_sync(move |conn| {
            let n = prune_rows(conn, max_rows)?;
            out.store(n as u64, Ordering::Relaxed);
            Ok(())
        })?;
        Ok(deleted.load(Ordering::Relaxed) as usize)
    }

    /// Row count (tests and diagnostics).
    pub fn count(&self) -> Result<usize> {
        let reader = self.reader()?;
        let n: i64 = reader.query_row("SELECT count(*) FROM command_history", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /// Search the history. `query` words are matched as token prefixes (and, if that finds
    /// nothing, as a fuzzy subsequence); an empty query lists everything.
    pub fn search(
        &self,
        query: &str,
        filter: &HistoryFilter,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>> {
        let project_key = filter
            .project
            .as_deref()
            .map(|p| normalize_key(&clean_display(p)))
            .unwrap_or_default();
        let cwd_key = filter
            .cwd
            .as_deref()
            .map(|c| normalize_key(&clean_display(c)))
            .unwrap_or_default();
        let today_cutoff = filter.today.then(today_start_ms);
        let query_lc = query.trim().to_lowercase();

        let mut entries =
            self.search_sql(&query_lc, filter, today_cutoff, &project_key, &cwd_key)?;
        if entries.is_empty() && !query_lc.is_empty() {
            entries = self.search_fuzzy(&query_lc, filter, today_cutoff, &project_key, &cwd_key)?;
        }

        let now = now_ms();
        for e in &mut entries {
            e.score = score(now, e, !project_key.is_empty(), &cwd_key);
        }
        entries.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(b.last_started_ms.cmp(&a.last_started_ms))
                .then_with(|| a.command.cmp(&b.command))
        });
        entries.truncate(limit);
        Ok(entries)
    }

    fn search_sql(
        &self,
        query_lc: &str,
        filter: &HistoryFilter,
        today_cutoff: Option<i64>,
        project_key: &str,
        cwd_key: &str,
    ) -> Result<Vec<HistoryEntry>> {
        let (filter_sql, mut vals) = filter_sql(filter, today_cutoff);
        let candidates = if query_lc.is_empty() {
            format!(
                "SELECT h.id FROM command_history h WHERE {filter_sql} \
                 ORDER BY h.started_ms DESC, h.id DESC LIMIT {MAX_CANDIDATES}"
            )
        } else if let Some(fts) = fts_query(query_lc) {
            let mut with_fts = vec![Value::Text(fts)];
            with_fts.append(&mut vals);
            vals = with_fts;
            format!(
                "SELECT h.id FROM command_history h \
                 JOIN command_fts f ON f.rowid = h.id \
                 WHERE command_fts MATCH ? AND {filter_sql} \
                 ORDER BY h.id DESC LIMIT {MAX_CANDIDATES}"
            )
        } else {
            vals.push(Value::Text(format!("%{}%", escape_like(query_lc))));
            format!(
                "SELECT h.id FROM command_history h WHERE {filter_sql} \
                 AND h.command LIKE ? ESCAPE '\\' ORDER BY h.id DESC LIMIT {MAX_CANDIDATES}"
            )
        };
        self.aggregate(&candidates, project_key, cwd_key, vals, filter.origin)
    }

    fn search_fuzzy(
        &self,
        query_lc: &str,
        filter: &HistoryFilter,
        today_cutoff: Option<i64>,
        project_key: &str,
        cwd_key: &str,
    ) -> Result<Vec<HistoryEntry>> {
        let (filter_sql, vals) = filter_sql(filter, today_cutoff);
        let candidates = format!(
            "SELECT h.id FROM command_history h WHERE {filter_sql} \
             ORDER BY h.started_ms DESC, h.id DESC LIMIT {MAX_FUZZY_ROWS}"
        );
        let mut entries = self.aggregate(&candidates, project_key, cwd_key, vals, filter.origin)?;
        entries.retain_mut(|e| {
            let f = fuzzy_score(query_lc, &e.command.to_lowercase());
            if f > 0.0 {
                e.score += f;
                true
            } else {
                false
            }
        });
        Ok(entries)
    }

    fn aggregate(
        &self,
        candidates: &str,
        project_key: &str,
        cwd_key: &str,
        mut vals: Vec<Value>,
        origin: OriginFilter,
    ) -> Result<Vec<HistoryEntry>> {
        // The aggregate query's own first parameter is the project key. The "last run" columns
        // only look at runs inside the same scope (project and origin), so the entry shows the
        // latest run the user is looking at, and `count` counts those runs.
        let mut all = vec![
            Value::Text(project_key.to_string()),
            Value::Text(cwd_key.to_string()),
        ];
        all.append(&mut vals);
        let origin_and = origin_condition("x", origin).map_or(String::new(), |c| format!(" AND {c}"));
        let last = |column: &str| {
            format!(
                "(SELECT {column} FROM command_history x WHERE x.command = h.command \
                 AND (?1 = '' OR x.project_key = ?1){origin_and} \
                 ORDER BY x.started_ms DESC, x.id DESC LIMIT 1)"
            )
        };
        let sql = format!(
            "SELECT h.command, count(*), max(h.started_ms), {}, {}, {}, {}, {}, \
                    sum(h.project_key = ?1), sum(h.cwd_key = ?2), {} \
             FROM command_history h WHERE h.id IN ({candidates}) GROUP BY h.command",
            last("x.cwd"),
            last("x.exit_code"),
            last("x.duration_ms"),
            last("x.project"),
            last("x.tab"),
            last("x.origin"),
        );
        let reader = self.reader()?;
        let mut stmt = reader.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(all.iter()), |r| {
            let count: i64 = r.get(1)?;
            let in_project: i64 = r.get(8)?;
            let origin: String = r.get(10)?;
            Ok(HistoryEntry {
                command: r.get(0)?,
                count: count.max(0) as u32,
                last_started_ms: r.get(2)?,
                last_cwd: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                last_exit_code: r.get(4)?,
                last_duration_ms: r.get(5)?,
                last_project: r.get(6)?,
                last_tab: r.get(7)?,
                last_origin: origin_from_str(&origin),
                ran_in_project: !project_key.is_empty() && in_project > 0,
                score: 0.0,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    fn reader(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.inner
            .reader
            .lock()
            .map_err(|_| HistoryError::Invalid("historial bloqueado".into()))
    }

    fn exec(&self, run: impl FnOnce(&Connection) -> Result<()> + Send + 'static) -> Result<()> {
        let tx = self.inner.tx.as_ref().ok_or(HistoryError::WriterClosed)?;
        tx.send(Box::new(run))
            .map_err(|_| HistoryError::WriterClosed)
    }

    fn exec_sync(
        &self,
        run: impl FnOnce(&Connection) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let (done_tx, done_rx) = channel::<std::result::Result<(), String>>();
        self.exec(move |conn| {
            let res = run(conn);
            let _ = done_tx.send(res.as_ref().map(|_| ()).map_err(|e| e.to_string()));
            res
        })?;
        match done_rx.recv() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(HistoryError::Invalid(e)),
            Err(_) => Err(HistoryError::WriterClosed),
        }
    }

    /// Wait until everything queued so far has been committed.
    pub fn flush(&self) -> Result<()> {
        self.exec_sync(|_| Ok(()))
    }
}

struct StoredCommand {
    started_ms: i64,
    command: String,
    cwd: String,
    project: Option<String>,
    exit_code: Option<i32>,
    duration_ms: Option<i64>,
    tab: Option<String>,
    session_id: Option<String>,
    origin: CommandOrigin,
}

fn insert_row(conn: &Connection, row: &StoredCommand) -> Result<()> {
    let cwd_key = normalize_key(&row.cwd);
    let project_key = row
        .project
        .as_deref()
        .map(normalize_key)
        .unwrap_or_default();
    let tab = row.tab.as_deref().unwrap_or("");
    // Consecutive duplicate: the last row of the same tab/session has the same text, folder and
    // outcome and is close enough in time to be the same interaction reported twice.
    let last: Option<(String, String, Option<i32>, i64, String)> = conn
        .query_row(
            "SELECT command, cwd_key, exit_code, started_ms, origin FROM command_history
             WHERE tab = ?1 AND (session_id IS ?2) ORDER BY id DESC LIMIT 1",
            params![tab, row.session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, String>(4)?)),
        )
        .ok();
    // Someone else starting the same command is a different run, not a repeat.
    if let Some((command, last_cwd, exit, ts, origin)) = last
        && command == row.command
        && last_cwd == cwd_key
        && exit == row.exit_code
        && origin == origin_str(row.origin)
        && (row.started_ms - ts).abs() <= DEDUP_WINDOW_MS
    {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO command_history(
             started_ms, command, command_key, cwd, cwd_key, project, project_key,
             exit_code, duration_ms, tab, session_id, origin
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?
    .execute(params![
        row.started_ms,
        row.command,
        row.command.to_lowercase(),
        row.cwd,
        cwd_key,
        row.project,
        project_key,
        row.exit_code,
        row.duration_ms,
        tab,
        row.session_id,
        origin_str(row.origin),
    ])?;
    Ok(())
}

fn prune_rows(conn: &Connection, max_rows: usize) -> Result<usize> {
    if max_rows == 0 {
        return Ok(0);
    }
    let n = conn.execute(
        "DELETE FROM command_history WHERE id IN (
             SELECT id FROM command_history ORDER BY started_ms DESC, id DESC
             LIMIT -1 OFFSET ?1)",
        params![max_rows as i64],
    )?;
    Ok(n)
}

fn filter_sql(filter: &HistoryFilter, today_cutoff: Option<i64>) -> (String, Vec<Value>) {
    let mut conditions: Vec<&str> = vec!["1 = 1"];
    let mut vals = Vec::new();
    if filter.project.is_some() {
        conditions.push("h.project_key = ?");
        vals.push(Value::Text(normalize_key(&clean_display(
            filter.project.as_deref().unwrap_or_default(),
        ))));
    }
    if filter.failed_only {
        conditions.push("h.exit_code IS NOT NULL AND h.exit_code <> 0");
    }
    if let Some(cutoff) = today_cutoff {
        conditions.push("h.started_ms >= ?");
        vals.push(Value::Integer(cutoff));
    }
    if let Some(cond) = origin_condition("h", filter.origin) {
        conditions.push(cond);
    }
    (conditions.join(" AND "), vals)
}

/// The SQL condition of an origin filter on the table alias `alias` (`None` = no condition).
/// The values are constants, so they are written in the SQL and need no parameter.
fn origin_condition(alias: &str, origin: OriginFilter) -> Option<&'static str> {
    match (alias, origin) {
        ("h", OriginFilter::User) => Some("h.origin = 'user'"),
        ("h", OriginFilter::Agents) => Some("h.origin IN ('agent', 'task')"),
        ("x", OriginFilter::User) => Some("x.origin = 'user'"),
        ("x", OriginFilter::Agents) => Some("x.origin IN ('agent', 'task')"),
        _ => None,
    }
}

/// The stored text of an origin (the `origin` column).
fn origin_str(origin: CommandOrigin) -> &'static str {
    match origin {
        CommandOrigin::User => "user",
        CommandOrigin::Agent => "agent",
        CommandOrigin::Task => "task",
    }
}

/// The origin of a stored row; anything unknown counts as the user's.
fn origin_from_str(text: &str) -> CommandOrigin {
    match text {
        "agent" => CommandOrigin::Agent,
        "task" => CommandOrigin::Task,
        _ => CommandOrigin::User,
    }
}

fn writer_loop(conn: Connection, rx: Receiver<Op>) {
    loop {
        let first = match rx.recv_timeout(BATCH_WINDOW) {
            Ok(op) => op,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let mut ops = vec![first];
        while ops.len() < 1024 {
            match rx.try_recv() {
                Ok(op) => ops.push(op),
                Err(_) => break,
            }
        }
        for op in ops {
            if let Err(e) = op(&conn) {
                log::warn!("history_core: no se pudo escribir en el historial: {e}");
            }
        }
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let current: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            r#"
CREATE TABLE command_history(
    id          INTEGER PRIMARY KEY,
    started_ms  INTEGER NOT NULL,
    command     TEXT    NOT NULL,
    command_key TEXT    NOT NULL,
    cwd         TEXT    NOT NULL,
    cwd_key     TEXT    NOT NULL,
    project     TEXT,
    project_key TEXT    NOT NULL DEFAULT '',
    exit_code   INTEGER,
    duration_ms INTEGER,
    tab         TEXT    NOT NULL DEFAULT '',
    session_id  TEXT
);
CREATE INDEX idx_history_started ON command_history(started_ms);
CREATE INDEX idx_history_project ON command_history(project_key, started_ms);
CREATE INDEX idx_history_tab ON command_history(tab, id);

CREATE VIRTUAL TABLE command_fts USING fts5(
    command,
    content='command_history',
    content_rowid='id',
    tokenize='unicode61 remove_diacritics 2',
    prefix='2 3'
);
CREATE TRIGGER command_history_ai AFTER INSERT ON command_history BEGIN
    INSERT INTO command_fts(rowid, command) VALUES (new.id, new.command);
END;
CREATE TRIGGER command_history_ad AFTER DELETE ON command_history BEGIN
    INSERT INTO command_fts(command_fts, rowid, command) VALUES ('delete', old.id, old.command);
END;
PRAGMA user_version = 1;
"#,
        )?;
        tx.commit()?;
    }
    if current < 2 {
        // Who started each command. Rows from before it were typed by the user (the only
        // origin there was), so the default is the right answer for them.
        let tx = conn.transaction()?;
        tx.execute_batch(
            r#"
ALTER TABLE command_history ADD COLUMN origin TEXT NOT NULL DEFAULT 'user';
CREATE INDEX idx_history_origin ON command_history(origin, project_key, started_ms);
PRAGMA user_version = 2;
"#,
        )?;
        tx.commit()?;
    }
    Ok(())
}

fn should_record(command: &str) -> bool {
    !command.trim().is_empty()
        && !command.starts_with(' ')
        && command.len() <= MAX_COMMAND_LEN
        && !looks_sensitive(command)
}

/// Heuristic secret detector. Errs on the side of not storing (re-exported from `store`, the
/// single source of truth for what the history must not keep).
pub fn looks_sensitive(command: &str) -> bool {
    store::looks_sensitive(command)
}

fn today_start_ms() -> i64 {
    use chrono::Local;
    Local::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| dt.and_local_timezone(Local).single())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| now_ms() - 86_400_000)
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn fts_query(q: &str) -> Option<String> {
    let words: Vec<String> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\"*"))
        .collect();
    if words.is_empty() {
        None
    } else {
        Some(words.join(" "))
    }
}

/// Subsequence match score: `0` when `needle` is not a subsequence of `hay`, higher when the
/// characters appear early and close together. Case-insensitive (`hay` already lowercase).
fn fuzzy_score(needle: &str, hay: &str) -> f64 {
    let mut positions = Vec::with_capacity(needle.len());
    let mut from = 0;
    for ch in needle.chars() {
        let Some(i) = hay[from..].find(ch) else {
            return 0.0;
        };
        positions.push(from + i);
        from += i + ch.len_utf8();
    }
    let Some(&first) = positions.first() else {
        return 0.0;
    };
    let span = positions.last().map_or(0, |last| last - first + 1);
    let density = needle.chars().count() as f64 / span.max(1) as f64;
    (1.0 / (1.0 + first as f64 * 0.05)) * density
}

const HALF_LIFE_DAYS: f64 = 7.0;
const W_RECENCY: f64 = 1.0;
const W_FREQUENCY: f64 = 0.7;
const W_PROJECT: f64 = 0.6;
const W_CWD: f64 = 0.9;
const FAIL_PENALTY: f64 = 0.25;

fn score(now: i64, e: &HistoryEntry, wants_project: bool, cwd_key: &str) -> f64 {
    let age_days = ((now - e.last_started_ms).max(0) as f64) / 86_400_000.0;
    let recency = 0.5f64.powf(age_days / HALF_LIFE_DAYS);
    let frequency = (((1 + e.count) as f64).ln() / 33f64.ln()).min(1.0);
    let project = if wants_project && e.ran_in_project {
        1.0
    } else {
        0.0
    };
    let cwd = if !cwd_key.is_empty() && normalize_key(&e.last_cwd) == cwd_key {
        1.0
    } else {
        0.0
    };
    let failed = e.last_exit_code.is_some_and(|c| c != 0);
    (W_RECENCY * recency + W_FREQUENCY * frequency + W_PROJECT * project + W_CWD * cwd)
        * if failed { 1.0 - FAIL_PENALTY } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (tempfile::TempDir, HistoryDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = HistoryDb::open(&dir.path().join("history.db")).unwrap();
        (dir, db)
    }

    fn cmd(text: &str, cwd: &str, ts: i64) -> NewCommand {
        NewCommand {
            started_ms: Some(ts),
            ..NewCommand::new(text, cwd)
        }
    }

    #[test]
    fn records_searches_and_deduplicates_consecutive() {
        let (_d, db) = temp_db();
        db.record(cmd("git status", r"C:\proj", 1_000)).unwrap();
        // Same command, same folder, within the dedup window: one row.
        db.record(cmd("git status", r"C:\proj", 1_500)).unwrap();
        db.record(cmd("git commit -m wip", r"C:\proj", 2_000))
            .unwrap();
        db.flush().unwrap();
        assert_eq!(db.count().unwrap(), 2);
        let rows = db.search("", &HistoryFilter::default(), 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].command, "git commit -m wip");
        let hit = db.search("git st", &HistoryFilter::default(), 10).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].command, "git status");
        assert_eq!(hit[0].count, 1, "the duplicate was folded");
    }

    #[test]
    fn fuzzy_and_empty_queries() {
        let (_d, db) = temp_db();
        for c in [
            "git checkout main",
            "cargo build --release",
            "docker compose logs -f web",
        ] {
            db.record(cmd(c, r"C:\p", now_ms())).unwrap();
        }
        db.flush().unwrap();
        let names = |q: &str| -> Vec<String> {
            db.search(q, &HistoryFilter::default(), 10)
                .unwrap()
                .into_iter()
                .map(|e| e.command)
                .collect()
        };
        assert_eq!(names("git ch"), vec!["git checkout main"]);
        assert_eq!(names("rel"), vec!["cargo build --release"]);
        assert_eq!(names("gco"), vec!["git checkout main"], "fuzzy fallback");
        assert_eq!(names("zzz"), Vec::<String>::new());
        assert_eq!(names("").len(), 3);
    }

    #[test]
    fn filters_project_failed_and_today() {
        let (_d, db) = temp_db();
        let now = now_ms();
        let mut a = NewCommand {
            project: Some(r"C:\proj-a".into()),
            exit_code: Some(0),
            ..cmd("cargo test", r"C:\proj-a\src", now)
        };
        a.exit_code = Some(1);
        db.record(a).unwrap();
        db.record(NewCommand {
            project: Some(r"C:\proj-a".into()),
            exit_code: Some(0),
            ..cmd("cargo build", r"C:\proj-a", now)
        })
        .unwrap();
        db.record(NewCommand {
            project: Some(r"C:\proj-b".into()),
            exit_code: Some(0),
            ..cmd("npm test", r"C:\proj-b", now - 3 * 86_400_000)
        })
        .unwrap();
        db.flush().unwrap();

        let by_project = db
            .search("", &HistoryFilter::default().project(r"C:\proj-a"), 10)
            .unwrap();
        assert_eq!(by_project.len(), 2);
        assert!(by_project.iter().all(|e| e.ran_in_project));

        let failed = db
            .search(
                "",
                &HistoryFilter {
                    failed_only: true,
                    ..Default::default()
                },
                10,
            )
            .unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].command, "cargo test");

        let today = db
            .search(
                "",
                &HistoryFilter {
                    today: true,
                    ..Default::default()
                },
                10,
            )
            .unwrap();
        assert_eq!(today.len(), 2);
        assert!(today.iter().all(|e| e.command != "npm test"));

        // The cwd is a boost, not a filter.
        let cwd = db
            .search("cargo", &HistoryFilter::default().cwd(r"C:\proj-a"), 10)
            .unwrap();
        assert_eq!(cwd[0].command, "cargo build", "same cwd wins");
    }

    #[test]
    fn prunes_oldest_rows_above_cap() {
        let (_d, db) = temp_db();
        for (i, c) in ["one", "two", "three", "four"].iter().enumerate() {
            db.record(cmd(c, r"C:\p", 1_000 + i as i64)).unwrap();
        }
        db.flush().unwrap();
        assert_eq!(db.prune(2).unwrap(), 2);
        let left: Vec<String> = db
            .search("", &HistoryFilter::default(), 10)
            .unwrap()
            .into_iter()
            .map(|e| e.command)
            .collect();
        assert_eq!(left, vec!["four", "three"]);
        assert_eq!(
            db.search("one", &HistoryFilter::default(), 10)
                .unwrap()
                .len(),
            0
        );
    }

    fn by(text: &str, cwd: &str, ts: i64, origin: CommandOrigin) -> NewCommand {
        NewCommand {
            origin,
            ..cmd(text, cwd, ts)
        }
    }

    fn names(db: &HistoryDb, filter: &HistoryFilter) -> Vec<String> {
        db.search("", filter, 50)
            .unwrap()
            .into_iter()
            .map(|e| e.command)
            .collect()
    }

    #[test]
    fn stores_who_started_each_command_and_filters_by_it() {
        let (_d, db) = temp_db();
        db.record(by("ls", r"C:\p", 1_000, CommandOrigin::User)).unwrap();
        db.record(by("claude", r"C:\p", 2_000, CommandOrigin::Agent)).unwrap();
        db.record(by("npm test", r"C:\p", 3_000, CommandOrigin::Task)).unwrap();
        db.flush().unwrap();

        let mine = names(&db, &HistoryFilter::default().origin(OriginFilter::User));
        assert_eq!(mine, vec!["ls"]);
        let agents = names(&db, &HistoryFilter::default().origin(OriginFilter::Agents));
        assert_eq!(agents.len(), 2, "agent and task runs together");
        assert!(agents.contains(&"claude".to_string()));
        assert!(agents.contains(&"npm test".to_string()));
        assert_eq!(names(&db, &HistoryFilter::default()).len(), 3, "All keeps everything");

        let rows = db.search("", &HistoryFilter::default(), 10).unwrap();
        let origin_of = |c: &str| rows.iter().find(|e| e.command == c).unwrap().last_origin;
        assert_eq!(origin_of("claude"), CommandOrigin::Agent);
        assert_eq!(origin_of("npm test"), CommandOrigin::Task);
        assert_eq!(origin_of("ls"), CommandOrigin::User);
    }

    #[test]
    fn a_command_both_run_by_the_user_and_an_agent_is_one_entry() {
        let (_d, db) = temp_db();
        db.record(by("git status", r"C:\p", 1_000, CommandOrigin::User)).unwrap();
        // Same text in the same tab a moment later, but started by an agent: another run.
        db.record(by("git status", r"C:\p", 1_500, CommandOrigin::Agent)).unwrap();
        db.flush().unwrap();
        assert_eq!(db.count().unwrap(), 2, "different origin is not folded");

        let all = db.search("", &HistoryFilter::default(), 10).unwrap();
        assert_eq!(all.len(), 1, "one entry per command text");
        assert_eq!(all[0].count, 2);
        assert_eq!(all[0].last_origin, CommandOrigin::Agent, "the latest run wins");

        let mine = db
            .search("", &HistoryFilter::default().origin(OriginFilter::User), 10)
            .unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].count, 1, "only the user's runs are counted under Míos");
        assert_eq!(mine[0].last_origin, CommandOrigin::User);
    }

    #[test]
    fn project_and_origin_filters_combine() {
        let (_d, db) = temp_db();
        let in_a = |text: &str, ts: i64, origin| NewCommand {
            project: Some(r"C:\proj-a".into()),
            ..by(text, r"C:\proj-a", ts, origin)
        };
        db.record(in_a("cargo build", 1_000, CommandOrigin::User)).unwrap();
        db.record(in_a("cargo check", 2_000, CommandOrigin::Agent)).unwrap();
        db.record(by("npm run dev", r"C:\proj-b", 3_000, CommandOrigin::User)).unwrap();
        db.flush().unwrap();

        let mine_here = HistoryFilter::default()
            .project(r"C:\proj-a")
            .origin(OriginFilter::User);
        assert_eq!(names(&db, &mine_here), vec!["cargo build"]);
        let all_here = HistoryFilter::default().project(r"C:\proj-a");
        assert_eq!(names(&db, &all_here).len(), 2);
        assert_eq!(names(&db, &HistoryFilter::default().origin(OriginFilter::User)).len(), 2);
    }

    #[test]
    fn migrates_a_version_one_database_keeping_its_rows_as_user() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        {
            // The schema before `origin` existed (version 1), with one old row.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE command_history(
                    id INTEGER PRIMARY KEY, started_ms INTEGER NOT NULL, command TEXT NOT NULL,
                    command_key TEXT NOT NULL, cwd TEXT NOT NULL, cwd_key TEXT NOT NULL,
                    project TEXT, project_key TEXT NOT NULL DEFAULT '', exit_code INTEGER,
                    duration_ms INTEGER, tab TEXT NOT NULL DEFAULT '', session_id TEXT);
                 INSERT INTO command_history(started_ms, command, command_key, cwd, cwd_key)
                    VALUES (1000, 'make', 'make', 'C:/p', 'c:/p');
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let db = HistoryDb::open(&path).unwrap();
        assert_eq!(
            names(&db, &HistoryFilter::default().origin(OriginFilter::User)),
            vec!["make"],
            "old rows are the user's"
        );
        assert!(names(&db, &HistoryFilter::default().origin(OriginFilter::Agents)).is_empty());
    }

    #[test]
    fn never_stores_secrets_or_space_prefixed() {
        let (_d, db) = temp_db();
        db.record(cmd("export API_KEY=abc", r"C:\p", 1)).unwrap();
        db.record(cmd(" tool --password hunter2", r"C:\p", 2))
            .unwrap();
        db.record(cmd("ls", r"C:\p", 3)).unwrap();
        db.record(cmd("   ", r"C:\p", 4)).unwrap();
        db.flush().unwrap();
        let rows = db.search("", &HistoryFilter::default(), 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].command, "ls");
    }
}
