//! Window test of "Enviar al agente" from the file tree: the file becomes an attachment chip in
//! the composer of the chat in front; with no chat open, a new chat opens in the project with it.
//! Nothing here sends input to the OS.

use super::projects::{mkdir, rig_db};
use super::*;

use std::time::{Duration, Instant};

/// Waits (in real time, the chat store opens on a background thread) until the chat hub exists.
fn wait_for_chat(shell: &Entity<AppShell>, vcx: &mut VisualTestContext) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        vcx.run_until_parked();
        if vcx.update(|_, cx| shell.read(cx).chat.read(cx).hub().is_some()) {
            return;
        }
        assert!(Instant::now() < end, "the chat store did not open");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn send(shell: &Entity<AppShell>, vcx: &mut VisualTestContext, path: PathBuf, root: PathBuf) {
    vcx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.send_path_to_agent(path, Some(root), window, cx)
        })
    });
    vcx.run_until_parked();
}

/// The draft text and attachments of the chat in front.
fn composer_draft(
    shell: &Entity<AppShell>,
    vcx: &mut VisualTestContext,
) -> (String, Vec<PathBuf>) {
    let tab = vcx
        .update(|_, cx| shell.read(cx).active_chat_tab(cx))
        .expect("a chat tab is in front");
    let view = tab.read_with(vcx, |t, _| t.view().clone());
    let composer = view.read_with(vcx, |v, _| v.composer().clone());
    composer.read_with(vcx, |c, cx| (c.text(cx), c.attachments().to_vec()))
}

#[gpui::test]
fn sending_a_file_attaches_it_in_a_new_chat_then_in_the_chat_in_front(cx: &mut TestAppContext) {
    let (shell, vcx) = rig_db(cx, None);
    let tmp = tempfile::tempdir().unwrap();
    let project = mkdir(tmp.path(), "proj");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let main = project.join("src").join("main.rs");
    std::fs::write(&main, "fn main() {}").unwrap();
    let readme = project.join("README.md");
    std::fs::write(&readme, "# x").unwrap();
    {
        // `chat.db` is one SQLite file per data dir: serialize the brand-new schema open.
        let _guard = super::CHAT_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.chat.update(cx, |c, cx| c.ensure(cx))));
        wait_for_chat(&shell, vcx);
    }

    // No chat open: a new one opens in the project, with the file in its composer.
    send(&shell, vcx, main.clone(), project.clone());
    assert_eq!(composer_draft(&shell, vcx), (String::new(), vec![main.clone()]));

    // A chat in front: the next file goes to the same composer.
    send(&shell, vcx, readme.clone(), project);
    assert_eq!(composer_draft(&shell, vcx), (String::new(), vec![main, readme]));
}
