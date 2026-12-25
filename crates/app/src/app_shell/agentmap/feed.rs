//! The subagent map's feed: the sampling of agents launched outside the harness, the OpenCode
//! sessions that finished and the usage of each external process. Moved out of `agentmap.rs`.

use super::*;
use crate::agentmap_feed;
use crate::hint::Hint;
use agents_svc::SessionSummary;
use chat_core::ThreadId;
use gpui::Window;
use std::collections::HashSet;
use std::path::PathBuf;
use ui_agentmap::{AgentMapEvent, PrefsChanged};

/// The OpenCode sessions of the project folders, unless nothing changed since `last`. Blocking.
fn read_sessions(
    projects: &[(PathBuf, NodeKey)],
    last: Option<agentmap_feed::SessionsRead>,
) -> Option<(agentmap_feed::SessionsRead, Vec<SessionSummary>)> {
    let mut folders: Vec<PathBuf> = projects.iter().map(|(p, _)| p.clone()).collect();
    folders.sort();
    folders.dedup();
    let db = agentmap_feed::opencode_db()?;
    let read = (folders, agentmap_feed::db_stamp(&db));
    if last.as_ref() == Some(&read) {
        return None;
    }
    let since = chat_core::now_ms() - agentmap_feed::SESSION_WINDOW_MS;
    let sessions = agents_svc::sessions_in_projects(&db, &read.0, since);
    Some((read, sessions))
}

impl AppShell {
    /// Subscribes to the map's events (once, at startup).
    pub(in crate::app_shell) fn init_agentmap(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            // a node was just opened: do not wait for the next round
            (true, true) => self.read_session_activity(false, cx),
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
                let Ok(read) = this.update(cx, |s, _| s.agentmap_feed.sessions_read.clone()) else {
                    break;
                };
                let (sample, sessions) = cx
                    .background_executor()
                    .spawn(async move {
                        let sessions = read_sessions(&projects, read);
                        let sample = agentmap_feed::sample(&t, &c, &extra, &projects);
                        (sample, sessions)
                    })
                    .await;
                if this
                    .update(cx, |shell, cx| {
                        if let Some((read, sessions)) = sessions {
                            shell.agentmap_feed.sessions_read = Some(read);
                            shell.agentmap_feed.sessions = sessions;
                        }
                        shell.apply_sample(sample, cx);
                        shell.read_session_activity(true, cx);
                    })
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
        self.apply_sessions(cx);
        self.sync_external_usage(cx);
    }

    /// Puts the OpenCode sessions of the open projects on the map: the running ones as live
    /// nodes (one with their process when it is seen), the others under «Terminados».
    fn apply_sessions(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let projects = self.agentmap_projects(cx);
        let procs: Vec<(NodeKey, ExternalProc)> = self
            .agentmap_feed
            .fed
            .iter()
            .flat_map(|k| {
                let list = model.read(cx).external_procs(k);
                list.iter().map(|p| (k.clone(), p.clone()))
            })
            .collect();
        let mut rows = agentmap_feed::session_rows(
            &self.agentmap_feed.sessions,
            &projects,
            &procs,
            &mut self.agentmap_feed.bound,
            chat_core::now_ms(),
        );
        // parents that no longer have sessions get an empty list, which drops their nodes
        for parent in &self.agentmap_feed.session_parents {
            rows.history.entry(parent.clone()).or_default();
        }
        self.agentmap_feed.session_parents = rows
            .history
            .iter()
            .filter(|(_, l)| !l.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        model.update(cx, |m, cx| {
            for (parent, key) in rows.superseded {
                m.remove_external(&parent, &key, cx);
            }
            for (parent, list) in rows.history {
                m.set_external_history(parent, list, cx);
            }
            for (key, meta) in rows.metas {
                m.set_external_meta(key, meta, cx);
            }
            for (key, usage) in rows.usage {
                m.set_external_usage(key, Some(usage), cx);
            }
        });
    }

    /// Reads the OpenCode session the inspector shows, in the background; only that one.
    /// `recheck`: also when it is already shown, to follow it while it works.
    fn read_session_activity(&mut self, recheck: bool, cx: &mut Context<Self>) {
        let Some(model) = self.agentmap_model(cx) else {
            return;
        };
        let Some((key, session)) = model.read(cx).watched_session() else {
            return;
        };
        let loaded = model.read(cx).activity_loaded(&key);
        if self.agentmap_feed.activity_busy || (loaded && !recheck) {
            return;
        }
        let last = self.agentmap_feed.activity_read.clone().filter(|_| loaded);
        self.agentmap_feed.activity_busy = true;
        let job = cx.background_executor().spawn(async move {
            let db = agentmap_feed::opencode_db();
            let stamp = db
                .as_deref()
                .map(agentmap_feed::db_stamp)
                .unwrap_or_default();
            let read = (session, stamp);
            if last.as_ref() == Some(&read) {
                return None;
            }
            let entries = db.map(|db| agents_svc::session_activity(&db, &read.0));
            Some((
                read,
                agentmap_feed::activity_events(entries.unwrap_or_default()),
            ))
        });
        cx.spawn(async move |this, cx| {
            let found = job.await;
            this.update(cx, |shell, cx| {
                if !shell.agentmap_feed.is_running() {
                    return;
                }
                shell.agentmap_feed.activity_busy = false;
                let Some((read, events)) = found else {
                    return;
                };
                shell.agentmap_feed.activity_read = Some(read);
                if let Some(model) = shell.agentmap_model(cx) {
                    model.update(cx, |m, cx| m.set_external_activity(key, events, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// One sample arrived: hand every parent its external agents (an empty list marks the ones that
    /// ended) and drop the parents whose tab or thread is gone.
    pub(in crate::app_shell) fn apply_external_rows(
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
    pub(in crate::app_shell) fn tabs_with_external_agents(&self, cx: &gpui::App) -> HashSet<TabId> {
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
            NodeKey::External { .. } | NodeKey::Team(_) | NodeKey::SubAgent { .. } => None,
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
                // a session knows its own tokens
                if p.pid == 0 || self.agentmap_feed.bound.values().any(|k| *k == p.key()) {
                    continue;
                }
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
    pub(super) fn agentmap_stop_external(&mut self, pid: u32, cx: &mut Context<Self>) {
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
    pub(super) fn agentmap_open_in_processes(&mut self, pid: u32, cx: &mut Context<Self>) {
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
    pub(super) fn agentmap_copy_command(&mut self, command: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(command));
        self.show_hint(Hint::text("Comando copiado"), cx);
    }

    /// "Abrir log": the file the external agent's command redirects to (`> ruta.log`), in the
    /// default app. The file is opened as-is (it is the agent's own output, never modified).
    pub(super) fn agentmap_open_log(&mut self, path: PathBuf, cx: &mut Context<Self>) {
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
}
