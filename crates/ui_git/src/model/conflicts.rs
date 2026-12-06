//! The "Resolver conflictos" view: the operation in progress, the blocks of one conflicted file,
//! resolving a block with one side (or with the agent) and finishing or aborting the operation.
//!
//! All I/O runs on the background executor; nothing is read or written while the view is closed.

use std::path::PathBuf;

use git_svc::{Choice, ConflictBlock, ConflictOperation, OperationState};
use gpui::Context;

use super::{GitModel, GitPanelEvent};

/// Context lines shown before and after a block when it is sent to the agent.
pub const CONFLICT_CONTEXT_LINES: usize = 20;

/// One conflicted file in the resolution view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictState {
    pub path: PathBuf,
    /// The file as it is on disk (with its markers).
    pub text: String,
    pub blocks: Vec<ConflictBlock>,
    pub operation: Option<OperationState>,
    pub loading: bool,
    pub busy: bool,
    /// `git add` already ran for this file.
    pub resolved: bool,
    pub error: Option<String>,
}

impl ConflictState {
    /// The file's line ending.
    pub fn eol(&self) -> &'static str {
        match self.text.find('\n') {
            Some(i) if i > 0 && self.text.as_bytes()[i - 1] == b'\r' => "\r\n",
            _ => "\n",
        }
    }

    /// "Merge en curso: feature → main" and friends; what the header shows.
    pub fn operation_label(&self) -> String {
        let Some(op) = &self.operation else {
            return "Conflictos en curso".to_owned();
        };
        let ours = op.ours.as_deref().unwrap_or("HEAD");
        let theirs = op.theirs.as_deref().unwrap_or("la otra rama");
        match op.kind {
            ConflictOperation::Merge => format!("Merge en curso: {theirs} → {ours}"),
            ConflictOperation::Rebase => format!("Rebase en curso: {theirs} sobre {ours}"),
            ConflictOperation::RebaseApply => format!("Aplicando parches: {theirs} sobre {ours}"),
            ConflictOperation::CherryPick => {
                format!("Cherry-pick en curso: {theirs} sobre {ours}")
            }
        }
    }

    /// The branch (or revision) shown as "Lo mío".
    pub fn ours_side(&self, block: &ConflictBlock) -> String {
        let label = block.ours_label.trim();
        if label.is_empty() || label == "HEAD" {
            self.operation
                .as_ref()
                .and_then(|o| o.ours.clone())
                .unwrap_or_else(|| "HEAD".to_owned())
        } else {
            label.to_owned()
        }
    }

    /// The branch (or revision) shown as "Lo suyo".
    pub fn theirs_side(&self, block: &ConflictBlock) -> String {
        let label = block.theirs_label.trim();
        if label.is_empty() {
            self.operation
                .as_ref()
                .and_then(|o| o.theirs.clone())
                .unwrap_or_else(|| "la otra rama".to_owned())
        } else {
            label.to_owned()
        }
    }
}

impl GitModel {
    /// The conflict being resolved, if the view is open.
    pub fn conflict(&self) -> Option<&ConflictState> {
        self.conflict.as_ref()
    }

    /// Opens the resolution view for a conflicted file (relative to the repository root).
    pub fn open_conflict(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let epoch = self.epoch;
        let wanted = path.clone();
        let for_read = path.clone();
        self.conflict = Some(ConflictState {
            path,
            text: String::new(),
            blocks: Vec::new(),
            operation: None,
            loading: true,
            busy: false,
            resolved: false,
            error: None,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let operation = repo.conflict_operation().ok().flatten();
                    let text = repo.conflict_text(&for_read)?;
                    Ok::<_, git_svc::Error>((operation, text))
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                let Some(view) = m.conflict.as_mut().filter(|v| v.path == wanted) else {
                    return;
                };
                view.loading = false;
                match loaded {
                    Ok((operation, text)) => {
                        view.blocks = git_svc::parse_conflicts(&text);
                        view.operation = operation;
                        view.text = text;
                        view.error = None;
                    }
                    Err(e) => view.error = Some(format!("No se pudo leer el conflicto: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Back to the changes list.
    pub fn close_conflict(&mut self, cx: &mut Context<Self>) {
        if self.conflict.take().is_some() {
            cx.notify();
        }
    }

    /// "Quedarme con lo mío" / "Con lo suyo" / "Ambos": rewrites that block on disk and reloads.
    pub fn resolve_block(&mut self, index: usize, choice: Choice, cx: &mut Context<Self>) {
        let Some(view) = self.conflict.clone() else {
            return;
        };
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if view.loading || view.busy {
            return;
        }
        if let Some(v) = self.conflict.as_mut() {
            v.busy = true;
            v.error = None;
        }
        cx.notify();
        let epoch = self.epoch;
        let path = view.path;
        let for_resolve = path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    repo.resolve_conflict(&for_resolve, index, &choice)?;
                    let text = repo.conflict_text(&for_resolve)?;
                    Ok::<_, git_svc::Error>((git_svc::parse_conflicts(&text), text))
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                let Some(view) = m.conflict.as_mut().filter(|v| v.path == path) else {
                    return;
                };
                view.busy = false;
                match result {
                    Ok((blocks, text)) => {
                        view.blocks = blocks;
                        view.text = text;
                        view.resolved = false;
                        view.error = None;
                    }
                    Err(e) => view.error = Some(format!("No se pudo resolver el bloque: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "Resolver con agente": sends the block, 20 context lines and the two branch names.
    pub fn resolve_with_agent(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(view) = self.conflict.clone() else {
            return;
        };
        let Some(block) = view.blocks.get(index).cloned() else {
            return;
        };
        cx.emit(GitPanelEvent::AskAgent {
            context_markdown: conflict_markdown(&view, &block),
        });
    }

    /// "Marcar resuelto" (`git add`); only when no block is left.
    pub fn mark_resolved(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.conflict.clone() else {
            return;
        };
        if view.resolved {
            return;
        }
        if !view.blocks.is_empty() {
            if let Some(v) = self.conflict.as_mut() {
                v.error = Some(format!(
                    "Aún quedan {} bloques de conflicto en este archivo",
                    view.blocks.len()
                ));
            }
            cx.notify();
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if view.busy {
            return;
        }
        if let Some(v) = self.conflict.as_mut() {
            v.busy = true;
            v.error = None;
        }
        cx.notify();
        let epoch = self.epoch;
        let path = view.path;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { repo.mark_resolved(&path) })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                match result {
                    Ok(()) => {
                        if let Some(v) = m.conflict.as_mut() {
                            v.busy = false;
                            v.resolved = true;
                            v.error = None;
                        }
                        m.refresh(true, cx);
                    }
                    Err(e) => {
                        if let Some(v) = m.conflict.as_mut() {
                            v.busy = false;
                            v.error = Some(format!("No se pudo marcar como resuelto: {e}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "Continuar" the merge / rebase / cherry-pick.
    pub fn continue_conflict(&mut self, cx: &mut Context<Self>) {
        self.finish_conflict(true, cx);
    }

    /// "Abortar" the merge / rebase / cherry-pick.
    pub fn abort_conflict(&mut self, cx: &mut Context<Self>) {
        self.finish_conflict(false, cx);
    }

    fn finish_conflict(&mut self, cont: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if let Some(v) = self.conflict.as_mut() {
            if v.busy {
                return;
            }
            v.busy = true;
            v.error = None;
        } else {
            return;
        }
        cx.notify();
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if cont {
                        repo.continue_conflict()
                    } else {
                        repo.abort_conflict()
                    }
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                match result {
                    Ok(()) => {
                        m.conflict = None;
                        m.refresh(true, cx);
                    }
                    Err(e) => {
                        if let Some(v) = m.conflict.as_mut() {
                            v.busy = false;
                            v.error = Some(if cont {
                                format!("No se pudo continuar la operación: {e}")
                            } else {
                                format!("No se pudo abortar la operación: {e}")
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Markdown for "Resolver con agente": both sides, the base when present, the file around the
/// block and the branch names.
fn conflict_markdown(view: &ConflictState, block: &ConflictBlock) -> String {
    let mut out = format!(
        "## Conflicto en `{}`\n\n{}\n\nLado mío ({}):\n```text\n{}\n```\n\nLado suyo ({}):\n```text\n{}\n```\n",
        view.path.display(),
        view.operation_label(),
        view.ours_side(block),
        block.ours.trim_end(),
        view.theirs_side(block),
        block.theirs.trim_end(),
    );
    if let Some(base) = &block.base {
        out.push_str(&format!(
            "\nBase ({}):\n```text\n{}\n```\n",
            block
                .base_label
                .as_deref()
                .filter(|l| !l.is_empty())
                .unwrap_or("ancestro común"),
            base.trim_end()
        ));
    }
    let lines: Vec<&str> = view.text.split_inclusive('\n').collect();
    let from = block.lines.start.saturating_sub(CONFLICT_CONTEXT_LINES);
    let to = (block.lines.end + CONFLICT_CONTEXT_LINES).min(lines.len());
    let context: String = lines[from..to].concat();
    out.push_str(&format!(
        "\nContexto ({} líneas alrededor):\n```text\n{}\n```\n",
        CONFLICT_CONTEXT_LINES,
        context.trim_end()
    ));
    out.push_str(
        "\nNecesito resolver este conflicto conservando la intención de los dos lados cuando sea \
         posible. Propón el texto final del bloque y explica en una línea por qué. No ejecutes \
         comandos ni modifiques archivos: todo lo que necesitas está en este mensaje.\n",
    );
    out
}
