//! The panel's state machine (no painting): the discovered servers, one status per server for the
//! session, which rows are expanded, the search query and the background tasks. Discovery and
//! inspection only run when the panel asks for them.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{Context, Task};
use mcp_svc::{DiscoveryPaths, InspectError, Inspection, McpServer};

/// What the panel knows about one server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Never inspected in this session.
    #[default]
    Uninspected,
    /// An inspection is running.
    Loading,
    /// The handshake succeeded.
    Ok(Inspection),
    /// The handshake failed.
    Error(String),
    /// The server answered with an authentication wall.
    RequiresLogin(String),
}

impl Status {
    /// Spanish status text for the row.
    pub fn label(&self) -> &'static str {
        match self {
            Status::Uninspected => "sin inspeccionar",
            Status::Loading => "inspeccionando…",
            Status::Ok(_) => "ok",
            Status::Error(_) => "error",
            Status::RequiresLogin(_) => "requiere login",
        }
    }

    /// The detail line (error message or `None`).
    pub fn detail(&self) -> Option<&str> {
        match self {
            Status::Error(message) | Status::RequiresLogin(message) => Some(message),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct McpModel {
    servers: Vec<McpServer>,
    /// Shared so a render takes a cheap handle instead of cloning every tool schema.
    statuses: HashMap<String, Rc<Status>>,
    /// Lowercase search text per server key (config fields, then tools once inspected). Built
    /// when a server or its status changes, so typing and repaints never re-lowercase anything.
    haystacks: HashMap<String, String>,
    expanded: HashSet<String>,
    query: String,
    paths: DiscoveryPaths,
    discovered: bool,
    discovering: bool,
    generation: u64,
    discovery: Option<Task<()>>,
    inspections: HashMap<String, Task<()>>,
}

impl McpModel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Test/seed helper: the servers are already discovered, so no file is read.
    pub fn seed(&mut self, servers: Vec<McpServer>) {
        self.servers = servers;
        self.discovered = true;
        self.discovering = false;
        self.reindex_all();
    }

    pub fn servers(&self) -> &[McpServer] {
        &self.servers
    }

    pub fn is_discovered(&self) -> bool {
        self.discovered
    }

    pub fn is_discovering(&self) -> bool {
        self.discovering
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
    }

    pub fn status(&self, key: &str) -> &Status {
        self.statuses.get(key).map_or(&Status::Uninspected, |status| status)
    }

    /// A cheap shared handle to the status, for the view's per-render snapshot.
    pub fn status_rc(&self, key: &str) -> Rc<Status> {
        self.statuses
            .get(key)
            .cloned()
            .unwrap_or_else(|| Rc::new(Status::Uninspected))
    }

    /// For tests and for a future host that pre-populates a cached inspection.
    pub fn set_status(&mut self, key: impl Into<String>, status: Status) {
        let key = key.into();
        self.statuses.insert(key.clone(), Rc::new(status));
        self.reindex(&key);
    }

    pub fn is_expanded(&self, key: &str) -> bool {
        self.expanded.contains(key)
    }

    /// Servers matching the search text, in discovery order. After an inspection the tool names
    /// and descriptions are searchable too.
    pub fn visible(&self) -> Vec<&McpServer> {
        let query = self.query.trim().to_lowercase();
        self.servers
            .iter()
            .filter(|server| self.matches(server, &query))
            .collect()
    }

    pub fn visible_keys(&self) -> Vec<String> {
        self.visible().iter().map(|server| server.key()).collect()
    }

    fn matches(&self, server: &McpServer, query: &str) -> bool {
        query.is_empty()
            || self
                .haystacks
                .get(&server.key())
                .is_some_and(|haystack| haystack.contains(query))
    }

    fn reindex_all(&mut self) {
        self.haystacks.clear();
        let keys: Vec<String> = self.servers.iter().map(McpServer::key).collect();
        for key in keys {
            self.reindex(&key);
        }
    }

    fn reindex(&mut self, key: &str) {
        let Some(server) = self.servers.iter().find(|server| server.key() == key) else {
            return;
        };
        let mut haystack = format!(
            "{} {} {} {} {}",
            server.name,
            server.source.agent.label(),
            server.source.file.display(),
            server
                .source
                .project
                .as_ref()
                .map_or_else(String::new, |path| path.display().to_string()),
            server.transport.summary(),
        );
        if let Status::Ok(inspection) = self.status(key) {
            for tool in &inspection.tools {
                haystack.push(' ');
                haystack.push_str(&tool.name);
                if let Some(description) = &tool.description {
                    haystack.push(' ');
                    haystack.push_str(description);
                }
            }
            for name in inspection.prompts.iter().chain(inspection.resources.iter()) {
                haystack.push(' ');
                haystack.push_str(name);
            }
        }
        self.haystacks.insert(key.to_string(), haystack.to_lowercase());
    }

    /// Expands or collapses a row. Expanding a never-inspected server starts the inspection.
    pub fn toggle_expanded(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.expanded.remove(key) {
            cx.notify();
            return;
        }
        self.expanded.insert(key.to_string());
        if !self.statuses.contains_key(key) {
            self.inspect(key, cx);
        } else {
            cx.notify();
        }
    }

    /// Re-runs the inspection of one server.
    pub fn reinspect(&mut self, key: &str, cx: &mut Context<Self>) {
        self.inspect(key, cx);
    }

    /// First discovery: only if it never ran in this session.
    pub fn ensure_discovery(&mut self, paths: DiscoveryPaths, cx: &mut Context<Self>) {
        self.paths = paths;
        if self.discovered || self.discovering {
            return;
        }
        self.start_discovery(cx);
    }

    /// "Actualizar": drops the cached inspections and reads the config files again. Expanded rows
    /// are inspected again once the new list arrives.
    pub fn refresh(&mut self, paths: DiscoveryPaths, cx: &mut Context<Self>) {
        self.paths = paths;
        self.statuses.clear();
        self.discovery = None;
        self.discovered = false;
        self.discovering = false;
        self.generation = self.generation.wrapping_add(1);
        self.start_discovery(cx);
        cx.notify();
    }

    fn start_discovery(&mut self, cx: &mut Context<Self>) {
        self.discovering = true;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let paths = self.paths.clone();
        self.discovery = Some(cx.spawn(async move |this, cx| {
            let servers = cx
                .background_executor()
                .spawn(async move { mcp_svc::discover(&paths) })
                .await;
            let _ = this.update(cx, |this, cx| this.finish_discovery(generation, servers, cx));
        }));
    }

    fn finish_discovery(
        &mut self,
        generation: u64,
        servers: Vec<McpServer>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        self.discovering = false;
        self.discovered = true;
        self.servers = servers;
        let keys: HashSet<String> = self.servers.iter().map(McpServer::key).collect();
        self.statuses.retain(|key, _| keys.contains(key));
        self.expanded.retain(|key| keys.contains(key));
        self.reindex_all();
        let pending: Vec<String> = self
            .expanded
            .iter()
            .filter(|key| !self.statuses.contains_key(*key))
            .cloned()
            .collect();
        for key in pending {
            self.inspect(&key, cx);
        }
        cx.notify();
    }

    fn inspect(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(server) = self
            .servers
            .iter()
            .find(|server| server.key() == key)
            .cloned()
        else {
            return;
        };
        if matches!(self.status(key), Status::Loading) {
            return;
        }
        self.statuses
            .insert(key.to_string(), Rc::new(Status::Loading));
        let owned = key.to_string();
        let owner = owned.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { mcp_svc::inspect(&server) })
                .await;
            let _ = this.update(cx, |this, cx| this.finish_inspection(&owner, result, cx));
        });
        self.inspections.insert(owned, task);
        cx.notify();
    }

    fn finish_inspection(
        &mut self,
        key: &str,
        result: Result<Inspection, InspectError>,
        cx: &mut Context<Self>,
    ) {
        if !self.servers.iter().any(|server| server.key() == key) {
            return;
        }
        let status = match result {
            Ok(inspection) => Status::Ok(inspection),
            Err(InspectError::RequiresLogin(message)) => Status::RequiresLogin(message),
            Err(InspectError::Failed(message)) => Status::Error(message),
        };
        self.statuses.insert(key.to_string(), Rc::new(status));
        self.reindex(key);
        self.inspections.remove(key);
        cx.notify();
    }

    /// Configuration folders for the current panel context.
    pub fn paths_for(project_root: Option<std::path::PathBuf>) -> DiscoveryPaths {
        DiscoveryPaths::from_env(project_root)
    }
}
