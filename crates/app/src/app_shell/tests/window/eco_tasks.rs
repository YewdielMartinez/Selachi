//! Window tests of T12: "Enviar a Selachi" fills a composer and never sends, projects open by id,
//! "Crear tarea" reaches a fake Quetzal once, and the connections dialog. Every folder, database
//! and pipe is a test one.

use super::projects::{add_project, mkdir, rig_db};
use super::*;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eco_link::{App as LinkApp, LinkServer, Reply, Request, ServerConfig};
use ui_kit::testing;

use crate::app_shell::eco_dialogs::EcoDialog;
use crate::eco::LinkAction;
use crate::paths::same_path;

type Shell = Entity<AppShell>;

/// Folder of the projects these tests make a chat thread in. The database is shared by the whole
/// test process: other tests skip these threads.
pub(super) const THREAD_PROJECT: &str = "eco-tarea";

fn wait_until(
    vcx: &mut VisualTestContext,
    what: &str,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        vcx.run_until_parked();
        if pred(vcx) {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn open_chat_store(shell: &Shell, vcx: &mut VisualTestContext) {
    let _guard = super::CHAT_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    vcx.update(|_, cx| shell.update(cx, |s, cx| s.chat.update(cx, |c, cx| c.ensure(cx))));
    wait_until(vcx, "the chat store", |vcx| {
        vcx.update(|_, cx| shell.read(cx).chat.read(cx).hub().is_some())
    });
}

fn act(shell: &Shell, vcx: &mut VisualTestContext, action: LinkAction) -> Reply {
    let reply =
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.on_link_action(action, window, cx)));
    vcx.run_until_parked();
    reply
}

fn start(shell: &Shell, vcx: &mut VisualTestContext, project: &str, text: &str) -> Reply {
    act(
        shell,
        vcx,
        LinkAction::StartTask {
            project: Some(project.to_string()),
            text: text.to_string(),
            task_uri: None,
        },
    )
}

fn ok(reply: &Reply) -> bool {
    matches!(reply, Reply::Ack { ok: true, .. })
}

/// The draft of the chat in front.
fn draft(shell: &Shell, vcx: &mut VisualTestContext) -> String {
    let tab = vcx
        .update(|_, cx| shell.read(cx).active_chat_tab(cx))
        .expect("a chat tab is in front");
    let view = tab.read_with(vcx, |t, _| t.view().clone());
    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    // The composer leaves a blank line after an inserted block.
    composer.read_with(vcx, |c, cx| c.text(cx).trim_end().to_string())
}

fn chat_tabs(shell: &Shell, vcx: &mut VisualTestContext) -> usize {
    vcx.update(|_, cx| {
        shell
            .read(cx)
            .tabs
            .iter()
            .filter(|t| t.handle.downcast::<ChatTab>().is_some())
            .count()
    })
}

fn project_file(root: &Path) -> PathBuf {
    root.join(".selachi").join("project.json")
}

/// Two folders sharing one `project.json`.
fn twins(tmp: &Path) -> (PathBuf, PathBuf, String) {
    let (a, b) = (mkdir(tmp, "uno"), mkdir(tmp, "dos"));
    let id = eco_project::ensure(&a, "uno").unwrap().id.to_string();
    std::fs::create_dir_all(b.join(".selachi")).unwrap();
    std::fs::copy(project_file(&a), project_file(&b)).unwrap();
    (a, b, id)
}

#[gpui::test]
fn a_received_task_fills_a_chat_of_its_project_and_appends(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), "proj");
    add_project(&shell, vcx, &project);
    open_chat_store(&shell, vcx);
    let path = project.display().to_string();

    assert!(ok(&start(&shell, vcx, &path, "Haz la tarea")));
    assert_eq!(draft(&shell, vcx), "Haz la tarea");
    let chats = chat_tabs(&shell, vcx);

    // What the user already wrote stays; the same chat takes the next one.
    assert!(ok(&start(&shell, vcx, &path, "/clear")));
    assert_eq!(draft(&shell, vcx), "Haz la tarea\n\nTarea:\n/clear");
    assert_eq!(chat_tabs(&shell, vcx), chats);
    // Nothing was sent, so no thread exists.
    let threads = vcx.update(|_, cx| {
        let hub = shell.read(cx).chat.read(cx).hub().unwrap();
        hub.read(cx).store().list_threads(&Default::default()).map(|t| {
            t.iter()
                .filter(|t| same_path(&t.project_root, &project))
                .count()
        })
    });
    assert_eq!(threads.unwrap(), 0);
    assert!(!project_file(&project).exists(), "receiving creates no file");

    for bad in [
        r"\\server\share".to_string(),
        "p-000000000000".to_string(),
        tmp.path().join("desconocido").display().to_string(),
    ] {
        assert!(!ok(&start(&shell, vcx, &bad, "x")), "{bad}");
    }
    assert_eq!(draft(&shell, vcx), "Haz la tarea\n\nTarea:\n/clear");
}

#[gpui::test]
fn another_projects_chat_is_left_alone(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let (one, two) = (mkdir(tmp.path(), "one"), mkdir(tmp.path(), "two"));
    add_project(&shell, vcx, &one);
    add_project(&shell, vcx, &two);
    open_chat_store(&shell, vcx);

    assert!(ok(&start(&shell, vcx, &one.display().to_string(), "primera")));
    let chats = chat_tabs(&shell, vcx);
    assert!(ok(&start(&shell, vcx, &two.display().to_string(), "segunda")));
    assert_eq!(draft(&shell, vcx), "segunda");
    assert_eq!(chat_tabs(&shell, vcx), chats + 1);
}

#[gpui::test]
fn an_id_with_two_folders_asks_which_and_changes_neither(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, id) = twins(tmp.path());
    add_project(&shell, vcx, &a);
    add_project(&shell, vcx, &b);
    open_chat_store(&shell, vcx);
    let before = (
        std::fs::read(project_file(&a)).unwrap(),
        std::fs::read(project_file(&b)).unwrap(),
    );

    assert!(ok(&start(&shell, vcx, &id, "Elige")));
    let folders = vcx.update(|_, cx| match &shell.read(cx).bridge.dialog {
        Some(EcoDialog::Pick(pick)) => pick.folders.clone(),
        _ => Vec::new(),
    });
    assert_eq!(folders.len(), 2);
    let ix = folders.iter().position(|f| same_path(f, &b)).unwrap();
    testing::click_id(vcx, &format!("eco-pick-{ix}"));
    vcx.run_until_parked();
    assert_eq!(draft(&shell, vcx), "Elige");
    let selected = vcx.update(|_, cx| shell.read(cx).projects.selected.clone());
    assert!(selected.is_some_and(|p| same_path(&p, &b)));
    assert_eq!(
        before,
        (
            std::fs::read(project_file(&a)).unwrap(),
            std::fs::read(project_file(&b)).unwrap()
        )
    );
}

#[gpui::test]
fn a_project_opens_by_id(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), "proj");
    let other = mkdir(tmp.path(), "otro");
    add_project(&shell, vcx, &project);
    add_project(&shell, vcx, &other);
    let id = eco_project::ensure(&project, "proj").unwrap().id.to_string();
    let action = crate::eco::action_of_uri(&format!("selachi://project/{id}")).unwrap();
    assert_eq!(action, LinkAction::OpenProjectId(id.clone()));
    assert_eq!(
        crate::eco::action_of_uri(&format!("selachi://project-id/{id}")),
        Ok(action.clone())
    );

    assert!(ok(&act(&shell, vcx, action)));
    let selected = vcx.update(|_, cx| shell.read(cx).projects.selected.clone());
    assert!(selected.is_some_and(|p| same_path(&p, &project)));
    assert!(!ok(&act(
        &shell,
        vcx,
        LinkAction::OpenProjectId("p-000000000000".into())
    )));
}

/// A Quetzal that records what it gets and answers with `reply`.
fn fake_quetzal(
    shell: &Shell,
    vcx: &mut VisualTestContext,
    tag: &str,
    reply: Reply,
) -> (LinkServer, Arc<Mutex<Vec<Request>>>) {
    let pipe = format!(r"\\.\pipe\selachi-test-task-{tag}-{}", std::process::id());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let got = seen.clone();
    let mut config = ServerConfig::new(LinkApp::Quetzal);
    config.pipe_name = pipe.clone();
    let server = LinkServer::spawn_with(config, move |request| {
        got.lock().unwrap().push(request);
        reply.clone()
    })
    .unwrap();
    vcx.update(|_, cx| shell.update(cx, |s, _| s.bridge.quetzal_pipe = pipe));
    (server, seen)
}

/// Opens "Crear tarea" from a chat of `project`, as the chat's menus do.
fn open_task_dialog(
    shell: &Shell,
    vcx: &mut VisualTestContext,
    project: &Path,
    text: &str,
) -> chat_core::ThreadId {
    let thread = vcx.update(|_, cx| {
        let hub = shell.read(cx).chat.read(cx).hub().unwrap();
        let spec = chat_core::ThreadSpec::new(project, agents_driver::AgentKind::ClaudeCode);
        hub.read(cx).store().create_thread(spec).unwrap().id
    });
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_task_dialog(thread, text.to_string(), window, cx)
        })
    });
    vcx.run_until_parked();
    thread
}

/// The dialog's message, `None` once it closed.
fn dialog_state(shell: &Shell, vcx: &mut VisualTestContext) -> Option<(bool, Option<String>)> {
    vcx.update(|_, cx| match &shell.read(cx).bridge.dialog {
        Some(EcoDialog::Task(d)) => Some((d.sending, d.message.clone())),
        _ => None,
    })
}

fn confirm(shell: &Shell, vcx: &mut VisualTestContext) {
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.confirm_task(window, cx)));
}

#[gpui::test]
fn creating_a_task_twice_in_a_row_creates_one_with_its_project_and_chat(
    cx: &mut TestAppContext,
) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), THREAD_PROJECT);
    add_project(&shell, vcx, &project);
    open_chat_store(&shell, vcx);
    let (_server, seen) = fake_quetzal(&shell, vcx, "ok", Reply::ok("quetzal://task/t-abc123"));

    let thread = open_task_dialog(&shell, vcx, &project, "## Plan de hoy\n\nRevisar");
    assert!(testing::bounds_of(vcx, "eco-task-ok").is_some());
    assert!(!project_file(&project).exists(), "opening creates no file");
    confirm(&shell, vcx);
    confirm(&shell, vcx);
    wait_until(vcx, "the dialog to close", |vcx| {
        dialog_state(&shell, vcx).is_none()
    });

    let id = eco_project::read(&project).unwrap().unwrap().id.to_string();
    assert_eq!(
        *seen.lock().unwrap(),
        [Request::CreateTask {
            project: Some(id),
            title: "Plan de hoy".into(),
            body: "## Plan de hoy\n\nRevisar".into(),
            links: vec![format!("selachi://chat/{}", thread.0)],
            priority: None,
        }]
    );
}

#[gpui::test]
fn a_closed_or_old_quetzal_keeps_the_typed_text(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), THREAD_PROJECT);
    add_project(&shell, vcx, &project);
    open_chat_store(&shell, vcx);
    open_task_dialog(&shell, vcx, &project, "Texto que no se pierde");

    let answered = |shell: &Shell, vcx: &mut VisualTestContext| {
        confirm(shell, vcx);
        wait_until(vcx, "an answer", |vcx| {
            dialog_state(shell, vcx).is_some_and(|(sending, message)| !sending && message.is_some())
        });
        dialog_state(shell, vcx).and_then(|(_, m)| m).unwrap()
    };
    assert!(answered(&shell, vcx).contains("no está abierto"));
    assert!(!project_file(&project).exists());

    let (_server, _) = fake_quetzal(
        &shell,
        vcx,
        "old",
        Reply::error("unknown message type `create_task`"),
    );
    assert_eq!(answered(&shell, vcx), "Actualiza Quetzal");
    let body = vcx.update(|_, cx| match &shell.read(cx).bridge.dialog {
        Some(EcoDialog::Task(d)) => d.body.read(cx).text().to_string(),
        _ => String::new(),
    });
    assert_eq!(body, "Texto que no se pierde");
}

#[gpui::test]
fn the_connections_dialog_lists_the_aliases(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), "proj");
    eco_project::link_connection(&project, "tienda-local").unwrap();
    eco_project::link_connection(&project, "reportes").unwrap();
    add_project(&shell, vcx, &project);

    vcx.update(|_, cx| shell.update(cx, |s, cx| s.open_connections(project.clone(), cx)));
    let aliases = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| match &shell.read(cx).bridge.dialog {
            Some(EcoDialog::Connections(d)) => d.aliases.clone(),
            _ => None,
        })
    };
    wait_until(vcx, "project.json", |vcx| aliases(vcx).is_some());
    assert_eq!(
        aliases(vcx),
        Some(Ok(vec!["tienda-local".to_string(), "reportes".to_string()]))
    );
    vcx.update(|window, cx| shell.update(cx, |s, cx| s.close_eco_dialog(window, cx)));
    assert!(aliases(vcx).is_none());
}
