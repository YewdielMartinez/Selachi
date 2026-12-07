//! `UsageModel`: the panel's data, refreshed **on demand**.
//!
//! * No timers for the snapshot. The host (which already scans the agents' logs every 60 s while its window is
//!   focused) calls [`UsageModel::notify_scanned`] after each scan; that is the only periodic
//!   trigger. Changing the range, the active session or the project root also refreshes.
//! * Hidden = no queries. A refresh requested while no view is painted only marks the model dirty;
//!   the first paint afterwards runs it.
//! * Queries run on gpui's background executor, one at a time; a request that arrives meanwhile is
//!   coalesced into a single follow-up query. Dropping the model (or hiding it) cancels the task.
//!
//! Live limits (see [`crate::live`]): while the panel is visible the model asks each enabled
//! provider once when it opens, then every [`LIVE_INTERVAL`](crate::live::LIVE_INTERVAL), with a
//! backoff after failures. Hidden, the loop task is dropped: no timer, no request.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_svc::Store;
use agents_svc::live_limits::{LimitError, LimitProvider, ProviderLimits};
use chrono::Weekday;
use gpui::{Context, SharedString, Task};

use crate::data::{UsageAccount, UsageQuery, UsageRange, UsageSnapshot};
use crate::live::{LiveEntry, counts_as_failure, live_delay};
use crate::source::{LiveLimitSource, StoreSource, UsageSource};

pub struct UsageModel {
    source: Option<Arc<dyn UsageSource>>,
    range: UsageRange,
    session_id: Option<String>,
    project_root: Option<String>,
    /// Claude accounts the host knows (empty = no accounts: no selector, no filter).
    accounts: Vec<UsageAccount>,
    /// Id of the account new chats use (empty = the default one).
    active_account: String,
    /// The account the numbers show: `None` = every account.
    account: Option<String>,
    snapshot: Option<Arc<UsageSnapshot>>,
    error: Option<SharedString>,
    /// First day of the week of the "Semana" range (`[agents] usage_week_start`); `None` until the
    /// host says (Monday).
    week_start: Option<Weekday>,
    /// `[agents] show_estimates`: when false the panel hides every estimated figure.
    show_estimates: bool,
    visible: bool,
    viewers: usize,
    /// Inputs changed (or a scan happened) since the last query started.
    dirty: bool,
    in_flight: bool,
    task: Option<Task<()>>,
    queries: usize,
    /// Reads the providers' live limits. `None` = no live reads (tests, or the host did not wire it).
    live_source: Option<Arc<dyn LiveLimitSource>>,
    /// Providers whose live read is on (`[agents.live_limits]`).
    live_enabled: HashSet<LimitProvider>,
    live: HashMap<LimitProvider, LiveEntry>,
    /// The live loop. Dropping it cancels the timer and any wait.
    live_task: Option<Task<()>>,
    /// Consecutive rounds with a failure worth backing off.
    live_failures: u32,
    /// Provider reads started (diagnostics and tests).
    live_requests: usize,
}

impl Default for UsageModel {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageModel {
    /// An empty model: until the host gives it a source the panel says there is no data.
    pub fn new() -> Self {
        Self {
            source: None,
            range: UsageRange::default(),
            session_id: None,
            project_root: None,
            accounts: Vec::new(),
            active_account: String::new(),
            account: None,
            snapshot: None,
            error: None,
            week_start: None,
            show_estimates: true,
            visible: false,
            viewers: 0,
            dirty: true,
            in_flight: false,
            task: None,
            queries: 0,
            live_source: None,
            live_enabled: LimitProvider::ALL.into_iter().collect(),
            live: HashMap::new(),
            live_task: None,
            live_failures: 0,
            live_requests: 0,
        }
    }

    pub fn with_source(source: Arc<dyn UsageSource>) -> Self {
        let mut m = Self::new();
        m.source = Some(source);
        m
    }

    // ----- hooks the host feeds ----------------------------------------------------------------

    /// Shares the `agents_svc::Store` the host already has. `Store` holds a SQLite connection
    /// (`Send`, not `Sync`), hence the `Mutex`.
    pub fn set_store(&mut self, store: Arc<Mutex<Store>>, cx: &mut Context<Self>) {
        self.set_source(Arc::new(StoreSource::shared(store)), cx);
    }

    /// Reads `selachi.db` through its own connection, opened lazily on the background executor
    /// (the simplest wiring: `%APPDATA%\Selachi\selachi.db`).
    pub fn set_db_path(&mut self, path: impl Into<PathBuf>, cx: &mut Context<Self>) {
        self.set_source(Arc::new(StoreSource::path(path)), cx);
    }

    /// Any query implementation (tests, demos).
    pub fn set_source(&mut self, source: Arc<dyn UsageSource>, cx: &mut Context<Self>) {
        if let Some(w) = self.week_start {
            source.set_week_start(w);
        }
        self.source = Some(source);
        self.snapshot = None;
        self.request(cx);
    }

    /// The first day of the week of the "Semana" range. Refreshes (when visible) only if it changed.
    pub fn set_week_start(&mut self, week_start: Weekday, cx: &mut Context<Self>) {
        if self.week_start == Some(week_start) {
            return;
        }
        self.week_start = Some(week_start);
        if let Some(source) = &self.source {
            source.set_week_start(week_start);
        }
        self.request(cx);
    }

    /// `[agents] show_estimates`: shows or hides the estimated figures (costs, forecast).
    pub fn set_show_estimates(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_estimates != show {
            self.show_estimates = show;
            cx.notify();
        }
    }

    pub fn show_estimates(&self) -> bool {
        self.show_estimates
    }

    pub fn week_start(&self) -> Option<Weekday> {
        self.week_start
    }

    /// The host finished a scan of the agents' logs: new events may exist. Refreshes only when the
    /// panel is visible; otherwise it just remembers to refresh at the next paint.
    pub fn notify_scanned(&mut self, cx: &mut Context<Self>) {
        self.request(cx);
    }

    /// The agent session the "Sesión" range sums (`None` = no active session).
    pub fn set_session_id(&mut self, session_id: Option<String>, cx: &mut Context<Self>) {
        if self.session_id != session_id {
            self.session_id = session_id;
            if self.range == UsageRange::Session {
                self.request(cx);
            } else {
                self.dirty = true;
            }
        }
    }

    /// The project whose branches "Por rama" lists (the active tab's project root).
    pub fn set_project_root(&mut self, root: Option<String>, cx: &mut Context<Self>) {
        if self.project_root != root {
            self.project_root = root;
            self.request(cx);
        }
    }

    /// The Claude accounts to offer (the default one first) and the one new chats use. The panel
    /// shows the active account unless the user picked another; with no accounts it shows all
    /// (there is only one).
    pub fn set_accounts(
        &mut self,
        accounts: Vec<UsageAccount>,
        active: String,
        cx: &mut Context<Self>,
    ) {
        if self.accounts == accounts && self.active_account == active {
            return;
        }
        let picked_gone = self
            .account
            .as_ref()
            .is_some_and(|id| !accounts.iter().any(|a| &a.id == id));
        let follow_active = self.active_account != active || self.account.is_none();
        self.accounts = accounts;
        self.active_account = active;
        if self.accounts.is_empty() {
            self.account = None;
        } else if picked_gone || follow_active {
            self.account = Some(self.active_account.clone());
        }
        self.account_changed(cx);
    }

    /// Picks the account the numbers show (`None` = every account).
    pub fn set_account(&mut self, account: Option<String>, cx: &mut Context<Self>) {
        if self.account != account {
            self.account = account;
            self.account_changed(cx);
        }
    }

    /// The next account of the selector: each account in turn, then all of them.
    pub fn cycle_account(&mut self, cx: &mut Context<Self>) {
        let next = match &self.account {
            None => self.accounts.first().map(|a| a.id.clone()),
            Some(cur) => {
                let at = self.accounts.iter().position(|a| &a.id == cur);
                at.and_then(|i| self.accounts.get(i + 1)).map(|a| a.id.clone())
            }
        };
        self.set_account(next, cx);
    }

    fn account_changed(&mut self, cx: &mut Context<Self>) {
        // Limits belong to an account: the old ones must not show under the new one.
        self.live.clear();
        self.live_failures = 0;
        self.request(cx);
        self.restart_live(cx);
        cx.notify();
    }

    pub fn accounts(&self) -> &[UsageAccount] {
        &self.accounts
    }

    /// The account the numbers show (`None` = every account).
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    /// The account whose limits are read live: the picked one, or the active one when showing all.
    fn live_account(&self) -> (String, Option<PathBuf>) {
        let id = self.account.as_deref().unwrap_or(&self.active_account);
        let dir = self
            .accounts
            .iter()
            .find(|a| a.id == id)
            .and_then(|a| a.config_dir.clone());
        (id.to_string(), dir)
    }

    /// Picks a range of the selector.
    pub fn set_range(&mut self, range: UsageRange, cx: &mut Context<Self>) {
        if self.range != range {
            self.range = range;
            self.request(cx);
            cx.notify();
        }
    }

    // ----- visibility --------------------------------------------------------------------------

    /// Tells the model whether the panel is on screen. Hiding cancels a query in flight; showing
    /// runs one if something changed meanwhile (or nothing was ever loaded).
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            if self.dirty || self.snapshot.is_none() {
                self.request(cx);
            }
            // Opening the panel reads the live limits right away.
            self.restart_live(cx);
        } else {
            self.task = None;
            self.live_task = None;
            if self.in_flight {
                self.in_flight = false;
                self.dirty = true;
            }
        }
    }

    // ----- live limits -------------------------------------------------------------------------

    /// Wires the live reader (the app passes [`crate::OnlineLimits`]). Reads start if visible.
    pub fn set_live_source(&mut self, source: Arc<dyn LiveLimitSource>, cx: &mut Context<Self>) {
        self.live_source = Some(source);
        self.restart_live(cx);
    }

    /// `[agents.live_limits] <provider>`: turns one provider's live read on or off. Turning it off
    /// stops its requests at once; the card then shows the database numbers.
    pub fn set_live_enabled(&mut self, provider: LimitProvider, on: bool, cx: &mut Context<Self>) {
        let changed = if on {
            self.live_enabled.insert(provider)
        } else {
            self.live_enabled.remove(&provider)
        };
        if changed {
            self.restart_live(cx);
            cx.notify();
        }
    }

    /// The "Actualizar" button: reads now and restarts the 5-minute cycle.
    pub fn refresh_live(&mut self, cx: &mut Context<Self>) {
        self.restart_live(cx);
    }

    /// (Re)starts the live loop: one round now, then one every [`live_delay`]. Only while visible
    /// and with a source and at least one provider enabled; otherwise it just stops.
    fn restart_live(&mut self, cx: &mut Context<Self>) {
        self.live_task = None;
        if !self.visible {
            return;
        }
        let Some(source) = self.live_source.clone() else {
            return;
        };
        let (account, config_dir) = self.live_account();
        let providers: Vec<LimitProvider> = LimitProvider::ALL
            .into_iter()
            .filter(|p| self.live_enabled.contains(p))
            .collect();
        if providers.is_empty() {
            return;
        }
        self.live_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let (source, providers) = (source.clone(), providers.clone());
                let (account, config_dir) = (account.clone(), config_dir.clone());
                let results = cx
                    .background_executor()
                    .spawn(async move {
                        providers
                            .into_iter()
                            .map(|p| (p, source.fetch_for(p, &account, config_dir.as_deref())))
                            .collect::<Vec<_>>()
                    })
                    .await;
                let Ok(delay) = this.update(cx, |m, cx| m.apply_live(results, cx)) else {
                    break;
                };
                cx.background_executor().timer(delay).await;
            }
        }));
    }

    fn apply_live(
        &mut self,
        results: Vec<(LimitProvider, Result<ProviderLimits, LimitError>)>,
        cx: &mut Context<Self>,
    ) -> Duration {
        let mut failed = false;
        let mut fresh = false;
        for (provider, result) in results {
            self.live_requests += 1;
            let entry = self.live.entry(provider).or_default();
            match result {
                Ok(limits) => {
                    entry.last_good = Some(limits);
                    entry.error = None;
                    fresh = true;
                }
                Err(error) => {
                    failed |= counts_as_failure(&error);
                    entry.error = Some(error);
                }
            }
        }
        self.live_failures = if failed {
            self.live_failures.saturating_add(1)
        } else {
            0
        };
        if fresh {
            // New rows in the database: the fallback numbers and the history follow.
            self.request(cx);
        }
        cx.notify();
        live_delay(self.live_failures)
    }

    pub fn has_live_source(&self) -> bool {
        self.live_source.is_some()
    }

    pub fn live_enabled(&self, provider: LimitProvider) -> bool {
        self.live_enabled.contains(&provider)
    }

    pub fn live_enabled_set(&self) -> &HashSet<LimitProvider> {
        &self.live_enabled
    }

    /// The latest live read and error per provider.
    pub fn live(&self) -> &HashMap<LimitProvider, LiveEntry> {
        &self.live
    }

    /// How many provider reads have finished (diagnostics and tests).
    pub fn live_requests(&self) -> usize {
        self.live_requests
    }

    /// Heartbeat from every paint of a view: a painted panel is a visible panel. Never notifies.
    pub fn touch(&mut self, cx: &mut Context<Self>) {
        if !self.visible {
            self.set_visible(true, cx);
        }
    }

    pub fn attach_view(&mut self) {
        self.viewers += 1;
    }

    pub fn detach_view(&mut self, cx: &mut Context<Self>) {
        self.viewers = self.viewers.saturating_sub(1);
        if self.viewers == 0 {
            self.set_visible(false, cx);
        }
    }

    // ----- reads -------------------------------------------------------------------------------

    pub fn range(&self) -> UsageRange {
        self.range
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn project_root(&self) -> Option<&str> {
        self.project_root.as_deref()
    }

    pub fn snapshot(&self) -> Option<&Arc<UsageSnapshot>> {
        self.snapshot.as_ref()
    }

    /// The last refresh failed (the previous snapshot, if any, stays on screen).
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn has_source(&self) -> bool {
        self.source.is_some()
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn is_loading(&self) -> bool {
        self.in_flight
    }

    /// How many queries have been started (diagnostics and tests).
    pub fn queries_started(&self) -> usize {
        self.queries
    }

    // ----- refresh -----------------------------------------------------------------------------

    fn query(&self) -> UsageQuery {
        UsageQuery {
            range: self.range,
            session_id: self.session_id.clone(),
            project_root: self.project_root.clone(),
            account: self.account.clone(),
        }
    }

    /// Marks the model dirty and, when visible and idle, starts the query.
    fn request(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        if !self.visible || self.in_flight {
            return;
        }
        let Some(source) = self.source.clone() else {
            return;
        };
        self.dirty = false;
        self.in_flight = true;
        self.queries += 1;
        let query = self.query();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { source.load(&query) })
                .await;
            let _ = this.update(cx, |m, cx| m.apply(result, cx));
        }));
    }

    fn apply(&mut self, result: Result<UsageSnapshot, String>, cx: &mut Context<Self>) {
        self.in_flight = false;
        match result {
            Ok(snapshot) => {
                self.snapshot = Some(Arc::new(snapshot));
                self.error = None;
            }
            Err(e) => {
                log::warn!("usage refresh failed: {e}");
                self.error = Some(e.into());
            }
        }
        cx.notify();
        // Something changed while the query ran: one more (coalesced) round.
        if self.dirty && self.visible {
            self.request(cx);
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Counts calls and returns a snapshot echoing the query (no database).
    pub struct FakeSource {
        pub calls: AtomicUsize,
        pub fail: std::sync::atomic::AtomicBool,
    }

    impl FakeSource {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                fail: Default::default(),
            })
        }

        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl UsageSource for FakeSource {
        fn load(&self, query: &UsageQuery) -> Result<UsageSnapshot, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err("boom".to_string());
            }
            Ok(UsageSnapshot {
                query: query.clone(),
                ..UsageSnapshot::default()
            })
        }
    }

    /// Counts provider reads and answers with a canned result per provider (no network).
    pub struct FakeLive {
        pub calls: AtomicUsize,
        pub fail: std::sync::Mutex<Option<LimitError>>,
    }

    impl FakeLive {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                fail: std::sync::Mutex::new(None),
            })
        }

        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        pub fn set_error(&self, error: Option<LimitError>) {
            *self.fail.lock().unwrap() = error;
        }
    }

    impl LiveLimitSource for FakeLive {
        fn fetch(&self, provider: LimitProvider) -> Result<ProviderLimits, LimitError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(e) = self.fail.lock().unwrap().clone() {
                return Err(e);
            }
            Ok(ProviderLimits {
                provider,
                plan: Some("test".into()),
                windows: vec![agents_svc::live_limits::LiveWindow {
                    key: "five_hour".into(),
                    used_percent: 42.0,
                    resets_at_ms: None,
                    rate_limited: false,
                }],
                fetched_at_ms: crate::data::now_ms(),
            })
        }
    }
}
