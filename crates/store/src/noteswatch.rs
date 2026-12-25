//! A debounced "the notes changed" signal for note folders other apps write to (Quetzal). The
//! folders may not exist yet and are never created: their parents are watched (not recursively)
//! so a folder that appears is picked up. The OS delivers the events; an idle watcher costs
//! nothing.

use crate::error::Result;
use futures::channel::mpsc::{unbounded, UnboundedReceiver};
use notify::event::ModifyKind;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// Every watched folder level: `true` for a notes folder, `false` for one of its parents.
type Levels = Arc<Mutex<Vec<(PathBuf, bool)>>>;

enum Msg {
    /// New levels to watch; answered once the OS watches them.
    Watch(Sender<()>),
    /// Something relevant happened.
    Event,
    Stop,
}

/// Keeps watching until dropped.
pub struct NotesWatcher {
    levels: Levels,
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

fn lock(levels: &Levels) -> MutexGuard<'_, Vec<(PathBuf, bool)>> {
    levels.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Windows paths ignore case.
fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// Whether the event matters, and whether it may have added or removed a watched folder.
fn classify(event: &notify::Event, levels: &[(PathBuf, bool)]) -> (bool, bool) {
    let moved = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    if matches!(event.kind, EventKind::Access(_)) {
        return (false, false);
    }
    // No paths: events were lost.
    if event.paths.is_empty() {
        return (true, true);
    }
    let folder = moved
        && event
            .paths
            .iter()
            .any(|p| levels.iter().any(|(dir, _)| same(p, dir)));
    let note = event.paths.iter().any(|p| {
        p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md"))
            && p.parent()
                .is_some_and(|parent| levels.iter().any(|(dir, notes)| *notes && same(parent, dir)))
    });
    (note || folder, folder)
}

/// Watches the levels that exist, parents first so nothing created meanwhile goes unseen.
fn arm(watcher: &mut RecommendedWatcher, levels: &Levels, armed: &mut Vec<PathBuf>, again: bool) {
    if again {
        for dir in armed.drain(..) {
            // Fails for a folder that is gone, which is fine.
            let _ = watcher.unwatch(&dir);
        }
    }
    let mut wanted: Vec<PathBuf> = lock(levels).iter().map(|(d, _)| d.clone()).collect();
    wanted.sort_by_key(|d| d.components().count());
    for dir in wanted {
        if armed.contains(&dir) || !dir.is_dir() {
            continue;
        }
        match watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => armed.push(dir),
            Err(e) => log::warn!("cannot watch {}: {e}", dir.display()),
        }
    }
}

fn run(
    mut watcher: RecommendedWatcher,
    rx: Receiver<Msg>,
    levels: Levels,
    structural: Arc<AtomicBool>,
    debounce: Duration,
    out: futures::channel::mpsc::UnboundedSender<()>,
) {
    let mut armed = Vec::new();
    // Blocks until there is something to do.
    while let Ok(msg) = rx.recv() {
        match msg {
            Msg::Stop => return,
            Msg::Watch(done) => {
                arm(&mut watcher, &levels, &mut armed, false);
                let _ = done.send(());
            }
            Msg::Event => {
                loop {
                    match rx.recv_timeout(debounce) {
                        Ok(Msg::Event) => continue,
                        Ok(Msg::Watch(done)) => {
                            arm(&mut watcher, &levels, &mut armed, false);
                            let _ = done.send(());
                        }
                        Err(RecvTimeoutError::Timeout) => break,
                        Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                if structural.swap(false, Ordering::AcqRel) {
                    arm(&mut watcher, &levels, &mut armed, true);
                }
                if out.unbounded_send(()).is_err() {
                    return;
                }
            }
        }
    }
}

impl NotesWatcher {
    /// Watches nothing yet (see [`Self::watch`]). Every burst of changes ends in one `()` on the
    /// receiver, `debounce` after the last event.
    pub fn start(debounce: Duration) -> Result<(NotesWatcher, UnboundedReceiver<()>)> {
        let levels = Levels::default();
        let structural = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel::<Msg>();
        let (out, signals) = unbounded::<()>();
        let watcher = {
            let (levels, structural, tx) = (levels.clone(), structural.clone(), tx.clone());
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                let (relevant, folder) = match res {
                    Ok(event) => classify(&event, &lock(&levels)),
                    Err(_) => (true, true),
                };
                if folder {
                    structural.store(true, Ordering::Release);
                }
                if relevant {
                    let _ = tx.send(Msg::Event);
                }
            })?
        };
        let thread = {
            let levels = levels.clone();
            std::thread::Builder::new()
                .name("selachi-notes-watch".into())
                .spawn(move || run(watcher, rx, levels, structural, debounce, out))
                .map_err(|e| crate::error::StoreError::io(Path::new("notes"), e))?
        };
        Ok((
            NotesWatcher {
                levels,
                tx,
                thread: Some(thread),
            },
            signals,
        ))
    }

    /// Adds a notes folder, watching also `parents` folders above it (so it may appear later).
    /// Returns once the existing ones are watched. Adding it again does nothing.
    pub fn watch(&self, notes: &Path, parents: usize) {
        {
            let mut levels = lock(&self.levels);
            if levels.iter().any(|(d, notes_dir)| *notes_dir && same(d, notes)) {
                return;
            }
            for (i, dir) in notes.ancestors().take(parents + 1).enumerate() {
                match levels.iter_mut().find(|(d, _)| same(d, dir)) {
                    Some(level) => level.1 |= i == 0,
                    None => levels.push((dir.to_path_buf(), i == 0)),
                }
            }
        }
        let (done, ready) = channel();
        if self.tx.send(Msg::Watch(done)).is_ok() {
            let _ = ready.recv();
        }
    }
}

impl Drop for NotesWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn woke(rx: &mut UnboundedReceiver<()>, max: Duration) -> bool {
        let end = std::time::Instant::now() + max;
        while std::time::Instant::now() < end {
            if rx.try_recv().is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    const LONG: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(400);

    #[test]
    fn a_folder_that_appears_later_is_picked_up_and_only_notes_wake() {
        let root = tempfile::tempdir().unwrap();
        let notes = root.path().join(".selachi").join("notes");
        let (w, mut rx) = NotesWatcher::start(Duration::from_millis(80)).unwrap();
        w.watch(&notes, 2);
        assert!(!notes.exists(), "watching creates nothing");
        std::fs::write(root.path().join("README.md"), "x").unwrap();
        assert!(!woke(&mut rx, QUIET), "not a note");

        std::fs::create_dir_all(&notes).unwrap();
        assert!(woke(&mut rx, LONG), "the folder appeared");
        while woke(&mut rx, QUIET) {}

        std::fs::write(notes.join("a.md"), "uno").unwrap();
        std::fs::write(notes.join("a.md"), "dos").unwrap();
        assert!(woke(&mut rx, LONG));
        assert!(!woke(&mut rx, QUIET), "a burst wakes once");

        std::fs::write(notes.join("a.tmp"), "x").unwrap();
        assert!(!woke(&mut rx, QUIET), "only .md files");

        std::fs::remove_file(notes.join("a.md")).unwrap();
        assert!(woke(&mut rx, LONG));
        while woke(&mut rx, QUIET) {}

        // removed and created again: still watched
        std::fs::remove_dir_all(root.path().join(".selachi")).unwrap();
        assert!(woke(&mut rx, LONG));
        while woke(&mut rx, QUIET) {}
        std::fs::create_dir_all(&notes).unwrap();
        assert!(woke(&mut rx, LONG));
        while woke(&mut rx, QUIET) {}
        std::fs::write(notes.join("b.md"), "x").unwrap();
        assert!(woke(&mut rx, LONG));
    }
}
