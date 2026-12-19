//! Ajustes › Taste: the user's learned preferences (`~/.selachi/taste.md`), the switch that sends
//! them to the agents and the decision made for each project (`~/.selachi/taste.json`).
//!
//! Nothing here goes through `config.toml`: the files belong to `chat_core::taste`, the same ones
//! the chat reads when a thread is about to start. They are read when the section is opened (and
//! again whenever it is re-opened), never watched.

use std::path::PathBuf;

use chat_core::taste::{Decision, TasteStore};
use gpui::{
    AnyElement, AppContext as _, Context, FontWeight, IntoElement, ParentElement, SharedString,
    Styled, div, px,
};
use ui_kit::{Button, EnterMode, TextField, TextFieldEvent};

use crate::ui::{self, PillTone, plain_row, row, status_pill};
use crate::view::SettingsView;

/// Key of the editor in [`SettingsView::fields`].
const EDITOR_KEY: &str = "taste_text";

/// Data of the Taste section.
pub(crate) struct TasteState {
    pub store: Option<TasteStore>,
    pub loaded: bool,
    pub enabled: bool,
    /// What `taste.md` held when it was last read or saved (the editor is dirty when it differs).
    pub saved_text: String,
    /// Decisions by normalized project root, in key order.
    pub decisions: Vec<(String, Decision)>,
    pub error: Option<String>,
    /// "Guardado" until the next edit.
    pub just_saved: bool,
}

impl TasteState {
    /// `dir` is the taste folder; `None` is `~/.selachi` (and nothing in tests, which never read
    /// the real home).
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        let store = match dir {
            Some(d) => Some(TasteStore::new(d)),
            None if cfg!(test) => None,
            None => TasteStore::user(),
        };
        Self {
            store,
            loaded: false,
            enabled: true,
            saved_text: String::new(),
            decisions: Vec::new(),
            error: None,
            just_saved: false,
        }
    }
}

impl SettingsView {
    /// Reads the files and makes the editor; re-opening the section reads them again (the chat may
    /// have added a preference meanwhile) without touching text the user is editing.
    pub(crate) fn ensure_taste(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.taste.store.clone() else {
            self.taste.loaded = true;
            return;
        };
        let text = store.load_text();
        let cfg = store.config();
        self.taste.enabled = cfg.enabled;
        self.taste.decisions = cfg.projects.into_iter().collect();
        match self.fields.get(EDITOR_KEY).cloned() {
            Some(editor) => {
                let dirty = editor.read(cx).text() != self.taste.saved_text;
                if !dirty && editor.read(cx).text() != text {
                    editor.update(cx, |f, cx| f.set_text(&text, cx));
                }
            }
            None => {
                let theme = self.theme;
                let initial = text.clone();
                let editor = cx.new(|cx| {
                    TextField::area(theme, cx)
                        .lines(6, 14)
                        .enter_mode(EnterMode::Newline)
                        .monospace(true)
                        .placeholder("- Siempre usa tabs\n- Respuestas cortas, sin resumen final")
                        .with_text(&initial)
                });
                let sub = cx.subscribe(&editor, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Changed) {
                        this.taste.just_saved = false;
                        cx.notify();
                    }
                });
                self.field_subs.insert(EDITOR_KEY.to_string(), sub);
                self.fields.insert(EDITOR_KEY.to_string(), editor);
            }
        }
        self.taste.saved_text = text;
        self.taste.loaded = true;
        cx.notify();
    }

    /// "Enviar mis preferencias a los agentes".
    pub(crate) fn set_taste_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(store) = self.taste.store.clone() else {
            return;
        };
        match store.set_enabled(on) {
            Ok(()) => {
                self.taste.enabled = on;
                self.taste.error = None;
            }
            Err(e) => self.taste.error = Some(format!("No se pudo guardar el ajuste: {e}")),
        }
        cx.notify();
    }

    /// "Guardar": the editor's text becomes `taste.md`.
    pub(crate) fn save_taste_text(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.taste.store.clone() else {
            return;
        };
        let text = self.field_text(EDITOR_KEY, cx);
        match store.save_text(&text) {
            Ok(()) => {
                self.taste.saved_text = text;
                self.taste.error = None;
                self.taste.just_saved = true;
            }
            Err(e) => self.taste.error = Some(format!("No se pudo guardar tus preferencias: {e}")),
        }
        cx.notify();
    }

    /// "Olvidar": the project is asked about again.
    pub(crate) fn forget_taste_project(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(store) = self.taste.store.clone() else {
            return;
        };
        match store.forget(key) {
            Ok(()) => {
                self.taste.decisions.retain(|(k, _)| k != key);
                self.taste.error = None;
            }
            Err(e) => self.taste.error = Some(format!("No se pudo olvidar el proyecto: {e}")),
        }
        cx.notify();
    }

    pub(crate) fn taste_section(
        &mut self,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !self.taste.loaded {
            self.ensure_taste(cx);
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut blocks: Vec<AnyElement> = Vec::new();
        let Some(store) = self.taste.store.clone() else {
            blocks.push(
                ui::note(
                    &t,
                    "No se encontró tu carpeta de usuario, así que no hay dónde guardar el taste.",
                )
                .into_any_element(),
            );
            return blocks;
        };

        let enabled = self.toggle(cx, "taste-enabled", self.taste.enabled, |s, on, cx| {
            s.set_taste_enabled(on, cx)
        });
        blocks.push(
            ui::group(
                &t,
                Some("Envío"),
                vec![
                    row(
                        &t,
                        narrow,
                        "Enviar mis preferencias a los agentes",
                        Some(
                            "Antes de empezar un hilo en un proyecto nuevo se te pregunta si las envías. \
                             Apagado, no se pregunta ni se envía nada."
                                .into(),
                        ),
                        enabled,
                        None,
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
        );

        // the editor
        let editor = self.fields.get(EDITOR_KEY).cloned();
        let dirty = editor
            .as_ref()
            .is_some_and(|e| e.read(cx).text() != self.taste.saved_text);
        let save = Button::primary("taste-save", &t, "Guardar")
            .disabled(!dirty)
            .on_click(cx.listener(|s, _, _, cx| s.save_taste_text(cx)));
        let status = if self.taste.just_saved {
            "Guardado"
        } else if dirty {
            "Cambios sin guardar"
        } else {
            ""
        };
        let path_note = format!(
            "Una preferencia por línea, en Markdown. Archivo: {}",
            store.taste_path().display()
        );
        blocks.push(
            ui::group(
                &t,
                Some("Mis preferencias"),
                vec![
                    plain_row(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .min_w_0()
                            .gap(px(10.0))
                            .children(editor.map(|e| div().w_full().min_w_0().child(e)))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(save)
                                    .child(
                                        div()
                                            .text_size(px(ty.ui_size_sm))
                                            .text_color(c.muted)
                                            .child(SharedString::from(status)),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_size(px(ty.ui_size_xs))
                                    .text_color(c.muted)
                                    .child(SharedString::from(path_note)),
                            ),
                    )
                    .into_any_element(),
                ],
            )
            .into_any_element(),
        );

        // the per-project decisions
        let decisions = self.taste.decisions.clone();
        let rows: Vec<AnyElement> = if decisions.is_empty() {
            vec![
                plain_row(ui::note(
                    &t,
                    "Aún no has decidido ningún proyecto: se te pregunta antes de su primer mensaje.",
                ))
                .into_any_element(),
            ]
        } else {
            decisions
                .into_iter()
                .enumerate()
                .map(|(ix, (key, decision))| {
                    let (label, tone) = match decision {
                        Decision::Always => ("Siempre", PillTone::Ok),
                        Decision::Never => ("Nunca", PillTone::Neutral),
                    };
                    let forget_key = key.clone();
                    plain_row(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .w_full()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(ty.ui_size_md))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c.text)
                                    .child(SharedString::from(key)),
                            )
                            .child(div().flex_none().child(status_pill(&t, label, tone)))
                            .child(
                                div().flex_none().child(
                                    Button::ghost(format!("taste-forget-{ix}"), &t, "Olvidar")
                                        .tooltip("Se volverá a preguntar en este proyecto")
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.forget_taste_project(&forget_key, cx)
                                        })),
                                ),
                            ),
                    )
                    .into_any_element()
                })
                .collect()
        };
        blocks.push(ui::group(&t, Some("Proyectos"), rows).into_any_element());

        if let Some(err) = self.taste.error.clone() {
            blocks.push(
                div()
                    .px(px(4.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.error)
                    .child(SharedString::from(err))
                    .into_any_element(),
            );
        }
        blocks.push(
            ui::note(
                &t,
                "En un chat, «/taste <texto>» añade una preferencia y «Guardar como preferencia» \
                 aparece bajo los mensajes que la dicen.",
            )
            .into_any_element(),
        );
        blocks
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{Entity, TestAppContext};
    use store::Config;
    use store::config::TEMPLATE;
    use theme::Theme;
    use ui_kit::testing;
    use viewer_svc::grammars::GrammarRegistry;

    use super::*;
    use crate::net::LocalFetcher;
    use crate::view::{Section, SettingsOptions};

    struct Win {
        _dir: tempfile::TempDir,
        store: TasteStore,
        view: Entity<SettingsView>,
    }

    fn open(cx: &mut TestAppContext) -> (Win, &mut gpui::VisualTestContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, TEMPLATE).unwrap();
        let config = Config::load_from(&path).unwrap().config;
        let taste_dir = dir.path().join(".selachi");
        let store = TasteStore::new(&taste_dir);
        store.save_text("- Siempre usa tabs\n").unwrap();
        store
            .set_decision(std::path::Path::new("C:/Work/App"), Decision::Always)
            .unwrap();
        store
            .set_decision(std::path::Path::new("C:/Work/Other"), Decision::Never)
            .unwrap();
        let options = SettingsOptions {
            registry: Some(Arc::new(GrammarRegistry::new(dir.path().join("plugins")))),
            fetcher: Some(Arc::new(LocalFetcher {
                archives_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../packaging/grammars/dist"),
            })),
            taste_dir: Some(taste_dir),
            ..SettingsOptions::new(path, "0.0.1")
        };
        let (view, vcx) = testing::open_window(cx, |_, cx| {
            SettingsView::new(config, Theme::dark(), options, cx)
        });
        (
            Win {
                _dir: dir,
                store,
                view,
            },
            vcx,
        )
    }

    #[gpui::test]
    fn the_section_lists_the_decisions_and_toggles_the_switch(cx: &mut TestAppContext) {
        let (w, vcx) = open(cx);
        w.view
            .update(vcx, |v, cx| v.set_section(Section::Taste, cx));
        vcx.run_until_parked();
        assert!(testing::bounds_of(vcx, "taste-enabled").is_some());
        assert!(testing::bounds_of(vcx, "taste-forget-0").is_some());
        assert!(testing::bounds_of(vcx, "taste-forget-1").is_some());
        w.view.read_with(vcx, |v, _| {
            assert!(v.taste.enabled);
            assert_eq!(v.taste.decisions.len(), 2);
        });

        testing::click_id(vcx, "taste-enabled");
        assert!(!w.store.is_enabled(), "the switch is written to taste.json");
        assert!(!w.view.read_with(vcx, |v, _| v.taste.enabled));
        testing::click_id(vcx, "taste-enabled");
        assert!(w.store.is_enabled());
    }

    #[gpui::test]
    fn forgetting_a_project_makes_the_chat_ask_again(cx: &mut TestAppContext) {
        let (w, vcx) = open(cx);
        w.view
            .update(vcx, |v, cx| v.set_section(Section::Taste, cx));
        vcx.run_until_parked();
        let app = std::path::Path::new("C:/Work/App");
        assert_eq!(w.store.decision(app), Some(Decision::Always));
        // decisions come in key order: c:/work/app first
        testing::click_id(vcx, "taste-forget-0");
        assert_eq!(w.store.decision(app), None);
        assert_eq!(
            w.store.decision(std::path::Path::new("C:/Work/Other")),
            Some(Decision::Never),
            "the others stay"
        );
        assert_eq!(w.view.read_with(vcx, |v, _| v.taste.decisions.len()), 1);
    }

    #[gpui::test]
    fn the_editor_saves_the_text_to_taste_md(cx: &mut TestAppContext) {
        let (w, vcx) = open(cx);
        w.view
            .update(vcx, |v, cx| v.set_section(Section::Taste, cx));
        vcx.run_until_parked();
        let editor = w
            .view
            .read_with(vcx, |v, _| v.fields.get("taste_text").cloned());
        let editor = editor.expect("the editor exists");
        assert_eq!(
            editor.read_with(vcx, |f, _| f.text().to_string()),
            "- Siempre usa tabs\n"
        );
        // untouched: nothing to save
        assert!(!w.view.read_with(vcx, |v, cx| {
            v.fields["taste_text"].read(cx).text() != v.taste.saved_text
        }));
        editor.update(vcx, |f, cx| {
            f.set_text("- Siempre usa tabs\n- Commits cortos\n", cx)
        });
        vcx.run_until_parked();
        // set_text does not emit: save through the button path
        w.view.update(vcx, |v, cx| v.save_taste_text(cx));
        assert_eq!(
            w.store.bullets(),
            vec!["Siempre usa tabs", "Commits cortos"]
        );
        assert!(w.view.read_with(vcx, |v, _| v.taste.just_saved));
    }

    #[gpui::test]
    fn reopening_the_section_picks_up_what_the_chat_added(cx: &mut TestAppContext) {
        let (w, vcx) = open(cx);
        w.view
            .update(vcx, |v, cx| v.set_section(Section::Taste, cx));
        vcx.run_until_parked();
        w.store.append("Respuestas cortas").unwrap();
        w.view.update(vcx, |v, cx| {
            v.set_section(Section::General, cx);
            v.set_section(Section::Taste, cx);
        });
        let text = w
            .view
            .read_with(vcx, |v, cx| v.field_text("taste_text", cx));
        assert!(text.contains("Respuestas cortas"), "{text}");
    }
}
