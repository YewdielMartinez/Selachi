//! The subagent map inside the shell (wave 7, PLAN section 21.2): where it opens from, and what the
//! shell does for each `AgentMapEvent` the inspector emits.
//!
//! The map runs nothing: every action arrives here as an event. Anything that reads the run
//! registry, calls git or starts a process happens on the background executor, never on the UI
//! thread. Nothing here polls: the map's model listens to `agent-runs` and the chat store only
//! while a map view is on screen, and the shell only feeds it tab titles while that is true.
//!
//! The halves live in child modules: [`feed`] (sampling / sessions / usage), [`tabs`] (opening and
//! visibility) and [`actions`] (the event handlers and apply / confirm).

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{Context, Hsla, IntoElement, SharedString, div, prelude::*, px};
use panel_api::{PanelId, TabId};
use theme::Radius;
use ui_agentmap::{AgentMapModel, ExternalProc, NodeKey, PANEL_ID};
use ui_kit::{Button, Card};

use super::AppShell;
use crate::agentmap_host::ApplyView;
use crate::services::Services;

mod actions;
mod feed;
mod tabs;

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
