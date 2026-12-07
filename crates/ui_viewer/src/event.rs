//! What the viewer panels tell the host. The host decides what to do (open a tab, spawn the editor,
//! start a grammar download): the panels never reach outside themselves.

use std::path::PathBuf;

/// What the user chose in "Añadir a .gitignore ▸" of the tree. The host turns it into a
/// `git_svc::gitignore::add` call (the viewer stays free of git dependencies).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitignoreMode {
    /// `/relative/path`: that exact file.
    File,
    /// `/relative/folder/`: everything under that folder.
    Folder,
    /// `*.ext`: every file with that extension.
    Extension,
}

/// Emitted (through gpui's `EventEmitter`) by [`crate::FileTreePanel`], [`crate::FileViewer`] and
/// [`crate::AgentTouchesView`]. The providers also accept an `on_event` callback so the host does not
/// need to downcast the built `AnyView`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerEvent {
    /// A file was activated in the tree: open it in a viewer tab.
    OpenFile { path: PathBuf },
    /// A search hit was activated: open the file in a viewer tab scrolled to `line` (1-based).
    /// The `Marco de búsqueda` panel emits this for a click / Enter on a result.
    OpenFileAt { path: PathBuf, line: u32 },
    /// A file was activated in the "what did the agent touch" list: open it in diff mode against
    /// `base` (a checkpoint commit) or HEAD when `None`.
    OpenDiff { path: PathBuf, base: Option<String> },
    /// "Abrir en editor": hand the file to VS Code / `$EDITOR`. `line` is 1-based.
    OpenInEditor { path: PathBuf, line: Option<usize> },
    /// The viewer's light editor saved `path`. The host refreshes the tree / any cached view of the
    /// file; the viewer itself has already re-read the file and is back in read-only mode.
    Saved { path: PathBuf },
    /// "Enviar al agente" on a tree row: the host mentions `path` (`@relative/path`) in the active
    /// chat's composer, or opens a new chat in `root` (the tree's project) when none is open.
    SendToAgent {
        path: PathBuf,
        root: Option<PathBuf>,
    },
    /// "Enviar al agente" on a text selection of the viewer: the host quotes it in the active
    /// chat's composer as `@relative/path:first-last` followed by `text`. `lines` is 1-based and
    /// inclusive; `root` is the viewer's project root (for the relative `@` path).
    SendSelection {
        path: PathBuf,
        lines: (u32, u32),
        text: String,
        root: Option<PathBuf>,
    },
    /// "Enviar a nota": the host appends the selection to a note. `lines` is 1-based and inclusive.
    SendToNote {
        path: PathBuf,
        lines: (u32, u32),
        text: String,
    },
    /// "Buscar en el proyecto": the host runs a project-wide search for `text`.
    SearchText { text: String },
    /// "Abrir terminal aquí" on a tree row: the host opens a terminal tab in `dir`.
    OpenTerminalAt { dir: PathBuf },
    /// "Revelar archivo activo": the host calls [`crate::FileTreeProvider::reveal`] with the
    /// viewer's path (the tree itself does not know which tab is in front).
    RevealActive,
    /// "Instala el plugin de ...": the host downloads the grammar plugin `id` (see PLAN section 18).
    InstallGrammar { id: String },
    /// "Añadir a .gitignore": the host writes `path` into the root's `.gitignore` with `mode`
    /// (`git_svc::gitignore::add`). `path` is the row itself; for a file, `Folder` means its parent.
    AddToGitignore { path: PathBuf, mode: GitignoreMode },
    /// A panel action failed and the host should surface it as a hint / toast.
    Hint { message: String },
}
