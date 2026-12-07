//! Launchers a project folder suggests: `package.json` scripts (`dev`, `start`, `serve`), .NET
//! projects that run (`dotnet run`, `dotnet watch run` for web ones), `docker compose up`, Django
//! (`manage.py`) and FastAPI/uvicorn. It looks at the project folder and the folders directly
//! inside it (a monorepo's `web/`, `api/`), never deeper. Reads a few small files: call it off the
//! UI thread.

use std::path::{Path, PathBuf};

use crate::model::Launcher;

/// Folders that never hold a project of their own.
const SKIP: [&str; 12] = [
    "node_modules",
    "target",
    "bin",
    "obj",
    "dist",
    "build",
    "venv",
    "env",
    "vendor",
    "__pycache__",
    "packages",
    "out",
];

/// Most subfolders looked at.
const MAX_DIRS: usize = 40;

/// Biggest file read (a `package.json` or `.csproj` is far smaller).
const MAX_READ: u64 = 512 * 1024;

/// One thing the project could launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub name: String,
    pub command: String,
    /// The folder it runs in (absolute).
    pub cwd: PathBuf,
}

impl Suggestion {
    /// The launcher it becomes when the user accepts it, for `project`. The folder is stored
    /// relative to the project when it is inside it (the project can move).
    pub fn into_launcher(self, project: &Path) -> Launcher {
        let cwd = self
            .cwd
            .strip_prefix(project)
            .ok()
            .filter(|r| !r.as_os_str().is_empty())
            .map(Path::to_path_buf);
        Launcher {
            name: self.name,
            command: self.command,
            cwd,
            project: Some(project.to_path_buf()),
            ..Launcher::default()
        }
    }
}

/// The suggestions in `found` that no saved launcher already starts.
pub fn unsaved(found: &[Suggestion], saved: &[Launcher]) -> Vec<Suggestion> {
    found
        .iter()
        .filter(|s| !saved.iter().any(|l| l.same_job(&s.command, &s.cwd)))
        .cloned()
        .collect()
}

/// What `root` and its direct subfolders suggest, in a stable order (root first).
pub fn suggest(root: &Path) -> Vec<Suggestion> {
    let mut dirs = vec![root.to_path_buf()];
    let mut children: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.') && !SKIP.contains(&n.to_lowercase().as_str()))
        })
        .collect();
    children.sort();
    children.truncate(MAX_DIRS);
    dirs.extend(children);
    let mut out = Vec::new();
    for dir in dirs {
        let label = dir
            .file_name()
            .or_else(|| root.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "proyecto".to_string());
        node(&dir, &label, root, &mut out);
        dotnet(&dir, &mut out);
        docker(&dir, &label, &mut out);
        python(&dir, &label, &mut out);
    }
    out
}

fn read(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_READ {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn push(out: &mut Vec<Suggestion>, name: String, command: impl Into<String>, cwd: &Path) {
    out.push(Suggestion {
        name,
        command: command.into(),
        cwd: cwd.to_path_buf(),
    });
}

/// The package manager of `dir`, from its lockfile (the project root's when `dir` has none).
fn package_manager(dir: &Path, root: &Path) -> &'static str {
    for d in [dir, root] {
        if d.join("pnpm-lock.yaml").is_file() {
            return "pnpm";
        }
        if d.join("yarn.lock").is_file() {
            return "yarn";
        }
        if d.join("bun.lockb").is_file() || d.join("bun.lock").is_file() {
            return "bun";
        }
        if d.join("package-lock.json").is_file() {
            return "npm";
        }
    }
    "npm"
}

fn node(dir: &Path, label: &str, root: &Path, out: &mut Vec<Suggestion>) {
    let Some(text) = read(&dir.join("package.json")) else {
        return;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let Some(scripts) = json.get("scripts").and_then(|s| s.as_object()) else {
        return;
    };
    let pm = package_manager(dir, root);
    for script in ["dev", "start", "serve"] {
        if !scripts.contains_key(script) {
            continue;
        }
        let command = match (pm, script) {
            ("npm", "start") => "npm start".to_string(),
            ("npm" | "bun", s) => format!("{pm} run {s}"),
            (pm, s) => format!("{pm} {s}"),
        };
        push(out, format!("{label} · {script}"), command, dir);
    }
}

fn dotnet(dir: &Path, out: &mut Vec<Suggestion>) {
    let mut projects: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("csproj"))
        })
        .collect();
    projects.sort();
    // With several projects in one folder `dotnet run` is ambiguous: name the project.
    let several = projects.len() > 1;
    for project in projects {
        let Some(text) = read(&project) else { continue };
        let is_test =
            text.contains("Microsoft.NET.Test.Sdk") || text.contains("<IsTestProject>true");
        let web = text.contains("Microsoft.NET.Sdk.Web");
        let exe = text.contains("<OutputType>Exe</OutputType>")
            || text.contains("<OutputType>WinExe</OutputType>");
        if is_test || !(web || exe) {
            continue;
        }
        let stem = project
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file = project
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let target = if several {
            format!(" --project {file}")
        } else {
            String::new()
        };
        push(
            out,
            format!("{stem} · run"),
            format!("dotnet run{target}"),
            dir,
        );
        if web {
            push(
                out,
                format!("{stem} · watch"),
                format!("dotnet watch run{target}"),
                dir,
            );
        }
    }
}

fn docker(dir: &Path, label: &str, out: &mut Vec<Suggestion>) {
    let compose = [
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
    ]
    .iter()
    .any(|f| dir.join(f).is_file());
    if compose {
        push(
            out,
            format!("{label} · docker compose"),
            "docker compose up",
            dir,
        );
    }
}

fn python(dir: &Path, label: &str, out: &mut Vec<Suggestion>) {
    if dir.join("manage.py").is_file() {
        push(
            out,
            format!("{label} · django"),
            "python manage.py runserver",
            dir,
        );
        return;
    }
    let deps = ["pyproject.toml", "requirements.txt"]
        .iter()
        .filter_map(|f| read(&dir.join(f)))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    if !(deps.contains("uvicorn") || deps.contains("fastapi")) {
        return;
    }
    let module = [
        ("main.py", "main:app"),
        ("app.py", "app:app"),
        ("app/main.py", "app.main:app"),
        ("src/main.py", "src.main:app"),
    ]
    .iter()
    .find(|(file, _)| dir.join(file).is_file())
    .map(|(_, m)| *m);
    if let Some(module) = module {
        push(
            out,
            format!("{label} · uvicorn"),
            format!("uvicorn {module} --reload"),
            dir,
        );
    }
}
