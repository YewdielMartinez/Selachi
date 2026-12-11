//! The thin bar under a chat thread's header: branch, worktree, files changed, cost and elapsed
//! time, plus "Crear PR" and (for worktree threads) "Fusionar".
//!
//! Nothing here polls. The branch comes from the record the view already keeps; the `+/-` summary
//! is read once per thread revision (`updated_ms`, which moves when a turn ends) on the background
//! executor; `gh` / remote availability is resolved once per folder. Both write to small caches
//! and repaint. The two writes (`gh pr create --fill`, `git merge --no-edit`) are only ever run
//! after an inline confirmation that shows the exact command.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chat_core::now_ms;
use git_svc::{Repo, WorkingTreeStat};
use gpui::{AnyElement, Context, IntoElement, SharedString, div, prelude::*, px};
use theme::{Radius, Theme};
use ui_kit::{GhostButton, Icon, icon};

use crate::chat_view::ChatView;
use crate::util::project_name;

/// Everything the bar paints, gathered by the view at the hook site (it owns the fields).
pub(crate) struct BarData {
    pub theme: Theme,
    pub thread: Option<i64>,
    pub branch: Option<String>,
    pub worktree: Option<PathBuf>,
    pub cwd: PathBuf,
    /// Thread record revision: the `+/-` cache is refreshed only when it moves (turn end).
    pub updated_ms: i64,
    pub created_ms: i64,
    /// The header's cost label `(text, tooltip)`.
    pub cost: Option<(String, String)>,
}

/// `+/-` totals shown by the bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    pub binary: u32,
}

impl From<WorkingTreeStat> for Changes {
    fn from(s: WorkingTreeStat) -> Self {
        Self {
            files: s.files,
            added: s.added,
            removed: s.removed,
            binary: s.binary,
        }
    }
}

/// Totals of a `git diff --numstat -z` buffer (pure; the parsing tests use it).
#[cfg(test)]
pub(crate) fn parse_changes(bytes: &[u8]) -> Changes {
    git_svc::summarize_numstat(bytes).into()
}

/// The exact command "Crear PR" would run (shown in the confirmation).
pub(crate) fn pr_command() -> Vec<String> {
    git_svc::pr_create_fill_argv()
}

/// The exact command "Fusionar" would run (shown in the confirmation).
pub(crate) fn merge_command(branch: &str) -> Vec<String> {
    git_svc::merge_argv(branch)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RepoEnv {
    ready: bool,
    gh: bool,
    remote: bool,
}

#[derive(Clone, Debug)]
enum Pending {
    Pr {
        cwd: PathBuf,
    },
    Merge {
        main: PathBuf,
        branch: String,
    },
}

fn changes_cache() -> &'static Mutex<HashMap<i64, (i64, Changes)>> {
    static C: OnceLock<Mutex<HashMap<i64, (i64, Changes)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn changes_asked() -> &'static Mutex<HashSet<i64>> {
    static C: OnceLock<Mutex<HashSet<i64>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashSet::new()))
}

fn env_cache() -> &'static Mutex<HashMap<String, RepoEnv>> {
    static C: OnceLock<Mutex<HashMap<String, RepoEnv>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn env_asked() -> &'static Mutex<HashSet<String>> {
    static C: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashSet::new()))
}

fn gh_cache() -> &'static Mutex<Option<bool>> {
    static C: OnceLock<Mutex<Option<bool>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

fn pending() -> &'static Mutex<HashMap<i64, Pending>> {
    static C: OnceLock<Mutex<HashMap<i64, Pending>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cwd_key(cwd: &Path) -> String {
    cwd.to_string_lossy().to_string()
}

/// Reads the `+/-` summary once per `(thread, revision)` on the background executor.
fn ensure_changes(id: i64, cwd: PathBuf, updated_ms: i64, cx: &mut Context<ChatView>) {
    if changes_cache()
        .lock()
        .map(|c| c.get(&id).is_some_and(|(rev, _)| *rev == updated_ms))
        .unwrap_or(false)
    {
        return;
    }
    let mut asked = match changes_asked().lock() {
        Ok(a) => a,
        Err(p) => p.into_inner(),
    };
    if !asked.insert(id) {
        return;
    }
    drop(asked);
    let task = cx.background_spawn(async move {
        Repo::discover(&cwd)
            .ok()
            .flatten()
            .and_then(|repo| repo.working_tree_stat().ok())
            .map(Changes::from)
    });
    cx.spawn(async move |this, cx| {
        let stat = task.await;
        if let Ok(mut asked) = changes_asked().lock() {
            asked.remove(&id);
        }
        let Some(stat) = stat else { return };
        if let Ok(mut cache) = changes_cache().lock() {
            if cache.len() > 128 {
                cache.clear();
            }
            cache.insert(id, (updated_ms, stat));
        }
        let _ = this.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

/// Resolves `gh` availability and whether the folder has a remote, once per folder.
fn ensure_env(cwd: PathBuf, cx: &mut Context<ChatView>) {
    let key = cwd_key(&cwd);
    if env_cache()
        .lock()
        .map(|c| c.contains_key(&key))
        .unwrap_or(false)
    {
        return;
    }
    let mut asked = match env_asked().lock() {
        Ok(a) => a,
        Err(p) => p.into_inner(),
    };
    if !asked.insert(key.clone()) {
        return;
    }
    drop(asked);
    let known_gh = *gh_cache().lock().unwrap_or_else(|p| p.into_inner());
    let probe = cwd;
    let task = cx.background_spawn(async move {
        let gh = match known_gh {
            Some(v) => v,
            None => git_svc::gh_available(),
        };
        let remote = Repo::discover(&probe)
            .ok()
            .flatten()
            .map(|repo| repo.has_remote().unwrap_or(false))
            .unwrap_or(false);
        (gh, remote)
    });
    cx.spawn(async move |this, cx| {
        let (gh, remote) = task.await;
        if let Ok(mut g) = gh_cache().lock() {
            *g = Some(gh);
        }
        if let Ok(mut asked) = env_asked().lock() {
            asked.remove(&key);
        }
        if let Ok(mut cache) = env_cache().lock() {
            cache.insert(
                key,
                RepoEnv {
                    ready: true,
                    gh,
                    remote,
                },
            );
        }
        let _ = this.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

fn run_pending(id: i64, cx: &mut Context<ChatView>) {
    let Some(p) = pending().lock().map(|mut p| p.remove(&id)).unwrap_or(None) else {
        return;
    };
    let task = cx.background_spawn(async move {
        match p {
            Pending::Pr { cwd } => {
                git_svc::create_pr_fill(&cwd).map(|url| format!("PR creado: {url}"))
            }
            Pending::Merge { main, branch } => git_svc::merge_branch(&main, &branch)
                .map(|_| format!("Fusionado: {branch}"))
                .map_err(|e| e.to_string()),
        }
    });
    cx.spawn(async move |this, cx| {
        let res = task.await;
        let _ = this.update(cx, |view, cx| {
            match res {
                Ok(msg) => view.show_toast(msg, false, cx),
                Err(e) => view.show_toast(format!("No se pudo: {e}"), true, cx),
            }
            cx.notify();
        });
    })
    .detach();
}

fn confirm_row(pending: &Pending, theme: &Theme) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    let (question, argv) = match pending {
        Pending::Pr { .. } => (
            "¿Crear el PR de esta rama?".to_string(),
            pr_command().join(" "),
        ),
        Pending::Merge { main, branch } => {
            let base = crate::util::read_branch(main).unwrap_or_else(|| "la rama base".to_string());
            (
                format!("¿Fusionar «{branch}» en «{base}»?"),
                merge_command(branch).join(" "),
            )
        }
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.text)
                .child(SharedString::from(question)),
        )
        .child(
            div()
                .text_size(px(ty.ui_size_xs))
                .text_color(c.muted)
                .child(SharedString::from(argv)),
        )
        .into_any_element()
}

/// The bar. Renders nothing for drafts (no thread) or a view without a folder.
pub(crate) fn thread_bar(data: BarData, cx: &mut Context<ChatView>) -> AnyElement {
    let Some(id) = data.thread else {
        return div().into_any_element();
    };
    if data.cwd.as_os_str().is_empty() {
        return div().into_any_element();
    }
    ensure_changes(id, data.cwd.clone(), data.updated_ms, cx);
    ensure_env(data.cwd.clone(), cx);

    let theme = data.theme;
    let c = theme.colors;
    let ty = theme.typography;
    let changes = changes_cache()
        .lock()
        .ok()
        .and_then(|c| c.get(&id).copied())
        .map(|(_, s)| s)
        .unwrap_or_default();
    let env = env_cache()
        .lock()
        .ok()
        .and_then(|c| c.get(&cwd_key(&data.cwd)).copied())
        .unwrap_or_default();

    let mut left = div()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0));
    if let Some(branch) = &data.branch {
        left = left.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(icon(Icon::GitBranch, 13.0, c.muted))
                .child(SharedString::from(branch.clone())),
        );
    }
    if let Some(worktree) = &data.worktree {
        left = left.child(
            div()
                .id("status-worktree")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .tooltip(ui_kit::Tooltip::text(
                    &theme,
                    worktree.display().to_string(),
                ))
                .child(icon(Icon::Folder, 13.0, c.muted))
                .child(SharedString::from(project_name(worktree))),
        );
    }
    if changes.files > 0 {
        left = left.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(SharedString::from(format!(
                    "{} archivo{}",
                    changes.files,
                    if changes.files == 1 { "" } else { "s" }
                )))
                .child(
                    div()
                        .text_color(c.success)
                        .child(SharedString::from(format!("+{}", changes.added))),
                )
                .child(
                    div()
                        .text_color(c.error)
                        .child(SharedString::from(format!("−{}", changes.removed))),
                )
                .when(changes.binary > 0, |d| {
                    d.child(
                        div()
                            .text_color(c.muted)
                            .child(SharedString::from(format!("{} bin", changes.binary))),
                    )
                }),
        );
    }
    if let Some((text, tip)) = &data.cost {
        left = left.child(
            div()
                .id("status-cost")
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .tooltip(ui_kit::Tooltip::text(&theme, tip.clone()))
                .child(SharedString::from(text.clone())),
        );
    }
    let secs = ((now_ms() - data.created_ms).max(0) / 1_000) as u64;
    left = left.child(
        div()
            .id("status-elapsed")
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .tooltip(ui_kit::Tooltip::text(
                &theme,
                "Tiempo desde que se creó el hilo",
            ))
            .child(SharedString::from(panel_api::format_elapsed(secs))),
    );

    let has_pending = pending()
        .lock()
        .map(|p| p.get(&id).cloned())
        .unwrap_or(None);
    let right: AnyElement = if let Some(p) = &has_pending {
        let cancel_id = id;
        let ok_id = id;
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(confirm_row(p, &theme));
        row = row
            .child(
                GhostButton::new(format!("status-cancel-{id}"), &theme, "Cancelar").on_click(
                    cx.listener(move |_, _, _, cx| {
                        if let Ok(mut p) = pending().lock() {
                            p.remove(&cancel_id);
                        }
                        cx.notify();
                    }),
                ),
            )
            .child(
                GhostButton::new(format!("status-confirm-{id}"), &theme, "Confirmar").on_click(
                    cx.listener(move |_, _, _, cx| {
                        run_pending(ok_id, cx);
                        cx.notify();
                    }),
                ),
            );
        row.into_any_element()
    } else {
        let mut row = div().flex().flex_row().items_center().gap(px(6.0));
        let pr_id = id;
        let pr_cwd = data.cwd.clone();
        let pr_ready = env.ready && env.gh && env.remote;
        let pr_tip = if !env.ready {
            "Comprobando gh y el remoto…"
        } else if !env.gh {
            "gh no está instalado o no tiene sesión"
        } else if !env.remote {
            "La rama no tiene un remoto configurado"
        } else {
            "gh pr create --fill (puede subir la rama)"
        };
        row = row.child(
            GhostButton::new(format!("status-pr-{id}"), &theme, "Crear PR")
                .disabled(!pr_ready)
                .tooltip(pr_tip.to_string())
                .on_click(cx.listener(move |_, _, _, cx| {
                    if let Ok(mut p) = pending().lock() {
                        p.insert(
                            pr_id,
                            Pending::Pr {
                                cwd: pr_cwd.clone(),
                            },
                        );
                    }
                    cx.notify();
                })),
        );
        if let Some(worktree) = &data.worktree {
            let merge_id = id;
            let branch = data
                .branch
                .clone()
                .or_else(|| crate::util::read_branch(worktree));
            let wt = worktree.clone();
            let mut merge = GhostButton::new(format!("status-merge-{id}"), &theme, "Fusionar");
            merge = match (branch, git_svc::worktree_main_root(&wt)) {
                (Some(branch), Some(main)) => merge
                    .tooltip(format!("git merge --no-edit {branch}"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Ok(mut p) = pending().lock() {
                            p.insert(
                                merge_id,
                                Pending::Merge {
                                    main: main.clone(),
                                    branch: branch.clone(),
                                },
                            );
                        }
                        cx.notify();
                    })),
                _ => merge
                    .disabled(true)
                    .tooltip("No se pudo resolver la rama del worktree"),
            };
            row = row.child(merge);
        }
        row.into_any_element()
    };

    div()
        .id("thread-status-bar")
        .w_full()
        .flex_none()
        .h(px(30.0))
        .px(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .bg(c.surface_1)
        .border_b_1()
        .border_color(c.outline_soft)
        .rounded(px(Radius::XS))
        .child(left)
        .child(div().flex_1())
        .child(right)
        .into_any_element()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_is_summed() {
        // Two files with counts, one binary (`-`), and a rename (empty path + old + new).
        let raw = b"1\t2\ta.rs\0-\t-\timg.png\0";
        let c = parse_changes(raw);
        assert_eq!(
            c,
            Changes {
                files: 2,
                added: 1,
                removed: 2,
                binary: 1
            }
        );
        let renamed = parse_changes(b"3\t0\t\0old.rs\0new.rs\0");
        assert_eq!(renamed.files, 1);
        assert_eq!((renamed.added, renamed.removed), (3, 0));
        assert_eq!(parse_changes(b""), Changes::default());
    }

    #[test]
    fn commands_are_exact() {
        assert_eq!(
            pr_command(),
            ["gh", "pr", "create", "--fill"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            merge_command("selachi/fix"),
            ["git", "merge", "--no-edit", "selachi/fix"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn changes_ignore_garbage() {
        assert_eq!(parse_changes(b"nope").files, 0);
        let c = parse_changes(b"10\t5\tsrc/x.rs\0");
        assert_eq!((c.files, c.added, c.removed), (1, 10, 5));
    }
}
