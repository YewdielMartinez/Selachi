//! The composer's model picker: the search field and its keys, the groups, the pins, the recents
//! and the default of an agent. Driven through the real field (typing and key presses), not by
//! calling the handlers.

use super::*;
use crate::hub::ChatEvent;
use agents_driver::{ModelDetail, ModelInfo};

fn model(id: &str, free: bool, price: Option<&str>) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        label: id.into(),
        efforts: Vec::new(),
        default_effort: None,
        detail: ModelDetail {
            context: Some(200_000),
            free,
            price: price.map(str::to_string),
            beta: false,
        },
    }
}

fn catalog() -> Vec<ModelInfo> {
    vec![
        model("opencode/big-pickle", true, None),
        model("opencode/nemotron-3.5-lightning-free", true, None),
        model("opencode/nemotron-3.5-super-vl-free", true, None),
        model("opencode-go/glm-5.4", false, Some("$0.70 / $2.40 por M")),
        model(
            "opencode-go/deepseek-v4-pro",
            false,
            Some("$0.66 / $1.98 por M"),
        ),
    ]
}

/// A composer on an OpenCode draft with the list above, open on the model picker.
fn picker(cx: &mut TestAppContext) -> (Env, Entity<Composer>, &mut VisualTestContext) {
    let e = env(cx, FakeFactory::new(|_, _| vec![]));
    let hub = e.hub.clone();
    hub.update(cx, |h, cx| {
        h.set_models(&AgentKind::OpenCode, catalog(), cx)
    });
    let (c, vcx, _events) = composer(cx, &e);
    c.update(vcx, |c, cx| {
        c.set_state(
            ComposerState {
                agent: AgentKind::OpenCode,
                ..ComposerState::default()
            },
            cx,
        )
    });
    c.update(vcx, |c, cx| c.open_popup_named("model", cx));
    vcx.run_until_parked();
    c.update_in(vcx, |c, window, cx| c.focus_picker_search(window, cx));
    vcx.run_until_parked();
    (e, c, vcx)
}

#[gpui::test]
fn typing_filters_the_picker_and_the_arrows_and_enter_pick_a_row(cx: &mut TestAppContext) {
    let (e, c, vcx) = picker(cx);
    // nothing typed: the default row first
    assert_eq!(c.read_with(vcx, |c, cx| c.picker_choices(cx))[0], None);
    vcx.simulate_input("nemo");
    vcx.run_until_parked();
    let shown = c.read_with(vcx, |c, cx| c.picker_choices(cx));
    assert_eq!(
        shown,
        [
            Some("opencode/nemotron-3.5-super-vl-free".to_string()),
            Some("opencode/nemotron-3.5-lightning-free".to_string()),
        ],
        "the search keeps only the matches (the closer name first), without the default row"
    );
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    assert_eq!(c.read_with(vcx, |c, _| c.picker_cursor()), 1);
    // down past the end wraps to the first
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    assert_eq!(c.read_with(vcx, |c, _| c.picker_cursor()), 0);
    vcx.simulate_keystrokes("down enter");
    vcx.run_until_parked();
    // Enter uses the highlighted model, closes the picker and makes it the most recent
    assert!(!c.read_with(vcx, |c, _| c.picker_open()));
    let recent = e
        .hub
        .read_with(vcx, |h, _| h.model_prefs(&AgentKind::OpenCode).recent);
    assert_eq!(recent, ["opencode/nemotron-3.5-lightning-free"]);
}

#[gpui::test]
fn escape_closes_the_picker_and_a_search_with_no_match_offers_nothing(cx: &mut TestAppContext) {
    let (_e, c, vcx) = picker(cx);
    vcx.simulate_input("zzz");
    vcx.run_until_parked();
    assert!(c.read_with(vcx, |c, cx| c.picker_choices(cx).is_empty()));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!c.read_with(vcx, |c, _| c.picker_open()));
}

#[gpui::test]
fn pinned_and_recent_models_lead_when_nothing_is_typed(cx: &mut TestAppContext) {
    let (e, c, vcx) = picker(cx);
    let hub = e.hub.clone();
    c.update(vcx, |c, cx| c.pin_model("opencode-go/glm-5.4", cx));
    hub.update(vcx, |h, cx| {
        h.update_model_prefs(
            &AgentKind::OpenCode,
            |p| p.note_used("opencode/big-pickle"),
            cx,
        )
    });
    vcx.run_until_parked();
    let rows = c.read_with(vcx, |c, cx| c.picker_choices(cx));
    assert_eq!(
        rows,
        [
            None,
            Some("opencode-go/glm-5.4".to_string()),
            Some("opencode/big-pickle".to_string()),
            Some("opencode/big-pickle".to_string()),
            Some("opencode/nemotron-3.5-lightning-free".to_string()),
            Some("opencode/nemotron-3.5-super-vl-free".to_string()),
            Some("opencode-go/glm-5.4".to_string()),
            Some("opencode-go/deepseek-v4-pro".to_string()),
        ],
        "default, starred, recent, then the provider groups"
    );
    // starring again un-stars it
    c.update(vcx, |c, cx| c.pin_model("opencode-go/glm-5.4", cx));
    vcx.run_until_parked();
    assert!(hub_prefs(&e, vcx).pinned.is_empty());
}

#[gpui::test]
fn shift_enter_makes_the_agents_default_and_it_is_saved_as_a_change(cx: &mut TestAppContext) {
    let (e, c, vcx) = picker(cx);
    // the host hears every change of the picker's preferences (it writes them to the config)
    let changes: Rc<RefCell<Vec<(String, store::AgentModelPrefs)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let log = changes.clone();
    let sub = vcx.update(|_, cx| {
        cx.subscribe(&e.hub, move |_, ev: &ChatEvent, _| {
            if let ChatEvent::ModelPrefsChanged { key, prefs } = ev {
                log.borrow_mut().push((key.clone(), prefs.clone()));
            }
        })
    });
    std::mem::forget(sub);
    vcx.simulate_input("deepseek");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("shift-enter");
    vcx.run_until_parked();
    assert!(!c.read_with(vcx, |c, _| c.picker_open()));
    assert_eq!(hub_prefs(&e, vcx).default, "opencode-go/deepseek-v4-pro");
    let changes = changes.borrow();
    assert!(
        changes
            .iter()
            .any(|(k, p)| k == "opencode"
                && p.default_model() == Some("opencode-go/deepseek-v4-pro")),
        "{changes:?}"
    );
    // the default row now names it
    drop(changes);
    c.update(vcx, |c, cx| c.open_popup_named("model", cx));
    vcx.run_until_parked();
    assert_eq!(
        c.read_with(vcx, |c, cx| c.picker_choices(cx))[0],
        None,
        "the default row stays first"
    );
}

fn hub_prefs(e: &Env, vcx: &mut VisualTestContext) -> store::AgentModelPrefs {
    e.hub
        .read_with(vcx, |h, _| h.model_prefs(&AgentKind::OpenCode))
}
