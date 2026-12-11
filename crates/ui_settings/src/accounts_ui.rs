//! Agents section, "Cuentas de Claude": extra logins, each with its own `CLAUDE_CONFIG_DIR`.

use gpui::{AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, div, px};
use store::ClaudeAccount;
use ui_kit::GhostButton;

use crate::ui::{self, row};
use crate::view::{SettingsEvent, SettingsView};

/// The add field: Enter creates the account.
pub(crate) const ACCOUNT_ADD_FIELD: &str = "acct_add";

/// `acct.<i>.name` / `acct.<i>.dir`: the text of an account's fields.
pub(crate) fn account_field_value(accounts: &[ClaudeAccount], key: &str) -> Option<String> {
    let mut parts = key.strip_prefix("acct.")?.split('.');
    let a = accounts.get(parts.next()?.parse::<usize>().ok()?)?;
    match parts.next()? {
        "name" => Some(a.name.clone()),
        "dir" => Some(a.config_dir.clone()),
        _ => None,
    }
}

/// Apply the text of an account field. Empty text is refused (the account would be unusable).
pub(crate) fn apply_account_field(
    view: &mut SettingsView,
    key: &str,
    text: &str,
    cx: &mut Context<SettingsView>,
) {
    let mut parts = key.strip_prefix("acct.").unwrap_or_default().split('.');
    let (Some(i), Some(which)) = (
        parts.next().and_then(|s| s.parse::<usize>().ok()),
        parts.next(),
    ) else {
        return;
    };
    if i >= view.cfg.agents.claude_accounts.len() {
        return;
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        view.errors.insert(
            key.to_string(),
            if which == "name" {
                "Escribe un nombre."
            } else {
                "Elige una carpeta."
            }
            .to_string(),
        );
        view.sync_invalid(cx);
        cx.notify();
        return;
    }
    view.edit_field(key, cx, move |c| {
        let a = &mut c.agents.claude_accounts[i];
        if which == "name" {
            a.name = text;
        } else {
            a.config_dir = text;
        }
    });
}

impl SettingsView {
    /// The "Cuentas de Claude" group.
    pub(crate) fn claude_accounts_group(
        &mut self,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let accounts = self.cfg.agents.claude_accounts.clone();
        let active = self.cfg.agents.active_claude_account.clone();
        let mut rows: Vec<AnyElement> = Vec::new();
        rows.push(
            row(
                &t,
                narrow,
                "Cuenta predeterminada",
                Some(
                    "Sin cuenta elegida, Claude usa ~/.claude. Las cuentas de abajo tienen su propia carpeta (credenciales, ajustes e historial). La activa es la de los chats nuevos; también se cambia desde la barra inferior.".into(),
                ),
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(self.account_button(
                        cx,
                        "acct-use-default",
                        active.is_empty(),
                        String::new(),
                    ))
                    .child(
                        GhostButton::new("acct-login-default", &t, "Iniciar sesión").on_click(
                            cx.listener(|_, _, _, cx| {
                                cx.emit(SettingsEvent::LoginClaudeAccount { id: String::new() })
                            }),
                        ),
                    ),
                None,
            )
            .into_any_element(),
        );
        for (i, a) in accounts.iter().enumerate() {
            let name = self.input(cx, &format!("acct.{i}.name"), "Nombre", 220.0, false);
            let dir = self.input(
                cx,
                &format!("acct.{i}.dir"),
                "Carpeta de configuración",
                360.0,
                true,
            );
            let id = a.id.clone();
            let share = self.toggle(
                cx,
                format!("acct-share-{i}"),
                a.share_settings,
                move |s, on, cx| {
                    s.edit_cfg(cx, |c| c.agents.claude_accounts[i].share_settings = on);
                },
            );
            let login_id = a.id.clone();
            let login = GhostButton::new(format!("acct-login-{i}"), &t, "Iniciar sesión").on_click(
                cx.listener(move |_, _, _, cx| {
                    cx.emit(SettingsEvent::LoginClaudeAccount {
                        id: login_id.clone(),
                    })
                }),
            );
            let remove_id = a.id.clone();
            let remove = GhostButton::new(format!("acct-remove-{i}"), &t, "Quitar")
                .on_click(cx.listener(move |s, _, _, cx| s.remove_claude_account(&remove_id, cx)));
            let actions = div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(self.account_button(cx, &format!("acct-use-{i}"), active == id, id.clone()))
                .child(login)
                .child(remove);
            rows.push(row(&t, narrow, "Nombre", None, name, None).into_any_element());
            rows.push(
                row(
                    &t,
                    narrow,
                    "Carpeta",
                    Some("CLAUDE_CONFIG_DIR de esta cuenta. «Iniciar sesión» abre un diálogo con el enlace para entrar en el navegador.".into()),
                    dir,
                    None,
                )
                .into_any_element(),
            );
            rows.push(
                row(
                    &t,
                    narrow,
                    "Compartir ajustes",
                    Some("Copia CLAUDE.md, settings.json, skills, agents y commands de la cuenta predeterminada al iniciar sesión o al cambiar a esta. Nunca copia las credenciales.".into()),
                    share,
                    None,
                )
                .into_any_element(),
            );
            rows.push(row(&t, narrow, a.name.clone(), None, actions, None).into_any_element());
        }
        let add = self.input(
            cx,
            ACCOUNT_ADD_FIELD,
            "Nueva cuenta (nombre y Enter)",
            260.0,
            false,
        );
        let add_err = self
            .errors
            .get(ACCOUNT_ADD_FIELD)
            .cloned()
            .map(SharedString::from);
        rows.push(
            row(
                &t,
                narrow,
                "Añadir cuenta",
                Some("Su carpeta será %USERPROFILE%\\.claude-<nombre>. Después pulsa «Iniciar sesión».".into()),
                add,
                add_err,
            )
            .into_any_element(),
        );
        ui::group(&t, Some("Cuentas de Claude"), rows).into_any_element()
    }

    fn account_button(
        &self,
        cx: &mut Context<Self>,
        id: &str,
        is_active: bool,
        account: String,
    ) -> GhostButton {
        GhostButton::new(
            SharedString::from(id.to_string()),
            &self.theme,
            if is_active { "Activa" } else { "Usar" },
        )
        .on_click(cx.listener(move |s, _, _, cx| {
            let id = account.clone();
            s.edit_cfg(cx, |c| c.agents.active_claude_account = id);
        }))
    }

    /// Enter in the add field.
    pub(crate) fn add_claude_account(&mut self, cx: &mut Context<Self>) {
        let name = self.field_text(ACCOUNT_ADD_FIELD, cx);
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if self
            .cfg
            .agents
            .claude_accounts
            .iter()
            .any(|a| a.name.trim().eq_ignore_ascii_case(name))
        {
            self.errors.insert(
                ACCOUNT_ADD_FIELD.into(),
                "Ya existe una cuenta con ese nombre.".into(),
            );
            self.sync_invalid(cx);
            cx.notify();
            return;
        }
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let account = ClaudeAccount::new(name, &home, &self.cfg.agents.claude_accounts);
        self.errors.remove(ACCOUNT_ADD_FIELD);
        self.edit_cfg(cx, |c| c.agents.claude_accounts.push(account));
        if let Some(f) = self.fields.get(ACCOUNT_ADD_FIELD).cloned() {
            f.update(cx, |f, cx| f.set_text("", cx));
        }
        self.sync_invalid(cx);
        cx.notify();
    }

    /// "Quitar": the account leaves the list (its folder stays on disk). Chats that ran on it
    /// keep their folder; new chats fall back to the default account if it was the active one.
    fn remove_claude_account(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_string();
        self.edit_cfg(cx, |c| {
            c.agents.claude_accounts.retain(|a| a.id != id);
            if c.agents.active_claude_account == id {
                c.agents.active_claude_account.clear();
            }
        });
        self.fields.retain(|k, _| !k.starts_with("acct."));
        self.field_subs.retain(|k, _| !k.starts_with("acct."));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_fields_read_the_config() {
        let home = std::path::Path::new("C:/u");
        let a = ClaudeAccount::new("Trabajo", home, &[]);
        let list = vec![a];
        assert_eq!(
            account_field_value(&list, "acct.0.name").as_deref(),
            Some("Trabajo")
        );
        assert!(
            account_field_value(&list, "acct.0.dir")
                .unwrap()
                .ends_with(".claude-trabajo")
        );
        assert_eq!(account_field_value(&list, "acct.1.name"), None);
        assert_eq!(account_field_value(&list, "scrollback"), None);
    }
}
