//! "Reiniciar al guardar": watches a task's working directory and signals (debounced) when a
//! source file changes. It exists only while the task's toggle is on; dropping the
//! [`RestartWatcher`] removes the OS watch and ends the thread, so with the toggle off there is no
//! watcher, no thread and no cost. No polling: the debounce thread blocks until the OS reports.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// Debounce used by the panel.
pub const RESTART_DEBOUNCE: Duration = Duration::from_millis(300);

/// Directory names whose changes never restart a task (build output, dependencies, VCS).
const IGNORED_DIRS: [&str; 6] = ["target", "node_modules", ".git", "dist", "bin", "obj"];

/// Whether a changed path should restart the task: not inside `target/`, `node_modules/`,
/// `.git/`, `dist/`, `bin/` or `obj/` below `root`.
pub fn is_relevant_change(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut comps = rel.components().peekable();
    let mut any = false;
    while let Some(c) = comps.next() {
        any = true;
        // The last component is the file itself: a file called `bin` is still a change.
        if comps.peek().is_none() {
            break;
        }
        if c.as_os_str().to_str().is_some_and(is_ignored_dir) {
            return false;
        }
    }
    any
}

fn is_ignored_dir(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    IGNORED_DIRS.contains(&n.as_str())
}

enum Msg {
    Change,
    NewTopDir(PathBuf),
    Stop,
}

type Shared = Arc<Mutex<Option<RecommendedWatcher>>>;

/// Keeps the watch alive. Dropping it stops everything.
pub struct RestartWatcher {
    watcher: Shared,
    tx: mpsc::Sender<Msg>,
}

impl Drop for RestartWatcher {
    fn drop(&mut self) {
        if let Ok(mut w) = self.watcher.lock() {
            w.take();
        }
        let _ = self.tx.send(Msg::Stop);
    }
}

impl RestartWatcher {
    /// Starts watching `root`. The receiver yields `()` once per burst of changes, `debounce`
    /// after the last event (and at least once a second under a continuous stream).
    pub fn start(
        root: &Path,
        debounce: Duration,
    ) -> Result<(Self, UnboundedReceiver<()>), notify::Error> {
        let (out_tx, out_rx) = unbounded::<()>();
        let (tx, rx) = mpsc::channel::<Msg>();
        let handler_tx = tx.clone();
        let root_buf = root.to_path_buf();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                let Ok(event) = res else { return };
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                if matches!(event.kind, EventKind::Create(_)) {
                    for p in &event.paths {
                        let top = p.parent() == Some(root_buf.as_path());
                        let name = p.file_name().and_then(|f| f.to_str()).unwrap_or("");
                        if top && !is_ignored_dir(name) && p.is_dir() {
                            let _ = handler_tx.send(Msg::NewTopDir(p.clone()));
                        }
                    }
                }
                if event.paths.iter().any(|p| is_relevant_change(&root_buf, p)) {
                    let _ = handler_tx.send(Msg::Change);
                }
            })?;
        // Root non-recursive plus every non-ignored top-level directory recursively: a build
        // writing thousands of files into `target/` never even wakes the thread.
        watcher.watch(root, RecursiveMode::NonRecursive)?;
        if let Ok(entries) = std::fs::read_dir(root) {
            for e in entries.flatten() {
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                if is_dir && !is_ignored_dir(&e.file_name().to_string_lossy()) {
                    let _ = watcher.watch(&e.path(), RecursiveMode::Recursive);
                }
            }
        }
        let shared: Shared = Arc::new(Mutex::new(Some(watcher)));
        let for_thread = Arc::clone(&shared);
        thread::Builder::new()
            .name("tasks_svc-restart".into())
            .spawn(move || debounce_loop(rx, out_tx, debounce, for_thread))
            .map_err(notify::Error::io)?;
        Ok((
            Self {
                watcher: shared,
                tx,
            },
            out_rx,
        ))
    }
}

fn add_dir(shared: &Shared, dir: &Path) {
    if let Ok(mut g) = shared.lock() {
        if let Some(w) = g.as_mut() {
            let _ = w.watch(dir, RecursiveMode::Recursive);
        }
    }
}

fn debounce_loop(
    rx: mpsc::Receiver<Msg>,
    out: UnboundedSender<()>,
    debounce: Duration,
    shared: Shared,
) {
    let max_wait = debounce.saturating_mul(10).max(Duration::from_secs(1));
    loop {
        match rx.recv() {
            Ok(Msg::Change) => {}
            Ok(Msg::NewTopDir(d)) => {
                add_dir(&shared, &d);
                continue;
            }
            Ok(Msg::Stop) | Err(_) => return,
        }
        let first = Instant::now();
        loop {
            match rx.recv_timeout(debounce) {
                Ok(Msg::Change) => {
                    if first.elapsed() >= max_wait {
                        break;
                    }
                }
                Ok(Msg::NewTopDir(d)) => add_dir(&shared, &d),
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => break,
            }
        }
        if out.unbounded_send(()).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            "C:\\w\\app"
        } else {
            "/w/app"
        })
    }

    #[test]
    fn source_changes_are_relevant() {
        let r = root();
        assert!(is_relevant_change(&r, &r.join("src").join("main.rs")));
        assert!(is_relevant_change(&r, &r.join("package.json")));
        // A file that happens to be named like an ignored dir still counts.
        assert!(is_relevant_change(&r, &r.join("bin")));
    }

    #[test]
    fn build_and_vcs_dirs_are_ignored() {
        let r = root();
        for d in [
            "target",
            "node_modules",
            ".git",
            "dist",
            "bin",
            "obj",
            "Target",
        ] {
            assert!(!is_relevant_change(&r, &r.join(d).join("x")), "{d}");
        }
        assert!(!is_relevant_change(
            &r,
            &r.join("packages")
                .join("a")
                .join("node_modules")
                .join("x.js")
        ));
    }

    /// `Some(true)` = a signal, `Some(false)` = channel closed, `None` = nothing within `wait`.
    fn poll(rx: &mut UnboundedReceiver<()>, wait: Duration) -> Option<bool> {
        let end = Instant::now() + wait;
        while Instant::now() < end {
            match rx.try_recv() {
                Ok(()) => return Some(true),
                Err(futures::channel::mpsc::TryRecvError::Closed) => return Some(false),
                Err(_) => thread::sleep(Duration::from_millis(25)),
            }
        }
        None
    }

    #[test]
    fn writes_signal_once_and_ignored_dirs_stay_silent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::create_dir(dir.path().join("target")).unwrap();
        let (w, mut rx) = RestartWatcher::start(dir.path(), Duration::from_millis(100)).unwrap();
        std::fs::write(dir.path().join("target").join("junk"), "x").unwrap();
        assert_eq!(poll(&mut rx, Duration::from_millis(600)), None);
        for i in 0..5 {
            std::fs::write(dir.path().join("src").join("a.rs"), format!("{i}")).unwrap();
        }
        assert_eq!(poll(&mut rx, Duration::from_secs(5)), Some(true));
        // The burst was coalesced into one signal.
        assert_eq!(poll(&mut rx, Duration::from_millis(500)), None);
        drop(w);
        assert_eq!(poll(&mut rx, Duration::from_secs(2)), Some(false));
    }
}
