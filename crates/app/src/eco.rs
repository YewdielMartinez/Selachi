//! The link with Quetzal and Dronte (`eco_link`): Selachi's end of the pipe, what an incoming
//! request asks for, and "Guardar en Quetzal". The shell side lives in `app_shell/eco.rs`.
//!
//! No idle cost: the server is a thread blocked on the pipe and its requests reach the UI through
//! a channel awaited by a task.
//!
//! Requests are untrusted (any process of the user, any web page through `selachi://`): nothing
//! here sends a message or runs anything.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use eco_link::{
    App, Attachment, ChannelHandler, DEFAULT_TIMEOUT, Incoming, LinkClient, LinkError, LinkServer,
    LinkUri, Reply, Request, ServerConfig, request_channel,
};
use eco_project::ProjectId;
use notes_core::sanitize_name;

/// How long a request waits for the UI. Below the client's [`DEFAULT_TIMEOUT`].
const REPLY_TIMEOUT: Duration = Duration::from_secs(4);
/// Longest note title taken from a message.
const TITLE_CHARS: usize = 60;

/// What an incoming request or a `selachi://` argument asks the shell to do.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkAction {
    /// Put text and attachments in the chat composer, without sending.
    Compose {
        text: String,
        attachments: Vec<Attachment>,
    },
    OpenChat(i64),
    OpenProject(PathBuf),
    /// `selachi://project/<id>`: the folder whose `project.json` has that id.
    OpenProjectId(String),
    /// Quetzal's "Enviar a Selachi": fill a chat's composer. Never sends.
    StartTask {
        project: Option<String>,
        text: String,
        task_uri: Option<String>,
    },
}

/// The action of a `selachi://` link.
pub fn action_of_uri(uri: &str) -> Result<LinkAction, String> {
    match uri.parse::<LinkUri>() {
        Ok(LinkUri::SelachiChat { id }) => id
            .parse::<i64>()
            .map(LinkAction::OpenChat)
            .map_err(|_| "identificador de chat no válido".to_string()),
        // `project/<id>` and `project-id/<id>` are the same link; an id is never a folder path.
        Ok(LinkUri::SelachiProject { path }) if ProjectId::parse(&path).is_some() => {
            Ok(LinkAction::OpenProjectId(path))
        }
        Ok(LinkUri::SelachiProject { path }) => Ok(LinkAction::OpenProject(PathBuf::from(path))),
        Ok(LinkUri::SelachiProjectId { id }) => Ok(LinkAction::OpenProjectId(id)),
        Ok(_) => Err("el enlace no es de Selachi".to_string()),
        Err(e) => Err(format!("enlace no válido: {e}")),
    }
}

/// The action of a request. `Ping` never gets here (the server answers it).
pub fn action_of(request: Request) -> Result<LinkAction, String> {
    match request {
        Request::Open { target } => action_of_uri(&target),
        Request::SendToComposer { text, attachments } => {
            if text.trim().is_empty() && attachments.is_empty() {
                return Err("no hay nada que añadir".to_string());
            }
            Ok(LinkAction::Compose { text, attachments })
        }
        Request::Ping | Request::SaveNote { .. } => {
            Err("Selachi no admite esta petición".to_string())
        }
        Request::CreateTask { .. } => {
            Err("Selachi no guarda tareas: envíalas a Quetzal".to_string())
        }
        Request::StartTask {
            project,
            text,
            task_uri,
        } => {
            if text.trim().is_empty() {
                return Err("la tarea no tiene texto".to_string());
            }
            Ok(LinkAction::StartTask {
                project,
                text,
                task_uri,
            })
        }
    }
}

/// Selachi's pipe. A separate data directory (benchmarks, tests) is a separate Selachi and must
/// not take the name the other apps talk to.
pub fn pipe_name() -> String {
    if std::env::var_os(store::paths::DATA_DIR_ENV).is_some_and(|d| !d.is_empty()) {
        format!(
            r"\\.\pipe\selachi-link-{}",
            crate::single_instance::user_tag()
        )
    } else {
        App::Selachi.pipe_name()
    }
}

/// Listens on `pipe`. Keep the server alive for as long as requests are wanted.
pub fn start_server(
    pipe: &str,
) -> Result<(LinkServer, async_channel::Receiver<Incoming>), LinkError> {
    let (handler, requests): (ChannelHandler, _) = request_channel(REPLY_TIMEOUT);
    let mut config = ServerConfig::new(App::Selachi);
    config.version = env!("CARGO_PKG_VERSION").to_string();
    config.pipe_name = pipe.to_string();
    Ok((LinkServer::spawn_with(config, handler)?, requests))
}

/// Hands `uri` to the instance listening on `pipe`. `false` when nobody took it.
pub fn forward_uri(pipe: &str, uri: &str) -> bool {
    let request = Request::Open {
        target: uri.to_string(),
    };
    // The first instance may still be creating its pipe: retry for ~2 s.
    for _ in 0..20 {
        match LinkClient::send_to(pipe, &request, DEFAULT_TIMEOUT) {
            Ok(Reply::Ack { ok, message }) => {
                if !ok {
                    log::warn!("the running Selachi refused the link: {message}");
                }
                return true;
            }
            Ok(Reply::Pong { .. }) => return true,
            Err(LinkError::NotRunning) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                log::warn!("could not hand the link over: {e}");
                return false;
            }
        }
    }
    false
}

/// The link that opens the note `file` in Quetzal. `project` (its Selachi name) settles which
/// note a shared file name means: a parameter Quetzal reads and [`LinkUri`] does not model, so
/// this link must travel as text, never through [`LinkUri`] again.
pub fn note_link(file: &str, project: Option<&str>) -> String {
    let mut uri = LinkUri::QuetzalNote {
        path: file.to_string(),
    }
    .to_string();
    if let Some(name) = project.filter(|p| !p.trim().is_empty()) {
        uri.push_str("?project=");
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                uri.push(char::from(byte));
            } else {
                uri.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    uri
}

/// What opening a link in Quetzal did.
#[derive(Debug, PartialEq, Eq)]
pub enum Opened {
    Delivered,
    /// Quetzal is not running: the shell has to launch it with the link.
    NotRunning,
}

/// Hands `uri` to the Quetzal listening on `pipe`, unchanged. Blocking.
pub fn open_in_quetzal(pipe: &str, uri: &str) -> Result<Opened, String> {
    let request = Request::Open {
        target: uri.to_string(),
    };
    match LinkClient::send_to(pipe, &request, DEFAULT_TIMEOUT) {
        Ok(Reply::Ack { ok: false, message }) => {
            Err(format!("Quetzal no pudo abrir la nota: {message}"))
        }
        Ok(_) => Ok(Opened::Delivered),
        Err(LinkError::NotRunning) => Ok(Opened::NotRunning),
        Err(e) => Err(format!("No se pudo abrir Quetzal: {e}")),
    }
}

// ---------------------------------------------------------------------------------------------
// Guardar en Quetzal
// ---------------------------------------------------------------------------------------------

/// A chat or one of its messages as a Quetzal note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatNote {
    pub title: String,
    pub body: String,
    pub project: Option<String>,
    pub front_matter: BTreeMap<String, String>,
}

impl ChatNote {
    fn request(&self) -> Request {
        Request::SaveNote {
            project: self.project.clone(),
            title: self.title.clone(),
            body: self.body.clone(),
            front_matter: self.front_matter.clone(),
        }
    }

    /// The note file: front matter plus body.
    fn file_text(&self) -> String {
        let extra: Vec<String> = self
            .front_matter
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        notes_core::serialize_with(false, &extra, &self.body)
    }
}

/// One line, so a value can never break out of the front matter.
fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_control())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// The title of a message: its first line with text, without Markdown markers.
pub fn message_title(markdown: &str) -> String {
    let line = markdown
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches(['#', '>', '-', '*', '`', ' '])
                .trim()
        })
        .find(|l| !l.is_empty())
        .unwrap_or("Mensaje");
    let mut out: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        out.push('…');
    }
    out
}

/// The note of thread `thread_id`: `markdown` is the whole transcript or one message.
pub fn chat_note(
    thread_id: i64,
    title: &str,
    markdown: &str,
    project: Option<&str>,
) -> ChatNote {
    let project = project.map(one_line).filter(|p| !p.is_empty());
    let mut front_matter = BTreeMap::new();
    front_matter.insert("type".to_string(), "chat".to_string());
    front_matter.insert(
        "source".to_string(),
        LinkUri::SelachiChat {
            id: thread_id.to_string(),
        }
        .to_string(),
    );
    if let Some(p) = &project {
        front_matter.insert("project".to_string(), p.clone());
    }
    let mut body = markdown.trim_end().to_string();
    body.push('\n');
    ChatNote {
        title: one_line(title),
        body,
        project,
        front_matter,
    }
}

/// [`chat_note`] as agent memory (`type: memory`). Without a project it is tagged `global`, so
/// every project gets it.
pub fn memory_note(
    thread_id: i64,
    title: &str,
    markdown: &str,
    project: Option<&str>,
) -> ChatNote {
    let mut note = chat_note(thread_id, title, markdown, project);
    note.front_matter
        .insert("type".to_string(), "memory".to_string());
    if note.project.is_none() {
        note.front_matter
            .insert("tags".to_string(), "[global]".to_string());
    }
    note
}

/// Where a note ended up.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    Quetzal,
    /// Quetzal did not take it: written to this file.
    Local(PathBuf),
}

/// Sends `note` to Quetzal on `pipe`; if it does not take it, writes it into `fallback_dir`
/// (a folder Quetzal mounts). Blocking: run it off the UI thread.
pub fn deliver(note: &ChatNote, pipe: &str, fallback_dir: &Path) -> Result<Saved, String> {
    match LinkClient::send_to(pipe, &note.request(), DEFAULT_TIMEOUT) {
        Ok(Reply::Ack { ok: true, .. }) => return Ok(Saved::Quetzal),
        Ok(reply) => log::warn!("Quetzal did not save the note: {reply:?}"),
        Err(LinkError::NotRunning) => {}
        Err(e) => log::warn!("could not send the note to Quetzal: {e}"),
    }
    let name = sanitize_name(&note.title).unwrap_or_else(|| "Chat".to_string());
    let path = notes_core::create(fallback_dir, &name).map_err(|e| e.to_string())?;
    std::fs::write(&path, note.file_text()).map_err(|e| e.to_string())?;
    Ok(Saved::Local(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_pipe(tag: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!(
            r"\\.\pipe\selachi-test-{tag}-{}-{nanos}",
            std::process::id()
        )
    }

    #[test]
    fn links_map_to_actions() {
        assert_eq!(
            action_of_uri("selachi://chat/12"),
            Ok(LinkAction::OpenChat(12))
        );
        assert_eq!(
            action_of_uri("selachi://project/C:/dev/mi%20app"),
            Ok(LinkAction::OpenProject(PathBuf::from("C:/dev/mi app")))
        );
        for bad in [
            "selachi://chat/abc",
            "selachi://project/%5C%5Cserver%5Cshare",
            "quetzal://note/a.md",
            "selachi://run/x",
            "nonsense",
        ] {
            assert!(action_of_uri(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_note_link_carries_its_project_encoded() {
        assert_eq!(note_link("a b.md", None), "quetzal://note/a%20b.md");
        assert_eq!(
            note_link("¿qué?.md", Some("Mi App & co: ñ")),
            "quetzal://note/%C2%BFqu%C3%A9%3F.md?project=Mi%20App%20%26%20co%3A%20%C3%B1"
        );
    }

    #[test]
    fn the_link_reaches_quetzal_unchanged() {
        let pipe = unique_pipe("open");
        assert_eq!(
            open_in_quetzal(&pipe, "quetzal://note/a.md"),
            Ok(Opened::NotRunning)
        );
        let (handler, requests) = request_channel(REPLY_TIMEOUT);
        let mut config = ServerConfig::new(App::Quetzal);
        config.pipe_name = pipe.clone();
        let _server = LinkServer::spawn_with(config, handler).unwrap();
        let app = std::thread::spawn(move || {
            let incoming = requests.recv_blocking().unwrap();
            incoming.responder.reply(Reply::ok("abierta"));
            incoming.request
        });
        let uri = note_link("a.md", Some("mi app"));
        assert_eq!(open_in_quetzal(&pipe, &uri), Ok(Opened::Delivered));
        assert_eq!(app.join().unwrap(), Request::Open { target: uri });
    }

    #[test]
    fn requests_map_to_actions() {
        assert_eq!(
            action_of(Request::SendToComposer {
                text: "hola".into(),
                attachments: Vec::new()
            }),
            Ok(LinkAction::Compose {
                text: "hola".into(),
                attachments: Vec::new()
            })
        );
        assert!(
            action_of(Request::SendToComposer {
                text: "  ".into(),
                attachments: Vec::new()
            })
            .is_err()
        );
        assert!(
            action_of(Request::SaveNote {
                project: None,
                title: "t".into(),
                body: "b".into(),
                front_matter: BTreeMap::new()
            })
            .is_err()
        );
    }

    #[test]
    fn a_chat_note_carries_its_front_matter() {
        let note = chat_note(7, "Título\nmalo", "# Hola\n\ntexto\n\n", Some("mi app"));
        assert_eq!(note.title, "Título malo");
        assert_eq!(note.body, "# Hola\n\ntexto\n");
        assert_eq!(note.project.as_deref(), Some("mi app"));
        assert_eq!(
            note.file_text(),
            "---\nproject: mi app\nsource: selachi://chat/7\ntype: chat\n---\n# Hola\n\ntexto\n"
        );
        assert!(!chat_note(1, "t", "x", None).front_matter.contains_key("project"));
        assert_eq!(message_title("\n## Plan de hoy\nmás"), "Plan de hoy");
        assert_eq!(message_title("  \n"), "Mensaje");
    }

    #[test]
    fn a_memory_note_is_type_memory() {
        let note = memory_note(7, "t", "x", Some("p"));
        assert_eq!(
            note.file_text(),
            "---\nproject: p\nsource: selachi://chat/7\ntype: memory\n---\nx\n"
        );
        assert!(!note.front_matter.contains_key("tags"));
        assert_eq!(
            memory_note(7, "t", "x", None).front_matter.get("tags"),
            Some(&"[global]".to_string())
        );
    }

    #[test]
    fn without_quetzal_the_note_is_written_locally() {
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join(".selachi").join("notes");
        let note = chat_note(3, "a: b/c", "texto", Some("p"));
        let Ok(Saved::Local(path)) = deliver(&note, &unique_pipe("off"), &notes) else {
            panic!("expected a local note");
        };
        assert_eq!(path, notes.join("a bc.md"));
        let read = notes_core::read(&path).unwrap();
        assert_eq!(read.body, "texto\n");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with("---\nproject: p\n")
        );
    }

    #[test]
    fn a_running_quetzal_gets_the_note() {
        let pipe = unique_pipe("quetzal");
        let (handler, requests) = request_channel(REPLY_TIMEOUT);
        let mut config = ServerConfig::new(App::Quetzal);
        config.pipe_name = pipe.clone();
        let _server = LinkServer::spawn_with(config, handler).unwrap();
        let app = std::thread::spawn(move || {
            let incoming = requests.recv_blocking().unwrap();
            incoming.responder.reply(Reply::ok("guardada"));
            incoming.request
        });
        let dir = tempfile::tempdir().unwrap();
        let note = chat_note(3, "t", "texto", None);
        assert_eq!(deliver(&note, &pipe, dir.path()), Ok(Saved::Quetzal));
        assert_eq!(app.join().unwrap(), note.request());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn requests_travel_from_the_pipe_to_an_action() {
        let pipe = unique_pipe("selachi");
        let (_server, requests) = start_server(&pipe).unwrap();
        assert!(LinkClient::is_running_at(&pipe));
        assert!(matches!(
            start_server(&pipe),
            Err(LinkError::AlreadyRunning)
        ));
        let app = std::thread::spawn(move || {
            (0..2)
                .map(|_| {
                    let incoming = requests.recv_blocking().unwrap();
                    incoming.responder.reply(Reply::ok("ok"));
                    action_of(incoming.request)
                })
                .collect::<Vec<_>>()
        });
        assert!(forward_uri(&pipe, "selachi://chat/5"));
        let compose = Request::SendToComposer {
            text: "mira".into(),
            attachments: vec![Attachment {
                name: "a.txt".into(),
                mime: "text/plain".into(),
                content: b"uno".to_vec(),
            }],
        };
        assert_eq!(
            LinkClient::send_to(&pipe, &compose, DEFAULT_TIMEOUT).unwrap(),
            Reply::ok("ok")
        );
        let actions = app.join().unwrap();
        assert_eq!(actions[0], Ok(LinkAction::OpenChat(5)));
        assert!(
            matches!(&actions[1], Ok(LinkAction::Compose { attachments, .. }) if attachments.len() == 1)
        );
    }
}
