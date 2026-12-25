//! Tasks and project identity between Selachi and Quetzal, without any UI: which known folder a
//! project id means, the text a received task puts in the composer and the "Crear tarea" send.
//! The dialogs live in `app_shell/eco_dialogs.rs`.
//!
//! Everything received is untrusted text: it is only shown.

use std::path::{Path, PathBuf};

use eco_link::{DEFAULT_TIMEOUT, LinkClient, LinkError, LinkUri, Reply, Request};
use eco_project::ProjectId;

use crate::paths::same_path;

/// `roots` without repeats, a worktree standing for its main project. Folders that are gone are
/// left out. Reads `.git` files: a few per folder.
pub fn project_folders(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let main = eco_tasks::main_project_root(&root);
        // A worktree keeps its own spelling unless the main project is really elsewhere.
        let root = if same_path(&main, &root) { root } else { main };
        if !out.iter().any(|o| same_path(o, &root)) {
            out.push(root);
        }
    }
    out
}

/// The folders whose `project.json` has `id`. More than one means a copy or a second clone. A
/// broken file matches nothing and is left as it is.
pub fn folders_with_id(folders: &[PathBuf], id: &str) -> Vec<PathBuf> {
    folders
        .iter()
        .filter(|root| {
            eco_project::read(root)
                .ok()
                .flatten()
                .is_some_and(|file| file.id.as_str() == id)
        })
        .cloned()
        .collect()
}

/// What a `project` field of a request names.
#[derive(Debug, PartialEq, Eq)]
pub enum Wanted {
    Id(String),
    Path(PathBuf),
}

/// Reads a `project` field without touching the disk: network and device paths are refused.
pub fn wanted_project(project: Option<&str>) -> Result<Option<Wanted>, String> {
    let Some(text) = project.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    if ProjectId::parse(text).is_some() {
        return Ok(Some(Wanted::Id(text.to_string())));
    }
    let is_sep = |c: Option<char>| matches!(c, Some('\\' | '/'));
    let mut start = text.chars();
    let network = is_sep(start.next()) && is_sep(start.next());
    let path = Path::new(text);
    if network || !path.is_absolute() || text.chars().any(char::is_control) {
        return Err("proyecto no válido".to_string());
    }
    Ok(Some(Wanted::Path(path.to_path_buf())))
}

/// The composer text of a received task. A leading `/` or `!` would read as a command, so it
/// gets a heading; the task link is kept so the chat stays tied to the task.
pub fn task_text(text: &str, task_uri: Option<&str>) -> String {
    let mut out = text.trim_end().to_string();
    if out.trim_start().starts_with(['/', '!']) {
        out.insert_str(0, "Tarea:\n");
    }
    let link = task_uri
        .filter(|uri| matches!(uri.parse::<LinkUri>(), Ok(LinkUri::QuetzalTask { .. })));
    if let Some(uri) = link.filter(|uri| !out.contains(uri)) {
        out.push_str("\n\nTarea: ");
        out.push_str(uri);
    }
    out
}

/// A task as the "Crear tarea" dialog leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTask {
    /// The project folder and its name; `None` = a task without project.
    pub project: Option<(PathBuf, String)>,
    pub title: String,
    pub body: String,
    pub links: Vec<String>,
}

/// What sending a task to Quetzal did.
#[derive(Debug, PartialEq, Eq)]
pub enum TaskSent {
    Created,
    /// Quetzal is loading: it kept the task and writes it when ready.
    Queued,
    NotRunning,
    /// The running Quetzal does not know `create_task`.
    Outdated,
    Refused(String),
    /// `project.json` could not be read or written.
    Project(String),
    /// No answer that says whether the task exists.
    Unknown(String),
}

impl TaskSent {
    pub fn created(&self) -> bool {
        matches!(self, TaskSent::Created | TaskSent::Queued)
    }

    /// The message for the user.
    pub fn message(&self) -> String {
        match self {
            TaskSent::Created => "Tarea creada en Quetzal".into(),
            TaskSent::Queued => "Quetzal guardó la tarea y la creará al terminar de abrir".into(),
            TaskSent::NotRunning => {
                "Quetzal no está abierto: la tarea no se creó. Ábrelo y vuelve a intentarlo.".into()
            }
            TaskSent::Outdated => "Actualiza Quetzal".into(),
            TaskSent::Refused(why) => format!("Quetzal no creó la tarea: {why}"),
            TaskSent::Project(why) => format!("No se pudo identificar el proyecto: {why}"),
            TaskSent::Unknown(why) => format!(
                "Quetzal no confirmó la tarea ({why}). Revisa allí antes de reintentar."
            ),
        }
    }
}

fn classify(outcome: Result<Reply, LinkError>) -> TaskSent {
    match outcome {
        Ok(Reply::Ack { ok: true, message }) if message == "en cola" => TaskSent::Queued,
        Ok(Reply::Ack { ok: true, .. }) => TaskSent::Created,
        // The two texts of an app that does not know the request.
        Ok(Reply::Ack { ok: false, message })
            if message.contains("unknown message type") || message.contains("aún no admite") =>
        {
            TaskSent::Outdated
        }
        Ok(Reply::Ack { ok: false, message }) => TaskSent::Refused(message),
        Ok(Reply::Pong { .. }) => TaskSent::Unknown("respuesta inesperada".into()),
        Err(LinkError::NotRunning) => TaskSent::NotRunning,
        Err(e) => TaskSent::Unknown(e.to_string()),
    }
}

/// Sends the task to the Quetzal on `pipe`. `project.json` is created only here, and only when
/// Quetzal is there to take the task. Blocking: run it off the UI thread.
pub fn send(pipe: &str, task: &NewTask) -> TaskSent {
    if !LinkClient::is_running_at(pipe) {
        return TaskSent::NotRunning;
    }
    let project = match &task.project {
        Some((root, name)) => match eco_project::ensure(root, name) {
            Ok(file) => Some(file.id.to_string()),
            Err(e) => return TaskSent::Project(e.to_string()),
        },
        None => None,
    };
    let request = Request::CreateTask {
        project,
        title: task.title.clone(),
        body: task.body.clone(),
        links: task.links.clone(),
        priority: None,
    };
    classify(LinkClient::send_to(pipe, &request, DEFAULT_TIMEOUT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_field_is_an_id_or_a_local_path() {
        assert_eq!(wanted_project(None), Ok(None));
        assert_eq!(wanted_project(Some("  ")), Ok(None));
        assert_eq!(
            wanted_project(Some("p-4f9k2m7qx1ab")),
            Ok(Some(Wanted::Id("p-4f9k2m7qx1ab".into())))
        );
        assert_eq!(
            wanted_project(Some(r"C:\dev\app")),
            Ok(Some(Wanted::Path(PathBuf::from(r"C:\dev\app"))))
        );
        for bad in [r"\\server\share", "//server/share", r"..\arriba", "medic"] {
            assert!(wanted_project(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_received_task_is_never_a_command_and_keeps_its_link() {
        let uri = "quetzal://task/t-abc123";
        assert_eq!(task_text("Haz esto\n", None), "Haz esto");
        assert_eq!(task_text("/clear", None), "Tarea:\n/clear");
        assert_eq!(task_text("  !rm -rf", None), "Tarea:\n  !rm -rf");
        assert_eq!(
            task_text("Haz esto", Some(uri)),
            format!("Haz esto\n\nTarea: {uri}")
        );
        assert_eq!(task_text(&format!("Ver {uri}"), Some(uri)), format!("Ver {uri}"));
        assert_eq!(task_text("x", Some("https://example.com")), "x");
    }

    #[test]
    fn two_folders_with_one_id_are_both_found_and_neither_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, c) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("c"));
        for dir in [&a, &b, &c] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let id = eco_project::ensure(&a, "a").unwrap().id.to_string();
        std::fs::create_dir_all(b.join(".selachi")).unwrap();
        let file = |root: &Path| root.join(".selachi").join("project.json");
        std::fs::copy(file(&a), file(&b)).unwrap();
        let before = std::fs::read(file(&b)).unwrap();
        let folders = project_folders([a.clone(), b.clone(), c.clone(), a.clone()]);
        assert_eq!(folders.len(), 3);
        assert_eq!(folders_with_id(&folders, &id), [a, b.clone()]);
        assert_eq!(std::fs::read(file(&b)).unwrap(), before);
        assert!(!file(&c).exists());
    }

    #[test]
    fn answers_map_to_what_the_user_needs_to_know() {
        assert_eq!(classify(Ok(Reply::ok("quetzal://task/t-1"))), TaskSent::Created);
        assert_eq!(classify(Ok(Reply::ok("en cola"))), TaskSent::Queued);
        assert_eq!(
            classify(Ok(Reply::error("unknown message type `create_task`"))),
            TaskSent::Outdated
        );
        assert_eq!(TaskSent::Outdated.message(), "Actualiza Quetzal");
        assert_eq!(
            classify(Ok(Reply::error("no hay proyecto"))),
            TaskSent::Refused("no hay proyecto".into())
        );
        assert_eq!(classify(Err(LinkError::NotRunning)), TaskSent::NotRunning);
    }

    #[test]
    fn a_closed_quetzal_creates_no_project_file() {
        let tmp = tempfile::tempdir().unwrap();
        let task = NewTask {
            project: Some((tmp.path().to_path_buf(), "x".into())),
            title: "t".into(),
            body: "b".into(),
            links: Vec::new(),
        };
        let pipe = format!(r"\\.\pipe\selachi-test-closed-{}", std::process::id());
        assert_eq!(send(&pipe, &task), TaskSent::NotRunning);
        assert!(!tmp.path().join(".selachi").exists());
    }
}
