use super::{Classifier, Tok};

/// What a piece of text is, in the theme's vocabulary.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Tint {
    /// Errors, failures, removed lines.
    Error,
    /// Warnings, deprecations, modified files.
    Warning,
    /// Passed tests, done, added lines.
    Success,
    /// Secondary details: durations, sizes, stack frames, diff headers.
    Muted,
    /// Paths, URLs, hunk headers, informational labels.
    Accent,
    /// The program of a typed command (`aws`, `git`).
    Command,
    /// A subcommand of a typed command (`ssm`, `start-session`, `commit`).
    Subcommand,
    /// An option of a typed command (`--target`, `-m`).
    Flag,
    /// A quoted argument of a typed command.
    String,
}

/// Fills `out` with one entry per byte of `text` (`None` = leave the colour alone).
pub fn classify(text: &str, out: &mut Vec<Option<Tint>>) {
    out.clear();
    out.resize(text.len(), None);
    if text.bytes().all(|b| b == b' ' || b == b'\t') {
        return;
    }
    let toks = tokens(text);
    let mut c = Classifier {
        text,
        out,
        toks: &toks,
    };
    c.line_rules();
    c.token_rules();
}

/// Fills `out` for a command the user typed: `text[from..]` is the command (the prompt before
/// `from` is left alone). `head` is `false` on a wrapped continuation line, whose first word is
/// an argument, not the program.
pub fn classify_command(text: &str, from: usize, head: bool, out: &mut Vec<Option<Tint>>) {
    out.clear();
    out.resize(text.len(), None);
    let mut c = Classifier {
        text,
        out,
        toks: &[],
    };
    c.command_rules(from, head, false);
}

fn tokens(text: &str) -> Vec<Tok> {
    let mut toks = Vec::with_capacity(8);
    let mut start = None;
    for (i, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                toks.push((s, i));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        toks.push((s, text.len()));
    }
    toks
}

impl<'a> Classifier<'a> {
    pub(super) fn tok(&self, i: usize) -> &'a str {
        let (a, b) = self.toks[i];
        &self.text[a..b]
    }

    pub(super) fn paint(&mut self, a: usize, b: usize, tint: Tint) {
        for slot in &mut self.out[a..b] {
            *slot = Some(tint);
        }
    }

    pub(super) fn paint_tok(&mut self, i: usize, tint: Tint) {
        let (a, b) = self.toks[i];
        self.paint(a, b, tint);
    }

    pub(super) fn paint_to_end(&mut self, from: usize, tint: Tint) {
        let end = self.text.trim_end().len();
        if from < end {
            self.paint(from, end, tint);
        }
    }
}
