//! Token economy, pure and local (no model calls): estimates, trimming of what Selachi itself
//! puts into a prompt, and the discreet "good practice" advice of the composer.
//!
//! Estimates are approximations on purpose: ~4 characters per token for text (the usual rule for
//! English and Spanish code/prose), and a bounded figure for images (the API downscales them, so
//! a screenshot costs at most a few thousand tokens whatever its size; its payload size is the
//! real cost of a huge one).

use std::fmt::Write as _;

/// Characters per token for text (a rough rule, never exact).
pub const CHARS_PER_TOKEN: u64 = 4;
/// Upper bound of the tokens one image costs (the API downscales to ~1.5 MP).
pub const IMAGE_TOKENS_MAX: u64 = 1_600;
/// Terminal output kept verbatim: the last lines.
pub const TERMINAL_TAIL_LINES: usize = 200;
/// Error and warning lines kept from the omitted head of a terminal output.
pub const TERMINAL_MAX_ERROR_LINES: usize = 40;
/// Largest diff Selachi sends inline.
pub const DIFF_MAX_BYTES: usize = 60 * 1024;
/// Quotes pasted from the chat are capped to this many bytes.
pub const QUOTE_MAX_BYTES: usize = 8 * 1024;
/// A pasted text longer than this many lines gets the "trim it" advice.
pub const PASTE_ADVICE_LINES: usize = 300;
/// A pasted text estimated above this many tokens gets the advice too.
pub const PASTE_ADVICE_TOKENS: u64 = 8_000;
/// Attachments above this total (tokens) get the advice.
pub const ATTACH_ADVICE_TOKENS: u64 = 20_000;
/// An image file above this size (bytes) is sent whole: the advice says so.
pub const IMAGE_ADVICE_BYTES: u64 = 5 * 1024 * 1024;
/// A thread with this many user turns is "long" for the new-task advice.
pub const LONG_THREAD_TURNS: usize = 8;
/// …or whose context is above this percent.
pub const LONG_THREAD_PERCENT: f32 = 60.0;

/// Estimated tokens of a text (`chars / 4`, rounded up).
pub fn estimate_text_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(CHARS_PER_TOKEN)
}

/// Estimated tokens of an image: `w * h / 750` after the API's downscale (longest side 1568 px),
/// never above [`IMAGE_TOKENS_MAX`].
pub fn estimate_image_tokens(width: u32, height: u32) -> u64 {
    let (w, h) = (width as u64, height as u64);
    if w == 0 || h == 0 {
        return IMAGE_TOKENS_MAX;
    }
    let long = w.max(h);
    let (w, h) = if long > 1568 {
        (w * 1568 / long, h * 1568 / long)
    } else {
        (w, h)
    };
    (w * h / 750).clamp(1, IMAGE_TOKENS_MAX)
}

/// Estimated tokens of a file the agent will read or receive: text by size, images at most
/// [`IMAGE_TOKENS_MAX`] (their dimensions are unknown here, so the bound is used).
pub fn estimate_file_tokens(bytes: u64, is_image: bool) -> u64 {
    if is_image {
        IMAGE_TOKENS_MAX
    } else {
        bytes.div_ceil(CHARS_PER_TOKEN)
    }
}

/// Result of [`trim_terminal_output`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trimmed {
    pub text: String,
    /// Lines that were left out (0 = the text is unchanged).
    pub omitted_lines: usize,
}

/// Whether a line of terminal output reports a problem.
pub fn is_error_line(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    [
        "error",
        "warning",
        "warn:",
        "panic",
        "failed",
        "fatal",
        "exception",
        "traceback",
        "fallo",
        "no such file",
    ]
    .iter()
    .any(|k| l.contains(k))
}

/// A long terminal output reduced to its last [`TERMINAL_TAIL_LINES`] lines, plus the error and
/// warning lines of the part left out (the last [`TERMINAL_MAX_ERROR_LINES`] of them), because the
/// cause of a failure is often far above its end.
pub fn trim_terminal_output(text: &str) -> Trimmed {
    trim_terminal_output_with(text, TERMINAL_TAIL_LINES, TERMINAL_MAX_ERROR_LINES)
}

pub fn trim_terminal_output_with(text: &str, tail: usize, max_errors: usize) -> Trimmed {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= tail {
        return Trimmed {
            text: text.to_string(),
            omitted_lines: 0,
        };
    }
    let split = lines.len() - tail;
    let (head, rest) = lines.split_at(split);
    let omitted = head.len();
    let errors: Vec<&str> = head.iter().copied().filter(|l| is_error_line(l)).collect();
    let kept_errors = &errors[errors.len().saturating_sub(max_errors)..];
    let mut out = String::new();
    let _ = writeln!(out, "… {omitted} líneas anteriores omitidas");
    if !kept_errors.is_empty() {
        let _ = writeln!(
            out,
            "… errores y avisos de esas líneas ({} de {}):",
            kept_errors.len(),
            errors.len()
        );
        for l in kept_errors {
            out.push_str(l);
            out.push('\n');
        }
    }
    let _ = writeln!(out, "… últimas {} líneas:", rest.len());
    for l in rest {
        out.push_str(l);
        out.push('\n');
    }
    Trimmed {
        text: out,
        omitted_lines: omitted,
    }
}

/// A diff capped to `max_bytes`. Several files: whole file sections are kept in order while they
/// fit, and the files left out are listed with their `+`/`-` counts. One file: its first lines
/// are kept and the rest is counted. Pure text in, text out; the input is never changed when it
/// already fits.
pub fn cap_diff(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let sections = split_diff_sections(text);
    if sections.len() > 1 {
        return cap_sections(&sections, max_bytes);
    }
    cap_lines(text, max_bytes)
}

/// Splits at each `diff --git` line. The first piece is whatever precedes the first file.
fn split_diff_sections(text: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = vec![0];
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if offset > 0 && line.starts_with("diff --git ") {
            starts.push(offset);
        }
        offset += line.len();
    }
    let mut out = Vec::new();
    for (i, &s) in starts.iter().enumerate() {
        let e = starts.get(i + 1).copied().unwrap_or(text.len());
        out.push(&text[s..e]);
    }
    out
}

fn section_name(section: &str) -> String {
    section
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("diff --git "))
        .and_then(|l| l.rsplit(" b/").next())
        .map(str::to_string)
        .unwrap_or_else(|| "(sin nombre)".into())
}

fn section_counts(section: &str) -> (usize, usize) {
    let mut add = 0;
    let mut del = 0;
    for l in section.lines() {
        if l.starts_with('+') && !l.starts_with("+++") {
            add += 1;
        } else if l.starts_with('-') && !l.starts_with("---") {
            del += 1;
        }
    }
    (add, del)
}

fn cap_sections(sections: &[&str], max_bytes: usize) -> String {
    // Room for the summary of what is left out.
    let budget = max_bytes.saturating_sub(1024);
    let mut out = String::new();
    let mut skipped: Vec<(String, usize, usize)> = Vec::new();
    for s in sections {
        if out.len() + s.len() <= budget {
            out.push_str(s);
        } else {
            let (add, del) = section_counts(s);
            skipped.push((section_name(s), add, del));
        }
    }
    if !skipped.is_empty() {
        let _ = writeln!(
            out,
            "\n… {} archivos omitidos por tamaño (el agente puede leerlos con git diff):",
            skipped.len()
        );
        for (name, add, del) in skipped.iter().take(200) {
            let _ = writeln!(out, "- {name} (+{add} −{del})");
        }
    }
    out
}

fn cap_lines(text: &str, max_bytes: usize) -> String {
    let budget = max_bytes.saturating_sub(256);
    let mut out = String::new();
    let mut used = 0;
    let mut kept = 0;
    let total = text.lines().count();
    for l in text.split_inclusive('\n') {
        if used + l.len() > budget {
            break;
        }
        used += l.len();
        kept += 1;
        out.push_str(l);
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "… recortado: {} líneas omitidas de {total}",
        total.saturating_sub(kept)
    );
    out
}

/// Quote cut to [`QUOTE_MAX_BYTES`] at a char boundary, with a note.
pub fn cap_quote(text: &str) -> String {
    if text.len() <= QUOTE_MAX_BYTES {
        return text.to_string();
    }
    let mut end = QUOTE_MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (cita recortada)", &text[..end])
}

// ---------------------------------------------------------------------------------------------
// Advice (discreet, local, dismissible)
// ---------------------------------------------------------------------------------------------

/// A hint the composer may show. Never blocks anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advice {
    /// The thread is long and the new message looks like another task.
    NewThread,
    /// A pasted text is long: offer to keep the tail and the errors.
    LargePaste { lines: usize, tokens: u64 },
    /// The attachments weigh a lot in tokens or bytes.
    LargeAttachments {
        tokens: u64,
        files: usize,
        heavy_image: bool,
    },
}

/// Whether `message` looks like a different task than `last_user` (the last message of the
/// thread), on a long thread. Word overlap on content words: fewer than a quarter of the smaller
/// set in common counts as another task. Unknown or very short texts are never "new".
pub fn looks_like_new_task(
    turns: usize,
    context_percent: Option<f32>,
    message: &str,
    last_user: Option<&str>,
) -> bool {
    let long =
        turns >= LONG_THREAD_TURNS || context_percent.is_some_and(|p| p >= LONG_THREAD_PERCENT);
    if !long || message.split_whitespace().count() < 4 {
        return false;
    }
    let Some(last) = last_user else {
        return false;
    };
    let a = content_words(message);
    let b = content_words(last);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let shared = a.iter().filter(|w| b.contains(w)).count();
    shared * 4 < a.len().min(b.len())
}

fn content_words(text: &str) -> Vec<String> {
    let mut v: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
        .map(|w| w.to_lowercase())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Advice for a pasted text, `None` when it is short.
pub fn paste_advice(text: &str) -> Option<Advice> {
    let lines = text.lines().count();
    let tokens = estimate_text_tokens(text);
    (lines > PASTE_ADVICE_LINES || tokens >= PASTE_ADVICE_TOKENS)
        .then_some(Advice::LargePaste { lines, tokens })
}

/// Attachments as `(bytes, is_image)`. `None` when they are small.
pub fn attachments_advice(files: &[(u64, bool)]) -> Option<Advice> {
    let tokens: u64 = files
        .iter()
        .map(|(b, img)| estimate_file_tokens(*b, *img))
        .sum();
    let heavy_image = files
        .iter()
        .any(|(b, img)| *img && *b >= IMAGE_ADVICE_BYTES);
    (tokens >= ATTACH_ADVICE_TOKENS || heavy_image).then_some(Advice::LargeAttachments {
        tokens,
        files: files.len(),
        heavy_image,
    })
}

/// Plain-language reason of an advice (the "Por qué" link).
pub fn advice_why(advice: Advice) -> String {
    match advice {
        Advice::NewThread => "Cada mensaje de un hilo largo reenvía todo lo anterior al modelo. \
             Con otra tarea, un hilo nuevo empieza con el contexto limpio y gasta mucho menos \
             por mensaje."
            .to_string(),
        Advice::LargePaste { lines, tokens } => format!(
            "Lo pegado tiene {lines} líneas (≈{} tokens). Casi siempre basta con las últimas \
             líneas y los errores, y el resto gasta contexto en cada turno.",
            format_k(tokens)
        ),
        Advice::LargeAttachments {
            tokens,
            files,
            heavy_image,
        } => {
            let img = if heavy_image {
                " Una imagen pesa mucho en bytes: se envía entera aunque el modelo la reduzca."
            } else {
                ""
            };
            format!(
                "{files} adjunto(s) ≈{} tokens de contexto.{img} Quitarlo no impide que el agente \
                 lea el archivo por su ruta si lo necesita.",
                format_k(tokens)
            )
        }
    }
}

/// `1.2k` / `350` for the notices.
pub fn format_k(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_tokens_are_chars_over_four_rounded_up() {
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("abcd"), 1);
        assert_eq!(estimate_text_tokens("abcde"), 2);
        // counts characters, not bytes: "ñ" is one
        assert_eq!(estimate_text_tokens("ñññññ"), 2);
    }

    #[test]
    fn image_tokens_are_bounded() {
        assert_eq!(estimate_image_tokens(1568, 1568), IMAGE_TOKENS_MAX);
        assert_eq!(estimate_image_tokens(20_000, 20_000), IMAGE_TOKENS_MAX);
        assert_eq!(estimate_image_tokens(100, 100), 13);
        assert_eq!(estimate_image_tokens(0, 10), IMAGE_TOKENS_MAX);
        assert_eq!(estimate_file_tokens(10 << 20, true), IMAGE_TOKENS_MAX);
        assert_eq!(estimate_file_tokens(4000, false), 1000);
    }

    #[test]
    fn short_terminal_output_is_untouched() {
        let t = "a\nb\nc";
        let r = trim_terminal_output_with(t, 10, 5);
        assert_eq!(r.text, t);
        assert_eq!(r.omitted_lines, 0);
    }

    #[test]
    fn long_terminal_output_keeps_tail_and_the_errors_of_the_head() {
        let mut lines: Vec<String> = (0..50).map(|i| format!("step {i}")).collect();
        lines.insert(3, "error[E0382]: borrow of moved value".into());
        lines.insert(10, "warning: unused variable".into());
        lines.insert(12, "fine line".into());
        let text = lines.join("\n");
        let r = trim_terminal_output_with(&text, 5, 10);
        assert_eq!(r.omitted_lines, lines.len() - 5);
        assert!(r.text.contains("error[E0382]"));
        assert!(r.text.contains("warning: unused variable"));
        assert!(!r.text.contains("fine line"));
        assert!(r.text.contains("step 49"));
        assert!(r.text.ends_with("step 49\n"));
    }

    #[test]
    fn only_the_last_max_errors_of_the_head_are_kept() {
        let text: String = (0..30)
            .map(|i| format!("error {i}\n"))
            .chain((0..5).map(|i| format!("tail {i}\n")))
            .collect();
        let r = trim_terminal_output_with(&text, 5, 3);
        assert!(r.text.contains("error 29"));
        assert!(r.text.contains("error 27"));
        assert!(!r.text.contains("error 26"));
        assert!(r.text.contains("(3 de 30)"));
    }

    #[test]
    fn the_default_terminal_trim_uses_two_hundred_lines() {
        let text: String = (0..1000).map(|i| format!("l{i}\n")).collect();
        let r = trim_terminal_output(&text);
        assert_eq!(r.omitted_lines, 800);
        assert!(r.text.contains("l999") && r.text.contains("l800"));
        assert!(!r.text.contains("l799\n"));
    }

    fn two_files() -> String {
        let big: String = (0..400)
            .map(|i| format!("+line {i} of the big file\n"))
            .collect();
        format!(
            "diff --git a/small.rs b/small.rs\n--- a/small.rs\n+++ b/small.rs\n+one\n-two\n\
             diff --git a/big.rs b/big.rs\n--- a/big.rs\n+++ b/big.rs\n{big}\
             diff --git a/last.rs b/last.rs\n--- a/last.rs\n+++ b/last.rs\n+x\n+y\n"
        )
    }

    #[test]
    fn small_diff_is_untouched_and_big_multi_file_diff_lists_what_is_left_out() {
        let d = two_files();
        assert_eq!(cap_diff(&d, 1 << 20), d);
        let capped = cap_diff(&d, 4096);
        assert!(capped.len() <= 4096, "len {}", capped.len());
        assert!(capped.contains("diff --git a/small.rs"));
        assert!(!capped.contains("line 399"));
        assert!(capped.contains("archivos omitidos"));
        assert!(capped.contains("- big.rs (+400 −0)"));
    }

    #[test]
    fn single_file_diff_is_cut_by_lines_with_a_count() {
        let body: String = (0..2000).map(|i| format!("+{i:05}\n")).collect();
        let capped = cap_diff(&body, 1000);
        assert!(capped.len() <= 1000 + 64);
        assert!(capped.contains("líneas omitidas de 2000"));
        assert!(capped.starts_with("+00000"));
    }

    #[test]
    fn quotes_are_cut_on_a_char_boundary() {
        let q = "ñ".repeat(QUOTE_MAX_BYTES);
        let c = cap_quote(&q);
        assert!(c.ends_with("(cita recortada)"));
        assert_eq!(cap_quote("hola"), "hola");
    }

    #[test]
    fn new_task_needs_a_long_thread_and_an_unrelated_message() {
        let last = "Revisa el parser de los comandos del terminal y los tests de integración";
        // short thread: never
        assert!(!looks_like_new_task(
            2,
            Some(10.0),
            "Ahora arregla el color del botón de guardar",
            Some(last)
        ));
        // long thread, unrelated: yes
        assert!(looks_like_new_task(
            9,
            None,
            "Ahora arregla el color del botón de guardar",
            Some(last)
        ));
        // long by context, unrelated: yes
        assert!(looks_like_new_task(
            1,
            Some(80.0),
            "Ahora arregla el color del botón de guardar",
            Some(last)
        ));
        // long, same topic: no
        assert!(!looks_like_new_task(
            9,
            None,
            "Sigue con el parser de comandos y añade tests",
            Some(last)
        ));
        // too short to tell
        assert!(!looks_like_new_task(9, None, "ok, gracias", Some(last)));
        // no previous message
        assert!(!looks_like_new_task(
            9,
            None,
            "Ahora arregla el color del botón",
            None
        ));
    }

    #[test]
    fn paste_advice_thresholds() {
        assert_eq!(paste_advice("pocas\nlíneas"), None);
        let big: String = (0..PASTE_ADVICE_LINES + 1)
            .map(|i| format!("{i}\n"))
            .collect();
        assert!(matches!(
            paste_advice(&big),
            Some(Advice::LargePaste { lines, .. }) if lines == PASTE_ADVICE_LINES + 1
        ));
        let wide = "x".repeat(PASTE_ADVICE_TOKENS as usize * 4);
        assert!(paste_advice(&wide).is_some());
    }

    #[test]
    fn attachment_advice_by_tokens_or_heavy_image() {
        assert_eq!(attachments_advice(&[(1000, false)]), None);
        // a text file of 100 KB ≈ 25k tokens
        assert!(matches!(
            attachments_advice(&[(100 * 1024, false)]),
            Some(Advice::LargeAttachments {
                files: 1,
                heavy_image: false,
                ..
            })
        ));
        // a 6 MB screenshot is heavy in bytes even though its tokens are bounded
        assert!(matches!(
            attachments_advice(&[(6 << 20, true)]),
            Some(Advice::LargeAttachments {
                heavy_image: true,
                ..
            })
        ));
        assert_eq!(attachments_advice(&[(200_000, true)]), None);
    }

    #[test]
    fn advice_reasons_are_spanish_and_mention_the_numbers() {
        let why = advice_why(Advice::LargePaste {
            lines: 900,
            tokens: 12_345,
        });
        assert!(why.contains("900 líneas") && why.contains("12.3k"));
        assert!(advice_why(Advice::NewThread).contains("hilo nuevo"));
    }
}
