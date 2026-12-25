use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chat_core::{ChatStore, DriverFactory};
use parking_lot::Mutex;

use crate::agents::{AgentResolver, SystemResolver};
use crate::approval_policy::ApprovalMode;
use crate::approvals::{ApprovalBroker, PipeBroker};
use crate::jobs::JobHooks;
use crate::models::{DiskModels, ModelSource};
use crate::output::{RunResult, RunStatus};
use crate::policy::{Caller, DelegationConfig, Permission};
use crate::profiles::prepare::{ExtraArgs, ExtraArgsFactory};
use crate::registry::Registry;
use crate::usage::{AgentsSvcProbe, UsageProbe};

use super::Stop;

/// How often a running child's answer is saved, so the app can show it while the agent works.
const LIVE_SAVE: Duration = Duration::from_secs(2);

/// What to run.
#[derive(Debug, Clone)]
pub struct RunRequest {
    /// `claude | codex | opencode | gemini | agy | acp:<command line>`. Empty = the agent of `profile`.
    pub agent: String,
    pub prompt: String,
    /// Project directory (default: the current directory).
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Reasoning effort (`low | medium | high | xhigh | max`), separate from the model: the harness
    /// maps the pair to the agent's own id (Antigravity `gemini-4-neon` + `medium` =
    /// `gemini-4-neon-medium`) and refuses what the agent does not offer. With a profile, this
    /// overrides the profile's.
    pub effort: Option<String>,
    /// Default read-only.
    pub permission: Permission,
    /// The caller asked for `permission` itself. With a `profile`, an explicit permission can only
    /// narrow the profile's; without it the profile's permission applies. Ignored without a profile.
    pub permission_explicit: bool,
    /// Name of a subagent profile (PLAN section 21.3): its agent, model, instructions, context files
    /// and limits apply, never above `[delegation]` and the calling session.
    pub profile: Option<String>,
    /// Run in a new git worktree + branch (`selachi/<slug>`) so the parent's tree is untouched.
    pub worktree: bool,
    /// `None`: `[delegation] timeout_secs` (15 min).
    pub timeout: Option<Duration>,
    /// Stop the agent when it has used this many billable tokens.
    pub budget_tokens: Option<u64>,
    /// Approval mode asked for (`--approvals`, MCP `approvals`). It can only lower the mode of
    /// `[delegation]` and of the profile, never raise it.
    pub approvals: Option<ApprovalMode>,
    /// A turn that ends while a command is still running (or says it is waiting for one) gets one
    /// automatic follow-up, and is an error when it is still unfinished, never `done`.
    /// `None` = the profile's setting, else `true`. `Some(false)` can only be asked on purpose.
    pub wait_for_background: Option<bool>,
    /// Shell command globs approved on their own with `approvals = allowlist`, on top of the
    /// profile's `allowed_commands` (a team role brings its own).
    pub allowed_commands: Vec<String>,
    /// Run this one continues (see [`ContinueRequest`]): only set by `continue`/`continue_run`, so
    /// the new record links back to the run it took over from.
    pub continued_from: Option<String>,
}

impl RunRequest {
    pub fn new(
        agent: impl Into<String>,
        prompt: impl Into<String>,
        cwd: impl Into<PathBuf>,
    ) -> RunRequest {
        RunRequest {
            agent: agent.into(),
            prompt: prompt.into(),
            cwd: cwd.into(),
            model: None,
            effort: None,
            permission: Permission::ReadOnly,
            permission_explicit: false,
            profile: None,
            worktree: false,
            timeout: None,
            budget_tokens: None,
            approvals: None,
            wait_for_background: None,
            allowed_commands: Vec::new(),
            continued_from: None,
        }
    }
}

/// What "continue this run with another agent/model" asks for (EX1-B).
///
/// Everything is optional except the previous run id: the new run keeps the original limits,
/// permission, cwd and agent unless a field says otherwise. The prompt the new agent receives is
/// the deterministic handoff of [`crate::handoff::build_handoff`] plus [`ContinueRequest::prompt`].
#[derive(Debug, Clone)]
pub struct ContinueRequest {
    /// Run id of the run to take over from.
    pub previous_run: String,
    /// `None` = the previous run's agent.
    pub agent: Option<String>,
    /// `None` = the previous run's model.
    pub model: Option<String>,
    /// `None` = the previous run's effort.
    pub effort: Option<String>,
    /// Extra instruction appended to the handoff (may be empty).
    pub prompt: String,
    /// `None` = the previous run's cwd (or its project root when that one is gone).
    pub cwd: Option<PathBuf>,
    /// `None` = the permission the previous run had.
    pub permission: Option<Permission>,
    /// `None` = do not create a worktree: continue in the previous run's own directory.
    pub worktree: Option<bool>,
    /// `None` = the previous run's timeout.
    pub timeout: Option<Duration>,
    /// `None` = the previous run's per-run token budget.
    pub budget_tokens: Option<u64>,
    /// `None` = the previous run's approval mode.
    pub approvals: Option<ApprovalMode>,
    /// `None` = the previous run's profile.
    pub profile: Option<String>,
    /// `None` = the previous run's `allowed_commands`.
    pub allowed_commands: Option<Vec<String>>,
    /// `None` = the profile's / the default.
    pub wait_for_background: Option<bool>,
    /// If the previous run is still in flight, stop it first (required in that case).
    pub cancel_previous: bool,
}

impl ContinueRequest {
    pub fn new(previous_run: impl Into<String>) -> ContinueRequest {
        ContinueRequest {
            previous_run: previous_run.into(),
            agent: None,
            model: None,
            effort: None,
            prompt: String::new(),
            cwd: None,
            permission: None,
            worktree: None,
            timeout: None,
            budget_tokens: None,
            approvals: None,
            profile: None,
            allowed_commands: None,
            wait_for_background: None,
            cancel_previous: false,
        }
    }
}

/// Builds a [`Harness`]. Everything has a production default; tests inject fakes.
#[derive(Default)]
pub struct HarnessBuilder {
    data_dir: Option<PathBuf>,
    config: Option<DelegationConfig>,
    caller: Option<Caller>,
    factory: Option<Arc<dyn DriverFactory>>,
    resolver: Option<Arc<dyn AgentResolver>>,
    usage: Option<Arc<dyn UsageProbe>>,
    models: Option<Arc<dyn ModelSource>>,
    broker: Option<Arc<dyn ApprovalBroker>>,
    export_env: bool,
    on_started: Option<StartedHook>,
}

/// Called with the run id as soon as the run exists (record saved, agent not started yet).
pub type StartedHook = Arc<dyn Fn(&str) + Send + Sync>;

impl HarnessBuilder {
    /// Directory of `chat.db`, `config.toml`, `agent-runs`, `agent-locks` (default `%APPDATA%\Selachi`,
    /// `SELACHI_DATA_DIR` overrides).
    pub fn data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }
    /// Delegation settings (default: `[delegation]` of `config.toml`, else the built-in defaults).
    pub fn config(mut self, cfg: DelegationConfig) -> Self {
        self.config = Some(cfg);
        self
    }
    /// The delegating session (default: [`Caller::from_env`]).
    pub fn caller(mut self, caller: Caller) -> Self {
        self.caller = Some(caller);
        self
    }
    /// How agents are spawned (default: the real CLIs through `agents_driver`).
    pub fn factory(mut self, factory: Arc<dyn DriverFactory>) -> Self {
        self.factory = Some(factory);
        self
    }
    pub fn resolver(mut self, resolver: Arc<dyn AgentResolver>) -> Self {
        self.resolver = Some(resolver);
        self
    }
    pub fn usage_probe(mut self, usage: Arc<dyn UsageProbe>) -> Self {
        self.usage = Some(usage);
        self
    }
    /// Where the models of each agent come from (default: the catalog in the data folder, asked to the
    /// agent itself; tests pass fixed lists or [`crate::models::NoModels`]).
    pub fn models(mut self, models: Arc<dyn ModelSource>) -> Self {
        self.models = Some(models);
        self
    }
    /// Where the child's approvals go (default: the Selachi GUI's named pipe, deny when it is not there).
    pub fn broker(mut self, broker: Arc<dyn ApprovalBroker>) -> Self {
        self.broker = Some(broker);
        self
    }
    /// Export `SELACHI_PARENT_PERMISSION`, `SELACHI_DELEGATION_DEPTH` and `SELACHI_PARENT_THREAD` into this
    /// process's environment before the agent starts, so the agent inherits them and cannot escalate
    /// when it delegates in turn. Process-global: only the one-run-per-process CLI turns it on.
    pub fn export_child_env(mut self, on: bool) -> Self {
        self.export_env = on;
        self
    }
    /// Be told the run id as soon as it exists (the MCP server needs it for `async` runs).
    pub fn on_started(mut self, hook: StartedHook) -> Self {
        self.on_started = Some(hook);
        self
    }

    pub fn build(self) -> Result<Harness, String> {
        let data_dir = match self.data_dir {
            Some(d) => d,
            None => store::paths::app_data_dir()
                .map_err(|e| format!("cannot find the Selachi data folder: {e}"))?,
        };
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| format!("cannot create {}: {e}", data_dir.display()))?;
        let (cfg, warning) = match self.config {
            Some(c) => (c, None),
            None => DelegationConfig::load(&data_dir),
        };
        Ok(Harness {
            models: self
                .models
                .unwrap_or_else(|| Arc::new(DiskModels::new(&data_dir))),
            registry: Registry::new(&data_dir),
            usage: self
                .usage
                .unwrap_or_else(|| Arc::new(AgentsSvcProbe::new(&data_dir))),
            resolver: self.resolver.unwrap_or_else(|| Arc::new(SystemResolver)),
            broker: self
                .broker
                .unwrap_or_else(|| Arc::new(PipeBroker::for_current_user())),
            caller: self.caller.unwrap_or_else(Caller::from_env),
            config_warning: warning,
            data_dir,
            cfg,
            store: Mutex::new(None),
            factory: self.factory,
            hooks: Arc::new(JobHooks::default()),
            export_env: self.export_env,
            on_started: self.on_started,
            extra_args: Arc::new(ExtraArgs::default()),
        })
    }
}

/// The delegation engine. One instance per process is enough; runs are independent.
pub struct Harness {
    pub(crate) data_dir: PathBuf,
    pub(crate) cfg: DelegationConfig,
    pub(crate) caller: Caller,
    store: Mutex<Option<ChatStore>>,
    factory: Option<Arc<dyn DriverFactory>>,
    pub(crate) registry: Registry,
    pub(crate) resolver: Arc<dyn AgentResolver>,
    pub(crate) usage: Arc<dyn UsageProbe>,
    pub(crate) models: Arc<dyn ModelSource>,
    pub(crate) broker: Arc<dyn ApprovalBroker>,
    pub(crate) hooks: Arc<JobHooks>,
    pub(super) export_env: bool,
    pub(super) on_started: Option<StartedHook>,
    config_warning: Option<String>,
    /// Tool restrictions of the runs in flight (Claude only), see [`ExtraArgs`].
    pub(super) extra_args: Arc<ExtraArgs>,
}

impl Harness {
    pub fn builder() -> HarnessBuilder {
        HarnessBuilder::default()
    }

    pub fn config(&self) -> &DelegationConfig {
        &self.cfg
    }

    /// A problem found while reading `config.toml` (the defaults are in effect).
    pub fn config_warning(&self) -> Option<&str> {
        self.config_warning.as_deref()
    }

    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The chat store the child threads live in. Opened on first use (`status`, `diff`, `apply` and
    /// `list` never touch `chat.db`) and without resetting the busy status of the app's threads.
    pub fn store(&self) -> Result<ChatStore, String> {
        let mut slot = self.store.lock();
        if let Some(s) = slot.as_ref() {
            return Ok(s.clone());
        }
        let mut sb = ChatStore::builder()
            .path(self.data_dir.join("chat.db"))
            .hooks(self.hooks.clone())
            .keep_busy_status()
            .live_save(LIVE_SAVE);
        let inner: Arc<dyn DriverFactory> = self
            .factory
            .clone()
            .unwrap_or_else(|| Arc::new(chat_core::DefaultDriverFactory));
        sb = sb.factory(Arc::new(ExtraArgsFactory {
            inner,
            extra: self.extra_args.clone(),
        }));
        let store = sb.open().map_err(|e| format!("cannot open chat.db: {e}"))?;
        *slot = Some(store.clone());
        Ok(store)
    }

    pub fn usage_probe(&self) -> &Arc<dyn UsageProbe> {
        &self.usage
    }

    /// Job Objects created for runs of this harness (tests and diagnostics).
    pub fn jobs(&self) -> &JobHooks {
        &self.hooks
    }

    /// Run `req` to completion (blocking). Never panics on a refusal: it returns a result whose
    /// status is `refused` and whose `run_id` is `null`.
    pub fn run(&self, req: RunRequest) -> RunResult {
        match self.run_inner(req) {
            Ok(r) => r,
            Err(Stop::Refused(r)) => RunResult::refused(&r),
            Err(Stop::Failed(msg)) => RunResult {
                summary: msg.clone(),
                reason: Some(msg),
                ..RunResult::empty(RunStatus::Error)
            },
        }
    }

    /// Continue a finished run with another agent or model (EX1-B).
    ///
    /// Builds the deterministic handoff of the previous run (record + events log), appends
    /// `req.prompt` when it is not empty, and starts a new run that keeps the previous run's
    /// limits, permission, cwd, profile and agent unless `req` overrides them. The new record gets
    /// `continued_from = Some(previous_run)`.
    ///
    /// A run that is still in flight is only taken over with `cancel_previous` (it is stopped and
    /// waited for first); otherwise this returns a clear error and starts nothing.
    pub fn continue_run(&self, req: ContinueRequest) -> Result<RunResult, String> {
        let now = chat_core::now_ms();
        let prev = self.registry.load_reconciled(&req.previous_run, now)?;
        if prev.status == RunStatus::Running {
            if !req.cancel_previous {
                return Err(format!(
                    "run {} is still in progress; wait for it to finish, or pass --cancel-previous \
                     (cancel_previous = true) to stop it before continuing",
                    req.previous_run
                ));
            }
            self.cancel(&req.previous_run)?;
            let again = self
                .registry
                .load_reconciled(&req.previous_run, chat_core::now_ms())?;
            if again.status == RunStatus::Running {
                return Err(format!(
                    "run {} asked to stop but is still in flight; try again in a moment",
                    req.previous_run
                ));
            }
        }

        let events_text = std::fs::read_to_string(self.registry.events_file(&req.previous_run))
            .unwrap_or_default();
        let events = crate::events::RunEvent::parse_all(&events_text);
        let mut prompt = crate::handoff::build_handoff(&prev, &events);
        let extra = req.prompt.trim();
        if !extra.is_empty() {
            prompt.push_str("\n\nInstrucción adicional del usuario:\n");
            prompt.push_str(extra);
            prompt.push('\n');
        }

        let agent = req.agent.clone().unwrap_or_else(|| prev.agent.clone());
        let cwd = req
            .cwd
            .clone()
            .or_else(|| prev.cwd.is_dir().then(|| prev.cwd.clone()))
            .unwrap_or_else(|| prev.project_root.clone());
        let mut out = RunRequest::new(agent, prompt, cwd);
        out.continued_from = Some(req.previous_run.clone());
        out.model = req.model.clone().or_else(|| prev.model.clone());
        out.effort = req.effort.clone().or_else(|| prev.effort.clone());
        out.permission = req
            .permission
            .or_else(|| Permission::parse(&prev.permission))
            .unwrap_or(Permission::ReadOnly);
        out.permission_explicit = true;
        out.profile = req.profile.clone().or_else(|| prev.profile.clone());
        out.worktree = req.worktree.unwrap_or(false);
        let limits = prev.limits.as_ref();
        out.timeout = req
            .timeout
            .or_else(|| limits.map(|l| Duration::from_secs(l.timeout_secs)));
        out.budget_tokens = req
            .budget_tokens
            .or_else(|| limits.and_then(|l| l.budget_tokens));
        out.approvals = req
            .approvals
            .or_else(|| limits.and_then(|l| ApprovalMode::parse(&l.approvals)));
        out.allowed_commands = req
            .allowed_commands
            .clone()
            .or_else(|| limits.map(|l| l.allowed_commands.clone()))
            .unwrap_or_default();
        out.wait_for_background = req.wait_for_background;
        Ok(self.run(out))
    }
}
