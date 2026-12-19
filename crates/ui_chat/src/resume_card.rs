//! The "¿En qué me quedé?" card: a compact, collapsible summary of an idle thread shown above the
//! conversation, built from the local [`chat_core::resume::ResumeSummary`] (no model call). Pure
//! data lives in `chat_core::resume`; this module only paints it and handles its buttons.

use std::path::Path;

use chat_core::resume::{
    self, FILES_PREVIEW, PENDING_PREVIEW, REQUEST_PREVIEW_CHARS, ResumeSummary,
};
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::*, px, relative,
};
use theme::{Radius, Theme};
use ui_kit::{Button, Card, GhostButton, Icon, Tooltip, icon};

use crate::chat_view::ChatView;
use crate::hub::PathAction;

/// Text left in the composer by "Continuar".
const CONTINUE_PREFILL: &str = "Continúa donde te quedaste: ";

impl ChatView {
    /// Paints the resume card of `s`.
    pub(crate) fn resume_card_el(&self, s: &ResumeSummary, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let collapsed = self.resume_collapsed;

        let mut card = Card::new(&t)
            .w_full()
            .min_w_0()
            .my(px(2.0))
            .p(px(12.0))
            .border_1()
            .border_color(c.outline_soft)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .id("resume-head")
                    .debug_selector(|| "resume-card".to_string())
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.resume_collapsed = !this.resume_collapsed;
                        cx.notify();
                    }))
                    .child(icon(
                        if collapsed {
                            Icon::ChevronRight
                        } else {
                            Icon::ChevronDown
                        },
                        12.0,
                        c.muted,
                    ))
                    .child(icon(Icon::History, 14.0, c.accent))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("¿En qué me quedé?"),
                    ),
            );

        if !collapsed {
            if let Some(req) = &s.last_request {
                card = card.child(request_block(&t, req, self.resume_expanded, cx));
            }
            if let Some(reply) = &s.last_reply {
                card = card.child(section(
                    &t,
                    "Última respuesta",
                    Icon::Chat,
                    c.muted,
                    text_block(&t, reply, c.text, ty.ui_size_sm),
                ));
            }
            if !s.files.is_empty() {
                card = card.child(self.files_block(s, cx));
            }
            if let Some(err) = &s.last_error {
                card = card.child(section(
                    &t,
                    "Último error",
                    Icon::Alert,
                    c.error,
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.text)
                        .line_height(relative(1.45))
                        .child(SharedString::from(resume::ellipsis(err, 280)))
                        .into_any_element(),
                ));
            }
            if !s.pending.is_empty() {
                card = card.child(self.pending_block(s));
            }
        }

        card.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::primary("resume-continue", &t, "Continuar")
                        .icon(Icon::Send)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.continue_resume(window, cx)
                        })),
                )
                .child(div().flex_1())
                .child(
                    div().debug_selector(|| "resume-dismiss".to_string()).child(
                        GhostButton::new("resume-hide", &t, "Ocultar")
                            .icon(Icon::Close)
                            .tooltip("Oculta la tarjeta para este hilo")
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss_resume(cx)),
                            ),
                    ),
                ),
        )
        .into_any_element()
    }

    fn files_block(&self, s: &ResumeSummary, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let shown = s.files.len().min(FILES_PREVIEW);
        let extra = s.files.len().saturating_sub(shown);
        let cwd = self.cwd();
        let chip_bg = c.surface_2;
        let chip_hover = c.surface_3;
        let mut chips: Vec<AnyElement> = Vec::with_capacity(shown + 1);
        for (ix, path) in s.files.iter().take(shown).enumerate() {
            let raw = path.clone();
            let cwd = cwd.clone();
            chips.push(
                div()
                    .id(("resume-file", ix))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(Radius::CHIP))
                    .bg(chip_bg)
                    .cursor_pointer()
                    .hover(move |st| st.bg(chip_hover))
                    .tooltip(Tooltip::text(&t, raw.clone()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let p = Path::new(&raw);
                        let abs = if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            cwd.join(p)
                        };
                        this.open_path(
                            abs.to_string_lossy().to_string(),
                            None,
                            PathAction::Open,
                            cx,
                        );
                    }))
                    .child(icon(Icon::Edit, 12.0, c.muted))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.text)
                            .child(SharedString::from(resume::ellipsis(path, 48))),
                    )
                    .into_any_element(),
            );
        }
        if extra > 0 {
            chips.push(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(SharedString::from(format!("+{extra} más")))
                    .into_any_element(),
            );
        }
        section(
            &t,
            &format!("Archivos tocados · {}", s.files.len()),
            Icon::Files,
            c.muted,
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(chips)
                .into_any_element(),
        )
    }

    fn pending_block(&self, s: &ResumeSummary) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let shown = s.pending.len().min(PENDING_PREVIEW);
        let extra = s.pending.len().saturating_sub(shown);
        let mut rows: Vec<AnyElement> = s
            .pending
            .iter()
            .take(shown)
            .map(|item| {
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(6.0))
                    .child(icon(Icon::Task, 12.0, c.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .child(SharedString::from(item.clone())),
                    )
                    .into_any_element()
            })
            .collect();
        if extra > 0 {
            rows.push(
                div()
                    .pl(px(18.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(SharedString::from(format!("+{extra} más")))
                    .into_any_element(),
            );
        }
        section(
            &t,
            "Pendiente",
            Icon::Task,
            c.muted,
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(rows)
                .into_any_element(),
        )
    }

    /// "Continuar": prefill the composer and hide the card for this thread.
    fn continue_resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer().update(cx, |c, cx| {
            c.set_text(CONTINUE_PREFILL, cx);
            c.focus(window, cx);
        });
        self.dismiss_resume(cx);
    }

    /// "Ocultar": forget the card for this thread (in memory only).
    fn dismiss_resume(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.thread_id() {
            self.resume_hidden.insert(id);
        }
        cx.notify();
    }
}

fn request_block(t: &Theme, text: &str, expanded: bool, cx: &mut Context<ChatView>) -> AnyElement {
    let c = t.colors;
    let ty = t.typography;
    let long = text.chars().count() > REQUEST_PREVIEW_CHARS;
    let shown = if expanded || !long {
        text.to_string()
    } else {
        resume::ellipsis(text, REQUEST_PREVIEW_CHARS)
    };
    let mut body = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(text_block(t, &shown, c.text, ty.ui_size_sm));
    if long {
        body = body.child(
            div().flex().flex_row().child(
                GhostButton::new(
                    "resume-more",
                    t,
                    if expanded { "Ver menos" } else { "Ver más" },
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.resume_expanded = !this.resume_expanded;
                    cx.notify();
                })),
            ),
        );
    }
    section(
        t,
        "Último pedido",
        Icon::Reply,
        c.muted,
        body.into_any_element(),
    )
}

fn section(
    t: &Theme,
    label: &str,
    glyph: Icon,
    glyph_color: gpui::Rgba,
    body: AnyElement,
) -> AnyElement {
    let c = t.colors;
    let ty = t.typography;
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .text_size(px(ty.ui_size_xs))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.muted)
                .child(icon(glyph, 12.0, glyph_color))
                .child(SharedString::from(label.to_string())),
        )
        .child(body)
        .into_any_element()
}

fn text_block(_t: &Theme, text: &str, color: gpui::Rgba, size: f32) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .text_size(px(size))
        .line_height(relative(1.45))
        .text_color(color)
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FactoryHandle, FakeFactory, Step};
    use crate::hub::ChatHub;
    use agents_driver::{AgentEvent, AgentKind, AgentStatus, PermissionMode};
    use chat_core::{ChatStore, ThreadSpec, ThreadStatus};
    use gpui::TestAppContext;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use theme::Theme;

    fn settle<F>(vcx: &mut gpui::VisualTestContext, what: &str, mut pred: F)
    where
        F: FnMut(&mut gpui::VisualTestContext) -> bool,
    {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            vcx.update(|window, _| window.refresh());
            vcx.run_until_parked();
            if pred(vcx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for: {what}");
    }

    #[gpui::test]
    fn resume_card_shows_for_an_idle_thread_and_hides_on_ocultar(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let factory = FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "Hecho: revisé el login.".into(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        });
        let store = ChatStore::builder()
            .path(dir.path().join("chat.db"))
            .factory(Arc::new(FactoryHandle(factory)))
            .open()
            .unwrap();
        let hub = cx.update(|cx| ChatHub::create(store.clone(), Theme::dark(), cx));

        let mut spec = ThreadSpec::new(project, AgentKind::ClaudeCode);
        spec.permission = PermissionMode::Ask;
        let rec = store.create_thread(spec).unwrap();
        let rt = store.open(rec.id).unwrap();
        rt.send("Arregla el login", vec![]).unwrap();
        assert!(rt.wait_for(Duration::from_secs(10), |s| {
            s.status == ThreadStatus::Done && s.messages.len() >= 2
        }));

        // Restart: close the live thread and reopen it as the view would from history.
        store.close_thread(rec.id);
        let rt = store.open(rec.id).unwrap();
        let (view, vcx) =
            cx.add_window_view(move |_, cx| ChatView::loading(hub, Theme::dark(), cx));
        view.update(vcx, |v, cx| v.bind_runtime(rt, cx));

        settle(vcx, "the resume card", |vcx| {
            ui_kit::testing::bounds_of(vcx, "resume-card").is_some()
        });

        let dismiss = ui_kit::testing::bounds_of(vcx, "resume-dismiss").expect("dismiss button");
        vcx.simulate_click(dismiss.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        // `rendered_frame.debug_bounds` in this gpui fork never forgets a selector that was
        // painted, so the disappearance is checked on the view model (the card is not built).
        let (hidden, visible) =
            view.read_with(vcx, |v, _| (v.resume_hidden.len(), v.resume_visible()));
        assert_eq!(hidden, 1, "the click reached Ocultar");
        assert!(!visible, "the card no longer shows for this thread");
    }
}
