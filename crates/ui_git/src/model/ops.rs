//! The operation queue of [`GitModel`]: quiet operations run at once, sensitive ones wait for
//! the confirmation card, `.gitignore` additions that hit a tracked file ask first, and a failed
//! network operation can be retried in the terminal.
//!
//! Moved out of `model.rs`.

use std::path::{Path, PathBuf};

use git_svc::GitignoreMode;
use gpui::Context;

use super::{ExecMode, GitModel, GitPanelEvent, GitignoreConfirm, OpFinished};
use crate::cmd::GitOp;
use crate::data;
use crate::gate::{Gate, Outcome, Step};
use crate::pr::{self, PrTrigger};

impl GitModel {
    // ----- operations --------------------------------------------------------------------

    /// Asks for `op`. Quiet operations (stage, unstage, fetch, create checkpoint...) run at once;
    /// sensitive ones compute their preflight and wait on the card for [`GitModel::confirm`].
    pub fn request(&mut self, op: GitOp, cx: &mut Context<Self>) {
        if self.read_only {
            self.quiet_error = Some("Solo lectura: esta vista no modifica el repositorio".into());
            cx.notify();
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if let Err(e) = op.validate() {
            self.quiet_error = Some(e);
            cx.notify();
            return;
        }
        self.quiet_error = None;
        self.gate_epoch += 1;
        let epoch = self.gate_epoch;
        match self.gate.begin_with(op, epoch, self.confirm_sensitive) {
            Step::Run(op) => self.enqueue(op, cx),
            Step::Release(op) => self.release(op, cx),
            Step::Busy => {}
            Step::Preflight { op, epoch } => {
                let model_epoch = self.epoch;
                cx.spawn(async move |this, cx| {
                    let review = cx
                        .background_executor()
                        .spawn(async move { data::preflight(&repo, &op) })
                        .await;
                    let _ = this.update(cx, |m, cx| {
                        if model_epoch == m.epoch {
                            m.gate.preflight_ready(epoch, review);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// "Confirmar": releases the operation the card shows. Does nothing when no card is showing
    /// or the review is blocked.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.gate.confirm() else {
            return;
        };
        self.release(op, cx);
        cx.notify();
    }

    /// Runs an operation the gate released (confirmed on the card, or skipped by
    /// `[git] confirm_sensitive = false`): in the terminal when that is the mode, else in the
    /// background.
    fn release(&mut self, op: GitOp, cx: &mut Context<Self>) {
        if self.exec_mode == ExecMode::Terminal && !op.argv_steps().is_empty() {
            for argv in op.argv_steps() {
                self.emit_terminal(argv, cx);
            }
            let line = op
                .argv_steps()
                .iter()
                .map(|a| a.join(" "))
                .collect::<Vec<_>>()
                .join(" && ");
            self.gate.finished(
                op.clone(),
                Outcome {
                    ok: true,
                    summary: "Enviado a la terminal".into(),
                    detail: line,
                    retry: None,
                },
            );
            cx.emit(OpFinished { op, ok: true });
            self.refresh(true, cx);
        } else {
            self.enqueue(op, cx);
        }
    }

    /// "Commitear igualmente": lifts the secret block of the card after an explicit click, so
    /// the (still required) "Confirmar" can run the commit.
    pub fn override_secrets(&mut self, cx: &mut Context<Self>) {
        if let Gate::Confirm { review, .. } = &mut self.gate
            && !review.secrets.is_empty()
            && !review.secret_override
        {
            review.secret_override = true;
            review.sync_secret_block();
            cx.notify();
        }
    }

    /// "Ignorar este": writes the finding to `.selachi/secrets-allow.toml` and removes it from
    /// the card.
    pub fn allow_secret(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        let finding = match &self.gate {
            Gate::Confirm { review, .. } => match review.secrets.get(index) {
                Some(f) => f.clone(),
                None => return,
            },
            _ => return,
        };
        if secrets_core::allow_finding(&root, &finding).is_err() {
            return;
        }
        if let Gate::Confirm { review, .. } = &mut self.gate {
            review.allow_secret_at(index);
        }
        cx.notify();
    }

    /// "Cancelar" / dismisses the banner and the quiet error.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.gate.cancel();
        self.quiet_error = None;
        cx.notify();
    }

    // ----- .gitignore --------------------------------------------------------------------

    /// Asks to add `path` to the repository's `.gitignore` with `mode`. Tracked paths do not run
    /// yet: the panel shows the "¿dejar de seguirlo también?" card first
    /// ([`GitModel::confirm_gitignore`] or [`GitModel::cancel_gitignore`]).
    pub fn request_add_to_gitignore(
        &mut self,
        path: PathBuf,
        mode: GitignoreMode,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            self.quiet_error = Some("Solo lectura: esta vista no modifica el repositorio".into());
            cx.notify();
            return;
        }
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        let abs = if path.is_absolute() {
            path
        } else {
            root.join(path)
        };
        let target = match mode {
            GitignoreMode::Folder => git_svc::gitignore::folder_of(&abs).unwrap_or(abs),
            _ => abs,
        };
        if data::same_path(&target, &root) {
            self.quiet_error = Some("No se puede ignorar la raíz del repositorio".into());
            cx.notify();
            return;
        }
        self.quiet_error = None;
        self.gitignore_confirm = None;
        let epoch = self.epoch;
        let for_check = (root, target.clone());
        cx.spawn(async move |this, cx| {
            let (root, check) = for_check;
            let tracked = cx
                .background_executor()
                .spawn(async move { git_svc::gitignore::is_tracked(&root, &check) })
                .await;
            let _ = this.update(cx, |m, cx| {
                if m.epoch != epoch {
                    return;
                }
                match tracked {
                    Ok(true) => {
                        m.gitignore_confirm = Some(GitignoreConfirm { path: target, mode });
                        cx.notify();
                    }
                    Ok(false) => m.run_gitignore(target, mode, false, cx),
                    Err(e) => {
                        m.quiet_error = Some(e.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// "Añadir y dejar de seguir" (`untrack = true`) or "Solo añadir" of the confirmation card.
    pub fn confirm_gitignore(&mut self, untrack: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.gitignore_confirm.take() else {
            return;
        };
        self.run_gitignore(pending.path, pending.mode, untrack, cx);
    }

    /// "Cancelar" of the confirmation card.
    pub fn cancel_gitignore(&mut self, cx: &mut Context<Self>) {
        if self.gitignore_confirm.take().is_some() {
            cx.notify();
        }
    }

    fn run_gitignore(
        &mut self,
        path: PathBuf,
        mode: GitignoreMode,
        untrack: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        self.gitignore_confirm = None;
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    git_svc::gitignore::add(&root, &path, mode)?;
                    if untrack {
                        git_svc::gitignore::untrack(&root, &path)?;
                    }
                    Ok::<(), git_svc::Error>(())
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if m.epoch != epoch {
                    return;
                }
                match result {
                    Ok(()) => m.refresh(true, cx),
                    Err(e) => m.quiet_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn enqueue(&mut self, op: GitOp, cx: &mut Context<Self>) {
        self.queue.push_back(op);
        self.pump(cx);
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        if self.exec_busy {
            return;
        }
        let (Some(op), Some(repo)) = (self.queue.pop_front(), self.repo.clone()) else {
            return;
        };
        self.exec_busy = true;
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let for_run = op.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move { data::execute(&repo, &for_run) })
                .await;
            let _ = this.update(cx, |m, cx| m.finished(epoch, op, outcome, cx));
        })
        .detach();
    }

    fn finished(&mut self, epoch: u64, op: GitOp, outcome: Outcome, cx: &mut Context<Self>) {
        if epoch != self.epoch {
            return;
        }
        self.exec_busy = false;
        let ok = outcome.ok;
        let summary = outcome.summary.clone();
        if !self.gate.finished(op.clone(), outcome) && !ok {
            self.quiet_error = Some(summary);
        }
        cx.emit(OpFinished { op: op.clone(), ok });
        if pr::refresh_after(&op, ok) {
            self.refresh_pr(PrTrigger::AfterPush, cx);
        }
        // History changes with everything except plain staging.
        let full = !matches!(
            op,
            GitOp::Stage(_)
                | GitOp::Unstage { .. }
                | GitOp::StageAll
                | GitOp::UnstageAll { .. }
                | GitOp::StageHunk { .. }
        );
        if let GitOp::StageHunk { path, .. } = &op
            && let Some(target) = self
                .diff
                .as_ref()
                .map(|s| s.target.clone())
                .filter(|t| t.path() == path)
        {
            // The open diff must show the hunks that are left, whether or not the status moved.
            self.load_diff(target, cx);
        }
        if matches!(
            op,
            GitOp::StashSave { .. }
                | GitOp::StashApply { .. }
                | GitOp::StashPop { .. }
                | GitOp::StashDrop { .. }
        ) && self.stash != super::StashView::Idle
        {
            self.load_stashes(cx);
        }
        if ok && full {
            self.explore_stale(cx);
        }
        self.refresh(full, cx);
        self.pump(cx);
        cx.notify();
    }

    fn emit_terminal(&mut self, argv: Vec<String>, cx: &mut Context<Self>) {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        cx.emit(GitPanelEvent::RunInTerminal { argv, cwd: root });
    }

    /// "Reintentar en la terminal" of a failed network operation.
    pub fn retry_in_terminal(&mut self, cx: &mut Context<Self>) {
        let argv = match &self.gate {
            Gate::Done {
                outcome: Outcome {
                    retry: Some(argv), ..
                },
                ..
            } => argv.clone(),
            _ => return,
        };
        self.emit_terminal(argv, cx);
        self.gate.cancel();
        cx.notify();
    }
}
