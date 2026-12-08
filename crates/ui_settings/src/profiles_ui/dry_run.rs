use super::*;

impl ProfilesEditor {
    /// What a run of the form's profile would really get.
    pub(super) fn dry_run_panel(&self, e: &Effective, files: &[ContextFile]) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let line = |label: &str, value: String| -> AnyElement {
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(150.0))
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(label.to_string())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.text)
                        .child(SharedString::from(value)),
                )
                .into_any_element()
        };
        let mut col = div()
            .id("profile-dry-run-panel")
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(ty.ui_size_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.muted)
                    .child("Límites efectivos (no se ejecuta nada)"),
            )
            .child(line(
                "Permiso",
                profiles::permission_label(&e.permission).to_string(),
            ))
            .child(line(
                "Worktree",
                if e.worktree {
                    if e.worktree_forced {
                        "sí (obligatorio con «Aceptar ediciones»)".into()
                    } else {
                        "sí".into()
                    }
                } else {
                    "no".into()
                },
            ))
            .child(line(
                "Tiempo máximo",
                crate::delegation_ui::minutes_text(e.timeout_secs) + " min",
            ))
            .child(line(
                "Presupuesto",
                e.budget_tokens
                    .map_or("el de Delegación".to_string(), |b| format!("{b} tokens")),
            ))
            .child(line(
                "Aprobación",
                profiles::approvals_label(&e.approvals).to_string(),
            ))
            .child(line("Profundidad máxima", e.depth.to_string()));
        if !files.is_empty() {
            let missing = files.iter().filter(|f| f.bytes.is_none()).count();
            col = col.child(line(
                "Contexto",
                format!(
                    "{} archivo{}{}",
                    files.len(),
                    if files.len() == 1 { "" } else { "s" },
                    if missing > 0 {
                        format!(" ({missing} no existen)")
                    } else {
                        String::new()
                    }
                ),
            ));
        }
        for n in &e.notes {
            col = col.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(format!("· {n}"))),
            );
        }
        col.into_any_element()
    }

}
