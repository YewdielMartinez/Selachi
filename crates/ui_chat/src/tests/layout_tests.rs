//! Layout tests: narrow chat column (~240 px) must keep message bubbles and text inside the
//! column without horizontal overflow.

use super::*;
use crate::row_view::row_id;
use crate::rows::RowKind;
use gpui::{Context, IntoElement, ParentElement as _, Render, Styled as _, Window, div, px, size};

const LONG_USER_MSG: &str = "Esta es una frase bastante larga que debería envolverse dentro de la burbuja del usuario sin salirse del borde derecho";
const LONG_TOKEN_MSG: &str = "Reinicia C:\\Users\\venta\\Desktop\\Terminal\\crates\\ui_chat\\src\\very_long_unbroken_token_path_name.rs ahora";
const LONG_ASSISTANT_MD: &str = "Aquí tienes un párrafo largo de respuesta del asistente que debe envolverse correctamente dentro de la columna estrecha con `un_identificador_muy_largo_sin_espacios_para_probar_el_corte`.\n\n- Primer elemento de lista con texto largo que también debe ajustarse a la columna\n\n```rust\nlet very_long_line_of_code = \"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\";\n```\n";

fn narrow_thread<'a>(
    cx: &'a mut TestAppContext,
    user_msg: &str,
    assistant_md: &str,
    width: f32,
) -> (Env, Entity<ChatView>, &'a mut VisualTestContext) {
    let md = assistant_md.to_string();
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
    let (view, vcx, rt) = thread_view(cx, &e);
    vcx.simulate_resize(size(px(width), px(1800.0)));
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.send(user_msg.into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    settle(vcx, "rows synced", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, RowKind::Text { .. }))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    (e, view, vcx)
}

#[gpui::test]
fn narrow_chat_wraps_user_and_assistant_bubbles_within_column(cx: &mut TestAppContext) {
    let width = 240.0;
    let (_e, view, vcx) = narrow_thread(cx, LONG_USER_MSG, LONG_ASSISTANT_MD, width);

    let (user_key, text_key) = view.read_with(vcx, |v, _| {
        let u = v
            .rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::User { .. }))
            .map(|r| r.key.clone())
            .expect("user row");
        let t = v
            .rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::Text { .. }))
            .map(|r| r.key.clone())
            .expect("text row");
        (u, t)
    });

    let bubble_sel = format!("user-bubble-{}", row_id(&user_key));
    let bubble_b = ui_kit::testing::bounds_of(vcx, &bubble_sel).expect("user bubble bounds");
    assert!(
        bubble_b.left() >= px(0.0) && bubble_b.right() <= px(width),
        "user bubble escaped column 0..{width}: {bubble_b:?}"
    );

    let user_g = view
        .read_with(vcx, |v, _| {
            v.selections.get(&(user_key.clone(), 0)).cloned()
        })
        .expect("user selection group");
    let user_b = user_g.bounds_of(0).expect("user text bounds");
    assert!(
        user_b.left() >= bubble_b.left() && user_b.right() <= bubble_b.right(),
        "user text {user_b:?} escaped its bubble {bubble_b:?}"
    );
    assert!(
        user_b.size.height > px(30.0),
        "long user text should wrap onto multiple lines: {user_b:?}"
    );

    let text_g = view
        .read_with(vcx, |v, _| {
            v.selections.get(&(text_key.clone(), 0)).cloned()
        })
        .expect("assistant selection group");
    for seg in text_g.painted_segments() {
        let b = text_g.bounds_of(seg).expect("segment bounds");
        assert!(
            b.left() >= px(0.0) && b.right() <= px(width),
            "assistant seg {seg} escaped column 0..{width}: {b:?}"
        );
    }
}

#[gpui::test]
fn narrow_chat_contains_long_unbroken_token_in_user_bubble(cx: &mut TestAppContext) {
    let width = 240.0;
    let (_e, view, vcx) = narrow_thread(cx, LONG_TOKEN_MSG, "ok", width);
    let user_key = view.read_with(vcx, |v, _| {
        v.rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::User { .. }))
            .map(|r| r.key.clone())
            .expect("user row")
    });
    let bubble_sel = format!("user-bubble-{}", row_id(&user_key));
    let bubble_b = ui_kit::testing::bounds_of(vcx, &bubble_sel).expect("user bubble bounds");
    assert!(
        bubble_b.left() >= px(0.0) && bubble_b.right() <= px(width),
        "long token bubble escaped column 0..{width}: {bubble_b:?}"
    );
    let user_g = view
        .read_with(vcx, |v, _| v.selections.get(&(user_key, 0)).cloned())
        .expect("user selection group");
    let user_b = user_g.bounds_of(0).expect("user text bounds");
    assert!(
        user_b.left() >= bubble_b.left() && user_b.right() <= bubble_b.right(),
        "long token text {user_b:?} escaped its bubble {bubble_b:?}"
    );
    assert!(
        user_b.size.height > px(40.0),
        "long unbroken token should wrap onto multiple lines: {user_b:?}"
    );
}

#[gpui::test]
fn narrow_chat_in_split_pane_and_after_resize_stays_within_column(cx: &mut TestAppContext) {
    struct SplitHost {
        chat: Entity<ChatView>,
        pane_w: f32,
    }
    impl Render for SplitHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_row()
                .child(div().w(px(self.pane_w)).h_full().child(self.chat.clone()))
                .child(div().flex_1().h_full())
        }
    }

    let e = env(
        cx,
        FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: LONG_ASSISTANT_MD.into(),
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
    let chat_cell: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let cell2 = chat_cell.clone();
    let (host, vcx) = cx.add_window_view(move |_, cx| {
        let chat = cx.new(|cx| ChatView::loading(hub, Theme::dark(), cx));
        *cell2.borrow_mut() = Some(chat.clone());
        SplitHost {
            chat,
            pane_w: 800.0,
        }
    });
    let view = chat_cell.borrow().clone().unwrap();
    let rt2 = rt.clone();
    view.update(vcx, |v, cx| v.bind_runtime(rt2, cx));
    vcx.simulate_resize(size(px(1200.0), px(1800.0)));
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.send(LONG_USER_MSG.into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    settle(vcx, "rows synced", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, RowKind::Text { .. }))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();

    // Now shrink the split pane from 720 px down to 240 px and repaint.
    host.update(vcx, |h, cx| {
        h.pane_w = 240.0;
        cx.notify();
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();

    let (user_key, text_key) = view.read_with(vcx, |v, _| {
        let u = v
            .rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::User { .. }))
            .map(|r| r.key.clone())
            .expect("user row");
        let t = v
            .rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::Text { .. }))
            .map(|r| r.key.clone())
            .expect("text row");
        (u, t)
    });
    let bubble_sel = format!("user-bubble-{}", row_id(&user_key));
    let bubble_b = ui_kit::testing::bounds_of(vcx, &bubble_sel).expect("split user bubble bounds");
    assert!(
        bubble_b.left() >= px(0.0) && bubble_b.right() <= px(240.0),
        "split user bubble escaped 240px pane after resize: {bubble_b:?}"
    );
    let user_g = view
        .read_with(vcx, |v, _| v.selections.get(&(user_key, 0)).cloned())
        .expect("user group");
    let user_b = user_g.bounds_of(0).expect("user bounds");
    assert!(
        user_b.left() >= bubble_b.left() && user_b.right() <= bubble_b.right(),
        "split user text {user_b:?} escaped its bubble {bubble_b:?}"
    );
    let text_g = view
        .read_with(vcx, |v, _| v.selections.get(&(text_key, 0)).cloned())
        .expect("text group");
    for seg in text_g.painted_segments() {
        let b = text_g.bounds_of(seg).expect("seg bounds");
        assert!(
            b.left() >= px(0.0) && b.right() <= px(240.0),
            "split assistant seg {seg} escaped 240px pane: {b:?}"
        );
    }
}

const LONG_COMPOSER_TEXT: &str = r"Necesito que revises el parser de argumentos y expliques con detalle cómo se resuelven los valores por defecto cuando la línea de comandos es muy larga y contiene muchas rutas absolutas como C:\Users\venta\Desktop\Terminal\crates\ui_chat\src\composer.rs y también texto en prosa que debería envolverse al ancho de la caja del composer sin salirse nunca por el borde derecho de la ventana.";

#[gpui::test]
fn composer_long_text_stays_inside_its_card(cx: &mut TestAppContext) {
    let e = env(cx, FakeFactory::silent());
    let hub = e.hub.clone();
    let project = e.project();
    let (view, vcx) =
        cx.add_window_view(move |_, cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
    for w in [520.0f32, 800.0, 1280.0] {
        vcx.simulate_resize(size(px(w), px(900.0)));
        vcx.run_until_parked();
        view.update(vcx, |v, cx| v.debug_compose(LONG_COMPOSER_TEXT, cx));
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        ui_kit::layout_probe::start();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        let boxes = ui_kit::layout_probe::take();
        let fields: Vec<_> = boxes
            .iter()
            .filter(|b| b.kind == ui_kit::layout_probe::BoxKind::Field)
            .collect();
        assert!(!fields.is_empty(), "no field reported at {w}px");
        for f in fields {
            eprintln!("draft width {w}: field bounds {:?}", f.bounds);
            assert!(
                f.bounds.right() <= px(w + 1.0) && f.bounds.left() >= px(-1.0),
                "composer field escaped the {w}px window: {:?}",
                f.bounds
            );
        }
    }
}

/// The painted extent of the composer's text vs its field box. Returns `(field, max_right, rows)`.
fn measure_field_text(
    view: &Entity<ChatView>,
    vcx: &mut VisualTestContext,
    label: &str,
) -> (gpui::Bounds<gpui::Pixels>, gpui::Pixels, usize) {
    use gpui::EntityInputHandler as _;
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    ui_kit::layout_probe::start();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let boxes = ui_kit::layout_probe::take();
    let fb = boxes
        .iter()
        .find(|b| b.kind == ui_kit::layout_probe::BoxKind::Field)
        .map(|b| b.bounds)
        .expect("field");
    let field = view.read_with(vcx, |v, cx| v.composer().read(cx).field().clone());
    let text = field.read_with(vcx, |f, _| f.text().to_string());
    let mut utf16 = Vec::new();
    let mut off = 0usize;
    for ch in text.chars() {
        utf16.push((off, off + ch.len_utf16()));
        off += ch.len_utf16();
    }
    let total = off;
    let (mut max_right, mut ys) = (px(0.0), Vec::new());
    vcx.update(|window, cx| {
        field.update(cx, |f, cx| {
            for (a, b) in &utf16 {
                if let Some(r) = f.bounds_for_range(*a..*b, fb, window, cx) {
                    max_right = max_right.max(r.right());
                    ys.push(f32::from(r.top()));
                }
            }
            let _ = f.bounds_for_range(0..total, fb, window, cx);
        });
    });
    let mut rows: Vec<i32> = ys.iter().map(|y| (y * 4.0).round() as i32).collect();
    rows.sort_unstable();
    rows.dedup();
    eprintln!(
        "{label}: field {:?} (right {:?}) painted max_right {max_right:?} rows {} text_len {}",
        fb,
        fb.right(),
        rows.len(),
        text.len()
    );
    (fb, max_right, rows.len())
}

/// A host that gives the chat a pane much narrower than the window, with a sibling filling the
/// rest (the app's main-zone-with-right-panel shape).
struct SplitHost {
    chat: Entity<ChatView>,
    pane_w: f32,
    sibling_w: Option<f32>,
}

impl Render for SplitHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let sibling = self.sibling_w.map_or_else(
            || div().flex_1().min_w_0().h_full().into_any_element(),
            |w| div().w(px(w)).flex_none().h_full().into_any_element(),
        );
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(
                div()
                    .w(px(self.pane_w))
                    .flex_none()
                    .h_full()
                    .child(self.chat.clone()),
            )
            .child(sibling)
    }
}

fn assert_field_inside(
    view: &Entity<ChatView>,
    vcx: &mut VisualTestContext,
    label: &str,
    zone: f32,
) -> (gpui::Bounds<gpui::Pixels>, gpui::Pixels, usize) {
    let (fb, max_right, rows) = measure_field_text(view, vcx, label);
    assert!(
        fb.left() >= px(0.0) && fb.right() <= px(zone + 1.0),
        "{label}: field {fb:?} escaped the {zone}px chat zone"
    );
    assert!(
        max_right <= fb.right() + px(1.0),
        "{label}: text painted past the field ({max_right:?} > {:?}, {rows} rows)",
        fb.right()
    );
    (fb, max_right, rows)
}

fn draft_in_split(
    cx: &mut TestAppContext,
    pane_w: f32,
    sibling_w: Option<f32>,
) -> (Entity<ChatView>, Entity<SplitHost>, &mut VisualTestContext) {
    let e = env(cx, FakeFactory::silent());
    let hub = e.hub.clone();
    let project = e.project();
    let cell: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let cell2 = cell.clone();
    let (host, vcx) = cx.add_window_view(move |_, cx| {
        let chat = cx.new(|cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
        *cell2.borrow_mut() = Some(chat.clone());
        SplitHost {
            chat,
            pane_w,
            sibling_w,
        }
    });
    let view = cell.borrow().clone().unwrap();
    (view, host, vcx)
}

#[gpui::test]
fn composer_long_text_stays_inside_a_narrow_draft_zone(cx: &mut TestAppContext) {
    // Window 1280, chat in an 800 px pane beside a 480 px panel.
    let (view, host, vcx) = draft_in_split(cx, 800.0, Some(480.0));
    vcx.simulate_resize(size(px(1280.0), px(900.0)));
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.debug_compose(LONG_COMPOSER_TEXT, cx));
    vcx.run_until_parked();
    assert_field_inside(&view, vcx, "draft split 800", 800.0);
    // Shrinking the zone below the composer's max must follow the box (this is the regression).
    for pw in [760.0f32, 600.0, 480.0, 360.0] {
        host.update(vcx, |h, cx| {
            h.pane_w = pw;
            cx.notify();
        });
        vcx.run_until_parked();
        assert_field_inside(&view, vcx, &format!("draft split shrink {pw}"), pw);
    }
    // And growing it back.
    for pw in [600.0f32, 800.0] {
        host.update(vcx, |h, cx| {
            h.pane_w = pw;
            cx.notify();
        });
        vcx.run_until_parked();
        assert_field_inside(&view, vcx, &format!("draft split grow {pw}"), pw);
    }
}

#[gpui::test]
fn composer_long_text_stays_inside_a_narrow_thread_zone(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "ok".into(),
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
    let cell: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let cell2 = cell.clone();
    let (host, vcx) = cx.add_window_view(move |_, cx| {
        let chat = cx.new(|cx| ChatView::loading(hub, Theme::dark(), cx));
        *cell2.borrow_mut() = Some(chat.clone());
        SplitHost {
            chat,
            pane_w: 920.0,
            sibling_w: Some(360.0),
        }
    });
    let view = cell.borrow().clone().unwrap();
    let rt2 = rt.clone();
    view.update(vcx, |v, cx| v.bind_runtime(rt2, cx));
    vcx.simulate_resize(size(px(1280.0), px(900.0)));
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.send("hola".into(), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    settle(vcx, "rows synced", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, RowKind::Text { .. }))
        })
    });
    // Compose while the chat is wide, then open the side panel (narrow the chat zone).
    view.update(vcx, |v, cx| v.debug_compose(LONG_COMPOSER_TEXT, cx));
    vcx.run_until_parked();
    assert_field_inside(&view, vcx, "thread split 920", 920.0);
    for pw in [760.0f32, 700.0, 600.0] {
        host.update(vcx, |h, cx| {
            h.pane_w = pw;
            cx.notify();
        });
        vcx.run_until_parked();
        assert_field_inside(&view, vcx, &format!("thread split shrink {pw}"), pw);
    }
}

#[gpui::test]
fn composer_long_unbroken_token_stays_inside_a_narrow_zone(cx: &mut TestAppContext) {
    // A path-shaped word with no spaces must still wrap inside a very narrow zone, never
    // pushing the field wider than the chat column.
    let token = format!("C:{}", r"\very_long_unbroken_directory_name".repeat(12));
    let (view, host, vcx) = draft_in_split(cx, 800.0, Some(480.0));
    vcx.simulate_resize(size(px(1280.0), px(900.0)));
    vcx.run_until_parked();
    for pw in [800.0f32, 300.0, 240.0] {
        host.update(vcx, |h, cx| {
            h.pane_w = pw;
            cx.notify();
        });
        vcx.run_until_parked();
        view.update(vcx, |v, cx| v.debug_compose(&token, cx));
        assert_field_inside(&view, vcx, &format!("token split {pw}"), pw);
    }
}

/// While a panel is dragged, the chat zone narrows a few px every frame. The conversation must
/// keep painting on each of those frames (the reported bug: it went black until the drag ended,
/// because the body was laid out with an indefinite width and collapsed to 0 px).
#[gpui::test]
fn the_conversation_keeps_painting_while_the_zone_is_dragged(cx: &mut TestAppContext) {
    let e = env(
        cx,
        FakeFactory::new(|_, _| {
            vec![
                Step::now(AgentEvent::Status(AgentStatus::Working)),
                Step::now(AgentEvent::Text {
                    text: "ok".into(),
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
    let cell: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let cell2 = cell.clone();
    let start_w = 740.0_f32;
    let (host, vcx) = cx.add_window_view(move |_, cx| {
        let chat = cx.new(|cx| ChatView::loading(hub, Theme::dark(), cx));
        *cell2.borrow_mut() = Some(chat.clone());
        SplitHost {
            chat,
            pane_w: start_w,
            sibling_w: None,
        }
    });
    let view = cell.borrow().clone().unwrap();
    let rt2 = rt.clone();
    view.update(vcx, |v, cx| v.bind_runtime(rt2, cx));
    vcx.simulate_resize(size(px(1200.0), px(900.0)));
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.send(LONG_USER_MSG.repeat(8), vec![], cx));
    assert!(rt.wait_for(Duration::from_secs(10), |s| s.status == ThreadStatus::Done));
    settle(vcx, "rows synced", |vcx| {
        view.update(vcx, |v, cx| v.sync(cx));
        view.read_with(vcx, |v, _| {
            v.rows
                .iter()
                .any(|r| matches!(r.kind, RowKind::Text { .. }))
        })
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();

    let user_key = view.read_with(vcx, |v, _| {
        v.rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::User { .. }))
            .map(|r| r.key.clone())
            .expect("user row")
    });
    let bubble_sel = format!("user-bubble-{}", row_id(&user_key));

    // Drag the splitter: the chat pane shrinks 8 px per frame, every frame painted.
    let mut w = start_w;
    while w > start_w - 320.0 {
        w -= 8.0;
        host.update(vcx, |h, cx| {
            h.pane_w = w;
            cx.notify();
        });
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        let bubble = ui_kit::testing::bounds_of(vcx, &bubble_sel)
            .unwrap_or_else(|| panic!("chat went blank at pane width {w}"));
        assert!(
            bubble.size.width > px(0.0) && bubble.size.height > px(0.0),
            "empty bubble at pane width {w}: {bubble:?}"
        );
        let user_g = view
            .read_with(vcx, |v, _| {
                v.selections.get(&(user_key.clone(), 0)).cloned()
            })
            .expect("user selection group");
        let b = user_g.bounds_of(0).expect("user text painted");
        assert!(
            b.size.width > px(0.0) && b.size.height > px(0.0),
            "empty user text at pane width {w}: {b:?}"
        );
        let body = ui_kit::testing::bounds_of(vcx, "thread-body").expect("thread body painted");
        assert!(
            body.size.width > px(0.0),
            "conversation laid out at 0 width while dragging (pane {w}): {body:?}"
        );
    }
}

struct SqueezeHost {
    chat: Entity<ChatView>,
    neighbour: f32,
}

impl Render for SqueezeHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(div().flex_1().min_w_0().h_full().child(self.chat.clone()))
            .child(div().w(px(self.neighbour)).flex_none().h_full())
    }
}

#[gpui::test]
fn composer_text_stays_inside_a_zone_squeezed_by_a_wide_neighbour(cx: &mut TestAppContext) {
    // A flex row where the chat is `flex_1` and a fixed wide neighbour squeezes it: the wrap must
    // follow the squeezed width, not the window's.
    let e = env(cx, FakeFactory::silent());
    let hub = e.hub.clone();
    let project = e.project();
    let cell: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let cell2 = cell.clone();
    let (host, vcx) = cx.add_window_view(move |_, cx| {
        let chat = cx.new(|cx| ChatView::draft(hub, Theme::dark(), Some(project), cx));
        *cell2.borrow_mut() = Some(chat.clone());
        SqueezeHost {
            chat,
            neighbour: 900.0,
        }
    });
    let view = cell.borrow().clone().unwrap();
    vcx.simulate_resize(size(px(1200.0), px(900.0)));
    vcx.run_until_parked();
    view.update(vcx, |v, cx| v.debug_compose(LONG_COMPOSER_TEXT, cx));
    vcx.run_until_parked();
    for n in [900.0f32, 800.0, 700.0] {
        host.update(vcx, |h, cx| {
            h.neighbour = n;
            cx.notify();
        });
        vcx.run_until_parked();
        assert_field_inside(&view, vcx, &format!("squeeze neighbour {n}"), 1200.0 - n);
    }
}

fn center_y(b: gpui::Bounds<gpui::Pixels>) -> f32 {
    f32::from(b.origin.y) + f32::from(b.size.height) / 2.0
}

/// Opens the plans panel and waits until it has painted.
fn open_plans_panel(
    view: &Entity<ChatView>,
    vcx: &mut VisualTestContext,
) -> gpui::Bounds<gpui::Pixels> {
    view.update(vcx, |v, cx| v.request_plans(cx));
    settle(vcx, "plans panel painted", |vcx| {
        vcx.update(|w, _| w.refresh());
        ui_kit::testing::bounds_of(vcx, "plans-panel").is_some()
    });
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    ui_kit::testing::bounds_of(vcx, "plans-panel").expect("plans panel bounds")
}

#[gpui::test]
fn header_items_share_one_center_line_including_the_more_menu(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, _rt, _key) = plan_view(cx, &e);
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let plans = ui_kit::testing::bounds_of(vcx, "thread-plans").expect("plans button");
    let more = ui_kit::testing::bounds_of(vcx, "thread-more").expect("more button");
    let d = (center_y(plans) - center_y(more)).abs();
    assert!(
        d <= 1.0,
        "⋯ rides off the header line: plans {plans:?} more {more:?}"
    );
    // Both sit in the 52 px header row.
    assert!(
        f32::from(more.origin.y) >= 0.0 && f32::from(more.bottom()) <= 52.5,
        "{more:?}"
    );
    drop(view);
}

#[gpui::test]
fn plans_panel_docks_on_the_right_and_narrows_the_conversation(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, _rt, _key) = plan_view(cx, &e);
    let window_w = 1000.0;
    let before = view.read_with(vcx, |v, _| v.viewport_w);
    let panel = open_plans_panel(&view, vcx);
    let w = f32::from(panel.size.width);
    assert!(
        (w - 340.0).abs() <= 8.0,
        "docked panel is ~340 px wide (minus the splitter handle): {panel:?}"
    );
    assert!(
        (f32::from(panel.right()) - window_w).abs() <= 1.5,
        "docked on the right edge: {panel:?}"
    );
    let after = view.read_with(vcx, |v, _| v.viewport_w);
    assert!(
        after < before - 300.0,
        "the conversation gives the panel its room: {before} -> {after}"
    );
    // The header button toggles it closed again.
    view.update(vcx, |v, cx| v.request_plans(cx));
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    assert!(
        view.read_with(vcx, |v, _| v.plans.panel.is_none()),
        "the button closes it"
    );
    // The conversation takes its room back.
    assert!(view.read_with(vcx, |v, _| (v.viewport_w - before).abs() <= 1.0));
}

#[gpui::test]
fn plans_panel_is_a_drawer_over_a_narrow_chat(cx: &mut TestAppContext) {
    let e = env(cx, plan_script());
    let (view, vcx, _rt, _key) = plan_view(cx, &e);
    vcx.simulate_resize(size(px(600.0), px(800.0)));
    vcx.run_until_parked();
    let before = view.read_with(vcx, |v, _| v.viewport_w);
    let panel = open_plans_panel(&view, vcx);
    assert!(f32::from(panel.size.width) <= 341.0, "{panel:?}");
    assert!((f32::from(panel.right()) - 600.0).abs() <= 1.5, "{panel:?}");
    let after = view.read_with(vcx, |v, _| v.viewport_w);
    assert!(
        (after - before).abs() <= 1.0,
        "a drawer does not narrow the chat: {before} -> {after}"
    );
}

#[gpui::test]
fn dragging_a_table_border_resizes_the_columns(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point};
    let md = "| Clave | Nombre | Ciudad |\n| --- | --- | --- |\n| 1 | Ana | Monterrey |\n| 2 | Luis | Saltillo |\n";
    let (_e, _view, vcx) = narrow_thread(cx, "tabla", md, 900.0);
    let sel = "md-table-resize-0-0";
    let before = ui_kit::testing::bounds_of(vcx, sel).expect("border handle of column 1");
    assert!(ui_kit::testing::bounds_of(vcx, "md-table-resize-0-2").is_none(), "no handle after the last column");
    let at = before.center();
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    let to = point(at.x + px(80.0), at.y);
    vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    let after = ui_kit::testing::bounds_of(vcx, sel).expect("handle after drag");
    let moved = f32::from(after.left() - before.left());
    assert!((moved - 80.0).abs() < 2.0, "border follows the mouse: moved {moved}");
    // The next border did not move: the width came from the neighbour column.
    // Moving the mouse after the release does nothing.
    vcx.simulate_mouse_move(point(to.x + px(60.0), to.y), None, Modifiers::none());
    vcx.run_until_parked();
    let still = ui_kit::testing::bounds_of(vcx, sel).unwrap();
    assert_eq!(still.left(), after.left());
}
