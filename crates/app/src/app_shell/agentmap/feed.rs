//! The subagent map's feed: the sampling of agents launched outside the harness, the OpenCode
//! sessions that finished and the usage of each external process. Moved out of `agentmap.rs`.

use super::*;
use crate::agentmap_feed;
use crate::hint::Hint;
use chat_core::ThreadId;
use gpui::Window;
use std::collections::HashSet;
use std::path::PathBuf;
use ui_agentmap::{AgentMapEvent, ExternalMeta, PrefsChanged};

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
