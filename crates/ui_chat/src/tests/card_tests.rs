//! The chat inside the app's pane card: a full-height flex column with the header on top, the
//! conversation growing to fill the rest and the composer pinned to the bottom of the card.
//! Checked at the pane's usual width and at the narrow widths of a chat docked in the sidebar.

use super::*;
use crate::rows::RowKind;
use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
    div, px, size,
};

const CARD_H: f32 = 900.0;

/// What the app's pane does with a tab: a `flex_col` card that hosts the chat's content.
struct PaneCard {
    chat: Entity<ChatView>,
    width: f32,
}

impl Render for PaneCard {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "pane-card".to_string())
            .w(px(self.width))
            .h(px(CARD_H))
            .flex()
            .flex_col()
            .child(self.chat.clone())
    }
}

fn bounds(vcx: &mut VisualTestContext, sel: &str) -> (f32, f32) {
    let b = ui_kit::testing::bounds_of(vcx, sel)
        .unwrap_or_else(|| panic!("no element `{sel}` in the last frame"));
    (f32::from(b.top()), f32::from(b.bottom()))
}

/// Geometry of a thread with three turns inside a card of `width` x 900.
struct Geometry {
    card_bottom: f32,
    body: (f32, f32),
    composer: (f32, f32),
}

fn thread_in_card(cx: &mut TestAppContext, width: f32) -> Geometry {
    let md = "Respuesta de prueba con varias líneas para que la conversación tenga altura.\n\n- uno\n- dos\n- tres\n".to_string();
    let e = env(
        cx,
        FakeFactory::new(move |_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: md.clone(),
                    delta: false,
                }),
                Step::now(AgentEvent::Status(AgentStatus::Done)),
            ]
        }),
    );
    let mut spec = ThreadSpec::new(e.project(), AgentKind::ClaudeCode);
    spec.permission = PermissionMode::Ask;
    let rec = e.store.create_thread(spec).unwrap();
    let rt = e.store.open(rec.id).unwrap();
    let hub = e.hub;
    let (card, vcx) = cx.add_window_view(move |_, cx| {
        let chat = cx.new(|cx| ChatView::loading(hub, Theme::dark(), cx));
        chat.update(cx, |v, cx| v.bind_runtime(rt, cx));
        PaneCard { chat, width }
    });
    vcx.simulate_resize(size(px(width), px(CARD_H)));
    vcx.run_until_parked();

    let view = card.read_with(vcx, |c, _| c.chat.clone());
    for i in 1..=3 {
        view.update(vcx, |v, cx| v.send(format!("mensaje {i}"), vec![], cx));
        settle(vcx, "turn synced", |vcx| {
            view.update(vcx, |v, cx| v.sync(cx));
            view.read_with(vcx, |v, _| {
                let users = v
                    .rows
                    .iter()
                    .filter(|r| matches!(r.kind, RowKind::User { .. }))
                    .count();
                let texts = v
                    .rows
                    .iter()
                    .filter(|r| matches!(r.kind, RowKind::Text { .. }))
                    .count();
                users == i && texts == i
            })
        });
    }
    for _ in 0..3 {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }

    let (_, card_bottom) = bounds(vcx, "pane-card");
    Geometry {
        card_bottom,
        body: bounds(vcx, "thread-body"),
        composer: bounds(vcx, "composer-root"),
    }
}

/// The header sits on top, the conversation fills the middle and the composer ends at the card.
fn assert_pinned(g: &Geometry, width: f32, max_composer_h: f32) {
    let card_top = g.card_bottom - CARD_H;
    let (body_top, body_bottom) = g.body;
    let (composer_top, composer_bottom) = g.composer;
    let composer_h = composer_bottom - composer_top;
    assert!(
        body_top - card_top < 120.0,
        "[{width}px] the header should sit on top, the body starts at {body_top}"
    );
    assert!(
        body_bottom - body_top > 200.0,
        "[{width}px] the conversation should grow to fill the card: {}",
        body_bottom - body_top
    );
    assert!(
        g.card_bottom - composer_bottom <= 20.0,
        "[{width}px] the composer should be pinned to the bottom of the card: it ends at \
         {composer_bottom} but the card ends at {} ({} px of empty card below it)",
        g.card_bottom,
        g.card_bottom - composer_bottom
    );
    assert!(
        composer_h < max_composer_h,
        "[{width}px] the composer should stay under {max_composer_h} px, it is {composer_h} px tall"
    );
}

#[gpui::test]
fn a_thread_with_messages_fills_the_card_and_pins_the_composer_to_its_bottom(
    cx: &mut TestAppContext,
) {
    let g = thread_in_card(cx, 1200.0);
    assert_pinned(&g, 1200.0, 170.0);
}

#[gpui::test]
fn a_thread_docked_in_a_narrow_sidebar_keeps_its_composer_pinned(cx: &mut TestAppContext) {
    let g = thread_in_card(cx, 360.0);
    assert_pinned(&g, 360.0, 170.0);
}

#[gpui::test]
/// At 300 px the seven controls need three lines: the composer is taller than at 360 px, but bounded.
fn a_thread_in_a_very_narrow_card_keeps_its_composer_pinned(cx: &mut TestAppContext) {
    let g = thread_in_card(cx, 300.0);
    assert_pinned(&g, 300.0, 210.0);
}
