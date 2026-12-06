//! Window tests of the tabs at scale (ola 12A): closing the last tab or project does not quit,
//! removing a project takes its tabs with it, grouped strip, pin / close others, the Ctrl+Tab MRU
//! walk, preview tabs and the per-project limit of file tabs, and the chat dock.

use super::projects::{add_project, db, hint, listed, mkdir, rig_db};
use super::*;

use std::collections::HashMap;
use std::path::Path;

use store::StateDb;
use ui_kit::testing;

use crate::tab_state::CloseScope;

/// A tab with a folder and, optionally, something running (a reason to ask before closing).
struct RunTab {
    cwd: PathBuf,
    confirm: Option<&'static str>,
    body: Entity<Body>,
}

impl EventEmitter<TabEvent> for RunTab {}

impl TabModel for RunTab {
    fn title(&self, _: &App) -> SharedString {
        crate::grouping::project_name(&self.cwd).into()
    }
    fn icon(&self, _: &App) -> TabIcon {
        TabIcon::Kind(ui_kit::Icon::Terminal)
    }
    fn cwd(&self, _: &App) -> Option<PathBuf> {
        Some(self.cwd.clone())
    }
    fn content(&self, _: &App) -> AnyView {
        self.body.clone().into()
    }
    fn focus(&self, window: &mut Window, cx: &App) {
        self.body.read(cx).focus.focus(window);
    }
    fn can_close(&self, _: &App) -> CloseCheck {
        match self.confirm {
            Some(why) => CloseCheck::Confirm(why.into()),
            None => CloseCheck::Allow,
        }
    }
}

fn add_run_tab(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
    cwd: &Path,
    confirm: Option<&'static str>,
) -> TabId {
    let id = vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let body = cx.new(|cx| Body {
                focus: cx.focus_handle(),
            });
            let tab = cx.new(|_| RunTab {
                cwd: cwd.to_path_buf(),
                confirm,
                body,
            });
            let handle = TabHandle::new(tab);
            let id = handle.id();
            s.push_tab(handle, Vec::new(), cx);
            s.show_new_tab(id, window, cx);
            id
        })
    });
    vcx.run_until_parked();
    id
}

fn tab_ids(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) -> Vec<TabId> {
    vcx.update(|_, cx| shell.read(cx).tab_ids())
}

fn active(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) -> Option<TabId> {
    vcx.update(|_, cx| shell.read(cx).active_id())
}

fn close(shell: &Entity<AppShell>, vcx: &mut VisualTestContext, id: TabId) {
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.request_close(id, window, cx)));
    vcx.run_until_parked();
}

/// The shell in the "Terminal" preset (tabs on the top strip, no sidebar), with `[tabs]` as given.
fn rig_top(
    cx: &mut TestAppContext,
    db: Option<StateDb>,
    tabs: store::TabsConfig,
) -> (Entity<AppShell>, &mut VisualTestContext) {
    cx.update(|cx| {
        crate::keybindings::bind_static(cx);
        crate::keybindings::install(cx, &Default::default());
        let mut registry = PanelRegistry::default();
        registry.register(crate::chat_host::ThreadsProvider);
        cx.set_global(registry);
        let services = Services::new(cx);
        cx.set_global(services);
    });
    isolate_data_dir();
    let mut config = Config::default();
    config
        .layout
        .select_preset(store::BuiltinPreset::Terminal.into());
    config.tabs = tabs;
    let boot = ConfigBoot {
        config: Arc::new(config),
        watcher: None,
        session: SessionBoot { db, restore: None },
        start_dir: None,
    };
    let theme = Theme::for_mode(Mode::Dark);
    let (shell, vcx) = testing::open_window(cx, |window, cx| {
        let (shell, _) = AppShell::build(theme, boot, window, cx);
        shell
    });
    (shell, vcx)
}

#[gpui::test]
fn closing_the_last_tab_keeps_selachi_open_and_offers_a_new_start(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "a");
    let tab = add_run_tab(&shell, vcx, &a, None);
    close(&shell, vcx, tab);
    assert!(
        tab_ids(&shell, vcx).is_empty(),
        "the last tab closed and the app is still here"
    );
    assert_eq!(active(&shell, vcx), None);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    for id in [
        "empty-add-project",
        "empty-open-folder",
        "empty-new-terminal",
    ] {
        assert!(
            testing::bounds_of(vcx, id).is_some(),
            "{id} is on the empty state"
        );
    }
    testing::click_id(vcx, "empty-new-terminal");
    vcx.run_until_parked();
    assert_eq!(tab_ids(&shell, vcx).len(), 1, "a new terminal starts again");
}

#[gpui::test]
fn removing_the_last_project_does_not_quit_either(cx: &mut TestAppContext) {
    let (_dd, database) = db();
    let (shell, vcx) = rig_db(cx, Some(database.clone()));
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "solo");
    add_project(&shell, vcx, &a);
    add_run_tab(&shell, vcx, &a, None);
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.remove_project(a.clone(), window, cx)));
    vcx.run_until_parked();
    assert!(tab_ids(&shell, vcx).is_empty());
    assert!(listed(&shell, vcx).is_empty());
    assert!(database.favorites().unwrap().is_empty());
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(testing::bounds_of(vcx, "empty-add-project").is_some());
}

#[gpui::test]
fn removing_a_project_takes_its_tabs_with_it(cx: &mut TestAppContext) {
    // Root cause of "removed projects stay": the project was forgotten but its open tabs kept it
    // listed as a space, so it never left the sidebar.
    let (_dd, database) = db();
    let (shell, vcx) = rig_db(cx, Some(database));
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (mkdir(tmp.path(), "a"), mkdir(tmp.path(), "b"));
    add_project(&shell, vcx, &a);
    add_project(&shell, vcx, &b);
    let ta1 = add_run_tab(&shell, vcx, &a, None);
    let ta2 = add_run_tab(&shell, vcx, &a, None);
    let tb = add_run_tab(&shell, vcx, &b, None);
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.remove_project(a.clone(), window, cx)));
    vcx.run_until_parked();
    assert_eq!(tab_ids(&shell, vcx), vec![tb], "a's tabs went with it");
    assert!(!tab_ids(&shell, vcx).contains(&ta1) && !tab_ids(&shell, vcx).contains(&ta2));
    assert_eq!(listed(&shell, vcx).len(), 1);
    let spaces = vcx.update(|_, cx| {
        let infos = shell.read(cx).infos(cx);
        let known = shell.read(cx).spaces.known.clone();
        crate::spaces::build_spaces(&infos, store::GroupBy::Project, &HashMap::new(), &known)
    });
    assert_eq!(spaces.len(), 1, "only b is left in the sidebar");
    assert!(a.is_dir(), "no file is touched");
    assert!(hint(&shell, vcx).contains("pestañas"));
}

#[gpui::test]
fn removing_a_project_with_something_running_asks_once_for_all_its_tabs(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "a");
    add_project(&shell, vcx, &a);
    add_run_tab(&shell, vcx, &a, Some("corre un comando"));
    add_run_tab(&shell, vcx, &a, Some("otro comando"));
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.remove_project(a.clone(), window, cx)));
    vcx.run_until_parked();
    assert_eq!(tab_ids(&shell, vcx).len(), 2, "nothing closed yet");
    assert!(vcx.update(|_, cx| shell.read(cx).prompts.confirm_many.is_some()));
    assert_eq!(
        listed(&shell, vcx).len(),
        1,
        "and the project is still listed"
    );
    testing::press(vcx, "escape");
    assert_eq!(tab_ids(&shell, vcx).len(), 2, "Esc keeps everything");
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.remove_project(a.clone(), window, cx)));
    vcx.run_until_parked();
    testing::press(vcx, "enter");
    vcx.run_until_parked();
    assert!(tab_ids(&shell, vcx).is_empty());
    assert!(listed(&shell, vcx).is_empty());
}

#[gpui::test]
fn an_added_project_is_reachable_without_the_sidebar(cx: &mut TestAppContext) {
    // Root cause of "adding a project does nothing": only the unified sidebar listed projects, so
    // with tabs on top the folder was added and nothing on screen showed it.
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "nuevo");
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    add_project(&shell, vcx, &a);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        testing::bounds_of(vcx, "tabs-menu-btn").is_some(),
        "the strip's list (which names the project) is there as soon as a project is added"
    );
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| s.show_all_tabs(window, cx));
    });
    vcx.run_until_parked();
    testing::type_text(vcx, "nuev");
    let q = vcx.update(|_, cx| shell.read(cx).chrome.titlebar.read(cx).search_text(cx));
    assert_eq!(q, "nuev", "the list has a search box with the focus");
}

#[gpui::test]
fn the_strip_groups_by_project_and_a_chip_folds_its_group(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (mkdir(tmp.path(), "a"), mkdir(tmp.path(), "b"));
    add_run_tab(&shell, vcx, &a, None);
    add_run_tab(&shell, vcx, &a, None);
    add_run_tab(&shell, vcx, &b, None);
    // New pills glide in (reflow): let the entrance finish before clicking.
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(400));
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }
    for p in [&a, &b] {
        assert!(
            testing::bounds_of(vcx, &format!("tab-group-{}", p.display())).is_some(),
            "{} has a group chip",
            p.display()
        );
    }
    testing::click_id(vcx, &format!("tab-group-{}", a.display()));
    assert!(vcx.update(|_, cx| shell.read(cx).tabstate.folded.contains(&a)));
    testing::click_id(vcx, &format!("tab-group-{}", a.display()));
    assert!(vcx.update(|_, cx| shell.read(cx).tabstate.folded.is_empty()));
}

#[gpui::test]
fn pinned_tabs_survive_close_others_and_the_project_close(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (mkdir(tmp.path(), "a"), mkdir(tmp.path(), "b"));
    let a1 = add_run_tab(&shell, vcx, &a, None);
    let a2 = add_run_tab(&shell, vcx, &a, None);
    let a3 = add_run_tab(&shell, vcx, &a, None);
    let b1 = add_run_tab(&shell, vcx, &b, None);
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.toggle_pin(a1, cx)));
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.close_scope(a2, CloseScope::Others, window, cx)
        })
    });
    vcx.run_until_parked();
    assert_eq!(
        tab_ids(&shell, vcx),
        vec![a1, a2, b1],
        "a3 closed; the pinned a1 and the other project's tab stay"
    );
    // "to the right" of a1 in its project: a2 only
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| s.close_scope(a1, CloseScope::Right, window, cx))
    });
    vcx.run_until_parked();
    assert_eq!(tab_ids(&shell, vcx), vec![a1, b1]);
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.close_scope(a1, CloseScope::Project, window, cx)
        })
    });
    vcx.run_until_parked();
    assert_eq!(
        tab_ids(&shell, vcx),
        vec![a1, b1],
        "the pinned tab never goes in bulk"
    );
    let _ = a3;
    // unpinned, the project's close takes it
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.toggle_pin(a1, cx)));
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.close_scope(a1, CloseScope::Project, window, cx)
        })
    });
    vcx.run_until_parked();
    assert_eq!(tab_ids(&shell, vcx), vec![b1]);
}

#[gpui::test]
fn ctrl_tab_walks_the_most_recently_used_tabs(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "a");
    let t1 = add_run_tab(&shell, vcx, &a, None);
    let t2 = add_run_tab(&shell, vcx, &a, None);
    let t3 = add_run_tab(&shell, vcx, &a, None);
    assert_eq!(active(&shell, vcx), Some(t3));
    testing::press(vcx, "ctrl-tab");
    assert_eq!(
        active(&shell, vcx),
        Some(t2),
        "the tab used before this one"
    );
    testing::press(vcx, "ctrl-tab");
    assert_eq!(
        active(&shell, vcx),
        Some(t1),
        "still held: one further back"
    );
    vcx.update(|_, cx| shell.update(cx, |s, _| s.end_mru_walk()));
    testing::press(vcx, "ctrl-tab");
    assert_eq!(
        active(&shell, vcx),
        Some(t3),
        "released and pressed again: back to the one used before t1"
    );
    // Ctrl+PageDown still walks the list in order.
    vcx.update(|_, cx| shell.update(cx, |s, _| s.end_mru_walk()));
    testing::press(vcx, "ctrl-pagedown");
    assert_eq!(
        active(&shell, vcx),
        Some(t1),
        "next in the list wraps to the first"
    );
}

/// `n` files of `dir`.
fn files(dir: &Path, n: usize) -> Vec<PathBuf> {
    (0..n)
        .map(|i| {
            let p = dir.join(format!("f{i}.txt"));
            std::fs::write(&p, format!("file {i}")).unwrap();
            p
        })
        .collect()
}

fn viewer_paths(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) -> Vec<PathBuf> {
    vcx.update(|_, cx| {
        shell
            .read(cx)
            .tabs
            .iter()
            .filter_map(|t| t.handle.downcast::<ui_viewer::ViewerTab>())
            .map(|t| t.read(cx).path().to_path_buf())
            .collect()
    })
}

fn open_file(shell: &Entity<AppShell>, vcx: &mut VisualTestContext, path: &Path, preview: bool) {
    let p = path.to_path_buf();
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_viewer_as(p, None, false, None, preview, window, cx)
        })
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn a_file_clicked_once_is_a_preview_the_next_one_replaces_and_a_double_click_keeps(
    cx: &mut TestAppContext,
) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let f = files(tmp.path(), 3);
    open_file(&shell, vcx, &f[0], true);
    assert_eq!(viewer_paths(&shell, vcx), vec![f[0].clone()]);
    open_file(&shell, vcx, &f[1], true);
    assert_eq!(
        viewer_paths(&shell, vcx),
        vec![f[1].clone()],
        "the preview was replaced, not stacked"
    );
    // the second click on the same file right away keeps it
    open_file(&shell, vcx, &f[1], true);
    open_file(&shell, vcx, &f[2], true);
    assert_eq!(
        viewer_paths(&shell, vcx),
        vec![f[1].clone(), f[2].clone()],
        "a double click pinned f1 as a real tab; f2 is the new preview"
    );
    let flags = vcx.update(|_, cx| shell.read(cx).tab_flags());
    assert_eq!(flags.values().filter(|f| f.preview).count(), 1);
    // opening the preview any other way keeps it
    open_file(&shell, vcx, &f[2], false);
    let flags = vcx.update(|_, cx| shell.read(cx).tab_flags());
    assert_eq!(flags.values().filter(|f| f.preview).count(), 0);
}

#[gpui::test]
fn previews_are_off_when_the_setting_is_off(cx: &mut TestAppContext) {
    let tabs = store::TabsConfig {
        preview: false,
        ..store::TabsConfig::default()
    };
    let (shell, vcx) = rig_top(cx, None, tabs);
    let tmp = tempfile::tempdir().unwrap();
    let f = files(tmp.path(), 2);
    open_file(&shell, vcx, &f[0], true);
    open_file(&shell, vcx, &f[1], true);
    assert_eq!(
        viewer_paths(&shell, vcx).len(),
        2,
        "every file keeps its tab"
    );
}

#[gpui::test]
fn the_file_limit_closes_the_least_recently_used_unpinned_file(cx: &mut TestAppContext) {
    let tabs = store::TabsConfig {
        max_file_tabs: 2,
        ..store::TabsConfig::default()
    };
    let (shell, vcx) = rig_top(cx, None, tabs);
    let tmp = tempfile::tempdir().unwrap();
    let f = files(tmp.path(), 4);
    open_file(&shell, vcx, &f[0], false);
    open_file(&shell, vcx, &f[1], false);
    // f0 is the oldest, but pinned: f1 goes when the third arrives
    let first = vcx.update(|_, cx| shell.read(cx).tab_ids()[0]);
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.toggle_pin(first, cx)));
    open_file(&shell, vcx, &f[2], false);
    assert_eq!(viewer_paths(&shell, vcx), vec![f[0].clone(), f[2].clone()]);
    open_file(&shell, vcx, &f[3], false);
    assert_eq!(viewer_paths(&shell, vcx), vec![f[0].clone(), f[3].clone()]);
}

// ---------------------------------------------------------------------------------------------
// Renaming (EX2-J): menu, F2's target method, Enter saves, Esc cancels
// ---------------------------------------------------------------------------------------------

/// A terminal tab whose shell has not started: it is never put in a pane, so nothing spawns.
fn add_deferred_terminal(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
    cwd: &Path,
) -> TabId {
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let theme = s.theme;
            let tab = cx.new(|cx| {
                crate::terminal_tab::TerminalTab::new_deferred(
                    theme,
                    Some(cwd.to_path_buf()),
                    window,
                    cx,
                )
            });
            let handle = TabHandle::new(tab);
            let id = handle.id();
            s.push_tab(handle, Vec::new(), cx);
            id
        })
    })
}

fn title_of(shell: &Entity<AppShell>, vcx: &mut VisualTestContext, id: TabId) -> String {
    vcx.update(|_, cx| {
        shell
            .read(cx)
            .slot(id)
            .expect("tab")
            .handle
            .info(cx)
            .title
            .to_string()
    })
}

#[gpui::test]
fn the_tab_menu_offers_rename_with_a_unique_key(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "selachi");
    let id = add_deferred_terminal(&shell, vcx, &a);
    let at = gpui::point(gpui::px(200.0), gpui::px(48.0));
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.open_tab_menu(id, at, window, cx)));
    let items = vcx.update(|_, cx| {
        shell
            .read(cx)
            .projects
            .menu
            .as_ref()
            .expect("the menu is open")
            .items
            .clone()
    });
    assert!(
        items.iter().any(|i| i.title == "Renombrar pestaña"),
        "the menu lists Renombrar"
    );
    let keys: std::collections::HashSet<char> = items.iter().map(|i| i.key).collect();
    assert_eq!(keys.len(), items.len(), "every entry has its own key");
}

#[gpui::test]
fn f2s_target_method_opens_the_editor_and_enter_saves_the_title(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "selachi");
    let id = add_deferred_terminal(&shell, vcx, &a);
    // F2 is bound to the action (registered with the first tab).
    let bound = vcx.update(|_, cx| {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let typed = gpui::Keystroke::parse("f2").expect("f2");
        keymap
            .bindings_for_action(&crate::app_shell::shortcuts::RenameActiveTab)
            .any(|b| b.match_keystrokes(std::slice::from_ref(&typed)).is_some())
    });
    assert!(bound, "F2 is bound to RenameActiveTab");
    // The F2 action calls exactly this with the active tab.
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.splits.panes.open(id);
            s.begin_rename_active(window, cx);
        })
    });
    assert!(vcx.update(|_, cx| shell.read(cx).rename_editor_is_open(cx)));
    assert_eq!(
        vcx.update(|_, cx| shell.read(cx).rename_editor_text(cx)),
        Some("selachi".to_string()),
        "the field starts with the title the pill shows"
    );

    vcx.update(|_, cx| shell.update(cx, |s, cx| s.rename_editor_set_text("build", cx)));
    vcx.simulate_keystrokes("enter");
    assert_eq!(title_of(&shell, vcx, id), "build");
    assert!(!vcx.update(|_, cx| shell.read(cx).rename_editor_is_open(cx)));
}

#[gpui::test]
fn escape_cancels_the_rename_and_empty_goes_back_to_the_automatic_title(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "selachi");
    let id = add_deferred_terminal(&shell, vcx, &a);
    let at = gpui::point(gpui::px(200.0), gpui::px(48.0));

    // Esc: the typed text is discarded.
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.begin_rename_tab(id, at, window, cx)));
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.rename_editor_set_text("nope", cx)));
    vcx.simulate_keystrokes("escape");
    assert_eq!(title_of(&shell, vcx, id), "selachi");

    // Enter saves; a later empty title (or the automatic one) clears the override.
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.begin_rename_tab(id, at, window, cx)));
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.rename_editor_set_text("build", cx)));
    vcx.simulate_keystrokes("enter");
    assert_eq!(title_of(&shell, vcx, id), "build");

    vcx.update(|window, cx| shell.update(cx, |s, cx| s.begin_rename_tab(id, at, window, cx)));
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.rename_editor_set_text("", cx)));
    vcx.simulate_keystrokes("enter");
    assert_eq!(title_of(&shell, vcx, id), "selachi", "vacío = automático");
    assert!(vcx.update(|_, cx| {
        shell
            .read(cx)
            .slot(id)
            .expect("tab")
            .handle
            .downcast::<crate::terminal_tab::TerminalTab>()
            .expect("terminal")
            .read(cx)
            .user_title()
            .is_none()
    }));
}

#[gpui::test]
fn only_chats_can_be_docked(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_top(cx, None, store::TabsConfig::default());
    let tmp = tempfile::tempdir().unwrap();
    let a = mkdir(tmp.path(), "a");
    let t = add_run_tab(&shell, vcx, &a, None);
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.dock_chat(t, crate::app_shell::dock::DockPlace::Right, window, cx)
        })
    });
    assert!(vcx.update(|_, cx| shell.read(cx).dock.is_none()));
    assert_eq!(tab_ids(&shell, vcx), vec![t], "the terminal stays a tab");
    assert!(hint(&shell, vcx).contains("chat"));
}
