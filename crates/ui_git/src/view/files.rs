//! The file rows of the Changes list: their shared context menu, the actions of one row and the
//! "Añadir a .gitignore" items.
//!
//! Moved out of `view.rs`.

use std::path::Path;

use git_svc::GitignoreMode;
use gpui::{AnyElement, App, Entity, SharedString, div, prelude::*};
use panel_api::Icon;
use ui_kit::{ContextMenu, IconButton, MenuItem};

use crate::cmd::GitOp;
use crate::data::DiffTarget;
use crate::model::GitModel;
use crate::sections::{FileRow, Section};
use crate::widgets::{OnMenu, file_row, mini_button, working_target};

use super::{FileRowCtx, GitPanel, section_key};

impl GitPanel {
    pub(super) fn file_menu(&self, unborn: bool, cx: &App) -> AnyElement {
        let items = match &self.menu_row {
            Some(row) => {
                let conflict = row.section == Section::Conflicts;
                let target = working_target(row);
                let mut items = self.file_menu_items(row, &target, conflict, unborn, cx);
                items.push(MenuItem::separator());
                items.extend(self.gitignore_items(&row.path, cx));
                items
            }
            None => Vec::new(),
        };
        div()
            .absolute()
            .size_0()
            .child(
                ContextMenu::new("git-file-ctx", &self.ctx.theme)
                    .handle(&self.file_menu)
                    .items(items)
                    .target(div()),
            )
            .into_any_element()
    }

    pub(super) fn gitignore_items(&self, path: &Path, cx: &App) -> Vec<MenuItem> {
        let root = self.model.read(cx).root().map(Path::to_path_buf);
        gitignore_menu_items(&self.model, root.as_deref(), path)
    }

    /// The right-click / "..." actions of a file of the Changes list (before the .gitignore ones).
    fn file_menu_items(
        &self,
        row: &FileRow,
        target: &DiffTarget,
        conflict: bool,
        unborn: bool,
        cx: &App,
    ) -> Vec<MenuItem> {
        let model = self.model.clone();
        let mut items = Vec::new();
        let path = row.path.clone();
        if conflict {
            let m = model.clone();
            let p = path.clone();
            items.push(
                MenuItem::action("git-file-ctx-conflict", "Resolver el conflicto")
                    .icon(Icon::Alert)
                    .on_select(move |_, cx| m.update(cx, |m, cx| m.open_conflict(p.clone(), cx))),
            );
        } else {
            let (m, t) = (model.clone(), target.clone());
            items.push(
                MenuItem::action("git-file-ctx-diff", "Ver el diff")
                    .icon(Icon::Files)
                    .on_select(move |_, cx| m.update(cx, |m, cx| m.toggle_diff(t.clone(), cx))),
            );
        }
        let (m, p) = (model.clone(), path.clone());
        items.push(
            MenuItem::action("git-file-ctx-open", "Abrir el archivo")
                .icon(Icon::ArrowUpRight)
                .on_select(move |_, cx| m.update(cx, |m, cx| m.open_file(&p, None, cx))),
        );
        if !conflict {
            let staged = row.section == Section::Staged;
            let op = if staged {
                GitOp::Unstage { path, unborn }
            } else {
                GitOp::Stage(path)
            };
            let m = model;
            items.push(
                MenuItem::action(
                    "git-file-ctx-stage",
                    if staged {
                        "Quitar de staged"
                    } else {
                        "Preparar (stage)"
                    },
                )
                .icon(if staged { Icon::Unstage } else { Icon::Stage })
                .disabled(self.model.read(cx).is_read_only())
                .on_select(move |_, cx| m.update(cx, |m, cx| m.request(op.clone(), cx))),
            );
        }
        let text = row.text.to_string();
        items.push(
            MenuItem::action("git-file-ctx-copy", "Copiar ruta")
                .icon(Icon::Copy)
                .on_select(move |_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))
                }),
        );
        items
    }
}

pub fn gitignore_menu_items(
    model: &Entity<GitModel>,
    root: Option<&Path>,
    path: &Path,
) -> Vec<MenuItem> {
    // git lists an untracked folder with a trailing slash. No `is_dir()`: this runs for every row
    // on every render, and a stat per row was a filesystem call per frame.
    let is_dir = path.as_os_str().to_string_lossy().ends_with(['/', '\\']);
    let folder = if is_dir {
        Some(path.to_path_buf())
    } else {
        path.parent().map(Path::to_path_buf)
    }
    .filter(|f| root.is_none_or(|r| !crate::data::same_path(f, r)));
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .map(str::to_owned);

    let mut items = vec![MenuItem::label("Añadir a .gitignore ▸")];
    let m = model.clone();
    let file = path.to_path_buf();
    items.push(
        MenuItem::action("git-ignore-file", "Este archivo")
            .icon(Icon::Files)
            .on_select(move |_, cx| {
                let file = file.clone();
                m.update(cx, |m, cx| {
                    m.request_add_to_gitignore(file, GitignoreMode::File, cx)
                });
            }),
    );
    let m = model.clone();
    let folder_enabled = folder.is_some();
    items.push(
        MenuItem::action("git-ignore-folder", "Esta carpeta")
            .icon(Icon::Folder)
            .disabled(!folder_enabled)
            .on_select(move |_, cx| {
                let Some(dir) = folder.clone() else { return };
                m.update(cx, |m, cx| {
                    m.request_add_to_gitignore(dir, GitignoreMode::Folder, cx)
                });
            }),
    );
    let m = model.clone();
    let file = path.to_path_buf();
    let label = ext.as_deref().map_or_else(
        || "Todos los de esta extensión".to_string(),
        |e| format!("Todos los *.{e}"),
    );
    items.push(
        MenuItem::action("git-ignore-ext", label)
            .icon(Icon::Files)
            .disabled(ext.is_none())
            .on_select(move |_, cx| {
                let file = file.clone();
                m.update(cx, |m, cx| {
                    m.request_add_to_gitignore(file, GitignoreMode::Extension, cx)
                });
            }),
    );
    items
}

impl FileRowCtx {
    pub(super) fn row(&self, row: &FileRow, selected: bool) -> AnyElement {
        let theme = self.theme;
        let key = section_key(row.section);
        // Keyed by path: a row keeps its hover / focus when the list around it changes.
        let path_key = row.path.display().to_string();
        let conflict = row.section == Section::Conflicts;
        let action = (!conflict).then(|| {
            let (btn, tip, op) = if row.section == Section::Staged {
                let op = GitOp::Unstage {
                    path: row.path.clone(),
                    unborn: self.unborn,
                };
                ("−", "Quitar de staged", op)
            } else {
                ("+", "Preparar (stage)", GitOp::Stage(row.path.clone()))
            };
            let model = self.model.clone();
            mini_button(
                format!("{key}-act-{path_key}"),
                &theme,
                btn,
                tip,
                move |_, _, cx| model.update(cx, |m, cx| m.request(op.clone(), cx)),
            )
            .into_any_element()
        });
        let open_menu: OnMenu = {
            let (panel, menu, row) = (self.panel.clone(), self.menu.clone(), row.clone());
            std::rc::Rc::new(move |at, window, cx| {
                let _ = panel.update(cx, |p, cx| {
                    p.menu_row = Some(row.clone());
                    cx.notify();
                });
                menu.open_at(at, window);
            })
        };
        let more = {
            let (menu, open) = (self.menu.clone(), open_menu.clone());
            IconButton::new(
                SharedString::from(format!("{key}-{path_key}-more")),
                &theme,
                Icon::Dots,
            )
            .size(24.0)
            .passthrough(true)
            .tooltip("Más acciones")
            .on_click(move |ev, window, cx| {
                if menu.is_open() {
                    menu.close(window);
                } else {
                    open(ev.position(), window, cx);
                }
            })
        };
        let action: Option<AnyElement> = Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .children(action)
                .child(crate::widgets::hover_only(
                    more.into_any_element(),
                    "git-file-row",
                ))
                .into_any_element(),
        );
        let model = self.model.clone();
        let target = working_target(row);
        let path = row.path.clone();
        file_row(
            &theme,
            SharedString::from(format!("{key}-row-{path_key}")),
            row,
            selected,
            self.compact,
            self.budget,
            move |_, _, cx| {
                if conflict {
                    model.update(cx, |m, cx| m.open_conflict(path.clone(), cx));
                } else {
                    model.update(cx, |m, cx| m.toggle_diff(target.clone(), cx));
                }
            },
            action,
            Some(open_menu),
        )
        .into_any_element()
    }
}
