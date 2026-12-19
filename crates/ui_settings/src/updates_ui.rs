//! Agent CLI updates in the Agents section: the cached check (`agents_driver::updates`), the
//! "Actualización disponible" badge per row, "Buscar actualizaciones" and the one-click update.
//!
//! Nothing here runs on a timer: the check happens on the host's single sleeping thread, or when
//! the user asks; an update is one background process whose output is shown in the row.

use std::collections::BTreeMap;
use std::path::PathBuf;

use agents_driver::updates::{self, Cache};
use gpui::{AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, Task, div, px};
use ui_kit::{AgentMark, GhostButton, Spinner};

use crate::agents::AgentRow;
use crate::ui::{PillTone, status_pill};
use crate::view::SettingsView;

/// Result of the last update of one CLI, kept for the row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastRun {
    pub ok: bool,
    pub output: String,
}

#[derive(Default)]
pub struct UpdatesState {
    pub cache: Option<Cache>,
    pub checking: bool,
    /// CLI being updated (one at a time: npm and the CLIs' own updaters share files).
    pub running: Option<&'static str>,
    pub last: BTreeMap<String, LastRun>,
    pub task: Option<Task<()>>,
}

/// `claude`, `codex`, ... of an Agents row.
pub fn cli_of(row: &AgentRow) -> Option<&'static str> {
    match row.mark {
        AgentMark::Claude => Some("claude"),
        AgentMark::Codex => Some("codex"),
        AgentMark::OpenCode => Some("opencode"),
        AgentMark::Gemini => Some("gemini"),
        _ => (row.name.eq_ignore_ascii_case("agy")).then_some("agy"),
    }
}

fn cache_file() -> Option<PathBuf> {
    store::paths::app_data_dir_path()
        .ok()
        .map(|d| updates::cache_path(&d))
}

/// What a row says about updates (pure, tested).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowUpdate {
    /// Nothing to show.
    None,
    Available {
        installed: String,
        latest: String,
    },
    /// The CLI cannot tell its latest version (`agy`): offer to run its updater.
    Unknown,
}

pub fn row_update(cli: &str, cache: Option<&Cache>) -> RowUpdate {
    let Some(e) = cache.and_then(|c| c.entry(cli)) else {
        return RowUpdate::None;
    };
    if e.has_update() {
        return RowUpdate::Available {
            installed: e.installed.clone().unwrap_or_default(),
            latest: e.latest.clone().unwrap_or_default(),
        };
    }
    if cli == "agy" {
        return RowUpdate::Unknown;
    }
    RowUpdate::None
}

impl SettingsView {
    /// Load the cached check from disk (a small file; no network).
    pub(crate) fn load_updates_cache(&mut self) {
        if let Some(p) = cache_file() {
            self.updates.cache = updates::load(&p);
        }
    }

    /// "Buscar actualizaciones": a forced check on the background executor.
    pub(crate) fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.updates.checking {
            return;
        }
        let Some(path) = cache_file() else { return };
        self.updates.checking = true;
        cx.notify();
        self.updates.task = Some(cx.spawn(async move |this, cx| {
            let cache = cx
                .background_executor()
                .spawn(async move {
                    let mut c = updates::refresh(&path, true);
                    // The user is looking at it: do not toast the same versions later.
                    let _ = c.take_unannounced();
                    let _ = updates::save(&path, &c);
                    c
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.updates.cache = Some(cache);
                s.updates.checking = false;
                s.updates.task = None;
                cx.notify();
            });
        }));
    }

    /// One-click update of `cli`; re-reads the version when the process ends.
    pub(crate) fn run_agent_update(&mut self, cli: &'static str, cx: &mut Context<Self>) {
        if self.updates.running.is_some() {
            return;
        }
        self.updates.running = Some(cli);
        self.updates.last.remove(cli);
        cx.notify();
        self.updates.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { updates::run_update(cli) })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.updates.running = None;
                s.updates.task = None;
                if outcome.ok
                    && let Some(v) = outcome.version.clone()
                {
                    s.apply_new_version(cli, v);
                }
                let output = if outcome.output.trim().is_empty() && !outcome.ok {
                    "La actualización falló sin mensaje.".to_string()
                } else {
                    outcome.output
                };
                s.updates.last.insert(
                    cli.to_string(),
                    LastRun {
                        ok: outcome.ok,
                        output,
                    },
                );
                cx.notify();
            });
        }));
    }

    /// After an update: the row and the cache show the version that is installed now.
    fn apply_new_version(&mut self, cli: &str, version: String) {
        if let Some(c) = self.updates.cache.as_mut() {
            if let Some(e) = c.entries.iter_mut().find(|e| e.name == cli) {
                e.installed = Some(version.clone());
            }
            if let Some(p) = cache_file() {
                let _ = updates::save(&p, c);
            }
        }
        if let crate::agents::AgentsState::Done(rows) = &mut self.agents {
            for r in rows.iter_mut().filter(|r| cli_of(r) == Some(cli)) {
                r.version = Some(version.clone());
            }
        }
    }

    /// The "Buscar actualizaciones" control of the section header.
    pub(crate) fn updates_check_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        if self.updates.checking {
            return div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_color(t.colors.muted)
                .child(Spinner::new(t.colors.accent))
                .child("Buscando…")
                .into_any_element();
        }
        GhostButton::new("agents-check-updates", &t, "Buscar actualizaciones")
            .on_click(cx.listener(|s, _, _, cx| s.check_updates(cx)))
            .into_any_element()
    }

    /// The line under an agent row: badge + button, running state, last output.
    pub(crate) fn update_extra(
        &self,
        row: &AgentRow,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let cli = cli_of(row)?;
        row.path.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let running_here = self.updates.running == Some(cli);
        let state = row_update(cli, self.updates.cache.as_ref());
        let last = self.updates.last.get(cli);
        if state == RowUpdate::None && !running_here && last.is_none() {
            return None;
        }
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .w_full()
            .min_w_0()
            .pl(px(46.0))
            .pr(px(16.0))
            .pb(px(10.0));
        let mut line = div().flex().flex_row().items_center().gap(px(10.0));
        let label = match &state {
            RowUpdate::Available { installed, latest } => {
                Some(format!("Actualización disponible · {installed} → {latest}"))
            }
            _ => None,
        };
        if let Some(label) = label {
            line = line.child(status_pill(&t, label, PillTone::Warn));
        }
        if running_here {
            line = line.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_color(c.muted)
                    .text_size(px(ty.ui_size_sm))
                    .child(Spinner::new(c.accent))
                    .child("Actualizando…"),
            );
        } else if state != RowUpdate::None {
            let (id, text) = match state {
                RowUpdate::Unknown => ("Buscar actualización", "Buscar actualización"),
                _ => ("Actualizar", "Actualizar"),
            };
            line = line.child(
                GhostButton::new(
                    SharedString::from(format!("agent-update-{cli}-{id}")),
                    &t,
                    text,
                )
                .on_click(cx.listener(move |s, _, _, cx| s.run_agent_update(cli, cx))),
            );
        }
        col = col.child(line);
        if state != RowUpdate::None || running_here {
            col = col.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(
                        "Las sesiones abiertas siguen con la versión anterior hasta reiniciarlas.",
                    ),
            );
        }
        if let Some(l) = last {
            col = col.child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(if l.ok { c.muted } else { c.error })
                    .child(SharedString::from(if l.ok {
                        format!("Actualizado. {}", l.output)
                    } else {
                        format!("No se pudo actualizar: {}", l.output)
                    })),
            );
        }
        Some(col.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_driver::updates::Entry;

    fn cache(name: &str, i: &str, l: Option<&str>) -> Cache {
        Cache {
            checked_at: 1,
            entries: vec![Entry {
                name: name.into(),
                installed: Some(i.into()),
                latest: l.map(Into::into),
            }],
            notified: BTreeMap::new(),
        }
    }

    #[test]
    fn newer_version_is_offered() {
        assert_eq!(
            row_update("claude", Some(&cache("claude", "2.1.312", Some("2.1.320")))),
            RowUpdate::Available {
                installed: "2.1.312".into(),
                latest: "2.1.320".into()
            }
        );
    }

    #[test]
    fn up_to_date_or_unchecked_shows_nothing() {
        assert_eq!(
            row_update("claude", Some(&cache("claude", "2.1.320", Some("2.1.320")))),
            RowUpdate::None
        );
        assert_eq!(row_update("claude", None), RowUpdate::None);
        assert_eq!(
            row_update("codex", Some(&cache("claude", "1.0.0", Some("2.0.0")))),
            RowUpdate::None
        );
    }

    #[test]
    fn agy_without_a_known_latest_offers_its_updater() {
        assert_eq!(
            row_update("agy", Some(&cache("agy", "1.5.20", None))),
            RowUpdate::Unknown
        );
    }
}
