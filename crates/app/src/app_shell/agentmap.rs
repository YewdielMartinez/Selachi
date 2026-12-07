//! The subagent map inside the shell (wave 7, PLAN section 21.2): where it opens from, and what the
//! shell does for each `AgentMapEvent` the inspector emits.
//!
//! The map runs nothing: every action arrives here as an event. Anything that reads the run
//! registry, calls git or starts a process happens on the background executor, never on the UI
//! thread. Nothing here polls: the map's model listens to `agent-runs` and the chat store only
//! while a map view is on screen, and the shell only feeds it tab titles while that is true.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use agent_harness::plan::{cli as plan_cli, record as plan_record};
use agent_harness::profiles::memory::{append_lessons, memory_path};
use agent_harness::{Confirmation, Harness, Registry};
use chat_core::ThreadId;
use gpui::{Context, Hsla, IntoElement, SharedString, Window, div, prelude::*, px};
use panel_api::{PanelId, TabId};
use theme::Radius;
use ui_agentmap::{
    AgentMapEvent, AgentMapModel, ExternalMeta, ExternalProc, MapPlacement, NodeKey, PANEL_ID,
    PrefsChanged,
};
use ui_kit::{Button, Card};
use ui_review::ReviewSource;

use super::AppShell;
use super::delegation::data_dir;
use crate::agentmap_feed;
use crate::agentmap_host::{self, ApplyView};
use crate::hint::Hint;
use crate::services::Services;
use crate::splits::pane_count;

/// `meta` key of the map's preferences (view, grouping, folds, where it lives).
const MAP_PREFS_KEY: &str = "agentmap.prefs";

/// Most changed files listed in the apply dialog.
const MAX_APPLY_LINES: usize = 12;

/// "Aplicar cambios" waiting for the user's explicit confirmation.
pub(super) struct ApplyPrompt {
    pub view: ApplyView,
    pub busy: bool,
    /// The changes are a plan's (its worktree since its base checkpoint), not a single run's.
    pub plan: bool,
}

/// "agy (PID 4120)" for hints.
fn agentmap_feed_label(ext: &ExternalProc) -> String {
    format!("{} (PID {})", ext.agent, ext.pid)
}

fn panel_id() -> PanelId {
    PanelId::new(PANEL_ID)
}

/// `NodeKey` of a terminal tab that delegated (the id the map shows is the tab's number).
pub(crate) fn tab_key(tab: TabId) -> NodeKey {
    NodeKey::Tab(tab.as_u64().to_string())
}

/// `tab id -> title` for the map's terminal parents.
pub(crate) fn titles_of(infos: &[panel_api::TabInfo]) -> HashMap<String, String> {
    infos
        .iter()
        .map(|i| (i.id.as_u64().to_string(), i.title.to_string()))
        .collect()
}

/// `tab id -> project folder` for the map's terminal parents (the project, else the folder the
/// terminal is in).
pub(crate) fn projects_of(infos: &[panel_api::TabInfo]) -> HashMap<String, PathBuf> {
    infos
        .iter()
        .filter_map(|i| {
            let folder = i.project_root.clone().or_else(|| i.cwd.clone())?;
            Some((i.id.as_u64().to_string(), folder))
        })
        .collect()
}

impl AppShell {
    fn agentmap_model(&self, cx: &gpui::App) -> Option<gpui::Entity<AgentMapModel>> {
        cx.try_global::<Services>().and_then(|s| s.agentmap())
    }

    /// Subscribes to the map's events (once, at startup).
    pub(super) fn init_agentmap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        // what the user chose last time (placement, grouping, folded groups...)
        if let Some(json) = self
            .session
            .read(cx)
            .db()
            .and_then(|db| db.meta_get(MAP_PREFS_KEY).ok().flatten())
        {
            model.update(cx, |m, cx| m.set_prefs_json(&json, cx));
        }
        self._subs.push(cx.subscribe_in(
            &model,
            window,
            |this, _, ev: &AgentMapEvent, window, cx| {
                this.on_agentmap_event(ev.clone(), window, cx)
            },
        ));
        self._subs
            .push(cx.subscribe(&model, |this, _, ev: &PrefsChanged, cx| {
                if let Some(db) = this.session.read(cx).db().cloned() {
                    let json = ev.0.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let _ = db.meta_set(MAP_PREFS_KEY, &json);
                        })
                        .detach();
                }
            }));
        // A map view attaching / detaching notifies the model: start or stop the sampling of agent
        // CLIs launched outside the harness (idempotent, so the notifications of the feed itself
        // change nothing).
        self._subs
            .push(cx.observe(&model, |this, _, cx| this.sync_agentmap_feed(cx)));
    }

    // ------------------------------------------------------------------------------------
    // Agents launched outside the harness (ola 8A -> 8C)
    // ------------------------------------------------------------------------------------

    /// Runs the sampling loop exactly while a map view is on screen. Hidden: no task, no timer, no
    /// snapshot, no CPU baseline.
    pub(super) fn sync_agentmap_feed(&mut self, cx: &mut Context<Self>) {
        let visible = self
            .agentmap_model(cx)
            .is_some_and(|m| m.read(cx).viewers() > 0);
        match (visible, self.agentmap_feed.is_running()) {
            (true, false) => self.start_agentmap_feed(cx),
            (false, true) => self.agentmap_feed.stop(),
            _ => {}
        }
    }

    fn start_agentmap_feed(&mut self, cx: &mut Context<Self>) {
        let Some(services) = cx.try_global::<Services>().cloned() else {
            return;
        };
        let tracker = services.tracker;
        let cpu = self.agentmap_feed.cpu.clone();
        self.agentmap_feed.task = Some(cx.spawn(async move |this, cx| {
            loop {
                // `[delegation] extra_agents` is read every round: a settings change applies at once
                let Ok((extra, projects)) = this.update(cx, |s, cx| {
                    (
                        s.config.delegation.extra_agents.clone(),
                        s.agentmap_projects(cx),
                    )
                }) else {
                    break;
                };
                let (t, c) = (tracker.clone(), cpu.clone());
                let sample = cx
                    .background_executor()
                    .spawn(async move { agentmap_feed::sample(&t, &c, &extra, &projects) })
                    .await;
                if this
                    .update(cx, |shell, cx| shell.apply_sample(sample, cx))
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(agentmap_feed::SAMPLE_INTERVAL)
                    .await;
            }
        }));
    }

    /// Open projects and the map node each one hangs from: where agent CLIs launched outside a
    /// session (orphans, another terminal) are looked for. A chat tab maps to its thread, a
    /// terminal tab to the tab itself.
    pub(super) fn agentmap_projects(&self, cx: &gpui::App) -> Vec<(PathBuf, NodeKey)> {
        let mut out: Vec<(PathBuf, NodeKey)> = Vec::new();
        for info in self.infos(cx) {
            let Some(folder) = info.project_root.clone().or_else(|| info.cwd.clone()) else {
                continue;
            };
            let key = self
                .slot(info.id)
                .and_then(|s| s.handle.downcast::<ui_chat::ChatTab>())
                .and_then(|t| t.read(cx).thread_id())
                .map_or_else(|| tab_key(info.id), NodeKey::Thread);
            out.push((folder, key));
        }
        if let Some(model) = self.agentmap_model(cx) {
            for (key, project) in model.read(cx).roots_with_project() {
                if let Some(p) = project {
                    out.push((p, key));
                }
            }
        }
        out.sort_by(|a, b| {
            a.0.to_string_lossy()
                .to_lowercase()
                .cmp(&b.0.to_string_lossy().to_lowercase())
        });
        out.dedup_by(|a, b| {
            a.0.to_string_lossy()
                .eq_ignore_ascii_case(&b.0.to_string_lossy())
                && a.1 == b.1
        });
        out
    }

    /// One sample arrived: the agents of every parent, the processes under each of them and (for the
    /// ones whose usage is ingested) their tokens and estimated cost.
    pub(super) fn apply_sample(&mut self, sample: agentmap_feed::Sample, cx: &mut Context<Self>) {
        let agentmap_feed::Sample {
            rows,
            children,
            metas,
        } = sample;
        self.apply_external_rows(rows, cx);
        if let Some(model) = self.agentmap_model(cx) {
            model.update(cx, |m, cx| {
                for (key, kids) in children {
                    m.set_external_children(key, kids, cx);
                }
                for (key, meta) in metas {
                    m.set_external_meta(key, meta, cx);
                }
            });
        }
        self.sync_external_usage(cx);
        // The finished OpenCode sessions of the open projects are read once, as soon as the map
        // has loaded (they do not depend on the process snapshot).
        if !self.agentmap_feed.sessions_loaded
            && self
                .agentmap_model(cx)
                .is_some_and(|m| m.read(cx).is_loaded())
        {
            self.agentmap_feed.sessions_loaded = true;
            self.load_agentmap_sessions(cx);
        }
    }

    /// Reads the OpenCode sessions that finished in the last 24 h in an open project and feeds
    /// them to the map under their project's root, so they appear under «Terminados» even though
    /// their process is gone. Read on the background executor, once per run of the feed.
    fn load_agentmap_sessions(&mut self, cx: &mut Context<Self>) {
        if self.agentmap_model(cx).is_none() {
            return;
        }
        let projects = self.agentmap_projects(cx);
        let folders: Vec<PathBuf> = {
            let mut v: Vec<PathBuf> = projects.iter().map(|(p, _)| p.clone()).collect();
            v.sort_by(|a, b| {
                a.to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.to_string_lossy().to_lowercase())
            });
            v.dedup_by(|a, b| {
                a.to_string_lossy()
                    .eq_ignore_ascii_case(&b.to_string_lossy())
            });
            v
        };
        if folders.is_empty() {
            return;
        }
        let Some(data) = agents_svc::opencode::default_data_dir() else {
            return;
        };
        let since = chat_core::now_ms() - 24 * 60 * 60 * 1000;
        let job = cx.background_executor().spawn(async move {
            let db = agents_svc::opencode::find_dbs(&data).into_iter().next()?;
            Some(agents_svc::sessions_in_projects(&db, &folders, since))
        });
        cx.spawn(async move |this, cx| {
            let Some(sessions) = job.await else {
                return;
            };
            this.update(cx, |shell, cx| {
                if !shell.agentmap_feed.is_running() {
                    return;
                }
                let Some(model) = shell.agentmap_model(cx) else {
                    return;
                };
                // Parent per session: the deepest open project that contains its directory.
                let parent_of = |dir: &std::path::Path| -> Option<NodeKey> {
                    projects
                        .iter()
                        .filter(|(p, _)| {
                            let r = p.to_string_lossy().replace('\\', "/").to_lowercase();
                            let d = dir.to_string_lossy().replace('\\', "/").to_lowercase();
                            let r = r.trim_end_matches('/');
                            d == r || d.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'))
                        })
                        .max_by_key(|(p, _)| p.components().count())
                        .map(|(_, k)| k.clone())
                };
                let by_id: HashMap<String, String> =
                    sessions.iter().map(|s| (s.id.clone(), s.name())).collect();
                let mut grouped: HashMap<NodeKey, Vec<ExternalProc>> = HashMap::new();
                let mut metas: Vec<(NodeKey, ExternalMeta, (u64, Option<f64>))> = Vec::new();
                for s in &sessions {
                    let Some(parent) = parent_of(&s.directory) else {
                        continue;
                    };
                    if !s.finished {
                        // A session still working shows through its live process: give that node
                        // its last step (matched by the title the live row already carries).
                        if let Some(step) = s.last_step.clone()
                            && let Some(ext) = model
                                .read(cx)
                                .external_procs(&parent)
                                .iter()
                                .find(|e| {
                                    e.pid > 0
                                        && e.agent == "opencode"
                                        && model
                                            .read(cx)
                                            .external_meta(&e.key())
                                            .and_then(|m| m.title.as_deref())
                                            == Some(s.name().as_str())
                                })
                                .cloned()
                        {
                            metas.push((
                                ext.key(),
                                ExternalMeta {
                                    last_step: Some(step),
                                    ..ExternalMeta::default()
                                },
                                (0, None),
                            ));
                        }
                        continue;
                    }
                    let ext = ExternalProc {
                        agent: "opencode".into(),
                        pid: 0,
                        cmdline_redacted: format!(
                            "opencode run --title {} --dir {}",
                            s.name(),
                            s.directory.display()
                        ),
                        cwd: Some(s.directory.clone()),
                        model: s.model.clone(),
                        effort: None,
                        started_ms: s.created_ms,
                        ended_ms: Some(s.updated_ms.max(s.created_ms)),
                        exit_code: None,
                        cpu_pct: None,
                        rss_bytes: 0,
                    };
                    let key = ext.key();
                    grouped.entry(parent).or_default().push(ext);
                    metas.push((
                        key,
                        ExternalMeta {
                            title: Some(s.name()),
                            last_step: s.last_step.clone(),
                            log_path: None,
                            parent_title: s.parent_id.as_ref().and_then(|p| by_id.get(p)).cloned(),
                        },
                        (s.tokens, s.cost_usd),
                    ));
                }
                model.update(cx, |m, cx| {
                    for (parent, procs) in grouped {
                        // History only: never mark the live processes of the parent as ended.
                        m.set_external_history(parent, procs, cx);
                    }
                    for (key, meta, usage) in metas {
                        m.set_external_meta(key.clone(), meta, cx);
                        if usage.0 > 0 || usage.1.is_some() {
                            m.set_external_usage(key, Some(usage), cx);
                        }
                    }
                });
            })
            .ok();
        })
        .detach();
    }

    /// One sample arrived: hand every parent its external agents (an empty list marks the ones that
    /// ended) and drop the parents whose tab or thread is gone.
    pub(super) fn apply_external_rows(
        &mut self,
        rows: Vec<(NodeKey, Vec<ExternalProc>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let live: HashSet<NodeKey> = rows.iter().map(|(k, _)| k.clone()).collect();
        let gone: Vec<NodeKey> = self
            .agentmap_feed
            .fed
            .iter()
            .filter(|k| !live.contains(*k))
            .cloned()
            .collect();
        model.update(cx, |m, cx| {
            for k in &gone {
                m.clear_external(k, cx);
            }
            for (key, procs) in rows {
                m.set_external(key, procs, cx);
            }
        });
        for k in &gone {
            self.agentmap_feed.fed.remove(k);
        }
        self.agentmap_feed.fed.extend(live);
        self.sync_external_seen(&gone, cx);
    }

    /// The chat rows and the sidebar follow what the feed saw of each parent (see
    /// [`agentmap_feed::ExternalSeen`]): `gone` are the parents that left the tracker.
    fn sync_external_seen(&mut self, gone: &[NodeKey], cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let mut changed = false;
        for k in gone {
            changed |= self.agentmap_feed.seen.remove(k).is_some();
        }
        let fed: Vec<NodeKey> = self.agentmap_feed.fed.iter().cloned().collect();
        for k in fed {
            let Some(seen) = agentmap_feed::seen_of(model.read(cx).external_procs(&k)) else {
                continue;
            };
            if self.agentmap_feed.seen.get(&k) != Some(&seen) {
                self.agentmap_feed.seen.insert(k, seen);
                changed = true;
            }
        }
        if changed {
            self.push_external_notes(cx);
        }
    }

    /// Hands the chat hub the notes of the chat threads and repaints the sidebar (its map icon).
    fn push_external_notes(&mut self, cx: &mut Context<Self>) {
        let notes: HashMap<ThreadId, ui_chat::ExternalNote> = self
            .agentmap_feed
            .seen
            .iter()
            .filter_map(|(k, s)| match k {
                NodeKey::Thread(id) => Some((
                    *id,
                    ui_chat::ExternalNote {
                        agents: s.agents.clone(),
                        count: s.count,
                    },
                )),
                _ => None,
            })
            .collect();
        if let Some(hub) = self.chat.read(cx).hub() {
            hub.update(cx, |h, cx| h.set_external_notes(notes, cx));
        }
        self.refresh(cx);
    }

    /// The tabs (chat or terminal) whose session launched agents outside Selachi, as far as the map
    /// has seen: the sidebar shows the map icon on their rows even without harness delegations.
    pub(super) fn tabs_with_external_agents(&self, cx: &gpui::App) -> HashSet<TabId> {
        if self.agentmap_feed.seen.is_empty() {
            return HashSet::new();
        }
        let mut out = HashSet::new();
        for slot in &self.tabs {
            let id = slot.handle.id();
            let key = slot
                .handle
                .downcast::<ui_chat::ChatTab>()
                .and_then(|t| t.read(cx).thread_id())
                .map_or_else(|| tab_key(id), NodeKey::Thread);
            if self.agentmap_feed.seen.contains_key(&key) {
                out.insert(id);
            }
        }
        out
    }

    /// The folder a parent (chat thread or terminal tab) works in: where an external agent without
    /// its own `--cwd` ran.
    fn parent_cwd(&self, parent: &NodeKey, cx: &gpui::App) -> Option<PathBuf> {
        match parent {
            NodeKey::Thread(id) => {
                let hub = self.chat.read(cx).hub()?;
                let hub = hub.read(cx);
                let t = hub.thread(*id)?;
                Some(
                    t.worktree_path
                        .clone()
                        .unwrap_or_else(|| t.project_root.clone()),
                )
            }
            NodeKey::Tab(n) => self
                .infos(cx)
                .into_iter()
                .find(|i| i.id.as_u64().to_string() == *n)
                .and_then(|i| i.cwd.or(i.project_root)),
            NodeKey::External { .. } | NodeKey::Team(_) => None,
        }
    }

    /// Looks up the tokens and estimated cost of the external agents that have none yet (or whose
    /// end time changed): one read of the usage database per process, on the background executor,
    /// never per sample. Only runs from the feed, so never while the map is hidden.
    fn sync_external_usage(&mut self, cx: &mut Context<Self>) {
        let (Some(model), Some(db)) = (self.agentmap_model(cx), crate::usage_monitor::db_path())
        else {
            return;
        };
        let now = chat_core::now_ms();
        let parents: Vec<NodeKey> = self.agentmap_feed.fed.iter().cloned().collect();
        let mut jobs: Vec<(NodeKey, String, String, i64, i64)> = Vec::new();
        for parent in parents {
            let procs = model.read(cx).external_procs(&parent).to_vec();
            for p in agentmap_feed::usage_todo(&self.agentmap_feed.usage, &procs) {
                let Some(cwd) = p.cwd.clone().or_else(|| self.parent_cwd(&parent, cx)) else {
                    continue;
                };
                self.agentmap_feed.usage.insert(p.key(), p.ended_ms);
                jobs.push((
                    p.key(),
                    p.agent.clone(),
                    cwd.to_string_lossy().into_owned(),
                    p.started_ms,
                    p.ended_ms.unwrap_or(now),
                ));
            }
        }
        if jobs.is_empty() {
            return;
        }
        let job = cx.background_executor().spawn(async move {
            jobs.into_iter()
                .map(|(key, agent, cwd, start, end)| {
                    (
                        key,
                        agentmap_feed::lookup_usage(&db, &agent, &cwd, start, end),
                    )
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let found = job.await;
            this.update(cx, |shell, cx| {
                if !shell.agentmap_feed.is_running() {
                    return;
                }
                if let Some(model) = shell.agentmap_model(cx) {
                    model.update(cx, |m, cx| {
                        for (key, usage) in found {
                            if usage.is_some() {
                                m.set_external_usage(key, usage, cx);
                            }
                        }
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    /// The external process the map shows for `pid` (searched among the parents that were fed).
    fn external_proc(&self, pid: u32, cx: &gpui::App) -> Option<ExternalProc> {
        let model = self.agentmap_model(cx)?;
        let model = model.read(cx);
        self.agentmap_feed
            .fed
            .iter()
            .flat_map(|k| model.external_procs(k))
            .find(|e| e.pid == pid)
            .cloned()
    }

    /// "Detener" of an external agent (the user already confirmed inline in the inspector): ends that
    /// process subtree only, with `proc_svc`'s own termination (graceful, then forced, same safety
    /// rules as the Processes panel). A reused pid is never touched: the process must still be the one
    /// the map shows (same start time).
    fn agentmap_stop_external(&mut self, pid: u32, cx: &mut Context<Self>) {
        let Some(ext) = self.external_proc(pid, cx) else {
            self.show_hint(Hint::text("Ese proceso ya no está en el mapa"), cx);
            return;
        };
        let started = ext.started_ms;
        let label = agentmap_feed_label(&ext);
        let job = cx.background_executor().spawn(async move {
            let same = proc_svc::start_time_of(pid)
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .is_some_and(|ms| (ms - started).abs() <= 2_000);
            if !same {
                return Err("el proceso ya terminó o su PID lo usa otro programa".to_string());
            }
            proc_svc::terminate_tree(pid, std::time::Duration::from_secs(3))
                .map(|o| o.is_clean())
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(true) => format!("{label} detenido"),
                Ok(false) => format!("{label}: algunos procesos no se pudieron detener"),
                Err(e) => format!("No se pudo detener {label}: {e}"),
            };
            this.update(cx, |shell, cx| {
                shell.show_hint(Hint::text(text), cx);
                // reflect it now instead of waiting for the next sample
                shell.resample_agentmap_feed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Takes one sample right away (only while the map is on screen).
    fn resample_agentmap_feed(&mut self, cx: &mut Context<Self>) {
        if !self.agentmap_feed.is_running() {
            return;
        }
        let Some(services) = cx.try_global::<Services>().cloned() else {
            return;
        };
        let (tracker, cpu) = (services.tracker, self.agentmap_feed.cpu.clone());
        let extra = self.config.delegation.extra_agents.clone();
        let projects = self.agentmap_projects(cx);
        let job = cx
            .background_executor()
            .spawn(async move { agentmap_feed::sample(&tracker, &cpu, &extra, &projects) });
        cx.spawn(async move |this, cx| {
            let sample = job.await;
            this.update(cx, |shell, cx| {
                if shell.agentmap_feed.is_running() {
                    shell.apply_sample(sample, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// "Abrir en Procesos": the Processes panel (it has no per-pid focus yet, so the hint says which
    /// process to look for).
    fn agentmap_open_in_processes(&mut self, pid: u32, cx: &mut Context<Self>) {
        let id = PanelId::new(ui_procs::PANEL_ID);
        if !self.right_panel_active(&id) {
            self.toggle_right_panel(id, cx);
        }
        self.show_hint(
            Hint::text(format!("Proceso {pid} en el panel de Procesos")),
            cx,
        );
    }

    /// "Copiar comando": the redacted command line of the external agent.
    fn agentmap_copy_command(&mut self, command: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(command));
        self.show_hint(Hint::text("Comando copiado"), cx);
    }

    /// "Abrir log": the file the external agent's command redirects to (`> ruta.log`), in the
    /// default app. The file is opened as-is (it is the agent's own output, never modified).
    fn agentmap_open_log(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !path.is_file() {
            self.show_hint(
                Hint::text(format!("El log ya no existe: {}", path.display())),
                cx,
            );
            return;
        }
        let shown = path.display().to_string();
        let text =
            match ui_viewer::open_in_shell(ui_viewer::OpenAction::DefaultApp, &path, &self.theme) {
                Ok(()) => format!("Abriendo {shown}"),
                Err(e) => format!("No se pudo abrir el log: {e}"),
            };
        self.show_hint(Hint::text(text), cx);
    }

    // ------------------------------------------------------------------------------------
    // Entry points
    // ------------------------------------------------------------------------------------

    /// Docks the map on the right (or opens it as an overlay when the window is narrow) and makes
    /// sure the chat database is opening: the map reads the threads from it.
    ///
    /// Where it opens is the user's last choice (`placement` of the map's preferences): the right
    /// dock, or a tab of the main zone.
    pub(super) fn show_agentmap(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.ensure(cx));
        self.sync_agentmap_context(cx);
        self.sync_agentmap_models(cx);
        if self.agentmap_placement(cx) == MapPlacement::Tab {
            self.show_agentmap_tab_soon(cx);
            return;
        }
        if !self.right_panel_active(&panel_id()) {
            self.toggle_right_panel(panel_id(), cx);
        }
    }

    /// Feeds the "Continuar con otro" selector with the models known for each agent: Claude's
    /// fixed catalogue plus the cache the chat model picker fills. Read off the UI thread; no
    /// process is started here.
    fn sync_agentmap_models(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let task = cx.background_spawn(async move {
            let cached = store::paths::app_data_dir()
                .map(|dir| agents_driver::catalog::load(&dir))
                .ok();
            let mut choices: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for (id, _) in ui_agentmap::RETRY_AGENTS {
                let list = if id == "claude" {
                    ui_chat::claude_catalog()
                        .into_iter()
                        .map(|m| (m.id, m.label))
                        .collect()
                } else {
                    cached
                        .as_ref()
                        .and_then(|c| c.get(id))
                        .map(|a| {
                            a.models
                                .iter()
                                .map(|m| (m.id.clone(), m.label.clone()))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                choices.insert(id.to_string(), list);
            }
            choices
        });
        cx.spawn(async move |_this, cx| {
            let choices = task.await;
            let _ = model.update(cx, |m, cx| m.set_model_choices(choices, cx));
        })
        .detach();
    }

    fn agentmap_placement(&self, cx: &gpui::App) -> MapPlacement {
        self.agentmap_model(cx)
            .map_or(MapPlacement::Dock, |m| m.read(cx).prefs().placement)
    }

    /// The tab that hosts the map, if there is one.
    pub(super) fn agentmap_tab_id(&self) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| {
                t.handle
                    .downcast::<crate::agentmap_tab::AgentMapTab>()
                    .is_some()
            })
            .map(|t| t.handle.id())
    }

    /// Opening a tab needs the window; most entry points of the map do not have it at hand, so the
    /// tab is opened right after (the same turn of the event loop).
    fn show_agentmap_tab_soon(&mut self, cx: &mut Context<Self>) {
        let handle = self.host.window;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(handle, |_, window, cx| {
                this.update(cx, |s, cx| s.open_agentmap_tab(window, cx))
                    .ok();
            });
        })
        .detach();
    }

    /// Brings the map tab forward, creating it the first time.
    pub(super) fn open_agentmap_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.agentmap_tab_id() {
            self.select_tab(id, window, cx);
            return;
        }
        let class = self.main_class();
        let ctx = self.main_ctx(class, cx);
        let Some(provider) = cx
            .try_global::<panel_api::PanelRegistry>()
            .and_then(|r| r.get(&panel_id()))
        else {
            return;
        };
        let content = provider.build(ctx, window, cx);
        let Ok(view) = content.clone().downcast::<ui_agentmap::AgentMapView>() else {
            return;
        };
        let entity = cx.new(|_| crate::agentmap_tab::AgentMapTab::new(view, content));
        let handle = panel_api::TabHandle::new(entity);
        let id = handle.id();
        self.push_tab(handle, Vec::new(), cx);
        self.show_new_tab(id, window, cx);
    }

    /// The map only listens while it is on screen: a map tab that is not in a visible pane detaches.
    pub(super) fn sync_agentmap_tab_visibility(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.agentmap_tab_id() else {
            return;
        };
        let visible = self
            .splits
            .panes
            .panes()
            .iter()
            .take(pane_count(self.eff.layout.splits))
            .any(|p| *p == Some(id));
        if let Some(tab) = self
            .slot(id)
            .and_then(|s| s.handle.downcast::<crate::agentmap_tab::AgentMapTab>())
        {
            tab.update(cx, |t, cx| t.set_visible(visible, cx));
        }
        // and the feed of agents launched outside Selachi follows (it runs only while a view is on screen)
        self.sync_agentmap_feed(cx);
    }

    /// «Abrir en pestaña»: the map leaves the dock for a tab and stays there next time.
    pub(super) fn agentmap_to_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.agentmap_model(cx) {
            m.update(cx, |m, cx| {
                m.update_prefs(|p| p.placement = MapPlacement::Tab, cx)
            });
        }
        if self.right_panel_active(&panel_id()) {
            self.toggle_right_panel(panel_id(), cx);
        }
        self.open_agentmap_tab(window, cx);
    }

    /// «Acoplar a la derecha»: the tab closes and the map goes back to the dock.
    fn agentmap_to_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.agentmap_model(cx) {
            m.update(cx, |m, cx| {
                m.update_prefs(|p| p.placement = MapPlacement::Dock, cx)
            });
        }
        if let Some(id) = self.agentmap_tab_id() {
            self.close_tab(id, window, cx);
        }
        if !self.right_panel_active(&panel_id()) {
            self.toggle_right_panel(panel_id(), cx);
        }
    }

    /// "Ver en el mapa" of a "Delegó en…" row: the map on the session of that delegated thread,
    /// with its inspector open.
    /// (The row «Lanzó agy fuera de Selachi» of a parent thread sends its own id: that is not a run, so
    /// the map opens on that session.)
    pub(super) fn open_agentmap_for_run(&mut self, child: ThreadId, cx: &mut Context<Self>) {
        let is_run = self
            .chat
            .read(cx)
            .hub()
            .is_some_and(|h| h.read(cx).delegation_run(child).is_some());
        if !is_run
            && self
                .agentmap_feed
                .seen
                .contains_key(&NodeKey::Thread(child))
        {
            self.set_agentmap_root(Some(NodeKey::Thread(child)), cx);
            return;
        }
        if let Some(model) = self.agentmap_model(cx) {
            model.update(cx, |m, cx| m.open_run(child, cx));
        }
        self.show_agentmap(cx);
    }

    /// The sidebar's map icon of a parent tab: the map on that tab's session.
    pub(super) fn open_agentmap_for_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let thread = self
            .slot(tab)
            .and_then(|s| s.handle.downcast::<ui_chat::ChatTab>())
            .and_then(|t| t.read(cx).thread_id());
        let key = thread.map_or_else(|| tab_key(tab), NodeKey::Thread);
        self.set_agentmap_root(Some(key), cx);
    }

    /// The palette's "Mapa de subagentes": the session of the tab in front (the automatic choice
    /// when that tab has no session of its own).
    pub(super) fn open_agentmap_from_palette(&mut self, cx: &mut Context<Self>) {
        let key = self.active_id().map(|id| {
            self.slot(id)
                .and_then(|s| s.handle.downcast::<ui_chat::ChatTab>())
                .and_then(|t| t.read(cx).thread_id())
                .map_or_else(|| tab_key(id), NodeKey::Thread)
        });
        self.set_agentmap_root(key, cx);
    }

    /// «Limpiar terminados del mapa de subagentes» (palette + toolbar): hides every finished
    /// subagent right away. The registry and the events are untouched.
    pub(super) fn agentmap_cleanup(&mut self, cx: &mut Context<Self>) {
        if let Some(model) = self.agentmap_model(cx) {
            model.update(cx, |m, cx| m.cleanup_terminated(cx));
        }
    }

    pub(super) fn set_agentmap_root(&mut self, key: Option<NodeKey>, cx: &mut Context<Self>) {
        if let Some(model) = self.agentmap_model(cx) {
            model.update(cx, |m, cx| m.set_root(key, cx));
        }
        self.show_agentmap(cx);
    }

    /// Feeds the map the project of the active tab (the root of its project; `None` = "Sin
    /// proyecto"). The map filters to it by default. Event-driven: called when the active tab or
    /// its project changes. A map tab does not replace the project of the tab it was opened from.
    fn sync_agentmap_project(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        if self.agentmap_tab_id().is_some() && self.agentmap_tab_id() == self.active_id() {
            return;
        }
        let project = self.active_info(cx).and_then(|i| i.project_root.or(i.cwd));
        model.update(cx, |m, cx| m.set_active_project(project, cx));
    }

    /// Feeds the map the names of the terminal tabs (so a terminal parent reads "api" and not an
    /// opaque id). Only while a map view is on screen: with the map closed this costs one read.
    pub(super) fn sync_agentmap_context(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        // The project filter follows the active tab even when the map is closed: opening it must
        // already be on the right project.
        self.sync_agentmap_project(cx);
        if model.read(cx).viewers() == 0 && !self.right_panel_active(&panel_id()) {
            return;
        }
        let infos = self.infos(cx);
        let titles = titles_of(&infos);
        let projects = projects_of(&infos);
        model.update(cx, |m, cx| {
            m.set_tab_titles(titles, cx);
            m.set_tab_projects(projects, cx);
        });
    }

    /// The chat database just opened: the map can read threads and listen to them.
    pub(super) fn agentmap_chat_ready(&mut self, cx: &mut Context<Self>) {
        let (Some(services), Some(hub)) = (
            cx.try_global::<Services>().cloned(),
            self.chat.read(cx).hub(),
        ) else {
            return;
        };
        let store = hub.read(cx).store().clone();
        services
            .agentmap_source
            .set(ui_agentmap::ChatStoreSource::new(store));
        if let Some(agentmap) = services.agentmap() {
            agentmap.update(cx, |m, cx| m.source_ready(cx));
        }
    }

    // ------------------------------------------------------------------------------------
    // Events of the inspector
    // ------------------------------------------------------------------------------------

    fn on_agentmap_event(
        &mut self,
        ev: AgentMapEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            AgentMapEvent::OpenThread(id) => self.open_chat_thread(id, window, cx),
            AgentMapEvent::OpenDiff(run_id) => self.agentmap_open_diff(run_id, window, cx),
            AgentMapEvent::Cancel(run_id) => self.agentmap_cancel(run_id, cx),
            AgentMapEvent::CancelTeam(team_run_id) => self.agentmap_cancel_team(team_run_id, cx),
            AgentMapEvent::Retry {
                run_id,
                agent,
                model,
            } => self.agentmap_retry(run_id, agent, model, cx),
            AgentMapEvent::Continue {
                run_id,
                agent,
                model,
            } => self.agentmap_continue(run_id, agent, model, cx),
            AgentMapEvent::OpenWorktree(path) => self.agentmap_open_worktree(path, cx),
            AgentMapEvent::ApplyChanges(run_id) => self.agentmap_plan_apply(run_id, cx),
            AgentMapEvent::DuplicateAsProfile(run_id) => {
                self.agentmap_duplicate(run_id, window, cx)
            }
            AgentMapEvent::StopExternal(pid) => self.agentmap_stop_external(pid, cx),
            AgentMapEvent::OpenInProcesses(pid) => self.agentmap_open_in_processes(pid, cx),
            AgentMapEvent::CopyCommand(command) => self.agentmap_copy_command(command, cx),
            AgentMapEvent::OpenLog(path) => self.agentmap_open_log(path, cx),
            AgentMapEvent::OpenInTab => self.agentmap_to_tab(window, cx),
            AgentMapEvent::DockRight => self.agentmap_to_dock(window, cx),
            AgentMapEvent::StartPlan(id) => self.agentmap_start_plan(id, cx),
            AgentMapEvent::CancelPlan(id) => self.agentmap_cancel_plan(id, cx),
            AgentMapEvent::ApplyPlan(id) => self.agentmap_apply_plan(id, cx),
            AgentMapEvent::OpenPlanFolder(id) => self.agentmap_open_plan_folder(id, cx),
            AgentMapEvent::AcceptLessons { plan_id, task_id } => {
                self.agentmap_accept_lessons(plan_id, task_id, cx)
            }
        }
    }

    /// "Ver diff": the review tab over the run's worktree, against the checkpoint taken before it
    /// started (what `selachi-agent diff` prints).
    fn agentmap_open_diff(&mut self, run_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx
            .background_executor()
            .spawn(async move { Registry::new(&dir).load(&run_id) });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await;
            this.update_in(cx, |shell, window, cx| match res {
                Ok(rec) => match rec.checkpoint_id {
                    Some(id) => shell.open_review_source(
                        ReviewSource::SinceCheckpoint { root: rec.cwd, id },
                        window,
                        cx,
                    ),
                    None => shell.show_hint(
                        Hint::text("Esta ejecución no tiene checkpoint (no corrió en un repositorio git): no hay diff"),
                        cx,
                    ),
                },
                Err(e) => shell.show_hint(Hint::text(format!("No se puede abrir el diff: {e}")), cx),
            })
            .ok();
        })
        .detach();
    }

    /// The user already confirmed in the inspector: write the cancel marker the runner watches.
    pub(super) fn agentmap_cancel(&mut self, run_id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let id = run_id.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Registry::new(&dir).request_cancel(&id) });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Cancelación solicitada para la ejecución {run_id}"),
                Err(e) => format!("No se pudo cancelar: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// «Cancelar equipo»: the team's cancel marker; its coordinator cancels every running role and
    /// starts no other. Written off the UI thread.
    pub(super) fn agentmap_cancel_team(&mut self, team_run_id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let id = team_run_id.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Registry::new(&dir).request_team_cancel(&id) });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Cancelación solicitada para el equipo {team_run_id}"),
                Err(e) => format!("No se pudo cancelar el equipo: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// "Reintentar": the same task with the chosen agent / model in a new worktree. It is a new
    /// `selachi-agent` process (the engine of the CLI and the MCP server), so it behaves exactly like
    /// a delegation and shows up in the map by itself.
    fn agentmap_retry(
        &mut self,
        run_id: String,
        agent: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(dir), Ok(exe)) = (data_dir(), crate::cli::agent_exe()) else {
            return;
        };
        if !exe.is_file() {
            self.show_hint(
                Hint::text(format!(
                    "No se encontró {} junto a Selachi: reinstala para reintentar",
                    crate::cli::AGENT_EXE
                )),
                cx,
            );
            return;
        }
        let label = agent.clone();
        let job = cx.background_executor().spawn(async move {
            let rec = Registry::new(&dir).load(&run_id)?;
            let plan = agentmap_host::retry_plan(&rec, &agent, model.as_deref());
            agentmap_host::spawn_retry(&exe, &plan).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Reintentando con {label} en un worktree nuevo"),
                Err(e) => format!("No se pudo reintentar: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// "Continuar con otro agente": a new run takes over the finished one's task with a handoff
    /// (same directory, never more permission). The record is linked as its continuation.
    fn agentmap_continue(
        &mut self,
        run_id: String,
        agent: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(dir), Ok(exe)) = (data_dir(), crate::cli::agent_exe()) else {
            return;
        };
        if !exe.is_file() {
            self.show_hint(
                Hint::text(format!(
                    "No se encontró {} junto a Selachi: reinstala para continuar",
                    crate::cli::AGENT_EXE
                )),
                cx,
            );
            return;
        }
        let label = agent.clone();
        let job = cx.background_executor().spawn(async move {
            let rec = Registry::new(&dir).load(&run_id)?;
            let plan = agentmap_host::continue_plan(&rec, &agent, model.as_deref());
            agentmap_host::spawn_continue(&exe, &plan).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Continuando con {label}: recibirá el traspaso del anterior"),
                Err(e) => format!("No se pudo continuar: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// "Abrir worktree": the folder in the file manager.
    fn agentmap_open_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !path.is_dir() {
            self.show_hint(
                Hint::text("El worktree ya no existe (se borró o se limpió)"),
                cx,
            );
            return;
        }
        if let Err(e) = ui_viewer::reveal_in_explorer(&path, true) {
            self.show_hint(Hint::text(format!("No se pudo abrir la carpeta: {e}")), cx);
        }
    }

    /// "Duplicar como perfil": Ajustes -> Agentes -> Perfiles with a new profile seeded from the run.
    fn agentmap_duplicate(&mut self, run_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let Some(seed) = run_id
            .parse::<i64>()
            .ok()
            .and_then(|id| model.read(cx).profile_seed(&NodeKey::Thread(ThreadId(id))))
        else {
            self.show_hint(Hint::text("No se encontró esa ejecución en el mapa"), cx);
            return;
        };
        let profile = agentmap_host::profile_from_seed(&seed, &run_id);
        self.open_settings(window, cx);
        if let Some(settings) = self.settings_view() {
            settings.update(cx, |s, cx| s.new_profile_from(profile, cx));
        }
    }

    // ------------------------------------------------------------------------------------
    // Plans (the «Planes» board): plan records and `selachi-agent plan`, off the UI thread
    // ------------------------------------------------------------------------------------

    /// «Iniciar»: `selachi-agent plan start <id>` as its own process from the plan's project. The
    /// user is the top-level caller: the plan may edit (only in its own worktree), never apply.
    fn agentmap_start_plan(&mut self, id: String, cx: &mut Context<Self>) {
        let (Some(dir), Ok(exe)) = (data_dir(), crate::cli::agent_exe()) else {
            return;
        };
        if !exe.is_file() {
            self.show_hint(
                Hint::text(format!(
                    "No se encontró {} junto a Selachi: reinstala para iniciar planes",
                    crate::cli::AGENT_EXE
                )),
                cx,
            );
            return;
        }
        let label = id.clone();
        let job = cx.background_executor().spawn(async move {
            let rec = plan_record::load(&plan_record::plans_dir(&Registry::new(&dir)), &id)?;
            let start = agentmap_host::RetryPlan {
                args: vec!["plan".into(), "start".into(), id],
                env: vec![
                    ("SELACHI_PARENT_PERMISSION".into(), "accept-edits".into()),
                    ("SELACHI_DELEGATION_DEPTH".into(), "0".into()),
                ],
                stdin: String::new(),
                cwd: rec.project,
            };
            agentmap_host::spawn_retry(&exe, &start).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Plan {label} iniciado"),
                Err(e) => format!("No se pudo iniciar el plan: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// «Cancelar plan»: the plan's cancel marker; its coordinator cancels the running tasks.
    fn agentmap_cancel_plan(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let label = id.clone();
        let job = cx.background_executor().spawn(async move {
            plan_record::request_cancel(&plan_record::plans_dir(&Registry::new(&dir)), &id)
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok(()) => format!("Cancelación solicitada para el plan {label}"),
                Err(e) => format!("No se pudo cancelar el plan: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    /// «Aplicar»: the same preview + confirmation dialog as a run's changes.
    fn agentmap_apply_plan(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let h = Harness::builder().data_dir(dir).build()?;
            plan_cli::plan_apply(&h, &id).map(|(_, plan)| plan)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| match res {
                Ok(plan) => {
                    shell.prompts.apply = Some(ApplyPrompt {
                        view: agentmap_host::apply_view(&plan),
                        busy: false,
                        plan: true,
                    });
                    shell.refresh(cx);
                }
                Err(e) => {
                    shell.show_hint(Hint::text(format!("No se puede aplicar el plan: {e}")), cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// «Abrir carpeta»: the plan's worktree (its project when it never got one).
    fn agentmap_open_plan_folder(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            plan_record::load(&plan_record::plans_dir(&Registry::new(&dir)), &id)
                .map(|rec| rec.worktree.unwrap_or(rec.project))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| match res {
                Ok(path) => shell.agentmap_open_worktree(path, cx),
                Err(e) => shell.show_hint(Hint::text(format!("No se encontró el plan: {e}")), cx),
            })
            .ok();
        })
        .detach();
    }

    /// «Guardar lecciones»: the task's `## Lecciones` go to its profile's memory file in the
    /// project (`.selachi/memory/<perfil>.md`). Only ever on this click.
    fn agentmap_accept_lessons(
        &mut self,
        plan_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let rec = plan_record::load(&plan_record::plans_dir(&Registry::new(&dir)), &plan_id)?;
            let task = rec
                .task(&task_id)
                .ok_or_else(|| format!("el plan no tiene la tarea {task_id}"))?;
            let path = memory_path(&rec.project, &task.profile);
            let n =
                append_lessons(&path, &task.profile, &task.lessons).map_err(|e| e.to_string())?;
            Ok::<_, String>((n, task.profile.clone()))
        });
        cx.spawn(async move |this, cx| {
            let text = match job.await {
                Ok((0, p)) => format!("La memoria de {p} ya tenía esas lecciones"),
                Ok((1, p)) => format!("1 lección guardada en la memoria de {p}"),
                Ok((n, p)) => format!("{n} lecciones guardadas en la memoria de {p}"),
                Err(e) => format!("No se pudieron guardar las lecciones: {e}"),
            };
            this.update(cx, |shell, cx| shell.show_hint(Hint::text(text), cx))
                .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------------------------------
    // Apply (preview + explicit confirmation, never silent)
    // ------------------------------------------------------------------------------------

    /// Computes what `apply` would do (read-only, off the UI thread) and asks.
    fn agentmap_plan_apply(&mut self, run_id: String, cx: &mut Context<Self>) {
        let Some(dir) = data_dir() else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let h = Harness::builder().data_dir(dir).build()?;
            h.apply_plan(&run_id)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| match res {
                Ok(plan) => {
                    shell.prompts.apply = Some(ApplyPrompt {
                        view: agentmap_host::apply_view(&plan),
                        busy: false,
                        plan: false,
                    });
                    shell.refresh(cx);
                }
                Err(e) => shell.show_hint(
                    Hint::text(format!("No se pueden aplicar los cambios: {e}")),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// The user pressed "Aplicar cambios" in the dialog (the only way changes are applied from the UI).
    pub(super) fn confirm_apply(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &mut self.prompts.apply else {
            return;
        };
        if p.busy || !p.view.can_apply() {
            return;
        }
        p.busy = true;
        let run_id = p.view.run_id.clone();
        let is_plan = p.plan;
        let Some(dir) = data_dir() else {
            return;
        };
        self.refresh(cx);
        let job = cx.background_executor().spawn(async move {
            let h = Harness::builder().data_dir(dir).build()?;
            if is_plan {
                // Recomputed: the plan worktree may have changed since the dialog opened.
                let (rec, plan) = plan_cli::plan_apply(&h, &run_id)?;
                plan_cli::apply_confirmed(&h, rec, &plan)?;
                return Ok((plan.files.len(), plan.target));
            }
            h.apply(&run_id, Confirmation::Gui)
                .map(|rep| (rep.files.len(), rep.target))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| {
                shell.prompts.apply = None;
                let text = match res {
                    Ok((n, target)) => format!(
                        "Cambios aplicados: {n} archivo{} en {target}",
                        if n == 1 { "" } else { "s" },
                    ),
                    Err(e) => format!("No se pudieron aplicar los cambios: {e}"),
                };
                shell.show_hint(Hint::text(text), cx);
                shell.after_git_operation(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn apply_overlay(
        &self,
        p: &ApplyPrompt,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let (cancel, go) = (cx.entity(), cx.entity());
        let v = &p.view;
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .max_h(px(200.0))
            .overflow_hidden();
        for (change, path) in v.files.iter().take(MAX_APPLY_LINES) {
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .text_size(px(ty.ui_size_sm))
                    .child(
                        div()
                            .flex_none()
                            .w(px(92.0))
                            .text_color(c.muted)
                            .child(SharedString::from(*change)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(self.theme.typography.mono_family)
                            .text_color(c.text)
                            .child(SharedString::from(path.clone())),
                    ),
            );
        }
        let more = v.files.len().saturating_sub(MAX_APPLY_LINES);
        let notes = v.warnings.iter().cloned().chain(v.blocked.clone());
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla { h: 0.0, s: 0.0, l: 0.0, a: 0.4 })
            .child(
                Card::new(&self.theme)
                    .radius(Radius::MD)
                    .p_4()
                    .w(px(520.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_lg))
                            .text_color(c.text)
                            .child("¿Aplicar los cambios al proyecto?"),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.muted)
                            .child(SharedString::from(format!(
                                "Se copian al árbol de trabajo de {} sin confirmarlos ni añadirlos al índice. Nada cambia hasta que pulses el botón.",
                                v.target
                            ))),
                    )
                    .child(list)
                    .children((more > 0).then(|| {
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.outline)
                            .child(SharedString::from(format!("… y {more} más")))
                    }))
                    .children((!v.stat.is_empty()).then(|| {
                        div()
                            .max_h(px(90.0))
                            .overflow_hidden()
                            .font_family(self.theme.typography.mono_family)
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(v.stat.clone()))
                    }))
                    .children(notes.map(|n| {
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .child(SharedString::from(n))
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                Button::ghost("apply-cancel", &self.theme, "Cancelar").on_click(
                                    move |_, _, cx| {
                                        cancel.update(cx, |s, cx| {
                                            s.prompts.apply = None;
                                            s.refresh(cx);
                                        });
                                    },
                                ),
                            )
                            .child(
                                Button::primary(
                                    "apply-go",
                                    &self.theme,
                                    if p.busy { "Aplicando…" } else { "Aplicar cambios" },
                                )
                                .disabled(!v.can_apply() || p.busy)
                                .on_click(move |_, _, cx| go.update(cx, |s, cx| s.confirm_apply(cx))),
                            ),
                    ),
            )
    }
}
