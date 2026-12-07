//! The git panel: header (branch, worktrees, sync), Changes with inline diff, commit box,
//! history and checkpoints. It adapts to [`WidthClass`] and the measured width, never to its zone:
//!
//! * `Compact` (< 320 px): one column with tabs (Cambios | Historial | Checkpoints).
//! * `Regular`: one scrolling column with every section; the commit box stays pinned below it.
//! * Regular and at least [`WIDE_FROM_PX`] wide: two columns (changes + commit | history +
//!   checkpoints).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::SystemTime;

use git_svc::{DeltaKind, DraftKind, GitAction, GitignoreMode, Worktree};
use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClickEvent, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::*, px,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::{Radius, Theme};
use ui_kit::{
    ActionSize, Button, ContextMenu, EnterMode, GhostButton, ListRow, MeasuredWidth, MenuItem,
    Pill, Placement, Popover, ScrollArea, TabItem, Tabs, TextField, TextFieldEvent, Tooltip,
    UniformListScrollHandle, VirtualList, WireFill, WireRect, Wireframe, icon,
};

use crate::cmd::{GitOp, Slot, commit_message};
use crate::data::{DiffTarget, GitData, same_path, worktree_label};
use crate::fmt::{plural, relative_time, truncate_end, truncate_middle, unix_secs};
use crate::gate::Gate;
use crate::model::{CheckpointFiles, DraftReady, GitModel, Load, OpFinished};
use crate::sections::{FileRow, Section, build_sections, total_changes};
use crate::widgets::{
    diff_card, empty_state, file_row, gate_card, gitignore_card, mini_button, quiet_error_card,
    section_header, tag, working_target,
};

mod conflicts;
mod explorer;
mod project;
mod repos;
pub use explorer::SPLIT_FROM_PX;
mod pr_view;
pub use pr_view::pr_pill;

/// Panel id stored in `layout.right_panel`.
pub const PANEL_ID: &str = "git";

/// Measured width from which the Regular layout uses two columns.
pub const WIDE_FROM_PX: f32 = 760.0;
/// Rows of one section painted before "Mostrar todos".
const SECTION_LIMIT: usize = 100;
/// History rows visible at once when the history is not the whole tab.
const HISTORY_ROWS: usize = 8;

/// Registers as `git`.
pub struct GitPanelProvider {
    model: Entity<GitModel>,
}

impl GitPanelProvider {
    /// A provider over the app's [`GitModel`]. Keep a clone of the entity to subscribe to
    /// [`crate::GitPanelEvent`] before moving the provider into the registry.
    pub fn new(model: Entity<GitModel>) -> Self {
        Self { model }
    }
}

fn root_of(ctx: &PanelCtx) -> Option<std::path::PathBuf> {
    ctx.project_root.clone().or_else(|| ctx.cwd.clone())
}

impl PanelProvider for GitPanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Git".into()
    }

    fn icon(&self) -> Icon {
        Icon::GitBranch
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Right, PanelZone::Sidebar, PanelZone::Main]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let model = self.model.clone();
        model.update(cx, |m, cx| m.set_root(root_of(&ctx), cx));
        cx.new(|cx| GitPanel::new(ctx, model, cx)).into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<GitPanel>() else {
            return false;
        };
        panel.update(cx, |p, cx| p.retarget(ctx.clone(), cx));
        true
    }
}

/// 1-bit thumbnail for the layout panel: branch pill, grouped file rows and the commit box.
pub fn thumbnail(theme: &Theme) -> Wireframe {
    use WireFill::{Dither, Outline, Solid};
    let r = WireRect::new;
    Wireframe::new(theme).rects([
        r(1, 1, 10, 2, Solid),
        r(12, 1, 4, 2, Dither),
        r(22, 1, 9, 2, Outline),
        r(1, 5, 8, 1, Solid),
        r(2, 7, 3, 1, Solid),
        r(6, 7, 17, 1, Dither),
        r(2, 9, 3, 1, Solid),
        r(6, 9, 13, 1, Dither),
        r(1, 12, 11, 1, Solid),
        r(2, 14, 3, 1, Solid),
        r(6, 14, 19, 1, Dither),
        r(1, 16, 30, 3, Outline),
        r(22, 17, 8, 1, Solid),
    ])
}

// ---------------------------------------------------------------------------------------------
// Pure layout decisions
// ---------------------------------------------------------------------------------------------

/// How the panel arranges its sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Compact: one column, one section at a time behind tabs.
    Tabs,
    /// One scrolling column with every section.
    Stacked,
    /// Two columns.
    Columns,
}

/// The layout for a width class and the measured width of the panel.
pub fn layout_for(class: WidthClass, width_px: f32) -> Layout {
    match class {
        WidthClass::Compact => Layout::Tabs,
        WidthClass::Regular if width_px >= WIDE_FROM_PX => Layout::Columns,
        WidthClass::Regular => Layout::Stacked,
    }
}

/// The compact tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Changes,
    History,
    /// Branches: list, switch, create and compare.
    Branches,
    Checkpoints,
    /// Pull request and CI; only listed while `gh` is available.
    Pr,
    /// Every repository of the open projects and the configured folders.
    Repos,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Changes,
        Tab::Pr,
        Tab::History,
        Tab::Branches,
        Tab::Checkpoints,
        Tab::Repos,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Tab::Changes => "Cambios",
            Tab::History => "Historial",
            Tab::Branches => "Ramas",
            Tab::Checkpoints => "Checkpoints",
            Tab::Pr => "PR",
            Tab::Repos => "Repos",
        }
    }
}

/// Characters a path may use on a file row in a column `width_px` wide.
pub fn path_budget(width_px: f32, compact: bool) -> usize {
    let overhead = 24.0 /* padding */ + 26.0 /* letter */ + 28.0 /* stage button */ + 14.0
        + if compact { 0.0 } else { 62.0 /* +n -m */ + 24.0 /* file icon */ };
    (((width_px - overhead) / 6.6).floor() as i64).clamp(10, 120) as usize
}

// ---------------------------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------------------------

pub struct GitPanel {
    ctx: PanelCtx,
    model: Entity<GitModel>,
    subject: Entity<TextField>,
    body: Entity<TextField>,
    wt_name: Entity<TextField>,
    cp_label: Entity<TextField>,
    /// "Crear PR" form fields.
    pr_title: Entity<TextField>,
    pr_body: Entity<TextField>,
    pr_form: bool,
    pr_draft: bool,
    pr_all_checks: bool,
    /// History browser: search box (applied after a short pause) and its pending task.
    hist_search: Entity<TextField>,
    hist_debounce: Option<gpui::Task<()>>,
    /// Branch explorer: filter, "nueva rama" and "crear rama aquí" fields.
    branch_filter: Entity<TextField>,
    new_branch: Entity<TextField>,
    commit_branch: Entity<TextField>,
    branch_new_open: bool,
    commit_branch_open: bool,
    show_all_files: bool,
    compare_mode: git_svc::CompareMode,
    /// "Comparar…": the two reference fields and which side the suggestion list fills.
    cmp_a: Entity<TextField>,
    cmp_b: Entity<TextField>,
    cmp_pick: Option<ComparePick>,
    /// The history / branches as a full view (wide layouts).
    full: Option<Tab>,
    tab: Tab,
    collapsed: HashSet<&'static str>,
    show_all: HashSet<Section>,
    wt_open: bool,
    /// The header's repository switcher is open.
    repo_open: bool,
    wt_new: bool,
    cp_new: bool,
    /// "Resolver conflictos": the block whose base is unfolded, the file preview and the
    /// pending Continue / Abort confirmation.
    conflict_base: HashSet<usize>,
    conflict_preview: bool,
    conflict_confirm: Option<ConflictConfirm>,
    /// The real width of the panel's zone (logical px), measured while painting.
    measure: MeasuredWidth,
    /// Scroll state of every plain list (Changes, PR, checkpoints, conflicts, explorer...).
    scrolls: HashMap<&'static str, ScrollHandle>,
    /// Scroll state of the virtual lists (history, branches, repositories).
    history_scroll: UniformListScrollHandle,
    /// The context menu state of every commit / branch row (right click and the "..." button).
    row_menus: std::rc::Rc<ui_kit::RowMenus>,
    branches_scroll: UniformListScrollHandle,
    repos_scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

/// A pending "Continuar" / "Abortar" of the conflict view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConflictConfirm {
    Continue,
    Abort,
}

/// The "Comparar…" picker: whether the suggestion list fills A (`true`) or B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ComparePick {
    pub side_a: bool,
}

impl GitPanel {
    pub fn new(ctx: PanelCtx, model: Entity<GitModel>, cx: &mut Context<Self>) -> Self {
        model.update(cx, |m, _| m.attach_view());
        let theme = ctx.theme;
        // The panel draws the box around each field (`input_box`): the fields are bare.
        let subject = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Mensaje del commit")
        });
        // The description is a real multi-line area: Enter is a newline, Ctrl+Enter commits.
        let body = cx.new(|cx| {
            TextField::area(theme, cx)
                .bare()
                .enter_mode(EnterMode::Newline)
                .lines(2, 6)
                .placeholder("Descripción (opcional)")
        });
        let wt_name = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("nombre del worktree")
        });
        let cp_label = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("etiqueta (opcional)")
        });

        let pr_title = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Título del pull request")
        });
        let pr_body = cx.new(|cx| {
            TextField::area(theme, cx)
                .bare()
                .enter_mode(EnterMode::Newline)
                .lines(3, 8)
                .placeholder("Descripción (Markdown)")
        });

        let hist_search = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar commits")
        });
        let branch_filter = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Filtrar ramas")
        });
        let new_branch = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("nombre de la rama nueva")
        });
        let commit_branch = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("nombre de la rama nueva")
        });
        let cmp_a = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("rama, tag o commit")
        });
        let cmp_b = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("rama, tag, commit o árbol de trabajo")
        });
        let mut subs = vec![cx.observe(&model, |this, _, cx| {
            this.take_history_request(cx);
            this.take_repos_request(cx);
            this.take_compare_request(cx);
            cx.notify();
        })];
        subs.push(
            cx.subscribe(&hist_search, |this, _, ev: &TextFieldEvent, cx| {
                this.hist_search_event(ev, cx)
            }),
        );
        for field in [&branch_filter, &new_branch, &commit_branch] {
            subs.push(cx.subscribe(field, |_, _, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }));
        }
        subs.push(cx.subscribe(
            &cmp_a,
            |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => {
                    if let Some(p) = this.cmp_pick.as_mut() {
                        p.side_a = true;
                    }
                    cx.notify();
                }
                TextFieldEvent::Submit => this.run_compare_pick(cx),
                _ => {}
            },
        ));
        subs.push(cx.subscribe(
            &cmp_b,
            |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => {
                    if let Some(p) = this.cmp_pick.as_mut() {
                        p.side_a = false;
                    }
                    cx.notify();
                }
                TextFieldEvent::Submit => this.run_compare_pick(cx),
                _ => {}
            },
        ));
        for field in [&pr_title, &pr_body] {
            subs.push(cx.subscribe(field, |_, _, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }));
        }
        subs.push(cx.subscribe(&model, |this, _, ev: &DraftReady, cx| {
            this.apply_draft(ev.kind, cx)
        }));
        // Enter in the subject, or Ctrl+Enter in the description, starts the commit. That only
        // opens the review card: nothing runs until "Confirmar".
        for field in [&subject, &body] {
            subs.push(
                cx.subscribe(field, |this, _, ev: &TextFieldEvent, cx| match ev {
                    TextFieldEvent::Changed => cx.notify(),
                    TextFieldEvent::Submit => this.begin_commit(false, cx),
                    _ => {}
                }),
            );
        }
        subs.push(
            cx.subscribe(&wt_name, |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => cx.notify(),
                TextFieldEvent::Submit => this.create_worktree(cx),
                TextFieldEvent::Cancel => {
                    this.wt_new = false;
                    cx.notify();
                }
                _ => {}
            }),
        );
        subs.push(
            cx.subscribe(&cp_label, |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Submit => this.create_checkpoint(cx),
                TextFieldEvent::Cancel => {
                    this.cp_new = false;
                    cx.notify();
                }
                _ => {}
            }),
        );
        subs.push(cx.subscribe(&model, |this, _, ev: &OpFinished, cx| {
            this.op_finished(ev, cx)
        }));
        let for_release = model.clone();
        subs.push(cx.on_release(move |_, cx| for_release.update(cx, |m, cx| m.detach_view(cx))));

        let mut this = Self {
            ctx,
            model,
            subject,
            body,
            wt_name,
            cp_label,
            pr_title,
            pr_body,
            pr_form: false,
            pr_draft: false,
            pr_all_checks: false,
            hist_search,
            hist_debounce: None,
            branch_filter,
            new_branch,
            commit_branch,
            branch_new_open: false,
            commit_branch_open: false,
            show_all_files: false,
            compare_mode: git_svc::CompareMode::MergeBase,
            cmp_a,
            cmp_b,
            cmp_pick: None,
            full: None,
            tab: Tab::Changes,
            collapsed: HashSet::new(),
            show_all: HashSet::new(),
            wt_open: false,
            repo_open: false,
            wt_new: false,
            cp_new: false,
            conflict_base: HashSet::new(),
            conflict_preview: false,
            conflict_confirm: None,
            measure: MeasuredWidth::with_breaks(&[SPLIT_FROM_PX, WIDE_FROM_PX]),
            scrolls: HashMap::new(),
            history_scroll: UniformListScrollHandle::new(),
            row_menus: std::rc::Rc::new(ui_kit::RowMenus::new()),
            branches_scroll: UniformListScrollHandle::new(),
            repos_scroll: UniformListScrollHandle::new(),
            _subs: subs,
        };
        // A draft that arrived while no panel was open.
        this.apply_draft(DraftKind::Commit, cx);
        this.apply_draft(DraftKind::PullRequest, cx);
        this.take_history_request(cx);
        this.take_repos_request(cx);
        this
    }

    /// "Git: ver historial" asked for the history while this panel was (or got) mounted.
    fn take_history_request(&mut self, cx: &mut Context<Self>) {
        if self.model.update(cx, |m, _| m.take_history_request()) {
            self.open_explorer(Tab::History, cx);
        }
    }

    /// "Repositorios" was asked for (palette): shows the view.
    fn take_repos_request(&mut self, cx: &mut Context<Self>) {
        if self.model.update(cx, |m, _| m.take_repos_request()) {
            self.open_explorer(Tab::Repos, cx);
        }
    }

    /// The shell moved / resized the panel or the active tab changed directory.
    pub fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        let root = root_of(&ctx);
        if self.ctx.theme != ctx.theme {
            for f in [
                &self.subject,
                &self.body,
                &self.wt_name,
                &self.cp_label,
                &self.pr_title,
                &self.pr_body,
                &self.hist_search,
                &self.branch_filter,
                &self.new_branch,
                &self.commit_branch,
                &self.cmp_a,
                &self.cmp_b,
            ] {
                let theme = ctx.theme;
                f.update(cx, |f, cx| f.set_theme(theme, cx));
            }
        }
        self.ctx = ctx;
        self.model.update(cx, |m, cx| m.set_root(root, cx));
        cx.notify();
    }

    /// Width of the panel's zone (logical px): the measured one, else a guess by width class.
    fn width(&self) -> f32 {
        self.measure
            .width()
            .unwrap_or(if self.is_compact() { 260.0 } else { 420.0 })
    }

    pub fn is_compact(&self) -> bool {
        self.ctx.width_class == WidthClass::Compact
    }

    /// The arrangement the next frame uses.
    pub fn layout(&self) -> Layout {
        layout_for(self.ctx.width_class, self.width())
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Opens or closes the worktree switcher (the host's demo / tests drive it).
    pub fn set_worktree_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.wt_open != open {
            self.wt_open = open;
            if open {
                self.model.update(cx, |m, cx| m.refresh_worktrees(cx));
            }
            cx.notify();
        }
    }

    pub fn select_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn focus_field(&self, body: bool, window: &mut Window, cx: &App) {
        let field = if body { &self.body } else { &self.subject };
        field.read(cx).focus(window);
    }

    /// The commit message typed so far (subject plus optional body).
    pub fn message(&self, cx: &App) -> String {
        commit_message(self.subject.read(cx).text(), self.body.read(cx).text())
    }

    pub fn set_message(&mut self, subject: &str, body: &str, cx: &mut Context<Self>) {
        self.subject.update(cx, |f, cx| f.set_text(subject, cx));
        self.body.update(cx, |f, cx| f.set_text(body, cx));
    }

    fn toggle(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key);
        }
        cx.notify();
    }

    /// A commit can be started: a subject, something staged and no other operation in flight.
    /// The button and the keyboard (Enter / Ctrl+Enter) share this rule.
    fn can_commit(&self, cx: &App) -> bool {
        let m = self.model.read(cx);
        let staged = m.data().is_some_and(|d| !d.status.staged.is_empty());
        !self.subject.read(cx).is_blank() && staged && !m.gate().is_busy()
    }

    fn begin_commit(&mut self, push: bool, cx: &mut Context<Self>) {
        if !self.can_commit(cx) {
            return;
        }
        let subject = self.subject.read(cx).text().to_string();
        let message = commit_message(&subject, self.body.read(cx).text());
        let op = if push {
            GitOp::CommitAndPush { message }
        } else {
            GitOp::Action(GitAction::Commit { message })
        };
        self.model.update(cx, |m, cx| m.request(op, cx));
    }

    fn create_worktree(&mut self, cx: &mut Context<Self>) {
        let name = self.wt_name.read(cx).text().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.model
            .update(cx, |m, cx| m.request(GitOp::CreateWorktree { name }, cx));
    }

    fn create_checkpoint(&mut self, cx: &mut Context<Self>) {
        let label = self.cp_label.read(cx).text().trim().to_string();
        self.model
            .update(cx, |m, cx| m.request(GitOp::CreateCheckpoint { label }, cx));
    }

    fn op_finished(&mut self, ev: &OpFinished, cx: &mut Context<Self>) {
        if !ev.ok {
            return;
        }
        match &ev.op {
            GitOp::Action(GitAction::Commit { .. }) | GitOp::CommitAndPush { .. } => {
                self.set_message("", "", cx)
            }
            GitOp::CreateWorktree { .. } => {
                self.wt_name.update(cx, |f, cx| f.set_text("", cx));
                self.wt_new = false;
            }
            GitOp::CreateCheckpoint { .. } => {
                self.cp_label.update(cx, |f, cx| f.set_text("", cx));
                self.cp_new = false;
            }
            _ => {}
        }
        cx.notify();
    }

    fn act(&self, op: GitOp) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static + use<> {
        let model = self.model.clone();
        move |_, _, cx| {
            model.update(cx, |m, cx| m.request(op.clone(), cx));
        }
    }

    /// The tone box around a bare field: `surface_3` on the card, accent border while focused.
    /// `area` boxes grow with their lines instead of being one 32 px row.
    fn input_box(
        &self,
        field: &Entity<TextField>,
        area: bool,
        window: &Window,
        cx: &App,
    ) -> gpui::Div {
        let c = self.ctx.theme.colors;
        let focused = field.read(cx).is_focused(window);
        div()
            .w_full()
            .px(px(10.0))
            .flex()
            .rounded(px(Radius::PILL))
            .bg(c.surface_3)
            .border_1()
            .border_color(if focused { c.accent } else { c.surface_3 })
            .when(area, |d| d.py(px(7.0)))
            .when(!area, |d| d.h(px(32.0)).items_center())
            .child(field.clone())
    }
}

/// Registers the key bindings of the text fields (`ui_kit::init`, idempotent). Call it at
/// startup, before the first panel.
pub fn init(cx: &mut App) {
    ui_kit::init(cx);
}

// ---------------------------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------------------------

impl GitPanel {
    fn header(
        &mut self,
        data: Option<&GitData>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let Some(data) = data else {
            return div().h(px(28.0)).into_any_element();
        };
        let st = &data.status;
        let branch = match (&st.branch, st.detached) {
            (Some(b), _) => truncate_middle(b, if compact { 22 } else { 36 }),
            (None, true) => format!(
                "HEAD separado {}",
                st.head_oid.as_deref().map_or("", |h| &h[..h.len().min(7)])
            ),
            (None, false) => "sin commits".to_string(),
        };
        let dirty = st.is_dirty() || !st.untracked.is_empty();
        let mut pill = div()
            .h(px(28.0))
            .min_w_0()
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(Radius::PILL))
            .bg(c.surface_2)
            .child(icon(Icon::GitBranch, 16.0, c.muted))
            .child(
                div()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_size(px(theme.typography.ui_size_md))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(branch),
            );
        if let (Some(up), false) = (&st.upstream, compact) {
            pill = pill.child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.muted)
                    .child(truncate_middle(up, 22)),
            );
        }
        if st.ahead > 0 || st.behind > 0 {
            let mut counts = String::new();
            if st.ahead > 0 {
                counts.push_str(&format!("↑{}", st.ahead));
            }
            if st.behind > 0 {
                if !counts.is_empty() {
                    counts.push(' ');
                }
                counts.push_str(&format!("↓{}", st.behind));
            }
            pill = pill.child(
                div()
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(counts),
            );
        }
        if dirty {
            pill = pill.child(
                div()
                    .id("git-dirty")
                    .size(px(7.0))
                    .flex_none()
                    .rounded_full()
                    .bg(c.accent)
                    .tooltip(Tooltip::text(&theme, "Hay cambios sin confirmar")),
            );
        }
        let this = cx.entity();
        let this_branches = this.clone();
        let this_repos = this.clone();
        let in_tabs = self.layout() == Layout::Tabs;
        let wt_name = data
            .worktree_at(
                self.model
                    .read(cx)
                    .root()
                    .unwrap_or(std::path::Path::new("")),
            )
            .map(|w| worktree_label(w).0)
            .unwrap_or_else(|| "worktree".to_string());
        let trigger = Pill::new("git-wt-trigger", &theme)
            .icon(Icon::Folder)
            .when(!compact, |p| p.label(truncate_middle(&wt_name, 22)))
            .active(self.wt_open)
            .tooltip(format!("Worktree: {wt_name}"))
            .child(icon(Icon::ChevronDown, 16.0, c.muted))
            .on_click({
                let this = this.clone();
                let model = self.model.clone();
                move |_, _, cx| {
                    this.update(cx, |p, cx| {
                        p.wt_open = !p.wt_open;
                        if p.wt_open {
                            model.update(cx, |m, cx| m.refresh_worktrees(cx));
                        }
                        cx.notify();
                    });
                }
            });
        let repo_switcher = self.repo_switcher(cx);
        let menu = self.worktree_menu(data, window, cx);
        let popover = Popover::new("git-wt-pop", &theme)
            .open(self.wt_open)
            .placement(Placement::BottomEnd)
            .width(if compact { 260.0 } else { 310.0 })
            .on_dismiss({
                move |_, cx| {
                    this.update(cx, |p, cx| {
                        p.wt_open = false;
                        cx.notify();
                    });
                }
            })
            .trigger(trigger)
            .child(menu);

        let busy = self.model.read(cx).gate().is_busy();
        let upstream = st.upstream.is_some();
        let pull_label = if st.behind > 0 {
            format!("Pull ↓{}", st.behind)
        } else {
            "Pull".to_string()
        };
        let (push_label, push_op) = match (&st.branch, upstream) {
            (Some(b), false) => (
                "Publicar".to_string(),
                GitOp::PublishBranch { branch: b.clone() },
            ),
            (_, _) if st.ahead > 0 => (
                format!("Push ↑{}", st.ahead),
                GitOp::Action(GitAction::Push),
            ),
            _ => ("Push".to_string(), GitOp::Action(GitAction::Push)),
        };
        let sync = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0))
            .child(
                Button::tonal("git-fetch", &theme, "Fetch")
                    .disabled(busy)
                    .on_click(self.act(GitOp::Action(GitAction::Fetch))),
            )
            .child(
                Button::tonal("git-pull", &theme, pull_label)
                    .disabled(busy)
                    .on_click(self.act(GitOp::Action(GitAction::Pull))),
            )
            .child(
                Button::tonal("git-push", &theme, push_label)
                    .disabled(busy)
                    .on_click(self.act(push_op)),
            )
            .when(!in_tabs, |d| {
                let this = this_branches;
                d.child(
                    Button::tonal("git-branches", &theme, "Ramas")
                        .icon(Icon::GitBranch)
                        .tooltip("Explorar ramas y compararlas")
                        .on_click(move |_, _, cx| {
                            this.update(cx, |p, cx| p.open_explorer(Tab::Branches, cx))
                        }),
                )
            })
            .when(!in_tabs, |d| {
                let this = this_repos;
                d.child(
                    Button::tonal("git-repos", &theme, "Repos")
                        .icon(Icon::Folder)
                        .tooltip("Repositorios de los proyectos y de las carpetas configuradas")
                        .on_click(move |_, _, cx| {
                            this.update(cx, |p, cx| p.open_explorer(Tab::Repos, cx))
                        }),
                )
            })
            .when_some(self.pr_header_pill(cx), |d, pill| d.child(pill));

        let mut col = div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(div().min_w_0().flex_shrink().child(pill))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .when_some(repo_switcher, |d, s| d.child(s))
                            .child(popover),
                    ),
            )
            .child(sync);
        let gate = self.model.read(cx).gate().clone();
        if let Some(card) = gate_card(&theme, &gate, Slot::Header, &self.model) {
            col = col.child(card);
        }
        if let Some(e) = self.model.read(cx).quiet_error() {
            col = col.child(quiet_error_card(&theme, e, &self.model));
        }
        if let Some(pending) = self.model.read(cx).gitignore_confirm().cloned() {
            col = col.child(gitignore_card(&theme, &pending, &self.model));
        }
        col.into_any_element()
    }

    fn worktree_menu(
        &mut self,
        data: &GitData,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let current = self.model.read(cx).root().map(std::path::Path::to_path_buf);
        let this = cx.entity();
        let wt_scroll = self.scroll_handle("git-wt-scroll");
        let mut list = ScrollArea::new("git-wt-scroll", &theme)
            .track_scroll(wt_scroll)
            .w_full()
            .max_h(px(380.0))
            .flex()
            .flex_col()
            .gap(px(2.0));
        for w in data.worktrees.iter() {
            let is_current = current.as_deref().is_some_and(|r| same_path(r, &w.path));
            list = list.child(self.worktree_row(w, is_current, &this));
        }
        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .font_family(theme.typography.ui_family)
            .child(list);
        let toggle = {
            let this = this.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                this.update(cx, |p, cx| {
                    p.wt_new = !p.wt_new;
                    cx.notify();
                });
            }
        };
        col = col.child(
            div().pt(px(6.0)).child(
                GhostButton::new("git-wt-new", &theme, "Nuevo worktree…")
                    .icon(Icon::Plus)
                    .on_click(toggle),
            ),
        );
        if self.wt_new {
            let name = self.wt_name.read(cx).text().to_string();
            let problem = if name.trim().is_empty() {
                None
            } else {
                git_svc::validate_worktree_name(name.trim())
                    .err()
                    .map(|e| e.to_string())
            };
            let ready = !name.trim().is_empty() && problem.is_none();
            let model = self.model.clone();
            let this2 = this;
            col = col
                .child(self.input_box(&self.wt_name, false, window, cx))
                .when_some(problem, |d, p| {
                    d.child(
                        div()
                            .px(px(4.0))
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.error)
                            .child(p),
                    )
                })
                .child(
                    div().pt(px(4.0)).flex().flex_row().gap(px(6.0)).child(
                        Button::tonal("git-wt-create", &theme, "Crear")
                            .disabled(!ready)
                            .tooltip(
                                "Crea la rama selachi/<nombre> y su carpeta junto al repositorio",
                            )
                            .on_click(move |_, _, cx| {
                                let name =
                                    this2.read(cx).wt_name.read(cx).text().trim().to_string();
                                model.update(cx, |m, cx| {
                                    m.request(GitOp::CreateWorktree { name }, cx)
                                });
                            }),
                    ),
                );
        }
        col.into_any_element()
    }

    fn worktree_row(&self, w: &Worktree, is_current: bool, this: &Entity<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let (name, branch) = worktree_label(w);
        let path = w.path.clone();
        // Rows are keyed by the worktree's path: a list that grows or reorders keeps each row's state.
        let key = path.display().to_string();
        let model = self.model.clone();
        let pick = {
            let (model, this, path) = (model.clone(), this.clone(), path.clone());
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if is_current {
                    return;
                }
                this.update(cx, |p, cx| {
                    p.wt_open = false;
                    cx.notify();
                });
                model.update(cx, |m, cx| m.switch_worktree(path.clone(), cx));
            }
        };
        let dirty = w.dirty == Some(true);
        let main = div()
            .id(SharedString::from(format!("git-wt-{key}")))
            .block_mouse_except_scroll()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .when(!is_current, |d| d.cursor_pointer())
            .child(
                div()
                    .size(px(7.0))
                    .flex_none()
                    .rounded_full()
                    .when(dirty, |d| d.bg(c.accent)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_md))
                            .text_color(c.text)
                            .child(truncate_middle(&name, 26)),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(truncate_middle(&branch, 30)),
                    ),
            )
            .when(is_current, |d| d.child(tag(&theme, "actual")))
            .on_click(pick);
        let (m_edit, m_rm) = (model.clone(), model);
        let (p_edit, p_rm) = (path.clone(), path);
        let removable = !w.is_main && !is_current;
        let force = dirty;
        div()
            .w_full()
            .h(px(40.0))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .rounded(px(Radius::CONTROL))
            .when(is_current, |d| d.bg(c.surface_3))
            .when(!is_current, |d| d.hover(move |s| s.bg(c.surface_2)))
            .child(main)
            .child(
                GhostButton::new(
                    SharedString::from(format!("git-wt-edit-{key}")),
                    &theme,
                    "Editor",
                )
                .tooltip("Abrir en el editor")
                .on_click(move |_, _, cx| {
                    m_edit.update(cx, |m, cx| m.open_in_editor(&p_edit, cx));
                }),
            )
            .when(removable, |d| {
                d.child(mini_button(
                    format!("git-wt-rm-{key}"),
                    &theme,
                    "×",
                    "Eliminar worktree…",
                    move |_, _, cx| {
                        let op = GitOp::RemoveWorktree {
                            path: p_rm.clone(),
                            force,
                        };
                        m_rm.update(cx, |m, cx| m.request(op, cx));
                    },
                ))
            })
            .into_any_element()
    }

    /// The four change groups with their file rows and open diff.
    fn changes_block(&mut self, data: &GitData, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let compact = self.is_compact();
        let col_width = if self.layout() == Layout::Columns {
            self.width() * 0.5
        } else {
            self.width()
        };
        let budget = path_budget(col_width, compact);
        let sections = build_sections(&data.status, &data.counts);
        let mut out: Vec<AnyElement> = Vec::new();
        if sections.is_empty() {
            out.push(empty_state(
                &theme,
                "Sin cambios",
                "El árbol de trabajo está limpio.",
            ));
            return out;
        }
        let unborn = data.unborn();
        let (diff, gate_busy) = {
            let m = self.model.read(cx);
            (m.diff().cloned(), m.gate().is_busy())
        };
        let _ = gate_busy;
        let stage_all_at = sections
            .iter()
            .find(|(s, _)| matches!(s, Section::Changes | Section::Untracked))
            .map(|(s, _)| *s);
        for (section, rows) in &sections {
            let key = section_key(*section);
            let collapsed = self.collapsed.contains(key);
            let action: Option<(&'static str, crate::widgets::OnClick)> = match section {
                Section::Staged => Some((
                    "Quitar todo",
                    Box::new(self.act(GitOp::UnstageAll { unborn })),
                )),
                s if Some(*s) == stage_all_at => {
                    Some(("Preparar todo", Box::new(self.act(GitOp::StageAll))))
                }
                _ => None,
            };
            out.push(
                section_header(
                    key,
                    &theme,
                    section.title(),
                    Some(rows.len()),
                    collapsed,
                    cx.listener(move |this, _, _, cx| this.toggle(key, cx)),
                    action,
                )
                .into_any_element(),
            );
            if collapsed {
                continue;
            }
            let all = self.show_all.contains(section);
            let limit = if all {
                rows.len()
            } else {
                rows.len().min(SECTION_LIMIT)
            };
            for row in rows.iter().take(limit) {
                // Keyed by path: a row keeps its hover / focus when the list around it changes.
                let path_key = row.path.display().to_string();
                let conflict = row.section == Section::Conflicts;
                let target = working_target(row);
                let selected = !conflict && diff.as_ref().is_some_and(|d| d.target == target);
                let action = if conflict {
                    None
                } else {
                    let (btn, op) = if row.section == Section::Staged {
                        (
                            "−",
                            GitOp::Unstage {
                                path: row.path.clone(),
                                unborn,
                            },
                        )
                    } else {
                        ("+", GitOp::Stage(row.path.clone()))
                    };
                    let tip = if row.section == Section::Staged {
                        "Quitar de staged"
                    } else {
                        "Preparar (stage)"
                    };
                    Some(
                        mini_button(
                            format!("{key}-act-{path_key}"),
                            &theme,
                            btn,
                            tip,
                            self.act(op),
                        )
                        .into_any_element(),
                    )
                };
                let model = self.model.clone();
                let t = target.clone();
                let p = row.path.clone();
                let rowmenu = self.row_menus.get(format!("file-{key}-{path_key}"));
                let mut menu_items = self.file_menu_items(row, &target, conflict, unborn, cx);
                menu_items.push(MenuItem::separator());
                menu_items.extend(self.gitignore_items(&row.path, cx));
                let action: Option<AnyElement> = Some(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .children(action)
                        .child(crate::widgets::hover_only(
                            rowmenu.more_button(format!("{key}-{path_key}"), &theme),
                            "git-file-row",
                        ))
                        .into_any_element(),
                );
                let ctx_id = SharedString::from(format!("git-ctx-{key}-{path_key}"));
                let row_el = file_row(
                    &theme,
                    SharedString::from(format!("{key}-row-{path_key}")),
                    row,
                    selected,
                    compact,
                    budget,
                    move |_, _, cx| {
                        if conflict {
                            model.update(cx, |m, cx| m.open_conflict(p.clone(), cx));
                        } else {
                            model.update(cx, |m, cx| m.toggle_diff(t.clone(), cx));
                        }
                    },
                    action,
                );
                out.push(
                    ContextMenu::new(ctx_id, &theme)
                        .handle(rowmenu.handle())
                        .fill(true)
                        .items(menu_items)
                        .target(row_el)
                        .into_any_element(),
                );
                if selected && let Some(slot) = &diff {
                    out.push(diff_card(&theme, slot, compact, &self.model));
                }
            }
            if rows.len() > limit {
                let sec = *section;
                out.push(
                    div()
                        .pl(px(6.0))
                        .flex_none()
                        .child(
                            GhostButton::new(
                                SharedString::from(format!("{key}-all")),
                                &theme,
                                format!("Mostrar los {} archivos", rows.len()),
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.show_all.insert(sec);
                                    cx.notify();
                                },
                            )),
                        )
                        .into_any_element(),
                );
            }
        }
        out
    }

    fn commit_block(
        &mut self,
        data: &GitData,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let staged = data.status.staged.len();
        let subject = self.subject.read(cx).text().trim().to_string();
        let can = self.can_commit(cx);
        let gate = self.model.read(cx).gate().clone();
        // The optional description appears as soon as there is a subject (or already has text).
        let show_body = !subject.is_empty() || !self.body.read(cx).text().is_empty();
        let mut card = div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_2)
            .child(self.input_box(&self.subject, false, window, cx))
            .when(show_body, |d| {
                d.child(self.input_box(&self.body, true, window, cx))
            });
        if let Some(review) = gate_card(&theme, &gate, Slot::Commit, &self.model) {
            card = card.child(review);
        }
        let card_active = matches!(
            &gate,
            Gate::Preflighting { op, .. } | Gate::Confirm { op, .. } | Gate::Running { op } if op.slot() == Slot::Commit
        );
        let hint = if staged == 0 && total_changes(&data.status) > 0 {
            Some("Nada en staged: usa + en un archivo o «Preparar todo»".to_string())
        } else if staged > 0 {
            Some(format!(
                "{} en staged",
                plural(staged, "archivo", "archivos")
            ))
        } else {
            None
        };
        let commit = Button::action("git-commit", &theme, "Commit")
            .icon(Icon::Check)
            .size(ActionSize::Md)
            .disabled(!can)
            .tooltip(if staged == 0 {
                "Prepara archivos primero"
            } else {
                "Revisa y confirma el commit"
            })
            .on_click(cx.listener(|this, _, _, cx| this.begin_commit(false, cx)));
        let push = Button::tonal(
            "git-commit-push",
            &theme,
            if self.is_compact() {
                "+ Push"
            } else {
                "Commit y push"
            },
        )
        .tooltip("Commit y push")
        .disabled(!can)
        .on_click(cx.listener(|this, _, _, cx| this.begin_commit(true, cx)));
        if card_active {
            return card.into_any_element();
        }
        let draft = self.draft_button("git-commit-draft", DraftKind::Commit, staged > 0, cx);
        card = card
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(commit)
                    .child(push),
            )
            .child(div().flex().flex_row().child(draft))
            .when_some(hint, |d, h| {
                d.child(
                    div()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(h),
                )
            });
        card.into_any_element()
    }

    fn history_block(
        &mut self,
        data: &GitData,
        fill: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let mut out: Vec<AnyElement> = Vec::new();
        let key = "history";
        let collapsed = self.collapsed.contains(key) && !fill;
        if !fill {
            out.push(
                section_header(
                    key,
                    &theme,
                    "Historial",
                    Some(data.commits.len()),
                    collapsed,
                    cx.listener(move |this, _, _, cx| this.toggle(key, cx)),
                    Some((
                        "Ver todo",
                        Box::new(
                            cx.listener(|this, _, _, cx| this.open_explorer(Tab::History, cx)),
                        ),
                    )),
                )
                .into_any_element(),
            );
        }
        if collapsed {
            return out;
        }
        if data.commits.is_empty() {
            out.push(empty_state(
                &theme,
                "Sin commits",
                "Aún no hay historial en esta rama.",
            ));
            return out;
        }
        let commits = data.commits.clone();
        let now = unix_secs(SystemTime::now());
        let budget = (((self.width() - 90.0) / 6.6) as usize).clamp(14, 90);
        let t = theme;
        // A click opens the history browser on that commit (its files and diffs).
        let (panel, model) = (cx.entity(), self.model.clone());
        let list = VirtualList::new(
            "git-history",
            commits.len(),
            ListRow::HEIGHT,
            move |range, _, _| {
                range
                    .filter_map(|i| commits.get(i).map(|cm| (i, cm)))
                    .map(|(i, cm)| {
                        let sub =
                            format!("{} · {}", cm.short_hash, truncate_middle(&cm.author, 18));
                        let (panel, model, hash) = (panel.clone(), model.clone(), cm.hash.clone());
                        div()
                            .id(SharedString::from(format!("commit-{}", cm.short_hash)))
                            .debug_selector(move || format!("git-history-row-{i}"))
                            .cursor_pointer()
                            .child(
                                ListRow::new(
                                    SharedString::from(format!("commit-row-{}", cm.short_hash)),
                                    &t,
                                )
                                .title(truncate_end(&cm.subject, budget))
                                .subtitle(sub)
                                .meta(relative_time(cm.timestamp, now))
                                // The row takes the click itself: it occludes its parent.
                                .on_click(move |_, _, cx| {
                                    panel.update(cx, |p, cx| p.open_explorer(Tab::History, cx));
                                    model.update(cx, |m, cx| m.select_commit(&hash, cx));
                                }),
                            )
                            .tooltip(Tooltip::text(&t, format!("{}\n{}", cm.hash, cm.subject)))
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .w_full();
        let _ = (c, compact);
        let list = if fill {
            list.flex_1().min_h(px(120.0))
        } else {
            list.flex_none().h(px(
                data.commits.len().min(HISTORY_ROWS) as f32 * ListRow::HEIGHT
            ))
        };
        out.push(list.into_any_element());
        out
    }

    fn checkpoints_block(
        &mut self,
        data: &GitData,
        with_header: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let mut out: Vec<AnyElement> = Vec::new();
        let key = "checkpoints";
        let collapsed = self.collapsed.contains(key) && with_header;
        let create = GhostButton::new("git-cp-new", &theme, "Crear checkpoint")
            .tooltip("Guarda el estado actual para poder volver")
            .on_click(cx.listener(|this, _, _, cx| {
                this.cp_new = !this.cp_new;
                cx.notify();
            }));
        if with_header {
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(div().flex_1().min_w_0().child(section_header(
                        key,
                        &theme,
                        "Checkpoints",
                        Some(data.checkpoints.len()),
                        collapsed,
                        cx.listener(move |this, _, _, cx| this.toggle(key, cx)),
                        None,
                    )))
                    .child(create)
                    .into_any_element(),
            );
        } else {
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(create)
                    .into_any_element(),
            );
        }
        if collapsed {
            return out;
        }
        if self.cp_new {
            let model = self.model.clone();
            let this = cx.entity();
            out.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().min_w_0().child(self.input_box(
                        &self.cp_label,
                        false,
                        window,
                        cx,
                    )))
                    .child(Button::tonal("git-cp-create", &theme, "Crear").on_click(
                        move |_, _, cx| {
                            let label = this.read(cx).cp_label.read(cx).text().trim().to_string();
                            model.update(cx, |m, cx| {
                                m.request(GitOp::CreateCheckpoint { label }, cx)
                            });
                        },
                    ))
                    .into_any_element(),
            );
        }
        let gate = self.model.read(cx).gate().clone();
        if let Some(card) = gate_card(&theme, &gate, Slot::Checkpoints, &self.model) {
            out.push(card);
        }
        if data.checkpoints.is_empty() {
            out.push(empty_state(
                &theme,
                "Sin checkpoints",
                "Crea uno antes de dejar trabajar a un agente.",
            ));
            return out;
        }
        let now = unix_secs(SystemTime::now());
        let (view, diff) = {
            let m = self.model.read(cx);
            (m.checkpoint_view().cloned(), m.diff().cloned())
        };
        let busy = self.model.read(cx).gate().is_busy();
        for cp in data.checkpoints.iter() {
            let open = view.as_ref().is_some_and(|v| v.id == cp.id);
            let (m_view, m_restore) = (self.model.clone(), self.model.clone());
            let (id_view, id_restore) = (cp.id.clone(), cp.id.clone());
            let label = truncate_middle(&cp.label, if compact { 24 } else { 40 });
            let mut card = div()
                .w_full()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(8.0))
                .rounded(px(Radius::PILL))
                .bg(c.surface_2)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(theme.typography.ui_size_md))
                                .text_color(c.text)
                                .child(label),
                        )
                        .when(cp.auto, |d| d.child(tag(&theme, "auto")))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(theme.typography.ui_size_xs))
                                .text_color(c.muted)
                                .child(relative_time(unix_secs(cp.created), now)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(2.0))
                        .child(
                            GhostButton::new(
                                SharedString::from(format!("cp-view-{}", cp.id)),
                                &theme,
                                match (open, compact) {
                                    (true, _) => "Ocultar cambios",
                                    (false, true) => "Ver cambios",
                                    (false, false) => "Ver cambios desde aquí",
                                },
                            )
                            .on_click(move |_, _, cx| {
                                m_view.update(cx, |m, cx| {
                                    m.toggle_checkpoint_view(id_view.clone(), cx)
                                })
                            }),
                        )
                        .child(
                            GhostButton::new(
                                SharedString::from(format!("cp-restore-{}", cp.id)),
                                &theme,
                                "Restaurar…",
                            )
                            .on_click(move |_, _, cx| {
                                if !busy {
                                    let op = GitOp::RestoreCheckpoint {
                                        id: id_restore.clone(),
                                    };
                                    m_restore.update(cx, |m, cx| m.request(op, cx));
                                }
                            }),
                        ),
                );
            if open && let Some(v) = &view {
                card = card.children(self.checkpoint_files(&v.id, &v.state, diff.as_ref(), cx));
            }
            out.push(card.into_any_element());
        }
        out
    }

    fn checkpoint_files(
        &self,
        id: &str,
        state: &CheckpointFiles,
        diff: Option<&crate::model::DiffSlot>,
        _cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.is_compact();
        let note = |t: String| {
            div()
                .px(px(6.0))
                .py(px(4.0))
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(c.muted)
                .child(t)
                .into_any_element()
        };
        let files = match state {
            CheckpointFiles::Loading => return vec![note("Comparando…".into())],
            CheckpointFiles::Failed(e) => return vec![note(format!("No se pudo comparar: {e}"))],
            CheckpointFiles::Ready(f) if f.is_empty() => {
                return vec![note("Sin cambios desde este checkpoint".into())];
            }
            CheckpointFiles::Ready(f) => f,
        };
        let budget = path_budget(self.width() - 16.0, true);
        let mut out = Vec::new();
        for f in files {
            let letter = match f.kind {
                DeltaKind::Added => 'A',
                DeltaKind::Modified => 'M',
                DeltaKind::Deleted => 'D',
                DeltaKind::TypeChanged => 'T',
            };
            let row = FileRow {
                section: Section::Changes,
                path: f.path.clone(),
                text: crate::fmt::slashes(&f.path),
                letter,
                orig: None,
                counts: None,
                counted: false,
            };
            let target = DiffTarget::Checkpoint {
                id: id.to_string(),
                path: f.path.clone(),
            };
            let selected = diff.is_some_and(|d| d.target == target);
            let model = self.model.clone();
            let t = target.clone();
            out.push(
                file_row(
                    &theme,
                    SharedString::from(format!("cpf-{id}-{}", f.path.display())),
                    &row,
                    selected,
                    compact,
                    budget,
                    move |_, _, cx| model.update(cx, |m, cx| m.toggle_diff(t.clone(), cx)),
                    None,
                )
                .into_any_element(),
            );
            if selected && let Some(slot) = diff {
                out.push(diff_card(&theme, slot, compact, &self.model));
            }
        }
        out
    }

    /// The scroll state of the list with `id`, creating it the first time.
    fn scroll_handle(&mut self, id: &'static str) -> ScrollHandle {
        self.scrolls.entry(id).or_default().clone()
    }

    #[cfg(test)]
    pub(crate) fn test_scroll(&self, id: &str) -> Option<ScrollHandle> {
        self.scrolls.get(id).cloned()
    }

    #[cfg(test)]
    pub(crate) fn test_list_scroll(&self, id: &str) -> Option<UniformListScrollHandle> {
        match id {
            "history" => Some(self.history_scroll.clone()),
            "branches" => Some(self.branches_scroll.clone()),
            "repos" => Some(self.repos_scroll.clone()),
            _ => None,
        }
    }

    /// Rows of "Añadir a .gitignore ▸" for a file (or a folder) of this repository. The folder
    /// entry targets the folder itself, or the parent of a file, and is disabled at the root.
    fn gitignore_items(&self, path: &Path, cx: &App) -> Vec<MenuItem> {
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

    fn scroll(&mut self, id: &'static str, children: Vec<AnyElement>) -> AnyElement {
        let handle = self.scroll_handle(id);
        let theme = self.ctx.theme;
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(
                ScrollArea::new(id, &theme)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .track_scroll(handle)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .pb(px(8.0))
                    .children(children),
            )
            .into_any_element()
    }

    fn spaced(&self, blocks: Vec<Vec<AnyElement>>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        for (i, b) in blocks.into_iter().filter(|b| !b.is_empty()).enumerate() {
            if i > 0 {
                out.push(div().h(px(10.0)).flex_none().into_any_element());
            }
            out.extend(b);
        }
        out
    }

    fn body(&mut self, data: &GitData, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        if self.model.read(cx).conflict().is_some() {
            return self.conflict_view(window, cx);
        }
        if let (Some(tab), false) = (self.full, self.layout() == Layout::Tabs) {
            return self.explorer_full(tab, data, window, cx);
        }
        match self.layout() {
            Layout::Tabs => {
                let pr_on = self.pr_available(cx);
                let tab = if self.tab == Tab::Pr && !pr_on {
                    Tab::Changes
                } else {
                    self.tab
                };
                let this = cx.entity();
                let shown: Vec<Tab> = Tab::ALL
                    .into_iter()
                    .filter(|t| *t != Tab::Pr || pr_on)
                    .collect();
                let selected = shown.iter().position(|t| *t == tab).unwrap_or(0);
                let tabs = Tabs::new(
                    "git-tabs",
                    &theme,
                    shown.iter().map(|t| TabItem::new(t.label())),
                )
                .compact(true)
                .selected(selected)
                .on_change(move |ix, _, cx| {
                    if let Some(&t) = shown.get(ix) {
                        this.update(cx, |p, cx| p.select_tab(t, cx));
                    }
                });
                let content = match tab {
                    Tab::Changes => {
                        let rows = self.changes_block(data, cx);
                        let commit = self.commit_block(data, window, cx);
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(self.scroll("git-scroll-changes", rows))
                            .child(commit)
                            .into_any_element()
                    }
                    Tab::Pr => {
                        let rows = self.pr_block(false, window, cx);
                        self.scroll("git-scroll-pr", rows)
                    }
                    Tab::History => self.history_view(window, cx),
                    Tab::Branches => self.branches_view(data, window, cx),
                    Tab::Repos => self.repos_view(cx),
                    Tab::Checkpoints => {
                        let rows = self.checkpoints_block(data, false, window, cx);
                        self.scroll("git-scroll-cp", rows)
                    }
                };
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(div().flex_none().child(tabs))
                    .child(content)
                    .into_any_element()
            }
            Layout::Stacked => {
                let blocks = vec![
                    self.changes_block(data, cx),
                    self.pr_block(true, window, cx),
                    self.history_block(data, false, cx),
                    self.checkpoints_block(data, true, window, cx),
                ];
                let commit = self.commit_block(data, window, cx);
                let rows = self.spaced(blocks);
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(self.scroll("git-scroll", rows))
                    .child(commit)
                    .into_any_element()
            }
            Layout::Columns => {
                let left_rows = self.changes_block(data, cx);
                let commit = self.commit_block(data, window, cx);
                let right_blocks = vec![
                    self.pr_block(true, window, cx),
                    self.history_block(data, false, cx),
                    self.checkpoints_block(data, true, window, cx),
                ];
                let right_rows = self.spaced(right_blocks);
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(self.scroll("git-scroll-left", left_rows))
                            .child(commit),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(self.scroll("git-scroll-right", right_rows)),
                    )
                    .into_any_element()
            }
        }
    }
}

/// The "Añadir a .gitignore ▸" rows for `path` (a file or a folder of `root`). Public so the demo
/// (and a host that offers the same action elsewhere) can render exactly the panel's menu.
pub fn gitignore_menu_items(
    model: &Entity<GitModel>,
    root: Option<&Path>,
    path: &Path,
) -> Vec<MenuItem> {
    let folder = if path.is_dir() {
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

fn section_key(s: Section) -> &'static str {
    match s {
        Section::Conflicts => "conflicts",
        Section::Staged => "staged",
        Section::Changes => "changes",
        Section::Untracked => "untracked",
    }
}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A painted panel is a visible panel: (re)starts the watcher and takes a fresh read.
        self.model.update(cx, |m, cx| m.touch(cx));

        let theme = self.ctx.theme;
        let c = theme.colors;
        let pad = if self.is_compact() { 12.0 } else { 16.0 };
        let (load, data) = {
            let m = self.model.read(cx);
            (m.load_state().clone(), m.data().cloned())
        };

        let content: AnyElement = match (&load, &data) {
            (Load::NoRoot, _) => empty_state(
                &theme,
                "Sin carpeta",
                "Abre una terminal dentro de un repositorio.",
            ),
            (Load::NotARepo, _) => self.repo_picker(cx).unwrap_or_else(|| {
                empty_state(
                    &theme,
                    "No es un repositorio git",
                    "Esta carpeta no está bajo control de versiones.",
                )
            }),
            (Load::Failed(e), None) => empty_state(&theme, "No se pudo leer git", e),
            (_, None) => empty_state(&theme, "Leyendo repositorio…", ""),
            (_, Some(d)) => {
                let d = d.clone();
                let header = self.header(Some(&d), window, cx);
                let body = self.body(&d, window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(header)
                    .child(body)
                    .into_any_element()
            }
        };

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .pt(px(pad))
            .px(px(pad))
            .pb(px(pad - 4.0))
            .font_family(theme.typography.ui_family)
            .text_color(c.text)
            .child(self.measure.probe())
            .child(content)
    }
}
