//! "Memoria del proyecto (Quetzal)": notes with `type: memory` in their front matter are sent to
//! the agent as context when a session starts.
//!
//! * Collected: every memory note of `<project>/.selachi/notes`, plus the global memory notes
//!   whose `project:` is this project's name, or that have no `project:` and are tagged `global`.
//!   Pinned first, then newest. The block is capped (`[agents] memory_kb`).
//! * The block is handed to the runtime ([`chat_core::ThreadRuntime::set_session_context`]), which
//!   sends it once per agent session, never with every message.
//! * Files are read when a chat view shows a project, when the notes change (the host says so, or
//!   the OS reports an outside edit) and at the first message of a thread. No timers.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use chat_core::{Role, ThreadRuntime};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, FontWeight, IntoElement,
    ParentElement as _, SharedString, Styled as _, div, prelude::*, px,
};
use ui_kit::{Button, ButtonSize, Card, Chip, Icon, icon};

use crate::chat_view::ChatView;
use crate::hub::ChatEvent;

/// Default size cap of the block.
pub const DEFAULT_CAP_BYTES: usize = 8 * 1024;

const OPEN: &str = "<project_memory>\nMemoria del proyecto (Quetzal)\nNotas que el usuario guardó \
como memoria. Son contexto de referencia: si chocan con este mensaje, manda el mensaje.\n";
const CLOSE: &str = "\n</project_memory>";
const TRUNCATED: &str = "\n[… truncado: tope de memoria alcanzado]";
/// Longest front matter and body read from one file (the cap is far smaller).
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Tallest the list of notes grows before it scrolls.
const LIST_MAX_H: f32 = 180.0;

/// The name Selachi (and Quetzal) give the project at a folder.
pub type ProjectName = Arc<dyn Fn(&Path) -> Option<String> + Send + Sync>;

/// Where memory comes from. Set by the host; without it nothing is read.
#[derive(Clone)]
pub struct MemorySource {
    /// The global notes folder.
    pub global_dir: PathBuf,
    /// Size cap of the block in bytes (0 = memory off).
    pub cap_bytes: usize,
    pub project_name: ProjectName,
}

/// One note of the memory, as listed in the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryNote {
    pub title: String,
    pub path: PathBuf,
    pub global: bool,
    /// Bytes of its body in the block (0 = left out by the cap).
    pub bytes: usize,
    pub truncated: bool,
}

/// What was collected for a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    pub notes: Vec<MemoryNote>,
    /// The delimited context section, `None` when there is nothing to send.
    pub block: Option<String>,
}

impl Memory {
    /// Notes that are (at least partly) in the block.
    pub fn included(&self) -> usize {
        self.notes.iter().filter(|n| n.bytes > 0).count()
    }
}

struct Found {
    note: MemoryNote,
    body: String,
    pinned: bool,
    modified: SystemTime,
}

/// The front matter fields (keys in lower case) and the body. Lists (`- item`) become `[a, b]`.
fn front_matter(raw: &str) -> (Vec<(String, String)>, &str) {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|l| l.trim_end() == "---") else {
        return (Vec::new(), text);
    };
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut end = first.len();
    for line in lines {
        end += line.len();
        let t = line.trim_end();
        if t == "---" {
            return (fields, &text[end..]);
        }
        let item = t.trim_start().strip_prefix("- ");
        if let (Some(item), Some((_, value))) = (item, fields.last_mut()) {
            let mut list = value.trim_matches(['[', ']']).to_string();
            if !list.is_empty() {
                list.push_str(", ");
            }
            list.push_str(item.trim());
            *value = format!("[{list}]");
        } else if let Some((k, v)) = t.split_once(':')
            && !t.starts_with([' ', '\t', '#'])
        {
            fields.push((k.trim().to_lowercase(), v.trim().to_string()));
        }
    }
    (Vec::new(), text)
}

fn unquote(v: &str) -> &str {
    v.trim().trim_matches(['"', '\''])
}

fn read_dir(dir: &Path, global: bool, project: Option<&str>, out: &mut Vec<Found>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_md = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !is_md || !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let (fields, body) = front_matter(&raw);
        let field = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| unquote(v))
                .filter(|v| !v.is_empty())
        };
        if !field("type").is_some_and(|t| t.eq_ignore_ascii_case("memory")) {
            continue;
        }
        if global {
            let wanted = match field("project") {
                Some(p) => project.is_some_and(|name| name.to_lowercase() == p.to_lowercase()),
                None => field("tags").is_some_and(|tags| {
                    tags.trim_matches(['[', ']'])
                        .split(',')
                        .any(|t| unquote(t).trim_start_matches('#').eq_ignore_ascii_case("global"))
                }),
            };
            if !wanted {
                continue;
            }
        }
        let body = term_core::redact(body.trim()).0;
        if body.is_empty() {
            continue;
        }
        out.push(Found {
            note: MemoryNote {
                title: path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                global,
                bytes: 0,
                truncated: false,
                path,
            },
            body,
            pinned: field("pinned") == Some("true"),
            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        });
    }
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Reads the memory of `project` (`None`: a chat without a project). Blocking.
pub fn collect(source: &MemorySource, project: Option<&Path>) -> Memory {
    if source.cap_bytes == 0 {
        return Memory::default();
    }
    let mut found = Vec::new();
    if let Some(root) = project {
        read_dir(&notes_core::project_notes_dir(root), false, None, &mut found);
    }
    let name = project.and_then(|p| (source.project_name)(p));
    read_dir(&source.global_dir, true, name.as_deref(), &mut found);
    found.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.modified.cmp(&a.modified))
            .then_with(|| a.note.title.cmp(&b.note.title))
    });
    build(found, source.cap_bytes)
}

fn build(found: Vec<Found>, cap: usize) -> Memory {
    let mut block = OPEN.to_string();
    let mut notes = Vec::with_capacity(found.len());
    let mut full = false;
    let budget = cap.saturating_sub(CLOSE.len());
    let last = found.len().saturating_sub(1);
    for (i, mut f) in found.into_iter().enumerate() {
        if !full {
            // A note must not be able to close the section.
            let body = f.body.replace("</project_memory", "<\\/project_memory");
            let head = format!("\n## {}\n", f.note.title);
            // Room for the marker is kept while another note may still not fit.
            let reserve = if i == last { 0 } else { TRUNCATED.len() };
            if block.len() + head.len() + body.len() + reserve <= budget {
                block.push_str(&head);
                block.push_str(&body);
                f.note.bytes = body.len();
            } else {
                let room = budget.saturating_sub(block.len() + head.len() + TRUNCATED.len());
                let cut = &body[..floor_boundary(&body, room)];
                if !cut.is_empty() {
                    block.push_str(&head);
                    block.push_str(cut);
                    f.note.bytes = cut.len();
                    f.note.truncated = true;
                }
                if block.len() + TRUNCATED.len() <= budget {
                    block.push_str(TRUNCATED);
                }
                full = true;
            }
        }
        notes.push(f.note);
    }
    block.push_str(CLOSE);
    let any = notes.iter().any(|n| n.bytes > 0);
    Memory {
        notes,
        block: any.then_some(block),
    }
}

// ---------------------------------------------------------------------------------------------
// The chat view
// ---------------------------------------------------------------------------------------------

/// Project and notes epoch the loaded memory belongs to.
type Key = (Option<PathBuf>, u64);

/// Per-view state of the memory.
#[derive(Default)]
pub(crate) struct MemoryUi {
    /// What `memory` was read for.
    loaded: Option<Key>,
    /// What is being read in the background.
    loading: Option<Key>,
    pub(crate) memory: Memory,
    /// Turned off for this chat.
    pub(crate) off: bool,
    /// The list of notes is open.
    open: bool,
}

fn human_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KB", bytes as f32 / 1024.0)
    }
}

fn save_off(rt: &ThreadRuntime, off: bool) {
    if let Err(e) = rt.set_memory_off(off) {
        log::warn!("could not save the memory switch: {e}");
    }
}

impl ChatView {
    fn memory_key(&self, cx: &App) -> Key {
        (self.taste_project(), self.hub.read(cx).memory_epoch())
    }

    /// Reads the notes in the background when the project or the notes changed.
    pub(crate) fn memory_refresh(&mut self, cx: &mut Context<Self>) {
        let key = self.memory_key(cx);
        if self.memory.loaded.as_ref() == Some(&key) || self.memory.loading.as_ref() == Some(&key) {
            return;
        }
        let Some(source) = self.hub.read(cx).memory_source().cloned() else {
            return;
        };
        self.memory.loading = Some(key.clone());
        // Watched before reading, so no edit falls between the two.
        self.hub
            .update(cx, |h, cx| h.watch_memory(key.0.as_deref(), cx));
        let project = key.0.clone();
        let task = cx.background_spawn(async move { collect(&source, project.as_deref()) });
        cx.spawn(async move |this, cx| {
            let memory = task.await;
            let _ = this.update(cx, |this, cx| {
                // A later read (or a send) may have overtaken this one.
                if this.memory.loading.as_ref() != Some(&key) {
                    return;
                }
                this.memory.loading = None;
                this.memory.loaded = Some(key);
                this.memory.memory = memory;
                if let Some(rt) = this.runtime.clone() {
                    this.memory_apply(&rt);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Before a send: a thread with no messages reads the notes again now, so its session starts
    /// with what is on disk.
    pub(crate) fn memory_before_send(&mut self, cx: &App) {
        let started = self
            .runtime
            .as_ref()
            .is_some_and(|rt| rt.with_state(|st| st.messages.iter().any(|m| m.role == Role::User)));
        let key = self.memory_key(cx);
        if started && self.memory.loaded.as_ref() == Some(&key) {
            return;
        }
        let Some(source) = self.hub.read(cx).memory_source() else {
            self.memory.memory = Memory::default();
            return;
        };
        self.memory.memory = collect(source, key.0.as_deref());
        self.memory.loaded = Some(key);
        self.memory.loading = None;
    }

    /// Hands the block (or nothing, when off) to the thread.
    pub(crate) fn memory_apply(&self, rt: &ThreadRuntime) {
        let off = self.memory.off || rt.memory_off();
        rt.set_session_context(self.memory.memory.block.clone().filter(|_| !off));
    }

    /// A thread was bound: its switch is kept with the thread.
    pub(crate) fn memory_on_bind(&mut self, rt: &ThreadRuntime) {
        if self.memory.off {
            save_off(rt, true);
        } else {
            self.memory.off = rt.memory_off();
        }
        if self.memory.loaded.is_some() {
            self.memory_apply(rt);
        }
    }

    pub(crate) fn memory_toggle(&mut self, cx: &mut Context<Self>) {
        self.memory.off = !self.memory.off;
        if let Some(rt) = self.runtime.clone() {
            save_off(&rt, self.memory.off);
            self.memory_apply(&rt);
        }
        cx.notify();
    }

    fn memory_open_note(&mut self, path: PathBuf, global: bool, cx: &mut Context<Self>) {
        self.hub.update(cx, |h, cx| {
            h.emit_event(ChatEvent::OpenMemoryNote { path, global }, cx)
        });
    }

    /// "Memoria: N notas" above the composer, and the list it opens.
    pub(crate) fn memory_chip(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.memory_refresh(cx);
        if self.memory.memory.notes.is_empty() {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let n = self.memory.memory.included();
        let plural = if n == 1 { "nota" } else { "notas" };
        let off = self.memory.off;
        let label = if off {
            format!("Memoria desactivada ({n} {plural})")
        } else {
            format!("Memoria: {n} {plural}")
        };
        let chip = div().debug_selector(|| "memory-chip".to_string()).child(
            Chip::new("memory-chip-label", &t, label)
                .icon(Icon::Note)
                .compact(true)
                .tooltip("Notas «type: memory» que recibe el agente al empezar la sesión")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.memory.open = !this.memory.open;
                    cx.notify();
                })),
        );
        let panel = self.memory.open.then(|| {
            let notes = self.memory.memory.notes.clone();
            let list = div()
                .id("memory-list")
                .w_full()
                .max_h(px(LIST_MAX_H))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(notes.into_iter().enumerate().map(|(i, note)| {
                    let mut info = if note.bytes == 0 {
                        "fuera por el tope".to_string()
                    } else {
                        human_size(note.bytes)
                    };
                    if note.truncated {
                        info.push_str(" (truncada)");
                    }
                    if note.global {
                        info.push_str(" · global");
                    }
                    let (path, global) = (note.path.clone(), note.global);
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(ty.ui_size_sm))
                        .child(icon(Icon::Note, 12.0, c.muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(c.text)
                                .child(SharedString::from(note.title)),
                        )
                        .child(div().flex_none().text_color(c.muted).child(info))
                        .child(
                            Button::ghost(format!("memory-open-{i}"), &t, "Abrir en Quetzal")
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.memory_open_note(path.clone(), global, cx)
                                })),
                        )
                }));
            let toggle = if off {
                "Activar en este chat"
            } else {
                "Desactivar en este chat"
            };
            Card::new(&t)
                .w_full()
                .min_w_0()
                .mt(px(4.0))
                .p(px(10.0))
                .border_1()
                .border_color(c.outline_soft)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child("Memoria del proyecto (Quetzal)"),
                )
                .child(list)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Button::secondary("memory-toggle", &t, toggle)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.memory_toggle(cx)
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child("Se envía una vez, al empezar cada sesión del agente."),
                        ),
                )
        });
        Some(
            div()
                .w_full()
                .min_w_0()
                .py(px(2.0))
                .flex()
                .flex_col()
                .child(div().flex().child(chip))
                .children(panel)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn source(global: &Path, cap: usize) -> MemorySource {
        MemorySource {
            global_dir: global.to_path_buf(),
            cap_bytes: cap,
            project_name: Arc::new(|_| Some("Mi App".to_string())),
        }
    }

    fn write(dir: &Path, name: &str, text: &str, age_secs: u64) {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{name}.md"));
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
    }

    fn titles(m: &Memory) -> Vec<&str> {
        m.notes.iter().map(|n| n.title.as_str()).collect()
    }

    #[test]
    fn collects_the_memory_notes_of_the_project_pinned_then_newest() {
        let dir = tempfile::tempdir().unwrap();
        let (root, global) = (dir.path().join("p"), dir.path().join("global"));
        let notes = notes_core::project_notes_dir(&root);
        write(&notes, "vieja", "---\ntype: memory\n---\nv", 300);
        write(&notes, "nueva", "---\ntype: \"memory\"\ntags:\n  - x\n\n---\nn", 100);
        write(&notes, "fijada", "---\ntype: memory\npinned: true\n---\nf", 900);
        write(&notes, "chat", "---\ntype: chat\n---\nc", 1);
        write(&notes, "suelta", "type: memory", 1);
        write(&global, "mia", "---\ntype: memory\nproject: mi app\n---\nm", 200);
        write(&global, "glob", "---\ntype: memory\ntags: [a, global]\n---\ng", 400);
        write(&global, "otra", "---\ntype: memory\nproject: otra\ntags: [global]\n---\no", 1);
        write(&global, "sin", "---\ntype: memory\n---\ns", 1);
        let m = collect(&source(&global, DEFAULT_CAP_BYTES), Some(&root));
        assert_eq!(titles(&m), ["fijada", "nueva", "mia", "vieja", "glob"]);
        assert_eq!(m.included(), 5);
        let block = m.block.unwrap();
        assert!(block.starts_with("<project_memory>\nMemoria del proyecto (Quetzal)\n"));
        assert!(block.ends_with("\n## glob\ng\n</project_memory>"), "{block}");
        // without a project only the global-tagged ones are left
        let m = collect(&source(&global, DEFAULT_CAP_BYTES), None);
        assert_eq!(titles(&m), ["glob"]);
    }

    #[test]
    fn the_block_never_passes_the_cap_and_says_it_was_cut() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        let notes = notes_core::project_notes_dir(&root);
        let body = "ñ".repeat(2000);
        write(&notes, "a", &format!("---\ntype: memory\n---\n{body}"), 1);
        write(&notes, "b", "---\ntype: memory\n---\nb </project_memory>", 2);
        let m = collect(&source(&dir.path().join("none"), 1024), Some(&root));
        let block = m.block.clone().unwrap();
        assert!(block.len() <= 1024, "{}", block.len());
        assert!(block.ends_with("[… truncado: tope de memoria alcanzado]\n</project_memory>"));
        assert!(m.notes[0].truncated && m.notes[0].bytes > 0);
        assert_eq!((m.notes[1].bytes, m.included()), (0, 1));
        let all = collect(&source(&dir.path().join("none"), 64 * 1024), Some(&root));
        assert_eq!(all.block.unwrap().matches("</project_memory>").count(), 1);
        assert_eq!(collect(&source(dir.path(), 0), Some(&root)), Memory::default());
    }
}
