//! Opening a path in the Windows file manager (`explorer.exe`).
//!
//! The command line is built by a pure function so tests can check the exact invocation without
//! ever spawning Explorer: a file is selected inside its folder (`/select,"<path>"`), a folder is
//! opened (`"<path>"`).

use std::path::Path;

/// Program and raw argument of the `explorer.exe` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerCommand {
    pub program: &'static str,
    pub arg: String,
}

/// The exact `explorer.exe` invocation for `path`. Pure: never touches the disk or spawns a process.
pub fn explorer_command(path: &Path, is_dir: bool) -> ExplorerCommand {
    let shown = path.display();
    ExplorerCommand {
        program: "explorer.exe",
        // A file is selected in its folder; a folder is opened as is.
        arg: if is_dir {
            format!("\"{shown}\"")
        } else {
            format!("/select,\"{shown}\"")
        },
    }
}

/// `path` relative to `root` with the platform's separators (`None` when it is not inside `root`).
pub fn relative_path(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root).ok().map(|rel| {
        if rel.as_os_str().is_empty() {
            ".".to_string()
        } else {
            rel.display().to_string()
        }
    })
}

/// Spawns `explorer.exe` for `path` without waiting for the window. Returns the OS error, if any.
pub fn reveal_in_explorer(path: &Path, is_dir: bool) -> std::io::Result<()> {
    let cmd = explorer_command(path, is_dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        std::process::Command::new(cmd.program)
            .raw_arg(cmd.arg)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "solo disponible en Windows",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_selected_in_its_folder() {
        let cmd = explorer_command(Path::new(r"C:\proyecto\src\main.rs"), false);
        assert_eq!(cmd.program, "explorer.exe");
        assert_eq!(cmd.arg, r#"/select,"C:\proyecto\src\main.rs""#);
    }

    #[test]
    fn a_folder_is_opened_directly() {
        let cmd = explorer_command(Path::new(r"C:\proyecto\src"), true);
        assert_eq!(cmd.program, "explorer.exe");
        assert_eq!(cmd.arg, r#""C:\proyecto\src""#);
    }

    #[test]
    fn spaces_stay_inside_the_quotes() {
        let cmd = explorer_command(Path::new(r"C:\Program Files\app\nota.txt"), false);
        assert_eq!(cmd.arg, r#"/select,"C:\Program Files\app\nota.txt""#);
    }

    #[test]
    fn relative_paths_are_resolved_against_the_project_root() {
        let root = Path::new("proyecto");
        let inside = root.join("src").join("main.rs");
        let expected = Path::new("src").join("main.rs").display().to_string();
        assert_eq!(
            relative_path(root, &inside).as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(relative_path(root, root).as_deref(), Some("."));
        let outside = Path::new("otro").join("main.rs");
        assert_eq!(relative_path(root, &outside), None);
    }
}
