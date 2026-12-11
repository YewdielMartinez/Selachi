//! The stacked blocks of the git panel: Changes with its inline diff, the commit box, history
//! and checkpoints (with "Ver cambios desde aquí").
//!
//! Moved out of `view.rs`.

use std::time::SystemTime;

use git_svc::{DeltaKind, DraftKind};
use gpui::{AnyElement, Context, SharedString, Window, div, prelude::*, px};
use panel_api::Icon;
use theme::Radius;
use ui_kit::{
    ActionSize, Button, GhostButton, IconButton, ListRow, Placement, Popover, ScrollArea, Spinner,
    Tooltip, VirtualList, icon,
};

use crate::cmd::{GitOp, Slot};
use crate::data::{DiffTarget, GitData};
use crate::fmt::{plural, relative_time, truncate_end, truncate_middle, unix_secs};
use crate::gate::Gate;
use crate::model::{CheckpointFiles, GitPanelEvent};
use crate::sections::{FileRow, Section, build_sections, total_changes};
use crate::widgets::{
    diff_card, empty_state, file_row, gate_card, section_header, tag, working_target,
};

use super::{
    FILE_ROW_H, FileRowCtx, GitPanel, HISTORY_ROWS, INLINE_ROWS, LIST_ROWS, Layout, Tab,
    path_budget, section_key,
};

impl GitPanel {
    pub(super) fn changes_block(
        &mut self,
        data: &GitData,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let compact = self.is_compact();
        let col_width = if self.layout() == Layout::Columns {
            self.width() * 0.5
        } else {
            self.width()
        };
        let budget = path_budget(col_width, compact);
        let sections = build_sections(&data.status, &data.counts);
        let mut out: Vec<AnyElement> = Vec::new();
        if sections.is_empty() {
            out.push(empty_state(
                &theme,
                "Sin cambios",
                "El árbol de trabajo está limpio.",
            ));
            return out;
        }
        let unborn = data.unborn();
        let (diff, gate_busy) = {
            let m = self.model.read(cx);
            (m.diff().cloned(), m.gate().is_busy())
        };
        let _ = gate_busy;
        let stage_all_at = sections
            .iter()
            .find(|(s, _)| matches!(s, Section::Changes | Section::Untracked))
            .map(|(s, _)| *s);
        // One menu for every file row, its items built only for the row it opened on.
        out.push(self.file_menu(unborn, cx));
        let rc = FileRowCtx {
            theme,
            compact,
            budget,
            unborn,
            model: self.model.clone(),
            panel: cx.entity().downgrade(),
            menu: self.file_menu.clone(),
        };
        for (section, rows) in sections {
            let key = section_key(section);
            let collapsed = self.collapsed.contains(key);
            let action: Option<(&'static str, crate::widgets::OnClick)> = match section {
                Section::Staged => Some((
                    "Quitar todo",
                    Box::new(self.act(GitOp::UnstageAll { unborn })),
                )),
                s if Some(s) == stage_all_at => {
                    Some(("Preparar todo", Box::new(self.act(GitOp::StageAll))))
                }
                _ => None,
            };
            out.push(
                section_header(
                    key,
                    &theme,
                    section.title(),
                    Some(rows.len()),
                    collapsed,
                    cx.listener(move |this, _, _, cx| this.toggle(key, cx)),
                    action,
                )
                .into_any_element(),
            );
            if collapsed {
                continue;
            }
            let selected_ix = diff.as_ref().and_then(|d| {
                rows.iter()
                    .position(|r| r.section != Section::Conflicts && working_target(r) == d.target)
            });
            if rows.len() <= INLINE_ROWS {
                for (i, row) in rows.iter().enumerate() {
                    out.push(rc.row(row, selected_ix == Some(i)));
                    if selected_ix == Some(i)
                        && let Some(slot) = &diff
                    {
                        out.push(diff_card(&theme, slot, compact, &self.model));
                    }
                }
                continue;
            }
            // A long section is a virtual list: only the visible rows are built, so a 1000-file
            // checkout costs the same per frame as a 20-file one. Its diff opens under the list.
            let list_rows: std::rc::Rc<[FileRow]> = rows.into();
            let rc_list = rc.clone();
            let list_len = list_rows.len();
            out.push(
                VirtualList::new(
                    SharedString::from(format!("git-files-{key}")),
                    list_len,
                    FILE_ROW_H,
                    move |range, _, _| {
                        range
                            .filter_map(|i| list_rows.get(i).map(|r| (i, r)))
                            .map(|(i, r)| rc_list.row(r, selected_ix == Some(i)))
                            .collect()
                    },
                )
                .w_full()
                .flex_none()
                .h(px(list_len.min(LIST_ROWS) as f32 * FILE_ROW_H))
                .into_any_element(),
            );
            if selected_ix.is_some()
                && let Some(slot) = &diff
            {
                out.push(diff_card(&theme, slot, compact, &self.model));
            }
        }
        out
    }

    pub(super) fn commit_block(
        &mut self,
        data: &GitData,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let staged = data.status.staged.len();
        let subject = self.subject.read(cx).text().trim().to_string();
        let can = self.can_commit(cx);
        let gate = self.model.read(cx).gate().clone();
        // The optional description appears as soon as there is a subject (or already has text).
        let show_body = !subject.is_empty() || !self.body.read(cx).text().is_empty();
        let mut card = div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_2)
            .child({
                let sparkle = self.generate_button(data, cx);
                self.input_box_with(&self.subject, false, Some(sparkle), window, cx)
            })
            .when(show_body, |d| {
                d.child(self.input_box(&self.body, true, window, cx))
            });
        if let Some(review) = gate_card(&theme, &gate, Slot::Commit, &self.model) {
            card = card.child(review);
        }
        let card_active = matches!(
            &gate,
            Gate::Preflighting { op, .. } | Gate::Confirm { op, .. } | Gate::Running { op } if op.slot() == Slot::Commit
        );
        let hint = if staged == 0 && total_changes(&data.status) > 0 {
            Some("Nada en staged: usa + en un archivo o «Preparar todo»".to_string())
        } else if staged > 0 {
            Some(format!(
                "{} en staged",
                plural(staged, "archivo", "archivos")
            ))
        } else {
            None
        };
        let commit = Button::action("git-commit", &theme, "Commit")
            .icon(Icon::Check)
            .size(ActionSize::Md)
            .disabled(!can)
            .tooltip(if staged == 0 {
                "Prepara archivos primero"
            } else {
                "Revisa y confirma el commit"
            })
            .on_click(cx.listener(|this, _, _, cx| this.begin_commit(false, cx)));
        let push = Button::tonal(
            "git-commit-push",
            &theme,
            if self.is_compact() {
                "+ Push"
            } else {
                "Commit y push"
            },
        )
        .tooltip("Commit y push")
        .disabled(!can)
        .on_click(cx.listener(|this, _, _, cx| this.begin_commit(true, cx)));
        if card_active {
            return card.into_any_element();
        }
        card = card
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(commit)
                    .child(push),
            )
            .when_some(hint, |d, h| {
                d.child(
                    div()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(h),
                )
            });
        card.into_any_element()
    }

    /// The sparkle inside the subject field: drafts the message from the staged changes (or all
    /// of them when nothing is staged). While it runs it shows a spinner and a click cancels.
    fn generate_button(&self, data: &GitData, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let model = self.model.clone();
        if self.model.read(cx).drafting() == Some(DraftKind::Commit) {
            return div()
                .id("git-commit-generate-cancel")
                .size(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tooltip(Tooltip::text(&theme, "Cancelar"))
                .on_click(move |_, _, cx| model.update(cx, |m, cx| m.cancel_draft(cx)))
                .child(Spinner::new(theme.colors.accent))
                .into_any_element();
        }
        let tip = match self.draft_pick_label(cx) {
            Some(who) => format!("Generar mensaje de commit con {who}"),
            None => "Generar mensaje de commit".to_string(),
        };
        let sparkle = IconButton::new("git-commit-generate", &theme, Icon::Sparkle)
            .size(24.0)
            .disabled(total_changes(&data.status) == 0)
            .tooltip(tip)
            .on_click(move |_, _, cx| {
                model.update(cx, |m, cx| m.request_draft(DraftKind::Commit, cx))
            });
        div()
            .flex()
            .flex_row()
            .items_center()
            .child(sparkle)
            .child(self.draft_agent_menu(cx))
            .into_any_element()
    }

    /// "Agente · modelo" of the current pick, `None` while the host decides.
    fn draft_pick_label(&self, cx: &Context<Self>) -> Option<String> {
        let m = self.model.read(cx);
        let (agent, model) = m.draft_pick();
        let a = m
            .draft_agents()
            .iter()
            .find(|a| Some(a.key.as_str()) == agent)?;
        Some(
            match model.and_then(|id| a.models.iter().find(|(m, _)| m == id)) {
                Some((_, label)) => format!("{} · {label}", a.label),
                None => a.label.clone(),
            },
        )
    }

    /// The chevron next to the sparkle: which agent (and model) drafts. The list is asked from the
    /// host only when the menu opens.
    fn draft_agent_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let this = cx.entity();
        let trigger = IconButton::new("git-draft-agent", &theme, Icon::ChevronDown)
            .size(20.0)
            .icon_size(12.0)
            .active(self.draft_menu_open)
            .tooltip("Elegir agente y modelo")
            .on_click({
                let (this, model) = (this.clone(), self.model.clone());
                move |_, _, cx| {
                    let open = this.update(cx, |p, cx| {
                        p.draft_menu_open = !p.draft_menu_open;
                        cx.notify();
                        p.draft_menu_open
                    });
                    if open {
                        model.update(cx, |_, cx| cx.emit(GitPanelEvent::DraftAgentsWanted));
                    }
                }
            });
        let (agents, pick) = {
            let m = self.model.read(cx);
            let (a, mo) = m.draft_pick();
            (
                m.draft_agents().to_vec(),
                (a.map(str::to_owned), mo.map(str::to_owned)),
            )
        };
        let mut col = ScrollArea::new("git-draft-agent-scroll", &theme)
            .w_full()
            .max_h(px(360.0))
            .flex()
            .flex_col()
            .gap(px(2.0));
        let row = |id: String,
                   label: String,
                   indent: bool,
                   current: bool,
                   agent: Option<String>,
                   model_id: Option<String>| {
            let (this, model) = (this.clone(), self.model.clone());
            div()
                .id(SharedString::from(id))
                .w_full()
                .h(px(28.0))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(8.0))
                .when(indent, |d| d.pl(px(24.0)))
                .rounded(px(Radius::CONTROL))
                .cursor_pointer()
                .when(current, |d| d.bg(c.surface_3))
                .hover(move |s| s.bg(c.surface_2))
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(if indent { c.muted } else { c.text })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(label),
                )
                .when(current, |d| d.child(icon(Icon::Check, 12.0, c.accent)))
                .on_click(move |_, _, cx| {
                    let (agent, model_id) = (agent.clone(), model_id.clone());
                    model.update(cx, |m, cx| m.set_draft_pick(agent, model_id, cx));
                    this.update(cx, |p, cx| {
                        p.draft_menu_open = false;
                        cx.notify();
                    });
                })
        };
        col = col.child(row(
            "git-draft-auto".into(),
            "Automático (primer agente instalado)".into(),
            false,
            pick.0.is_none(),
            None,
            None,
        ));
        for a in &agents {
            let picked = pick.0.as_deref() == Some(a.key.as_str());
            col = col.child(row(
                format!("git-draft-a-{}", a.key),
                a.label.clone(),
                false,
                picked && pick.1.is_none(),
                Some(a.key.clone()),
                None,
            ));
            if picked {
                for (id, label) in &a.models {
                    col = col.child(row(
                        format!("git-draft-m-{}-{id}", a.key),
                        label.clone(),
                        true,
                        pick.1.as_deref() == Some(id.as_str()),
                        Some(a.key.clone()),
                        Some(id.clone()),
                    ));
                }
            }
        }
        if agents.is_empty() {
            col = col.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child("Cargando agentes…"),
            );
        }
        Popover::new("git-draft-agent-pop", &theme)
            .open(self.draft_menu_open)
            .placement(Placement::BottomEnd)
            .width(260.0)
            .on_dismiss(move |_, cx| {
                this.update(cx, |p, cx| {
                    p.draft_menu_open = false;
                    cx.notify();
                })
            })
            .trigger(trigger)
            .child(col)
            .into_any_element()
    }

    pub(super) fn history_block(
        &mut self,
        data: &GitData,
        fill: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let mut out: Vec<AnyElement> = Vec::new();
        let key = "history";
        let collapsed = self.collapsed.contains(key) && !fill;
        if !fill {
            out.push(
                section_header(
                    key,
                    &theme,
                    "Historial",
                    Some(data.commits.len()),
                    collapsed,
                    cx.listener(move |this, _, _, cx| this.toggle(key, cx)),
                    Some((
                        "Ver todo",
                        Box::new(
                            cx.listener(|this, _, _, cx| this.open_explorer(Tab::History, cx)),
                        ),
                    )),
                )
                .into_any_element(),
            );
        }
        if collapsed {
            return out;
        }
        if data.commits.is_empty() {
            out.push(empty_state(
                &theme,
                "Sin commits",
                "Aún no hay historial en esta rama.",
            ));
            return out;
        }
        let commits = data.commits.clone();
        let now = unix_secs(SystemTime::now());
        let budget = (((self.width() - 90.0) / 6.6) as usize).clamp(14, 90);
        let t = theme;
        // A click opens the history browser on that commit (its files and diffs).
        let (panel, model) = (cx.entity(), self.model.clone());
        let list = VirtualList::new(
            "git-history",
            commits.len(),
            ListRow::HEIGHT,
            move |range, _, _| {
                range
                    .filter_map(|i| commits.get(i).map(|cm| (i, cm)))
                    .map(|(i, cm)| {
                        let sub =
                            format!("{} · {}", cm.short_hash, truncate_middle(&cm.author, 18));
                        let (panel, model, hash) = (panel.clone(), model.clone(), cm.hash.clone());
                        div()
                            .id(SharedString::from(format!("commit-{}", cm.short_hash)))
                            .debug_selector(move || format!("git-history-row-{i}"))
                            .cursor_pointer()
                            .child(
                                ListRow::new(
                                    SharedString::from(format!("commit-row-{}", cm.short_hash)),
                                    &t,
                                )
                                .title(truncate_end(&cm.subject, budget))
                                .subtitle(sub)
                                .meta(relative_time(cm.timestamp, now))
                                // The row takes the click itself: it occludes its parent.
                                .on_click(move |_, _, cx| {
                                    panel.update(cx, |p, cx| p.open_explorer(Tab::History, cx));
                                    model.update(cx, |m, cx| m.select_commit(&hash, cx));
                                }),
                            )
                            .tooltip(Tooltip::text(&t, format!("{}\n{}", cm.hash, cm.subject)))
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .w_full();
        let _ = (c, compact);
        let list = if fill {
            list.flex_1().min_h(px(120.0))
        } else {
            list.flex_none().h(px(
                data.commits.len().min(HISTORY_ROWS) as f32 * ListRow::HEIGHT
            ))
        };
        out.push(list.into_any_element());
        out
    }

    pub(super) fn checkpoints_block(
        &mut self,
        data: &GitData,
        with_header: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let mut out: Vec<AnyElement> = Vec::new();
        let key = "checkpoints";
        let collapsed = self.collapsed.contains(key) && with_header;
        let create = GhostButton::new("git-cp-new", &theme, "Crear checkpoint")
            .tooltip("Guarda el estado actual para poder volver")
            .on_click(cx.listener(|this, _, _, cx| {
                this.cp_new = !this.cp_new;
                cx.notify();
            }));
        if with_header {
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(div().flex_1().min_w_0().child(section_header(
                        key,
                        &theme,
                        "Checkpoints",
                        Some(data.checkpoints.len()),
                        collapsed,
                        cx.listener(move |this, _, _, cx| this.toggle(key, cx)),
                        None,
                    )))
                    .child(create)
                    .into_any_element(),
            );
        } else {
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(create)
                    .into_any_element(),
            );
        }
        if collapsed {
            return out;
        }
        if self.cp_new {
            let model = self.model.clone();
            let this = cx.entity();
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().min_w_0().child(self.input_box(
                        &self.cp_label,
                        false,
                        window,
                        cx,
                    )))
                    .child(Button::tonal("git-cp-create", &theme, "Crear").on_click(
                        move |_, _, cx| {
                            let label = this.read(cx).cp_label.read(cx).text().trim().to_string();
                            model.update(cx, |m, cx| {
                                m.request(GitOp::CreateCheckpoint { label }, cx)
                            });
                        },
                    ))
                    .into_any_element(),
            );
        }
        let gate = self.model.read(cx).gate().clone();
        if let Some(card) = gate_card(&theme, &gate, Slot::Checkpoints, &self.model) {
            out.push(card);
        }
        if data.checkpoints.is_empty() {
            out.push(empty_state(
                &theme,
                "Sin checkpoints",
                "Crea uno antes de dejar trabajar a un agente.",
            ));
            return out;
        }
        let now = unix_secs(SystemTime::now());
        let (view, diff) = {
            let m = self.model.read(cx);
            (m.checkpoint_view().cloned(), m.diff().cloned())
        };
        let busy = self.model.read(cx).gate().is_busy();
        for cp in data.checkpoints.iter() {
            let open = view.as_ref().is_some_and(|v| v.id == cp.id);
            let (m_view, m_restore) = (self.model.clone(), self.model.clone());
            let (id_view, id_restore) = (cp.id.clone(), cp.id.clone());
            let label = truncate_middle(&cp.label, if compact { 24 } else { 40 });
            let mut card = div()
                .w_full()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(8.0))
                .rounded(px(Radius::PILL))
                .bg(c.surface_2)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme.typography.ui_size_md))
                                .text_color(c.text)
                                .child(label),
                        )
                        .when(cp.auto, |d| d.child(tag(&theme, "auto")))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(theme.typography.ui_size_xs))
                                .text_color(c.muted)
                                .child(relative_time(unix_secs(cp.created), now)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(2.0))
                        .child(
                            GhostButton::new(
                                SharedString::from(format!("cp-view-{}", cp.id)),
                                &theme,
                                match (open, compact) {
                                    (true, _) => "Ocultar cambios",
                                    (false, true) => "Ver cambios",
                                    (false, false) => "Ver cambios desde aquí",
                                },
                            )
                            .on_click(move |_, _, cx| {
                                m_view.update(cx, |m, cx| {
                                    m.toggle_checkpoint_view(id_view.clone(), cx)
                                })
                            }),
                        )
                        .child(
                            GhostButton::new(
                                SharedString::from(format!("cp-restore-{}", cp.id)),
                                &theme,
                                "Restaurar…",
                            )
                            .on_click(move |_, _, cx| {
                                if !busy {
                                    let op = GitOp::RestoreCheckpoint {
                                        id: id_restore.clone(),
                                    };
                                    m_restore.update(cx, |m, cx| m.request(op, cx));
                                }
                            }),
                        ),
                );
            if open && let Some(v) = &view {
                card = card.children(self.checkpoint_files(&v.id, &v.state, diff.as_ref(), cx));
            }
            out.push(card.into_any_element());
        }
        out
    }

    fn checkpoint_files(
        &self,
        id: &str,
        state: &CheckpointFiles,
        diff: Option<&crate::model::DiffSlot>,
        _cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let note = |t: String| {
            div()
                .px(px(6.0))
                .py(px(4.0))
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(c.muted)
                .child(t)
                .into_any_element()
        };
        let files = match state {
            CheckpointFiles::Loading => return vec![note("Comparando…".into())],
            CheckpointFiles::Failed(e) => return vec![note(format!("No se pudo comparar: {e}"))],
            CheckpointFiles::Ready(f) if f.is_empty() => {
                return vec![note("Sin cambios desde este checkpoint".into())];
            }
            CheckpointFiles::Ready(f) => f,
        };
        let budget = path_budget(self.width() - 16.0, true);
        let mut out = Vec::new();
        for f in files {
            let letter = match f.kind {
                DeltaKind::Added => 'A',
                DeltaKind::Modified => 'M',
                DeltaKind::Deleted => 'D',
                DeltaKind::TypeChanged => 'T',
            };
            let row = FileRow {
                section: Section::Changes,
                path: f.path.clone(),
                text: crate::fmt::slashes(&f.path),
                letter,
                orig: None,
                counts: None,
                counted: false,
            };
            let target = DiffTarget::Checkpoint {
                id: id.to_string(),
                path: f.path.clone(),
            };
            let selected = diff.is_some_and(|d| d.target == target);
            let model = self.model.clone();
            let t = target.clone();
            out.push(
                file_row(
                    &theme,
                    SharedString::from(format!("cpf-{id}-{}", f.path.display())),
                    &row,
                    selected,
                    compact,
                    budget,
                    move |_, _, cx| model.update(cx, |m, cx| m.toggle_diff(t.clone(), cx)),
                    None,
                    None,
                )
                .into_any_element(),
            );
            if selected && let Some(slot) = diff {
                out.push(diff_card(&theme, slot, compact, &self.model));
            }
        }
        out
    }
}
