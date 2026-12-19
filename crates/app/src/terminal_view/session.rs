//! Spawning the shell, pumping its events and the session lifecycle. Moved out of
//! `terminal_view.rs`.

use super::*;
use crate::app_shell::{RAIL_W, TAB_H};
use crate::status_bar::STATUS_H;
use futures::StreamExt;
use term_core::{JobAttachment, SessionEvent};

impl TerminalView {
    #[allow(clippy::too_many_arguments)] // the constructors share one path; `extra_env` is the envkit addition
    pub(super) fn build(
        theme: Theme,
        cwd: Option<PathBuf>,
        defer: bool,
        job: Option<JobCtx>,
        tab_id: Option<u64>,
        extra_env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        log::info!(
            "[startup] TerminalView::new at {} since process start",
            crate::mem::uptime_label()
        );
        let focus_handle = cx.focus_handle();
        if !defer {
            focus_handle.focus(window);
        }

        let metrics = measure_cell(window, &theme.typography);
        // Estimate the terminal grid from the window so the shell starts at the right size.
        let vp = window.viewport_size();
        let avail_w = f32::from(vp.width) - RAIL_W - 2.0 * TERM_PAD;
        let avail_h = f32::from(vp.height) - TAB_H - STATUS_H - 2.0 * TERM_PAD;
        let cols = (avail_w / f32::from(metrics.width))
            .floor()
            .clamp(10.0, 500.0) as u16;
        let rows = (avail_h / f32::from(metrics.height))
            .floor()
            .clamp(3.0, 300.0) as u16;

        let settings = TermSettings::current(cx);
        let ShellPlan {
            program,
            args,
            cwd: profile_cwd,
            env: mut profile_env,
            hint,
            fallback,
        } = resolve_shell(
            &settings,
            std::env::var_os("SELACHI_SHELL").and_then(|p| p.into_string().ok()),
            term_core::program_exists,
            term_core::default_shell,
        );
        // Extra variables (a project's envkit) go last, so they win over the profile's.
        profile_env.extend(extra_env);
        // A folder the tab was opened in (the active tab's, a restored one) wins over the
        // profile's starting folder.
        let cwd = cwd.or_else(|| profile_cwd.filter(|c| c.is_dir()));
        let shell_name: SharedString = program
            .strip_suffix(".exe")
            .unwrap_or(&program)
            .to_string()
            .into();
        let cfg = SessionConfig {
            program,
            args,
            cwd: cwd.clone(),
            cols,
            rows,
            cell_width: f32::from(metrics.width) as u16,
            cell_height: f32::from(metrics.height) as u16,
            palette: palette_from(&theme.terminal),
            scrollback: settings.scrollback_lines(),
        };

        let mut view = Self {
            session: None,
            theme,
            focus_handle,
            app_cursor: Cell::new(false),
            display_offset: Cell::new(0),
            cursor_bounds: Cell::new(None),
            cursor_shape: Cell::new(None),
            paint_state: RefCell::default(),
            metrics: Cell::new(Some(metrics)),
            shell_name,
            cwd: cwd.or_else(|| std::env::current_dir().ok()),
            exited: false,
            got_output: false,
            spawn_error: None,
            scroll_accum: 0.0,
            marked: None,
            pending: None,
            queued: Vec::new(),
            queued_origin: None,
            starting: false,
            closed: false,
            _start: None,
            _pump: None,
            job,
            tab_id,
            block_ui: BlockUi::default(),
            profile_env,
            fallback,
            hint: hint.map(Into::into),
            selecting: false,
            has_selection: false,
            autoscroll_active: false,
            _autoscroll: None,
            ctrl_c_streak: (0, None),
        };

        if defer {
            view.pending = Some(cfg);
        } else {
            view.start_session(cfg, cx);
        }
        view
    }

    /// Spawns the shell of a deferred view (no-op when it already runs).
    pub(super) fn spawn_pending(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(mut cfg) = self.pending.take() else {
            return;
        };
        // The real size is known now: the pane's card is laid out like the window, so estimate
        // from the window again (the element resizes the PTY on its first paint anyway).
        let metrics = self.metrics(window);
        cfg.cell_width = f32::from(metrics.width) as u16;
        cfg.cell_height = f32::from(metrics.height) as u16;
        log::info!(
            "[lazy] spawning deferred shell at {}",
            crate::mem::uptime_label()
        );
        self.start_session(cfg, cx);
    }

    /// Creates the shell **off the UI thread**. `CreateProcessW` of an app-execution alias (the
    /// Microsoft Store `pwsh`, `wt`...) waits inside COM with a nested message loop, which
    /// dispatches `WM_PAINT` to our window while gpui still holds the `App` borrow of the entity
    /// being built: gpui then logged "RefCell already borrowed" and skipped that frame (once at
    /// startup, once per new tab). On a worker thread nothing of ours is re-entered.
    fn start_session(&mut self, cfg: SessionConfig, cx: &mut Context<Self>) {
        let program = cfg.program.clone();
        let (cols, rows) = (cfg.cols, cfg.rows);
        let mut env = cx
            .try_global::<TermEnv>()
            .map(|e| e.0.clone())
            .unwrap_or_default();
        if !env.iter().any(|(k, _)| k == "SELACHI_PSRL_COLORS") {
            env.push(("SELACHI_PSRL_COLORS".to_string(), psrl_colors(&self.theme)));
        }
        // The profile's variables win over the app's.
        for (k, v) in &self.profile_env {
            env.retain(|(name, _)| name != k);
            env.push((k.clone(), v.clone()));
        }
        log::debug!(
            "spawning with job {:?}",
            self.job.as_ref().map(|j| (j.owner, j.handle))
        );
        let options = spawn_options(env, self.job.as_ref().map(|j| j.handle), self.tab_id);
        self.starting = true;
        let spawn = cx
            .background_executor()
            .spawn(async move { Session::spawn_with_options(cfg, options) });
        self._start = Some(cx.spawn(async move |this, cx| {
            let result = spawn.await;
            this.update(cx, |view, cx| {
                view.finish_start(result, &program, (cols, rows), cx)
            })
            .ok();
        }));
    }

    /// The shell exists (or failed): wire it up, flush what was typed meanwhile, repaint.
    fn finish_start(
        &mut self,
        result: Result<
            (
                Session,
                futures::channel::mpsc::UnboundedReceiver<SessionEvent>,
            ),
            term_core::TermError,
        >,
        program: &str,
        (cols, rows): (u16, u16),
        cx: &mut Context<Self>,
    ) {
        let view = self;
        view.starting = false;
        view._start = None;
        if view.closed {
            return; // the tab was closed while the shell started: dropping the session ends it
        }
        match result {
            Ok((session, mut rx)) => {
                // The shell is in the job already: record it as the owner's root process. When
                // Windows refused the job (the Microsoft Store `pwsh`) the owner is tracked by
                // process tree instead (`proc_svc::TrackingMode::TreeOnly`).
                let attachment = session.job_attachment();
                if let (Some(job), Some(pid)) = (&view.job, session.pid()) {
                    let mut tracker = job.tracker.lock().unwrap_or_else(|p| p.into_inner());
                    let result = if matches!(
                        attachment,
                        JobAttachment::AssignFailed | JobAttachment::None
                    ) {
                        log::info!(
                            "shell pid {pid} has no job ({attachment:?}): tracking its process tree"
                        );
                        tracker.register_root_untracked_job(job.owner, pid)
                    } else {
                        tracker.register_root(job.owner, pid)
                    };
                    if let Err(e) = result {
                        log::warn!("could not register the shell (pid {pid}) as a root: {e}");
                    }
                }
                log::info!("shell job attachment: {attachment:?}");
                log::info!(
                    "[startup] spawned {program} (pid {:?}) at {cols}x{rows}, {} since process start",
                    session.pid(),
                    crate::mem::uptime_label()
                );
                view.session = Some(session);
                if let Some(origin) = view.queued_origin.take()
                    && let Some(session) = &view.session
                {
                    session.mark_next_command(origin);
                }
                // One repaint per batch: Wakeup is coalesced by term_core until the next snapshot.
                view._pump = Some(cx.spawn(async move |this, cx| {
                    while let Some(event) = rx.next().await {
                        if this
                            .update(cx, |view, cx| view.on_session_event(event, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
                let queued = std::mem::take(&mut view.queued);
                view.send(queued, cx);
                cx.notify();
            }
            Err(e) => {
                log::error!("failed to spawn shell: {e}");
                // A profile that exists but does not start (a broken alias, no rights): the
                // automatic shell opens instead, so the tab is never dead.
                if let Some((fallback, args)) = view.fallback.take() {
                    view.hint = Some(
                        format!("No se pudo iniciar «{program}»: se abrió {fallback} en su lugar.")
                            .into(),
                    );
                    view.shell_name = fallback
                        .strip_suffix(".exe")
                        .unwrap_or(&fallback)
                        .to_string()
                        .into();
                    view.profile_env.clear();
                    let cfg = SessionConfig {
                        program: fallback,
                        args,
                        cwd: view.cwd.clone(),
                        cols,
                        rows,
                        cell_width: view.metrics.get().map_or(8, |m| f32::from(m.width) as u16),
                        cell_height: view
                            .metrics
                            .get()
                            .map_or(16, |m| f32::from(m.height) as u16),
                        palette: palette_from(&view.theme.terminal),
                        scrollback: TermSettings::current(cx).scrollback_lines(),
                    };
                    view.start_session(cfg, cx);
                    cx.notify();
                    return;
                }
                view.spawn_error = Some(format!("No se pudo iniciar {program}: {e}").into());
                cx.notify();
            }
        }
    }

    /// Drops the session (kills the shell, stops its threads). The view stays as an inert surface.
    pub fn shutdown(&mut self) {
        self.closed = true;
        self.session = None;
        self._pump = None;
        self._start = None;
    }

    /// Applies a new theme: the terminal palette is swapped in the session (re-resolved on the
    /// next snapshot) and the view repaints; the row cache is invalidated by its epoch.
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        // A new font, size or line height changes the cell: it is measured again on the next paint
        // and the element resizes the PTY grid to the new cell count.
        if self.theme.typography != theme.typography {
            self.metrics.set(None);
        }
        self.theme = theme;
        if let Some(session) = &self.session {
            session.set_palette(palette_from(&theme.terminal));
        }
        cx.notify();
    }

    fn on_session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Wakeup => {
                if !self.got_output {
                    self.got_output = true;
                    log::info!(
                        "[startup] first PTY output at {} since process start",
                        crate::mem::uptime_label()
                    );
                }
                cx.notify();
            }
            // The breadcrumb shows the cwd (OSC 7), not the window title.
            SessionEvent::Title(_) | SessionEvent::Bell => {}
            SessionEvent::Cwd(path) => {
                if self.cwd.as_deref() != Some(path.as_path()) {
                    self.cwd = Some(path.clone());
                    cx.emit(TerminalEvent::CwdChanged(path));
                    cx.notify();
                }
            }
            // The block events below carry the same information (and also cover commands that
            // never reported `D`), so the tab's status is driven by them.
            SessionEvent::CommandFinished { exit_code } => {
                log::debug!("command finished (exit code {exit_code:?})");
            }
            SessionEvent::BlockStarted(_) => {
                self.refresh_blocks();
                cx.emit(TerminalEvent::CommandStarted);
                cx.notify();
            }
            SessionEvent::BlockFinished { id, exit_code, .. } => {
                self.refresh_blocks();
                cx.notify();
                cx.emit(TerminalEvent::CommandFinished(exit_code));
                let block = self
                    .session
                    .as_ref()
                    .and_then(|s| s.blocks().into_iter().find(|b| b.id == id));
                if let Some(block) = block {
                    cx.emit(TerminalEvent::BlockFinished(block));
                }
            }
            SessionEvent::Exit => {
                log::info!("shell exited");
                self.exited = true;
                cx.notify();
            }
        }
    }
}
