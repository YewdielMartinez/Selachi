//! What makes many tabs manageable (ola 12A), as pure state and pure plans so it is unit tested:
//! pinned and preview tabs, the most-recently-used order (Ctrl+Tab), which tabs a "close others /
//! to the right / all in the project" closes, the per-project limit of file tabs, the groups of
//! the tab strip and the search of the "all tabs" list. The shell owns an instance and applies
//! the plans (closing asks first when a tab is running); nothing here touches a window.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use panel_api::{TabId, TabInfo};
use store::GroupBy;

use crate::grouping::project_key;
use crate::paths::same_path;
use crate::spaces::build_spaces;

/// What the views need to know about a tab besides its [`TabInfo`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabFlags {
    /// Kept: survives "close others / all" and the file limit, shows a pin.
    pub pinned: bool,
    /// A file opened with a single click: the next one replaces it (shown in italics).
    pub preview: bool,
}

/// A walk that nobody ended (the chord has no modifier to release) is dropped after this.
const CYCLE_STALE: Duration = Duration::from_secs(3);

/// An MRU walk in progress (Ctrl+Tab held down).
#[derive(Clone, Debug)]
struct Cycle {
    /// When the last step happened (a walk nobody ends, e.g. a chord without a modifier, expires).
    at: Instant,
    /// The MRU order at the moment the walk started.
    order: Vec<TabId>,
    pos: usize,
}

/// Pinned / preview flags and the most-recently-used order of the open tabs.
#[derive(Clone, Debug, Default)]
pub struct TabsState {
    pinned: HashSet<TabId>,
    preview: HashSet<TabId>,
    /// Most recent first.
    mru: Vec<TabId>,
    cycle: Option<Cycle>,
    /// The last click on a preview file (a second one soon after keeps it).
    last_click: Option<(TabId, Instant)>,
    /// The last click that selected a tab (two of them on the same tab are a double click).
    last_select: Option<(TabId, Instant)>,
    /// Groups of the tab strip that are folded (keys of [`StripGroup::key`]).
    pub folded: HashSet<PathBuf>,
}

impl TabsState {
    pub fn flags(&self, id: TabId) -> TabFlags {
        TabFlags {
            pinned: self.pinned.contains(&id),
            preview: self.preview.contains(&id),
        }
    }

    pub fn is_pinned(&self, id: TabId) -> bool {
        self.pinned.contains(&id)
    }

    pub fn is_preview(&self, id: TabId) -> bool {
        self.preview.contains(&id)
    }

    /// Pinning keeps a tab, so it stops being a preview.
    pub fn set_pinned(&mut self, id: TabId, pinned: bool) {
        if pinned {
            self.pinned.insert(id);
            self.preview.remove(&id);
        } else {
            self.pinned.remove(&id);
        }
    }

    pub fn set_preview(&mut self, id: TabId, preview: bool) {
        if preview && !self.pinned.contains(&id) {
            self.preview.insert(id);
        } else {
            self.preview.remove(&id);
        }
    }

    /// The tab became the active one. While an MRU walk is going the order is frozen (the walk
    /// passes through tabs without reordering them); [`TabsState::end_cycle`] commits the end.
    pub fn touch(&mut self, id: TabId) {
        if self.cycle.is_some() {
            return;
        }
        self.mru.retain(|t| *t != id);
        self.mru.insert(0, id);
    }

    /// The tab was closed.
    pub fn forget(&mut self, id: TabId) {
        self.pinned.remove(&id);
        self.preview.remove(&id);
        self.last_select = self.last_select.filter(|(t, _)| *t != id);
        self.mru.retain(|t| *t != id);
        if let Some(c) = &mut self.cycle {
            c.order.retain(|t| *t != id);
            if c.order.is_empty() {
                self.cycle = None;
            } else {
                c.pos = c.pos.min(c.order.len() - 1);
            }
        }
    }

    /// Ctrl+Tab (`dir = 1`) / Ctrl+Shift+Tab (`-1`): the next tab in most-recently-used order.
    /// The first step goes to the tab used before this one; further steps (the chord is still
    /// held) go back through the history. `live` are the open tabs (their list order), `current`
    /// the active one. A walk that nobody ended ([`CYCLE_STALE`]) starts over.
    pub fn cycle(
        &mut self,
        dir: isize,
        current: Option<TabId>,
        live: &[TabId],
        now: Instant,
    ) -> Option<TabId> {
        if live.is_empty() {
            return None;
        }
        if self
            .cycle
            .as_ref()
            .is_some_and(|c| now.saturating_duration_since(c.at) > CYCLE_STALE)
        {
            self.end_cycle();
        }
        if self.cycle.is_none() {
            let mut order: Vec<TabId> = current.into_iter().collect();
            order.extend(
                self.mru
                    .iter()
                    .copied()
                    .filter(|t| live.contains(t) && Some(*t) != current),
            );
            // Tabs never activated yet go last, in list order.
            let missing: Vec<TabId> = live
                .iter()
                .copied()
                .filter(|t| !order.contains(t))
                .collect();
            order.extend(missing);
            self.cycle = Some(Cycle {
                at: now,
                order,
                pos: 0,
            });
        }
        let c = self.cycle.as_mut()?;
        c.at = now;
        let len = c.order.len() as isize;
        c.pos = (c.pos as isize + dir).rem_euclid(len) as usize;
        Some(c.order[c.pos])
    }

    /// A click on a preview file. `true` when it is the second one on the same tab within
    /// `within` (a double click): the preview should be kept.
    pub fn preview_click(&mut self, id: TabId, now: Instant, within: Duration) -> bool {
        let double = self
            .last_click
            .is_some_and(|(t, at)| t == id && now.saturating_duration_since(at) <= within);
        self.last_click = if double { None } else { Some((id, now)) };
        double
    }

    /// A click on a tab. `true` when it is the second one on the same tab within `within` (a
    /// double click): the shell then opens the tab's title editor. The pair is consumed, so a
    /// third click starts over.
    pub fn select_click(&mut self, id: TabId, now: Instant, within: Duration) -> bool {
        let double = self
            .last_select
            .is_some_and(|(t, at)| t == id && now.saturating_duration_since(at) <= within);
        self.last_select = if double { None } else { Some((id, now)) };
        double
    }

    /// The chord was released (or something else was selected): the tab the walk ended on becomes
    /// the most recent one.
    pub fn end_cycle(&mut self) {
        if let Some(c) = self.cycle.take()
            && let Some(id) = c.order.get(c.pos).copied()
        {
            self.touch(id);
        }
    }

    /// Open tabs from least to most recently used (tabs never activated first).
    pub fn lru_order(&self, live: &[TabId]) -> Vec<TabId> {
        let mut out: Vec<TabId> = live
            .iter()
            .copied()
            .filter(|t| !self.mru.contains(t))
            .collect();
        out.extend(self.mru.iter().rev().copied().filter(|t| live.contains(t)));
        out
    }
}

/// Which tabs a "close ..." command of the tab menu is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseScope {
    /// Every other tab of the anchor's project.
    Others,
    /// The tabs of the anchor's project after it.
    Right,
    /// Every tab of the anchor's project.
    Project,
}

fn same_project(a: &TabInfo, b: &TabInfo) -> bool {
    match (project_key(a), project_key(b)) {
        (Some(x), Some(y)) => same_path(&x, &y),
        (None, None) => true,
        _ => false,
    }
}

/// The tabs `scope` closes around `anchor`, in list order. Pinned tabs are never included (they
/// close only on their own x / Ctrl+W), and neither are tabs of other projects.
pub fn close_plan(
    infos: &[TabInfo],
    state: &TabsState,
    anchor: TabId,
    scope: CloseScope,
) -> Vec<TabId> {
    let Some(ai) = infos.iter().position(|i| i.id == anchor) else {
        return Vec::new();
    };
    infos
        .iter()
        .enumerate()
        .filter(|(_, i)| same_project(i, &infos[ai]))
        .filter(|(ix, i)| match scope {
            CloseScope::Others => i.id != anchor,
            CloseScope::Right => *ix > ai,
            CloseScope::Project => true,
        })
        .map(|(_, i)| i.id)
        .filter(|id| !state.is_pinned(*id))
        .collect()
}

/// Tabs to close so that `project` keeps at most `limit` file tabs after `keep` was opened or
/// shown: the least recently used ones that are not pinned. `limit == 0` is "no limit".
pub fn file_limit_plan(
    infos: &[TabInfo],
    is_file: impl Fn(TabId) -> bool,
    state: &TabsState,
    keep: TabId,
    limit: usize,
) -> Vec<TabId> {
    if limit == 0 {
        return Vec::new();
    }
    let Some(anchor) = infos.iter().find(|i| i.id == keep) else {
        return Vec::new();
    };
    let files: Vec<TabId> = infos
        .iter()
        .filter(|i| is_file(i.id) && same_project(i, anchor))
        .map(|i| i.id)
        .collect();
    let over = files.len().saturating_sub(limit);
    if over == 0 {
        return Vec::new();
    }
    state
        .lru_order(&files)
        .into_iter()
        .filter(|id| *id != keep && !state.is_pinned(*id))
        .take(over)
        .collect()
}

/// A project of the tab strip: its open tabs, pinned first.
#[derive(Clone, Debug, PartialEq)]
pub struct StripGroup {
    pub root: PathBuf,
    pub name: String,
    /// Indices into the tab list.
    pub tabs: Vec<usize>,
    /// Tabs that belong to no project (settings, loose files).
    pub headless: bool,
}

impl StripGroup {
    pub fn key(&self) -> PathBuf {
        if self.root.as_os_str().is_empty() {
            PathBuf::from(format!("group:{}", self.name))
        } else {
            self.root.clone()
        }
    }
}

/// The tabs grouped by project in order of first use; inside a group the pinned ones come first
/// (the rest keep their order).
pub fn strip_groups(infos: &[TabInfo], pinned: impl Fn(TabId) -> bool) -> Vec<StripGroup> {
    build_spaces(
        infos,
        GroupBy::Project,
        &std::collections::HashMap::new(),
        &[],
    )
    .into_iter()
    .map(|s| {
        let mut tabs = s.tabs;
        tabs.sort_by_key(|ix| !pinned(infos[*ix].id));
        StripGroup {
            root: s.root,
            name: s.name,
            tabs,
            headless: s.headless,
        }
    })
    .collect()
}

/// The tab strip groups its tabs when more than one project has some (a single project needs no
/// header).
pub fn strip_is_grouped(groups: &[StripGroup], enabled: bool) -> bool {
    enabled && groups.iter().filter(|g| !g.headless).count() > 1
}

/// Indices of the tabs whose title, project or subtitle contain every word of `query`
/// (case-insensitive). An empty query matches all.
pub fn filter_tabs(infos: &[TabInfo], query: &str) -> Vec<usize> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    infos
        .iter()
        .enumerate()
        .filter(|(_, i)| {
            if words.is_empty() {
                return true;
            }
            let hay = haystack(i);
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .map(|(ix, _)| ix)
        .collect()
}

fn haystack(i: &TabInfo) -> String {
    let mut s = i.title.to_lowercase();
    if let Some(sub) = &i.subtitle {
        s.push(' ');
        s.push_str(&sub.to_lowercase());
    }
    if let Some(p) = project_key(i) {
        s.push(' ');
        s.push_str(&crate::grouping::project_name(&p).to_lowercase());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use panel_api::{Icon, TabIcon};

    fn id(n: u64) -> TabId {
        gpui::EntityId::from(n)
    }

    fn info(n: u64, title: &str, project: &str) -> TabInfo {
        TabInfo {
            id: gpui::EntityId::from(n),
            title: title.to_string().into(),
            icon: TabIcon::Kind(Icon::Terminal),
            subtitle: None,
            status: None,
            last_activity: None,
            cwd: Some(PathBuf::from(format!("C:/dev/{project}"))),
            project_root: None,
            tag: None,
        }
    }

    #[test]
    fn mru_walk_goes_back_through_the_history_without_reordering_until_it_ends() {
        let t0 = Instant::now();
        let live = [id(1), id(2), id(3), id(4)];
        let mut s = TabsState::default();
        for n in [1, 2, 3, 4] {
            s.touch(id(n));
        }
        // 4 is active; history: 4, 3, 2, 1
        assert_eq!(s.cycle(1, Some(id(4)), &live, t0), Some(id(3)));
        // still held: the next step goes deeper, and selecting does not reorder
        s.touch(id(3));
        assert_eq!(s.cycle(1, Some(id(3)), &live, t0), Some(id(2)));
        // a step back with shift
        assert_eq!(s.cycle(-1, Some(id(2)), &live, t0), Some(id(3)));
        s.end_cycle();
        // 3 is now the most recent and 4 the one before it: Ctrl+Tab toggles between them
        assert_eq!(s.cycle(1, Some(id(3)), &live, t0), Some(id(4)));
        s.end_cycle();
        assert_eq!(s.cycle(1, Some(id(4)), &live, t0), Some(id(3)));
    }

    #[test]
    fn mru_walk_wraps_and_includes_tabs_never_activated() {
        let t0 = Instant::now();
        let live = [id(1), id(2), id(3)];
        let mut s = TabsState::default();
        s.touch(id(1));
        assert_eq!(s.cycle(1, Some(id(1)), &live, t0), Some(id(2)));
        assert_eq!(s.cycle(1, Some(id(2)), &live, t0), Some(id(3)));
        assert_eq!(s.cycle(1, Some(id(3)), &live, t0), Some(id(1)));
        assert_eq!(s.cycle(1, None, &[], t0), None);
    }

    #[test]
    fn a_closed_tab_leaves_the_history_and_the_walk() {
        let t0 = Instant::now();
        let live = [id(1), id(2), id(3)];
        let mut s = TabsState::default();
        for n in [1, 2, 3] {
            s.touch(id(n));
        }
        assert_eq!(s.cycle(1, Some(id(3)), &live, t0), Some(id(2)));
        s.forget(id(2));
        s.end_cycle();
        let live = [id(1), id(3)];
        assert_eq!(s.cycle(1, Some(id(3)), &live, t0), Some(id(1)));
    }

    #[test]
    fn pinning_a_preview_keeps_it() {
        let mut s = TabsState::default();
        s.set_preview(id(1), true);
        assert!(s.is_preview(id(1)));
        s.set_pinned(id(1), true);
        assert!(s.is_pinned(id(1)) && !s.is_preview(id(1)));
        s.set_preview(id(1), true);
        assert!(!s.is_preview(id(1)), "a pinned tab is never a preview");
        s.forget(id(1));
        assert_eq!(s.flags(id(1)), TabFlags::default());
    }

    #[test]
    fn close_plans_stay_in_the_project_and_spare_pinned_tabs() {
        let infos = [
            info(1, "a1", "a"),
            info(2, "b1", "b"),
            info(3, "a2", "a"),
            info(4, "a3", "a"),
            info(5, "a4", "a"),
        ];
        let mut s = TabsState::default();
        s.set_pinned(id(4), true);
        assert_eq!(
            close_plan(&infos, &s, id(3), CloseScope::Others),
            vec![id(1), id(5)]
        );
        assert_eq!(
            close_plan(&infos, &s, id(3), CloseScope::Right),
            vec![id(5)]
        );
        assert_eq!(
            close_plan(&infos, &s, id(1), CloseScope::Project),
            vec![id(1), id(3), id(5)]
        );
        assert!(close_plan(&infos, &s, id(99), CloseScope::Project).is_empty());
    }

    #[test]
    fn the_file_limit_closes_the_least_recently_used_unpinned_files() {
        let infos = [
            info(1, "f1", "a"),
            info(2, "f2", "a"),
            info(3, "f3", "a"),
            info(4, "f4", "a"),
            info(5, "term", "a"),
            info(6, "other", "b"),
        ];
        let is_file = |t: TabId| t != id(5);
        let mut s = TabsState::default();
        for n in [1, 2, 3, 4] {
            s.touch(id(n));
        }
        s.touch(id(1)); // f1 was used again: f2 is now the oldest
        s.set_pinned(id(2), true);
        // 4 files, limit 2: close 2; f2 is pinned so f3 then f4 go
        assert_eq!(
            file_limit_plan(&infos, is_file, &s, id(1), 2),
            vec![id(3), id(4)]
        );
        // under the limit, and "no limit"
        assert!(file_limit_plan(&infos, is_file, &s, id(1), 4).is_empty());
        assert!(file_limit_plan(&infos, is_file, &s, id(1), 0).is_empty());
    }

    #[test]
    fn the_strip_groups_by_project_with_pinned_first_and_only_when_there_are_several() {
        let infos = [info(1, "a1", "a"), info(2, "b1", "b"), info(3, "a2", "a")];
        let mut s = TabsState::default();
        s.set_pinned(id(3), true);
        let g = strip_groups(&infos, |t| s.is_pinned(t));
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].name.as_str(), g[0].tabs.clone()), ("a", vec![2, 0]));
        assert!(strip_is_grouped(&g, true));
        assert!(!strip_is_grouped(&g, false));
        assert!(!strip_is_grouped(&g[..1], true));
    }

    #[test]
    fn search_matches_every_word_in_title_subtitle_or_project() {
        let mut infos = [
            info(1, "main.rs", "selachi"),
            info(2, "README", "web"),
            info(3, "Chat", "selachi"),
        ];
        infos[2].subtitle = Some("Opus 5.5".into());
        assert_eq!(filter_tabs(&infos, ""), vec![0, 1, 2]);
        assert_eq!(filter_tabs(&infos, "SELACHI"), vec![0, 2]);
        assert_eq!(filter_tabs(&infos, "selachi opus"), vec![2]);
        assert_eq!(filter_tabs(&infos, "readme web"), vec![1]);
        assert!(filter_tabs(&infos, "zzz").is_empty());
    }

    #[test]
    fn a_second_click_on_the_same_preview_soon_after_is_a_double_click() {
        let t0 = Instant::now();
        let w = Duration::from_millis(500);
        let mut s = TabsState::default();
        assert!(!s.preview_click(id(1), t0, w));
        assert!(s.preview_click(id(1), t0 + Duration::from_millis(300), w));
        // the double click consumed the pair: the next one starts again
        assert!(!s.preview_click(id(1), t0 + Duration::from_millis(400), w));
        // another file, or too late, is a single click
        assert!(!s.preview_click(id(2), t0 + Duration::from_millis(500), w));
        assert!(!s.preview_click(id(2), t0 + Duration::from_millis(2000), w));
    }

    #[test]
    fn two_selects_on_the_same_tab_soon_after_are_a_double_click() {
        let t0 = Instant::now();
        let w = Duration::from_millis(500);
        let mut s = TabsState::default();
        assert!(!s.select_click(id(1), t0, w));
        assert!(s.select_click(id(1), t0 + Duration::from_millis(300), w));
        // the pair is consumed: the next click starts again
        assert!(!s.select_click(id(1), t0 + Duration::from_millis(400), w));
        // another tab, or too late, is a single click
        assert!(!s.select_click(id(2), t0 + Duration::from_millis(500), w));
        assert!(!s.select_click(id(2), t0 + Duration::from_millis(2000), w));
        // closing the tab drops a pending click
        s.forget(id(2));
        assert!(!s.select_click(id(2), t0 + Duration::from_millis(2100), w));
    }

    #[test]
    fn a_walk_nobody_ended_starts_over() {
        let t0 = Instant::now();
        let live = [id(1), id(2), id(3)];
        let mut s = TabsState::default();
        for n in [1, 2, 3] {
            s.touch(id(n));
        }
        assert_eq!(s.cycle(1, Some(id(3)), &live, t0), Some(id(2)));
        // long after, the walk is committed (2 is now the most recent) and a new one begins
        let later = t0 + CYCLE_STALE + Duration::from_secs(1);
        assert_eq!(s.cycle(1, Some(id(2)), &live, later), Some(id(3)));
    }
}
