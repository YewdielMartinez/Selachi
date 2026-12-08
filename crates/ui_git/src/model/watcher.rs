//! Discovery, the OS watcher and the debounced refresh of [`GitModel`]: the panel reads the
//! repository when it is shown, again when the watcher says something changed or one of our own
//! operations finished, and never on a timer.
//!
//! Moved out of `model.rs`; see its cost model.

use std::path::Path;
use std::sync::Arc;

use futures::StreamExt;
use git_svc::Repo;
use gpui::Context;

use super::{DiffSlot, DiffState, GitModel, Load, WATCH_DEBOUNCE};
use crate::data::{self, DiffTarget, GitData};

impl GitModel {
    pub(super) fn deactivate(&mut self) {
        self.watch = None;
        self.watch_task = None;
        self.watch_pending = false;
        self.refresh_task = None;
        self.refresh.reset();
        self.diff_task = None;
        self.explore.cancel();
        if matches!(
            self.diff,
            Some(DiffSlot {
                state: DiffState::Loading,
                ..
            })
        ) {
            self.diff = None;
        }
    }

    pub(super) fn activate(&mut self, cx: &mut Context<Self>) {
        self.ensure_project_repos(cx);
        if self.repo.is_some() {
            self.refresh(true, cx);
            self.start_watch(cx);
        } else {
            self.discover(cx);
        }
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.target_dir().map(Path::to_path_buf) else {
            self.load = Load::NoRoot;
            return;
        };
        if matches!(self.load, Load::Discovering) {
            return;
        }
        self.load = Load::Discovering;
        cx.notify();
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { Repo::discover(&dir) })
                .await;
            let _ = this.update(cx, |m, cx| m.discovered(epoch, found, cx));
        })
        .detach();
    }

    fn discovered(
        &mut self,
        epoch: u64,
        found: git_svc::Result<Option<Repo>>,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.epoch {
            return;
        }
        match found {
            Ok(Some(repo)) => {
                self.repo = Some(repo);
                self.load = Load::Loading;
                if self.visible {
                    self.refresh(true, cx);
                    self.start_watch(cx);
                }
            }
            Ok(None) => {
                self.load = Load::NotARepo;
                self.auto_pick_single(cx);
            }
            Err(e) => self.load = Load::Failed(e.to_string()),
        }
        cx.notify();
    }

    // ----- watcher -----------------------------------------------------------------------

    fn start_watch(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if self.watch.is_some() || self.watch_pending || !self.visible {
            return;
        }
        self.watch_pending = true;
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            // Setting the OS watches walks the top-level directories: keep it off the UI thread.
            let started = cx
                .background_executor()
                .spawn(async move { repo.watch(WATCH_DEBOUNCE) })
                .await;
            let Ok(Some(mut rx)) = this.update(cx, |m, _| {
                m.watch_pending = false;
                if epoch != m.epoch || !m.visible {
                    return None;
                }
                match started {
                    Ok((handle, rx)) => {
                        m.watch = Some(handle);
                        m.stats.watcher_starts += 1;
                        Some(rx)
                    }
                    Err(_) => None,
                }
            }) else {
                return;
            };
            let _ = this.update(cx, |m, cx| {
                m.watch_task = Some(cx.spawn(async move |this, cx| {
                    while rx.next().await.is_some() {
                        if this.update(cx, |m, cx| m.refresh(false, cx)).is_err() {
                            break;
                        }
                    }
                }));
            });
        })
        .detach();
    }

    // ----- refresh -----------------------------------------------------------------------

    /// Reads the repository again (`full` also re-reads the commit log). One read in flight, one
    /// queued. No-op while hidden.
    pub fn refresh(&mut self, full: bool, cx: &mut Context<Self>) {
        if !self.visible || self.repo.is_none() {
            return;
        }
        if self.refresh.request(full) {
            self.spawn_refresh(full, cx);
        }
    }

    fn spawn_refresh(&mut self, full: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let prev = self.data.clone();
        let epoch = self.epoch;
        self.stats.reads += 1;
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { data::load(&repo, prev.as_deref(), full) })
                .await;
            let _ = this.update(cx, |m, cx| m.apply_data(epoch, loaded, cx));
        }));
    }

    fn apply_data(&mut self, epoch: u64, loaded: Result<GitData, String>, cx: &mut Context<Self>) {
        if epoch != self.epoch {
            return;
        }
        let mut changed = false;
        match loaded {
            Ok(d) => {
                if self.data.as_deref() != Some(&d) {
                    self.data = Some(Arc::new(d));
                    changed = true;
                }
                if self.load != Load::Ready {
                    self.load = Load::Ready;
                    changed = true;
                }
            }
            Err(e) => {
                let failed = Load::Failed(e);
                if self.load != failed {
                    self.load = failed;
                    changed = true;
                }
            }
        }
        if changed {
            self.data_changed(cx);
            self.branch_maybe_changed(cx);
            self.explore_data_changed(cx);
            cx.notify();
        }
        match self.refresh.finish() {
            Some(full) if self.visible => self.spawn_refresh(full, cx),
            Some(_) => self.refresh.reset(),
            None => {}
        }
    }

    /// The data changed: keep the open diff / checkpoint view honest.
    fn data_changed(&mut self, cx: &mut Context<Self>) {
        let (Some(data), Some(slot)) = (self.data.clone(), self.diff.as_ref()) else {
            self.drop_missing_checkpoint_view();
            return;
        };
        if let DiffTarget::Working { section, path } = &slot.target {
            if !crate::sections::contains(&data.status, *section, path) {
                self.diff = None;
                self.diff_task = None;
            } else {
                let target = slot.target.clone();
                self.load_diff(target, cx);
            }
        }
        self.drop_missing_checkpoint_view();
    }

    fn drop_missing_checkpoint_view(&mut self) {
        if let (Some(view), Some(data)) = (&self.checkpoint_view, &self.data)
            && !data.checkpoints.iter().any(|c| c.id == view.id)
        {
            self.checkpoint_view = None;
            if matches!(
                self.diff,
                Some(DiffSlot {
                    target: DiffTarget::Checkpoint { .. },
                    ..
                })
            ) {
                self.diff = None;
            }
        }
    }
}
