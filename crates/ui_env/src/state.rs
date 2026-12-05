//! The panel's state machine, without GPUI: which project, the load generation (a stale load is
//! dropped), the value revealed (one at a time), the pending `.gitignore` confirmation and a notice.

use std::path::PathBuf;
use std::sync::Arc;

use crate::snapshot::EnvSnapshot;

#[derive(Default)]
pub struct EnvState {
    root: Option<PathBuf>,
    snapshot: Option<Arc<EnvSnapshot>>,
    loading: bool,
    generation: u64,
    reveal: Option<(String, String)>,
    confirm: Option<String>,
    notice: Option<String>,
}

impl EnvState {
    pub fn root(&self) -> Option<&PathBuf> {
        self.root.as_ref()
    }

    pub fn snapshot(&self) -> Option<&Arc<EnvSnapshot>> {
        self.snapshot.as_ref()
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// The (file, key) whose value is shown.
    pub fn revealed(&self) -> Option<(&str, &str)> {
        self.reveal.as_ref().map(|(f, k)| (f.as_str(), k.as_str()))
    }

    /// The file waiting for the `.gitignore` confirmation.
    pub fn pending_gitignore(&self) -> Option<&str> {
        self.confirm.as_deref()
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Points the panel at `root`. Returns `true` when that is a different project: the old
    /// snapshot is dropped and the caller must [`start_load`](Self::start_load).
    pub fn set_root(&mut self, root: Option<PathBuf>) -> bool {
        if self.root == root {
            return false;
        }
        self.root = root;
        self.snapshot = None;
        self.reveal = None;
        self.confirm = None;
        self.notice = None;
        true
    }

    /// Marks a load as running and returns its generation and the project to read. `None` when
    /// there is no project.
    pub fn start_load(&mut self) -> Option<(u64, PathBuf)> {
        let root = self.root.clone()?;
        self.generation += 1;
        self.loading = true;
        Some((self.generation, root))
    }

    /// Stores a finished load. Returns `false` (and drops it) when it is stale.
    pub fn finish_load(&mut self, generation: u64, snapshot: EnvSnapshot) -> bool {
        if generation != self.generation || self.root.as_ref() != Some(&snapshot.root) {
            return false;
        }
        self.loading = false;
        self.snapshot = Some(Arc::new(snapshot));
        true
    }

    /// Shows the value of `key` in `file`, or hides it when it is the one shown.
    pub fn toggle_reveal(&mut self, file: &str, key: &str) {
        let same = self
            .reveal
            .as_ref()
            .is_some_and(|(f, k)| f == file && k == key);
        self.reveal = if same {
            None
        } else {
            Some((file.to_string(), key.to_string()))
        };
    }

    pub fn hide(&mut self) {
        self.reveal = None;
    }

    /// Asks for confirmation before `file` goes into `.gitignore`.
    pub fn ask_gitignore(&mut self, file: &str) {
        self.confirm = Some(file.to_string());
    }

    pub fn cancel_confirm(&mut self) {
        self.confirm = None;
    }

    /// Takes the pending confirmation (the caller performs the change).
    pub fn take_confirm(&mut self) -> Option<String> {
        self.confirm.take()
    }

    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::load;

    fn dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    #[test]
    fn switching_project_drops_the_snapshot_and_the_reveal() {
        let dir = dir_with(&[(".env", "A=1\n")]);
        let mut s = EnvState::default();
        assert!(s.set_root(Some(dir.path().to_path_buf())));
        let (generation, root) = s.start_load().unwrap();
        assert!(s.finish_load(generation, load(&root)));
        s.toggle_reveal(".env", "A");
        assert!(s.snapshot().is_some());

        assert!(
            !s.set_root(Some(dir.path().to_path_buf())),
            "same project: nothing to do"
        );
        assert!(s.snapshot().is_some());

        assert!(s.set_root(None));
        assert!(s.snapshot().is_none());
        assert!(s.revealed().is_none());
    }

    #[test]
    fn a_stale_load_is_dropped() {
        let dir = dir_with(&[(".env", "A=1\n")]);
        let mut s = EnvState::default();
        s.set_root(Some(dir.path().to_path_buf()));
        let (old, root) = s.start_load().unwrap();
        let (new, _) = s.start_load().unwrap();
        assert!(
            !s.finish_load(old, load(&root)),
            "the older generation is ignored"
        );
        assert!(s.is_loading());
        assert!(s.finish_load(new, load(&root)));
        assert!(!s.is_loading());
    }

    #[test]
    fn reveal_shows_one_value_and_toggles_off() {
        let mut s = EnvState::default();
        s.toggle_reveal(".env", "A");
        assert_eq!(s.revealed(), Some((".env", "A")));
        s.toggle_reveal(".env", "B");
        assert_eq!(
            s.revealed(),
            Some((".env", "B")),
            "only one value at a time"
        );
        s.toggle_reveal(".env", "B");
        assert!(s.revealed().is_none());
    }

    #[test]
    fn gitignore_needs_a_confirmation_step() {
        let mut s = EnvState::default();
        s.ask_gitignore(".env");
        assert_eq!(s.pending_gitignore(), Some(".env"));
        s.cancel_confirm();
        assert!(s.pending_gitignore().is_none());
        s.ask_gitignore(".env.local");
        assert_eq!(s.take_confirm().as_deref(), Some(".env.local"));
        assert!(s.take_confirm().is_none(), "taking it consumes it");
    }
}
