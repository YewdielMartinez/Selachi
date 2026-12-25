use super::dronte_fake::*;
use super::*;
use ui_kit::testing;

#[gpui::test]
fn dronte_completion_shows_section_inserts_ficha_and_hover_card(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, _events) = composer(cx, &e);
    let (service, _fake) = spawn_fake_dronte("complete");
    install_dronte(vcx, service, false);

    ui_kit::testing::type_text(vcx, "@cli");
    advance_ms(vcx, 150);
    settle(vcx, "dronte candidates", |vcx| {
        c.read_with(vcx, |c, _| {
            c.mention_state()
                .is_some_and(|(items, _)| items.iter().any(|i| i == "clientes"))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(
        testing::bounds_of(vcx, "mention-dronte-header").is_some(),
        "the Dronte section label is painted"
    );
    assert!(
        testing::bounds_of(vcx, "mention-dronte-clientes").is_some(),
        "the Dronte candidate row is painted"
    );
    testing::press(vcx, "enter");
    vcx.run_until_parked();
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "@clientes ");
    let chip = testing::bounds_of(vcx, "dronte-mention-clientes")
        .expect("the inserted Dronte ficha chip is painted");
    // Hovering the ficha asks `mention_query` and paints the card.
    vcx.simulate_mouse_move(chip.center(), None, gpui::Modifiers::none());
    settle(vcx, "hover card", |vcx| {
        c.read_with(vcx, |c, _| c.test_dronte_card("@clientes").is_some())
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "dronte-mention-card").is_some());
    assert!(testing::bounds_of(vcx, "dronte-card-title").is_some());
    assert!(testing::bounds_of(vcx, "dronte-card-subtitle").is_some());
    assert!(testing::bounds_of(vcx, "dronte-card-detail").is_some());
    let card = c
        .read_with(vcx, |c, _| c.test_dronte_card("@clientes"))
        .unwrap()
        .unwrap();
    assert_eq!(card.title, "clientes");
    assert_eq!(card.subtitle.as_deref(), Some("local · facturacion"));
    assert_eq!(card.detail.as_deref(), Some("id INT, nombre VARCHAR(120)"));
}

#[gpui::test]
fn dronte_denied_card_shows_grey_reason(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, _events) = composer(cx, &e);
    let (service, _fake) = spawn_fake_dronte("denied");
    install_dronte(vcx, service, false);
    ui_kit::testing::type_text(vcx, "@q");
    advance_ms(vcx, 150);
    settle(vcx, "denied candidate", |vcx| {
        c.read_with(vcx, |c, _| {
            c.mention_state()
                .is_some_and(|(items, _)| items.iter().any(|i| i == "query:denegada"))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    testing::press(vcx, "enter");
    vcx.run_until_parked();
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "@query:denegada ");
    let chip = testing::bounds_of(vcx, "dronte-mention-query-denegada")
        .expect("the query ficha chip is painted");
    vcx.simulate_mouse_move(chip.center(), None, gpui::Modifiers::none());
    settle(vcx, "denied card", |vcx| {
        c.read_with(vcx, |c, _| c.test_dronte_card("@query:denegada").is_some())
    });
    let card = c
        .read_with(vcx, |c, _| c.test_dronte_card("@query:denegada"))
        .unwrap()
        .unwrap();
    assert_eq!(card.status.as_deref(), Some("denied"));
    assert_eq!(
        card.detail.as_deref(),
        Some("Las menciones están desactivadas en Dronte.")
    );
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "dronte-mention-card").is_some());
    assert!(testing::bounds_of(vcx, "dronte-card-detail").is_some());
}

#[gpui::test]
fn dronte_send_structure_only_never_requests_rows(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    let (service, fake) = spawn_fake_dronte("structure");
    install_dronte(vcx, service, false);
    ui_kit::testing::type_text(vcx, "@resultado");
    advance_ms(vcx, 150);
    settle(vcx, "resultado candidate", |vcx| {
        c.read_with(vcx, |c, _| {
            c.mention_state()
                .is_some_and(|(items, _)| items.iter().any(|i| i == "resultado"))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    testing::press(vcx, "enter");
    vcx.run_until_parked();
    assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "@resultado ");
    vcx.simulate_keystrokes("enter");
    settle(vcx, "rows dialog", |vcx| {
        testing::bounds_of(vcx, "dronte-rows-include").is_some()
    });
    assert!(testing::bounds_of(vcx, "dronte-rows-structure").is_some());
    assert_eq!(fake.count("rows"), 0, "no mention_rows before the answer");
    assert!(events.borrow().is_empty(), "not sent while waiting");
    testing::click_id(vcx, "dronte-rows-structure");
    settle(vcx, "send after Solo estructura", |_| {
        !events.borrow().is_empty()
    });
    assert_eq!(fake.count("rows"), 0, "Solo estructura never asks rows");
    let sent = match events.borrow().first() {
        Some(ComposerEvent::Send { text, .. }) => text.clone(),
        other => panic!("expected Send, got {other:?}"),
    };
    assert!(sent.contains("**@resultado**"), "{sent}");
    assert!(sent.contains("Último resultado"));
    assert!(sent.contains("local · facturacion"));
    assert!(sent.contains("3 filas · 2 columnas"));
    assert!(sent.contains("Columnas: id, nombre"));
    assert!(!sent.contains("Ana"), "rows not included: {sent}");
}

#[gpui::test]
fn dronte_send_include_requests_rows_and_appends_them(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let (c, vcx, events) = composer(cx, &e);
    let (service, fake) = spawn_fake_dronte("include");
    install_dronte(vcx, service, false);
    ui_kit::testing::type_text(vcx, "@resultado");
    advance_ms(vcx, 150);
    settle(vcx, "resultado candidate", |vcx| {
        c.read_with(vcx, |c, _| {
            c.mention_state()
                .is_some_and(|(items, _)| items.iter().any(|i| i == "resultado"))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    testing::press(vcx, "enter");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    settle(vcx, "rows dialog", |vcx| {
        testing::bounds_of(vcx, "dronte-rows-include").is_some()
    });
    testing::click_id(vcx, "dronte-rows-include");
    settle(vcx, "send after Incluir", |_| !events.borrow().is_empty());
    assert_eq!(fake.count("rows"), 1);
    let (text, attachments) = match events.borrow().first() {
        Some(ComposerEvent::Send { text, attachments }) => (text.clone(), attachments.clone()),
        other => panic!("expected Send, got {other:?}"),
    };
    // Structure plus rows is long: the message keeps the token and the rows travel as a
    // «@resultado» attachment (inlined into the prompt by the runtime).
    assert_eq!(text.trim(), "@resultado", "{text}");
    assert_eq!(attachments.len(), 1, "{attachments:?}");
    assert_eq!(
        chat_core::pasted::dronte_token(&attachments[0]).as_deref(),
        Some("@resultado")
    );
    let sent = std::fs::read_to_string(&attachments[0]).unwrap();
    let _ = std::fs::remove_file(&attachments[0]);
    assert!(sent.contains("**@resultado**"), "{sent}");
    assert!(sent.contains("Columnas: id, nombre"));
    assert!(sent.contains("| id | nombre |"), "{sent}");
    assert!(sent.contains("| 1 | Ana |"), "{sent}");
    assert!(sent.contains("| 2 | NULL |"), "{sent}");
}
