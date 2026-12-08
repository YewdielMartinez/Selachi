//! The repositories of the project folder: the "repository switcher" of the panel.
//!
//! A project folder is often not "the" repository: `C:\work` may hold `api` and `web`, or a
//! repository may hold nested repositories and submodules. When the panel is shown, the folder
//! is scanned once ([`git_svc::project_repos`]: [`git_svc::DEFAULT_SCAN_DEPTH`] levels, skipping
//! `node_modules` and `target`) on the background executor. The result feeds a switcher in the
//! header, and, when the folder is not a repository itself, a list in place of the "not a
//! repository" dead end. Picking a repository retargets the whole panel (status, history, graph,
//! branches follow it) and is remembered per project folder for the rest of the session; the host
//! can keep it across sessions through [`GitPanelEvent::RepoPicked`] and
//! [`GitModel::remember_repo`].
//!
//! No timers: the scan runs when the panel is shown for a folder it has not scanned yet, and on
//! the switcher's refresh button.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, Task};

use super::{GitModel, GitPanelEvent, Load};
use crate::data;

/// What the model knows about the repositories of the host's project folder.
#[derive(Default)]
pub struct ProjectRepos {
    /// Repositories found under the project folder (the one containing it first).
    pub list: Arc<Vec<PathBuf>>,
    /// The folder `list` was scanned for. `None` = not scanned yet.
    scanned_for: Option<PathBuf>,
    scanning: bool,
    /// Project folder -> the repository picked in it.
    picked: HashMap<PathBuf, PathBuf>,
    task: Option<Task<()>>,
}

impl GitModel {
    /// The repositories of the project folder, as last scanned.
    pub fn project_repos(&self) -> &Arc<Vec<PathBuf>> {
        &self.project.list
    }

    /// The scan is running.
    pub fn project_repos_scanning(&self) -> bool {
        self.project.scanning
    }

    /// The host restores a choice of an earlier session (`project` folder -> `repo`). Takes effect
    /// the next time `project` becomes the panel's root (or right away when it is the current one
    /// and nothing was picked yet).
    pub fn remember_repo(&mut self, project: PathBuf, repo: PathBuf, cx: &mut Context<Self>) {
        let current = self
            .host_root
            .as_deref()
            .is_some_and(|h| data::same_path(h, &project));
        self.project.picked.insert(project, repo.clone());
        if current && self.override_root.is_none() {
            self.override_root = Some(repo);
            self.retarget(cx);
        }
    }

    /// The remembered choice for a project folder.
    pub(super) fn picked_for(&self, project: &PathBuf) -> Option<PathBuf> {
        self.project.picked.get(project).cloned()
    }

    /// Forgets the list of the previous folder (a new host root).
    pub(super) fn reset_project_repos(&mut self) {
        self.project.list = Arc::new(Vec::new());
        self.project.scanned_for = None;
        self.project.scanning = false;
        self.project.task = None;
    }

    /// Scans the project folder when that was not done yet (the panel is shown).
    pub(super) fn ensure_project_repos(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.host_root.clone() else {
            return;
        };
        if self.project.scanned_for.as_ref() == Some(&dir) || self.project.scanning {
            return;
        }
        self.scan_project_repos(dir, cx);
    }

    /// The switcher's refresh: scans again.
    pub fn reload_project_repos(&mut self, cx: &mut Context<Self>) {
        if let Some(dir) = self.host_root.clone() {
            self.scan_project_repos(dir, cx);
        }
    }

    fn scan_project_repos(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.project.scanning = true;
        let key = dir.clone();
        self.project.task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { git_svc::project_repos(&dir) })
                .await;
            let _ = this.update(cx, |m, cx| m.finish_project_scan(key, found, cx));
        }));
        cx.notify();
    }

    fn finish_project_scan(&mut self, dir: PathBuf, found: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.host_root.as_ref() != Some(&dir) {
            return;
        }
        self.project.scanning = false;
        self.project.scanned_for = Some(dir);
        self.project.task = None;
        if *self.project.list != found {
            self.project.list = Arc::new(found);
        }
        self.auto_pick_single(cx);
        cx.notify();
    }

    /// A folder that is not a repository but holds exactly one: that one is the repository.
    pub(super) fn auto_pick_single(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.load, Load::NotARepo) || self.override_root.is_some() {
            return;
        }
        if let [only] = self.project.list.as_slice() {
            let only = only.clone();
            self.pick_repo(only, cx);
        }
    }

    /// Picks a repository of the project folder: the panel (status, history, graph) follows it.
    /// Remembered for this project folder.
    pub fn pick_repo(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.root().is_some_and(|r| data::same_path(r, &path)) {
            return;
        }
        if let Some(project) = self.host_root.clone() {
            self.project.picked.insert(project.clone(), path.clone());
            cx.emit(GitPanelEvent::RepoPicked {
                project,
                path: path.clone(),
            });
        }
        self.override_root = Some(path);
        self.retarget(cx);
    }
}
