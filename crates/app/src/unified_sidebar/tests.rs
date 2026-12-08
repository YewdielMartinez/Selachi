use super::*;
use super::tabs::kids_plan;
use crate::sidebar_view::ChildRow;

fn id(n: u64) -> TabId {
    gpui::EntityId::from(n)
}

#[test]
fn a_project_lists_its_launchers_and_the_suggestions_left() {
    let root = Path::new("C:/repo");
    let job = |id: u64, project: Option<&str>| Launcher {
        id,
        name: format!("l{id}"),
        command: format!("npm run s{id}"),
        project: project.map(PathBuf::from),
        ..Default::default()
    };
    let items = [
        job(1, Some("c:\\REPO")),
        job(2, Some("D:/other")),
        job(3, None),
    ];
    let state = |id| {
        if id == 1 {
            RunState::Running
        } else {
            RunState::Stopped
        }
    };
    let sec = launcher_section(true, &items, state, root, &[]).unwrap();
    assert_eq!(
        sec.rows.len(),
        1,
        "other projects and globals are not listed here"
    );
    assert_eq!(sec.rows[0].1, RunState::Running);
    assert_eq!(sec.suggestions, 0);

    // The switch is off (`[sidebar] show_launchers = false`): nothing is listed.
    assert_eq!(launcher_section(false, &items, state, root, &[]), None);

    // Nothing saved and nothing suggested: no list at all.
    assert_eq!(
        launcher_section(true, &items, state, Path::new("E:/none"), &[]),
        None
    );

    // A suggestion that is already saved does not count; a new one does.
    let saved = Suggestion {
        name: "x".into(),
        command: "npm run s1".into(),
        cwd: root.to_path_buf(),
    };
    let fresh = Suggestion {
        command: "npm run dev".into(),
        ..saved.clone()
    };
    let sec = launcher_section(true, &items, state, root, &[saved, fresh]).unwrap();
    assert_eq!(sec.suggestions, 1);
    let only = launcher_section(true, &[], state, root, &[fresh_for(root)]).unwrap();
    assert!(only.rows.is_empty() && only.suggestions == 1);
}

fn fresh_for(root: &Path) -> Suggestion {
    Suggestion {
        name: "dev".into(),
        command: "npm run dev".into(),
        cwd: root.to_path_buf(),
    }
}

#[test]
fn close_shows_on_selected_and_hovered_rows_only() {
    assert!(
        !close_visible(true, None, id(1)),
        "selected row keeps its status at rest"
    );
    assert!(
        !close_visible(true, Some(id(2)), id(1)),
        "another hovered row doesn't affect it"
    );
    assert!(
        close_visible(true, Some(id(1)), id(1)),
        "hovered selected row shows the x"
    );
    assert!(
        close_visible(false, Some(id(1)), id(1)),
        "hovered row shows the x"
    );
    assert!(!close_visible(false, None, id(1)));
    assert!(!close_visible(false, Some(id(2)), id(1)));
}

fn kid(thread: i64, depth: usize, running: bool, finished: bool) -> ChildRow {
    ChildRow {
        thread,
        tab: None,
        title: format!("hijo {thread}").into(),
        agent: "codex".into(),
        status: None,
        subtitle: "".into(),
        depth,
        running,
        finished,
    }
}

#[test]
fn subagents_nest_under_their_parent_behind_a_counting_chip() {
    assert_eq!(kids_plan(&[], false, false), None);
    let rows = vec![
        kid(1, 0, false, true),
        kid(2, 0, true, false),
        kid(3, 1, false, true),
    ];
    let plan = kids_plan(&rows, false, false).unwrap();
    assert_eq!(plan.summary, "3 subagentes · 1 en marcha");
    assert_eq!(plan.rows, vec![0, 1, 2]);
    assert_eq!(plan.more, None);
    // the chip folds the list but keeps counting
    let folded = kids_plan(&rows, true, false).unwrap();
    assert!(folded.rows.is_empty() && folded.running == 1);
}

#[test]
fn long_lists_fold_after_five_and_ver_todos_shows_the_rest() {
    let rows: Vec<ChildRow> = (1..=8).map(|i| kid(i, 0, i == 2, i != 2)).collect();
    let plan = kids_plan(&rows, false, false).unwrap();
    assert_eq!(plan.rows.len(), 5);
    assert!(plan.rows.contains(&1), "the running one is never hidden");
    assert_eq!(plan.more.as_deref(), Some("Ver todos (8)"));
    let all = kids_plan(&rows, false, true).unwrap();
    assert_eq!(all.rows.len(), 8);
    assert_eq!(all.more.as_deref(), Some("Ver menos"));
}

#[test]
fn hover_slot_follows_the_pointer_without_flicker() {
    assert_eq!(hover_transition(None, 1, true), Some(1));
    assert_eq!(hover_transition(Some(1), 1, false), None);
    // The next row's "entered" arrives before the previous row's "left": the late one is ignored.
    let s = hover_transition(Some(1), 2, true);
    assert_eq!(s, Some(2));
    assert_eq!(hover_transition(s, 1, false), Some(2));
}

#[test]
fn space_keys_unify_spellings_but_never_merge_different_folders() {
    let key = |p: &str| space_key(Path::new(p));
    assert_eq!(key(r"C:\repo"), key("C:/repo"));
    assert_eq!(key(r"C:\repo"), key(r"C:\repo\"));
    assert_eq!(key(r"C:\repo"), key(r"\\?\C:\repo"));
    assert_eq!(key(r"\\server\share\x"), key(r"\\server\share\x\"));
    assert_ne!(key(r"C:\a"), key(r"C:\ab"));
    assert_ne!(key(r"C:\a\b"), key(r"C:\a"));
    assert_ne!(key(r"C:\repo"), key(r"C:\other"));
    if cfg!(windows) {
        assert_eq!(key(r"C:\repo"), key(r"c:\REPO"));
        assert_eq!(key(r"C:\repo"), key(r"\\?\C:\REPO"));
    }
}

fn tab(n: u64, icon: panel_api::TabIcon, cwd: &str, project_root: Option<&str>) -> TabInfo {
    TabInfo {
        id: gpui::EntityId::from(n),
        title: "t".into(),
        icon,
        subtitle: None,
        status: None,
        last_activity: None,
        cwd: Some(PathBuf::from(cwd)),
        project_root: project_root.map(PathBuf::from),
        tag: None,
    }
}

#[test]
fn a_terminal_opened_in_a_project_joins_its_chat_space() {
    use panel_api::{Icon, TabIcon};
    // The chat lives in the project folder; the terminal reports its git root spelled another
    // way (`git rev-parse` writes forward slashes and may change the drive's case).
    let infos = [
        tab(
            1,
            TabIcon::Brand("claude".into()),
            r"C:\Proj",
            Some(r"C:\Proj"),
        ),
        tab(2, TabIcon::Kind(Icon::Terminal), "C:/Proj", Some("c:/Proj")),
    ];
    let candidates = vec![PathBuf::from(r"C:\Proj")];
    let fixed = regroup_infos(&infos, &candidates).expect("the roots are normalized");
    let spaces =
        crate::spaces::build_spaces(&fixed, store::GroupBy::Project, &HashMap::new(), &[]);
    assert_eq!(spaces.len(), 1, "one space, not a duplicate: {spaces:?}");
    assert_eq!(spaces[0].tabs, vec![0, 1]);
}

#[test]
fn a_terminal_in_a_project_subfolder_joins_the_project_too() {
    use panel_api::{Icon, TabIcon};
    let infos = [
        tab(
            1,
            TabIcon::Brand("claude".into()),
            r"C:\proj",
            Some(r"C:\proj"),
        ),
        tab(2, TabIcon::Kind(Icon::Terminal), r"C:\proj\src\app", None),
    ];
    let candidates = vec![PathBuf::from(r"C:\proj")];
    let fixed = regroup_infos(&infos, &candidates).expect("the subfolder is attributed");
    let spaces =
        crate::spaces::build_spaces(&fixed, store::GroupBy::Project, &HashMap::new(), &[]);
    assert_eq!(spaces.len(), 1);
    assert_eq!(spaces[0].tabs, vec![0, 1]);
}

#[test]
fn distinct_projects_are_not_merged() {
    use panel_api::{Icon, TabIcon};
    let infos = [
        tab(1, TabIcon::Kind(Icon::Terminal), r"C:\a", Some(r"C:\a")),
        tab(2, TabIcon::Kind(Icon::Terminal), r"C:\b", Some(r"C:\b")),
    ];
    let fixed = regroup_infos(&infos, &[]).unwrap_or_else(|| infos.to_vec());
    let spaces =
        crate::spaces::build_spaces(&fixed, store::GroupBy::Project, &HashMap::new(), &[]);
    assert_eq!(spaces.len(), 2);
}

#[test]
fn selecting_a_terminal_keeps_its_project_as_the_destination() {
    let known = vec![PathBuf::from(r"C:\proj")];
    // The cwd is a subfolder of the project while the git root is the repository above it.
    assert_eq!(
        selection_root(
            Some(Path::new(r"C:\proj\src")),
            Some(Path::new(r"C:\repo")),
            &known
        ),
        Some(space_key(Path::new(r"C:\proj")))
    );
}
