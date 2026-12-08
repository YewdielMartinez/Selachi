use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::proc::truncate;
use crate::shell_safety::{read_only_verdict, ReadScope};
use crate::types::*;

use super::permission::{
    chunk_text, permission_command, permission_detail, pick_option, tool_summary,
};
use super::protocol::{
    id_key, lexical_clean, option_values, path_key, s, Auto, PermOption, PendingPermission,
    PendingWrite, Refusal, Req, Step, ERR_AUTH_REQUIRED, ERR_INTERNAL, ERR_INVALID_PARAMS,
    MAX_READ_BYTES, PROTOCOL_VERSION, parse_models, tool_kind,
    ERR_METHOD_NOT_FOUND, ERR_NOT_FOUND,
};

pub struct AcpSession {
    cwd: PathBuf,
    cwd_canon: PathBuf,
    model: Option<String>,
    effort: Option<String>,
    mode: PermissionMode,
    resume: Option<String>,
    next_id: i64,
    reqs: HashMap<i64, Req>,
    // agent capabilities
    pub(super) can_load: bool,
    pub(super) can_resume: bool,
    can_image: bool,
    pub(super) auth_methods: Vec<String>,
    // session
    session_id: Option<String>,
    replaying: bool,
    ready: bool,
    busy: bool,
    current_model: Option<String>,
    pub(super) has_model_option: bool,
    pub(super) has_models: bool,
    pub(super) has_mode_option: bool,
    /// `thought_level` config option (Antigravity): its values and current value.
    thought_levels: Option<Vec<String>>,
    current_thought: Option<String>,
    model_values: Vec<String>,
    pub(super) modes: Vec<String>,
    mode_infos: Vec<ModeInfo>,
    current_mode: Option<String>,
    /// The mode of the `Req::Mode` in flight.
    mode_asked: Option<String>,
    setup: VecDeque<(&'static str, Value)>,
    queue: VecDeque<String>,
    tools: HashMap<String, bool>,
    permissions: HashMap<String, PendingPermission>,
    writes: HashMap<String, PendingWrite>,
    approved_paths: HashSet<String>,
    /// Where a read-only command may look (the project and the cargo registry sources).
    read_scope: ReadScope,
    /// `interrupt` asked the agent to cancel: its `cancelled` stop reason is not news.
    cancel_requested: bool,
    // usage bookkeeping
    cost_total: f64,
    cost_reported: f64,
    cost_seen: bool,
    pub(super) context_size: Option<u64>,
}

impl AcpSession {
    pub fn new(cfg: &ThreadConfig) -> Self {
        let cwd_canon = std::fs::canonicalize(&cfg.cwd).unwrap_or_else(|_| cfg.cwd.clone());
        let read_scope = ReadScope::for_cwd(cwd_canon.clone());
        Self {
            cwd: cfg.cwd.clone(),
            cwd_canon,
            model: cfg.model.clone(),
            effort: cfg.effort.clone(),
            mode: cfg.permission_mode,
            resume: cfg.resume_session.clone(),
            next_id: 0,
            reqs: HashMap::new(),
            can_load: false,
            can_resume: false,
            can_image: false,
            auth_methods: Vec::new(),
            session_id: None,
            replaying: false,
            ready: false,
            busy: false,
            current_model: None,
            has_model_option: false,
            has_models: false,
            has_mode_option: false,
            thought_levels: None,
            current_thought: None,
            model_values: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            mode_infos: Vec::new(),
            mode_asked: None,
            setup: VecDeque::new(),
            queue: VecDeque::new(),
            tools: HashMap::new(),
            permissions: HashMap::new(),
            writes: HashMap::new(),
            approved_paths: HashSet::new(),
            read_scope,
            cancel_requested: false,
            cost_total: 0.0,
            cost_reported: 0.0,
            cost_seen: false,
            context_size: None,
        }
    }

    /// The ACP session id, once the session exists.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn request(&mut self, kind: Req, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.reqs.insert(id, kind);
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    fn notification(method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "method": method, "params": params })
    }

    fn reply(id: &Value, result: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "result": result })
    }

    fn reply_err(id: &Value, code: i64, message: &str) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
    }

    /// First message(s) to send right after spawning the agent.
    pub fn start(&mut self) -> Vec<Value> {
        vec![self.request(
            Req::Initialize,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": { "readTextFile": true, "writeTextFile": true },
                    "terminal": false
                },
                "clientInfo": {
                    "name": "selachi", "title": "Selachi", "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )]
    }

    // -- user-facing calls ---------------------------------------------------

    /// User message: dispatched now, or queued until the session is ready / the previous
    /// prompt has returned.
    pub fn user_message(&mut self, text: &str) -> Step {
        let mut step = Step::default();
        step.events.push(AgentEvent::Status(AgentStatus::Working));
        if self.ready && !self.busy {
            self.dispatch(text, &mut step);
        } else {
            self.queue.push_back(text.to_string());
        }
        step
    }

    fn dispatch(&mut self, text: &str, step: &mut Step) {
        let Some(sid) = self.session_id.clone() else {
            self.queue.push_back(text.to_string());
            return;
        };
        self.busy = true;
        let mut prompt = vec![json!({ "type": "text", "text": text })];
        if self.can_image {
            for img in crate::images::extract_attached_images(text) {
                prompt.push(json!({
                    "type": "image",
                    "mimeType": img.mime_type,
                    "data": img.base64,
                }));
            }
        }
        let m = self.request(
            Req::Prompt,
            "session/prompt",
            json!({ "sessionId": sid, "prompt": prompt }),
        );
        step.outgoing.push(m);
    }

    /// Abort the running turn (`session/cancel`) and answer every open request as cancelled.
    pub fn interrupt(&mut self) -> Result<Step> {
        let mut step = Step::default();
        self.queue.clear();
        for (_, p) in self.permissions.drain() {
            step.outgoing.push(Self::reply(
                &p.rpc_id,
                json!({ "outcome": { "outcome": "cancelled" } }),
            ));
        }
        for (_, w) in self.writes.drain() {
            step.outgoing
                .push(Self::reply_err(&w.rpc_id, ERR_INTERNAL, "cancelled"));
        }
        if self.busy {
            self.cancel_requested = true;
            if let Some(sid) = &self.session_id {
                step.outgoing.push(Self::notification(
                    "session/cancel",
                    json!({ "sessionId": sid }),
                ));
            }
        }
        Ok(step)
    }

    /// Answer an [`AgentEvent::ApprovalRequest`] (once-only grants).
    pub fn approve(&mut self, id: &str, allow: bool) -> Result<Step> {
        self.approve_with(id, allow, false)
    }

    /// Like [`approve`](Self::approve); `always` picks the agent's `allow_always` option.
    pub fn approve_with(&mut self, id: &str, allow: bool, always: bool) -> Result<Step> {
        let mut step = Step::default();
        if let Some(p) = self.permissions.remove(id) {
            let outcome = match pick_option(&p.options, allow, always) {
                Some(opt) => json!({ "outcome": "selected", "optionId": opt }),
                None => json!({ "outcome": "cancelled" }),
            };
            if allow {
                for path in &p.paths {
                    self.approved_paths.insert(path_key(path));
                }
            }
            step.outgoing
                .push(Self::reply(&p.rpc_id, json!({ "outcome": outcome })));
            step.events.push(AgentEvent::Status(AgentStatus::Working));
            return Ok(step);
        }
        if let Some(w) = self.writes.remove(id) {
            if allow {
                match std::fs::write(&w.path, w.content.as_bytes()) {
                    Ok(()) => step.outgoing.push(Self::reply(&w.rpc_id, Value::Null)),
                    Err(e) => step.outgoing.push(Self::reply_err(
                        &w.rpc_id,
                        ERR_INTERNAL,
                        &format!("write failed: {e}"),
                    )),
                }
            } else {
                step.outgoing.push(Self::reply_err(
                    &w.rpc_id,
                    ERR_AUTH_REQUIRED,
                    "write denied by the user",
                ));
            }
            step.events.push(AgentEvent::Status(AgentStatus::Working));
            return Ok(step);
        }
        Err(DriverError::Protocol(format!("unknown approval id {id}")))
    }

    // -- incoming ------------------------------------------------------------

    /// Feed one message received from the agent.
    pub fn on_message(&mut self, v: &Value) -> Step {
        let mut step = Step::default();
        match (v.get("method").and_then(Value::as_str), v.get("id")) {
            (Some(m), Some(id)) => {
                self.on_agent_request(m, id, v.get("params").unwrap_or(&Value::Null), &mut step)
            }
            (Some(m), None) => {
                self.on_notification(m, v.get("params").unwrap_or(&Value::Null), &mut step)
            }
            (None, Some(id)) => self.on_response(id, v, &mut step),
            _ => {}
        }
        step
    }

    /// Parse a raw stdout line (tolerant: bad lines are logged and ignored).
    pub fn on_line(&mut self, line: &str) -> Step {
        match serde_json::from_str::<Value>(line.trim()) {
            Ok(v) => self.on_message(&v),
            Err(e) => {
                if !line.trim().is_empty() {
                    log::debug!("acp: non-JSON stdout line ({e}): {}", truncate(line, 120));
                }
                Step::default()
            }
        }
    }

    // -- responses -----------------------------------------------------------

    fn on_response(&mut self, id: &Value, v: &Value, step: &mut Step) {
        let Some(kind) = id.as_i64().and_then(|i| self.reqs.remove(&i)) else {
            return;
        };
        if let Some(err) = v.get("error") {
            let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
            let msg = s(err, "message").unwrap_or("request failed").to_string();
            match kind {
                Req::Setup => {
                    log::warn!("acp: session setup request failed: {msg}");
                    self.next_setup(step);
                }
                Req::Mode => {
                    self.mode_asked = None;
                    step.events.push(AgentEvent::ControlFailed {
                        what: "mode".into(),
                        reason: truncate(&msg, 300),
                    });
                }
                Req::Prompt => {
                    self.busy = false;
                    self.queue.clear();
                    step.events
                        .push(AgentEvent::Status(AgentStatus::Error(truncate(&msg, 300))));
                }
                Req::OpenSession | Req::Initialize => {
                    self.replaying = false;
                    let text = if code == ERR_AUTH_REQUIRED || msg.to_lowercase().contains("auth") {
                        format!(
                            "authentication required ({}): sign in with the agent's own CLI first",
                            if self.auth_methods.is_empty() {
                                "no auth method advertised".to_string()
                            } else {
                                self.auth_methods.join(", ")
                            }
                        )
                    } else {
                        truncate(&msg, 300)
                    };
                    step.events
                        .push(AgentEvent::Status(AgentStatus::Error(text)));
                }
            }
            return;
        }
        let result = v.get("result").unwrap_or(&Value::Null);
        match kind {
            Req::Initialize => self.on_initialized(result, step),
            Req::OpenSession => self.on_session_opened(result, step),
            Req::Setup => self.next_setup(step),
            Req::Prompt => self.on_prompt_done(result, step),
            Req::Mode => {
                if let Some(m) = self.mode_asked.take() {
                    self.current_mode = Some(m.clone());
                    step.events.push(AgentEvent::Modes {
                        modes: Vec::new(),
                        current: Some(m),
                    });
                }
            }
        }
    }

    /// Switch the agent's mode now (`session/set_mode`, or the `mode` config option when that is
    /// how the agent exposes it). Only modes the agent listed are accepted.
    pub fn set_mode(&mut self, id: &str) -> Result<Step> {
        let Some(sid) = self.session_id.clone() else {
            return Err(DriverError::Protocol("the session is not open yet".into()));
        };
        if !self.modes.iter().any(|m| m == id) {
            return Err(DriverError::Unsupported(format!(
                "the agent has no mode `{id}`"
            )));
        }
        let (method, params) = if self.has_mode_option {
            (
                "session/set_config_option",
                json!({ "sessionId": sid, "configId": "mode", "value": id }),
            )
        } else {
            (
                "session/set_mode",
                json!({ "sessionId": sid, "modeId": id }),
            )
        };
        self.mode_asked = Some(id.to_string());
        let mut step = Step::default();
        let m = self.request(Req::Mode, method, params);
        step.outgoing.push(m);
        Ok(step)
    }

    fn on_initialized(&mut self, result: &Value, step: &mut Step) {
        let caps = result.get("agentCapabilities").unwrap_or(&Value::Null);
        self.can_load = caps
            .get("loadSession")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.can_resume = caps
            .pointer("/sessionCapabilities/resume")
            .is_some_and(|r| !r.is_null());
        self.can_image = caps
            .pointer("/promptCapabilities/image")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.auth_methods = result
            .get("authMethods")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| s(m, "id").map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = self.cwd.to_string_lossy().into_owned();
        let base = json!({ "cwd": cwd, "mcpServers": [] });
        let (method, params) = match self.resume.clone() {
            Some(sid) if self.can_resume => {
                let mut p = base;
                p["sessionId"] = json!(sid);
                ("session/resume", p)
            }
            Some(sid) if self.can_load => {
                self.replaying = true;
                let mut p = base;
                p["sessionId"] = json!(sid);
                ("session/load", p)
            }
            other => {
                if other.is_some() {
                    log::warn!(
                        "acp: agent can neither resume nor load sessions; starting a new one"
                    );
                }
                ("session/new", base)
            }
        };
        let m = self.request(Req::OpenSession, method, params);
        step.outgoing.push(m);
    }

    /// Read the session's model, effort and mode options from the session/new result.
    fn read_session_options(&mut self, result: &Value) {
        // Models: `models` (unstable ACP) and/or the `model` config option.
        if let Some(models) = result.get("models") {
            self.has_models = true;
            self.current_model = s(models, "currentModelId").map(str::to_string);
        }
        if let Some(opts) = result.get("configOptions").and_then(Value::as_array) {
            for o in opts {
                match s(o, "id") {
                    Some("model") => {
                        self.has_model_option = true;
                        if let Some(c) = s(o, "currentValue") {
                            self.current_model = Some(c.to_string());
                        }
                        self.model_values = option_values(o);
                    }
                    Some("mode") => self.has_mode_option = true,
                    Some("thought_level") => {
                        self.thought_levels = Some(option_values(o));
                        self.current_thought = s(o, "currentValue").map(str::to_string);
                    }
                    _ => {}
                }
            }
        }
        if let Some(modes) = result.get("modes") {
            self.modes = modes
                .get("availableModes")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|m| s(m, "id").map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            self.current_mode = s(modes, "currentModeId").map(str::to_string);
            self.mode_infos = modes
                .get("availableModes")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|m| {
                            let id = s(m, "id")?.to_string();
                            Some(ModeInfo {
                                label: s(m, "name").unwrap_or(&id).to_string(),
                                description: s(m, "description").map(str::to_string),
                                id,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
    }

    /// Queue the model, thinking-level and mode setup requests the session needs.
    fn queue_session_setup(
        &mut self,
        sid: &str,
        want_model: Option<String>,
        want_effort: Option<String>,
        target_efforts: Option<Vec<String>>,
        model_changes: bool,
    ) {
        if let Some(want) = want_model {
            if self.has_model_option {
                self.setup.push_back((
                    "session/set_config_option",
                    json!({ "sessionId": sid, "configId": "model", "value": want }),
                ));
            } else if self.has_models {
                self.setup.push_back((
                    "session/set_model",
                    json!({ "sessionId": sid, "modelId": want }),
                ));
            } else {
                log::warn!("acp: agent offers no model selection; ignoring model {want}");
            }
        }
        // After the model: changing the model may reset the thinking level.
        if let (Some(all_levels), Some(want)) = (&self.thought_levels, want_effort) {
            // Per-model levels when the agent lists them (Claude models on agy stop at `high`).
            let levels = target_efforts.as_ref().unwrap_or(all_levels);
            match crate::antigravity::thought_level_for(&want, levels) {
                Some(level) if self.current_thought.as_deref() != Some(level) || model_changes => {
                    self.setup.push_back((
                        "session/set_config_option",
                        json!({ "sessionId": sid, "configId": "thought_level", "value": level }),
                    ));
                }
                Some(_) => {}
                None => log::warn!("acp: agent offers no thinking level for effort {want}"),
            }
        }
        // `plan` for read-only threads, the agent's own `accept-edits` when it has one (the client
        // also auto-allows edits, so agents without it behave the same).
        let want_mode = match self.mode {
            PermissionMode::ReadOnly => Some("plan"),
            PermissionMode::AcceptEdits => Some("accept-edits"),
            _ => None,
        };
        if let Some(want) = want_mode {
            if self.modes.iter().any(|m| m == want) && self.current_mode.as_deref() != Some(want) {
                if self.has_mode_option {
                    self.setup.push_back((
                        "session/set_config_option",
                        json!({ "sessionId": sid, "configId": "mode", "value": want }),
                    ));
                } else {
                    self.setup.push_back((
                        "session/set_mode",
                        json!({ "sessionId": sid, "modeId": want }),
                    ));
                }
            }
        }
    }

    fn on_session_opened(&mut self, result: &Value, step: &mut Step) {
        self.replaying = false;
        let Some(sid) = s(result, "sessionId")
            .map(str::to_string)
            .or_else(|| self.resume.clone())
        else {
            step.events.push(AgentEvent::Status(AgentStatus::Error(
                "agent returned no sessionId".into(),
            )));
            return;
        };
        self.session_id = Some(sid.clone());

        self.read_session_options(result);
        step.events.push(AgentEvent::SessionStarted {
            session_id: sid.clone(),
            model: self.current_model.clone(),
        });

        let models = parse_models(result);

        let (want_model, mut want_effort) = (self.model.clone(), self.effort.clone());
        // An agent with a separate thinking level lists base models: `<base>-<effort>` ids (what
        // `agy models` prints) are split into the model and the effort.
        let (want_model, want_effort) = match want_model {
            Some(m) if self.thought_levels.is_some() && !self.model_values.contains(&m) => {
                match crate::antigravity::split_effort_suffix(&m) {
                    Some((base, eff)) if self.model_values.iter().any(|v| v == base) => {
                        want_effort = want_effort.or_else(|| Some(eff.to_string()));
                        (Some(base.to_string()), want_effort)
                    }
                    _ => (Some(m), want_effort),
                }
            }
            other => (other, want_effort),
        };
        let want_model = want_model.filter(|m| Some(m) != self.current_model.as_ref());
        let model_changes = want_model.is_some();
        // Efforts of the model the session will run: the agent lists them per model when they differ.
        let target = want_model.clone().or_else(|| self.current_model.clone());
        let target_efforts = models
            .iter()
            .find(|m| Some(&m.id) == target.as_ref())
            .filter(|m| !m.efforts.is_empty())
            .map(|m| m.efforts.clone());
        if !models.is_empty() {
            step.events.push(AgentEvent::Models {
                models,
                current: self.current_model.clone(),
            });
        }
        if !self.mode_infos.is_empty() {
            step.events.push(AgentEvent::Modes {
                modes: self.mode_infos.clone(),
                current: self.current_mode.clone(),
            });
        }
        self.queue_session_setup(&sid, want_model, want_effort, target_efforts, model_changes);
        self.next_setup(step);
    }

    /// Send the next setup request, or finish setup and flush queued messages.
    fn next_setup(&mut self, step: &mut Step) {
        if let Some((method, params)) = self.setup.pop_front() {
            let m = self.request(Req::Setup, method, params);
            step.outgoing.push(m);
            return;
        }
        if !self.ready {
            self.ready = true;
            if let Some(next) = self.queue.pop_front() {
                self.dispatch(&next, step);
            }
        }
    }

    fn on_prompt_done(&mut self, result: &Value, step: &mut Step) {
        self.busy = false;
        let usage = result.get("usage").filter(|u| u.is_object());
        let cost_delta = if self.cost_seen {
            let d = (self.cost_total - self.cost_reported).max(0.0);
            self.cost_reported = self.cost_total;
            (d > 0.0).then_some(d)
        } else {
            None
        };
        if usage.is_some() || cost_delta.is_some() {
            let n = |k: &str| {
                usage
                    .and_then(|u| u.get(k))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            step.events.push(AgentEvent::Usage {
                input: n("inputTokens"),
                output: n("outputTokens") + n("thoughtTokens"),
                cache_create: n("cachedWriteTokens"),
                cache_read: n("cachedReadTokens"),
                cost_usd: cost_delta,
                context_window: self.context_size,
            });
        }
        let stop = s(result, "stopReason");
        let asked_to_cancel = std::mem::take(&mut self.cancel_requested);
        match stop {
            Some("refusal") => step.events.push(AgentEvent::Status(AgentStatus::Error(
                "the agent refused to continue".into(),
            ))),
            _ => {
                // `cancelled` that we did not ask for (the agent gave up, e.g. after a permission
                // answered as cancelled), `max_tokens`, `max_turn_requests`: say so before `Done`
                if let Some(reason) = stop {
                    let unusual = match reason {
                        "cancelled" => !asked_to_cancel,
                        "max_tokens" | "max_turn_requests" => true,
                        _ => false,
                    };
                    if unusual {
                        step.events.push(AgentEvent::TurnEnded {
                            stop_reason: reason.to_string(),
                        });
                    }
                }
                if let Some(next) = self.queue.pop_front() {
                    self.dispatch(&next, step);
                } else {
                    step.events.push(AgentEvent::Status(AgentStatus::Done));
                }
            }
        }
    }

    // -- notifications -------------------------------------------------------

    fn on_notification(&mut self, method: &str, params: &Value, step: &mut Step) {
        if method != "session/update" || self.replaying {
            return;
        }
        let Some(u) = params.get("update") else {
            return;
        };
        match s(u, "sessionUpdate") {
            Some("agent_message_chunk") => {
                if let Some(t) = chunk_text(u) {
                    step.events.push(AgentEvent::Text {
                        text: t,
                        delta: true,
                    });
                }
            }
            Some("agent_thought_chunk") => {
                if let Some(t) = chunk_text(u) {
                    step.events.push(AgentEvent::Thinking {
                        text: t,
                        delta: true,
                    });
                }
            }
            Some("tool_call") => self.on_tool_call(u, step),
            Some("tool_call_update") => self.on_tool_update(u, step),
            Some("plan") => {
                let tasks = u
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|e| {
                                let state = match s(e, "status") {
                                    Some("completed") => TaskState::Done,
                                    Some("in_progress") => TaskState::InProgress,
                                    _ => TaskState::Pending,
                                };
                                (s(e, "content").unwrap_or("").to_string(), state)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                step.events.push(AgentEvent::Plan { tasks });
            }
            Some("available_commands_update") => {
                let commands = u
                    .get("availableCommands")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|c| {
                                let name = s(c, "name")?.trim_start_matches('/').to_string();
                                Some(SlashCommand {
                                    description: s(c, "description").unwrap_or("").to_string(),
                                    hint: c
                                        .pointer("/input/hint")
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                    origin: CommandOrigin::Custom,
                                    source: CommandSource::Agent,
                                    model_invocable: true,
                                    name,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                step.events.push(AgentEvent::Commands {
                    commands,
                    terminal_only: Vec::new(),
                });
            }
            Some("current_mode_update") => {
                if let Some(m) = s(u, "currentModeId") {
                    self.current_mode = Some(m.to_string());
                    step.events.push(AgentEvent::Modes {
                        modes: Vec::new(),
                        current: Some(m.to_string()),
                    });
                }
            }
            Some("usage_update") => {
                if let Some(size) = u.get("size").and_then(Value::as_u64) {
                    self.context_size = Some(size);
                    if let Some(used) = u.get("used").and_then(Value::as_u64) {
                        step.events.push(AgentEvent::Context(ContextReport {
                            used,
                            max: size,
                            categories: Vec::new(),
                        }));
                    }
                }
                let amount = u.pointer("/cost/amount").and_then(Value::as_f64);
                let usd = u
                    .pointer("/cost/currency")
                    .and_then(Value::as_str)
                    .is_none_or(|c| c == "USD");
                if let (Some(a), true) = (amount, usd) {
                    if !self.cost_seen && self.resume.is_some() {
                        // Resumed session: the cumulative total includes earlier turns.
                        self.cost_reported = a;
                    }
                    self.cost_seen = true;
                    self.cost_total = a;
                }
            }
            other => log::trace!("acp: ignored session update {other:?}"),
        }
    }

    fn on_tool_call(&mut self, u: &Value, step: &mut Step) {
        let Some(id) = s(u, "toolCallId") else { return };
        if self.tools.contains_key(id) {
            return self.on_tool_update(u, step);
        }
        self.tools.insert(id.to_string(), false);
        step.events.push(AgentEvent::ToolCall {
            id: id.to_string(),
            kind: tool_kind(s(u, "kind").unwrap_or("other")),
            title: s(u, "title").unwrap_or(id).to_string(),
            input_json: u.get("rawInput").cloned().unwrap_or(Value::Null),
        });
        self.finish_tool_if_done(id, u, step);
    }

    fn on_tool_update(&mut self, u: &Value, step: &mut Step) {
        let Some(id) = s(u, "toolCallId") else { return };
        if !self.tools.contains_key(id) {
            // Update for a call we never saw announced: synthesize the announcement.
            self.tools.insert(id.to_string(), false);
            step.events.push(AgentEvent::ToolCall {
                id: id.to_string(),
                kind: tool_kind(s(u, "kind").unwrap_or("other")),
                title: s(u, "title").unwrap_or(id).to_string(),
                input_json: u.get("rawInput").cloned().unwrap_or(Value::Null),
            });
        }
        self.finish_tool_if_done(id, u, step);
    }

    fn finish_tool_if_done(&mut self, id: &str, u: &Value, step: &mut Step) {
        let ok = match s(u, "status") {
            Some("completed") => true,
            Some("failed") => false,
            _ => return,
        };
        if self.tools.get(id).copied().unwrap_or(false) {
            return;
        }
        self.tools.insert(id.to_string(), true);
        step.events.push(AgentEvent::ToolResult {
            id: id.to_string(),
            ok,
            summary: tool_summary(u, ok),
        });
    }

    // -- requests from the agent ---------------------------------------------

    fn on_agent_request(&mut self, method: &str, id: &Value, params: &Value, step: &mut Step) {
        match method {
            "session/request_permission" => self.on_permission(id, params, step),
            "fs/read_text_file" => {
                let m = match self.read_text_file(params) {
                    Ok(content) => Self::reply(id, json!({ "content": content })),
                    Err((code, msg)) => Self::reply_err(id, code, &msg),
                };
                step.outgoing.push(m);
            }
            "fs/write_text_file" => self.on_write(id, params, step),
            other => step.outgoing.push(Self::reply_err(
                id,
                ERR_METHOD_NOT_FOUND,
                &format!("method not supported by this client: {other}"),
            )),
        }
    }

    fn auto_decision(&self, kind: &str, tc: &Value) -> Auto {
        let editish = matches!(kind, "edit" | "delete" | "move");
        match self.mode {
            PermissionMode::Full => Auto::Allow,
            PermissionMode::AcceptEdits if editish => Auto::Allow,
            PermissionMode::ReadOnly if editish => Auto::Reject(Some(Refusal {
                command: permission_detail(tc),
                reason: "solo lectura: este modo no permite crear, editar ni borrar archivos"
                    .into(),
                blocked: false,
            })),
            PermissionMode::ReadOnly if kind == "execute" => self.read_only_command(tc),
            _ => Auto::Ask,
        }
    }

    /// Read-only mode: a command that only inspects the project runs, anything else is refused
    /// (and reported).
    fn read_only_command(&self, tc: &Value) -> Auto {
        let Some(command) = permission_command(tc) else {
            return Auto::Reject(Some(Refusal {
                command: permission_detail(tc),
                reason: "solo lectura: no se pudo leer el comando como texto, así que no se puede comprobar"
                    .into(),
                blocked: false,
            }));
        };
        match read_only_verdict(&command, &self.read_scope) {
            Ok(()) => Auto::Allow,
            Err(d) => Auto::Reject(Some(Refusal {
                command,
                reason: format!("solo lectura: {}", d.reason),
                blocked: d.credential,
            })),
        }
    }

    fn on_permission(&mut self, id: &Value, params: &Value, step: &mut Step) {
        let tc = params.get("toolCall").unwrap_or(&Value::Null);
        let kind = s(tc, "kind").unwrap_or("other");
        let title = s(tc, "title").unwrap_or("tool").to_string();
        let options: Vec<PermOption> = params
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|o| {
                        Some(PermOption {
                            id: s(o, "optionId")?.to_string(),
                            kind: s(o, "kind").unwrap_or("").to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let paths = self.permission_paths(tc);
        match self.auto_decision(kind, tc) {
            Auto::Ask => {
                let key = format!("acp-perm-{}", id_key(id));
                step.events.push(AgentEvent::ApprovalRequest {
                    id: key.clone(),
                    tool: title,
                    detail: permission_detail(tc),
                });
                step.events
                    .push(AgentEvent::Status(AgentStatus::WaitingForInput));
                self.permissions.insert(
                    key,
                    PendingPermission {
                        rpc_id: id.clone(),
                        options,
                        paths,
                    },
                );
            }
            decision => {
                let allow = decision == Auto::Allow;
                if let Auto::Reject(Some(r)) = decision {
                    step.events.push(AgentEvent::PolicyDenied {
                        tool: title,
                        command: truncate(&r.command, 2000),
                        reason: r.reason,
                        blocked: r.blocked,
                    });
                }
                let outcome = match pick_option(&options, allow, false) {
                    Some(opt) => json!({ "outcome": "selected", "optionId": opt }),
                    None => json!({ "outcome": "cancelled" }),
                };
                if allow {
                    for p in &paths {
                        self.approved_paths.insert(path_key(p));
                    }
                }
                step.outgoing
                    .push(Self::reply(id, json!({ "outcome": outcome })));
            }
        }
    }

    /// Absolute-ish paths mentioned by a permission's tool call (for the fs write pre-approval).
    fn permission_paths(&self, tc: &Value) -> Vec<String> {
        let mut raw: Vec<String> = Vec::new();
        if let Some(locs) = tc.get("locations").and_then(Value::as_array) {
            raw.extend(locs.iter().filter_map(|l| s(l, "path").map(str::to_string)));
        }
        if let Some(inp) = tc.get("rawInput") {
            for k in ["filepath", "filePath", "file_path", "path"] {
                if let Some(p) = s(inp, k) {
                    raw.push(p.to_string());
                }
            }
        }
        raw.into_iter()
            .map(|p| {
                let pb = PathBuf::from(&p);
                let abs = if pb.is_absolute() {
                    pb
                } else {
                    self.cwd.join(pb)
                };
                lexical_clean(&abs).to_string_lossy().into_owned()
            })
            .collect()
    }

    /// Resolve `p` (must be absolute) to a path inside the cwd. `must_exist`: the file itself
    /// must exist (reads); otherwise only its parent directory must.
    fn resolve_in_cwd(
        &self,
        p: &str,
        must_exist: bool,
    ) -> std::result::Result<PathBuf, (i64, String)> {
        let path = Path::new(p);
        if !path.is_absolute() {
            return Err((ERR_INVALID_PARAMS, "path must be absolute".into()));
        }
        let resolved = if must_exist {
            std::fs::canonicalize(path)
                .map_err(|e| (ERR_NOT_FOUND, format!("cannot open file: {e}")))?
        } else {
            let clean = lexical_clean(path);
            let (Some(parent), Some(name)) = (clean.parent(), clean.file_name()) else {
                return Err((ERR_INVALID_PARAMS, "invalid file path".into()));
            };
            std::fs::canonicalize(parent)
                .map_err(|e| (ERR_NOT_FOUND, format!("parent directory not found: {e}")))?
                .join(name)
        };
        if resolved.starts_with(&self.cwd_canon) {
            Ok(resolved)
        } else {
            Err((ERR_INVALID_PARAMS, "path is outside the workspace".into()))
        }
    }

    fn read_text_file(&self, params: &Value) -> std::result::Result<String, (i64, String)> {
        let p = s(params, "path").ok_or((ERR_INVALID_PARAMS, "missing path".to_string()))?;
        let path = self.resolve_in_cwd(p, true)?;
        let md = std::fs::metadata(&path).map_err(|e| (ERR_NOT_FOUND, e.to_string()))?;
        if !md.is_file() {
            return Err((ERR_INVALID_PARAMS, "not a regular file".into()));
        }
        if md.len() > MAX_READ_BYTES {
            return Err((
                ERR_INVALID_PARAMS,
                format!("file larger than {MAX_READ_BYTES} bytes"),
            ));
        }
        let bytes = std::fs::read(&path).map_err(|e| (ERR_INTERNAL, e.to_string()))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| (ERR_INVALID_PARAMS, "file is not valid UTF-8".to_string()))?;
        let line = params.get("line").and_then(Value::as_u64);
        let limit = params.get("limit").and_then(Value::as_u64);
        if line.is_none() && limit.is_none() {
            return Ok(text);
        }
        let skip = line.map_or(0, |l| l.saturating_sub(1)) as usize;
        let take = limit.map_or(usize::MAX, |l| l as usize);
        Ok(text.split_inclusive('\n').skip(skip).take(take).collect())
    }

    fn on_write(&mut self, id: &Value, params: &Value, step: &mut Step) {
        let (Some(p), Some(content)) = (s(params, "path"), s(params, "content")) else {
            step.outgoing.push(Self::reply_err(
                id,
                ERR_INVALID_PARAMS,
                "missing path or content",
            ));
            return;
        };
        let path = match self.resolve_in_cwd(p, false) {
            Ok(path) => path,
            Err((code, msg)) => {
                step.outgoing.push(Self::reply_err(id, code, &msg));
                return;
            }
        };
        let pre_approved = self.mode == PermissionMode::Full
            || self.approved_paths.contains(&path_key(p))
            || self
                .approved_paths
                .contains(&path_key(&path.to_string_lossy()));
        if self.mode == PermissionMode::ReadOnly {
            step.events.push(AgentEvent::PolicyDenied {
                tool: "write_text_file".into(),
                command: truncate(&path.to_string_lossy(), 400),
                reason: "solo lectura: este modo no permite escribir archivos".into(),
                blocked: false,
            });
            step.outgoing.push(Self::reply_err(
                id,
                ERR_AUTH_REQUIRED,
                "writes are disabled in read-only mode",
            ));
            return;
        }
        if pre_approved {
            let m = match std::fs::write(&path, content.as_bytes()) {
                Ok(()) => Self::reply(id, Value::Null),
                Err(e) => Self::reply_err(id, ERR_INTERNAL, &format!("write failed: {e}")),
            };
            step.outgoing.push(m);
            return;
        }
        let key = format!("acp-fs-write-{}", id_key(id));
        step.events.push(AgentEvent::ApprovalRequest {
            id: key.clone(),
            tool: "write_text_file".into(),
            detail: truncate(&path.to_string_lossy(), 400),
        });
        step.events
            .push(AgentEvent::Status(AgentStatus::WaitingForInput));
        self.writes.insert(
            key,
            PendingWrite {
                rpc_id: id.clone(),
                path,
                content: content.to_string(),
            },
        );
    }
}
