//! The "¿Qué construimos?" screen: the composer grows downward, the title and the selectors stay put.

use super::*;
use gpui::{px, size};

/// Bounds (top, bottom) of the element with debug selector `sel` in the last frame.
fn vertical(vcx: &mut VisualTestContext, sel: &str) -> (f32, f32) {
    let b = ui_kit::testing::bounds_of(vcx, sel)
        .unwrap_or_else(|| panic!("no element `{sel}` in the last frame"));
    (f32::from(b.top()), f32::from(b.bottom()))
}

#[gpui::test]
fn welcome_composer_grows_downward_and_title_stays_put(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| vec![Step::now(AgentEvent::Status(AgentStatus::Done))]),
    );
    let hub = e.hub.clone();
    let project = e.project();
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
    vcx.simulate_resize(size(px(1000.0), px(800.0)));
    vcx.run_until_parked();

    let (title_top, _) = vertical(vcx, "welcome-title");
    let (card_top_1, card_bottom_1) = vertical(vcx, "composer-card");
    assert!(card_bottom_1 > card_top_1);

    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    let eight_lines = (1..=8)
        .map(|i| format!("línea {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    composer.update(vcx, |c, cx| c.set_text(&eight_lines, cx));
    settle(vcx, "composer grew", |vcx| {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        ui_kit::testing::bounds_of(vcx, "composer-card")
            .is_some_and(|b| f32::from(b.bottom()) - card_bottom_1 > 40.0)
    });

    let (title_top_8, _) = vertical(vcx, "welcome-title");
    let (card_top_8, card_bottom_8) = vertical(vcx, "composer-card");
    assert!(
        (title_top_8 - title_top).abs() < 0.5,
        "title moved from {title_top} to {title_top_8} when the composer grew"
    );
    assert!(
        (card_top_8 - card_top_1).abs() < 0.5,
        "composer top moved from {card_top_1} to {card_top_8}: it must grow downward"
    );
    assert!(card_bottom_8 > card_bottom_1 + 40.0);
}
