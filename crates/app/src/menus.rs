//! The menus of projects, tabs and delegated threads as plain data, shared by the shell (the menu
//! it opens at a point) and by the sidebar rows (a [`ui_kit::ContextMenu`] per row, opened by right
//! click, `Shift+F10` or the row's "..." button with exactly the same items).
//!
//! Nothing here touches a window: [`to_mk_items`] turns the entries into `mk_ui` menu items whose
//! selection calls back with the [`MenuAction`], which the shell runs (`run_menu_action`).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{App, Window};
use panel_api::TabId;
use ui_kit::Icon;

use crate::tab_state::CloseScope;

/// Where the dock sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockPlace {
    Right,
    Bottom,
}

/// What a menu entry calls with its action: the shell runs it.
pub(crate) type MenuPick = Rc<dyn Fn(MenuAction, &mut Window, &mut App)>;

/// What a menu entry does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuAction {
    OpenExisting,
    CreateNew,
    NewTerminal(PathBuf),
    NewChat(PathBuf),
    Remove(PathBuf),
    /// Tab menu (ola 12A).
    TogglePin(TabId),
    CloseTabAt(TabId),
    /// The in-place title editors: a tab (its title or its thread) and a project (its alias).
    RenameTab(TabId),
    RenameProject(PathBuf),
    /// The Dronte connections of a project (aliases only).
    ProjectConnections(PathBuf),
    /// A chat tab becomes the dock (right or bottom).
    DockChat(TabId, DockPlace),
    CloseScoped(TabId, CloseScope),
    /// Closes every tab of a project without taking it off the list.
    CloseProjectTabs(PathBuf),
    /// Right click on a delegated thread of the sidebar (PLAN section 21):
    /// «Abrir hilo», «Ver en el mapa», «Cancelar» and «Archivar terminados».
    OpenChild(i64),
    ViewChildInMap(i64),
    CancelChild(i64),
    ArchiveFinished(Vec<i64>),
}

/// One row of a menu: `key` is the letter that picks it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuItem {
    pub icon: Icon,
    pub title: &'static str,
    pub hint: &'static str,
    pub key: char,
    pub action: MenuAction,
}

/// «Agregar proyecto».
pub(crate) fn add_items() -> Vec<MenuItem> {
    vec![
        MenuItem {
            icon: Icon::FolderOpen,
            title: "Abrir carpeta existente…",
            hint: "A · Elige una carpeta que ya tienes",
            key: 'a',
            action: MenuAction::OpenExisting,
        },
        MenuItem {
            icon: Icon::Plus,
            title: "Crear proyecto nuevo…",
            hint: "C · Nombre y ubicación",
            key: 'c',
            action: MenuAction::CreateNew,
        },
    ]
}

/// The menu of a project. `full` adds «Quitar de la lista»; a vanished folder only offers that.
pub(crate) fn space_items(root: &Path, full: bool, missing: bool, has_tabs: bool) -> Vec<MenuItem> {
    let mut items = Vec::new();
    if !missing {
        items.push(MenuItem {
            icon: Icon::Terminal,
            title: "Nueva terminal aquí",
            hint: "T · En esta carpeta",
            key: 't',
            action: MenuAction::NewTerminal(root.to_path_buf()),
        });
        items.push(MenuItem {
            icon: Icon::Agents,
            title: "Nuevo chat aquí",
            hint: "C · El agente trabaja en esta carpeta",
            key: 'c',
            action: MenuAction::NewChat(root.to_path_buf()),
        });
        if full {
            items.push(MenuItem {
                icon: Icon::Edit,
                title: "Renombrar proyecto",
                hint: "R · Solo el nombre visible, no la carpeta",
                key: 'r',
                action: MenuAction::RenameProject(root.to_path_buf()),
            });
            items.push(MenuItem {
                icon: Icon::Link,
                title: "Conexiones de Dronte",
                hint: "D · Las bases asociadas al proyecto",
                key: 'd',
                action: MenuAction::ProjectConnections(root.to_path_buf()),
            });
        }
    }
    if has_tabs && full {
        items.push(MenuItem {
            icon: Icon::Close,
            title: "Cerrar las pestañas del proyecto",
            hint: "X · El proyecto sigue en la lista",
            key: 'x',
            action: MenuAction::CloseProjectTabs(root.to_path_buf()),
        });
    }
    if full || missing {
        items.push(MenuItem {
            icon: Icon::Close,
            title: "Quitar de la lista",
            hint: if has_tabs {
                "Q · También cierra sus pestañas · no borra archivos"
            } else {
                "Q · No borra ningún archivo"
            },
            key: 'q',
            action: MenuAction::Remove(root.to_path_buf()),
        });
    }
    items
}

/// The menu of a delegated thread listed under its parent: what can be done with it, and with its
/// finished siblings.
pub(crate) fn child_items(thread: i64, running: bool, finished: Vec<i64>) -> Vec<MenuItem> {
    let mut items = vec![
        MenuItem {
            icon: Icon::Agents,
            title: "Abrir hilo",
            hint: "A · La conversación del subagente",
            key: 'a',
            action: MenuAction::OpenChild(thread),
        },
        MenuItem {
            icon: Icon::Map,
            title: "Ver en el mapa",
            hint: "M · Su lugar en el mapa de subagentes",
            key: 'm',
            action: MenuAction::ViewChildInMap(thread),
        },
    ];
    if running {
        items.push(MenuItem {
            icon: Icon::Close,
            title: "Cancelar",
            hint: "C · Detiene la ejecución",
            key: 'c',
            action: MenuAction::CancelChild(thread),
        });
    }
    if !finished.is_empty() {
        items.push(MenuItem {
            icon: Icon::Archive,
            title: "Archivar terminados",
            hint: "T · Quita de la lista los que ya acabaron",
            key: 't',
            action: MenuAction::ArchiveFinished(finished),
        });
    }
    items
}

/// The menu of a tab (right click on its pill or row).
pub(crate) fn tab_items(
    id: TabId,
    pinned: bool,
    chat: bool,
    renamable: bool,
    others: bool,
    right: bool,
    project: bool,
) -> Vec<MenuItem> {
    let mut items = Vec::new();
    if renamable {
        items.push(MenuItem {
            icon: ui_kit::Icon::Edit,
            title: "Renombrar pestaña",
            hint: "R · Vacío = el título automático",
            key: 'r',
            action: MenuAction::RenameTab(id),
        });
    }
    items.push(MenuItem {
        icon: ui_kit::Icon::Pin,
        title: if pinned {
            "Desfijar pestaña"
        } else {
            "Fijar pestaña"
        },
        hint: "F · Se queda al cerrar las demás",
        key: 'f',
        action: MenuAction::TogglePin(id),
    });
    items.push(MenuItem {
        icon: ui_kit::Icon::Close,
        title: "Cerrar",
        hint: "C · Ctrl+W",
        key: 'c',
        action: MenuAction::CloseTabAt(id),
    });
    if chat {
        items.push(MenuItem {
            icon: ui_kit::Icon::SidebarLeft,
            title: "Acoplar a la derecha",
            hint: "A · El chat queda junto a las pestañas",
            key: 'a',
            action: MenuAction::DockChat(id, DockPlace::Right),
        });
        items.push(MenuItem {
            icon: ui_kit::Icon::Layout,
            title: "Acoplar abajo",
            hint: "B · El chat queda bajo las pestañas",
            key: 'b',
            action: MenuAction::DockChat(id, DockPlace::Bottom),
        });
    }
    if others {
        items.push(MenuItem {
            icon: ui_kit::Icon::Close,
            title: "Cerrar las demás del proyecto",
            hint: "D · Salvo las fijadas",
            key: 'd',
            action: MenuAction::CloseScoped(id, CloseScope::Others),
        });
    }
    if right {
        items.push(MenuItem {
            icon: ui_kit::Icon::Close,
            title: "Cerrar las de la derecha",
            hint: "E · Las que siguen en el proyecto",
            key: 'e',
            action: MenuAction::CloseScoped(id, CloseScope::Right),
        });
    }
    if project {
        items.push(MenuItem {
            icon: ui_kit::Icon::Close,
            title: "Cerrar todas las del proyecto",
            hint: "T · Salvo las fijadas",
            key: 't',
            action: MenuAction::CloseScoped(id, CloseScope::Project),
        });
    }
    items
}

/// What the shell knows about a tab that its menu depends on (the sidebar cannot ask the tab
/// itself, so the shell computes it with the model).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TabMenuFacts {
    /// A chat tab: it can be docked.
    pub chat: bool,
    /// Terminals and chats keep a title the user can edit.
    pub renamable: bool,
    /// There are other / right-hand / same-project tabs a "close ..." command would close.
    pub others: bool,
    pub right: bool,
    pub project: bool,
}

impl TabMenuFacts {
    /// The menu of tab `id` (`pinned`: it is pinned now).
    pub fn items(&self, id: TabId, pinned: bool) -> Vec<MenuItem> {
        tab_items(
            id,
            pinned,
            self.chat,
            self.renamable,
            self.others,
            self.right,
            self.project,
        )
    }
}

impl MenuAction {
    /// Destructive entries (closing several tabs, taking a project off the list, cancelling).
    fn danger(&self) -> bool {
        matches!(
            self,
            Self::Remove(_)
                | Self::CloseScoped(..)
                | Self::CloseProjectTabs(_)
                | Self::CancelChild(_)
        )
    }
}

impl MenuItem {
    /// The shortcut shown at the right of the entry, when it has one.
    fn shortcut(&self) -> Option<&'static str> {
        match self.action {
            MenuAction::CloseTabAt(_) => Some("Ctrl+W"),
            _ => None,
        }
    }
}

/// The entries as `mk_ui` menu items. `pick` runs with the chosen action. A separator goes before
/// the first destructive entry (when something precedes it).
pub(crate) fn to_mk_items(items: &[MenuItem], pick: MenuPick) -> Vec<ui_kit::MenuItem> {
    let mut out = Vec::with_capacity(items.len() + 1);
    let mut danger_started = false;
    for (i, item) in items.iter().enumerate() {
        let danger = item.action.danger();
        if danger && !danger_started && i > 0 {
            out.push(ui_kit::MenuItem::separator());
        }
        danger_started |= danger;
        let action = item.action.clone();
        let pick = pick.clone();
        let mut entry = ui_kit::MenuItem::action(format!("m{i}"), item.title)
            .icon(item.icon)
            .danger(danger)
            .on_select(move |window, cx| pick(action.clone(), window, cx));
        if let Some(s) = item.shortcut() {
            entry = entry.shortcut(s);
        }
        out.push(entry);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn destructive_entries_follow_a_separator_and_are_marked() {
        let root = PathBuf::from(r"C:\dev\api");
        let items = space_items(&root, true, false, true);
        let mk = to_mk_items(&items, Rc::new(|_, _, _| {}));
        let kinds: Vec<(bool, bool)> = mk
            .iter()
            .map(|i| (matches!(i, ui_kit::MenuItem::Separator), i.is_selectable()))
            .collect();
        assert_eq!(
            mk.len(),
            items.len() + 1,
            "one separator before the destructive group"
        );
        let sep = kinds.iter().position(|(s, _)| *s).expect("a separator");
        assert!(sep > 0 && sep < mk.len() - 1);
    }

    #[test]
    fn a_menu_without_destructive_entries_has_no_separator() {
        let items = add_items();
        let mk = to_mk_items(&items, Rc::new(|_, _, _| {}));
        assert_eq!(mk.len(), items.len());
        let _ = RefCell::new(());
    }

    #[test]
    fn tab_facts_build_the_same_menu_as_the_shell() {
        let id = gpui::EntityId::from(7u64);
        let facts = TabMenuFacts {
            chat: true,
            renamable: true,
            others: true,
            right: false,
            project: true,
        };
        let titles: Vec<&str> = facts.items(id, true).iter().map(|i| i.title).collect();
        assert!(titles.contains(&"Desfijar pestaña"));
        assert!(titles.contains(&"Acoplar a la derecha"));
        assert!(!titles.contains(&"Cerrar las de la derecha"));
    }
}
