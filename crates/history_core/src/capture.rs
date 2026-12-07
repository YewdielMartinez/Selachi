//! Turning a finished terminal block (OSC 133) into a history row.

use std::time::UNIX_EPOCH;

use term_core::{Block, BlockState};

use crate::db::{MAX_COMMAND_LEN, NewCommand, looks_sensitive};

/// Build the row for `block`, or `None` when it must not be stored: no command, running, empty,
/// typed with a leading space (the bash/pwsh convention to keep a command out of the history),
/// over-long, or secret-looking.
///
/// `tab` is the tab label and `project` the repository / project folder (both display forms).
pub fn from_block(block: &Block, tab: Option<&str>, project: Option<&str>) -> Option<NewCommand> {
    if block.state == BlockState::Running {
        return None;
    }
    let command = block.command.as_deref()?.trim_end().to_string();
    if command.trim().is_empty()
        || command.starts_with(' ')
        || command.len() > MAX_COMMAND_LEN
        || looks_sensitive(&command)
    {
        return None;
    }
    let started_ms = block
        .started_wall
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64);
    let cwd = block
        .cwd
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    Some(NewCommand {
        command,
        cwd,
        project: project.map(str::to_owned),
        started_ms,
        exit_code: block.exit_code,
        duration_ms: block.duration.map(|d| d.as_millis() as i64),
        tab: tab.map(str::to_owned),
        session_id: None,
        origin: block.origin,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime};

    use term_core::{Block, BlockId, BlockState, CommandOrigin};

    use super::*;

    fn block(command: Option<&str>, state: BlockState, code: Option<i32>) -> Block {
        Block {
            id: BlockId(7),
            command: command.map(str::to_owned),
            cwd: Some(PathBuf::from(r"C:\proj\src")),
            started_at: Instant::now(),
            started_wall: SystemTime::now(),
            finished_at: Some(Instant::now()),
            finished_wall: Some(SystemTime::now()),
            duration: Some(Duration::from_millis(1_250)),
            exit_code: code,
            state,
            prompt_line: 0,
            command_line: 0,
            command_col: None,
            output_start: 1,
            output_end: Some(3),
            origin: CommandOrigin::default(),
        }
    }

    fn block_from(origin: CommandOrigin) -> Block {
        Block {
            origin,
            ..block(Some("make"), BlockState::Succeeded, Some(0))
        }
    }

    #[test]
    fn finished_block_becomes_a_row() {
        let b = block(Some("cargo test"), BlockState::Failed, Some(101));
        let row = from_block(&b, Some("Selachi"), Some(r"C:\proj")).unwrap();
        assert_eq!(row.command, "cargo test");
        assert_eq!(row.cwd, r"C:\proj\src");
        assert_eq!(row.project.as_deref(), Some(r"C:\proj"));
        assert_eq!(row.tab.as_deref(), Some("Selachi"));
        assert_eq!((row.exit_code, row.duration_ms), (Some(101), Some(1_250)));
        assert!(row.started_ms.is_some_and(|t| t > 0));
    }

    #[test]
    fn the_row_keeps_who_started_the_block() {
        let agent = from_block(&block_from(CommandOrigin::Agent), None, None).unwrap();
        assert_eq!(agent.origin, CommandOrigin::Agent);
        let user = from_block(&block_from(CommandOrigin::User), None, None).unwrap();
        assert_eq!(user.origin, CommandOrigin::User);
    }

    #[test]
    fn skips_running_empty_space_prefixed_and_secret_commands() {
        assert!(from_block(&block(Some("x"), BlockState::Running, None), None, None).is_none());
        assert!(from_block(&block(None, BlockState::Failed, Some(1)), None, None).is_none());
        assert!(from_block(&block(Some("   "), BlockState::Failed, Some(1)), None, None).is_none());
        assert!(
            from_block(
                &block(Some(" cargo test"), BlockState::Succeeded, Some(0)),
                None,
                None
            )
            .is_none(),
            "a leading space hides the command from the history"
        );
        assert!(
            from_block(
                &block(Some("export API_KEY=abc"), BlockState::Succeeded, Some(0)),
                None,
                None
            )
            .is_none(),
            "secret-looking commands are not stored"
        );
    }
}
