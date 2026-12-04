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
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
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
