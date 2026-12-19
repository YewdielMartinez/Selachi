//! Hover card and chips of the Dronte fichas inserted in the composer (M3).

use super::*;

/// State of the hover card of one inserted Dronte ficha.
#[derive(Clone, Debug)]
pub(crate) enum DronteCardState {
    Loading,
    Ready(Result<Box<MentionCard>, String>),
}

/// Debug selector / id fragment of a ficha chip (`@clientes` -> `clientes`).
pub(crate) fn dronte_chip_selector(token: &str) -> String {
    token
        .trim_start_matches('@')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

impl Composer {
    /// Pointer over a Dronte ficha chip: asks `mention_query` once and shows its card.
    pub(crate) fn on_dronte_chip_hover(
        &mut self,
        token: String,
        inside: bool,
        cx: &mut Context<Self>,
    ) {
        if !inside {
            if self.hovered_dronte.as_deref() == Some(token.as_str()) {
                self.hovered_dronte = None;
                cx.notify();
            }
            return;
        }
        if self.hovered_dronte.as_deref() == Some(token.as_str()) {
            return;
        }
        self.hovered_dronte = Some(token.clone());
        cx.notify();
        if self.dronte_cards.contains_key(&token) {
            return;
        }
        let Some(mention) = self.dronte_fichas.get(&token).cloned() else {
            return;
        };
        let Some(client) = crate::dronte::client(cx) else {
            return;
        };
        self.dronte_cards
            .insert(token.clone(), DronteCardState::Loading);
        let card_token = token;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.mention_query(&mention) })
                .await;
            let _ = this.update(cx, |c, cx| {
                c.dronte_cards
                    .insert(card_token, DronteCardState::Ready(result.map(Box::new)));
                cx.notify();
            });
        })
        .detach();
    }

    /// The chips of the Dronte mentions currently present in the field, above the text.
    pub(crate) fn dronte_mention_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.field.read(cx).text().to_string();
        let pairs: Vec<(String, Mention)> = self
            .dronte_fichas
            .iter()
            .map(|(token, mention)| (token.clone(), mention.clone()))
            .collect();
        let mut tokens: Vec<String> = find_mentions(&text, &pairs)
            .into_iter()
            .map(|hit| hit.token)
            .collect();
        tokens.sort();
        tokens.dedup();
        if tokens.is_empty() {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let chips: Vec<AnyElement> = tokens
            .into_iter()
            .map(|token| {
                let selector = format!("dronte-mention-{}", dronte_chip_selector(&token));
                let chip_id = format!("dronte-chip-{selector}");
                let hover_token = token.clone();
                let open_token = token.clone();
                div()
                    .id(SharedString::from(chip_id))
                    .debug_selector(move || selector)
                    .flex_none()
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_3)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .when(
                        self.hovered_dronte.as_deref() == Some(open_token.as_str()),
                        |d| d.bg(c.surface_4).border_1().border_color(c.accent),
                    )
                    .on_hover(cx.listener(move |this, inside: &bool, _, cx| {
                        this.on_dronte_chip_hover(hover_token.clone(), *inside, cx)
                    }))
                    .child(icon(Icon::Grid, 14.0, c.accent))
                    .child(SharedString::from(token))
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .children(chips)
                .into_any_element(),
        )
    }

    /// Floating card of the Dronte ficha under the pointer (`mention_query` answer).
    pub(crate) fn dronte_hover_card(&mut self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        let token = self.hovered_dronte.clone()?;
        let state = self.dronte_cards.get(&token).cloned()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let body: AnyElement = match state {
            DronteCardState::Loading => div()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child("Consultando Dronte…")
                .into_any_element(),
            DronteCardState::Ready(Err(_)) => div()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child("Dronte no está disponible")
                .into_any_element(),
            DronteCardState::Ready(Ok(card)) => {
                let denied = card.status.as_deref() == Some(dronte_link::mention_status::DENIED);
                let text_color = if denied { c.muted } else { c.text };
                let status_text = match card.status.as_deref() {
                    Some(dronte_link::mention_status::DENIED) => Some("Denegada"),
                    Some(dronte_link::mention_status::NOT_FOUND) => Some("No encontrada"),
                    Some(dronte_link::mention_status::ROWS_REQUIRE_PERMISSION) => {
                        Some("Las filas requieren permiso")
                    }
                    Some(other) => Some(other),
                    None => None,
                };
                let title = if card.title.trim().is_empty() {
                    token
                } else {
                    card.title.clone()
                };
                let mut column = div().flex().flex_col().gap(px(2.0)).child(
                    div()
                        .debug_selector(|| "dronte-card-title".to_string())
                        .text_size(px(ty.ui_size_md))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_color)
                        .child(SharedString::from(title)),
                );
                if let Some(subtitle) = card.subtitle.clone() {
                    column = column.child(
                        div()
                            .debug_selector(|| "dronte-card-subtitle".to_string())
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(subtitle)),
                    );
                }
                if let Some(detail) = card.detail.clone() {
                    column = column.child(
                        div()
                            .debug_selector(|| "dronte-card-detail".to_string())
                            .text_size(px(ty.ui_size_sm))
                            .text_color(if denied { c.muted } else { c.text })
                            .whitespace_normal()
                            .child(SharedString::from(detail)),
                    );
                }
                if let Some(status) = status_text {
                    column = column.child(
                        div()
                            .debug_selector(|| "dronte-card-status".to_string())
                            .text_size(px(ty.ui_size_xs))
                            .text_color(c.muted)
                            .child(SharedString::from(status.to_string())),
                    );
                }
                if !card.rows.is_empty() && !card.columns.is_empty() {
                    column = column.child(self.dronte_card_rows(&card));
                }
                column.into_any_element()
            }
        };
        Some(
            div()
                .absolute()
                .left(px(16.0))
                .bottom(relative(1.0))
                .mb(px(10.0))
                .w(px(380.0))
                .max_w_full()
                .p(px(10.0))
                .rounded(px(Radius::SM))
                .bg(c.surface_2)
                .border_1()
                .border_color(c.outline_soft)
                .occlude()
                .debug_selector(|| "dronte-mention-card".to_string())
                .child(body)
                .into_any_element(),
        )
    }

    /// Small preview of `card.rows` inside the hover card.
    fn dronte_card_rows(&self, card: &MentionCard) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut rows = div().flex().flex_col();
        let mut header = div().flex().flex_row().flex_none();
        for column in &card.columns {
            header = header.child(
                div()
                    .flex_none()
                    .w(px(110.0))
                    .px(px(6.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(SharedString::from(column.clone())),
            );
        }
        rows = rows.child(header);
        for row in card.rows.iter().take(10) {
            let mut line = div().flex().flex_row().flex_none();
            for col in 0..card.columns.len() {
                let value = row.get(col).cloned().flatten();
                let cell = match value {
                    Some(text) => div().text_color(c.text).child(SharedString::from(text)),
                    None => div().text_color(c.outline).italic().child("NULL"),
                };
                line = line.child(
                    div()
                        .flex_none()
                        .w(px(110.0))
                        .px(px(6.0))
                        .text_size(px(ty.ui_size_xs))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(cell),
                );
            }
            rows = rows.child(line);
        }
        div()
            .id("dronte-card-rows")
            .mt(px(4.0))
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_1)
            .overflow_x_scroll()
            .child(rows)
            .into_any_element()
    }
}
