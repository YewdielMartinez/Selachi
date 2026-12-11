//! The stash section of [`GitModel`]: the list is read with `git stash list` only when the user
//! opens or refreshes the section (and after one of its own operations), never on a timer. Save,
//! apply, pop and drop are [`GitOp`]s, so they share the queue, the read-only guard and the
//! confirmation card (drop) of every other operation.

use std::sync::Arc;

use git_svc::StashEntry;
use gpui::Context;

use super::GitModel;
use crate::cmd::GitOp;

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum StashView {
    /// The section was never opened: nothing was read.
    #[default]
    Idle,
    Loading,
    Ready(Arc<Vec<StashEntry>>),
    Failed(String),
}

impl GitModel {
    pub fn stash_view(&self) -> &StashView {
        &self.stash
    }

    /// `git stash list` runs issued so far (tests: proves there is no polling).
    pub fn stash_reads(&self) -> u32 {
        self.stash_reads
    }

    /// Opening the section: reads the list the first time (a no-op afterwards).
    pub fn ensure_stashes(&mut self, cx: &mut Context<Self>) {
        if self.stash == StashView::Idle {
            self.load_stashes(cx);
        }
    }

    /// "Actualizar": reads the list now.
    pub fn load_stashes(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        // A refresh keeps the old list on screen.
        if !matches!(self.stash, StashView::Ready(_)) {
            self.stash = StashView::Loading;
        }
        self.stash_reads += 1;
        cx.notify();
        let epoch = self.epoch;
        self.stash_task = Some(cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move { repo.stash_list().map_err(|e| e.to_string()) })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                m.stash = match list {
                    Ok(l) => StashView::Ready(Arc::new(l)),
                    Err(e) => StashView::Failed(e),
                };
                cx.notify();
            });
        }));
    }

    pub(super) fn reset_stash(&mut self) {
        self.stash = StashView::Idle;
        self.stash_task = None;
    }

    /// "Guardar": `git stash push` with the optional message.
    pub fn stash_save(&mut self, message: &str, untracked: bool, cx: &mut Context<Self>) {
        let op = GitOp::StashSave {
            message: message.trim().to_owned(),
            untracked,
        };
        self.request(op, cx);
    }

    /// "Aplicar" (`pop = false`, the stash stays) or "Aplicar y quitar" of `entry`.
    pub fn stash_apply(&mut self, entry: &StashEntry, pop: bool, cx: &mut Context<Self>) {
        let (index, hash) = (entry.index, entry.hash.clone());
        let op = if pop {
            GitOp::StashPop { index, hash }
        } else {
            GitOp::StashApply { index, hash }
        };
        self.request(op, cx);
    }

    /// "Eliminar…": shows the confirmation card; nothing is deleted until "Confirmar".
    pub fn stash_drop(&mut self, entry: &StashEntry, cx: &mut Context<Self>) {
        let op = GitOp::StashDrop {
            index: entry.index,
            hash: entry.hash.clone(),
        };
        self.request(op, cx);
    }
}
