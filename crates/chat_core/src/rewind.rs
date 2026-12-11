//! "Restaurar hasta aquí": where a thread is rewound to, and the seed text that lets a fresh agent
//! session continue from the surviving history.
//!
//! Rewinding keeps the messages before a user message, drops that message and everything after it,
//! and restores the files to the checkpoint taken right before that turn (A10). The agent CLI
//! session cannot be rewound, so the next `send` starts a new session seeded with the surviving
//! history (see [`crate::ThreadRuntime`]); [`seed_prompt`] builds that seed on top of the handoff
//! pack.

use crate::export::{export_handoff_pack, Conversation};
use crate::model::{Role, ThreadRecord};
use crate::state::{CheckpointRef, Message, Plan};

/// What a rewind to message `seq` would do. Pure: built from the folded messages, no I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindPoint {
    /// The user message the thread is rewound to (its prompt goes back to the composer).
    pub seq: u32,
    pub prompt: String,
    pub attachments: Vec<std::path::PathBuf>,
    /// Checkpoint taken before that turn. `None`: the files cannot be restored (the rewind is
    /// disabled in the UI); messages can still be truncated.
    pub checkpoint: Option<CheckpointRef>,
    /// Messages that will be dropped (the user message and everything after it).
    pub discarded: usize,
}

impl RewindPoint {
    /// Files can only be restored when a checkpoint was taken before the turn.
    pub fn can_restore_files(&self) -> bool {
        self.checkpoint.is_some()
    }
}

/// The rewind point of `seq`, or `None` when `seq` is not a user message (or is out of range).
pub fn rewind_point(messages: &[Message], seq: u32) -> Option<RewindPoint> {
    let message = messages.get(seq as usize)?;
    if message.role != Role::User {
        return None;
    }
    Some(RewindPoint {
        seq,
        prompt: message.plain_text(),
        attachments: message.attachments.clone(),
        checkpoint: message.checkpoint.clone(),
        discarded: messages.len() - seq as usize,
    })
}

/// Text delivered to a new agent session so it knows the history it inherits: the handoff pack of
/// the surviving messages plus the user's new message. Already redacted by the exporter.
pub fn seed_prompt(record: &ThreadRecord, messages: &[Message], plan: Option<&Plan>, text: &str) -> String {
    let pack = export_handoff_pack(&Conversation::new(record, messages, plan));
    format!(
        "{pack}\n\n---\n\nEl usuario retoma este hilo desde aquí. Responde a su nuevo mensaje:\n\n{text}"
    )
}

/// Title of a thread forked from `source` ("<original> (bifurcación)").
pub fn fork_title(source: &ThreadRecord) -> String {
    format!("{} (bifurcación)", source.display_title())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ThreadId;
    use agents_driver::AgentKind;
    use std::path::PathBuf;

    fn msg(seq: u32, role: Role, text: &str) -> Message {
        Message {
            seq,
            role,
            created_ms: 0,
            blocks: vec![crate::state::Block::Text { text: text.into() }],
            usage: None,
            cost: None,
            attachments: vec![],
            checkpoint: None,
            streaming: false,
        }
    }

    #[test]
    fn a_user_message_with_a_checkpoint_is_a_rewind_point() {
        let mut user = msg(1, Role::User, "arregla el parser");
        user.attachments = vec![PathBuf::from("a.png")];
        user.checkpoint = Some(CheckpointRef {
            id: "cp1".into(),
            label: "antes del turno 1".into(),
        });
        let messages = vec![
            msg(0, Role::User, "hola"),
            msg(1, Role::Assistant, "hola!"),
            user,
            msg(3, Role::Assistant, "hecho"),
        ];
        let p = rewind_point(&messages, 2).expect("a user message");
        assert_eq!(p.seq, 2);
        assert_eq!(p.prompt, "arregla el parser");
        assert_eq!(p.attachments, [PathBuf::from("a.png")]);
        assert!(p.can_restore_files());
        assert_eq!(p.discarded, 2);
    }

    #[test]
    fn a_user_message_without_a_checkpoint_cannot_restore_files() {
        let messages = vec![msg(0, Role::User, "hola"), msg(1, Role::Assistant, "hola!")];
        let p = rewind_point(&messages, 0).unwrap();
        assert!(!p.can_restore_files());
        assert_eq!(p.discarded, 2);
    }

    #[test]
    fn only_user_messages_are_rewind_points() {
        let messages = vec![msg(0, Role::Assistant, "hola"), msg(1, Role::System, "nota")];
        assert!(rewind_point(&messages, 0).is_none());
        assert!(rewind_point(&messages, 1).is_none());
        assert!(rewind_point(&messages, 9).is_none());
    }

    #[test]
    fn fork_title_and_seed() {
        use crate::model::{ThreadRecord, ThreadSpec};
        let spec = ThreadSpec::new("C:/p", AgentKind::ClaudeCode);
        let rec = ThreadRecord {
            id: ThreadId(1),
            title: "Mi hilo".into(),
            project_root: spec.project_root,
            worktree_path: None,
            agent: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            permission: agents_driver::PermissionMode::Ask,
            status: crate::model::ThreadStatus::Done,
            created_ms: 0,
            updated_ms: 0,
            agent_session_id: None,
            archived: false,
            pinned: false,
            checkpoint_before_turn: false,
            link: crate::model::ThreadLink::default(),
        };
        assert_eq!(fork_title(&rec), "Mi hilo (bifurcación)");
        let messages = vec![msg(0, Role::User, "primero"), msg(1, Role::Assistant, "ok")];
        let seed = seed_prompt(&rec, &messages, None, "nuevo");
        assert!(seed.contains("# Contexto de una conversación previa"));
        assert!(seed.contains("primero"));
        assert!(seed.ends_with("nuevo"));
    }
}
