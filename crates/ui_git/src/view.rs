//! The git panel: header (branch, worktrees, sync), Changes with inline diff, commit box,
//! history and checkpoints. It adapts to [`WidthClass`] and the measured width, never to its zone:
//!
//! * `Compact` (< 320 px): one column with tabs (Cambios | Historial | Checkpoints).
//! * `Regular`: one scrolling column with every section; the commit box stays pinned below it.
//! * Regular and at least [`WIDE_FROM_PX`] wide: two columns (changes + commit | history +
//!   checkpoints).

use std::collections::{HashMap, HashSet};

use git_svc::{DraftKind, GitAction};
use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClickEvent, Context, Entity, Render, ScrollHandle,
    SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::{Radius, Theme};
use ui_kit::{
    ContextMenuHandle, EnterMode, MeasuredWidth, ScrollArea, TabItem, Tabs, TextField,
    TextFieldEvent, UniformListScrollHandle, WireFill, WireRect, Wireframe,
};

use crate::cmd::{GitOp, commit_message};
use crate::data::GitData;
use crate::model::{DraftReady, GitModel, Load, OpFinished};
use crate::sections::{FileRow, Section};
use crate::widgets::empty_state;

mod blocks;
mod conflicts;
mod explorer;
mod files;
mod header;
mod project;
mod repos;
pub use explorer::SPLIT_FROM_PX;
pub use files::gitignore_menu_items;
mod comments;
mod pr_view;
pub use pr_view::pr_pill;
mod stash;

/// Panel id stored in `layout.right_panel`.
pub const PANEL_ID: &str = "git";

/// Measured width from which the Regular layout uses two columns.
pub const WIDE_FROM_PX: f32 = 760.0;
/// Sections up to this many rows are painted inline; longer ones become a virtual list.
const INLINE_ROWS: usize = 20;
/// Rows a longer section shows before its virtual list scrolls.
const LIST_ROWS: usize = 14;
/// Height of a file row (`widgets::file_row`).
const FILE_ROW_H: f32 = 28.0;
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
    /// "Stash" section: the message field, its form and the "incluir sin seguimiento" toggle.
    stash_msg: Entity<TextField>,
    stash_new: bool,
    stash_untracked: bool,
    /// "Mostrar todos" of the PR review comments.
    comments_all: bool,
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
    /// The one right-click / "..." menu of the Changes rows, and the row it is open on.
    file_menu: ContextMenuHandle,
    menu_row: Option<FileRow>,
    wt_open: bool,
    /// The header's repository switcher is open.
    repo_open: bool,
    /// The agent / model picker next to the commit sparkle is open.
    draft_menu_open: bool,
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

        let stash_msg = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("mensaje (opcional)")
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
        subs.push(
            cx.subscribe(&cmp_a, |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => {
                    if let Some(p) = this.cmp_pick.as_mut() {
                        p.side_a = true;
                    }
                    cx.notify();
                }
                TextFieldEvent::Submit => this.run_compare_pick(cx),
                _ => {}
            }),
        );
        subs.push(
            cx.subscribe(&cmp_b, |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => {
                    if let Some(p) = this.cmp_pick.as_mut() {
                        p.side_a = false;
                    }
                    cx.notify();
                }
                TextFieldEvent::Submit => this.run_compare_pick(cx),
                _ => {}
            }),
        );
        for field in [&pr_title, &pr_body] {
            subs.push(cx.subscribe(field, |_, _, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }));
        }
        subs.push(
            cx.subscribe(&stash_msg, |this, _, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => cx.notify(),
                TextFieldEvent::Submit => this.submit_stash(cx),
                TextFieldEvent::Cancel => {
                    this.stash_new = false;
                    cx.notify();
                }
                _ => {}
            }),
        );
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
            stash_msg,
            stash_new: false,
            stash_untracked: false,
            comments_all: false,
            // The stash list is read only when the section is first opened.
            collapsed: HashSet::from(["stash"]),
            file_menu: ContextMenuHandle::new(),
            menu_row: None,
            wt_open: false,
            repo_open: false,
            draft_menu_open: false,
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
                &self.stash_msg,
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

    /// Puts a generated message in the commit box keeping Ctrl+Z: a field that already has text is
    /// replaced as an edit (undoable), an empty one is just filled.
    pub(crate) fn replace_message(&mut self, subject: &str, body: &str, cx: &mut Context<Self>) {
        for (field, text) in [(&self.subject, subject), (&self.body, body)] {
            field.update(cx, |f, cx| {
                if f.text() == text {
                } else if f.is_empty() {
                    f.set_text(text, cx);
                } else {
                    f.replace_range(0..f.text().len(), text, cx);
                }
            });
        }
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
        self.input_box_with(field, area, None, window, cx)
    }

    /// [`Self::input_box`] with an element inside the right end of the box (the "generate
    /// message" button of the commit subject).
    fn input_box_with(
        &self,
        field: &Entity<TextField>,
        area: bool,
        trailing: Option<gpui::AnyElement>,
        window: &Window,
        cx: &App,
    ) -> gpui::Div {
        let c = self.ctx.theme.colors;
        let focused = field.read(cx).is_focused(window);
        let boxed = div()
            .w_full()
            .px(px(10.0))
            .flex()
            .rounded(px(Radius::PILL))
            .bg(c.surface_3)
            .border_1()
            .border_color(if focused { c.accent } else { c.surface_3 })
            .when(area, |d| d.py(px(7.0)))
            .when(!area, |d| d.h(px(32.0)).items_center());
        match trailing {
            None => boxed.child(field.clone()),
            Some(t) => boxed
                .gap(px(4.0))
                .child(div().flex_1().min_w_0().child(field.clone()))
                .child(div().flex_none().child(t)),
        }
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
    /// The scroll state of the list with `id`, creating it the first time.
    fn scroll_handle(&mut self, id: &'static str) -> ScrollHandle {
        self.scrolls.entry(id).or_default().clone()
    }

    #[cfg(test)]
    pub(crate) fn test_subject(&self) -> Entity<TextField> {
        self.subject.clone()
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
                        let mut rows = self.checkpoints_block(data, false, window, cx);
                        rows.extend(self.stash_block(window, cx));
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
                    self.stash_block(window, cx),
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
                    self.stash_block(window, cx),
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

fn section_key(s: Section) -> &'static str {
    match s {
        Section::Conflicts => "conflicts",
        Section::Staged => "staged",
        Section::Changes => "changes",
        Section::Untracked => "untracked",
    }
}

/// What a Changes row needs to paint itself, shared by the inline rows and the virtual list.
#[derive(Clone)]
struct FileRowCtx {
    theme: Theme,
    compact: bool,
    budget: usize,
    unborn: bool,
    model: Entity<GitModel>,
    panel: WeakEntity<GitPanel>,
    menu: ContextMenuHandle,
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
