//! The dialogs of the ecosystem: "Crear tarea", the choice between two folders with one project id
//! and a project's Dronte connections. One at a time; nothing runs while none is open.

use std::path::{Path, PathBuf};

use chat_core::ThreadId;
use eco_link::{App as LinkApp, LinkUri};
use gpui::{ClickEvent, Focusable};
use ui_kit::{Button, Dialog, Icon, Select, SelectOption, TextField, TextFieldEvent, icon};

use super::*;
use crate::eco;
use crate::eco_task::{self, NewTask, TaskSent};
use crate::paths::same_path;

/// Select value of "Sin proyecto".
const NO_PROJECT: &str = "none";

pub(super) struct EcoUi {
    /// Where Quetzal listens. Tests point it at their own pipe.
    pub quetzal_pipe: String,
    pub dialog: Option<EcoDialog>,
}

impl Default for EcoUi {
    fn default() -> Self {
        Self {
            // A test never reaches the user's Quetzal.
            quetzal_pipe: if cfg!(test) {
                format!(r"\\.\pipe\selachi-test-no-quetzal-{}", std::process::id())
            } else {
                LinkApp::Quetzal.pipe_name()
            },
            dialog: None,
        }
    }
}

pub(super) enum EcoDialog {
    Task(TaskDialog),
    Pick(PickDialog),
    Connections(ConnectionsDialog),
}

pub(super) struct TaskDialog {
    pub title: Entity<TextField>,
    pub body: Entity<TextField>,
    pub project: Entity<Select>,
    /// Folder and name; select value `n` is `projects[n]`.
    pub projects: Vec<(PathBuf, String)>,
    links: Vec<String>,
    pub message: Option<String>,
    pub sending: bool,
    _subs: Vec<Subscription>,
}

/// What to do once the user picks a folder.
pub(super) enum PickThen {
    Open,
    StartTask(String),
}

pub(super) struct PickDialog {
    pub folders: Vec<PathBuf>,
    then: PickThen,
}

pub(super) struct ConnectionsDialog {
    pub name: String,
    root: PathBuf,
    /// `None` while `project.json` is read.
    pub aliases: Option<Result<Vec<String>, String>>,
}

impl AppShell {
    /// The project folders Selachi knows: the sidebar's, the database's and the open tabs'.
    pub(super) fn known_project_folders(&self, cx: &App) -> Vec<PathBuf> {
        let db = self
            .session
            .read(cx)
            .db()
            .and_then(|db| db.projects().ok())
            .unwrap_or_default();
        let listed = self.spaces.known.iter().map(|k| k.path.clone());
        let open = self
            .tabs
            .iter()
            .filter_map(|t| t.handle.info(cx).project_root);
        eco_task::project_folders(
            listed
                .chain(db.into_iter().map(|p| PathBuf::from(p.path)))
                .chain(open),
        )
    }

    /// "Crear tarea" with `text` of `thread`: title, body and project prefilled and editable.
    pub(super) fn open_task_dialog(
        &mut self,
        thread: ThreadId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bridge.dialog.is_some() {
            return;
        }
        let Some(hub) = self.chat.read(cx).hub() else {
            return;
        };
        let chat_root = match hub.read(cx).store().get_thread(thread) {
            Ok(Some(record)) => record.project_root,
            _ => PathBuf::new(),
        };
        let db = self.session.read(cx).db().cloned();
        let projects: Vec<(PathBuf, String)> = self
            .known_project_folders(cx)
            .into_iter()
            .map(|root| {
                let name = super::eco::project_label(db.as_ref(), &root).unwrap_or_default();
                (root, name)
            })
            .collect();
        let main = chat_root
            .is_dir()
            .then(|| eco_tasks::main_project_root(&chat_root));
        let selected = main
            .and_then(|main| projects.iter().position(|(root, _)| same_path(root, &main)))
            .map_or_else(|| NO_PROJECT.to_string(), |ix| ix.to_string());
        let text = term_core::redact(&text).0;
        let theme = self.theme;
        let title = cx.new(|cx| {
            TextField::new(theme, cx)
                .placeholder("Título")
                .with_text(&eco::message_title(&text))
        });
        let body = cx.new(|cx| TextField::area(theme, cx).with_text(&text));
        let options: Vec<SelectOption> = std::iter::once(SelectOption::new(NO_PROJECT, "Sin proyecto"))
            .chain(
                projects
                    .iter()
                    .enumerate()
                    .map(|(ix, (_, name))| SelectOption::new(ix.to_string(), name.clone())),
            )
            .collect();
        let project = cx.new(|cx| {
            Select::new("eco-task-project", theme, cx)
                .options(options)
                .with_value(&selected)
                .width(300.0)
        });
        let subs = vec![
            cx.subscribe_in(&title, window, |this, _, ev: &TextFieldEvent, window, cx| {
                match ev {
                    TextFieldEvent::Submit => this.confirm_task(window, cx),
                    TextFieldEvent::Cancel => this.close_eco_dialog(window, cx),
                    _ => {}
                }
            }),
            cx.subscribe_in(&body, window, |this, _, ev: &TextFieldEvent, window, cx| {
                if matches!(ev, TextFieldEvent::Cancel) {
                    this.close_eco_dialog(window, cx);
                }
            }),
        ];
        window.focus(&title.focus_handle(cx));
        self.bridge.dialog = Some(EcoDialog::Task(TaskDialog {
            title,
            body,
            project,
            projects,
            links: vec![
                LinkUri::SelachiChat {
                    id: thread.0.to_string(),
                }
                .to_string(),
            ],
            message: None,
            sending: false,
            _subs: subs,
        }));
        cx.notify();
    }

    /// Sends the dialog's task. A second call while one is on its way does nothing.
    pub(super) fn confirm_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(EcoDialog::Task(d)) = &mut self.bridge.dialog else {
            return;
        };
        if d.sending {
            return;
        }
        let title = d.title.read(cx).text().trim().to_string();
        if title.is_empty() {
            d.message = Some("Escribe un título".to_string());
            cx.notify();
            return;
        }
        let project = d
            .project
            .read(cx)
            .value()
            .and_then(|v| v.parse::<usize>().ok())
            .and_then(|ix| d.projects.get(ix).cloned());
        let task = NewTask {
            project,
            title,
            body: d.body.read(cx).text().to_string(),
            links: d.links.clone(),
        };
        d.sending = true;
        d.message = None;
        cx.notify();
        let pipe = self.bridge.quetzal_pipe.clone();
        let work = cx.background_spawn(async move { eco_task::send(&pipe, &task) });
        cx.spawn_in(window, async move |this, cx| {
            let sent = work.await;
            this.update_in(cx, |shell, window, cx| shell.task_sent(sent, window, cx))
                .ok();
        })
        .detach();
    }

    fn task_sent(&mut self, sent: TaskSent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(EcoDialog::Task(d)) = &mut self.bridge.dialog else {
            return;
        };
        d.sending = false;
        if sent.created() {
            self.close_eco_dialog(window, cx);
            self.show_hint(Hint::text(sent.message()), cx);
        } else {
            d.message = Some(sent.message());
        }
        cx.notify();
    }

    /// Closes whatever is open, except a task on its way (its text must survive a failure).
    pub(super) fn close_eco_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.bridge.dialog, Some(EcoDialog::Task(d)) if d.sending) {
            return;
        }
        if self.bridge.dialog.take().is_some() {
            self.refocus_active(window, cx);
            cx.notify();
        }
    }

    /// Two folders share a project id: the user says which. `false` when another dialog is open.
    pub(super) fn open_folder_pick(
        &mut self,
        folders: Vec<PathBuf>,
        then: PickThen,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.bridge.dialog.is_some() {
            return false;
        }
        self.bridge.dialog = Some(EcoDialog::Pick(PickDialog { folders, then }));
        cx.notify();
        true
    }

    pub(super) fn pick_folder(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(EcoDialog::Pick(pick)) = self.bridge.dialog.take() else {
            return;
        };
        let Some(folder) = pick.folders.get(ix).cloned() else {
            return;
        };
        match pick.then {
            PickThen::Open => self.show_project(folder, window, cx),
            PickThen::StartTask(text) => {
                self.fill_task(Some(folder), &text, window, cx);
            }
        }
        cx.notify();
    }

    /// The Dronte connections `project.json` lists for the project at `root`: aliases only.
    pub(super) fn open_connections(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.bridge.dialog.is_some() {
            return;
        }
        let db = self.session.read(cx).db().cloned();
        let name = super::eco::project_label(db.as_ref(), &root).unwrap_or_default();
        self.bridge.dialog = Some(EcoDialog::Connections(ConnectionsDialog {
            name,
            root: root.clone(),
            aliases: None,
        }));
        cx.notify();
        let read = root.clone();
        let work = cx.background_spawn(async move { connection_aliases(&read) });
        cx.spawn(async move |this, cx| {
            let found = work.await;
            this.update(cx, |shell, cx| {
                if let Some(EcoDialog::Connections(d)) = &mut shell.bridge.dialog
                    && d.root == root
                {
                    d.aliases = Some(found);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn eco_overlays(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        Some(match self.bridge.dialog.as_ref()? {
            EcoDialog::Task(d) => self.task_dialog_el(d, cx),
            EcoDialog::Pick(d) => self.pick_dialog_el(d, cx),
            EcoDialog::Connections(d) => self.connections_dialog_el(d, cx),
        })
    }

    /// The shared frame: a modal `Dialog` whose close asks the shell.
    fn eco_dialog(&self, id: &'static str, cx: &mut Context<Self>) -> Dialog {
        let shell = cx.entity();
        Dialog::new(id, &self.theme)
            .open(true)
            .close_on_backdrop(false)
            .on_close(move |window, cx| {
                shell.update(cx, |s, cx| s.close_eco_dialog(window, cx))
            })
    }

    fn task_dialog_el(&self, d: &TaskDialog, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let label = |text: &'static str| {
            div()
                .text_size(px(ty.ui_size_xs))
                .text_color(c.muted)
                .child(text)
        };
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.0))
            .child(
                Button::ghost("eco-task-cancel", &theme, "Cancelar")
                    .disabled(d.sending)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_eco_dialog(window, cx)
                    })),
            )
            .child(
                div().debug_selector(|| "eco-task-ok".to_string()).child(
                    Button::primary(
                        "eco-task-confirm",
                        &theme,
                        if d.sending { "Creando…" } else { "Crear tarea" },
                    )
                    .disabled(d.sending)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.confirm_task(window, cx)
                    })),
                ),
            );
        let content = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(label("Título"))
            .child(d.title.clone())
            .child(label("Descripción"))
            .child(d.body.clone())
            .child(label("Proyecto"))
            .child(d.project.clone())
            .when_some(d.message.clone(), |el, message| {
                el.child(
                    div()
                        .debug_selector(|| "eco-task-message".to_string())
                        .whitespace_normal()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.error)
                        .child(SharedString::from(message)),
                )
            });
        self.eco_dialog("eco-task-dialog", cx)
            .width(520.0)
            .title("Crear tarea")
            .description("Se crea en Quetzal, ligada a este chat.")
            .close_on_esc(!d.sending)
            .closable(!d.sending)
            .child(content)
            .footer(footer)
            .into_any_element()
    }

    fn pick_dialog_el(&self, d: &PickDialog, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut list = div().flex().flex_col().gap(px(6.0));
        for (ix, folder) in d.folders.iter().enumerate() {
            list = list.child(
                Button::tonal(
                    format!("eco-pick-{ix}"),
                    &theme,
                    crate::paths::breadcrumb(folder),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_folder(ix, window, cx)
                })),
            );
        }
        self.eco_dialog("eco-pick-dialog", cx)
            .width(520.0)
            .title("Hay varias carpetas de este proyecto")
            .description("Elige cuál abrir. Ninguna se modifica.")
            .child(list)
            .into_any_element()
    }

    fn connections_dialog_el(&self, d: &ConnectionsDialog, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let line = |text: String, color| {
            div()
                .whitespace_normal()
                .text_size(px(ty.ui_size_sm))
                .text_color(color)
                .child(SharedString::from(text))
        };
        let mut list = div().flex().flex_col().gap(px(8.0));
        match &d.aliases {
            None => list = list.child(line("Leyendo…".into(), c.muted)),
            Some(Err(e)) => list = list.child(line(e.clone(), c.error)),
            Some(Ok(aliases)) if aliases.is_empty() => {
                list = list.child(line(
                    "Sin conexiones asociadas. Asócialas desde Dronte.".into(),
                    c.muted,
                ));
            }
            Some(Ok(aliases)) => {
                for alias in aliases {
                    list = list.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(Icon::Link, 14.0, c.muted))
                            .child(line(alias.clone(), c.text)),
                    );
                }
            }
        }
        self.eco_dialog("eco-connections-dialog", cx)
            .width(420.0)
            .title("Conexiones de Dronte")
            .description(SharedString::from(d.name.clone()))
            .child(list)
            .into_any_element()
    }
}

/// Reads only; a project without `project.json` has no connections.
fn connection_aliases(root: &Path) -> Result<Vec<String>, String> {
    eco_project::read(root)
        .map(|file| file.map(|f| f.dronte_connections).unwrap_or_default())
        .map_err(|e| e.to_string())
}
