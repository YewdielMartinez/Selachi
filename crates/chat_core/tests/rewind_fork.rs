#![allow(clippy::unwrap_used, clippy::expect_used)]
//! "Restaurar hasta aquí" (rewind) and "Bifurcar desde aquí" (fork) end to end with a scripted
//! agent: the messages that survive, the message copy of a fork, the file restore and the seed a
//! fresh session receives.

mod common;

use std::time::Duration;

use agents_driver::{AgentEvent, AgentKind, AgentStatus, PermissionMode};
use chat_core::{ChatStore, ForkOrigin, ThreadSpec, ThreadStatus};
use common::*;

const T: Duration = Duration::from_secs(10);

fn script(n: usize, _text: &str) -> Vec<AgentEvent> {
    vec![
        AgentEvent::Status(AgentStatus::Working),
        AgentEvent::Text {
            text: format!("ok {n}"),
            delta: false,
        },
        AgentEvent::Status(AgentStatus::Done),
    ]
}

fn thread(store: &ChatStore, project: &std::path::Path, permission: PermissionMode, checkpoint: bool) -> chat_core::ThreadRecord {
    let mut spec = ThreadSpec::new(project, AgentKind::ClaudeCode);
    spec.permission = permission;
    spec.checkpoint_before_turn = checkpoint;
    store.create_thread(spec).unwrap()
}

fn send_turn(rt: &chat_core::ThreadRuntime, text: &str, expected_len: usize) {
    rt.send(text, vec![]).unwrap();
    assert!(
        rt.wait_for(T, |s| s.status == ThreadStatus::Done && s.messages.len() == expected_len),
        "turn `{text}` did not finish ({expected_len} messages expected)"
    );
}

#[test]
fn fork_copies_exactly_the_history_up_to_the_message_and_keeps_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let factory = FakeFactory::new(script);
    let store = store_at(dir.path(), &factory, None);
    let rec = thread(&store, dir.path(), PermissionMode::Ask, false);
    let rt = store.open(rec.id).unwrap();
    for i in 0..3 {
        send_turn(&rt, &format!("turno {i}"), 2 * (i + 1));
    }
    assert_eq!(rt.with_state(|s| s.messages.len()), 6);

    let fork = store.fork_thread(rec.id, 2).unwrap();
    let live = store.get_thread(rec.id).unwrap().unwrap();
    assert_eq!(fork.title, format!("{} (bifurcación)", live.display_title()));
    assert_eq!(
        store.fork_origin(fork.id).unwrap(),
        Some(ForkOrigin {
            thread: rec.id,
            seq: 2
        })
    );
    let frt = store.open(fork.id).unwrap();
    assert_eq!(
        frt.with_state(|s| s.messages.len()),
        3,
        "the user message and the two before it"
    );
    frt.with_state(|s| {
        assert!(s.reseed_pending, "the fork has no session: it seeds the first turn");
        assert_eq!(s.messages[0].plain_text(), "turno 0");
        assert_eq!(s.messages[2].plain_text(), "turno 1");
        assert!(s.messages.iter().all(|m| m.checkpoint.is_none()));
    });
    assert_eq!(
        rt.with_state(|s| s.messages.len()),
        6,
        "the original keeps every message"
    );
}

#[test]
fn rewind_truncates_later_messages_and_seeds_the_next_session() {
    let dir = tempfile::tempdir().unwrap();
    let factory = FakeFactory::new(script);
    let store = store_at(dir.path(), &factory, None);
    let rec = thread(&store, dir.path(), PermissionMode::Ask, false);
    let rt = store.open(rec.id).unwrap();
    for i in 0..3 {
        send_turn(&rt, &format!("turno {i}"), 2 * (i + 1));
    }

    let point = rt.rewind_to(2).unwrap();
    assert_eq!(point.seq, 2);
    assert_eq!(point.prompt, "turno 1");
    assert_eq!(point.discarded, 4);
    assert!(!point.can_restore_files());
    assert!(
        rt.wait_for(T, |s| s.messages.len() == 2),
        "later messages were not dropped"
    );
    rt.with_state(|s| {
        assert!(s.reseed_pending);
        assert_eq!(s.status, ThreadStatus::Idle);
        assert_eq!(s.messages[1].plain_text(), "ok 0");
    });

    send_turn(&rt, "nuevo objetivo", 4);
    let sent = factory.sent();
    let last = sent.last().expect("a prompt");
    assert!(
        last.contains("# Contexto de una conversación previa"),
        "the fresh session is seeded with the surviving history: {last}"
    );
    assert!(last.contains("turno 0"), "the surviving turns are in the seed");
    assert!(last.ends_with("nuevo objetivo"));
}

#[test]
fn rewind_restores_the_files_from_the_checkpoint_before_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let factory = FakeFactory::new(script);
    let store = store_at(dir.path(), &factory, None);
    let rec = thread(&store, &repo, PermissionMode::AcceptEdits, true);
    let rt = store.open(rec.id).unwrap();

    send_turn(&rt, "primer turno", 2);
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "alpha\n",
        "the checkpoint before the first turn has the original file"
    );
    std::fs::write(repo.join("a.txt"), "cambiado\n").unwrap();
    send_turn(&rt, "segundo turno", 4);
    assert_eq!(rt.with_state(|s| s.messages.len()), 4);

    let point = rt.rewind_to(0).unwrap();
    assert!(point.can_restore_files());
    assert!(!point.checkpoint.as_ref().unwrap().id.is_empty());
    assert!(
        rt.wait_for(T, |s| s.messages.is_empty()),
        "the conversation was not rewound"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "alpha\n",
        "the workspace went back to the checkpoint"
    );
    assert!(!rt.with_state(|s| s.reseed_pending), "nothing to seed");
}

#[test]
fn a_busy_thread_cannot_be_rewound() {
    let dir = tempfile::tempdir().unwrap();
    // A script that stays working: the thread is busy when the rewind is requested.
    let factory = FakeFactory::new(|_, _| vec![AgentEvent::Status(AgentStatus::Working)]);
    let store = store_at(dir.path(), &factory, None);
    let rec = thread(&store, dir.path(), PermissionMode::Ask, false);
    let rt = store.open(rec.id).unwrap();
    rt.send("larga", vec![]).unwrap();
    assert!(rt.wait_for(T, |s| s.status == ThreadStatus::Working));
    assert!(rt.rewind_to(0).is_err());
    rt.interrupt().unwrap();
}

#[test]
fn fork_of_a_worktree_thread_gets_its_own_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init_repo(dir.path(), "proj");
    let factory = FakeFactory::new(script);
    let store = store_at(dir.path(), &factory, None);
    let mut spec = ThreadSpec::new(&repo, AgentKind::ClaudeCode);
    spec.permission = PermissionMode::Ask;
    spec.use_worktree = true;
    let rec = store.create_thread(spec).unwrap();
    let src = store.get_thread(rec.id).unwrap().unwrap();
    let src_wt = src.worktree_path.expect("the source has a worktree");
    let rt = store.open(rec.id).unwrap();
    send_turn(&rt, "trabaja aquí", 2);

    let fork = store.fork_thread(rec.id, 0).unwrap();
    let fork_wt = fork.worktree_path.clone().expect("the fork has its own worktree");
    assert_ne!(src_wt, fork_wt);
    assert!(fork_wt.is_dir());
    assert_eq!(fork.project_root, repo);
    assert_eq!(fork.agent, AgentKind::ClaudeCode);
}
