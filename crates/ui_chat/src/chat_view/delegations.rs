//! Header of the delegation block: fold it to one row and clear the finished delegations.

use chat_core::{ThreadRecord, ThreadStatus};
use gpui::{AnyElement, ClickEvent, Context, SharedString, div, prelude::*, px};
use ui_kit::Button;

use super::ChatView;
use crate::lineage::{DelegationRun, RunState};

/// A delegation still at work: it can be folded away but never removed from the list.
pub(super) fn delegation_running(child: &ThreadRecord, run: Option<&DelegationRun>) -> bool {
    match run.map(|r| r.state) {
        Some(state) => state == RunState::Running,
        None => matches!(
            child.status,
            ThreadStatus::Working | ThreadStatus::WaitingForInput
        ),
    }
}

impl ChatView {
    /// "Delegaciones (n)" with "Quitar terminadas" and a fold toggle.
    pub(super) fn delegation_header(
        &mut self,
        kids: &[(ThreadRecord, Option<DelegationRun>)],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let finished: Vec<_> = kids
            .iter()
            .filter(|(child, run)| !delegation_running(child, run.as_ref()))
            .map(|(child, _)| child.id)
            .collect();
        let collapsed = self.delegations_collapsed;
        div()
            .w_full()
            .h(px(26.0))
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_size(px(ty.ui_size_sm))
            .text_color(c.outline)
            .child(
                div()
                    .flex_1()
                    .child(SharedString::from(format!("Delegaciones ({})", kids.len()))),
            )
            .when(!collapsed && !finished.is_empty(), |d| {
                d.child(
                    Button::ghost("deleg-clear", &t, "Quitar terminadas").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.dismissed_delegations.extend(finished.iter().copied());
                            cx.notify();
                        },
                    )),
                )
            })
            .child(
                Button::ghost(
                    "deleg-fold",
                    &t,
                    if collapsed { "Mostrar" } else { "Ocultar" },
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.delegations_collapsed = !this.delegations_collapsed;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    /// Removes one finished delegation from the block (its thread is kept).
    pub(super) fn dismiss_delegation(&mut self, id: chat_core::ThreadId, cx: &mut Context<Self>) {
        self.open_delegations.remove(&id);
        self.dismissed_delegations.insert(id);
        cx.notify();
    }
}

#[cfg(test)]
impl ChatView {
    pub(crate) fn delegations_collapsed(&self) -> bool {
        self.delegations_collapsed
    }

    pub(crate) fn painted_delegations(&self) -> Vec<chat_core::ThreadId> {
        self.painted_delegations.clone()
    }
}
