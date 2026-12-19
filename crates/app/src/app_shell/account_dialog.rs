//! The Claude account dialog: "Cambiar de cuenta / Iniciar sesión" and "Cerrar sesión".
//!
//! It drives `claude auth login` in the background ([`agents_driver::claude_login`]): the dialog
//! shows the link the CLI prints ("Abrir en el navegador" + copy), asks for the code the browser
//! page shows, and when the CLI exits successfully the account becomes the one new chats use.
//! Chats that are running keep their own account (and their running turn). The CLI owns the
//! credentials: this file never reads, prints or stores a token, and the code typed here goes to
//! the CLI's stdin and nowhere else.
//!
//! Zero idle cost: the CLI's output reaches the dialog through a channel the task awaits; there
//! is no timer. Closing the dialog drops the session, which kills the CLI.

use std::path::PathBuf;

use agents_driver::claude_account::{self, AuthStatus};
use agents_driver::claude_login::{
    self, LOGIN_TIMEOUT, LoginEvent, LoginPhase, LoginSession, LoginSpec, LoginState,
};
use futures::StreamExt;
use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Entity, Focusable, IntoElement, ParentElement,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use theme::Radius;
use ui_kit::{Button, Card, CardTone, TextField, TextFieldEvent};

use super::AppShell;
use super::scheduler::overlay;
use crate::hint::Hint;

/// What the dialog knows about the account's sign-in.
pub(super) enum StatusView {
    Loading,
    Known(AuthStatus),
    /// The CLI did not answer (not installed, offline, timed out).
    Unknown,
}

/// One account the dialog works on: the default (`id` empty) or an extra one.
pub(super) struct AccountDialog {
    id: String,
    name: String,
    /// `CLAUDE_CONFIG_DIR` of the account; `None` = the default `~/.claude`.
    dir: Option<PathBuf>,
    exe: Option<PathBuf>,
    status: StatusView,
    login: LoginState,
    session: Option<LoginSession>,
    pump: Option<Task<()>>,
    code: Entity<TextField>,
    confirm_logout: bool,
    /// A short job is running ("Cerrando sesión…").
    busy: Option<&'static str>,
    notice: Option<String>,
    _sub: Subscription,
}

/// "ana@x.com · Team" (or just what is known).
pub(super) fn describe_status(s: &AuthStatus) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(e) = &s.email {
        parts.push(e.clone());
    }
    if let Some(p) = s.plan_label() {
        parts.push(p);
    } else if s.auth_method.as_deref() == Some("console") {
        parts.push("Consola (API)".to_string());
    }
    if parts.is_empty() {
        "Sesión iniciada".to_string()
    } else {
        parts.join(" · ")
    }
}

/// After a successful login the account becomes the active one unless it already is.
pub(super) fn should_activate(active: &str, logged: &str) -> bool {
    active != logged
}

impl AppShell {
    /// Opens the dialog for `account` (`None` = the one new chats use now).
    pub(super) fn open_account_dialog(
        &mut self,
        account: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = account.unwrap_or_else(|| self.config.agents.active_claude_account.clone());
        let found = self
            .config
            .agents
            .claude_accounts
            .iter()
            .find(|a| a.id == id)
            .cloned();
        let (id, name, dir) = match found {
            Some(a) => (a.id, a.name, Some(PathBuf::from(a.config_dir))),
            None => (String::new(), "Predeterminada".to_string(), None),
        };
        let theme = self.theme;
        let code = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Pega aquí el código")
        });
        let sub = cx.subscribe_in(
            &code,
            window,
            |this, _, ev: &TextFieldEvent, window, cx| match ev {
                TextFieldEvent::Submit => this.account_submit_code(cx),
                TextFieldEvent::Cancel => this.account_close(window, cx),
                _ => {}
            },
        );
        self.prompts.account = Some(AccountDialog {
            id,
            name,
            dir,
            exe: agents_driver::detect::locate("claude"),
            status: StatusView::Loading,
            login: LoginState::default(),
            session: None,
            pump: None,
            code,
            confirm_logout: false,
            busy: None,
            notice: None,
            _sub: sub,
        });
        self.account_refresh_status(cx);
        self.refresh(cx);
    }

    /// Closes the dialog; a login in progress is killed (the session is dropped).
    pub(super) fn account_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompts.account.take().is_some() {
            if let Some(slot) = self.active_id().and_then(|id| self.slot(id)) {
                slot.handle.focus(window, cx);
            }
            self.refresh(cx);
        }
    }

    /// `claude auth status` of the account, off the UI thread.
    fn account_refresh_status(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &mut self.prompts.account else {
            return;
        };
        let (Some(exe), dir, id) = (d.exe.clone(), d.dir.clone(), d.id.clone()) else {
            d.status = StatusView::Unknown;
            return;
        };
        d.status = StatusView::Loading;
        let job = cx
            .background_executor()
            .spawn(async move { claude_account::auth_status(&exe, dir.as_deref()) });
        cx.spawn(async move |this, cx| {
            let status = job.await;
            this.update(cx, |shell, cx| {
                if let Some(d) = shell.prompts.account.as_mut().filter(|d| d.id == id) {
                    d.status = status.map_or(StatusView::Unknown, StatusView::Known);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// "Iniciar sesión" / "Cambiar de cuenta": starts the CLI and listens to it.
    fn account_start_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.prompts.account else {
            return;
        };
        d.notice = None;
        d.confirm_logout = false;
        let Some(exe) = d.exe.clone() else {
            d.notice = Some("No se encontró Claude Code (`claude`) en el PATH.".to_string());
            cx.notify();
            return;
        };
        if !d.login.start() {
            return;
        }
        let spec = LoginSpec {
            exe,
            config_dir: d.dir.clone(),
            console: false,
            timeout: LOGIN_TIMEOUT,
        };
        let (session, mut rx) = match claude_login::start_login(&spec) {
            Ok(x) => x,
            Err(e) => {
                d.login.on_event(LoginEvent::Exited {
                    success: false,
                    timed_out: false,
                    detail: Some(format!("No se pudo iniciar Claude: {e}")),
                });
                cx.notify();
                return;
            }
        };
        d.session = Some(session);
        let id = d.id.clone();
        d.pump = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(ev) = rx.next().await {
                let id = id.clone();
                let alive = this.update_in(cx, |shell, window, cx| {
                    shell.account_event(&id, ev, window, cx)
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn account_event(
        &mut self,
        id: &str,
        ev: LoginEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.prompts.account.as_mut().filter(|d| d.id == id) else {
            return;
        };
        let was_url = d.login.url().is_some();
        d.login.on_event(ev);
        if !was_url && d.login.url().is_some() {
            let focus = d.code.read(cx).focus_handle(cx);
            window.focus(&focus);
        }
        if d.login.phase == LoginPhase::Done {
            d.session = None;
            let (id, name) = (d.id.clone(), d.name.clone());
            let active = self.config.agents.active_claude_account.clone();
            if should_activate(&active, &id) {
                self.set_active_claude_account(id, cx);
            } else {
                self.show_hint(Hint::text(format!("Sesión iniciada en «{name}»")), cx);
            }
            self.account_refresh_status(cx);
        } else if matches!(d.login.phase, LoginPhase::Failed(_) | LoginPhase::Cancelled) {
            d.session = None;
        }
        cx.notify();
    }

    fn account_submit_code(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &mut self.prompts.account else {
            return;
        };
        let code = d.code.read(cx).text().trim().to_string();
        if code.is_empty() || !matches!(d.login.phase, LoginPhase::WaitingCode { .. }) {
            return;
        }
        let sent = d
            .session
            .as_ref()
            .is_some_and(|s| s.send_code(&code).is_ok());
        if sent {
            d.login.code_submitted();
            d.notice = None;
            d.code.update(cx, |c, cx| c.set_text("", cx));
        } else {
            d.notice = Some("No se pudo enviar el código; inténtalo de nuevo.".to_string());
        }
        cx.notify();
    }

    fn account_cancel_login(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.prompts.account {
            d.login.cancel();
            if let Some(s) = d.session.take() {
                s.cancel();
            }
            d.pump = None;
            cx.notify();
        }
    }

    /// Confirmed "Cerrar sesión": the CLI removes its credentials (off the UI thread).
    fn account_logout(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &mut self.prompts.account else {
            return;
        };
        let Some(exe) = d.exe.clone() else {
            return;
        };
        d.confirm_logout = false;
        d.busy = Some("Cerrando sesión…");
        let (dir, id, name) = (d.dir.clone(), d.id.clone(), d.name.clone());
        let job = cx
            .background_executor()
            .spawn(async move { claude_account::logout(&exe, dir.as_deref()) });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |shell, cx| {
                let ok = res.is_ok();
                if let Some(d) = shell.prompts.account.as_mut().filter(|d| d.id == id) {
                    d.busy = None;
                    d.notice = res.err();
                }
                if ok {
                    shell.show_hint(Hint::text(format!("Sesión cerrada en «{name}»")), cx);
                }
                shell.account_refresh_status(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The dialog.
    pub(super) fn account_overlay(&self, d: &AccountDialog, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (backdrop, keys) = (cx.entity(), cx.entity());
        let muted = |text: SharedString| {
            div()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(text)
        };
        let signed = match &d.status {
            StatusView::Loading => muted("Comprobando la sesión…".into()),
            StatusView::Unknown => {
                muted("No se pudo consultar la sesión (¿está instalado `claude`?).".into())
            }
            StatusView::Known(s) if s.logged_in => div()
                .text_size(px(ty.ui_size_md))
                .text_color(c.success)
                .child(SharedString::from(describe_status(s))),
            StatusView::Known(_) => muted("Sin sesión iniciada.".into()),
        };
        let mut form = Card::new(&t)
            .tone(CardTone::High, &t)
            .radius(Radius::MD)
            .p_4()
            .w(px(480.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(ty.ui_size_lg))
                    .text_color(c.text)
                    .child(SharedString::from(format!("Cuenta de Claude · {}", d.name))),
            )
            .child(signed);
        if let Some(n) = &d.notice {
            form = form.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.error)
                    .child(SharedString::from(n.clone())),
            );
        }
        if let Some(b) = d.busy {
            form = form.child(muted(b.into()));
        }

        let mut buttons: Vec<AnyElement> = Vec::new();
        let close = Button::ghost("acct-close", &t, "Cerrar").on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.account_close(window, cx)),
        );
        match &d.login.phase {
            LoginPhase::WaitingUrl => {
                form = form.child(muted("Preparando el inicio de sesión…".into()));
                buttons.push(self.cancel_login_button(cx));
            }
            LoginPhase::WaitingCode { url, prompt } => {
                form = self.link_block(form, url, cx);
                form = form.child(muted(
                    if *prompt {
                        "Inicia sesión en el navegador y pega aquí el código que te muestra."
                    } else {
                        "Inicia sesión en el navegador; si te da un código, pégalo aquí."
                    }
                    .into(),
                ));
                form = form.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(Radius::MD))
                        .bg(c.surface_3)
                        .child(d.code.clone()),
                );
                buttons.push(self.cancel_login_button(cx));
                buttons.push(
                    Button::primary("acct-send", &t, "Enviar código")
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.account_submit_code(cx)),
                        )
                        .into_any_element(),
                );
            }
            LoginPhase::Submitting { url } => {
                form = self.link_block(form, url, cx);
                form = form.child(muted("Verificando el código…".into()));
                buttons.push(self.cancel_login_button(cx));
            }
            LoginPhase::Done => {
                form = form.child(
                    div()
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.success)
                        .child("Listo: los chats nuevos usan esta cuenta."),
                );
                buttons.push(close.into_any_element());
            }
            phase => {
                if let LoginPhase::Failed(msg) = phase {
                    form = form.child(
                        div()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.error)
                            .child(SharedString::from(msg.clone())),
                    );
                } else if matches!(phase, LoginPhase::Cancelled) {
                    form = form.child(muted("Inicio de sesión cancelado.".into()));
                }
                let logged = matches!(&d.status, StatusView::Known(s) if s.logged_in);
                if d.confirm_logout {
                    form = form.child(muted(
                        "¿Cerrar la sesión de esta cuenta? Los chats que la usan pedirán iniciar sesión otra vez."
                            .into(),
                    ));
                    buttons.push(
                        Button::ghost("acct-logout-no", &t, "Cancelar")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(d) = &mut this.prompts.account {
                                    d.confirm_logout = false;
                                    cx.notify();
                                }
                            }))
                            .into_any_element(),
                    );
                    buttons.push(
                        Button::primary("acct-logout-yes", &t, "Cerrar sesión")
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.account_logout(cx)),
                            )
                            .into_any_element(),
                    );
                } else {
                    buttons.push(close.into_any_element());
                    if logged && d.busy.is_none() {
                        buttons.push(
                            Button::ghost("acct-logout", &t, "Cerrar sesión")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if let Some(d) = &mut this.prompts.account {
                                        d.confirm_logout = true;
                                        cx.notify();
                                    }
                                }))
                                .into_any_element(),
                        );
                    }
                    buttons.push(
                        Button::primary(
                            "acct-login",
                            &t,
                            if logged {
                                "Cambiar de cuenta"
                            } else {
                                "Iniciar sesión"
                            },
                        )
                        .disabled(d.busy.is_some())
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.account_start_login(window, cx)
                        }))
                        .into_any_element(),
                    );
                }
            }
        }
        let form = form.child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(8.0))
                .children(buttons),
        );
        overlay(
            "account-dialog",
            t.colors.scrim,
            move |window, cx| {
                backdrop.update(cx, |s, cx| {
                    // A click outside never abandons a login by accident.
                    if !s
                        .prompts
                        .account
                        .as_ref()
                        .is_some_and(|d| d.login.is_active())
                    {
                        s.account_close(window, cx)
                    }
                })
            },
            move |e, window, cx| {
                if e.keystroke.key == "escape" {
                    keys.update(cx, |s, cx| s.account_close(window, cx));
                    cx.stop_propagation();
                }
            },
            form.into_any_element(),
        )
    }

    fn cancel_login_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::ghost("acct-cancel", &self.theme, "Cancelar")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.account_cancel_login(cx)))
            .into_any_element()
    }

    /// The link with "Abrir en el navegador" and "Copiar enlace".
    fn link_block(&self, form: Card, url: &str, cx: &mut Context<Self>) -> Card {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (open_url, copy_url) = (url.to_string(), url.to_string());
        form.child(
            div()
                .max_h(px(54.0))
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(SharedString::from(url.to_string())),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(
                    Button::tonal("acct-open", &t, "Abrir en el navegador").on_click(
                        cx.listener(move |_, _: &ClickEvent, _, cx| cx.open_url(&open_url)),
                    ),
                )
                .child(
                    Button::ghost("acct-copy", &t, "Copiar enlace").on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                            this.show_hint(Hint::text("Enlace copiado"), cx);
                        },
                    )),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_line_shows_email_and_plan() {
        let s = AuthStatus {
            logged_in: true,
            email: Some("ana@x.com".into()),
            subscription: Some("max".into()),
            ..AuthStatus::default()
        };
        assert_eq!(describe_status(&s), "ana@x.com · Max");
        let api = AuthStatus {
            logged_in: true,
            auth_method: Some("console".into()),
            ..AuthStatus::default()
        };
        assert_eq!(describe_status(&api), "Consola (API)");
        let bare = AuthStatus {
            logged_in: true,
            ..AuthStatus::default()
        };
        assert_eq!(describe_status(&bare), "Sesión iniciada");
    }

    #[test]
    fn a_login_activates_its_account_only_when_it_is_not_active() {
        assert!(should_activate("", "work"));
        assert!(should_activate("home", ""));
        assert!(!should_activate("work", "work"));
    }
}
