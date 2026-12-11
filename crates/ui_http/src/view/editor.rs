//! The "Autenticación y aserciones" section of the selected request: a bearer token field, the
//! OAuth2 client-credentials settings and the response assertions. Everything is written back to
//! the `.http` file as plain lines (`Authorization: Bearer ...`, `# @oauth2 ...`, `# @assert ...`),
//! so the file stays valid for any other tool; a chat draft is edited in memory.

use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, ParentElement, SharedString, Styled,
    Subscription, div, px,
};
use http_core::{Assertion, OAuth2};
use panel_api::Icon;
use theme::Theme;
use ui_kit::{Disclosure, IconButton, TextField, TextFieldEvent};

use super::*;

/// The text fields of the selected request.
pub(super) struct AuthEditor {
    key: (PathBuf, usize, u64),
    bearer: gpui::Entity<TextField>,
    token_url: gpui::Entity<TextField>,
    client_id: gpui::Entity<TextField>,
    client_secret: gpui::Entity<TextField>,
    scope: gpui::Entity<TextField>,
    new_assert: gpui::Entity<TextField>,
    _subs: Vec<Subscription>,
}

/// One change of the selected request.
pub(crate) enum Edit {
    /// `Some(token)` writes `Authorization: Bearer token`; `None` removes a bearer header.
    Bearer(Option<String>),
    OAuth(Option<OAuth2>),
    Asserts(Vec<String>),
}

fn field(
    theme: Theme,
    text: &str,
    placeholder: &str,
    secret: bool,
    cx: &mut Context<HttpPanel>,
) -> gpui::Entity<TextField> {
    let text = text.to_string();
    let placeholder = placeholder.to_string();
    cx.new(move |cx| {
        let field = TextField::new(theme, cx)
            .with_text(&text)
            .placeholder(placeholder)
            .font_size(11.0);
        if secret { field.password(true) } else { field }
    })
}

impl HttpPanel {
    /// Rebuilds the fields when the selected request (or the loaded file) changed. Edits that this
    /// section writes do not rebuild it, so typing is never interrupted.
    pub(super) fn sync_editor(&mut self, cx: &mut Context<Self>) {
        if !self.state.editor_open() {
            return;
        }
        let (Some(doc), Some(index)) = (self.state.doc().cloned(), self.state.selected()) else {
            self.editor = None;
            return;
        };
        let Some(request) = doc.requests().get(index) else {
            self.editor = None;
            return;
        };
        let key = (doc.path.clone(), index, self.state.doc_rev());
        if self.editor.as_ref().is_some_and(|editor| editor.key == key) {
            return;
        }
        let theme = self.ctx.theme;
        let bearer = http_core::auth::bearer_of(&request.headers).unwrap_or("");
        let oauth = request.oauth2.clone().unwrap_or_default();
        let editor = AuthEditor {
            key,
            bearer: field(theme, bearer, "{{token}}", true, cx),
            token_url: field(
                theme,
                &oauth.token_url,
                "https://auth.ejemplo.com/token",
                false,
                cx,
            ),
            client_id: field(theme, &oauth.client_id, "{{clientId}}", false, cx),
            client_secret: field(theme, &oauth.client_secret, "{{clientSecret}}", true, cx),
            scope: field(theme, &oauth.scope, "read write", false, cx),
            new_assert: field(theme, "", "status == 200   ·   $.ok exists", false, cx),
            _subs: Vec::new(),
        };
        let mut subs = Vec::new();
        subs.push(
            cx.subscribe(&editor.bearer, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Blur | TextFieldEvent::Submit) {
                    this.commit_bearer(cx);
                }
            }),
        );
        for entity in [
            &editor.token_url,
            &editor.client_id,
            &editor.client_secret,
            &editor.scope,
        ] {
            subs.push(cx.subscribe(entity, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Blur | TextFieldEvent::Submit) {
                    this.commit_oauth(cx);
                }
            }));
        }
        subs.push(
            cx.subscribe(&editor.new_assert, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Submit) {
                    this.add_assertion(cx);
                }
            }),
        );
        self.editor = Some(AuthEditor {
            _subs: subs,
            ..editor
        });
    }

    fn selected_request(&self) -> Option<(usize, http_core::Request)> {
        let doc = self.state.doc()?;
        let index = self.state.selected()?;
        Some((index, doc.requests().get(index)?.clone()))
    }

    fn commit_bearer(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let text = editor.bearer.read(cx).text().trim().to_string();
        let text = text
            .strip_prefix("Bearer ")
            .unwrap_or(&text)
            .trim()
            .to_string();
        let Some((_, request)) = self.selected_request() else {
            return;
        };
        let current = http_core::auth::bearer_of(&request.headers).unwrap_or("");
        if text == current {
            return;
        }
        if text.is_empty() {
            // Only a bearer header is removed: a Basic or custom Authorization stays.
            if http_core::auth::bearer_of(&request.headers).is_none() {
                return;
            }
            self.apply_edit(Edit::Bearer(None), cx);
        } else {
            self.apply_edit(Edit::Bearer(Some(text)), cx);
        }
    }

    fn commit_oauth(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let read = |field: &gpui::Entity<TextField>| field.read(cx).text().trim().to_string();
        let config = OAuth2 {
            token_url: read(&editor.token_url),
            client_id: read(&editor.client_id),
            client_secret: read(&editor.client_secret),
            scope: read(&editor.scope),
        };
        // The line is written to the .http file, which is often committed: a literal secret is
        // refused, only a `{{variable}}` (resolved from the environment at send time) is kept.
        if !config.client_secret.is_empty() && !config.client_secret.contains("{{") {
            self.state.set_notice(Some(
                "El secreto debe ser una variable, como {{clientSecret}}: el archivo .http no guarda secretos."
                    .into(),
            ));
            cx.notify();
            return;
        }
        let Some((_, request)) = self.selected_request() else {
            return;
        };
        let next = (!config.token_url.is_empty()).then_some(config);
        if next == request.oauth2 {
            return;
        }
        self.apply_edit(Edit::OAuth(next), cx);
    }

    fn add_assertion(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let new_assert = editor.new_assert.clone();
        let text = new_assert.read(cx).text().trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Err(error) = Assertion::parse(&text) {
            self.state.set_notice(Some(error));
            cx.notify();
            return;
        }
        let Some((_, request)) = self.selected_request() else {
            return;
        };
        let mut list = request.asserts;
        list.push(text);
        new_assert.update(cx, |field, cx| field.set_text("", cx));
        self.apply_edit(Edit::Asserts(list), cx);
    }

    fn remove_assertion(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some((_, request)) = self.selected_request() else {
            return;
        };
        let mut list = request.asserts;
        if at < list.len() {
            list.remove(at);
            self.apply_edit(Edit::Asserts(list), cx);
        }
    }

    /// Writes `edit` into the selected request: the `.http` file (re-read afterwards) or, for a
    /// chat draft, the in-memory request.
    pub(crate) fn apply_edit(&mut self, edit: Edit, cx: &mut Context<Self>) {
        let Some(doc) = self.state.doc().cloned() else {
            return;
        };
        let Some((index, request)) = self.selected_request() else {
            return;
        };
        if doc.postman {
            self.state.set_notice(Some(
                "Las colecciones de Postman no se editan aquí: impórtala para convertirla en .http."
                    .to_string(),
            ));
            cx.notify();
            return;
        }
        if doc.scratch {
            self.state
                .update_request(index, |request| edit_in_memory(request, edit));
            cx.notify();
            return;
        }
        let on_disk = match std::fs::read_to_string(&doc.path) {
            Ok(text) => text,
            Err(error) => {
                self.state
                    .set_notice(Some(format!("No se pudo leer el archivo: {error}")));
                cx.notify();
                return;
            }
        };
        if on_disk != doc.text {
            self.state.set_notice(Some(
                "El archivo cambió en disco: recarga la lista (↻) antes de editar.".to_string(),
            ));
            cx.notify();
            return;
        }
        let edited = match &edit {
            Edit::Bearer(value) => http_core::set_header(
                &on_disk,
                request.line,
                "Authorization",
                value
                    .as_ref()
                    .map(|token| format!("Bearer {token}"))
                    .as_deref(),
            ),
            Edit::OAuth(config) => {
                let lines: Vec<String> = config.iter().map(OAuth2::to_line).collect();
                http_core::set_directives(&on_disk, request.line, "oauth2", &lines)
            }
            Edit::Asserts(list) => {
                http_core::set_directives(&on_disk, request.line, "assert", list)
            }
        };
        let Some(edited) = edited else {
            self.state.set_notice(Some(
                "No se encontró la petición en el archivo: recarga la lista (↻).".to_string(),
            ));
            cx.notify();
            return;
        };
        match std::fs::write(&doc.path, &edited) {
            Ok(()) => {
                self.state.refresh_doc(Doc::load(&doc.path));
                self.state
                    .set_notice(Some("Petición guardada en el archivo.".to_string()));
            }
            Err(error) => self
                .state
                .set_notice(Some(format!("No se pudo guardar el archivo: {error}"))),
        }
        cx.notify();
    }

    fn labeled(theme: &Theme, label: &'static str, field: gpui::Entity<TextField>) -> AnyElement {
        let ty = theme.typography;
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .min_w(px(0.))
            .child(
                div()
                    .w(px(78.))
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(theme.colors.muted)
                    .child(label),
            )
            .child(div().flex_1().min_w(px(0.)).child(field))
            .into_any_element()
    }

    fn assertion_rows(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let ty = theme.typography;
        let Some((_, request)) = self.selected_request() else {
            return Vec::new();
        };
        request
            .asserts
            .iter()
            .enumerate()
            .map(|(index, text)| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .min_w(px(0.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(ty.mono_family)
                            .text_size(px(ty.ui_size_xs))
                            .text_color(theme.colors.text)
                            .child(text.clone()),
                    )
                    .child(
                        IconButton::new(
                            SharedString::from(format!("http-assert-del-{index}")),
                            theme,
                            Icon::Close,
                        )
                        .size(22.0)
                        .icon_size(11.0)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.remove_assertion(index, cx);
                            },
                        )),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// The collapsible section. Empty when no request is selected.
    pub(super) fn editor_section(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.state.selected().is_none() || self.state.doc().is_none() {
            return div().into_any_element();
        }
        let c = theme.colors;
        let ty = theme.typography;
        let this = cx.entity().downgrade();
        let mut disclosure = Disclosure::new(
            "http-editor",
            theme,
            "Autenticación y aserciones",
            self.state.editor_open(),
        )
        .toggled_at(self.toggled_at)
        .on_toggle(move |_open, _, cx| {
            let _ = this.update(cx, |panel, cx| {
                panel.state.toggle_editor();
                panel.toggled_at = Some(Instant::now());
                cx.notify();
            });
        });
        if let Some(editor) = self.editor.as_ref().filter(|_| self.state.editor_open()) {
            let section = |title: &'static str| {
                div()
                    .pt(px(4.))
                    .text_size(px(ty.ui_size_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(title)
            };
            let hint = |text: &'static str| {
                div()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(text)
            };
            let body = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(6.))
                .child(section("Bearer"))
                .child(Self::labeled(theme, "Token", editor.bearer.clone()))
                .child(hint(
                    "Escribe la cabecera Authorization: Bearer. Admite {{variables}}.",
                ))
                .child(section("OAuth2 · client credentials"))
                .child(Self::labeled(theme, "URL token", editor.token_url.clone()))
                .child(Self::labeled(theme, "Client ID", editor.client_id.clone()))
                .child(Self::labeled(theme, "Secreto", editor.client_secret.clone()))
                .child(Self::labeled(theme, "Scope", editor.scope.clone()))
                .child(hint(
                    "El token se pide al ejecutar y se guarda en memoria hasta que caduca. Guarda el secreto en una variable.",
                ))
                .child(section("Aserciones"))
                .children(self.assertion_rows(theme, cx))
                .child(Self::labeled(theme, "Nueva", editor.new_assert.clone()))
                .child(hint(
                    "status == 200 · status in 2xx · $.data[0].id == 5 · $.ok exists · header content-type contains json",
                ));
            disclosure = disclosure.body(body);
        }
        disclosure.into_any_element()
    }
}

fn edit_in_memory(request: &mut http_core::Request, edit: Edit) {
    match edit {
        Edit::Bearer(Some(token)) => http_core::auth::set_header(
            &mut request.headers,
            ("Authorization".to_string(), format!("Bearer {token}")),
        ),
        Edit::Bearer(None) => request
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization")),
        Edit::OAuth(config) => request.oauth2 = config,
        Edit::Asserts(list) => request.asserts = list,
    }
}
