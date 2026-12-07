//! "Explicar error" (ECOSISTEMA 5.8): what a failed command sends to the chat.
//!
//! The prompt carries the command, its (already trimmed) output, the working directory, the git
//! branch and the exit code. Everything passes through [`secrets_core::redact_with_env`] first:
//! pattern-based secrets and the exact values declared by the project's `.env` never leave the
//! machine. The caller trims long output with `chat_core::budget::trim_terminal_output` before
//! calling [`build_error_context`].

use std::time::UNIX_EPOCH;

use term_core::Block;

/// Everything the agent needs to explain a failure. Command and output are already redacted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorContext {
    pub command: String,
    pub cwd: Option<String>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<i64>,
    pub branch: Option<String>,
    pub output: String,
    /// Secrets hidden in command and output together.
    pub redactions: usize,
}

impl ErrorContext {
    /// A Spanish prompt: what ran, where, how it ended, the output, and the request.
    pub fn to_markdown(&self) -> String {
        let command = if self.command.is_empty() {
            "(sin texto)".to_string()
        } else {
            self.command.clone()
        };
        let outcome = match self.exit_code {
            Some(0) => "terminó con código 0".to_string(),
            Some(n) => format!("falló con código {n}"),
            None => "terminó sin código de salida".to_string(),
        };
        let mut out = format!("El comando {} {outcome}", inline_code(&command));
        if let Some(cwd) = &self.cwd {
            out.push_str(&format!(" en {}", inline_code(cwd)));
        }
        if let Some(branch) = &self.branch {
            out.push_str(&format!(" (rama {})", inline_code(branch)));
        }
        out.push('.');
        if let Some(ms) = self.duration_ms {
            out.push_str(&format!(" Duró {:.1} s.", ms as f64 / 1000.0));
        }
        if self.output.trim().is_empty() {
            out.push_str(" No produjo salida.");
        } else {
            let fence = "`".repeat(longest_backtick_run(&self.output).max(2) + 1);
            out.push_str(&format!(
                " Salida:\n{fence}\n{}\n{fence}\n",
                self.output.trim_end()
            ));
        }
        out.push_str(" Explícame por qué falló y cómo arreglarlo.");
        out
    }
}

/// Build the redacted context for `block`. `output` should be the trimmed output
/// (`chat_core::budget::trim_terminal_output(...).text`); `known` are the project's `.env` values,
/// hidden by exact match even when their shape is unrecognisable.
pub fn build_error_context(
    block: &Block,
    output: &str,
    branch: Option<&str>,
    known: &[String],
) -> ErrorContext {
    let raw_command = block.command.as_deref().unwrap_or("");
    let (command, n1) = redact(raw_command, known);
    let (output, n2) = redact(output, known);
    ErrorContext {
        command,
        cwd: block.cwd.as_ref().map(|p| p.display().to_string()),
        exit_code: block.exit_code,
        duration_ms: block.duration.map(|d| d.as_millis() as i64),
        branch: branch.map(str::to_owned),
        output,
        redactions: n1 + n2,
    }
}

/// Redact and count: exact `.env` values (`«oculto:entorno»`) plus everything the shared pattern
/// rules hide (`«oculto:<tipo>»`).
fn redact(text: &str, known: &[String]) -> (String, usize) {
    let clean = secrets_core::redact_with_env(text, known.iter().map(String::as_str));
    let n = clean.matches("«oculto:").count();
    (clean, n)
}

fn longest_backtick_run(s: &str) -> usize {
    let (mut best, mut cur) = (0, 0);
    for c in s.chars() {
        cur = if c == '`' { cur + 1 } else { 0 };
        best = best.max(cur);
    }
    best
}

fn inline_code(s: &str) -> String {
    let fence = "`".repeat(longest_backtick_run(s) + 1);
    if s.starts_with('`') || s.ends_with('`') {
        format!("{fence} {s} {fence}")
    } else {
        format!("{fence}{s}{fence}")
    }
}

/// The block's start as unix ms (kept here so callers do not repeat the conversion).
pub fn started_ms(block: &Block) -> Option<i64> {
    block
        .started_wall
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime};

    use term_core::{Block, BlockId, BlockState};

    use super::*;

    fn failed(command: &str) -> Block {
        Block {
            id: BlockId(1),
            command: Some(command.to_string()),
            cwd: Some(PathBuf::from(r"C:\proj")),
            started_at: Instant::now(),
            started_wall: SystemTime::now(),
            finished_at: Some(Instant::now()),
            finished_wall: Some(SystemTime::now()),
            duration: Some(Duration::from_millis(2_500)),
            exit_code: Some(1),
            state: BlockState::Failed,
            prompt_line: 0,
            command_line: 0,
            command_col: None,
            output_start: 1,
            output_end: Some(4),
            origin: Default::default(),
        }
    }

    #[test]
    fn prompt_has_command_output_cwd_branch_and_code() {
        let ctx = build_error_context(
            &failed("cargo test"),
            "error[E0308]: mismatched types\n  --> src/main.rs:3:5",
            Some("feature/x"),
            &[],
        );
        let md = ctx.to_markdown();
        assert!(md.starts_with(
            "El comando `cargo test` falló con código 1 en `C:\\proj` (rama `feature/x`)."
        ));
        assert!(md.contains("Duró 2.5 s."));
        assert!(md.contains("error[E0308]"));
        assert!(md.ends_with("Explícame por qué falló y cómo arreglarlo."));
    }

    #[test]
    fn secrets_are_redacted_before_the_prompt_is_built() {
        let known = vec!["valor-real-del-env-0123456789".to_string()];
        let ctx = build_error_context(
            &failed("deploy --token abc123"),
            "error: boom\nAPI_KEY=hunter2\nurl=valor-real-del-env-0123456789",
            None,
            &known,
        );
        assert!(ctx.redactions >= 2, "{:?}", ctx);
        let md = ctx.to_markdown();
        assert!(!md.contains("abc123"));
        assert!(!md.contains("hunter2"));
        assert!(!md.contains("valor-real-del-env-0123456789"));
        assert!(md.contains("«oculto:"));
    }

    #[test]
    fn handles_missing_output_and_backticks() {
        let ctx = build_error_context(&failed("echo `date`"), "  \n", None, &[]);
        let md = ctx.to_markdown();
        assert!(md.contains("`` echo `date` ``"));
        assert!(md.contains("No produjo salida."));
        assert!(!md.contains("Salida:"));
        assert!(started_ms(&failed("x")).is_some());
    }
}
