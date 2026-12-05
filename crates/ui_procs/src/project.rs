//! Which Selachi project a process works in: its working directory walked up to the nearest
//! project root (the first folder with a project marker: `Cargo.toml`, `package.json`, `.sln`,
//! `pyproject.toml` or `.git`, as `store::detect_project` decides).
//!
//! The walk touches the disk, so the source runs it (cached per directory) off the UI thread; the
//! model only reads the result.

use std::path::{Path, PathBuf};

/// The project a process belongs to, as shown on a port row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectTag {
    /// Folder name of the project root (`api`).
    pub name: String,
    /// The project root itself.
    pub root: PathBuf,
}

/// How far up from a working directory the walk goes. Real projects sit a few levels down.
const MAX_ASCENT: usize = 12;

/// The nearest ancestor of `cwd` (itself included) for which `is_project` holds. Pure: the
/// predicate is what touches the disk in production and a set of paths in tests.
pub fn project_root_with(cwd: &Path, is_project: impl Fn(&Path) -> bool) -> Option<&Path> {
    cwd.ancestors().take(MAX_ASCENT).find(|dir| is_project(dir))
}

/// Project of a working directory on this machine (reads the marker files of the walk).
pub fn project_of(cwd: &Path) -> Option<ProjectTag> {
    let root = project_root_with(cwd, |dir| store::detect_project(dir).is_some())?;
    let name = root.file_name().map_or_else(
        || root.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    Some(ProjectTag {
        name,
        root: root.to_path_buf(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A synthetic disk: only these folders are projects.
    fn is_project_in(projects: &'static [&'static str]) -> impl Fn(&Path) -> bool {
        move |dir: &Path| projects.iter().any(|p| Path::new(p) == dir)
    }

    #[test]
    fn a_process_deep_in_a_project_belongs_to_its_root() {
        let roots = is_project_in(&[r"C:\work\api"]);
        let cwd = Path::new(r"C:\work\api\web\src");
        assert_eq!(
            project_root_with(cwd, roots),
            Some(Path::new(r"C:\work\api"))
        );
    }

    #[test]
    fn the_nearest_project_wins_over_an_enclosing_one() {
        // A monorepo: the package folder is its own project inside the repo root.
        let roots = is_project_in(&[r"C:\mono", r"C:\mono\packages\ui"]);
        assert_eq!(
            project_root_with(Path::new(r"C:\mono\packages\ui\dist"), roots),
            Some(Path::new(r"C:\mono\packages\ui"))
        );
    }

    #[test]
    fn a_folder_that_is_not_under_any_project_has_none() {
        let roots = is_project_in(&[r"C:\work\api"]);
        assert_eq!(
            project_root_with(Path::new(r"C:\Users\venta\Downloads"), roots),
            None
        );
    }

    #[test]
    fn the_project_folder_itself_is_its_own_root() {
        let roots = is_project_in(&[r"C:\work\api"]);
        assert_eq!(
            project_root_with(Path::new(r"C:\work\api"), roots),
            Some(Path::new(r"C:\work\api"))
        );
    }

    #[test]
    fn the_walk_is_bounded() {
        // Far above the cwd: never reached, so no project.
        let roots = is_project_in(&[r"C:\"]);
        let deep = Path::new(r"C:\a\b\c\d\e\f\g\h\i\j\k\l\m\n\o\p");
        assert_eq!(project_root_with(deep, roots), None);
    }
}
