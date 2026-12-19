//! The terminal view entity: owns the PTY session, pumps its events, handles input.
//!
//! Painting lives in [`crate::terminal_element`].
//!
//! The halves live in child modules: [`session`] (spawn / events / lifecycle), [`input`] (typing,
//! clipboard, keys, context menu) and [`selection`] (text selection and its auto-scroll).

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui::{
    App, Bounds, Context, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Hsla,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Render, SharedString, Task, UTF16Selection, Window, div, font, prelude::*, px,
};
use store::config::{Config, CursorStyle, Profile};
use term_core::{Block, Palette, Rgb8, Session, SessionConfig, SpawnOptions};
use theme::{Radius, TerminalColors, Theme, Typography};

use crate::app_shell::TERM_PAD;
use crate::block_ui::BlockUi;
use crate::terminal_element::{PaintState, TerminalElement};

#[path = "terminal_view/input.rs"]
mod input;
#[path = "terminal_view/selection.rs"]
mod selection;
#[path = "terminal_view/session.rs"]
mod session;
#[cfg(test)]
#[path = "terminal_view/tests.rs"]
mod tests;

/// What a terminal tells the rest of the window (breadcrumb, tab label, git pill).
#[derive(Clone, Debug)]
pub enum TerminalEvent {
    /// The shell's working directory changed (OSC 7).
    CwdChanged(PathBuf),
    /// A command block started (OSC 133 `C`): the tab is `Working`.
    CommandStarted,
    /// A command block finished, with its exit code when the shell reported one.
    CommandFinished(Option<i32>),
    /// The context menu asks for the history of this project ("Mis comandos recientes").
    RecentCommands,
    /// The finished block itself (command, duration, exit code), for notifications.
    BlockFinished(Block),
    /// Ctrl+click on a path of the output that exists on disk.
    OpenPath {
        path: PathBuf,
        line: Option<u32>,
        col: Option<u32>,
        is_dir: bool,
    },
    /// Shift+click on a path of the output that exists on disk: reveal it in the Explorer.
    RevealPath { path: PathBuf },
    /// "Arreglar con agente" on a failed block: the block and its output (not redacted yet).
    FixWithAgent { block: Block, output: String },
    /// "Explicar error" on a failed block: the chat gets the redacted command and output.
    ExplainError { block: Block, output: String },
    /// "Enviar al chat" on the selection: the text and the directory it came from. The host puts
    /// it in the chat composer as a code block.
    SendToChat { text: String, cwd: Option<PathBuf> },
    /// "Enviar a nota" on the selection: the text and the directory it came from.
    SendToNote { text: String, cwd: Option<PathBuf> },
    /// "Explicar con agente" on the selection: the text and the directory it came from.
    ExplainWithAgent { text: String, cwd: Option<PathBuf> },
}

/// The process job a terminal's shell is born in (`proc_svc` owner of its tab): the shell and every
/// process it starts are tracked, and what outlives the tab is reported as an orphan.
#[derive(Clone)]
pub struct JobCtx {
    pub tracker: ui_procs::SharedTracker,
    /// Owner id in the tracker (the tab's entity id).
    pub owner: u64,
    /// Raw handle of the owner's job (owned by the tracker; valid until the owner is removed).
    pub handle: isize,
}

/// Environment the shell integration reads (`[terminal.completion]` of `config.toml`). The shell
/// installs it as a global and refreshes it on every config reload, so new tabs pick up changes.
#[derive(Default)]
pub struct TermEnv(pub Vec<(String, String)>);

impl gpui::Global for TermEnv {}

/// The `[terminal]` settings and the shell `[[profiles]]` of `config.toml`. The shell installs it as
/// a global and refreshes it on every config reload. New tabs read the shell, the profile and the
/// scrollback when they are built; the cursor, copy-on-select and Ctrl+V are read live, every time
/// they matter.
#[derive(Clone, Debug, PartialEq)]
pub struct TermSettings {
    /// `terminal.default_profile`: name of the profile new tabs open (empty = automatic).
    pub default_profile: String,
    pub profiles: Vec<Profile>,
    /// `terminal.scrollback`, as written (clamped by [`TermSettings::scrollback_lines`]).
    pub scrollback: u32,
    pub cursor_style: CursorStyle,
    pub copy_on_select: bool,
    pub paste_ctrl_v: bool,
    /// `terminal.smart_tint`: subtle theme colours on uncoloured output (read live by the painter).
    pub smart_tint: bool,
}

impl Default for TermSettings {
    fn default() -> Self {
        Self::from_config(&Config::default())
    }
}

impl gpui::Global for TermSettings {}

/// Most scrollback lines `config.toml` accepts (`Config::validate`).
pub const MAX_SCROLLBACK: usize = 1_000_000;

impl TermSettings {
    pub fn from_config(config: &Config) -> Self {
        let t = &config.terminal;
        Self {
            default_profile: t.default_profile.clone(),
            profiles: config.profiles.clone(),
            scrollback: t.scrollback,
            cursor_style: t.cursor_style,
            copy_on_select: t.copy_on_select,
            paste_ctrl_v: t.paste_ctrl_v,
            smart_tint: t.smart_tint,
        }
    }

    /// Scrollback lines a new session keeps, within what the config accepts.
    pub fn scrollback_lines(&self) -> usize {
        (self.scrollback as usize).min(MAX_SCROLLBACK)
    }

    /// The settings in force: the shell's global, or the defaults (examples, tests).
    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }
}

/// What a new tab runs.
#[derive(Debug, PartialEq)]
pub(crate) struct ShellPlan {
    pub program: String,
    pub args: Vec<String>,
    /// The profile's starting folder (only used when the tab has no folder of its own).
    pub cwd: Option<PathBuf>,
    /// The profile's environment variables (they win over the app's).
    pub env: Vec<(String, String)>,
    /// Shown over the terminal: the profile could not be used.
    pub hint: Option<String>,
    /// Started instead when the profile's program fails to spawn.
    pub fallback: Option<(String, Vec<String>)>,
}

/// Is `program` a PowerShell (it then gets the shell integration of the automatic shell)?
fn is_powershell(program: &str) -> bool {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .trim_matches('"')
        .to_ascii_lowercase();
    matches!(name.trim_end_matches(".exe"), "pwsh" | "powershell")
}

/// Picks the shell of a new tab: `SELACHI_SHELL` (a developer override) first, then the profile
/// named by `terminal.default_profile`, else the automatic shell. A profile whose program does
/// not exist falls back to the automatic shell with a hint, so a tab is never dead.
pub(crate) fn resolve_shell(
    settings: &TermSettings,
    override_program: Option<String>,
    exists: impl Fn(&str) -> bool,
    automatic: impl Fn() -> (String, Vec<String>),
) -> ShellPlan {
    let plain = |(program, args): (String, Vec<String>), hint: Option<String>| ShellPlan {
        program,
        args,
        cwd: None,
        env: Vec::new(),
        hint,
        fallback: None,
    };
    // `SELACHI_SHELL=powershell.exe` picks another PowerShell (same shell integration). Useful
    // because the Microsoft Store `pwsh.exe` (an app execution alias) runs in the package's own
    // job and cannot be put into a process job: its children are then not tracked.
    if let Some(program) = override_program {
        return plain((program, automatic().1), None);
    }
    let wanted = settings.default_profile.trim();
    let profile = (!wanted.is_empty())
        .then(|| {
            settings
                .profiles
                .iter()
                .find(|p| p.name.trim().eq_ignore_ascii_case(wanted))
        })
        .flatten();
    let Some(profile) = profile else {
        return plain(automatic(), None);
    };
    let (auto_program, auto_args) = automatic();
    if !exists(&profile.program) {
        let hint = format!(
            "El perfil «{}» usa «{}», que no existe: se abrió {} en su lugar.",
            profile.name.trim(),
            profile.program.trim(),
            auto_program.strip_suffix(".exe").unwrap_or(&auto_program),
        );
        return plain((auto_program, auto_args), Some(hint));
    }
    let args = if profile.args.is_empty() && is_powershell(&profile.program) {
        auto_args.clone()
    } else {
        profile.args.clone()
    };
    ShellPlan {
        program: profile.program.trim().trim_matches('"').to_string(),
        args,
        cwd: profile
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(PathBuf::from),
        env: profile
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        hint: None,
        fallback: Some((auto_program, auto_args)),
    }
}

/// Size of one terminal cell in logical pixels, snapped to the device pixel grid.
#[derive(Clone, Copy, Debug)]
pub struct CellMetrics {
    pub width: Pixels,
    pub height: Pixels,
    scale: f32,
}

/// Measures the cell size from the mono font: advance of `m` and `size * line_height`.
pub fn measure_cell(window: &Window, ty: &Typography) -> CellMetrics {
    let scale = window.scale_factor();
    let ts = window.text_system();
    let font_id = ts.resolve_font(&font(ty.mono_family));
    let advance = ts
        .advance(font_id, px(ty.mono_size), 'm')
        .map(|s| f32::from(s.width))
        .unwrap_or_else(|e| {
            log::warn!("could not measure mono advance, guessing: {e}");
            ty.mono_size * 0.6
        });
    let snap = |v: f32| (v * scale).round().max(1.0) / scale;
    CellMetrics {
        width: px(snap(advance)),
        height: px(snap(ty.mono_size * ty.mono_line_height)),
        scale,
    }
}

/// Converts a `0xRRGGBB` color into a term_core color.
fn rgb8(hex: u32) -> Rgb8 {
    Rgb8::new((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Builds the term_core palette from the theme's terminal colors.
pub fn palette_from(t: &TerminalColors) -> Palette {
    Palette {
        ansi: t.ansi.map(rgb8),
        foreground: rgb8(t.foreground),
        background: rgb8(t.background),
        cursor: rgb8(t.cursor),
    }
}

/// Converts a term_core color into a gpui color.
pub fn hsla(c: Rgb8) -> Hsla {
    gpui::rgb((u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)).into()
}

/// `SELACHI_PSRL_COLORS`: the syntax colours PSReadLine should use at the prompt, taken from the
/// theme (`integration.ps1` only applies them to options still on PSReadLine's stock colour).
pub fn psrl_colors(theme: &Theme) -> String {
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let hex = |c: theme::Rgba| (to8(c.r) << 16) | (to8(c.g) << 8) | to8(c.b);
    let t = &theme.terminal;
    let c = theme.colors;
    [
        ("Command", hex(c.accent)),
        ("Parameter", t.ansi[6]),
        ("String", t.ansi[2]),
        ("Variable", t.ansi[5]),
        ("Operator", hex(c.muted)),
        ("Comment", hex(c.muted)),
        ("Number", t.ansi[3]),
        ("Type", t.ansi[4]),
        ("Member", t.foreground),
        ("InlinePrediction", hex(c.muted)),
    ]
    .map(|(name, rgb)| format!("{name}={:06X}", rgb & 0xFF_FFFF))
    .join(";")
}

/// `SELACHI_PARENT_PERMISSION` of a terminal's shell: a delegation started from a terminal never has
/// more than "ask" (the user is at the keyboard and the approvals go to the attention queue).
const PARENT_PERMISSION: &str = "ask";

/// How a tab's shell is spawned: the app's extra environment, the job it is born in and, for a tab,
/// `SELACHI_PARENT_TAB=<tab id>` / `SELACHI_PARENT_PERMISSION=ask`.
fn spawn_options(
    env: Vec<(String, String)>,
    job: Option<isize>,
    tab_id: Option<u64>,
) -> SpawnOptions {
    let options = SpawnOptions { env, job };
    match tab_id {
        Some(tab) => options.with_parent_tab(tab, PARENT_PERMISSION),
        None => options,
    }
}

pub struct TerminalView {
    pub(crate) session: Option<Session>,
    pub(crate) theme: Theme,
    pub(crate) focus_handle: FocusHandle,
    /// Last known application-cursor mode (DECCKM), updated on every paint.
    pub(crate) app_cursor: Cell<bool>,
    /// Last known scrollback offset, updated on every paint.
    pub(crate) display_offset: Cell<usize>,
    /// Last painted cursor cell, used to place the IME candidate window.
    pub(crate) cursor_bounds: Cell<Option<Bounds<Pixels>>>,
    /// The part of that cell the cursor covers (its shape follows `terminal.cursor_style`).
    pub(crate) cursor_shape: Cell<Option<Bounds<Pixels>>>,
    /// Snapshot buffer and shaped-row cache, reused between frames.
    pub(crate) paint_state: RefCell<PaintState>,
    metrics: Cell<Option<CellMetrics>>,
    shell_name: SharedString,
    /// Last known working directory (starts as the process cwd, then follows OSC 7).
    cwd: Option<PathBuf>,
    exited: bool,
    got_output: bool,
    spawn_error: Option<SharedString>,
    scroll_accum: f32,
    /// In-progress IME / dead-key composition (not rendered yet).
    marked: Option<String>,
    /// A deferred session (restored tabs): spawned the first time the view is rendered, so tabs
    /// that are never shown cost no shell process.
    pending: Option<SessionConfig>,
    /// Text sent to a tab before its shell exists; written as soon as it starts.
    queued: Vec<u8>,
    /// Who the queued command belongs to, if the app submitted it (see `send_text_as`).
    queued_origin: Option<term_core::CommandOrigin>,
    /// The shell is being created on a background thread (see [`TerminalView::start_session`]).
    starting: bool,
    /// The view was shut down: a shell that finishes starting afterwards is dropped.
    closed: bool,
    _start: Option<Task<()>>,
    _pump: Option<Task<()>>,
    /// The job the shell is born in, if the app tracks processes.
    job: Option<JobCtx>,
    /// The id of the tab this shell belongs to (`TabId::as_u64`). Exported to the shell as
    /// `SELACHI_PARENT_TAB` (with `SELACHI_PARENT_PERMISSION`) so a `selachi-agent run` started
    /// from here hangs from this tab in the agent map.
    tab_id: Option<u64>,
    /// Command blocks: gutter, folding, the hover bar and Ctrl+click paths.
    pub(crate) block_ui: BlockUi,
    /// The profile's environment variables (over the app's).
    profile_env: Vec<(String, String)>,
    /// What runs when the profile's program fails to start.
    fallback: Option<(String, Vec<String>)>,
    /// A note over the terminal (the profile could not be used); dropped on the first key.
    hint: Option<SharedString>,
    /// The left button is down and extending a text selection.
    selecting: bool,
    /// Something is selected (so typing clears it).
    has_selection: bool,
    /// The selection drag is past the top or bottom edge and the auto-scroll timer runs.
    autoscroll_active: bool,
    _autoscroll: Option<Task<()>>,
    /// `^C`s sent in a row (each within [`CTRL_C_STREAK`] of the last) and when the last one went:
    /// the third one force-closes a program that ignores them.
    ctrl_c_streak: (u8, Option<std::time::Instant>),
}

impl TerminalView {
    /// `cwd` is the directory the shell starts in (`None` = the process directory).
    #[allow(dead_code)] // the `empty_window` example has no job tracker
    pub fn new(
        theme: Theme,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(theme, cwd, false, None, None, Vec::new(), window, cx)
    }

    /// Like [`TerminalView::new`], with the shell born in `job`.
    pub fn new_in_job(
        theme: Theme,
        cwd: Option<PathBuf>,
        job: Option<JobCtx>,
        tab_id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(theme, cwd, false, job, tab_id, Vec::new(), window, cx)
    }

    /// Like [`TerminalView::new`] but the shell starts the first time the view is painted.
    #[allow(dead_code)] // the `empty_window` example has no job tracker
    pub fn new_deferred(
        theme: Theme,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(theme, cwd, true, None, None, Vec::new(), window, cx)
    }

    /// Deferred, with the shell born in `job` when it starts.
    pub fn new_deferred_in_job(
        theme: Theme,
        cwd: Option<PathBuf>,
        job: Option<JobCtx>,
        tab_id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(theme, cwd, true, job, tab_id, Vec::new(), window, cx)
    }

    /// Like [`TerminalView::new_in_job`], with `env` added to the shell's environment (over the
    /// profile's and the app's): the project's variables for `envkit`.
    pub fn new_in_job_with_env(
        theme: Theme,
        cwd: Option<PathBuf>,
        job: Option<JobCtx>,
        tab_id: Option<u64>,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(theme, cwd, false, job, tab_id, env, window, cx)
    }

    /// Shell display name (`pwsh`).
    pub fn shell_name(&self) -> &SharedString {
        &self.shell_name
    }

    /// Working directory of the shell, if known.
    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    /// Cell metrics, re-measured if the display scale changed.
    pub(crate) fn metrics(&self, window: &Window) -> CellMetrics {
        if let Some(m) = self.metrics.get()
            && (m.scale - window.scale_factor()).abs() < f32::EPSILON
        {
            return m;
        }
        let m = measure_cell(window, &self.theme.typography);
        self.metrics.set(Some(m));
        m
    }
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        // Control characters never come through here (Enter, Tab, ... are encoded on key down).
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        self.send(clean.into_bytes(), cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.marked = (!new_text.is_empty()).then(|| new_text.to_string());
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(self.cursor_bounds.get().unwrap_or(element_bounds))
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.spawn_pending(window, cx);
        let c = self.theme.colors;
        let ty = self.theme.typography;
        let notice: Option<SharedString> = if let Some(e) = &self.spawn_error {
            Some(e.clone())
        } else if self.exited {
            Some("[proceso terminado]".into())
        } else {
            self.hint.clone()
        };

        div()
            .id("terminal")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(hsla(rgb8(self.theme.terminal.background)))
            .key_context("Terminal")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .when(self.block_ui.link.is_some(), |d| d.cursor_pointer())
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                this.on_pointer_move(e, cx);
                if e.pressed_button == Some(MouseButton::Left) {
                    this.extend_selection(e.position, window, cx);
                } else {
                    // The button was released outside the view: the drag is over.
                    this.end_selection(cx);
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.on_pointer_leave(cx);
                }
            }))
            .on_modifiers_changed(
                cx.listener(|this, e: &ModifiersChangedEvent, _, cx| this.on_modifiers(e, cx)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle);
                    if !this.click_special(e, cx) {
                        this.begin_selection(e.position, e.click_count, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_selection(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_selection(cx)),
            )
            .child(
                ui_kit::ContextMenu::new(
                    SharedString::from(format!("terminal-ctx-{}", cx.entity_id().as_u64())),
                    &self.theme,
                )
                .fill(true)
                .items(self.context_items(cx))
                .target(
                    div()
                        .size_full()
                        .p(px(TERM_PAD))
                        .child(TerminalElement::new(cx.entity())),
                ),
            )
            .children(self.block_bar(cx))
            .child({
                let this = cx.entity();
                ui_kit::DropZone::new("terminal-drop", &self.theme, "Soltar para pegar las rutas")
                    .radius(Radius::MD)
                    .on_drop(move |paths, _, cx| this.update(cx, |t, cx| t.insert_paths(paths, cx)))
            })
            .children(notice.map(|text| {
                div()
                    .absolute()
                    .left(px(TERM_PAD * 2.0))
                    .bottom(px(TERM_PAD * 2.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(Radius::XS))
                    .bg(c.surface_3)
                    .text_color(c.muted)
                    .font_family(ty.ui_family)
                    .text_size(px(ty.ui_size_md))
                    .child(text)
            }))
    }
}

#[cfg(test)]
#[path = "terminal_view/settings_tests.rs"]
mod settings_tests;
