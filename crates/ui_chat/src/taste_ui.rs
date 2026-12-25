//! Taste in the chat: the consent card before the first message, the hidden delivery of the user's
//! preferences, `/taste`, and "Guardar como preferencia" under a message that states one.
//!
//! The files and the rules live in [`chat_core::taste`]; this module only asks, remembers the
//! answer of the current thread and paints. Nothing here runs on a timer: the files are read when
//! the card is about to show (and again only when their modification time moves).

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::SystemTime;

use chat_core::Role;
use chat_core::taste::{Consent, Decision, preference_cue};
use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, IntoElement, ParentElement as _,
    SharedString, Styled as _, div, prelude::*, px,
};
use ui_kit::{Button, ButtonSize, Card, Chip, Icon, icon};

use crate::chat_view::ChatView;
use crate::rows::{ChatRow, RowKey, RowKind};

/// Bullets the card shows before "Ver todo".
pub(crate) const PREVIEW_BULLETS: usize = 3;
/// Tallest the expanded list grows before it scrolls.
const LIST_MAX_H: f32 = 180.0;

type Stamp = (Option<SystemTime>, Option<SystemTime>);

/// What the files said the last time they were read.
struct Probe {
    dir: PathBuf,
    project: PathBuf,
    stamp: Stamp,
    consent: Consent,
    bullets: Vec<String>,
}

/// Per-view state of the taste feature.
#[derive(Default)]
pub(crate) struct TasteUi {
    probe: Option<Probe>,
    /// The first message of this thread has been sent (or the thread already had messages): the
    /// card never shows again.
    started: bool,
    /// "Solo esta vez": send it with this thread's first message without storing a decision.
    once: bool,
    /// The card lists every bullet.
    expanded: bool,
    /// The taste went to the agent with the first message (the "Taste enviado" chip).
    pub(crate) sent: bool,
    /// First message seq of this view's own session: older rows never offer "Guardar".
    floor: Option<u32>,
    /// Messages whose sentence was saved.
    saved: HashSet<u32>,
}

impl TasteUi {
    #[cfg(test)]
    pub(crate) fn expanded_for_test(&self) -> bool {
        self.expanded
    }
}

#[derive(Clone, Copy)]
enum Choice {
    Always,
    Once,
    Never,
}

impl ChatView {
    /// Remembers where this view's own messages start (called when a thread is bound): the rows
    /// that already existed are history and never get a "Guardar como preferencia".
    pub(crate) fn taste_on_bind(&mut self, existing: usize) {
        if self.taste.floor.is_none() {
            self.taste.floor = Some(if self.is_draft() { 0 } else { existing as u32 });
        }
    }

    /// Project the decision belongs to: the draft's folder, or the thread's project root (not its
    /// worktree: a decision is about the project).
    pub(crate) fn taste_project(&self) -> Option<PathBuf> {
        match (&self.record, self.draft_spec()) {
            (Some(r), _) => Some(r.project_root.clone()),
            (None, Some(spec)) => spec.project.clone(),
            _ => None,
        }
    }

    /// Whether the thread already has a user message (a view that is not a draft and has no
    /// runtime yet counts as started: there is nothing to ask).
    fn taste_has_user_message(&self) -> bool {
        match &self.runtime {
            Some(rt) => rt.with_state(|st| st.messages.iter().any(|m| m.role == Role::User)),
            None => !self.is_draft(),
        }
    }

    /// Reads the files again when the project or one of them changed.
    fn taste_refresh(&mut self, cx: &App) {
        let (Some(project), Some(store)) =
            (self.taste_project(), self.hub.read(cx).taste().cloned())
        else {
            self.taste.probe = None;
            return;
        };
        let stamp = store.stamp();
        if self
            .taste
            .probe
            .as_ref()
            .is_some_and(|p| p.project == project && p.dir == store.dir() && p.stamp == stamp)
        {
            return;
        }
        self.taste.probe = Some(Probe {
            dir: store.dir().to_path_buf(),
            project: project.clone(),
            stamp,
            consent: store.consent(&project),
            bullets: store.bullets(),
        });
    }

    /// The consent question is due: a thread with no messages, a project without a decision, the
    /// switch on and something to send.
    pub(crate) fn taste_asking(&mut self, cx: &App) -> bool {
        if self.taste.started || self.taste.once {
            return false;
        }
        if self.taste_has_user_message() {
            self.taste.started = true;
            return false;
        }
        self.taste_refresh(cx);
        matches!(
            self.taste.probe,
            Some(Probe {
                consent: Consent::Ask,
                ..
            })
        )
    }

    /// The taste block for the first message of this thread, when the user agreed (stored
    /// "siempre" or "solo esta vez"). `None` for any later message, for "no" and for a question
    /// that was never answered: sending without answering sends nothing.
    pub(crate) fn taste_for_first_message(&mut self, cx: &App) -> Option<String> {
        if self.taste.started || self.taste_has_user_message() {
            self.taste.started = true;
            return None;
        }
        let project = self.taste_project()?;
        let store = self.hub.read(cx).taste().cloned()?;
        let agreed = if self.taste.once {
            store.is_enabled()
        } else {
            store.consent(&project) == Consent::Send
        };
        if agreed { store.block() } else { None }
    }

    /// The first message went out: the card is done, and `with_taste` tells the chip.
    pub(crate) fn taste_sent(&mut self, with_taste: bool) {
        self.taste.started = true;
        self.taste.sent |= with_taste;
        self.taste.probe = None;
    }

    fn taste_decide(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let (Some(project), Some(store)) =
            (self.taste_project(), self.hub.read(cx).taste().cloned())
        else {
            return;
        };
        let stored = match choice {
            Choice::Always => store.set_decision(&project, Decision::Always),
            Choice::Never => store.set_decision(&project, Decision::Never),
            Choice::Once => {
                self.taste.once = true;
                Ok(())
            }
        };
        self.taste.probe = None;
        if let Err(e) = stored {
            self.set_notice(
                format!("No se pudo guardar tu decisión sobre el taste: {e}"),
                cx,
            );
        }
        cx.notify();
    }

    /// `/taste <texto>` adds a preference; `/taste` alone asks the host to open Ajustes › Taste.
    /// `true` when `text` was that command.
    pub(crate) fn taste_slash(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if chat_core::slash::command_name(text) != Some("taste") {
            return false;
        }
        let arg = text.trim_start().trim_start_matches('/')["taste".len()..].trim();
        if arg.is_empty() {
            self.hub.update(cx, |h, cx| {
                h.emit_event(crate::hub::ChatEvent::OpenTasteSettings, cx)
            });
            return true;
        }
        let msg = match self.hub.read(cx).taste().cloned() {
            None => {
                "No se encontró tu carpeta de usuario: no se puede guardar el taste.".to_string()
            }
            Some(store) => match store.append(arg) {
                Ok(true) => format!("Preferencia guardada en tu taste: «{arg}»."),
                Ok(false) => "Esa preferencia ya está en tu taste.".to_string(),
                Err(e) => format!("No se pudo guardar el taste: {e}"),
            },
        };
        self.taste.probe = None;
        match &self.runtime {
            Some(rt) => rt.note(&msg),
            None => self.set_notice(msg, cx),
        }
        cx.notify();
        true
    }

    // ----- paint -----------------------------------------------------------------------------

    /// "¿Enviar tus preferencias (taste) a este proyecto?", above the composer.
    pub(crate) fn taste_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.taste_asking(cx) {
            return None;
        }
        let bullets = self.taste.probe.as_ref()?.bullets.clone();
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let total = bullets.len();
        let expanded = self.taste.expanded;
        let shown = if expanded {
            total
        } else {
            total.min(PREVIEW_BULLETS)
        };
        let list = div()
            .id("taste-list")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .when(expanded, |d| d.max_h(px(LIST_MAX_H)).overflow_y_scroll())
            .children(bullets.iter().take(shown).map(|b| {
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .text_size(px(ty.ui_size_sm))
                    .line_height(gpui::relative(1.45))
                    .text_color(c.muted)
                    .child(div().flex_none().child("•"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(SharedString::from(b.clone())),
                    )
            }));
        let more = (total > PREVIEW_BULLETS).then(|| {
            let label = if expanded {
                "Ver menos".to_string()
            } else {
                format!("Ver todo ({total})")
            };
            div().flex().child(
                Button::ghost("taste-more", &t, label)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.taste.expanded = !this.taste.expanded;
                        cx.notify();
                    })),
            )
        });
        let card = Card::new(&t)
            .w_full()
            .min_w_0()
            .my(px(6.0))
            .p(px(12.0))
            .border_1()
            .border_color(c.outline_soft)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(Icon::Heart, 14.0, c.accent))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("¿Enviar tus preferencias (taste) a este proyecto?"),
                    ),
            )
            .child(list)
            .children(more)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::primary("taste-always", &t, "Enviar siempre aquí").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.taste_decide(Choice::Always, cx)
                            }),
                        ),
                    )
                    .child(
                        Button::secondary("taste-once", &t, "Solo esta vez").on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| this.taste_decide(Choice::Once, cx),
                        )),
                    )
                    .child(
                        Button::ghost("taste-never", &t, "No en este proyecto").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.taste_decide(Choice::Never, cx)
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(
                        "Se envían al agente con tu primer mensaje. Edítalas o desactívalas en \
                             Ajustes › Taste. Si escribes sin elegir, no se envían.",
                    ),
            );
        Some(
            div()
                .debug_selector(|| "taste-card".to_string())
                .w_full()
                .min_w_0()
                .child(card)
                .into_any_element(),
        )
    }

    /// Under a user message: the "Taste enviado" chip on the first one, and "Guardar como
    /// preferencia" when the message states a preference.
    pub(crate) fn taste_under_user(
        &mut self,
        row: &ChatRow,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let RowKind::User { text, .. } = &row.kind else {
            return None;
        };
        let RowKey::User(seq) = row.key else {
            return None;
        };
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let chip = self.taste.sent
            && self.keys.iter().find_map(|(k, _)| match k {
                RowKey::User(s) => Some(*s),
                _ => None,
            }) == Some(seq);
        let own = self.taste.floor.is_some_and(|f| seq >= f);
        let has_store = self.hub.read(cx).taste().is_some();
        let cue = (own && has_store)
            .then(|| preference_cue(crate::slash::strip_extra_skills_line(text)))
            .flatten();
        if !chip && cue.is_none() {
            return None;
        }
        let action = cue.map(|sentence| {
            if self.taste.saved.contains(&seq) {
                div()
                    .debug_selector(move || format!("taste-saved-{id}"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(icon(Icon::Check, 12.0, c.muted))
                    .child("Guardado")
                    .into_any_element()
            } else {
                let tip = format!("Añade «{sentence}» a tu taste");
                Button::ghost(format!("taste-save-{id}"), &t, "Guardar como preferencia")
                    .size(ButtonSize::Sm)
                    .icon(Icon::Heart)
                    .tooltip(tip)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.taste_save(seq, &sentence, cx)
                    }))
                    .into_any_element()
            }
        });
        Some(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .items_center()
                .gap(px(8.0))
                .pb(px(2.0))
                .when(chip, |d| {
                    d.child(
                        Chip::new(format!("taste-sent-{id}"), &t, "Taste enviado")
                            .icon(Icon::Heart)
                            .compact(true)
                            .tooltip("Tus preferencias viajaron al agente con este mensaje"),
                    )
                })
                .children(action)
                .into_any_element(),
        )
    }

    pub(crate) fn taste_save(&mut self, seq: u32, sentence: &str, cx: &mut Context<Self>) {
        let Some(store) = self.hub.read(cx).taste().cloned() else {
            return;
        };
        match store.append(sentence) {
            // "false": it was already there, which is also "saved"
            Ok(_) => {
                self.taste.saved.insert(seq);
                self.taste.probe = None;
            }
            Err(e) => self.set_notice(format!("No se pudo guardar el taste: {e}"), cx),
        }
        cx.notify();
    }
}
