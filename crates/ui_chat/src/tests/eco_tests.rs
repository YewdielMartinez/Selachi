//! `SendToComposer` in the composer, and the "Guardar en Quetzal" event.

use super::*;
use eco_link::Attachment;

fn file(name: &str, mime: &str, content: &[u8]) -> Attachment {
    Attachment {
        name: name.into(),
        mime: mime.into(),
        content: content.to_vec(),
    }
}

#[gpui::test]
fn received_text_and_files_land_in_the_composer_without_sending(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::new(|_, _| Vec::new()));
    let hub = e.hub;
    let (composer, vcx) = cx.add_window_view(move |_, cx| Composer::new(hub, Theme::dark(), cx));
    let sent = Rc::new(RefCell::new(0));
    let seen = sent.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&composer, move |_, ev: &ComposerEvent, _| {
            if matches!(
                ev,
                ComposerEvent::Send { .. } | ComposerEvent::SendNow { .. }
            ) {
                *seen.borrow_mut() += 1;
            }
        })
        .detach();
    });
    let failed = composer.update(vcx, |c, cx| {
        c.set_text("antes", cx);
        c.receive_external(
            "mira\r\nesto\u{7}",
            vec![
                file("../../consulta.sql", "application/sql", b"select 1;\nselect 2;"),
                file("..\\CON.png", "image/png", b"png"),
            ],
            cx,
        )
    });
    vcx.run_until_parked();
    assert_eq!(failed, 0);
    composer.update(vcx, |c, cx| {
        let text = c.text(cx);
        assert!(text.starts_with("antes\n\nmira\nesto"), "{text:?}");
        let files = c.attachments().to_vec();
        assert_eq!(files.len(), 2);
        assert!(chat_core::pasted::is_pasted_text(&files[0]));
        assert_eq!(c.external_name(&files[0]), Some("consulta.sql"));
        assert_eq!(
            chat_core::pasted::read_inline(&files[0]).as_deref(),
            Some("select 1;\nselect 2;")
        );
        assert_eq!(
            files[1].file_name().and_then(|n| n.to_str()),
            Some("_CON.png")
        );
        assert!(files[1].starts_with(std::env::temp_dir().join(chat_core::pasted::PASTE_DIR)));
    });
    assert_eq!(*sent.borrow(), 0, "a received message is never sent");
}

#[gpui::test]
fn a_very_long_received_text_becomes_a_chip(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::new(|_, _| Vec::new()));
    let hub = e.hub;
    let (composer, vcx) = cx.add_window_view(move |_, cx| Composer::new(hub, Theme::dark(), cx));
    composer.update(vcx, |c, cx| {
        c.receive_external(&"x\n".repeat(100), Vec::new(), cx);
        assert_eq!(c.text(cx), "");
        assert_eq!(c.attachments().len(), 1);
    });
}
