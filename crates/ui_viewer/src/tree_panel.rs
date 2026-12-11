//! `FileTreePanel`: the lazily loaded project tree, as a `PanelProvider` with id `files`.
//!
//! Zero idle cost: no watcher and no timers. Directory listings and the quick filter run on the
//! background executor once, when the user expands a folder or types, and end in `cx.notify()`.
//! The host calls [`FileTreePanel::refresh`] when it knows the disk changed.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    IntoElement, KeyBinding, MouseButton, ParentElement as _, Render, ScrollStrategy, SharedString,
    Styled as _, Subscription, WeakEntity, Window, actions, div, prelude::*, px, transparent_black,
};
use panel_api::{PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::{Radius, Theme};
use ui_kit::text_field::act as text_act;
use ui_kit::{
    ContextMenu, FocusNext, FocusPrev, GhostButton, Icon, InputModality, MenuItem, RowMenus,
    TextField, TextFieldEvent, UniformListScrollHandle, VirtualList, icon, input_modality,
};

use crate::event::{GitignoreMode, ViewerEvent};
use crate::file_icon::FileGlyph;
use crate::open_with::file_menu_items;
use crate::reveal::{relative_path, reveal_in_explorer};
use crate::tree_model::{
    FileTree, FilterHit, GitMark, Toggle, dirty_dirs, filter_files, list_dir_marked,
    normalize_marks,
};
use crate::tree_ops;

/// Panel id for the registry and `layout.right_panel`.
pub const PANEL_ID: &str = "files";

/// Fixed row height of the tree (px).
pub const ROW_H: f32 = 28.0;

/// Payload of a drag started on a tree row. The chat composer should accept it (TODO `ui_chat`:
/// `cx.on_drop<DraggedPath>` in the composer attaches / mentions `path`, the same as a drop from
/// Explorer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedPath {
    pub path: PathBuf,
}

actions!(
    ui_viewer_tree,
    [
        /// Cursor up one row.
        TreeUp,
        /// Cursor down one row.
        TreeDown,
        /// Collapse the folder under the cursor, or go to its parent.
        TreeLeft,
        /// Expand the folder under the cursor, or go to its first child.
        TreeRight,
        /// Open the file (or toggle the folder) under the cursor.
        TreeOpen,
        /// Cursor to the first row.
        TreeFirst,
        /// Cursor to the last row.
        TreeLast,
        /// Re-list the open folders from disk (the refresh button and F5).
        TreeRefresh,
        /// Rename the entry under the cursor in place (F2 and the row menu).
        TreeRename,
        /// Delete the entry under the cursor (Supr and the row menu).
        TreeDelete,
    ]
);

/// Key context of the tree / hit list (its bindings live in [`bind_keys`]).
pub const TREE_CONTEXT: &str = "FileTree";

/// Binds the keyboard navigation of the tree (called by `ui_viewer::bind_keys`).
pub fn bind_keys(cx: &mut App) {
    let c = Some(TREE_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", TreeUp, c),
        KeyBinding::new("down", TreeDown, c),
        KeyBinding::new("left", TreeLeft, c),
        KeyBinding::new("right", TreeRight, c),
        KeyBinding::new("enter", TreeOpen, c),
        KeyBinding::new("space", TreeOpen, c),
        KeyBinding::new("home", TreeFirst, c),
        KeyBinding::new("end", TreeLast, c),
        KeyBinding::new("f5", TreeRefresh, c),
        KeyBinding::new("f2", TreeRename, c),
        KeyBinding::new("delete", TreeDelete, c),
    ]);
}

type EventHandler = Rc<dyn Fn(&ViewerEvent, &mut App)>;

#[derive(Default)]
struct Shared {
    marks: HashMap<PathBuf, GitMark>,
    ignored: HashSet<PathBuf>,
    panels: Vec<WeakEntity<FileTreePanel>>,
}

/// The `files` panel provider. `Clone` it before registering to keep a handle for
/// [`FileTreeProvider::set_git_status`].
///
/// ```ignore
/// let files = FileTreeProvider::new().on_event(|ev, cx| host.handle_viewer_event(ev, cx));
/// registry.register(files.clone());
/// // later, when git_svc reports a new status:
/// files.set_git_status(marks, cx);
/// ```
#[derive(Clone, Default)]
pub struct FileTreeProvider {
    on_event: Option<EventHandler>,
    shared: Rc<RefCell<Shared>>,
}

impl FileTreeProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called for every [`ViewerEvent`] the built panels emit (so the host does not need to
    /// downcast the `AnyView` to subscribe).
    pub fn on_event(mut self, f: impl Fn(&ViewerEvent, &mut App) + 'static) -> Self {
        self.on_event = Some(Rc::new(f));
        self
    }

    /// Feeds git markers (`M` / `A` / `?`) to every live panel and to the ones built later. Paths
    /// may be absolute or relative to the project root.
    pub fn set_git_status(&self, marks: HashMap<PathBuf, GitMark>, cx: &mut App) {
        let panels: Vec<_> = {
            let mut shared = self.shared.borrow_mut();
            shared.marks = marks.clone();
            shared.panels.retain(|p| p.upgrade().is_some());
            shared.panels.clone()
        };
        for p in panels {
            if let Some(p) = p.upgrade() {
                let marks = marks.clone();
                p.update(cx, |panel, cx| panel.set_git_status(marks, cx));
            }
        }
    }

    /// Re-lists every live panel's open folders (after a git operation or an agent run).
    pub fn refresh(&self, cx: &mut App) {
        let panels: Vec<_> = self
            .shared
            .borrow()
            .panels
            .iter()
            .filter_map(WeakEntity::upgrade)
            .collect();
        for p in panels {
            p.update(cx, |panel, cx| panel.refresh(cx));
        }
    }

    /// Replaces the set of ignored paths (absolute, or relative to each panel's root). The host
    /// computes it with `git_svc::gitignore::is_ignored` after every status read; a path in this
    /// set shows "Ya ignorado" disabled in the "Añadir a .gitignore" menu.
    pub fn set_ignored(&self, paths: HashSet<PathBuf>, cx: &mut App) {
        let panels: Vec<_> = {
            let mut shared = self.shared.borrow_mut();
            shared.ignored = paths.clone();
            shared.panels.retain(|p| p.upgrade().is_some());
            shared.panels.clone()
        };
        for p in panels {
            if let Some(p) = p.upgrade() {
                let paths = paths.clone();
                p.update(cx, |panel, cx| panel.set_ignored(paths, cx));
            }
        }
    }

    /// Expands the folders above `path`, selects it and scrolls to it. The host calls this for
    /// Shift+click on a path in the chat / terminal and for "Revelar archivo activo" (with the
    /// viewer's path). Folders that are not listed yet load in the background.
    pub fn reveal(&self, path: &Path, cx: &mut App) {
        let panels: Vec<_> = self
            .shared
            .borrow()
            .panels
            .iter()
            .filter_map(WeakEntity::upgrade)
            .collect();
        for p in panels {
            p.update(cx, |panel, cx| panel.reveal(path, cx));
        }
    }
}

impl PanelProvider for FileTreeProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Archivos".into()
    }

    fn icon(&self) -> Icon {
        Icon::Files
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Sidebar, PanelZone::Right]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let panel = cx.new(|cx| FileTreePanel::new(ctx, cx));
        let marks = self.shared.borrow().marks.clone();
        if !marks.is_empty() {
            panel.update(cx, |p, cx| p.set_git_status(marks, cx));
        }
        let ignored = self.shared.borrow().ignored.clone();
        if !ignored.is_empty() {
            panel.update(cx, |p, cx| p.set_ignored(ignored, cx));
        }
        self.shared.borrow_mut().panels.push(panel.downgrade());
        if let Some(handler) = self.on_event.clone() {
            cx.subscribe(&panel, move |_, ev: &ViewerEvent, cx| handler(ev, cx))
                .detach();
        }
        panel.into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<FileTreePanel>() else {
            return false;
        };
        panel.update(cx, |p, cx| p.retarget(ctx.clone(), cx));
        true
    }
}

/// What the panel shows right now.
enum Mode {
    Tree,
    /// The quick filter is active: a flat list of hits.
    Filter {
        hits: Vec<FilterHit>,
        searching: bool,
    },
}

/// The three in-place editors the tree offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineKind {
    NewFile,
    NewFolder,
    Rename,
}

/// The row being edited: a new entry (drawn after its folder) or the new name of an existing one
/// (drawn where that row was).
struct InlineEdit {
    kind: InlineKind,
    /// Folder the new entry goes in (also the old entry's folder for a rename).
    parent: PathBuf,
    /// The path being renamed.
    original: Option<PathBuf>,
    /// Indent of the row (the parent's depth + 1 for a new entry).
    depth: u16,
    field: Entity<TextField>,
    error: Option<String>,
    _sub: Subscription,
}

impl InlineEdit {
    fn is_new(&self) -> bool {
        self.kind != InlineKind::Rename
    }
}

/// "¿Eliminar X?" waiting for the destructive button or a cancel.
struct DeleteConfirm {
    path: PathBuf,
    /// Folders are announced as such; files are always confirmed too (no `trash` crate here).
    is_dir: bool,
    /// A folder with entries is announced as removing everything inside it.
    has_content: bool,
}


/// The tree view entity.
pub struct FileTreePanel {
    ctx: PanelCtx,
    /// The context menu of each row (right click and its "..." button).
    row_menus: std::rc::Rc<RowMenus>,
    tree: Option<FileTree>,
    /// Bumped when the root changes so late listings of the old root are dropped.
    epoch: u64,
    marks: HashMap<PathBuf, GitMark>,
    ignored: HashSet<PathBuf>,
    /// The root has a `.git` entry: only then the "Añadir a .gitignore" menu is offered.
    root_is_repo: bool,
    dirty: HashSet<PathBuf>,
    selected: Option<PathBuf>,
    /// "Mostrar ignorados": list `.gitignore`d entries attenuated instead of hiding them.
    /// Per panel, not persisted.
    show_ignored: bool,
    scroll: UniformListScrollHandle,
    hit_scroll: UniformListScrollHandle,
    /// Focus of the tree / hit list (one tab stop); the filter field has its own.
    focus: FocusHandle,
    filter: Entity<TextField>,
    mode: Mode,
    filter_epoch: u64,
    /// A file to bring into view once the folders above it are listed.
    pending_reveal: Option<PathBuf>,
    /// The inline name editor (new file / new folder / rename), if any.
    inline_edit: Option<InlineEdit>,
    /// A delete waiting for its confirmation.
    delete_confirm: Option<DeleteConfirm>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ViewerEvent> for FileTreePanel {}

impl FileTreePanel {
    pub fn new(ctx: PanelCtx, cx: &mut Context<Self>) -> Self {
        let theme = ctx.theme;
        // The header draws the box around the field: the field is bare.
        let filter = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Filtrar archivos")
        });
        let sub = cx.subscribe(&filter, |this, field, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed => {
                let q = field.read(cx).text().to_owned();
                this.run_filter(&q, cx);
            }
            TextFieldEvent::Submit => this.open_cursor(cx),
            TextFieldEvent::Cancel => {
                field.update(cx, |f, cx| f.set_text("", cx));
                this.run_filter("", cx);
            }
            TextFieldEvent::SubmitReverse | TextFieldEvent::Blur | TextFieldEvent::Nav(_) => {}
        });
        let mut panel = Self {
            ctx,
            tree: None,
            epoch: 0,
            marks: HashMap::new(),
            ignored: HashSet::new(),
            root_is_repo: false,
            dirty: HashSet::new(),
            selected: None,
            show_ignored: false,
            scroll: UniformListScrollHandle::new(),
            hit_scroll: UniformListScrollHandle::new(),
            row_menus: std::rc::Rc::new(RowMenus::new()),
            focus: cx.focus_handle().tab_stop(true),
            filter,
            mode: Mode::Tree,
            filter_epoch: 0,
            pending_reveal: None,
            inline_edit: None,
            delete_confirm: None,
            _subs: vec![sub],
        };
        panel.set_root(
            panel
                .ctx
                .project_root
                .clone()
                .or_else(|| panel.ctx.cwd.clone()),
            cx,
        );
        panel
    }

    /// The shell moved to another tab / theme / width.
    pub fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        let root = ctx.project_root.clone().or_else(|| ctx.cwd.clone());
        let theme_changed = ctx.theme != self.ctx.theme;
        self.ctx = ctx;
        if theme_changed {
            let theme = self.ctx.theme;
            self.filter.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        if root.as_deref() != self.tree.as_ref().map(FileTree::root) {
            self.set_root(root, cx);
        }
        cx.notify();
    }

    fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.epoch += 1;
        self.mode = Mode::Tree;
        self.inline_edit = None;
        self.delete_confirm = None;
        self.tree = root.filter(|r| r.is_dir()).map(FileTree::new);
        self.root_is_repo = self
            .tree
            .as_ref()
            .is_some_and(|t| t.root().join(".git").exists());
        self.selected = None;
        self.marks.clear();
        self.ignored.clear();
        self.dirty.clear();
        self.kick_loads(cx);
        cx.notify();
    }

    /// Root folder being shown.
    pub fn root(&self) -> Option<&Path> {
        self.tree.as_ref().map(FileTree::root)
    }

    /// Replaces the git markers (absolute paths, or relative to the root).
    pub fn set_git_status(&mut self, marks: HashMap<PathBuf, GitMark>, cx: &mut Context<Self>) {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        self.marks = normalize_marks(&root, marks);
        self.dirty = dirty_dirs(&root, &self.marks);
        cx.notify();
    }

    /// Replaces the set of ignored paths shown as "Ya ignorado" in the tree menu.
    pub fn set_ignored(&mut self, paths: HashSet<PathBuf>, cx: &mut Context<Self>) {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        self.ignored = paths
            .into_iter()
            .map(|p| if p.is_absolute() { p } else { root.join(p) })
            .collect();
        cx.notify();
    }

    /// Re-lists the open folders from disk, keeping what is expanded, the selection and the
    /// scroll. Called by the refresh button, F5, the host after a git operation and (debounced)
    /// when the observed repository's watcher reports a change.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = &mut self.tree {
            t.invalidate();
        }
        self.epoch += 1;
        self.kick_loads(cx);
        cx.notify();
    }

    /// Flips "Mostrar ignorados" and re-lists so the ignored entries appear (attenuated) or
    /// disappear, keeping the expanded folders, selection and scroll.
    pub fn toggle_ignored(&mut self, cx: &mut Context<Self>) {
        self.show_ignored = !self.show_ignored;
        self.refresh(cx);
        // An open quick filter must follow the same rule: re-run it over the new set.
        if matches!(self.mode, Mode::Filter { .. }) {
            let query = self.filter.read(cx).text().to_owned();
            self.run_filter(&query, cx);
        }
    }

    // ---- create / rename / delete ------------------------------------------------------------

    /// Leaves the quick filter (the inline editor and the tree only exist in tree mode).
    fn leave_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_epoch += 1;
        self.filter.update(cx, |field, cx| field.set_text("", cx));
        self.mode = Mode::Tree;
    }

    /// Starts the in-place editor for a new file / folder in `base`, or for renaming `path`.
    fn begin_edit(
        &mut self,
        kind: InlineKind,
        parent: PathBuf,
        original: Option<PathBuf>,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_filter(cx);
        self.delete_confirm = None;
        self.selected = Some(original.clone().unwrap_or_else(|| parent.clone()));
        // New entries land inside their folder: make sure it is open.
        if kind != InlineKind::Rename {
            let mut load = None;
            if let Some(tree) = &mut self.tree
                && let Some(index) = tree.find(&parent)
                && tree
                    .node(index)
                    .is_some_and(|node| node.is_dir && !node.expanded)
                && let Toggle::Load { index, .. } = tree.toggle(index)
            {
                load = Some(index);
            }
            if let Some(index) = load {
                self.start_listing(index, cx);
            }
        }
        // Row depth: the renamed row's own depth, or the depth its new sibling will have.
        let depth = if kind == InlineKind::Rename {
            original
                .as_deref()
                .and_then(|path| {
                    let tree = self.tree.as_ref()?;
                    tree.find(path).and_then(|index| tree.node(index))
                })
                .map_or(0, |node| node.depth)
        } else {
            match &self.tree {
                Some(tree) if parent == tree.root() => 0,
                Some(tree) => tree
                    .find(&parent)
                    .and_then(|index| tree.node(index))
                    .map_or(0, |node| node.depth + 1),
                None => 0,
            }
        };
        let placeholder = match kind {
            InlineKind::NewFile => "Nombre del archivo",
            InlineKind::NewFolder => "Nombre de la carpeta",
            InlineKind::Rename => "Nuevo nombre",
        };
        let theme = self.ctx.theme;
        let field = cx.new(|cx| {
            let field = TextField::new(theme, cx).bare().placeholder(placeholder);
            if initial.is_empty() {
                field
            } else {
                field.with_text(initial)
            }
        });
        if kind == InlineKind::Rename {
            field.update(cx, |field, cx| field.select_all(cx));
        }
        let sub = cx.subscribe(&field, |this, _field, event: &TextFieldEvent, cx| match event {
            TextFieldEvent::Changed => this.validate_edit(cx),
            TextFieldEvent::Submit => this.commit_edit(cx),
            TextFieldEvent::Cancel | TextFieldEvent::Blur => this.cancel_edit(cx),
            TextFieldEvent::SubmitReverse | TextFieldEvent::Nav(_) => {}
        });
        self.inline_edit = Some(InlineEdit {
            kind,
            parent,
            original,
            depth,
            field: field.clone(),
            error: None,
            _sub: sub,
        });
        field.update(cx, |field, _| field.focus(window));
        cx.notify();
    }

    /// Opens the inline editor for a new file in `base` (the selected folder, or a file's folder).
    pub fn begin_new_file(
        &mut self,
        base: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_edit(InlineKind::NewFile, base, None, "", window, cx);
    }

    /// Opens the inline editor for a new folder in `base`.
    pub fn begin_new_folder(
        &mut self,
        base: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_edit(InlineKind::NewFolder, base, None, "", window, cx);
    }

    /// Opens the inline editor to rename `path` in place.
    pub fn begin_rename(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        let initial = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.reveal(&path, cx);
        self.begin_edit(InlineKind::Rename, parent, Some(path), &initial, window, cx);
    }

    /// Re-validates what is typed and updates the inline error (empty names are not an error until
    /// Enter is pressed).
    fn validate_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.inline_edit.as_mut() else {
            return;
        };
        let text = edit.field.read(cx).text().to_owned();
        let error = if text.trim().is_empty() {
            None
        } else {
            match edit.kind {
                InlineKind::Rename => match edit.original.as_deref() {
                    Some(from) => tree_ops::validate_rename(from, &text).err(),
                    None => None,
                },
                InlineKind::NewFile | InlineKind::NewFolder => {
                    tree_ops::new_path(&edit.parent, &text).err()
                }
            }
        };
        let invalid = error.is_some();
        edit.error = error;
        edit.field.update(cx, |field, cx| field.set_invalid(invalid, cx));
        cx.notify();
    }

    /// Enter: validates once more and runs the operation on the background executor.
    fn commit_edit(&mut self, cx: &mut Context<Self>) {
        let Some(mut edit) = self.inline_edit.take() else {
            return;
        };
        let text = edit.field.read(cx).text().to_owned();
        // `original` is only used by a rename; it is empty for a new entry.
        let from = edit.original.clone().unwrap_or_default();
        let target = match edit.kind {
            InlineKind::Rename => tree_ops::validate_rename(&from, &text),
            InlineKind::NewFile | InlineKind::NewFolder => {
                tree_ops::new_path(&edit.parent, &text)
            }
        };
        let target = match target {
            Ok(target) => target,
            Err(message) => {
                edit.error = Some(message);
                edit.field.update(cx, |field, cx| field.set_invalid(true, cx));
                self.inline_edit = Some(edit);
                cx.notify();
                return;
            }
        };
        if edit.kind == InlineKind::Rename && target == from {
            // Same name: nothing to do.
            self.inline_edit = None;
            cx.notify();
            return;
        }
        let kind = edit.kind;
        let base = edit.parent.clone();
        self.inline_edit = None;
        let task = cx.background_executor().spawn(async move {
            match kind {
                InlineKind::NewFile => tree_ops::create_file(&base, &text),
                InlineKind::NewFolder => tree_ops::create_dir(&base, &text),
                InlineKind::Rename => tree_ops::rename(&from, &text),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.inline_edit = None;
                match result {
                    Ok(path) => {
                        this.selected = Some(path.clone());
                        this.refresh(cx);
                        this.reveal(&path, cx);
                        if kind == InlineKind::NewFile {
                            cx.emit(ViewerEvent::OpenFile { path });
                        }
                    }
                    Err(error) => {
                        let verb = match kind {
                            InlineKind::NewFile => "crear el archivo",
                            InlineKind::NewFolder => "crear la carpeta",
                            InlineKind::Rename => "renombrar",
                        };
                        cx.emit(ViewerEvent::Hint {
                            message: format!("No se pudo {verb}: {error}"),
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Esc / blur: abandon the editor without touching the disk.
    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        if self.inline_edit.take().is_some() {
            cx.notify();
        }
    }

    /// F2 / the row menu: rename the entry under the cursor.
    fn rename_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.cursor() else {
            return;
        };
        let Some(path) = self.row_path(row) else {
            return;
        };
        self.begin_rename(path, window, cx);
    }

    /// Supr / the row menu: ask for confirmation before the permanent delete.
    fn request_delete(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.leave_filter(cx);
        let is_dir = path.is_dir();
        let has_content = is_dir && tree_ops::dir_has_entries(&path);
        self.selected = Some(path.clone());
        self.delete_confirm = Some(DeleteConfirm {
            path,
            is_dir,
            has_content,
        });
        cx.notify();
    }

    /// Supr / the row menu on the cursor row.
    fn delete_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.cursor() else {
            return;
        };
        let Some(path) = self.row_path(row) else {
            return;
        };
        self.request_delete(path, cx);
    }

    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        if self.delete_confirm.take().is_some() {
            cx.notify();
        }
    }

    /// The destructive button of the inline confirmation.
    fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.delete_confirm.take() else {
            return;
        };
        let path = confirm.path;
        let parent = path.parent().map(Path::to_path_buf);
        cx.spawn(async move |this, cx| {
            let removed = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { tree_ops::remove(&removed) })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        let inside = this
                            .selected
                            .as_deref()
                            .is_some_and(|selected| selected == path || selected.starts_with(&path));
                        if inside {
                            this.selected = parent.clone();
                        }
                        this.refresh(cx);
                        if let Some(parent) = &parent {
                            this.reveal(parent, cx);
                        }
                    }
                    Err(error) => cx.emit(ViewerEvent::Hint {
                        message: format!("No se pudo eliminar: {error}"),
                    }),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Expands the folders above `path`, selects it and scrolls to it (for "reveal in tree"). Folders
    /// that are not listed yet load in the background and the reveal completes when they arrive.
    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.pending_reveal = Some(path.to_path_buf());
        self.continue_reveal(cx);
    }

    fn continue_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pending_reveal.clone() else {
            return;
        };
        let Some(tree) = &mut self.tree else { return };
        tree.reveal(&path);
        let position = tree
            .rows()
            .iter()
            .position(|&n| tree.node(n).is_some_and(|n| n.path == path));
        self.kick_loads(cx);
        if let Some(i) = position {
            self.selected = Some(path);
            self.pending_reveal = None;
            self.scroll.scroll_to_item(i, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Starts a background listing for every open folder that has none.
    fn kick_loads(&mut self, cx: &mut Context<Self>) {
        let show_ignored = self.show_ignored;
        let Some(tree) = &mut self.tree else { return };
        let pending = tree.pending_loads();
        for (index, path) in pending {
            tree.mark_loading(index);
            let epoch = self.epoch;
            cx.spawn(async move |this, cx| {
                let entries = cx
                    .background_executor()
                    .spawn(async move { list_dir_marked(&path, show_ignored) })
                    .await;
                this.update(cx, |this, cx| {
                    if this.epoch != epoch {
                        return;
                    }
                    if let Some(t) = &mut this.tree {
                        t.set_children(index, entries);
                    }
                    // Folders that were expanded before a refresh are listed in turn.
                    this.kick_loads(cx);
                    this.continue_reveal(cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Types `text` into the quick filter (what the host does for "find file" shortcuts).
    pub fn set_filter_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.filter.update(cx, |f, cx| f.set_text(text, cx));
        self.run_filter(text, cx);
    }

    fn run_filter(&mut self, query: &str, cx: &mut Context<Self>) {
        self.filter_epoch += 1;
        let query = query.trim().to_owned();
        let Some(root) = self
            .root()
            .map(Path::to_path_buf)
            .filter(|_| !query.is_empty())
        else {
            self.mode = Mode::Tree;
            cx.notify();
            return;
        };
        let respect = !self.show_ignored;
        let epoch = self.filter_epoch;
        self.mode = Mode::Filter {
            hits: Vec::new(),
            searching: true,
        };
        cx.spawn(async move |this, cx| {
            let hits = cx
                .background_executor()
                .spawn(async move { filter_files(&root, &query, respect) })
                .await;
            this.update(cx, |this, cx| {
                if this.filter_epoch == epoch {
                    // The first hit is what Enter opens: show it as selected.
                    if let Some(first) = hits.first() {
                        this.selected = Some(first.path.clone());
                    }
                    this.mode = Mode::Filter {
                        hits,
                        searching: false,
                    };
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ---- keyboard ----------------------------------------------------------------------------

    /// Number of rows of what is showing (tree rows, or filter hits).
    fn row_count(&self) -> usize {
        match &self.mode {
            Mode::Tree => self.tree.as_ref().map_or(0, FileTree::len),
            Mode::Filter { hits, .. } => hits.len(),
        }
    }

    /// The path of row `row` of what is showing.
    fn row_path(&self, row: usize) -> Option<PathBuf> {
        match &self.mode {
            Mode::Tree => {
                let tree = self.tree.as_ref()?;
                Some(tree.node(*tree.rows().get(row)?)?.path.clone())
            }
            Mode::Filter { hits, .. } => hits.get(row).map(|h| h.path.clone()),
        }
    }

    /// The row the keyboard acts on: the selected one, else the first.
    fn cursor(&self) -> Option<usize> {
        let n = self.row_count();
        if n == 0 {
            return None;
        }
        let at = self
            .selected
            .as_deref()
            .and_then(|sel| (0..n).find(|&i| self.row_path(i).as_deref() == Some(sel)));
        Some(at.unwrap_or(0))
    }

    /// Selects row `row` and brings it into view (`down` = the cursor moved down).
    fn select_row(&mut self, row: usize, down: bool, cx: &mut Context<Self>) {
        let Some(path) = self.row_path(row) else {
            return;
        };
        self.selected = Some(path);
        let handle = match self.mode {
            Mode::Tree => &self.scroll,
            Mode::Filter { .. } => &self.hit_scroll,
        };
        handle.scroll_to_item(
            row,
            if down {
                ScrollStrategy::Bottom
            } else {
                ScrollStrategy::Top
            },
        );
        cx.notify();
    }

    fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(cur) = self.cursor() else { return };
        let last = self.row_count().saturating_sub(1);
        let next = cur.saturating_add_signed(delta).min(last);
        self.select_row(next, delta > 0, cx);
    }

    fn cursor_to(&mut self, last: bool, cx: &mut Context<Self>) {
        let n = self.row_count();
        if n > 0 {
            self.select_row(if last { n - 1 } else { 0 }, last, cx);
        }
    }

    /// `Right`: expands the folder under the cursor; on an open one, goes to its first child.
    fn cursor_right(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.mode, Mode::Tree) {
            return;
        }
        let Some(row) = self.cursor() else { return };
        let Some(tree) = &mut self.tree else { return };
        let Some(&idx) = tree.rows().get(row) else {
            return;
        };
        let Some(node) = tree.node(idx) else { return };
        if !node.is_dir {
            return;
        }
        if node.expanded {
            let first_child = tree
                .rows()
                .get(row + 1)
                .and_then(|&c| tree.node(c))
                .is_some_and(|c| c.parent == Some(idx));
            if first_child {
                self.select_row(row + 1, true, cx);
            }
        } else {
            self.selected = Some(node.path.clone());
            if let Toggle::Load { .. } = tree.toggle(idx) {
                self.start_listing(idx, cx);
            }
            cx.notify();
        }
    }

    /// `Left`: collapses the open folder under the cursor; otherwise goes to the parent folder.
    fn cursor_left(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.mode, Mode::Tree) {
            return;
        }
        let Some(row) = self.cursor() else { return };
        let Some(tree) = &mut self.tree else { return };
        let Some(&idx) = tree.rows().get(row) else {
            return;
        };
        let Some(node) = tree.node(idx) else { return };
        if node.is_dir && node.expanded {
            self.selected = Some(node.path.clone());
            tree.toggle(idx);
            cx.notify();
        } else if let Some(parent) = node.parent
            && let Some(prow) = tree.rows().iter().position(|&n| n == parent)
        {
            self.select_row(prow, false, cx);
        }
    }

    /// `Enter`: opens the file (or toggles the folder) under the cursor.
    fn open_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.cursor() else { return };
        match &self.mode {
            Mode::Tree => self.click_row(row, cx),
            Mode::Filter { hits, .. } => {
                if let Some(path) = hits.get(row).map(|h| h.path.clone()) {
                    self.activate_file(path, cx);
                }
            }
        }
    }

    fn activate_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.selected = Some(path.clone());
        cx.emit(ViewerEvent::OpenFile { path });
        cx.notify();
    }

    fn click_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(tree) = &mut self.tree else { return };
        let Some(&idx) = tree.rows().get(row) else {
            return;
        };
        let Some(node) = tree.node(idx) else { return };
        if node.more > 0 {
            return; // the synthetic "N más" row is not clickable
        }
        let (is_dir, path) = (node.is_dir, node.path.clone());
        if is_dir {
            self.selected = Some(path);
            if let Toggle::Load { .. } = tree.toggle(idx) {
                // `toggle` already marked it as loading; list it now.
                self.start_listing(idx, cx);
            }
            cx.notify();
        } else {
            self.activate_file(path, cx);
        }
    }

    fn start_listing(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let Some(path) = tree.node(index).map(|n| n.path.clone()) else {
            return;
        };
        let show_ignored = self.show_ignored;
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let entries = cx
                .background_executor()
                .spawn(async move { list_dir_marked(&path, show_ignored) })
                .await;
            this.update(cx, |this, cx| {
                if this.epoch != epoch {
                    return;
                }
                if let Some(t) = &mut this.tree {
                    t.set_children(index, entries);
                }
                this.kick_loads(cx);
                this.continue_reveal(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- painting ----------------------------------------------------------------------------

    /// Right-click / Shift+F10 over a tree row or a filter hit: the path actions of the explorer
    /// (copy relative / absolute, mention in the chat, terminal here, reveal in Explorer, editor).
    /// The absolute path and its project-relative form are fixed when the menu is built. Public so
    /// the demo (and the host, if it wants a menu elsewhere) can render the same rows.
    pub fn context_items(&self, path: PathBuf, is_dir: bool, this: &Entity<Self>) -> Vec<MenuItem> {
        let reveal = this.clone();
        let reveal_path = path.clone();
        let send = this.clone();
        let send_path = path.clone();
        let send_root = self.root().map(Path::to_path_buf);
        let term = this.clone();
        let term_dir = if is_dir {
            path.clone()
        } else {
            path.parent()
                .map_or_else(|| path.clone(), Path::to_path_buf)
        };
        let full = path.display().to_string();
        let rel = self.root().and_then(|root| relative_path(root, &path));
        let rel_value = rel.clone();
        let theme = self.ctx.theme;
        // New entries go inside a folder, or next to a file (its parent).
        let base = if is_dir {
            path.clone()
        } else {
            path.parent()
                .map_or_else(|| path.clone(), Path::to_path_buf)
        };
        let new_file = this.clone();
        let new_file_base = base.clone();
        let new_folder = this.clone();
        let new_folder_base = base;
        let rename = this.clone();
        let rename_path = path.clone();
        let delete = this.clone();
        let delete_path = path.clone();
        let mut items = vec![
            MenuItem::action("tree-copy-relative", "Copiar ruta relativa")
                .icon(Icon::Copy)
                .disabled(rel.is_none())
                .on_select(move |_, cx| {
                    if let Some(rel) = rel_value.clone() {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(rel));
                    }
                }),
            MenuItem::action("tree-copy-path", "Copiar ruta")
                .icon(Icon::Copy)
                .on_select(move |_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(full.clone()));
                }),
            MenuItem::action("tree-send-agent", "Mencionar en el chat")
                .icon(Icon::Send)
                .on_select(move |_, cx| {
                    let (path, root) = (send_path.clone(), send_root.clone());
                    send.update(cx, |_, cx| cx.emit(ViewerEvent::SendToAgent { path, root }));
                }),
            MenuItem::action("tree-open-terminal", "Abrir terminal aquí")
                .icon(Icon::Terminal)
                .on_select(move |_, cx| {
                    let dir = term_dir.clone();
                    term.update(cx, |_, cx| cx.emit(ViewerEvent::OpenTerminalAt { dir }));
                }),
            MenuItem::action("tree-reveal", "Revelar en el Explorador de Windows")
                .icon(Icon::FolderOpen)
                .on_select(move |_, cx| {
                    let path = reveal_path.clone();
                    reveal.update(cx, |panel, cx| {
                        panel.reveal_path_in_explorer(path, is_dir, cx)
                    });
                }),
        ];
        if self.root_is_repo {
            items.push(MenuItem::separator());
            items.push(MenuItem::label("Añadir a .gitignore ▸"));
            if self.ignored.contains(&path) {
                items.push(
                    MenuItem::action("tree-gitignore-done", "Ya ignorado")
                        .icon(Icon::Check)
                        .disabled(true),
                );
            } else {
                let file_this = this.clone();
                let file_path = path.clone();
                items.push(
                    MenuItem::action("tree-gitignore-file", "Este archivo")
                        .icon(Icon::Files)
                        .on_select(move |_, cx| {
                            let path = file_path.clone();
                            file_this.update(cx, |_, cx| {
                                cx.emit(ViewerEvent::AddToGitignore {
                                    path,
                                    mode: GitignoreMode::File,
                                })
                            });
                        }),
                );
                let folder = if is_dir {
                    Some(path.clone())
                } else {
                    path.parent().map(Path::to_path_buf)
                }
                .filter(|f| self.root().is_none_or(|root| root != f));
                let folder_this = this.clone();
                let folder_path = folder.clone();
                items.push(
                    MenuItem::action("tree-gitignore-folder", "Esta carpeta")
                        .icon(Icon::Folder)
                        .disabled(folder.is_none())
                        .on_select(move |_, cx| {
                            let Some(path) = folder_path.clone() else {
                                return;
                            };
                            folder_this.update(cx, |_, cx| {
                                cx.emit(ViewerEvent::AddToGitignore {
                                    path,
                                    mode: GitignoreMode::Folder,
                                })
                            });
                        }),
                );
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .filter(|e| !e.is_empty())
                    .map(str::to_owned);
                let label = ext.as_deref().map_or_else(
                    || "Todos los de esta extensión".to_string(),
                    |e| format!("Todos los *.{e}"),
                );
                let ext_this = this.clone();
                let ext_path = path.clone();
                items.push(
                    MenuItem::action("tree-gitignore-ext", label)
                        .icon(Icon::Files)
                        .disabled(ext.is_none())
                        .on_select(move |_, cx| {
                            let path = ext_path.clone();
                            ext_this.update(cx, |_, cx| {
                                cx.emit(ViewerEvent::AddToGitignore {
                                    path,
                                    mode: GitignoreMode::Extension,
                                })
                            });
                        }),
                );
            }
        }
        if !is_dir {
            let edit = this.clone();
            let edit_path = path.clone();
            items.push(
                MenuItem::action("tree-open-editor", "Abrir en editor")
                    .icon(Icon::Edit)
                    .on_select(move |_, cx| {
                        let path = edit_path.clone();
                        edit.update(cx, |_, cx| {
                            cx.emit(ViewerEvent::OpenInEditor { path, line: None })
                        });
                    }),
            );
            // The browser, the preview of Markdown, "Abrir con" and the default app.
            items.push(MenuItem::separator());
            items.extend(file_menu_items(&path, theme, this));
        }
        items.push(MenuItem::separator());
        items.push(
            MenuItem::action("tree-new-file", "Nuevo archivo")
                .icon(Icon::Plus)
                .on_select(move |window, cx| {
                    let base = new_file_base.clone();
                    new_file.update(cx, |panel, cx| panel.begin_new_file(base, window, cx));
                }),
        );
        items.push(
            MenuItem::action("tree-new-folder", "Nueva carpeta")
                .icon(Icon::FolderPlus)
                .on_select(move |window, cx| {
                    let base = new_folder_base.clone();
                    new_folder.update(cx, |panel, cx| panel.begin_new_folder(base, window, cx));
                }),
        );
        items.push(
            MenuItem::action("tree-rename", "Renombrar")
                .icon(Icon::Edit)
                .shortcut("F2")
                .on_select(move |window, cx| {
                    let path = rename_path.clone();
                    rename.update(cx, |panel, cx| panel.begin_rename(path, window, cx));
                }),
        );
        items.push(
            MenuItem::action("tree-delete", "Eliminar")
                .icon(Icon::Trash)
                .shortcut("Supr")
                .danger(true)
                .on_select(move |_, cx| {
                    let path = delete_path.clone();
                    delete.update(cx, |panel, cx| panel.request_delete(path, cx));
                }),
        );
        items
    }

    /// Selects a row without activating it (the right press that opens its menu).
    fn select_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.selected = Some(path);
        cx.notify();
    }

    /// "Abrir en el Explorador de archivos": a file is selected in its folder, a folder is opened.
    fn reveal_path_in_explorer(&mut self, path: PathBuf, is_dir: bool, cx: &mut Context<Self>) {
        if let Err(e) = reveal_in_explorer(&path, is_dir) {
            cx.emit(ViewerEvent::Hint {
                message: format!("No se pudo abrir el Explorador de archivos: {e}"),
            });
        }
    }

    fn mark_color(theme: &Theme, mark: GitMark) -> gpui::Rgba {
        let c = theme.colors;
        match mark {
            GitMark::Modified => c.warning,
            GitMark::Added => c.success,
            GitMark::Untracked => c.info,
            GitMark::Deleted | GitMark::Conflict => c.error,
        }
    }

    /// The row index the new-entry editor occupies (right after its folder, or at the top when the
    /// folder is not listed yet).
    fn inline_row_slot(&self) -> Option<usize> {
        let edit = self.inline_edit.as_ref().filter(|edit| edit.is_new())?;
        let tree = self.tree.as_ref()?;
        if edit.parent == tree.root() {
            return Some(0);
        }
        let Some(index) = tree.find(&edit.parent) else {
            return Some(0);
        };
        let Some(at) = tree.rows().iter().position(|&node| node == index) else {
            return Some(0);
        };
        Some(at + 1)
    }

    /// The in-place name editor drawn as a tree row (folder icon, `TextField` and the inline
    /// validation message).
    fn inline_row(
        &self,
        edit: &InlineEdit,
        depth: u16,
        is_dir: bool,
        _this: &Entity<Self>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let compact = self.ctx.width_class == WidthClass::Compact;
        let indent = if compact { 10.0 } else { 14.0 };
        let glyph = if is_dir {
            icon(Icon::Folder, 16.0, c.muted).into_any_element()
        } else {
            icon(Icon::Files, 16.0, c.muted).into_any_element()
        };
        let error = edit.error.clone();
        div()
            .w_full()
            .h(px(ROW_H))
            .pl(px(4.0 + f32::from(depth) * indent))
            .pr(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(div().w(px(12.0)).flex_none())
            .child(glyph)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(24.0))
                    .px(px(6.0))
                    .flex()
                    .items_center()
                    .rounded(px(Radius::SM))
                    .border_1()
                    .border_color(if error.is_some() {
                        c.error
                    } else {
                        c.outline
                    })
                    .bg(c.surface_2)
                    .child(edit.field.clone()),
            )
            .when_some(error, |row, message| {
                row.child(
                    div()
                        .flex_none()
                        .max_w(px(160.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.error)
                        .child(SharedString::from(message)),
                )
            })
            .into_any_element()
    }

    /// "¿Eliminar X? No se puede deshacer" with its destructive button and a cancel.
    fn delete_bar(&self, confirm: &DeleteConfirm, this: &Entity<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let name = confirm
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| confirm.path.display().to_string());
        let question = if confirm.is_dir {
            if confirm.has_content {
                format!("¿Eliminar la carpeta «{name}» y todo su contenido? No se puede deshacer")
            } else {
                format!("¿Eliminar la carpeta «{name}»? No se puede deshacer")
            }
        } else {
            format!("¿Eliminar «{name}»? No se puede deshacer")
        };
        let cancel_this = this.clone();
        let confirm_this = this.clone();
        div()
            .flex_none()
            .mx(px(12.0))
            .mb(px(6.0))
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .rounded(px(Radius::SM))
            .border_1()
            .border_color(c.error)
            .bg(c.surface_2)
            .child(
                div()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .child(SharedString::from(question)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        GhostButton::new("tree-delete-cancel", &theme, "Cancelar").on_click(
                            move |_, _, cx| {
                                cancel_this.update(cx, |panel, cx| panel.cancel_delete(cx));
                            },
                        ),
                    )
                    .child(
                        div()
                            .id("tree-delete-confirm")
                            .debug_selector(|| "tree-delete-confirm".to_owned())
                            .h(px(28.0))
                            .px(px(12.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .rounded(px(Radius::SM))
                            .bg(c.error)
                            .text_color(c.surface_0)
                            .text_size(px(ty.ui_size_sm))
                            .cursor_pointer()
                            .hover(move |style| style.opacity(0.9))
                            .child(icon(Icon::Trash, 14.0, c.surface_0))
                            .child(SharedString::from("Eliminar"))
                            .on_click(move |_, _, cx| {
                                confirm_this.update(cx, |panel, cx| panel.confirm_delete(cx));
                            }),
                    ),
            )
            .into_any_element()
    }

    /// `ring`: the keyboard cursor is on this row and the tree has keyboard focus.
    fn tree_row(&self, row: usize, ring: bool, this: &Entity<Self>) -> Option<AnyElement> {
        let tree = self.tree.as_ref()?;
        let idx = *tree.rows().get(row)?;
        let node = tree.node(idx)?;
        if let Some(edit) = self.inline_edit.as_ref()
            && edit.kind == InlineKind::Rename
            && edit.original.as_deref() == Some(node.path.as_path())
        {
            return Some(self.inline_row(edit, node.depth, node.is_dir, this));
        }
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.ctx.width_class == WidthClass::Compact;
        let indent = if compact { 10.0 } else { 14.0 };
        // The synthetic "… N más" row of a capped listing: muted, not clickable.
        if node.more > 0 {
            return Some(
                div()
                    .w_full()
                    .h(px(ROW_H))
                    .pl(px(4.0 + f32::from(node.depth) * indent))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.muted)
                    .opacity(0.8)
                    .child(SharedString::from(node.name.clone()))
                    .into_any_element(),
            );
        }
        let selected = self.selected.as_deref() == Some(node.path.as_path());
        let mark = self.marks.get(&node.path).copied();
        let dirty_dir = node.is_dir && self.dirty.contains(&node.path);
        let ignored = node.ignored;

        let lead: AnyElement = if node.is_dir {
            let chev = if node.expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            icon(chev, 12.0, c.muted).into_any_element()
        } else {
            div().w(px(12.0)).flex_none().into_any_element()
        };
        let glyph: AnyElement = if node.is_dir {
            icon(
                if node.expanded {
                    Icon::FolderOpen
                } else {
                    Icon::Folder
                },
                16.0,
                c.muted,
            )
            .into_any_element()
        } else {
            let g = FileGlyph::of(&node.name);
            ui_kit::file_icon(ui_kit::FileIcon::for_name(&node.name), 16.0, g.tint(&theme))
                .into_any_element()
        };
        let name_color = if ignored {
            c.muted
        } else {
            match mark {
                Some(GitMark::Deleted) => c.muted,
                _ => c.text,
            }
        };
        let path = node.path.clone();
        let is_dir = node.is_dir;
        let items = self.context_items(path.clone(), is_dir, this);
        let select_this = this.clone();
        let select_path = path.clone();
        let click_this = this.clone();
        let row_selector = format!("tree-row-{}", path.display());
        let menu = self.row_menus.get(format!("tree-{}", path.display()));
        let row_el = div()
            // Keyed by path: expanding a folder above does not hand this row's hover to another.
            .id(SharedString::from(row_selector.clone()))
            .debug_selector(move || row_selector)
            .group("tree-row")
            .w_full()
            .h(px(ROW_H))
            .pl(px(4.0 + f32::from(node.depth) * indent))
            .pr(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(Radius::CONTROL))
            .border_2()
            .border_color(if ring {
                c.accent.into()
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .when(selected, |d| d.bg(c.surface_3))
            .when(!selected, |d| d.hover(move |s| s.bg(c.surface_2)))
            .when(ignored, |d| d.opacity(0.55))
            .child(lead)
            .child(glyph)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(theme.typography.ui_size_md))
                    .text_color(name_color)
                    .child(SharedString::from(node.name.clone())),
            )
            .when_some(mark, |d, m| {
                d.child(
                    div()
                        .flex_none()
                        .w(px(12.0))
                        .text_size(px(theme.typography.ui_size_xs))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(Self::mark_color(&theme, m))
                        .child(m.letter()),
                )
            })
            .when(dirty_dir && mark.is_none(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .size(px(5.0))
                        .rounded_full()
                        .bg(Self::mark_color(&theme, GitMark::Modified))
                        .opacity(0.7),
                )
            })
            .child(
                div()
                    .flex_none()
                    .opacity(0.0)
                    .group_hover("tree-row", |s| s.opacity(1.0))
                    .child(menu.more_button(format!("tree-{}", path.display()), &theme)),
            )
            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                select_this.update(cx, |p, cx| p.select_path(select_path.clone(), cx));
            })
            .on_click(move |_, _, cx| click_this.update(cx, |p, cx| p.click_row(row, cx)))
            // The chat composer accepts this payload to attach / mention the file.
            .on_drag(DraggedPath { path: path.clone() }, |_, _, _, cx| {
                cx.new(|_| DragGhost)
            });
        Some(
            ContextMenu::new(
                SharedString::from(format!("tree-ctx-{}", path.display())),
                &theme,
            )
            .handle(menu.handle())
            .fill(true)
            .items(items)
            .target(row_el)
            .into_any_element(),
        )
    }

    fn hit_row(&self, hit: &FilterHit, ring: bool, this: &Entity<Self>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let compact = self.ctx.width_class == WidthClass::Compact;
        let g = FileGlyph::of(&hit.name);
        // Compact panes keep only the parent folder: enough to tell `view.rs` from `view.rs`.
        let dir = hit
            .rel
            .rsplit_once('/')
            .map(|(d, _)| {
                if compact {
                    d.rsplit('/').next().unwrap_or(d).to_owned()
                } else {
                    d.to_owned()
                }
            })
            .unwrap_or_default();
        let selected = self.selected.as_deref() == Some(hit.path.as_path());
        let path = hit.path.clone();
        let items = self.context_items(path.clone(), false, this);
        let select_this = this.clone();
        let select_path = path.clone();
        let click_this = this.clone();
        let drag_path = path.clone();
        let row_selector = format!("hit-row-{}", path.display());
        let menu = self.row_menus.get(format!("hit-{}", path.display()));
        let row_el = div()
            .id(SharedString::from(row_selector.clone()))
            .debug_selector(move || row_selector)
            .group("hit-row")
            .w_full()
            .h(px(ROW_H))
            .px(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::CONTROL))
            .border_2()
            .border_color(if ring {
                c.accent.into()
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .when(selected, |d| d.bg(c.surface_3))
            .when(!selected, |d| d.hover(move |s| s.bg(c.surface_2)))
            .child(ui_kit::file_icon(
                ui_kit::FileIcon::for_name(&hit.name),
                16.0,
                g.tint(&theme),
            ))
            .child(
                div()
                    .flex_none()
                    .max_w(px(180.0))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(theme.typography.ui_size_md))
                    .text_color(c.text)
                    .child(SharedString::from(hit.name.clone())),
            )
            .when(!dir.is_empty(), |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(theme.typography.ui_size_sm))
                        .text_color(c.outline)
                        .child(SharedString::from(dir)),
                )
            })
            .child(
                div()
                    .flex_none()
                    .opacity(0.0)
                    .group_hover("hit-row", |s| s.opacity(1.0))
                    .child(menu.more_button(format!("hit-{}", hit.path.display()), &theme)),
            )
            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                select_this.update(cx, |p, cx| p.select_path(select_path.clone(), cx));
            })
            .on_click(move |_, _, cx| {
                let path = path.clone();
                click_this.update(cx, |p, cx| p.activate_file(path, cx));
            })
            .on_drag(DraggedPath { path: drag_path }, |_, _, _, cx| {
                cx.new(|_| DragGhost)
            });
        ContextMenu::new(
            SharedString::from(format!("hit-ctx-{}", hit.path.display())),
            &theme,
        )
        .handle(menu.handle())
        .fill(true)
        .items(items)
        .target(row_el)
        .into_any_element()
    }

    fn message(&self, text: &str) -> AnyElement {
        let theme = self.ctx.theme;
        div()
            .w_full()
            .px(px(12.0))
            .py(px(16.0))
            .text_size(px(theme.typography.ui_size_sm))
            .text_color(theme.colors.muted)
            .child(SharedString::from(text.to_owned()))
            .into_any_element()
    }
}

impl Render for FileTreePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let this = cx.entity();
        // The ring marks the keyboard cursor, only while the list has focus from the keyboard.
        let ring_row = (self.focus.is_focused(window)
            && input_modality() == InputModality::Keyboard)
            .then(|| self.cursor())
            .flatten();

        let reveal_active = this.clone();
        let refresh_now = this.clone();
        let toggle_ignored = this.clone();
        let ignored_tip = if self.show_ignored {
            "Ocultar archivos ignorados"
        } else {
            "Mostrar archivos ignorados"
        };
        let header = div()
            .flex_none()
            .px(px(12.0))
            .pt(px(10.0))
            .pb(px(6.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child(SharedString::from(
                                self.tree
                                    .as_ref()
                                    .map_or("Archivos", FileTree::root_name)
                                    .to_owned(),
                            )),
                    )
                    .child(
                        ui_kit::IconButton::new("tree-reveal-active", &theme, Icon::FolderOpen)
                            .size(28.0)
                            .icon_size(14.0)
                            .tooltip("Revelar archivo activo")
                            .on_click(move |_, _, cx| {
                                reveal_active
                                    .update(cx, |_, cx| cx.emit(ViewerEvent::RevealActive));
                            }),
                    )
                    .child(
                        ui_kit::IconButton::new("tree-refresh", &theme, Icon::Update)
                            .size(28.0)
                            .icon_size(14.0)
                            .tooltip("Actualizar (F5)")
                            .on_click(move |_, _, cx| {
                                refresh_now.update(cx, |panel, cx| panel.refresh(cx));
                            }),
                    )
                    .child(
                        ui_kit::IconButton::new("tree-toggle-ignored", &theme, Icon::Block)
                            .size(28.0)
                            .icon_size(14.0)
                            .active(self.show_ignored)
                            .tooltip(ignored_tip)
                            .on_click(move |_, _, cx| {
                                toggle_ignored.update(cx, |panel, cx| panel.toggle_ignored(cx));
                            }),
                    ),
            )
            .child(
                div()
                    .h(px(32.0))
                    .px(px(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_2)
                    .child(icon(Icon::Search, 14.0, c.muted))
                    .child(self.filter.clone()),
            )
            // Up / Down in the filter field walk the hits (the field itself has no rows).
            .capture_action(cx.listener(|this, _: &text_act::Up, _, cx| {
                if matches!(this.mode, Mode::Filter { .. }) {
                    this.move_cursor(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Down, _, cx| {
                if matches!(this.mode, Mode::Filter { .. }) {
                    this.move_cursor(1, cx);
                    cx.stop_propagation();
                }
            }));

        let body: AnyElement = match (&self.tree, &self.mode) {
            (None, _) => self.message("Abre una carpeta de proyecto para ver sus archivos"),
            (Some(_), Mode::Filter { hits, searching }) => {                if hits.is_empty() {
                    self.message(if *searching {
                        "Buscando..."
                    } else {
                        "Sin coincidencias"
                    })
                } else {
                    let n = hits.len();
                    let list_this = this.clone();
                    VirtualList::new("hit-list", n, ROW_H, move |range, _, cx| {
                        let me = list_this.read(cx);
                        let Mode::Filter { hits, .. } = &me.mode else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|i| {
                                hits.get(i)
                                    .map(|h| me.hit_row(h, ring_row == Some(i), &list_this))
                            })
                            .collect()
                    })
                    .track_scroll(self.hit_scroll.clone())
                    .flex_1()
                    .px(px(6.0))
                    .into_any_element()
                }
            }
            (Some(tree), Mode::Tree) => {
                let insert_at = self.inline_row_slot();
                if tree.is_empty() && insert_at.is_none() {
                    let loaded = tree.node(0).is_some_and(|n| n.loaded);
                    if loaded {
                        self.message("Carpeta vacia")
                    } else {
                        div().into_any_element()
                    }
                } else {
                    let n = tree.len() + usize::from(insert_at.is_some());
                    let list_this = this.clone();
                    VirtualList::new("tree-list", n, ROW_H, move |range, _, cx| {
                        let me = list_this.read(cx);
                        range
                            .filter_map(|i| {
                                if insert_at == Some(i) {
                                    let edit = me.inline_edit.as_ref()?;
                                    let is_dir = edit.kind == InlineKind::NewFolder;
                                    return Some(me.inline_row(edit, edit.depth, is_dir, &list_this));
                                }
                                let row = match insert_at {
                                    Some(at) if i > at => i - 1,
                                    _ => i,
                                };
                                me.tree_row(row, ring_row == Some(row), &list_this)
                            })
                            .collect()
                    })
                    .track_scroll(self.scroll.clone())
                    .flex_1()
                    .px(px(6.0))
                    .into_any_element()
                }
            }
        };

        // The list (tree or hits) is one tab stop with arrow-key navigation; a click focuses it.
        let list = div()
            .id("file-tree-list")
            .key_context(TREE_CONTEXT)
            .track_focus(&self.focus)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| window.focus(&this.focus)),
            )
            .on_action(cx.listener(|this, _: &TreeUp, _, cx| this.move_cursor(-1, cx)))
            .on_action(cx.listener(|this, _: &TreeDown, _, cx| this.move_cursor(1, cx)))
            .on_action(cx.listener(|this, _: &TreeLeft, _, cx| this.cursor_left(cx)))
            .on_action(cx.listener(|this, _: &TreeRight, _, cx| this.cursor_right(cx)))
            .on_action(cx.listener(|this, _: &TreeOpen, _, cx| this.open_cursor(cx)))
            .on_action(cx.listener(|this, _: &TreeFirst, _, cx| this.cursor_to(false, cx)))
            .on_action(cx.listener(|this, _: &TreeLast, _, cx| this.cursor_to(true, cx)))
            .on_action(cx.listener(|this, _: &TreeRefresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &TreeRename, window, cx| {
                this.rename_cursor(window, cx)
            }))
            .on_action(cx.listener(|this, _: &TreeDelete, _, cx| this.delete_cursor(cx)))
            .on_action(|_: &FocusNext, window, _| window.focus_next())
            .on_action(|_: &FocusPrev, window, _| window.focus_prev())
            .child(body);

        let mut root = div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .font_family(ty.ui_family)
            .text_color(c.text)
            .child(header);
        if let Some(confirm) = &self.delete_confirm {
            root = root.child(self.delete_bar(confirm, &this));
        }
        root.child(list)
    }
}

/// Invisible drag preview: the drop target reads [`DraggedPath`]; the ghost itself adds no chrome.
struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::fs;

    fn ctx(root: &Path) -> PanelCtx {
        PanelCtx {
            zone: PanelZone::Sidebar,
            width_class: WidthClass::Regular,
            cwd: Some(root.to_path_buf()),
            project_root: Some(root.to_path_buf()),
            theme: Theme::dark(),
        }
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(dir.path().join("README.md"), "# hi").unwrap();
        dir
    }

    #[gpui::test]
    async fn lists_root_lazily_and_opens_files(cx: &mut TestAppContext) {
        let p = project();
        let root = p.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| FileTreePanel::new(ctx(&root), cx)));
        cx.executor().run_until_parked();
        let rows = panel.read_with(cx, |p, _| p.tree.as_ref().map(FileTree::len));
        assert_eq!(rows, Some(2), "src + README.md; src is not listed yet");

        // Expand src.
        panel.update(cx, |p, cx| p.click_row(0, cx));
        cx.executor().run_until_parked();
        let rows = panel.read_with(cx, |p, _| p.tree.as_ref().map(FileTree::len));
        assert_eq!(rows, Some(3));

        // Clicking a file emits OpenFile.
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        let _sub = cx.update(|cx| {
            cx.subscribe(&panel, move |_, ev: &ViewerEvent, _| {
                sink.borrow_mut().push(ev.clone())
            })
        });
        panel.update(cx, |p, cx| p.click_row(1, cx));
        assert_eq!(
            events.borrow().as_slice(),
            [ViewerEvent::OpenFile {
                path: root.join("src/main.rs")
            }]
        );
    }

    #[gpui::test]
    async fn quick_filter_lists_hits(cx: &mut TestAppContext) {
        let p = project();
        let root = p.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| FileTreePanel::new(ctx(&root), cx)));
        cx.executor().run_until_parked();
        panel.update(cx, |p, cx| p.run_filter("main", cx));
        cx.executor().run_until_parked();
        let hits = panel.read_with(cx, |p, _| match &p.mode {
            Mode::Filter { hits, .. } => hits.iter().map(|h| h.rel.clone()).collect::<Vec<_>>(),
            Mode::Tree => Vec::new(),
        });
        assert_eq!(hits, ["src/main.rs"]);
        panel.update(cx, |p, cx| p.run_filter("", cx));
        assert!(panel.read_with(cx, |p, _| matches!(p.mode, Mode::Tree)));
    }

    /// The panel in a (test) window with the tree focused: keys go through the real keymap.
    fn window_panel<'a>(
        cx: &'a mut TestAppContext,
        root: &Path,
    ) -> (
        Entity<FileTreePanel>,
        &'a mut gpui::VisualTestContext,
        Rc<RefCell<Vec<ViewerEvent>>>,
    ) {
        cx.update(crate::viewer::bind_keys);
        let c = ctx(root);
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        let (panel, vcx) = ui_kit::testing::open_window(cx, move |_, cx| FileTreePanel::new(c, cx));
        let _sub = vcx.update(|_, cx| {
            cx.subscribe(&panel, move |_, ev: &ViewerEvent, _| {
                sink.borrow_mut().push(ev.clone())
            })
        });
        std::mem::forget(_sub);
        vcx.run_until_parked();
        panel.update_in(vcx, |p, window, _| window.focus(&p.focus));
        (panel, vcx, events)
    }

    fn selected(panel: &Entity<FileTreePanel>, vcx: &gpui::VisualTestContext) -> Option<PathBuf> {
        panel.read_with(vcx, |p, _| p.selected.clone())
    }

    fn rows(panel: &Entity<FileTreePanel>, vcx: &gpui::VisualTestContext) -> usize {
        panel.read_with(vcx, |p, _| p.row_count())
    }

    #[gpui::test]
    async fn arrow_keys_walk_expand_collapse_and_open(cx: &mut TestAppContext) {
        use ui_kit::testing::press;
        let p = project();
        let root = p.path().to_path_buf();
        let (panel, vcx, events) = window_panel(cx, &root);
        assert_eq!(rows(&panel, vcx), 2, "src and README.md");

        // The cursor starts on the first row (src): Right expands it.
        press(vcx, "right");
        vcx.run_until_parked();
        assert_eq!(rows(&panel, vcx), 3);
        assert_eq!(selected(&panel, vcx), Some(root.join("src")));
        // Right on an open folder goes into it; Down / Up move one row.
        press(vcx, "right");
        assert_eq!(selected(&panel, vcx), Some(root.join("src/main.rs")));
        press(vcx, "down");
        assert_eq!(selected(&panel, vcx), Some(root.join("README.md")));
        press(vcx, "down");
        assert_eq!(
            selected(&panel, vcx),
            Some(root.join("README.md")),
            "stops at the last row"
        );
        press(vcx, "up up");
        assert_eq!(selected(&panel, vcx), Some(root.join("src")));
        press(vcx, "end");
        assert_eq!(selected(&panel, vcx), Some(root.join("README.md")));
        press(vcx, "home");
        assert_eq!(selected(&panel, vcx), Some(root.join("src")));

        // Left on a file goes to its folder; Left on an open folder collapses it.
        press(vcx, "down left");
        assert_eq!(selected(&panel, vcx), Some(root.join("src")));
        press(vcx, "left");
        vcx.run_until_parked();
        assert_eq!(rows(&panel, vcx), 2, "collapsed");

        // Enter toggles a folder and opens a file.
        press(vcx, "enter");
        vcx.run_until_parked();
        assert_eq!(rows(&panel, vcx), 3, "Enter on a folder expands it");
        assert!(events.borrow().is_empty(), "folders emit nothing");
        press(vcx, "down enter");
        assert_eq!(
            events.borrow().as_slice(),
            [ViewerEvent::OpenFile {
                path: root.join("src/main.rs")
            }]
        );
    }

    #[gpui::test]
    async fn tab_enters_the_tree_and_the_filter_arrows_pick_a_hit(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};
        let p = project();
        let root = p.path().to_path_buf();
        let (panel, vcx, events) = window_panel(cx, &root);
        panel.update_in(vcx, |p, window, cx| p.filter.read(cx).focus(window));
        type_text(vcx, "r");
        vcx.run_until_parked();
        let hits = panel.read_with(vcx, |p, _| match &p.mode {
            Mode::Filter { hits, .. } => hits.iter().map(|h| h.path.clone()).collect::<Vec<_>>(),
            Mode::Tree => Vec::new(),
        });
        assert!(hits.len() >= 2, "{hits:?}");
        assert_eq!(
            selected(&panel, vcx),
            Some(hits[0].clone()),
            "the first hit is selected"
        );
        // Down in the field walks the hits without leaving the field; Enter opens the selected one.
        press(vcx, "down");
        assert_eq!(selected(&panel, vcx), Some(hits[1].clone()));
        press(vcx, "enter");
        assert_eq!(
            events.borrow().as_slice(),
            [ViewerEvent::OpenFile {
                path: hits[1].clone()
            }]
        );
        // Typing still goes to the field.
        type_text(vcx, "e");
        assert_eq!(
            panel.read_with(vcx, |p, cx| p.filter.read(cx).text().to_string()),
            "re"
        );
        // Tab leaves the field for the list (one tab stop).
        press(vcx, "tab");
        let list = panel.read_with(vcx, |p, _| p.focus.clone());
        assert!(
            ui_kit::testing::is_focused(vcx, &list),
            "Tab moved focus from the field to the list"
        );
    }

    #[gpui::test]
    async fn right_click_opens_the_context_menu_and_copies_paths(cx: &mut TestAppContext) {
        use ui_kit::motion::testing::{reduced_motion_override, render_frame};
        use ui_kit::testing::bounds_of;
        let _r = reduced_motion_override(true);
        let p = project();
        let root = p.path().to_path_buf();
        let (panel, vcx, _events) = window_panel(cx, &root);
        let path = root.join("README.md");
        let ctx = format!("tree-ctx-{}", path.display());
        let right_click = |vcx: &mut gpui::VisualTestContext| {
            let row = bounds_of(vcx, &format!("tree-row-{}", path.display()))
                .expect("the README row is on screen");
            vcx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.simulate_mouse_up(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.run_until_parked();
            render_frame(vcx);
        };

        right_click(vcx);
        let item = |vcx: &mut gpui::VisualTestContext, id: &str| {
            bounds_of(vcx, &format!("{ctx}-menu-{id}"))
        };
        assert!(
            item(vcx, "tree-reveal").is_some(),
            "Abrir en el Explorador de archivos is in the menu"
        );
        assert!(item(vcx, "tree-copy-path").is_some(), "Copiar ruta");
        assert!(
            item(vcx, "tree-copy-relative").is_some(),
            "Copiar ruta relativa"
        );
        assert_eq!(
            selected(&panel, vcx),
            Some(path.clone()),
            "right press selects"
        );

        ui_kit::testing::click_id(vcx, &format!("{ctx}-menu-tree-copy-path"));
        let copied = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(copied.as_deref(), Some(path.display().to_string().as_str()));

        right_click(vcx);
        ui_kit::testing::click_id(vcx, &format!("{ctx}-menu-tree-copy-relative"));
        let copied = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(copied.as_deref(), Some("README.md"));
    }

    #[gpui::test]
    async fn the_more_button_of_a_row_opens_the_same_menu(cx: &mut TestAppContext) {
        use ui_kit::motion::testing::{reduced_motion_override, render_frame};
        use ui_kit::testing::bounds_of;
        let _r = reduced_motion_override(true);
        let p = project();
        let root = p.path().to_path_buf();
        let (_panel, vcx, _events) = window_panel(cx, &root);
        let path = root.join("README.md");
        let ctx = format!("tree-ctx-{}", path.display());
        let row = bounds_of(vcx, &format!("tree-row-{}", path.display()))
            .expect("the README row is on screen");
        vcx.simulate_mouse_move(row.center(), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        render_frame(vcx);
        let more = bounds_of(vcx, &format!("tree-{}-more", path.display()))
            .expect("the ... button is painted");
        vcx.simulate_click(more.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        render_frame(vcx);
        assert!(
            bounds_of(vcx, &format!("{ctx}-menu-tree-copy-path")).is_some(),
            "the button opens the menu of the right click"
        );
    }

    #[gpui::test]
    async fn send_to_agent_asks_the_host_to_mention_the_file(cx: &mut TestAppContext) {
        use ui_kit::motion::testing::{reduced_motion_override, render_frame};
        use ui_kit::testing::bounds_of;
        let _r = reduced_motion_override(true);
        let p = project();
        let root = p.path().to_path_buf();
        let (_panel, vcx, events) = window_panel(cx, &root);
        let path = root.join("README.md");
        let ctx = format!("tree-ctx-{}", path.display());
        let row = bounds_of(vcx, &format!("tree-row-{}", path.display()))
            .expect("the README row is on screen");
        vcx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
        vcx.simulate_mouse_up(row.center(), MouseButton::Right, gpui::Modifiers::none());
        vcx.run_until_parked();
        render_frame(vcx);
        assert!(
            bounds_of(vcx, &format!("{ctx}-menu-tree-send-agent")).is_some(),
            "Enviar al agente is in the menu"
        );
        ui_kit::testing::click_id(vcx, &format!("{ctx}-menu-tree-send-agent"));
        assert_eq!(
            events.borrow().as_slice(),
            [ViewerEvent::SendToAgent {
                path,
                root: Some(root),
            }]
        );
    }

    #[gpui::test]
    async fn the_menu_opens_a_terminal_and_the_editor(cx: &mut TestAppContext) {
        use ui_kit::motion::testing::{reduced_motion_override, render_frame};
        use ui_kit::testing::{bounds_of, click_id};
        let _r = reduced_motion_override(true);
        let p = project();
        let root = p.path().to_path_buf();
        let (_panel, vcx, events) = window_panel(cx, &root);
        let readme = root.join("README.md");
        let ctx = format!("tree-ctx-{}", readme.display());
        let open = |vcx: &mut gpui::VisualTestContext| {
            let row = bounds_of(vcx, &format!("tree-row-{}", readme.display())).unwrap();
            vcx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.simulate_mouse_up(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.run_until_parked();
            render_frame(vcx);
        };
        open(vcx);
        for id in [
            "tree-copy-relative",
            "tree-copy-path",
            "tree-send-agent",
            "tree-open-terminal",
            "tree-reveal",
            "tree-open-editor",
        ] {
            assert!(
                bounds_of(vcx, &format!("{ctx}-menu-{id}")).is_some(),
                "{id} is in the menu"
            );
        }
        click_id(vcx, &format!("{ctx}-menu-tree-open-terminal"));
        assert_eq!(
            events.borrow().as_slice(),
            [ViewerEvent::OpenTerminalAt { dir: root.clone() }]
        );

        open(vcx);
        click_id(vcx, &format!("{ctx}-menu-tree-open-editor"));
        assert_eq!(
            events.borrow().last(),
            Some(&ViewerEvent::OpenInEditor {
                path: readme.clone(),
                line: None
            })
        );

        // A folder opens the terminal in itself and gets no editor row.
        let src = root.join("src");
        let src_row = bounds_of(vcx, &format!("tree-row-{}", src.display())).unwrap();
        vcx.simulate_mouse_down(
            src_row.center(),
            MouseButton::Right,
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            src_row.center(),
            MouseButton::Right,
            gpui::Modifiers::none(),
        );
        vcx.run_until_parked();
        render_frame(vcx);
        let src_ctx = format!("tree-ctx-{}", src.display());
        assert!(bounds_of(vcx, &format!("{src_ctx}-menu-tree-open-terminal")).is_some());
        assert!(bounds_of(vcx, &format!("{src_ctx}-menu-tree-open-editor")).is_none());
        click_id(vcx, &format!("{src_ctx}-menu-tree-open-terminal"));
        assert_eq!(
            events.borrow().last(),
            Some(&ViewerEvent::OpenTerminalAt { dir: src })
        );
    }

    #[gpui::test]
    async fn reveal_expands_only_the_ancestors_and_selects_the_file(cx: &mut TestAppContext) {
        let p = tempfile::tempdir().unwrap();
        fs::create_dir_all(p.path().join("src/inner")).unwrap();
        fs::create_dir_all(p.path().join("docs")).unwrap();
        fs::write(p.path().join("src/inner/deep.rs"), "x").unwrap();
        fs::write(p.path().join("docs/readme.md"), "x").unwrap();
        let root = p.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| FileTreePanel::new(ctx(&root), cx)));
        cx.executor().run_until_parked();
        let target = root.join("src/inner/deep.rs");
        panel.update(cx, |p, cx| p.reveal(&target, cx));
        cx.executor().run_until_parked();
        panel.read_with(cx, |p, _| {
            assert_eq!(p.selected.as_deref(), Some(target.as_path()));
            let tree = p.tree.as_ref().unwrap();
            let node = |path: &Path| tree.node(tree.find(path).unwrap()).unwrap();
            assert!(node(&root.join("src")).expanded);
            assert!(node(&root.join("src/inner")).expanded);
            assert!(
                !node(&root.join("docs")).expanded,
                "a sibling folder stays collapsed"
            );
        });
    }

    #[gpui::test]
    async fn files_offer_the_shell_actions_and_folders_do_not(cx: &mut TestAppContext) {
        use ui_kit::motion::testing::{reduced_motion_override, render_frame};
        use ui_kit::testing::bounds_of;
        let _r = reduced_motion_override(true);
        let p = project();
        let root = p.path().to_path_buf();
        let (_panel, vcx, _events) = window_panel(cx, &root);
        let right_click = |vcx: &mut gpui::VisualTestContext, path: &Path| {
            let row = bounds_of(vcx, &format!("tree-row-{}", path.display()))
                .expect("the row is on screen");
            vcx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.simulate_mouse_up(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.run_until_parked();
            render_frame(vcx);
        };
        // The markdown file gets the preview; the others the generic open-with rows.
        let readme = root.join("README.md");
        right_click(vcx, &readme);
        let ctx = format!("tree-ctx-{}", readme.display());
        for id in ["open-preview", "open-open-with", "open-default-app"] {
            assert!(
                bounds_of(vcx, &format!("{ctx}-menu-{id}")).is_some(),
                "{id} is in the file menu"
            );
        }
        assert!(bounds_of(vcx, &format!("{ctx}-menu-open-browser")).is_none());

        let src = root.join("src");
        right_click(vcx, &src);
        let ctx = format!("tree-ctx-{}", src.display());
        assert!(
            bounds_of(vcx, &format!("{ctx}-menu-open-open-with")).is_none(),
            "folders get no shell actions"
        );
    }

    #[gpui::test]
    async fn the_gitignore_menu_appears_only_in_git_roots_and_emits_the_mode(
        cx: &mut TestAppContext,
    ) {
        use ui_kit::motion::testing::{reduced_motion_override, render_frame};
        use ui_kit::testing::bounds_of;
        let _r = reduced_motion_override(true);
        // Without a `.git` entry the menu is not offered.
        let plain = project();
        let plain_root = plain.path().to_path_buf();
        let (_panel, vcx, _events) = window_panel(cx, &plain_root);
        let readme = plain_root.join("README.md");
        let ctx_id = format!("tree-ctx-{}", readme.display());
        let row = bounds_of(vcx, &format!("tree-row-{}", readme.display())).unwrap();
        vcx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
        vcx.simulate_mouse_up(row.center(), MouseButton::Right, gpui::Modifiers::none());
        vcx.run_until_parked();
        render_frame(vcx);
        assert!(bounds_of(vcx, &format!("{ctx_id}-menu-tree-gitignore-file")).is_none());

        // With it, the three modes are there and `Este archivo` emits the event.
        let p = project();
        fs::create_dir_all(p.path().join(".git")).unwrap();
        let root = p.path().to_path_buf();
        let (_panel, vcx, events) = window_panel(cx, &root);
        let readme = root.join("README.md");
        let ctx_id = format!("tree-ctx-{}", readme.display());
        let open = |vcx: &mut gpui::VisualTestContext| {
            let row = bounds_of(vcx, &format!("tree-row-{}", readme.display())).unwrap();
            vcx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.simulate_mouse_up(row.center(), MouseButton::Right, gpui::Modifiers::none());
            vcx.run_until_parked();
            render_frame(vcx);
        };
        open(vcx);
        for id in [
            "tree-gitignore-file",
            "tree-gitignore-folder",
            "tree-gitignore-ext",
        ] {
            assert!(
                bounds_of(vcx, &format!("{ctx_id}-menu-{id}")).is_some(),
                "{id} is in the menu"
            );
        }
        ui_kit::testing::click_id(vcx, &format!("{ctx_id}-menu-tree-gitignore-file"));
        assert_eq!(
            events.borrow().last(),
            Some(&ViewerEvent::AddToGitignore {
                path: readme.clone(),
                mode: GitignoreMode::File,
            })
        );
        // A folder row targets the folder itself.
        let src = root.join("src");
        let src_ctx = format!("tree-ctx-{}", src.display());
        let row = bounds_of(vcx, &format!("tree-row-{}", src.display())).unwrap();
        vcx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
        vcx.simulate_mouse_up(row.center(), MouseButton::Right, gpui::Modifiers::none());
        vcx.run_until_parked();
        render_frame(vcx);
        ui_kit::testing::click_id(vcx, &format!("{src_ctx}-menu-tree-gitignore-folder"));
        assert_eq!(
            events.borrow().last(),
            Some(&ViewerEvent::AddToGitignore {
                path: src,
                mode: GitignoreMode::Folder,
            })
        );

        // An ignored path shows "Ya ignorado" disabled instead of the three modes.
        let panel = cx.update(|cx| cx.new(|cx| FileTreePanel::new(ctx(&root), cx)));
        cx.executor().run_until_parked();
        panel.update(cx, |p, cx| p.set_ignored([readme.clone()].into(), cx));
        assert!(panel.read_with(cx, |p, _| p.ignored.contains(&readme)));
    }

    #[gpui::test]
    async fn git_marks_normalize(cx: &mut TestAppContext) {
        let p = project();
        let root = p.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| FileTreePanel::new(ctx(&root), cx)));
        panel.update(cx, |p, cx| {
            p.set_git_status(
                [(PathBuf::from("src/main.rs"), GitMark::Modified)].into(),
                cx,
            );
        });
        panel.read_with(cx, |p, _| {
            assert_eq!(
                p.marks.get(&root.join("src/main.rs")),
                Some(&GitMark::Modified)
            );
            assert!(p.dirty.contains(&root.join("src")));
        });
    }

    #[gpui::test]
    async fn toggle_ignored_lists_gitignored_entries_marked(cx: &mut TestAppContext) {
        let p = tempfile::tempdir().unwrap();
        fs::create_dir_all(p.path().join("target")).unwrap();
        fs::write(p.path().join("target/out.exe"), "x").unwrap();
        fs::write(p.path().join("debug.log"), "x").unwrap();
        fs::write(p.path().join("main.rs"), "x").unwrap();
        fs::write(p.path().join(".gitignore"), "target/\n*.log\n").unwrap();
        let root = p.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| FileTreePanel::new(ctx(&root), cx)));
        cx.executor().run_until_parked();
        // Off: the ignored entries are not listed.
        let names = |panel: &Entity<FileTreePanel>, cx: &mut TestAppContext| {
            panel.read_with(cx, |p, _| {
                let tree = p.tree.as_ref().unwrap();
                tree.rows()
                    .iter()
                    .filter_map(|&i| tree.node(i))
                    .map(|n| n.name.clone())
                    .collect::<Vec<_>>()
            })
        };
        assert!(!names(&panel, cx).contains(&"target".to_string()));
        // On: they are listed and flagged, while the visible ones are not.
        panel.update(cx, |p, cx| p.toggle_ignored(cx));
        cx.executor().run_until_parked();
        panel.read_with(cx, |p, _| {
            let tree = p.tree.as_ref().unwrap();
            let node = |name: &str| {
                let i = tree
                    .rows()
                    .iter()
                    .copied()
                    .find(|&i| tree.node(i).is_some_and(|n| n.name == name))
                    .unwrap();
                tree.node(i).unwrap()
            };
            assert!(node("target").ignored);
            assert!(node("debug.log").ignored);
            assert!(!node("main.rs").ignored);
            assert!(!node(".gitignore").ignored);
        });
    }

    #[gpui::test]
    async fn retarget_to_another_root_resets_the_tree(cx: &mut TestAppContext) {
        let a = project();
        let b = tempfile::tempdir().unwrap();
        fs::write(b.path().join("only.txt"), "x").unwrap();
        let panel = cx.update(|cx| cx.new(|cx| FileTreePanel::new(ctx(a.path()), cx)));
        cx.executor().run_until_parked();
        panel.update(cx, |p, cx| p.retarget(ctx(b.path()), cx));
        cx.executor().run_until_parked();
        let rows = panel.read_with(cx, |p, _| p.tree.as_ref().map(FileTree::len));
        assert_eq!(rows, Some(1));
        assert_eq!(
            panel.read_with(cx, |p, _| p.root().map(Path::to_path_buf)),
            Some(b.path().to_path_buf())
        );
    }

    #[gpui::test]
    async fn inline_new_file_creates_nested_folders_and_opens_it(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};
        let p = project();
        let root = p.path().to_path_buf();
        let (panel, vcx, events) = window_panel(cx, &root);
        panel.update_in(vcx, |p, window, cx| {
            p.begin_new_file(root.join("src"), window, cx)
        });
        vcx.run_until_parked();
        type_text(vcx, "sub/dir/a.txt");
        vcx.run_until_parked();
        press(vcx, "enter");
        vcx.run_until_parked();
        let created = root.join("src/sub/dir/a.txt");
        assert!(created.is_file(), "the file and its folders exist");
        assert_eq!(
            events.borrow().last(),
            Some(&ViewerEvent::OpenFile {
                path: created.clone()
            })
        );
        assert_eq!(selected(&panel, vcx), Some(created));
        assert!(panel.read_with(vcx, |p, _| p.inline_edit.is_none()));
    }

    #[gpui::test]
    async fn inline_rename_refuses_to_clobber_and_esc_cancels(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};
        let p = project();
        let root = p.path().to_path_buf();
        let (panel, vcx, _events) = window_panel(cx, &root);
        let readme = root.join("README.md");
        panel.update_in(vcx, |p, window, cx| {
            p.begin_rename(readme.clone(), window, cx)
        });
        vcx.run_until_parked();
        type_text(vcx, "src");
        press(vcx, "enter");
        vcx.run_until_parked();
        assert!(readme.exists(), "nothing was overwritten");
        assert!(
            panel.read_with(vcx, |p, _| p.inline_edit.as_ref().is_some_and(|e| e.error.is_some())),
            "the collision is shown inline"
        );
        press(vcx, "escape");
        assert!(panel.read_with(vcx, |p, _| p.inline_edit.is_none()));

        panel.update_in(vcx, |p, window, cx| {
            p.begin_rename(readme.clone(), window, cx)
        });
        vcx.run_until_parked();
        type_text(vcx, "LEEME.md");
        press(vcx, "enter");
        vcx.run_until_parked();
        let renamed = root.join("LEEME.md");
        assert!(renamed.is_file());
        assert!(!readme.exists());
        assert_eq!(selected(&panel, vcx), Some(renamed));
    }

    #[gpui::test]
    async fn delete_asks_first_and_then_removes_the_entry(cx: &mut TestAppContext) {
        use ui_kit::motion::testing::render_frame;
        use ui_kit::testing::click_id;
        let _r = ui_kit::motion::testing::reduced_motion_override(true);
        let p = project();
        let root = p.path().to_path_buf();
        let (panel, vcx, _events) = window_panel(cx, &root);
        let src = root.join("src");
        panel.update_in(vcx, |p, _, cx| p.request_delete(src.clone(), cx));
        vcx.run_until_parked();
        render_frame(vcx);
        assert!(src.exists(), "nothing is removed before confirming");
        assert!(panel.read_with(vcx, |p, _| p.delete_confirm.is_some()));
        click_id(vcx, "tree-delete-confirm");
        vcx.run_until_parked();
        assert!(!src.exists(), "the folder and its content are gone");
        assert!(panel.read_with(vcx, |p, _| p.delete_confirm.is_none()));
    }
}
