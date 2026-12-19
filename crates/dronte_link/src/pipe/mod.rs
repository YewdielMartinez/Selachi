//! Named-pipe transport of the bridge.
//!
//! Each side listens on its own pipe:
//! - Dronte server: `\\.\pipe\dronte-bridge-<user>`
//! - Selachi server: `\\.\pipe\selachi-bridge-<user>`
//!
//! `<user>` is the current Windows user name reduced to `[A-Za-z0-9_-]`, same scheme as
//! Selachi's approvals pipe. On Windows the server creates each instance with a protected
//! DACL that grants only the current user (object owner) and SYSTEM, rejects remote clients
//! and takes the name with `FILE_FLAG_FIRST_PIPE_INSTANCE` so another process cannot squat it.
//!
//! The accept loop blocks in `ConnectNamedPipe`: there is no timer and no polling while idle.
//! Each connection runs its handler on its own thread, up to [`MAX_CONNECTIONS`] at once.

/// Sanitizes an identity (user name or SID) into a pipe name with `prefix`.
fn named_pipe(prefix: &str, identity: &str) -> String {
    let clean: String = identity
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    format!(
        r"\\.\pipe\{prefix}-{}",
        if clean.is_empty() { "user" } else { &clean }
    )
}

/// Sanitizes an identity (user name or SID) into Dronte's pipe name for that identity.
pub fn pipe_name_for(identity: &str) -> String {
    named_pipe("dronte-bridge", identity)
}

/// Dronte's pipe name for the current user (`%USERNAME%`, falling back to `%USER%`).
pub fn current_pipe_name() -> String {
    pipe_name_for(&current_user())
}

/// Sanitizes an identity (user name or SID) into Selachi's pipe name for that identity.
pub fn selachi_pipe_name_for(identity: &str) -> String {
    named_pipe("selachi-bridge", identity)
}

/// Selachi's pipe name for the current user (`%USERNAME%`, falling back to `%USER%`).
pub fn current_selachi_pipe_name() -> String {
    selachi_pipe_name_for(&current_user())
}

fn current_user() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

/// Maximum connections served at the same time.
pub const MAX_CONNECTIONS: usize = 16;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{connect, serve, Connection, ConnectionCanceller, ServerHandle};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_names_are_per_side_and_safe() {
        assert_eq!(pipe_name_for("ana"), r"\\.\pipe\dronte-bridge-ana");
        assert_eq!(
            pipe_name_for("S-1-5-21-1234-5678"),
            r"\\.\pipe\dronte-bridge-S-1-5-21-1234-5678"
        );
        assert_eq!(
            pipe_name_for(r"..\evil user"),
            r"\\.\pipe\dronte-bridge-eviluser"
        );
        assert_eq!(pipe_name_for(""), r"\\.\pipe\dronte-bridge-user");
        assert_eq!(pipe_name_for("///"), r"\\.\pipe\dronte-bridge-user");
        assert_eq!(selachi_pipe_name_for("ana"), r"\\.\pipe\selachi-bridge-ana");
        assert_eq!(selachi_pipe_name_for(""), r"\\.\pipe\selachi-bridge-user");
        assert!(current_pipe_name().starts_with(r"\\.\pipe\dronte-bridge-"));
        assert!(current_selachi_pipe_name().starts_with(r"\\.\pipe\selachi-bridge-"));
    }
}
