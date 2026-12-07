//! Quick open (`Ctrl+P`): type a file name of the selected project and open it in the viewer.
//!
//! It reuses the command palette ([`ui_palette`]) instead of drawing a second overlay: `Ctrl+P`
//! puts the palette in **file mode** — its `>` scope ([`Scope::Actions`]) is served by
//! [`FilesSource`] and the sources that also answer in that scope (`git`, the layout presets) are
//! taken out until the palette closes. The other prefix scopes (`#`, `@`, `!`, `$`) keep working,
//! so switching scope with `Tab` leaves file mode exactly like it leaves any other scope.
//!
//! * The project root is the selected project, else the active tab's folder.
//! * Listing walks the project on the palette's background executor through
//!   [`ui_viewer::filter_files`] (which honours `.gitignore` and is capped by its own
//!   `MAX_HITS`), so the UI thread never touches the disk. Hats are re-ranked with the palette's
//!   own fuzzy [`Matcher`].
//! * The last files opened in this session (in memory, [`RECENT_LIMIT`]) are shown first while
//!   the query is empty.
//! * `ruta:linea` (`src/main.rs:42`) jumps to that line.
//! * `Enter` opens the file in the viewer (the same preview path as a click in the file tree);
//!   `Ctrl+Enter` hands it to the external editor (`[git] external_editor`, VS Code by default).
//!
//! The palette executes nothing: the items carry a [`crate::palette::id::QUICK_OPEN_PREFIX`]
//! action and the shell's dispatch opens the target (`open_quick_open_target`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui::{App, Context, Window, actions};
use ui_kit::Icon;
use ui_palette::{
    ItemAction, Matcher, Needle, PaletteEvent, PaletteItem, PaletteSource, Scope, SourceQuery,
};

use super::AppShell;

actions!(
    quick_open,
    [
        /// `Ctrl+P`: opens the palette in file mode.
        QuickOpen,
    ]
);

/// Files remembered as recently opened in this session.
pub const RECENT_LIMIT: usize = 20;
/// Extra score a recent file gets while the user types (it still has to match).
const RECENT_BONUS: f32 = 0.5;

/// The files opened through quick open, newest first. Session memory only (the palette is the
/// only writer, on the UI thread).
static RECENT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Whether the palette is currently in file mode (so closing it puts the `>` sources back).
static FILE_MODE: AtomicBool = AtomicBool::new(false);

/// Puts `path` at the front of the session's recent files (deduplicated, capped).
pub fn remember(path: &Path) {
    if let Ok(mut g) = RECENT.lock() {
        g.retain(|p| p != path);
        g.insert(0, path.to_path_buf());
        g.truncate(RECENT_LIMIT);
    }
}

fn recent_files() -> Vec<PathBuf> {
    RECENT.lock().map(|g| g.clone()).unwrap_or_default()
}

/// The project root quick open searches: the selected project if there is one, else the active
/// tab's working directory.
pub fn choose_root(selected: Option<PathBuf>, cwd: Option<PathBuf>) -> Option<PathBuf> {
    selected
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| cwd.filter(|p| !p.as_os_str().is_empty()))
}

/// Splits `ruta:linea` into the path to search and the (1-based) line, if the last `:` segment is
/// a positive number. Drive letters (`C:\x`) and words with `:` are left alone.
pub fn parse_target(input: &str) -> (String, Option<usize>) {
    let input = input.trim();
    match input.rsplit_once(':') {
        Some((path, digits))
            if !path.trim().is_empty()
                && !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit()) =>
        {
            match digits.parse::<usize>() {
                Ok(n) if n > 0 => (path.trim().to_string(), Some(n)),
                _ => (input.to_string(), None),
            }
        }
        _ => (input.to_string(), None),
    }
}

/// The `PaletteEvent::Action` id of a file the user picked. `editor`: `Ctrl+Enter`.
fn action_payload(editor: bool, line: Option<usize>, path: &Path) -> String {
    format!(
        "{}{}\t{}\t{}",
        crate::palette::id::QUICK_OPEN_PREFIX,
        if editor { 'e' } else { 'v' },
        line.unwrap_or(0),
        path.display()
    )
}

/// [`action_payload`]'s inverse: `(editor, line, path)`.
pub fn parse_action_target(target: &str) -> Option<(bool, Option<usize>, PathBuf)> {
    let mut parts = target.splitn(3, '\t');
    let editor = match parts.next()? {
        "e" => true,
        "v" => false,
        _ => return None,
    };
    let line = parts.next()?.parse::<usize>().ok().filter(|n| *n > 0);
    let path = parts.next()?;
    (!path.is_empty()).then(|| (editor, line, PathBuf::from(path)))
}

fn rel_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| rel_of(Path::new(""), path))
}

/// The relative folder of a hit (the file's parent, in forward slashes); empty for a top-level
/// file.
fn folder_of(rel: &str) -> String {
    match rel.rfind('/') {
        Some(ix) if ix > 0 => rel[..ix].to_string(),
        _ => String::new(),
    }
}

/// A file quick open can show, with its ranking score.
#[derive(Clone, Debug, PartialEq)]
struct RankedFile {
    path: PathBuf,
    name: String,
    rel: String,
    score: f32,
    recent: bool,
}

/// Ranks the candidates for `text` (already without a `:line` suffix): recents first while it is
/// empty; otherwise the fuzzy score of the name and the relative path, with a small boost for a
/// recent file. Pure (the walk happened before, in [`FilesSource::query`]) so it is unit-tested.
fn rank_files(
    root: &Path,
    text: &str,
    recents: &[PathBuf],
    hits: Vec<ui_viewer::FilterHit>,
    limit: usize,
) -> Vec<RankedFile> {
    let limit = limit.max(1);
    if text.trim().is_empty() {
        let mut out = Vec::new();
        for (i, path) in recents.iter().take(RECENT_LIMIT).enumerate() {
            if out.iter().any(|r: &RankedFile| r.path == *path) {
                continue;
            }
            out.push(RankedFile {
                name: name_of(path),
                rel: rel_of(root, path),
                score: 1.0 - i as f32 * 1e-3,
                recent: true,
                path: path.clone(),
            });
        }
        // First run (no recents yet): at least the project's top-level files, so the palette is
        // not empty before the user types. The full walk only happens with a query.
        for (i, hit) in hits.into_iter().enumerate() {
            if out.iter().any(|r| r.path == hit.path) {
                continue;
            }
            out.push(RankedFile {
                path: hit.path,
                name: hit.name,
                rel: hit.rel,
                score: 0.5 - i as f32 * 1e-3,
                recent: false,
            });
        }
        out.truncate(limit);
        return out;
    }

    let needle = Needle::new(text);
    let mut matcher = Matcher::new();
    // path -> (row, index in `recents` when it is one)
    let mut by_path: HashMap<PathBuf, (RankedFile, Option<usize>)> = HashMap::new();
    for hit in hits {
        by_path.entry(hit.path.clone()).or_insert((
            RankedFile {
                path: hit.path,
                name: hit.name,
                rel: hit.rel,
                score: 0.0,
                recent: false,
            },
            None,
        ));
    }
    for (i, path) in recents.iter().enumerate() {
        match by_path.get_mut(path) {
            Some((_, slot)) => *slot = Some(i),
            None => {
                by_path.insert(
                    path.clone(),
                    (
                        RankedFile {
                            path: path.clone(),
                            name: name_of(path),
                            rel: rel_of(root, path),
                            score: 0.0,
                            recent: false,
                        },
                        Some(i),
                    ),
                );
            }
        }
    }

    let mut out = Vec::new();
    for (row, recent) in by_path.into_values() {
        let Some(mut score) = matcher.score(&needle, &[(&row.name, 1.0), (&row.rel, 0.7)]) else {
            continue;
        };
        if let Some(i) = recent {
            score += RECENT_BONUS + (recents.len() - i) as f32 * 1e-3;
        }
        out.push(RankedFile {
            recent: recent.is_some(),
            score,
            ..row
        });
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.rel.cmp(&b.rel)));
    out.truncate(limit);
    out
}

/// The palette source that answers `>` in file mode. Registered with the id `actions` so it
/// replaces the host actions for as long as quick open is up (the shell puts them back when the
/// palette closes).
pub struct FilesSource {
    root: Option<PathBuf>,
}

impl FilesSource {
    pub fn new(root: Option<PathBuf>) -> Self {
        Self { root }
    }
}

impl PaletteSource for FilesSource {
    fn id(&self) -> &'static str {
        "actions"
    }

    fn title(&self) -> &'static str {
        "Archivos"
    }

    fn scopes(&self) -> &'static [Scope] {
        &[Scope::Actions]
    }

    fn order(&self) -> u8 {
        5
    }

    fn empty_limit(&self) -> usize {
        4
    }

    fn query(&self, q: &SourceQuery<'_>) -> Vec<PaletteItem> {
        if q.cancel.is_cancelled() {
            return Vec::new();
        }
        let (wanted, line) = parse_target(q.text);
        let root = self.root.clone().unwrap_or_default();
        let hits = match self.root.as_deref() {
            Some(root) if wanted.trim().is_empty() => ui_viewer::list_dir(root, true)
                .into_iter()
                .filter(|e| !e.is_dir && e.is_real())
                .map(|e| ui_viewer::FilterHit {
                    path: root.join(&e.name),
                    rel: e.name.clone(),
                    name: e.name,
                    in_name: true,
                })
                .collect(),
            Some(root) => ui_viewer::filter_files(root, &wanted, true),
            None => Vec::new(),
        };
        if q.cancel.is_cancelled() {
            return Vec::new();
        }
        let ranked = rank_files(&root, &wanted, &recent_files(), hits, q.limit);
        ranked
            .into_iter()
            .map(|r| {
                let mut meta = String::new();
                if r.recent {
                    meta.push_str("reciente");
                }
                if let Some(l) = line {
                    if !meta.is_empty() {
                        meta.push_str(" · ");
                    }
                    meta.push_str(&format!("línea {l}"));
                }
                let mut item = PaletteItem::new(
                    format!("quickopen:{}", r.path.display()),
                    r.name,
                    ItemAction::emit(
                        "Abrir",
                        PaletteEvent::Action(action_payload(false, line, &r.path).into()),
                    ),
                )
                .icon(Icon::Files)
                .score(r.score)
                .alt(ItemAction::emit(
                    "Abrir en el editor",
                    PaletteEvent::Action(action_payload(true, line, &r.path).into()),
                ));
                let folder = folder_of(&r.rel);
                if !folder.is_empty() {
                    item = item.subtitle(folder);
                }
                if !meta.is_empty() {
                    item = item.meta(meta);
                }
                item
            })
            .collect()
    }
}

impl AppShell {
    /// `Ctrl+P`: opens the palette narrowed to the files of the selected project (or the active
    /// tab's folder) and serves its `>` scope with [`FilesSource`].
    pub(super) fn open_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.active_info(cx);
        let root = choose_root(self.projects.selected.clone(), self.active_cwd(cx));
        let ctx = ui_palette::OpenContext {
            cwd: info.as_ref().and_then(|i| i.cwd.clone()),
            project_root: info.and_then(|i| i.project_root),
            tabs: self.infos(cx),
            active_tab: self.active_id(),
            // `>`: only the sources that answer in the actions scope run; `FilesSource` took the
            // host actions' place, so they are the files.
            initial: ">".to_string(),
        };
        let source = FilesSource::new(root);
        FILE_MODE.store(true, Ordering::Relaxed);
        self.palette.update(cx, |p, cx| {
            // The other two sources of the `>` scope would list git commands and layout presets.
            p.remove_source("git");
            p.remove_source("presets");
            p.set_source(Arc::new(source));
            p.open(ctx, window, cx);
        });
    }

    /// The palette closed: if it was in file mode, put the `>` scope back to the host actions,
    /// the git commands and the presets. Normal closes leave the sources alone.
    pub(super) fn restore_palette_sources_if_file_mode(&mut self, cx: &mut Context<Self>) {
        if !FILE_MODE.swap(false, Ordering::Relaxed) {
            return;
        }
        self.restore_palette_sources(cx);
    }

    /// Puts the palette's `>` scope back to the host actions, the git commands and the presets.
    pub(super) fn restore_palette_sources(&mut self, cx: &mut Context<Self>) {
        let actions =
            crate::palette::palette_actions_for(&self.config.panels, &self.config.keybindings, cx);
        let custom: Vec<String> = self
            .config
            .layout
            .custom_presets
            .iter()
            .map(|c| c.name.clone())
            .collect();
        self.palette.update(cx, |p, _| {
            p.set_source(Arc::new(ui_palette::ActionsSource::new(actions)));
            p.set_source(Arc::new(ui_palette::GitSource));
            p.set_source(Arc::new(ui_palette::PresetsSource::new(custom)));
        });
    }

    /// A file picked in quick open: `Enter` opens it in the viewer (like a click in the tree),
    /// `Ctrl+Enter` in the external editor.
    pub(super) fn open_quick_open_target(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((editor, line, path)) = parse_action_target(target) else {
            log::warn!("[quick_open] bad target {target:?}");
            return;
        };
        remember(&path);
        if editor {
            self.open_in_external_editor(path, line, cx);
        } else {
            self.open_viewer_as(path, line, false, None, true, window, cx);
        }
    }
}

/// Installs the `Ctrl+P` binding and its window-level handler once per app. Called from
/// [`crate::keybindings::bind_static`] (the chord is not rebindable from Ajustes like the catalog
/// ones).
pub fn install(cx: &mut App) {
    struct Installed;
    impl gpui::Global for Installed {}
    if cx.try_global::<Installed>().is_some() {
        return;
    }
    cx.set_global(Installed);
    cx.bind_keys([gpui::KeyBinding::new("ctrl-p", QuickOpen, None)]);
    cx.on_action(|_: &QuickOpen, cx| {
        let Some(handle) = cx.active_window() else {
            return;
        };
        let _ = handle.update(cx, |root, window, cx| {
            if let Ok(shell) = root.downcast::<AppShell>() {
                shell.update(cx, |shell, cx| shell.open_quick_open(window, cx));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ui_viewer::FilterHit;

    #[test]
    fn route_line_parsing() {
        let table = [
            ("src/main.rs", ("src/main.rs", None)),
            ("src/main.rs:42", ("src/main.rs", Some(42))),
            (r"C:\repo\a.rs:7", (r"C:\repo\a.rs", Some(7))),
            (r"C:\repo\a.rs", (r"C:\repo\a.rs", None)),
            ("foo:bar", ("foo:bar", None)),
            ("foo:0", ("foo:0", None)),
            ("foo:", ("foo:", None)),
            (":12", (":12", None)),
            ("  app.rs:3  ", ("app.rs", Some(3))),
        ];
        for (input, want) in table {
            assert_eq!(
                parse_target(input),
                (want.0.to_string(), want.1),
                "input {input:?}"
            );
        }
    }

    #[test]
    fn root_is_the_selected_project_else_the_active_cwd() {
        let sel = Some(PathBuf::from(r"C:\proj"));
        let cwd = Some(PathBuf::from(r"C:\proj\src"));
        assert_eq!(choose_root(sel.clone(), cwd.clone()), sel);
        assert_eq!(choose_root(None, cwd.clone()), cwd);
        assert_eq!(choose_root(Some(PathBuf::new()), cwd.clone()), cwd);
        assert_eq!(choose_root(None, None), None);
    }

    #[test]
    fn empty_query_lists_recents_in_order() {
        let root = Path::new(r"C:\proj");
        let recents = vec![
            PathBuf::from(r"C:\proj\src\b.rs"),
            PathBuf::from(r"C:\proj\README.md"),
        ];
        let got = rank_files(root, "", &recents, Vec::new(), 10);
        let names: Vec<&str> = got.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["b.rs", "README.md"]);
        assert!(got.iter().all(|r| r.recent));
        assert_eq!(got[0].rel, "src/b.rs");
    }

    #[test]
    fn typed_query_ranks_fuzzy_matches_and_boosts_recents() {
        let root = Path::new("C:/proj");
        let hit = |rel: &str, name: &str| FilterHit {
            path: root.join(rel.replace('/', "\\")),
            rel: rel.to_string(),
            name: name.to_string(),
            in_name: true,
        };
        let hits = vec![
            hit("src/quick_open.rs", "quick_open.rs"),
            hit("src/main.rs", "main.rs"),
            hit("docs/quick-open.md", "quick-open.md"),
        ];
        // `qo` is a fuzzy subsequence of both `quick_open.rs` and `quick-open.md`.
        let recents = vec![root.join("docs").join("quick-open.md")];
        let got = rank_files(root, "qo", &recents, hits, 10);
        assert_eq!(got[0].name, "quick-open.md", "recent wins the tie");
        assert!(got[0].recent);
        assert!(got.iter().any(|r| r.name == "quick_open.rs"));
        assert!(!got.iter().any(|r| r.name == "main.rs"), "no match, no row");

        // Per-token fuzzy: `qo rs` still finds `quick_open.rs`.
        let got = rank_files(
            root,
            "qo rs",
            &[],
            vec![hit("src/quick_open.rs", "quick_open.rs")],
            10,
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "quick_open.rs");
    }

    #[test]
    fn action_payload_roundtrips() {
        let path = Path::new(r"C:\proj\src\a.rs");
        for editor in [false, true] {
            for line in [None, Some(7)] {
                let payload = action_payload(editor, line, path);
                let inner = payload
                    .strip_prefix(crate::palette::id::QUICK_OPEN_PREFIX)
                    .expect("prefix");
                assert_eq!(
                    parse_action_target(inner),
                    Some((editor, line, path.to_path_buf()))
                );
            }
        }
        assert_eq!(parse_action_target("x\t0\tC:\\a"), None);
        assert_eq!(parse_action_target("v\t0\t"), None);
    }

    #[test]
    fn source_walks_the_project_and_respects_gitignore() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        std::fs::write(root.join(".gitignore"), "*.log\n").expect("gitignore");
        std::fs::write(root.join("src").join("main.rs"), "x").expect("file");
        std::fs::write(root.join("debug.log"), "x").expect("file");

        let source = FilesSource::new(Some(root.to_path_buf()));
        let ctx = ui_palette::SourceCtx::default();
        let cancel = ui_palette::Cancel::new();
        let q = SourceQuery {
            text: "main",
            scope: Scope::Actions,
            limit: 10,
            ctx: &ctx,
            cancel: &cancel,
        };
        let items = source.query(&q);
        assert!(
            items.iter().any(|i| i.title.as_ref() == "main.rs"),
            "{:?}",
            items.iter().map(|i| i.title.clone()).collect::<Vec<_>>()
        );
        let q = SourceQuery {
            text: "log",
            scope: Scope::Actions,
            limit: 10,
            ctx: &ctx,
            cancel: &cancel,
        };
        assert!(
            source
                .query(&q)
                .iter()
                .all(|i| i.title.as_ref() != "debug.log"),
            "ignored files stay out"
        );
    }
}
