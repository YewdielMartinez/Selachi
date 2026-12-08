use super::*;

impl Render for ProfilesEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        self.ensure_loaded(cx);
        let list = self.list_group(cx);
        let mut col = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(20.0))
            .child(list);
        if let Some((text, err)) = self.notice.clone() {
            col = col.child(ui::banner(
                &t,
                if err { Icon::Alert } else { Icon::Check },
                if err { "No se pudo" } else { "Listo" },
                &text,
                None,
            ));
        }
        let _ = c;
        col.children(self.form_groups(cx))
    }
}
