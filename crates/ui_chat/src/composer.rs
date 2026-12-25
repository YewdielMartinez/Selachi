//! The composer: a rounded card with the text field, `+`, the context meter, the permission /
//! model / agent pills and the round send-or-stop button; the plan bar above it and the
//! branch and path line below. It never talks to chat_core: it shows a [`ComposerState`] pushed
//! by the view and reports what the user did as [`ComposerEvent`]s.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agents_driver::TaskState;
use agents_driver::{AgentKind, CommandOrigin, CommandSource, PermissionMode, SlashCommand};
use chat_core::budget::{self, Advice};
use chat_core::{ContextUsage, Plan};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardEntry, ClipboardItem, Context, Entity, EventEmitter,
    Focusable, FontWeight, Hsla, ImageFormat, IntoElement, KeystrokeEvent, ObjectFit,
    ParentElement as _, PathPromptOptions, Render, ScrollHandle, SharedString, Styled as _,
    Subscription, Window, div, img, prelude::*, px, relative,
};
use theme::{Radius, Theme};
use ui_kit::{
    Button, Dialog, DitherMeter, GhostButton, Icon, IconButton, Nav, Pill, Placement, Popover,
    ScrollArea, Spinner, TextArea, TextField, TextFieldEvent, TextHighlight, Toggle, Tooltip, icon,
    text_field::act as text_act,
};

use crate::hub::{ChatEvent, ChatHub, FilesReady};
use crate::mentions::{MentionQuery, filter_files, mention_at};
use crate::options::{
    AgentOption, PERMISSION_ORDER, ago_label, effort_label, efforts_for, is_dangerous, model_label,
    model_name, permission_hint, permission_label, picker_groups,
};
use crate::thumb::Thumb;
use crate::util::{file_name, format_tokens, format_window, tail_path};
use crate::when_picker::{WHEN_PICKER_W, WhenEvent, WhenPicker};
use crate::widgets::{file_chip, menu_row, menu_row_with_trail};

/// Padding of the "Programar envío" popover.
const SCHEDULE_PAD: f32 = 12.0;

/// How many files the `@` picker lists (the list scrolls, so it can be long).
const MENTION_ROWS: usize = 50;

/// Tallest the `@` picker grows before it scrolls.
const MENTION_MAX_H: f32 = 320.0;

/// Tallest the `/` palette grows before it scrolls.
const SLASH_MAX_H: f32 = 360.0;

/// How many entries one page key moves in the `/` and `@` lists.
const LIST_PAGE: usize = 8;

/// Everything the composer displays, pushed by the owner.
#[derive(Clone, Debug, PartialEq)]
pub struct ComposerState {
    /// A turn is running: the round button is Stop.
    pub working: bool,
    pub context: Option<ContextUsage>,
    pub permission: PermissionMode,
    /// The pill is inert while a turn runs.
    pub can_edit_permission: bool,
    pub agent: AgentKind,
    pub model: Option<String>,
    /// Reasoning effort (`low`..`max`); the pill only exists for agents that support it.
    pub effort: Option<String>,
    /// Claude account folder the chat runs on (`None` = the default account).
    pub account: Option<String>,
    pub agents: Vec<AgentOption>,
    /// Root of the project: where `@` mentions come from.
    pub project_root: Option<PathBuf>,
    /// Branch under the composer.
    pub branch: Option<String>,
    /// Worktree or working folder under the composer.
    pub path: Option<PathBuf>,
    pub plan: Option<Plan>,
    /// Placeholder of the field.
    pub placeholder: SharedString,
    /// The slash palette: what the agent reported (or what is on disk before it starts) plus
    /// Selachi's native commands.
    pub commands: Vec<agents_driver::SlashCommand>,
    /// What the live agent reported (MCP servers, modes, exact context).
    pub info: chat_core::AgentInfo,
    /// The "Programar envío" button is shown (a bound thread has a destination to target).
    pub can_schedule: bool,
    /// Context chip, tokens and the compaction switches (see [`Hygiene`]).
    pub hygiene: Hygiene,
}

/// What the composer shows about the thread's context and tokens. The chat view fills it from
/// the thread; a draft has nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hygiene {
    /// The thread the chip's button and the switch act on (`None` for a draft).
    pub thread: Option<chat_core::ThreadId>,
    /// The context chip, `None` while the context is under the threshold.
    pub chip: Option<chat_core::compact::Chip>,
    /// User turns so far and the last user message (for the new-task advice).
    pub turns: usize,
    pub last_user: Option<String>,
    /// Tokens of the last turn and of the thread (the info popover).
    pub last_turn: Option<chat_core::TurnTokens>,
    pub totals: chat_core::UsageTotals,
    /// Automatic compaction as configured for the agent, and as set for this thread.
    pub compact: Option<CompactInfo>,
}

/// The automatic compaction switches shown in the info popover.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompactInfo {
    /// The agent can compact from Selachi (Claude Code).
    pub native: bool,
    /// `[agents.auto_compact.<agent>] enabled`.
    pub enabled: bool,
    pub at_percent: u8,
    /// The thread's own switch is on (no "off for this thread").
    pub thread_on: bool,
}

impl Default for ComposerState {
    fn default() -> Self {
        Self {
            working: false,
            context: None,
            permission: PermissionMode::Ask,
            can_edit_permission: true,
            agent: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            account: None,
            agents: crate::options::default_agents(),
            project_root: None,
            branch: None,
            path: None,
            plan: None,
            placeholder: "Pide algo al agente…  (@ para mencionar archivos)".into(),
            commands: Vec::new(),
            info: chat_core::AgentInfo::default(),
            can_schedule: false,
            hygiene: Hygiene::default(),
        }
    }
}

/// What the round button does right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonMode {
    /// A turn is running and there is nothing to send: interrupt it.
    Stop,
    /// A turn is running and there is a message: add it to the queue.
    Queue,
    /// Send the message.
    Send,
    /// Nothing to send.
    Disabled,
}

/// The round button's mode for a composer that is `working` and has (or not) something to send.
pub fn button_mode(working: bool, has_content: bool) -> ButtonMode {
    if working {
        if has_content {
            ButtonMode::Queue
        } else {
            ButtonMode::Stop
        }
    } else if has_content {
        ButtonMode::Send
    } else {
        ButtonMode::Disabled
    }
}

/// What the user did in the composer.
#[derive(Clone, Debug, PartialEq)]
pub enum ComposerEvent {
    Send {
        text: String,
        attachments: Vec<PathBuf>,
    },
    /// `Ctrl+Enter`: send this message right away, interrupting the running turn.
    SendNow {
        text: String,
        attachments: Vec<PathBuf>,
    },
    /// The user scheduled the current message to be sent later (the owner decides the destination).
    Schedule {
        text: String,
        attachments: Vec<PathBuf>,
        at_ms: i64,
    },
    /// An image thumbnail of the composer was clicked: open it in the chat's image viewer.
    OpenImage(PathBuf),
    Stop,
    SetPermission(PermissionMode),
    SetModel(Option<String>),
    /// `None` = the agent's default effort.
    SetEffort(Option<String>),
    /// The Claude account (its folder; `None` = the default one). A draft just remembers it; a
    /// thread moves to it keeping the conversation.
    SetAccount(Option<String>),
    /// The user picked another agent in the menu: the owner decides (a draft just switches; a
    /// thread asks for the handoff preview and calls [`Composer::set_handoff_preview`]).
    PickAgent(AgentKind),
    /// A request to the running agent (context usage, MCP status / reconnect / toggle).
    Control(agents_driver::ControlRequest),
    /// The user picked one of the modes the agent lists (ACP `session/set_mode`).
    SetAgentMode(String),
    /// The user confirmed the handoff popover.
    ConfirmSwitch {
        agent: AgentKind,
        model: Option<String>,
    },
    /// "Usar como predeterminada": pin this composer's agent, model, effort and permission for
    /// every new chat (`[chat] default`).
    UseAsDefault(crate::options::ChatStart),
    /// A Dronte result/chip asked for a task with its SQL (`Crear tarea con esta query`).
    CreateTaskFromAttachment(PathBuf),
    /// "Nuevo chat igual que este".
    NewLike,
}

/// The event a send/send-now/schedule will emit once ambient mentions are resolved.
enum Emit {
    Send { attachments: Vec<PathBuf> },
    SendNow { attachments: Vec<PathBuf> },
    Schedule { attachments: Vec<PathBuf>, at_ms: i64 },
}

/// The handoff text of a pending agent switch.
#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    Loading,
    /// The thread has nothing to hand over yet.
    Empty,
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Popup {
    Plus,
    Permission,
    Model,
    Effort,
    Account,
    Agent,
    Handoff {
        agent: AgentKind,
        preview: Preview,
    },
    /// Context, MCP, mode and Remote Control: what `/mcp` and `/context` open.
    Info,
    /// The "Programar envío" popover (date/time shortcuts + a free-form time field).
    Schedule,
    /// The instruction files that apply to the project ("Reglas: N" chip).
    Rules,
    /// "Enviar a varios…": the agent picks of the comparison.
    Compare,
}

/// The "create a skill" dialog (`+ Agregar skill…` in the `/` palette): a name, a description and
/// the instructions, saved as `.claude/skills/<slug>/SKILL.md` in the project or the user folder.
struct SkillForm {
    /// Save under `~/.claude/skills` instead of the project.
    user_scope: bool,
    /// Why the last attempt failed to create the skill.
    error: Option<SharedString>,
    /// Focus the name field on the next paint.
    focus_pending: bool,
}

/// The slash palette being shown.
struct Slash {
    query: crate::slash::SlashQuery,
    items: Vec<agents_driver::SlashCommand>,
    /// The templates that match the same query (the fixed "Plantillas" section).
    templates: Vec<crate::templates::Template>,
    selected: usize,
}

/// The Skills catalog dialog ("Ver todas las skills…" in the `/` palette).
#[derive(Clone, Debug, Default)]
struct CatalogForm {
    /// Focus the search field on the next paint.
    focus_pending: bool,
}

#[derive(Clone)]
struct Mention {
    query: MentionQuery,
    /// Base items (ambient, files) followed by the Dronte candidates (from `dronte_start`).
    items: Vec<String>,
    selected: usize,
    /// Index in `items` where the Dronte section begins (its label lives in `dronte`).
    dronte_start: Option<usize>,
    dronte: Vec<crate::dronte::MentionCandidate>,
    /// A `mention_complete` request is in flight for this query.
    loading_dronte: bool,
}

/// What one row of the model picker shows (see `Composer::model_row`).
struct RowView {
    /// The model to use when the row is chosen; `None` = the agent's default row.
    id: Option<String>,
    title: SharedString,
    subtitle: Option<SharedString>,
    /// The full id, as a tooltip (names are cut with an ellipsis).
    tip: SharedString,
    selected: bool,
    cursor: bool,
    /// The star: `Some(pinned)` for a model row, `None` for the default row.
    pin: Option<bool>,
}

/// Rows of the slash palette (grouped: a header row per source is added on top of these). The
/// palette scrolls, so it can list every match instead of hiding the tail.
const SLASH_ROWS: usize = 200;

/// The composer's own width below which its pills collapse to icons.
const COMPACT_BELOW: f32 = 480.0;

mod catalog;
mod context;
mod dronte;
mod external;
mod info;
mod skill;
mod voice;

pub struct Composer {
    hub: Entity<ChatHub>,
    theme: Theme,
    state: ComposerState,
    field: Entity<TextArea>,
    model_field: Entity<TextField>,
    /// The search field of the model picker (arrows and Enter are its keys, see `on_model_search`).
    model_search: Entity<TextField>,
    /// The highlighted row of the model picker (`model_choices`; 0 = the default row).
    model_cursor: usize,
    /// The cursor moved (or the list changed): bring its row into view on the next render.
    model_scroll_pending: bool,
    /// The picker just opened: the search field takes the focus on the next render.
    model_focus_pending: bool,
    model_scroll: ScrollHandle,
    /// The panel of "Programar envío", while it is open.
    when: Option<(Entity<WhenPicker>, Subscription)>,
    /// The message was just scheduled: give the focus back to the text area on the next render.
    refocus_field: bool,
    attachments: Vec<PathBuf>,
    /// Chips of attachments that came from Dronte, by path: their label («Dronte · N filas»,
    /// «SQL de Dronte · <alias>») and the database glyph instead of the generic file chip.
    dronte_chips: HashMap<PathBuf, SharedString>,
    /// Thin red strip above the composer while Dronte's active connection is production
    /// («Dronte: producción · <alias>»); `None` on local / testing / unset.
    dronte_strip: Option<SharedString>,
    /// Line count of a pasted-text attachment (a temporary file), so its chip can say "N líneas"
    /// without reading the file on every frame.
    pasted: HashMap<PathBuf, usize>,
    /// Names of the attachments received through the ecosystem link, for their chips (their
    /// temporary files have generated names).
    external_names: HashMap<PathBuf, SharedString>,
    /// Dronte mentions inserted as fichas: token (`@clientes`, ...) -> mention to query.
    dronte_fichas: HashMap<String, crate::dronte::Mention>,
    /// One-shot debounce (~120 ms) of the Dronte `@` autocomplete; dropped when typing continues.
    dronte_complete_task: Option<gpui::Task<()>>,
    dronte_seq: u64,
    /// Last `mention_query` answer per token (hover card), loaded off the UI thread.
    dronte_cards: HashMap<String, dronte::DronteCardState>,
    hovered_dronte: Option<String>,
    /// A send waiting for the Dronte cards / the rows permission dialog.
    pending_dronte: Option<dronte::PendingDronteSend>,
    dronte_prompt: Option<dronte::DronteRowsPrompt>,
    /// Downscaled previews of the attached images, by path (dropped with the attachment).
    thumbs: HashMap<PathBuf, Thumb>,
    popup: Option<Popup>,
    mention: Option<Mention>,
    /// The `@` list: wheel/scroll state and whether the selected row must be revealed next frame.
    mention_scroll: ScrollHandle,
    mention_reveal: bool,
    /// Recent commits for the `@git` submenu (loaded in the background, never on a render).
    git_log: Option<Arc<Vec<git_svc::Commit>>>,
    /// The project the `git_log` was loaded for.
    git_log_root: Option<PathBuf>,
    /// Instruction files ("Reglas: N") already scanned for the project.
    rules: Option<Arc<Vec<context::RuleFile>>>,
    /// The project whose rules are loaded (or loading).
    rules_root: Option<PathBuf>,
    /// A hint shown above the field when an ambient mention could not be expanded.
    notice: Option<SharedString>,
    slash: Option<Slash>,
    /// The `/` list: wheel/scroll state and whether the selected row must be revealed next frame.
    slash_scroll: ScrollHandle,
    slash_reveal: bool,
    plan_open: bool,
    /// The good-practice hint above the field, if one applies now (`budget::Advice`).
    advice: Option<Advice>,
    /// Hints the user closed in this composer (bit per kind, see [`advice_bit`]).
    advice_closed: u8,
    advice_why_open: bool,
    /// Force the internal drop-zone highlight (screenshots; a real drag turns it on by itself).
    drop_hint: bool,
    /// A message held back because it looks like it carries a secret (`docs/ECOSISTEMA.md` 5.13).
    secret_prompt: Option<SecretPrompt>,
    /// The "create a skill" dialog, when it is open.
    skill_form: Option<SkillForm>,
    skill_name: Entity<TextField>,
    skill_desc: Entity<TextField>,
    skill_body: Entity<TextArea>,
    /// The Skills catalog dialog, its search field and the "skills are being loaded" guard.
    catalog: Option<CatalogForm>,
    catalog_search: Entity<TextField>,
    /// Prompt templates: the built-ins plus the project/user `.md` files, and the project they
    /// were loaded for (`None` = the user folder only).
    templates: Vec<crate::templates::Template>,
    templates_loaded: bool,
    templates_loading: bool,
    templates_root: Option<PathBuf>,
    /// The open template form (one field per placeholder of the chosen template).
    template_form: Option<TemplateForm>,
    /// Live dictation, if any (see [`voice`]).
    voice: Option<voice::Dictation<voice::WindowsRecognizer>>,
    /// Interim dictation text, shown greyed above the field.
    voice_interim: Option<SharedString>,
    /// Own width (the chat column), not the window's: compact pills below it.
    measured: ui_kit::MeasuredWidth,
    /// The composer width the field was laid out with (see `redraw_if_resized`).
    laid_out_w: Rc<Cell<f32>>,
    /// Agents picked in "Enviar a varios…" (2–4; see [`Popup::Compare`]).
    compare_pick: Vec<AgentKind>,
    _subs: Vec<Subscription>,
}

/// A message that matched the secret scanner, held until the user confirms it.
struct SecretPrompt {
    text: String,
    findings: Vec<secrets_core::Finding>,
    /// It was being scheduled for this time (unix ms), not sent.
    at_ms: Option<i64>,
}

/// The "use a template" form: one field per `{placeholder}` of the chosen template. File
/// placeholders suggest project files (the same search the `@` picker uses).
struct TemplateForm {
    template: crate::templates::Template,
    fields: Vec<(crate::templates::Placeholder, Entity<TextField>)>,
    /// Project files for the file placeholders (loaded in the background; `None` while loading).
    files: Option<Arc<Vec<String>>>,
    /// The first field takes the focus on the next paint.
    focus_pending: bool,
    /// Why the form could not be applied (a field is empty).
    error: Option<SharedString>,
}

/// Bit of an advice kind in `Composer::advice_closed`.
fn advice_bit(a: Advice) -> u8 {
    match a {
        Advice::NewThread => 1,
        Advice::LargePaste { .. } => 2,
        Advice::LargeAttachments { .. } => 4,
    }
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Composer {
    pub fn new(hub: Entity<ChatHub>, theme: Theme, cx: &mut Context<Self>) -> Self {
        let state = ComposerState::default();
        // `Enter` sends, `Shift+Enter` adds a line (the area's default `EnterMode::Submit`).
        let field = cx.new(|cx| {
            TextArea::area(theme, cx)
                .bare()
                .lines(1, 10)
                .placeholder(state.placeholder.clone())
        });
        let model_field = cx.new(|cx| TextField::new(theme, cx).bare().placeholder("Otro modelo…"));
        let model_search = cx.new(|cx| {
            let mut f = TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar modelo · ↑↓ Enter");
            f.set_capture_nav(true);
            f
        });
        let skill_name = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("nombre-de-la-skill")
        });
        let skill_desc = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Qué hace y cuándo usarla")
        });
        let skill_body = cx.new(|cx| {
            TextArea::area(theme, cx)
                .bare()
                .lines(3, 8)
                .placeholder("Instrucciones que seguirá el agente…")
        });
        let catalog_search = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar skill…")
        });
        let mut subs = Vec::new();
        subs.push(cx.subscribe(&field, |this, _f, ev: &TextFieldEvent, cx| {
            this.on_field(*ev, cx)
        }));
        subs.push(
            cx.subscribe(&model_field, |this, f, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Submit => {
                    let m = f.read(cx).text().trim().to_string();
                    if !m.is_empty() {
                        this.popup = None;
                        f.update(cx, |f, cx| f.set_text("", cx));
                        cx.emit(ComposerEvent::SetModel(Some(m)));
                        cx.notify();
                    }
                }
                TextFieldEvent::Cancel => this.close_popup(cx),
                _ => {}
            }),
        );
        subs.push(
            cx.subscribe(&model_search, |this, _f, ev: &TextFieldEvent, cx| {
                this.on_model_search(*ev, cx)
            }),
        );
        for field in [&skill_name, &skill_desc] {
            subs.push(cx.subscribe(field, |this, _f, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    this.clear_skill_error(cx);
                }
            }));
        }
        subs.push(
            cx.subscribe(&skill_body, |this, _f, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    this.clear_skill_error(cx);
                }
            }),
        );
        subs.push(cx.subscribe(&hub, |_, _hub, _: &crate::hub::ModelsReady, cx| cx.notify()));
        subs.push(cx.subscribe(
            &catalog_search,
            |this, _f, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed => cx.notify(),
                TextFieldEvent::Cancel => this.close_catalog_dialog(cx),
                _ => {}
            },
        ));
        subs.push(cx.subscribe(&hub, |this, _hub, ev: &FilesReady, cx| {
            if this.mention.is_some()
                && this.state.project_root.as_deref() == Some(ev.root.as_path())
            {
                this.refresh_mention(cx);
            }
        }));
        // Keys the text area would otherwise keep for itself while a composer list is open:
        // `Ctrl+Enter` sends now (interrupting the turn), and the page/home/end keys walk the `/`
        // and `@` lists instead of moving the caret.
        let focus = field.read(cx).focus_handle(cx);
        let weak = cx.weak_entity();
        subs.push(
            cx.intercept_keystrokes(move |ev: &KeystrokeEvent, window, cx| {
                if window.focused(cx) != Some(focus.clone()) {
                    return;
                }
                let m = ev.keystroke.modifiers;
                if m.control && ev.keystroke.key == "enter" {
                    let _ = weak.update(cx, |c: &mut Composer, cx| c.submit_now(cx));
                    cx.stop_propagation();
                } else if !m.control && !m.alt && !m.shift {
                    let key = ev.keystroke.key.as_str();
                    if matches!(key, "pageup" | "pagedown" | "home" | "end")
                        && weak
                            .update(cx, |c: &mut Composer, cx| c.move_list(key, cx))
                            .unwrap_or(false)
                    {
                        cx.stop_propagation();
                    }
                }
            }),
        );
        Self {
            hub,
            theme,
            state,
            field,
            model_field,
            model_search,
            model_cursor: 0,
            model_scroll_pending: false,
            model_focus_pending: false,
            model_scroll: ScrollHandle::new(),
            when: None,
            refocus_field: false,
            attachments: Vec::new(),
            dronte_chips: HashMap::new(),
            dronte_strip: None,
            pasted: HashMap::new(),
            external_names: HashMap::new(),
            dronte_fichas: HashMap::new(),
            dronte_complete_task: None,
            dronte_seq: 0,
            dronte_cards: HashMap::new(),
            hovered_dronte: None,
            pending_dronte: None,
            dronte_prompt: None,
            thumbs: HashMap::new(),
            popup: None,
            mention: None,
            mention_scroll: ScrollHandle::new(),
            mention_reveal: false,
            git_log: None,
            git_log_root: None,
            rules: None,
            rules_root: None,
            notice: None,
            slash: None,
            slash_scroll: ScrollHandle::new(),
            slash_reveal: false,
            plan_open: false,
            advice: None,
            advice_closed: 0,
            advice_why_open: false,
            drop_hint: false,
            secret_prompt: None,
            skill_form: None,
            skill_name,
            skill_desc,
            skill_body,
            catalog: None,
            catalog_search,
            templates: crate::templates::builtins(),
            templates_loaded: false,
            templates_loading: false,
            templates_root: None,
            template_form: None,
            voice: None,
            voice_interim: None,
            measured: ui_kit::MeasuredWidth::new(COMPACT_BELOW),
            laid_out_w: Rc::new(Cell::new(0.0)),
            compare_pick: Vec::new(),
            _subs: subs,
        }
    }

    // ----- state ---------------------------------------------------------------------------

    pub fn state(&self) -> &ComposerState {
        &self.state
    }

    /// Replaces what is displayed. Returns whether anything changed (the owner notifies).
    pub fn set_state(&mut self, state: ComposerState, cx: &mut Context<Self>) -> bool {
        if self.state == state {
            return false;
        }
        if self.state.placeholder != state.placeholder {
            let p = state.placeholder.clone();
            self.field.update(cx, |f, cx| f.set_placeholder(p, cx));
        }
        if state.working != self.state.working {
            // A running turn closes pickers that would change it under its feet.
            if state.working && matches!(self.popup, Some(Popup::Permission)) {
                self.popup = None;
            }
        }
        let skills_changed =
            self.state.project_root != state.project_root || self.state.commands != state.commands;
        self.state = state;
        if skills_changed {
            self.refresh_skill_highlights(cx);
        }
        self.sync_project_context(cx);
        self.ensure_templates(cx);
        self.refresh_advice(cx);
        true
    }

    /// Loads (once per project change) the instruction files and the recent commits the `@` popup
    /// and the "Reglas" chip use. Background only; a cached scan is taken right away.
    fn sync_project_context(&mut self, cx: &mut Context<Self>) {
        let root = self.state.project_root.clone();
        if self.rules_root != root {
            self.rules_root = root.clone();
            self.rules = None;
            self.git_log = None;
            self.git_log_root = root.clone();
        }
        let Some(root) = root else { return };
        // Take an already scanned list (another composer may have just finished it), else start
        // the one background scan for this project.
        if self.rules.is_none() {
            if let Some(cached) = context::rules_for(&root) {
                self.rules = Some(cached);
                return;
            }
            if !context::begin_rules_scan(&root) {
                return;
            }
            cx.spawn(async move |this, cx| {
                let scan = root.clone();
                let rules = cx
                    .background_executor()
                    .spawn(async move { context::scan_rules(&scan) })
                    .await;
                context::store_rules(&root, rules.clone());
                let _ = this.update(cx, |c, cx| {
                    if c.rules_root.as_deref() == Some(root.as_path()) {
                        c.rules = Some(Arc::new(rules));
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// Makes sure the recent commits for the `@git` submenu are being loaded (cached or once).
    fn ensure_git_log(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.state.project_root.clone() else {
            return;
        };
        if self.git_log_root.as_deref() == Some(root.as_path()) && self.git_log.is_some() {
            return;
        }
        if let Some(cached) = context::git_log_for(&root) {
            self.git_log = Some(cached);
            self.git_log_root = Some(root);
            return;
        }
        if !context::begin_git_log(&root) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let scan = root.clone();
            let log = cx
                .background_executor()
                .spawn(async move { context::scan_git_log(&scan) })
                .await;
            context::store_git_log(&root, log.clone());
            let _ = this.update(cx, |c, cx| {
                if c.state.project_root.as_deref() == Some(root.as_path()) {
                    c.git_log = Some(Arc::new(log));
                    c.git_log_root = Some(root);
                    // The `@git` submenu is open on the old (empty) list: fill it in place.
                    let git_open = c
                        .mention
                        .as_ref()
                        .is_some_and(|m| m.query.query.to_ascii_lowercase().starts_with("git"));
                    if git_open {
                        c.refresh_mention(cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.field.update(cx, |f, cx| f.set_theme(theme, cx));
        self.model_field.update(cx, |f, cx| f.set_theme(theme, cx));
        if let Some((when, _)) = &self.when {
            when.update(cx, |w, cx| w.set_theme(theme, cx));
        }
        self.skill_name.update(cx, |f, cx| f.set_theme(theme, cx));
        self.skill_desc.update(cx, |f, cx| f.set_theme(theme, cx));
        self.skill_body.update(cx, |f, cx| f.set_theme(theme, cx));
        self.catalog_search
            .update(cx, |f, cx| f.set_theme(theme, cx));
        self.refresh_skill_highlights(cx);
        cx.notify();
    }

    pub fn field(&self) -> &Entity<TextArea> {
        &self.field
    }

    pub fn text(&self, cx: &App) -> String {
        self.field.read(cx).text().to_string()
    }

    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        // A welcome chip is not a prompt: it is the invisible marker of a template and opens its
        // placeholder form instead of writing anything.
        if let Some(template) = crate::templates::template_for_chip(text) {
            self.field.update(cx, |f, cx| f.set_text("", cx));
            self.open_template(template, cx);
            return;
        }
        self.field.update(cx, |f, cx| f.set_text(text, cx));
        self.refresh_skill_highlights(cx);
        self.refresh_slash(cx);
        if self.slash.is_none() {
            self.refresh_mention(cx);
        }
        self.refresh_advice(cx);
        cx.notify();
    }

    /// Demos and screenshots: opens the `/` palette with `n` synthetic skills spread over the
    /// project, the user and a plugin, highlights the last one and scrolls it into view. The app
    /// never calls this (the palette is filled from what the agent reports).
    pub fn debug_slash_many(&mut self, n: usize, cx: &mut Context<Self>) {
        let commands = (0..n)
            .map(|i| {
                let source = match i % 3 {
                    0 => CommandSource::Project,
                    1 => CommandSource::User,
                    _ => CommandSource::Plugin("superpowers".into()),
                };
                SlashCommand {
                    source,
                    ..SlashCommand::new(
                        format!("skill-{i:02}"),
                        "Skill de ejemplo con una descripción larga, del tipo que trae una skill real: explica cuándo usarla, qué hace y qué revisar antes de darla por buena",
                        CommandOrigin::Skill,
                    )
                }
            })
            .collect();
        self.state.commands = commands;
        self.set_text("/", cx);
        if let Some(sl) = &mut self.slash {
            sl.selected = sl.items.len().saturating_sub(1);
        }
        self.slash_reveal = true;
        cx.notify();
    }

    /// Demos and screenshots: opens the `/` palette with the three sections populated — a few
    /// agent commands, `skills` synthetic skills across the project/user/plugin origins, and two
    /// MCP prompts — so the headers and the skill-origin tags are visible at once.
    pub fn debug_slash_sections(&mut self, skills: usize, cx: &mut Context<Self>) {
        let mut commands = ["compact", "context", "init"]
            .into_iter()
            .map(|n| SlashCommand {
                source: CommandSource::Agent,
                ..SlashCommand::new(
                    n,
                    "Comando integrado del agente que explica qué hace",
                    CommandOrigin::Builtin,
                )
            })
            .collect::<Vec<_>>();
        commands.extend((0..skills).map(|i| {
            let source = match i % 3 {
                0 => CommandSource::Project,
                1 => CommandSource::User,
                _ => CommandSource::Plugin("superpowers".into()),
            };
            SlashCommand {
                source,
                ..SlashCommand::new(
                    format!("skill-{i:02}"),
                    "Skill de ejemplo con una descripción larga, del tipo que trae una skill real: explica cuándo usarla, qué hace y qué revisar antes de darla por buena",
                    CommandOrigin::Skill,
                )
            }
        }));
        commands.extend(
            ["create_issue", "review_pr"]
                .into_iter()
                .map(|n| SlashCommand {
                    source: CommandSource::Agent,
                    ..SlashCommand::new(
                        format!("mcp__github__{n}"),
                        "Prompt expuesto por el servidor MCP de GitHub",
                        CommandOrigin::Plugin,
                    )
                }),
        );
        self.state.commands = commands;
        self.set_text("/", cx);
        if let Some(sl) = &mut self.slash {
            sl.selected = 0;
        }
        self.slash_reveal = true;
        cx.notify();
    }

    /// Demos: brings the highlighted `/` row into view on the next frame. A list that is created
    /// and revealed in the same frame has no laid-out rows yet, so the demo asks once more after
    /// the first paint (a real user moves the highlight with the list already on screen).
    pub fn debug_reveal_slash(&mut self, cx: &mut Context<Self>) {
        self.slash_reveal = true;
        cx.notify();
    }

    pub fn attachments(&self) -> &[PathBuf] {
        &self.attachments
    }

    /// Starts decoding the thumbnails of newly attached images (off the UI thread) and drops
    /// those of removed attachments, texture included.
    fn sync_thumbs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone: Vec<PathBuf> = self
            .thumbs
            .keys()
            .filter(|p| !self.attachments.contains(p))
            .cloned()
            .collect();
        for p in gone {
            if let Some(Thumb::Ready(img)) = self.thumbs.remove(&p) {
                let _ = window.drop_image(img);
            }
        }
        let fresh: Vec<PathBuf> = self
            .attachments
            .iter()
            .filter(|p| is_image_path(p) && !self.thumbs.contains_key(*p))
            .cloned()
            .collect();
        for path in fresh {
            self.thumbs.insert(path.clone(), Thumb::Loading);
            cx.spawn(async move |this, cx| {
                let p = path.clone();
                let thumb = cx
                    .background_executor()
                    .spawn(async move { crate::thumb::load_thumb(&p) })
                    .await;
                let _ = this.update(cx, |c, cx| {
                    // Removed while decoding: nothing to keep.
                    if c.attachments.contains(&path) {
                        c.thumbs
                            .insert(path, thumb.map_or(Thumb::Failed, Thumb::Ready));
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// Thumbnails alive (memory regression checks).
    #[cfg(test)]
    pub(crate) fn thumb_count(&self) -> usize {
        self.thumbs.len()
    }

    #[cfg(test)]
    pub(crate) fn thumb_ready_count(&self) -> usize {
        self.thumbs
            .values()
            .filter(|t| matches!(t, Thumb::Ready(_)))
            .count()
    }

    /// Adds `path` as an attachment with a Dronte chip: the database glyph of `mk_icons` (the
    /// closest one that exists, [`Icon::Grid`]) and `label` («Dronte · 2 filas», «SQL de Dronte»)
    /// instead of the file name. Goes through the same attachment list as any other file.
    pub fn add_dronte_attachment(
        &mut self,
        path: PathBuf,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.dronte_chips.insert(path.clone(), label.into());
        self.add_attachments([path], cx);
    }

    /// Shows (or removes, with `None`) the thin red production strip above the composer. The
    /// host decides which chats get it; the composer only paints what it is given.
    pub fn set_dronte_production(&mut self, alias: Option<&str>, cx: &mut Context<Self>) {
        let next = alias.map(|a| SharedString::from(crate::dronte::production_strip_text(a)));
        if self.dronte_strip != next {
            self.dronte_strip = next;
            cx.notify();
        }
    }

    /// The production strip currently shown (`None` when hidden).
    pub fn dronte_production(&self) -> Option<&str> {
        self.dronte_strip.as_ref().map(|s| s.as_ref())
    }

    /// Label of Dronte's chip for `path`, if the attachment came from Dronte.
    pub fn dronte_chip_label(&self, path: &Path) -> Option<&str> {
        self.dronte_chips.get(path).map(|s| s.as_ref())
    }

    fn dronte_strip_el(&self) -> Option<AnyElement> {
        let text = self.dronte_strip.clone()?;
        let c = self.theme.colors;
        let ty = self.theme.typography;
        Some(
            div()
                .id("dronte-production-strip")
                .debug_selector(|| "dronte-production-strip".to_string())
                .w_full()
                .min_w(px(0.0))
                .flex_none()
                .h(px(22.0))
                .px(px(8.0))
                .rounded(px(Radius::CONTROL))
                .flex()
                .flex_row()
                .items_center()
                .bg(Hsla {
                    a: 0.16,
                    ..Hsla::from(c.error)
                })
                .text_size(px(ty.ui_size_xs))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.error)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(text)
                .into_any_element(),
        )
    }

    pub fn add_attachments(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        cx: &mut Context<Self>,
    ) {
        for p in paths {
            if !self.attachments.contains(&p) {
                self.attachments.push(p);
            }
        }
        cx.notify();
    }

    /// Paths dropped from Explorer: files become attachment chips; folders inside the project are
    /// `@mentioned` in the text (and attached when outside it).
    pub fn add_dropped(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let plan = crate::mentions::plan_drop(
            self.state.project_root.as_deref(),
            paths,
            |p| p.is_dir(),
            // Every file is attached (a chip), not only images.
            |p| !p.is_dir(),
        );
        // Mentions already typed are not repeated.
        let typed = self.field.read(cx).text().to_string();
        let mut mentions = String::new();
        for m in plan.mentions.iter().filter(|m| !typed.contains(m.as_str())) {
            mentions.push_str(m);
            mentions.push(' ');
        }
        self.add_attachments(plan.attach, cx);
        if !mentions.is_empty() {
            // Keep a space between what is typed and the first mention.
            let lead = typed
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace());
            let text = if lead {
                format!(" {mentions}")
            } else {
                mentions
            };
            self.field.update(cx, |f, cx| f.insert(&text, cx));
        }
        cx.notify();
    }

    /// A file (or folder) dragged from the viewer's tree: inserts its `@mention`, relative to the
    /// thread's root when it lies inside it and absolute otherwise.
    pub fn add_dragged_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        let mention = match self
            .state
            .project_root
            .as_deref()
            .and_then(|root| crate::mentions::mention_for(root, path))
        {
            Some(m) => m,
            None => crate::mentions::format_mention(&path.to_string_lossy().replace('\\', "/")),
        };
        let mention = if path.is_dir() {
            match mention.strip_suffix('"') {
                Some(q) => format!("{q}/\""),
                None => format!("{mention}/"),
            }
        } else {
            mention
        };
        let typed = self.field.read(cx).text().to_string();
        if typed.contains(&mention) {
            return;
        }
        let lead = typed
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace());
        let text = if lead {
            format!(" {mention} ")
        } else {
            format!("{mention} ")
        };
        self.field.update(cx, |f, cx| f.insert(&text, cx));
        cx.notify();
    }

    /// A table dragged from the «Base de datos» panel: inserts the `@tabla` mention in the draft.
    pub fn add_dragged_table(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let mention = format!("@{name}");
        let typed = self.field.read(cx).text().to_string();
        if typed.contains(&mention) {
            return;
        }
        let lead = typed
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace());
        let text = if lead {
            format!(" {mention} ")
        } else {
            format!("{mention} ")
        };
        self.field.update(cx, |f, cx| f.insert(&text, cx));
        self.refresh_slash(cx);
        self.refresh_mention(cx);
        cx.notify();
    }

    /// Inserts a block of text at the caret on its own paragraph(s): a blank line before when the
    /// text before the caret is not empty and one after. Used for «Enviar al borrador» of an
    /// entity report.
    pub fn insert_draft_block(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let before = {
            let f = self.field.read(cx);
            let caret = f.caret().min(f.text().len());
            f.text().get(..caret).unwrap_or_default().to_owned()
        };
        let lead = if before.is_empty() || before.ends_with("\n\n") {
            ""
        } else if before.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        let block = format!("{lead}{text}\n\n");
        self.field.update(cx, |f, cx| f.insert(&block, cx));
        self.refresh_slash(cx);
        cx.notify();
    }

    /// Screenshots: show the internal drop-zone highlight without a real drag (the app never calls
    /// this; `MK_DEBUG_DROP` would force the Explorer one instead).
    pub fn debug_show_drop_hint(&mut self, cx: &mut Context<Self>) {
        self.drop_hint = true;
        cx.notify();
    }

    /// Types a quote (`> ...` lines, see [`crate::copy::quote_markdown`]) at the caret, on its own
    /// paragraph: a blank line before it when the text before the caret is not empty, and one
    /// after it so the next thing typed starts a new paragraph.
    pub fn insert_quote(&mut self, quote: &str, cx: &mut Context<Self>) {
        // A huge selection is cut (chat_core::budget): the rest is one copy away.
        let quote = budget::cap_quote(quote);
        let quote = quote.as_str();
        let before = {
            let f = self.field.read(cx);
            let caret = f.caret().min(f.text().len());
            f.text().get(..caret).unwrap_or_default().to_owned()
        };
        let lead = if before.is_empty() || before.ends_with("\n\n") {
            ""
        } else if before.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        let text = format!("{lead}{quote}\n\n");
        self.field.update(cx, |f, cx| f.insert(&text, cx));
        self.refresh_slash(cx);
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &App) {
        self.field.read(cx).focus(window);
    }

    pub fn popup(&self) -> Option<&Popup> {
        self.popup.as_ref()
    }

    /// Opens a composer menu by name (`model`, `effort`, `permission`, `agent`): screenshots and
    /// demos drive the UI through this instead of synthetic clicks.
    pub fn open_popup_named(&mut self, name: &str, cx: &mut Context<Self>) {
        let p = match name {
            "model" => Popup::Model,
            "effort" => Popup::Effort,
            "permission" => Popup::Permission,
            "agent" => Popup::Agent,
            "info" => Popup::Info,
            "schedule" => Popup::Schedule,
            _ => return,
        };
        if p == Popup::Schedule {
            self.new_when(cx);
        }
        if p == Popup::Model {
            self.start_model_picker(cx);
        }
        self.popup = Some(p);
        cx.notify();
    }

    /// Opens the Claude account menu (the chat header's account label asks for it); a second
    /// call closes it.
    pub fn toggle_account_menu(&mut self, cx: &mut Context<Self>) {
        self.toggle_popup(Popup::Account, cx);
    }

    pub fn close_popup(&mut self, cx: &mut Context<Self>) {
        self.when = None;
        if self.popup.take().is_some() {
            cx.notify();
        }
    }

    pub fn is_mention_open(&self) -> bool {
        self.mention.is_some()
    }

    /// The `@` picker: its entries and the highlighted one.
    #[cfg(test)]
    pub(crate) fn mention_state(&self) -> Option<(&[String], usize)> {
        self.mention
            .as_ref()
            .map(|m| (m.items.as_slice(), m.selected))
    }

    /// The answer to [`ComposerEvent::PickAgent`] for a thread: the handoff text, or `None` when
    /// there is nothing to hand over.
    pub fn set_handoff_preview(
        &mut self,
        agent: &AgentKind,
        text: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(Popup::Handoff { agent: a, preview }) = &mut self.popup
            && a == agent
        {
            *preview = match text {
                Some(t) => Preview::Text(t),
                None => Preview::Empty,
            };
            cx.notify();
        }
    }

    pub fn has_content(&self, cx: &App) -> bool {
        !self.field.read(cx).is_blank() || !self.attachments.is_empty()
    }

    /// Styles each recognized `/skill` token in the field as an accent chip (text color + subtle
    /// rounded tint). Called only when the text, theme, project root or skill list changes —
    /// never while rendering — so an idle composer does nothing.
    fn refresh_skill_highlights(&mut self, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text().to_string();
        let uses = if crate::slash::skill_tokens(&text).is_empty() {
            Vec::new()
        } else {
            let index = crate::slash::index_for(self.state.project_root.as_deref());
            crate::slash::skill_uses(&text, &index, &[&self.state.commands])
        };
        let accent = gpui::Hsla::from(self.theme.colors.accent);
        let mut background = accent;
        background.a = 0.15;
        let highlight = TextHighlight {
            color: accent,
            background: Some(background),
            ..Default::default()
        };
        let mut highlights: Vec<(std::ops::Range<usize>, TextHighlight)> =
            uses.into_iter().map(|u| (u.range, highlight)).collect();
        let tokens: Vec<String> = self
            .dronte_fichas
            .keys()
            .filter(|token| text.contains(token.as_str()))
            .cloned()
            .collect();
        if !tokens.is_empty() {
            let ficha = TextHighlight {
                color: accent,
                background: Some(gpui::Hsla { a: 0.20, ..accent }),
                ..Default::default()
            };
            for range in crate::dronte_mentions::token_ranges(&text, &tokens) {
                highlights.push((range, ficha));
            }
        }
        self.field
            .update(cx, |f, cx| f.set_highlights(highlights, cx));
    }

    /// The skills the field cites that the composer can name (leading and later), one use per
    /// skill: from the disk index, else from what the agent reported (plugin skills included).
    pub(crate) fn cited_skills(&self, cx: &App) -> Vec<crate::slash::SkillUse> {
        let text = self.field.read(cx).text().to_string();
        if crate::slash::skill_tokens(&text).is_empty() {
            return Vec::new();
        }
        let index = crate::slash::index_for(self.state.project_root.as_deref());
        let uses = crate::slash::skill_uses(&text, &index, &[&self.state.commands]);
        crate::slash::unique_skill_uses(uses)
    }

    /// Takes every `/name` of the skill `name` out of the field (the chip's x).
    pub fn remove_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text().to_string();
        let index = crate::slash::index_for(self.state.project_root.as_deref());
        let ranges: Vec<std::ops::Range<usize>> =
            crate::slash::skill_uses(&text, &index, &[&self.state.commands])
                .into_iter()
                .filter(|u| u.entry.name.eq_ignore_ascii_case(name))
                .map(|u| u.range)
                .collect();
        if ranges.is_empty() {
            return;
        }
        let edited = crate::slash::remove_skill_tokens(&text, &ranges);
        self.field.update(cx, |f, cx| f.set_text(&edited, cx));
        self.refresh_skill_highlights(cx);
        cx.notify();
    }

    /// One removable pill for each skill cited in the field, so the composer shows every skill the
    /// message will load (the field itself cannot style a range). Nothing when none is known.
    fn skill_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let uses = self.cited_skills(cx);
        if uses.is_empty() {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let any_mcp = uses.iter().any(|u| u.entry.mcp().is_some());
        let any_skill = uses.iter().any(|u| u.entry.mcp().is_none());
        let heading = match (any_skill, any_mcp) {
            (true, true) => "Skills y MCP",
            (false, true) => "MCP",
            _ => "Skills",
        };
        let children: Vec<AnyElement> = uses
            .into_iter()
            .map(|use_| {
                let entry = use_.entry;
                let name = entry.name.clone();
                let is_mcp = entry.mcp().is_some();
                let label = entry.chip_label();
                let badge = entry.scope_badge();
                let has_path = !entry.path.as_os_str().is_empty();
                let tip = crate::row_view::entry_tip(&entry);
                let open = entry.path.display().to_string();
                let remove = name.clone();
                let body = div()
                    .id(SharedString::from(format!("composer-skill-{name}")))
                    .h_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .when(has_path, |d| d.cursor_pointer())
                    .tooltip(Tooltip::text(&t, tip))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if open.is_empty() {
                            return;
                        }
                        this.hub.update(cx, |h, cx| {
                            h.emit_event(
                                ChatEvent::OpenPath {
                                    path: open.clone(),
                                    line: None,
                                },
                                cx,
                            )
                        });
                    }))
                    .child(icon(
                        if is_mcp { Icon::Plugin } else { Icon::Sparkle },
                        14.0,
                        c.accent,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(260.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(c.text)
                            .child(SharedString::from(label)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(c.muted)
                            .child(SharedString::from(badge)),
                    );
                let x = div()
                    .id(SharedString::from(format!("composer-skill-x-{name}")))
                    .flex_none()
                    .size(px(18.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(Radius::PILL))
                    .cursor_pointer()
                    .hover(|d| d.bg(c.surface_2))
                    .tooltip(Tooltip::text(
                        &t,
                        if is_mcp {
                            "Quitar el prompt MCP del mensaje"
                        } else {
                            "Quitar la skill del mensaje"
                        },
                    ))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.remove_skill(&remove, cx)
                    }))
                    .child(icon(Icon::Close, 12.0, c.muted));
                div()
                    .h(px(26.0))
                    .max_w_full()
                    .min_w_0()
                    .pl(px(8.0))
                    .pr(px(4.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_3)
                    .border_1()
                    .border_color(c.accent)
                    .text_size(px(ty.ui_size_sm))
                    .child(body)
                    .child(x)
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .pb(px(8.0))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(heading),
                )
                .children(children)
                .into_any_element(),
        )
    }

    /// Makes sure the project's skills are being scanned once the field cites one, so the chips
    /// (and the send line) can resolve their names. Guarded: it never scans twice nor on a render.
    fn ensure_skills_for_tokens(&mut self, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text().to_string();
        if crate::slash::skill_tokens(&text).is_empty() {
            return;
        }
        self.spawn_skill_load(self.state.project_root.clone(), false, cx);
    }

    pub fn button_mode(&self, cx: &App) -> ButtonMode {
        button_mode(self.state.working, self.has_content(cx))
    }

    // ----- actions -------------------------------------------------------------------------

    /// Sends what is typed (`Enter`, or the round button). If the message or an attached text
    /// file looks like a secret, it asks first (`docs/ECOSISTEMA.md` 5.13).
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        let findings = scan_message(&text, &self.attachments);
        if !findings.is_empty() {
            self.secret_prompt = Some(SecretPrompt {
                text,
                findings,
                at_ms: None,
            });
            self.popup = None;
            self.mention = None;
            self.slash = None;
            cx.notify();
            return;
        }
        self.force_send(text, cx);
    }

    /// The confirmed send: clears the field and emits [`ComposerEvent::Send`].
    fn force_send(&mut self, text: String, cx: &mut Context<Self>) {
        let text = crate::slash::prepare_message(&text, self.state.project_root.as_deref());
        let attachments = std::mem::take(&mut self.attachments);
        self.pasted.clear();
        self.external_names.clear();
        self.dronte_chips.clear();
        self.field.update(cx, |f, cx| {
            f.take_text(cx);
            f.set_capture_nav(false);
        });
        self.mention = None;
        self.slash = None;
        self.popup = None;
        self.secret_prompt = None;
        let fichas = std::mem::take(&mut self.dronte_fichas);
        self.dispatch_dronte(text, Emit::Send { attachments }, fichas, cx);
    }

    /// What the composer delivers once an ambient mention (`@git`, `@web`, …) has been expanded.
    fn dispatch(&mut self, text: String, emit: Emit, cx: &mut Context<Self>) {
        self.notice = None;
        if !context::has_ambient(&text) {
            self.deliver(emit, text, cx);
            cx.notify();
            return;
        }
        // Git, HTTP and the terminal snapshot are read on the background executor; the field was
        // already cleared, so the message leaves once the expansion is ready (or with its tokens
        // kept and a hint when it could not be read).
        let root = self.state.project_root.clone();
        cx.spawn(async move |this, cx| {
            let (expanded, hints) = cx
                .background_executor()
                .spawn(async move { context::resolve(&text, root.as_deref()) })
                .await;
            let _ = this.update(cx, |c, cx| {
                if let Some(hint) = hints.into_iter().next() {
                    c.notice = Some(SharedString::from(hint));
                }
                c.deliver(emit, expanded, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn deliver(&mut self, emit: Emit, text: String, cx: &mut Context<Self>) {
        let event = match emit {
            Emit::Send { attachments } => ComposerEvent::Send { text, attachments },
            Emit::SendNow { attachments } => ComposerEvent::SendNow { text, attachments },
            Emit::Schedule { attachments, at_ms } => ComposerEvent::Schedule {
                text,
                attachments,
                at_ms,
            },
        };
        cx.emit(event);
    }

    /// "Enviar igualmente": sends the held message despite the secret warning.
    pub fn send_anyway(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.secret_prompt.take() {
            match p.at_ms {
                Some(at_ms) => self.force_schedule(p.text, at_ms, cx),
                None => self.force_send(p.text, cx),
            }
        }
    }

    /// "Ocultar": dismisses the warning and keeps the message in the field.
    pub fn dismiss_secret(&mut self, cx: &mut Context<Self>) {
        if self.secret_prompt.take().is_some() {
            cx.notify();
        }
    }

    /// The first matched rule while a message waits for confirmation (tests).
    #[cfg(test)]
    pub(crate) fn secret_rule(&self) -> Option<&'static str> {
        self.secret_prompt
            .as_ref()
            .and_then(|p| p.findings.first())
            .map(|f| f.rule)
    }

    /// The round button.
    pub fn press_round_button(&mut self, cx: &mut Context<Self>) {
        match self.button_mode(cx) {
            ButtonMode::Stop => cx.emit(ComposerEvent::Stop),
            ButtonMode::Queue | ButtonMode::Send => self.submit(cx),
            ButtonMode::Disabled => {}
        }
    }

    /// `Ctrl+Enter`: sends the message now, interrupting the running turn (the owner decides how).
    pub fn submit_now(&mut self, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        let findings = scan_message(&text, &self.attachments);
        if !findings.is_empty() {
            self.secret_prompt = Some(SecretPrompt {
                text,
                findings,
                at_ms: None,
            });
            self.popup = None;
            self.mention = None;
            self.slash = None;
            cx.notify();
            return;
        }
        self.force_send_now(text, cx);
    }

    fn force_send_now(&mut self, text: String, cx: &mut Context<Self>) {
        let text = crate::slash::prepare_message(&text, self.state.project_root.as_deref());
        let attachments = std::mem::take(&mut self.attachments);
        self.pasted.clear();
        self.external_names.clear();
        self.dronte_chips.clear();
        self.field.update(cx, |f, cx| {
            f.take_text(cx);
            f.set_capture_nav(false);
        });
        self.mention = None;
        self.slash = None;
        self.popup = None;
        self.secret_prompt = None;
        let fichas = std::mem::take(&mut self.dronte_fichas);
        self.dispatch_dronte(text, Emit::SendNow { attachments }, fichas, cx);
    }

    // ----- Enviar a varios (comparar agentes) ---------------------------------------------

    /// Opens/closes the "Enviar a varios…" agent picker (seeded with the first two installed
    /// agents when nothing is selected yet).
    fn toggle_compare_menu(&mut self, cx: &mut Context<Self>) {
        if matches!(self.popup, Some(Popup::Compare)) {
            self.popup = None;
            cx.notify();
            return;
        }
        if self.compare_pick.is_empty() {
            self.compare_pick = self
                .state
                .agents
                .iter()
                .filter(|a| a.available)
                .map(|a| a.kind.clone())
                .take(2)
                .collect();
        }
        self.popup = Some(Popup::Compare);
        cx.notify();
    }

    fn toggle_compare_pick(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if let Some(ix) = self.compare_pick.iter().position(|k| *k == kind) {
            self.compare_pick.remove(ix);
        } else if self.compare_pick.len() < crate::columns::MAX_COLUMNS {
            self.compare_pick.push(kind);
        } else {
            self.notice = Some(SharedString::from(format!(
                "Como máximo {} agentes a la vez.",
                crate::columns::MAX_COLUMNS
            )));
        }
        cx.notify();
    }

    /// "Comparar": the same prompt (and attachments) to each picked agent, one worktree each.
    fn send_to_many(&mut self, cx: &mut Context<Self>) {
        let raw = self.text(cx).trim().to_string();
        if raw.is_empty() && self.attachments.is_empty() {
            return;
        }
        let Some(project) = self.state.project_root.clone() else {
            self.notice = Some("El hilo no tiene un proyecto.".into());
            cx.notify();
            return;
        };
        let Some(host) = self.state.hygiene.thread else {
            self.notice = Some("Abre un hilo para comparar agentes.".into());
            cx.notify();
            return;
        };
        if !scan_message(&raw, &self.attachments).is_empty() {
            self.notice = Some(
                "El mensaje parece llevar un secreto: revísalo antes de enviarlo a varios agentes."
                    .into(),
            );
            cx.notify();
            return;
        }
        let mut starts = Vec::new();
        for kind in &self.compare_pick {
            let available = self
                .state
                .agents
                .iter()
                .any(|a| a.kind == *kind && a.available);
            if !available {
                continue;
            }
            // The current agent keeps the model/effort picked here; the others use their default.
            let same = *kind == self.state.agent;
            starts.push(crate::options::ChatStart {
                agent: kind.clone(),
                model: same.then(|| self.state.model.clone()).flatten(),
                effort: same.then(|| self.state.effort.clone()).flatten(),
                permission: self.state.permission,
            });
        }
        if starts.len() < crate::compare::MIN_AGENTS {
            self.notice = Some("Elige al menos dos agentes.".into());
            cx.notify();
            return;
        }
        let prompt = crate::slash::prepare_message(&raw, Some(&project));
        let spec = crate::compare::CompareSpec {
            project,
            prompt,
            attachments: self.attachments.clone(),
            starts,
        };
        if !self
            .hub
            .update(cx, |h, cx| h.start_compare(spec, Some(host), cx))
        {
            return;
        }
        self.attachments.clear();
        self.pasted.clear();
        self.external_names.clear();
        self.dronte_chips.clear();
        self.field.update(cx, |f, cx| {
            f.take_text(cx);
            f.set_capture_nav(false);
        });
        self.mention = None;
        self.slash = None;
        self.popup = None;
        self.secret_prompt = None;
        self.notice = None;
        cx.notify();
    }

    /// The "Enviar a varios…" button and its agent picker, next to the send button.
    fn compare_entry(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let open = matches!(self.popup, Some(Popup::Compare));
        let can = self.has_content(cx) && self.state.hygiene.thread.is_some();
        let button = IconButton::new("cmp-many", &t, Icon::Users)
            .size(if compact { 26.0 } else { 30.0 })
            .icon_size(15.0)
            .tooltip(if can {
                "Enviar a varios agentes…"
            } else {
                "Abre un hilo para enviar el mensaje a varios agentes"
            })
            .disabled(!can)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_compare_menu(cx)));
        if !open {
            return button.into_any_element();
        }
        let rows: Vec<AnyElement> = self
            .state
            .agents
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let kind = a.kind.clone();
                let selected = self.compare_pick.contains(&kind);
                let hint: Option<SharedString> = if !a.available {
                    Some("No instalado".into())
                } else {
                    None
                };
                menu_row(
                    ("cmp-many", i),
                    &t,
                    Some(ui_kit::agent_icon(a.mark(), 16.0, c.muted).into_any_element()),
                    a.label.clone(),
                    hint,
                    selected,
                    a.available,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_compare_pick(kind.clone(), cx)
                    }),
                )
                .block_mouse_except_scroll()
                .into_any_element()
            })
            .collect();
        let count = self.compare_pick.len();
        let ready = count >= crate::compare::MIN_AGENTS && self.has_content(cx);
        let footer = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(6.0))
            .pt(px(6.0))
            .pb(px(2.0))
            .child(
                div()
                    .flex_1()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(format!(
                        "{count} de {}",
                        crate::columns::MAX_COLUMNS
                    ))),
            )
            .child(
                Button::primary("cmp-many-go", &t, "Comparar")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.send_to_many(cx))),
            );
        let this = cx.entity();
        Popover::new("cmp-many-pop", &t)
            .open(true)
            .placement(Placement::TopEnd)
            .width(280.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| {
                this.update(cx, |c, cx| {
                    if matches!(c.popup, Some(Popup::Compare)) {
                        c.popup = None;
                        cx.notify();
                    }
                });
            })
            .trigger(button)
            .child(
                div()
                    .px(px(6.0))
                    .pb(px(4.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child("El mismo mensaje, un worktree por agente"),
            )
            .child(
                ScrollArea::new("cmp-many-scroll", &t)
                    .max_h(px(260.0))
                    .children(rows),
            )
            .child(footer)
            .into_any_element()
    }

    /// Opens or closes "Programar envío". Its panel only exists while it is open.
    fn toggle_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_popup(Popup::Schedule, cx);
        self.when = None;
        if self.popup == Some(Popup::Schedule) {
            self.new_when(cx).read(cx).focus(window, cx);
        }
    }

    fn new_when(&mut self, cx: &mut Context<Self>) -> Entity<WhenPicker> {
        let theme = self.theme;
        let when = cx.new(|cx| WhenPicker::new(theme, store::now_ms, None, cx));
        let sub = cx.subscribe(&when, |this, _, ev: &WhenEvent, cx| match ev {
            WhenEvent::Submit => this.schedule_picked(cx),
            WhenEvent::Cancel => this.close_popup(cx),
        });
        self.when = Some((when.clone(), sub));
        when
    }

    /// "Programar": schedules the message for the time of the panel, which explains what is wrong
    /// with a time that cannot be used.
    fn schedule_picked(&mut self, cx: &mut Context<Self>) {
        if !self.has_content(cx) {
            return;
        }
        let Some((when, _)) = &self.when else { return };
        let Some(at_ms) = when.update(cx, |w, cx| w.confirm(cx)) else {
            return;
        };
        let text = self.text(cx).trim().to_string();
        let findings = scan_message(&text, &self.attachments);
        if findings.is_empty() {
            self.force_schedule(text, at_ms, cx);
            return;
        }
        self.secret_prompt = Some(SecretPrompt {
            text,
            findings,
            at_ms: Some(at_ms),
        });
        self.mention = None;
        self.slash = None;
        self.close_popup(cx);
        cx.notify();
    }

    fn force_schedule(&mut self, text: String, at_ms: i64, cx: &mut Context<Self>) {
        let text = crate::slash::prepare_message(&text, self.state.project_root.as_deref());
        let attachments = std::mem::take(&mut self.attachments);
        self.pasted.clear();
        self.external_names.clear();
        self.dronte_chips.clear();
        self.close_popup(cx);
        self.mention = None;
        self.slash = None;
        self.secret_prompt = None;
        self.refocus_field = true;
        self.field.update(cx, |f, cx| {
            f.take_text(cx);
            f.set_capture_nav(false);
        });
        let fichas = std::mem::take(&mut self.dronte_fichas);
        self.dispatch_dronte(text, Emit::Schedule { attachments, at_ms }, fichas, cx);
    }

    fn on_field(&mut self, ev: TextFieldEvent, cx: &mut Context<Self>) {
        match ev {
            TextFieldEvent::Changed => {
                self.refresh_slash(cx);
                if self.slash.is_none() {
                    self.refresh_mention(cx);
                }
                self.refresh_advice(cx);
                self.ensure_skills_for_tokens(cx);
                self.refresh_skill_highlights(cx);
            }
            TextFieldEvent::Submit => {
                if self.slash_pending_choice(cx) {
                    self.accept_slash(None, cx);
                } else if self.mention.as_ref().is_some_and(|m| !m.items.is_empty()) {
                    self.accept_mention(None, cx);
                } else {
                    self.submit(cx);
                }
            }
            TextFieldEvent::Cancel => {
                if self.voice_recording() {
                    self.stop_voice(cx);
                } else if self.mention.is_some() || self.slash.is_some() || self.popup.is_some() {
                    self.mention = None;
                    self.slash = None;
                    self.popup = None;
                    self.field.update(cx, |f, _| f.set_capture_nav(false));
                    cx.notify();
                } else if self.state.working {
                    cx.emit(ComposerEvent::Stop);
                }
            }
            TextFieldEvent::Nav(nav) => {
                if let Some(sl) = &self.slash {
                    let n = crate::slash::palette_entries(
                        &sl.items,
                        sl.templates.len(),
                        sl.query.leading,
                    )
                    .len();
                    match nav {
                        Nav::Up | Nav::Down => {
                            // The mid-message palette can be empty (no skill matches).
                            if n > 0 {
                                if let Some(sl) = &mut self.slash {
                                    sl.selected = if nav == Nav::Up {
                                        (sl.selected + n - 1) % n
                                    } else {
                                        (sl.selected + 1) % n
                                    };
                                }
                                self.slash_reveal = true;
                                cx.notify();
                            }
                        }
                        Nav::Tab => self.accept_slash(None, cx),
                    }
                } else if self.mention.as_ref().is_some_and(|m| !m.items.is_empty()) {
                    let n = self.mention.as_ref().map_or(0, |m| m.items.len());
                    match nav {
                        Nav::Up | Nav::Down => {
                            if let Some(m) = &mut self.mention {
                                m.selected = if nav == Nav::Up {
                                    (m.selected + n - 1) % n
                                } else {
                                    (m.selected + 1) % n
                                };
                            }
                            self.mention_reveal = true;
                            cx.notify();
                        }
                        Nav::Tab => self.accept_mention(None, cx),
                    }
                }
            }
            TextFieldEvent::SubmitReverse | TextFieldEvent::Blur => {}
        }
    }

    /// Where a page/home/end key moves the highlight of a list of `len` rows (`None`: the key is
    /// not one of those, or the list is empty).
    fn list_target(key: &str, len: usize, current: usize) -> Option<usize> {
        if len == 0 {
            return None;
        }
        Some(match key {
            "pageup" => current.saturating_sub(LIST_PAGE),
            "pagedown" => (current + LIST_PAGE).min(len - 1),
            "home" => 0,
            "end" => len - 1,
            _ => return None,
        })
    }

    /// Handles a page/home/end key for whichever composer list is open (`/` first, then `@`).
    /// Returns whether it moved the highlight.
    fn move_list(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if let Some(target) = self.slash.as_ref().and_then(|s| {
            let len =
                crate::slash::palette_entries(&s.items, s.templates.len(), s.query.leading).len();
            Self::list_target(key, len, s.selected.min(len.saturating_sub(1)))
        }) {
            if let Some(sl) = &mut self.slash {
                sl.selected = target;
            }
            self.slash_reveal = true;
            cx.notify();
            return true;
        }
        if let Some(target) = self
            .mention
            .as_ref()
            .and_then(|m| Self::list_target(key, m.items.len(), m.selected))
        {
            if let Some(m) = &mut self.mention {
                m.selected = target;
            }
            self.mention_reveal = true;
            cx.notify();
            return true;
        }
        false
    }

    /// Recomputes the slash palette: a `/` starts a word, the caret is in that word. At the start
    /// of the message every command is offered; after whitespace, only skills (the agents only
    /// run a command when it starts the message).
    fn refresh_slash(&mut self, cx: &mut Context<Self>) {
        let (text, caret) = {
            let f = self.field.read(cx);
            (f.text().to_string(), f.caret())
        };
        let Some(q) = crate::slash::slash_at(&text, caret) else {
            if self.slash.take().is_some() {
                self.field.update(cx, |f, _| f.set_capture_nav(false));
                cx.notify();
            }
            return;
        };
        // The palette is the only place that re-reads the skills from disk (the project may have
        // new ones since the last time it was opened).
        let opening = self.slash.is_none();
        self.close_mention(cx);
        if opening {
            self.spawn_skill_load(self.state.project_root.clone(), true, cx);
            self.ensure_templates(cx);
        }
        let (items, templates) = if q.leading {
            (
                crate::slash::filter_commands(&self.state.commands, &q.query, SLASH_ROWS),
                crate::templates::filter(&self.templates, &q.query),
            )
        } else {
            (
                crate::slash::filter_skills_only(&self.state.commands, &q.query, SLASH_ROWS),
                Vec::new(),
            )
        };
        let total = crate::slash::palette_entries(&items, templates.len(), q.leading).len();
        // A new token or a new filter starts at the top (and scrolled to the top); only a redraw
        // with the same query keeps the highlight where it was.
        let (selected, reset) = match &self.slash {
            Some(s) if s.query.range.start == q.range.start && s.query.query == q.query => {
                (s.selected.min(total.saturating_sub(1)), false)
            }
            _ => (0, true),
        };
        if reset {
            self.slash_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            self.slash_reveal = false;
        }
        let capture = true;
        self.slash = Some(Slash {
            query: q,
            items,
            templates,
            selected,
        });
        self.field.update(cx, |f, _| f.set_capture_nav(capture));
        cx.notify();
    }

    /// `Enter` picks the highlighted command instead of sending, unless what is typed already is
    /// exactly that command (then it runs). The fixed "add skill" row is always a choice.
    fn slash_pending_choice(&self, cx: &App) -> bool {
        let Some(sl) = &self.slash else { return false };
        let entries =
            crate::slash::palette_entries(&sl.items, sl.templates.len(), sl.query.leading);
        match entries.get(sl.selected) {
            Some(crate::slash::PaletteEntry::AddSkill) => true,
            Some(crate::slash::PaletteEntry::Catalog) => true,
            Some(crate::slash::PaletteEntry::Template(_)) => true,
            Some(crate::slash::PaletteEntry::Command(i)) => {
                let Some(cmd) = sl.items.get(*i) else {
                    return false;
                };
                let text = self.field.read(cx).text().trim().to_string();
                text != format!("/{}", cmd.name)
            }
            None => false,
        }
    }

    /// Puts the chosen command (`index` is an entry of [`crate::slash::palette_entries`], or the
    /// highlighted one) in place of the `/query`. The fixed "add skill" entry opens the dialog.
    pub fn accept_slash(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let Some(sl) = self.slash.take() else { return };
        let entries =
            crate::slash::palette_entries(&sl.items, sl.templates.len(), sl.query.leading);
        let Some(entry) = entries.get(index.unwrap_or(sl.selected)).copied() else {
            return;
        };
        let cmd = match entry {
            crate::slash::PaletteEntry::AddSkill => {
                self.open_skill_dialog(cx);
                return;
            }
            crate::slash::PaletteEntry::Catalog => {
                self.open_catalog_dialog(cx);
                return;
            }
            crate::slash::PaletteEntry::Template(i) => {
                if let Some(template) = sl.templates.get(i).cloned() {
                    // Remove the `/token` from the field: the form is what the user sees now.
                    self.field.update(cx, |f, cx| {
                        f.set_capture_nav(false);
                        f.replace_range(sl.query.range.clone(), "", cx);
                    });
                    self.open_template(template, cx);
                }
                return;
            }
            crate::slash::PaletteEntry::Command(i) => match sl.items.get(i) {
                Some(cmd) => cmd,
                None => return,
            },
        };
        let insert = format!("/{} ", cmd.name);
        self.field.update(cx, |f, cx| {
            f.set_capture_nav(false);
            f.replace_range(sl.query.range.clone(), &insert, cx);
        });
        self.slash = None;
        cx.notify();
    }

    /// Opens the "create a skill" dialog (from `+ Agregar skill…`), clearing the form and asking
    /// for the name to take the focus on the next paint.
    pub fn open_skill_dialog(&mut self, cx: &mut Context<Self>) {
        self.popup = None;
        self.slash = None;
        self.field.update(cx, |f, _| f.set_capture_nav(false));
        self.skill_name.update(cx, |f, cx| f.set_text("", cx));
        self.skill_desc.update(cx, |f, cx| f.set_text("", cx));
        self.skill_body.update(cx, |f, cx| f.set_text("", cx));
        self.skill_form = Some(SkillForm {
            user_scope: false,
            error: None,
            focus_pending: true,
        });
        cx.notify();
    }

    fn close_skill_dialog(&mut self, cx: &mut Context<Self>) {
        if self.skill_form.take().is_some() {
            cx.notify();
        }
    }

    /// Starts (background) the scan of the project's skills. `force` rescans a cached list, which
    /// only the `/` palette does (see [`crate::slash`]): typing and rendering never touch the disk.
    fn spawn_skill_load(&mut self, root: Option<PathBuf>, force: bool, cx: &mut Context<Self>) {
        // Without a project the user's and the plugins' skills are still scanned.
        if !crate::slash::begin_load(root.as_deref(), force) {
            return;
        }
        let account = self.state.account.clone();
        let home = crate::slash::home_dir();
        cx.spawn(async move |this, cx| {
            let scan_root = root.clone();
            let index = cx
                .background_executor()
                .spawn(async move {
                    crate::slash::SkillIndex::scan(
                        scan_root.as_deref(),
                        home.as_deref(),
                        account.as_deref().map(Path::new),
                    )
                })
                .await;
            crate::slash::store_index(root.as_deref(), index);
            let _ = this.update(cx, |this, cx| {
                this.refresh_skill_highlights(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the Skills catalog (from the fixed "Ver todas las skills…" row).
    pub fn open_catalog_dialog(&mut self, cx: &mut Context<Self>) {
        self.popup = None;
        self.slash = None;
        self.field.update(cx, |f, _| f.set_capture_nav(false));
        self.catalog_search.update(cx, |f, cx| f.set_text("", cx));
        self.catalog = Some(CatalogForm {
            focus_pending: true,
        });
        self.spawn_skill_load(self.state.project_root.clone(), false, cx);
        cx.notify();
    }

    fn close_catalog_dialog(&mut self, cx: &mut Context<Self>) {
        if self.catalog.take().is_some() {
            cx.notify();
        }
    }

    /// Makes sure the project and user templates are being loaded (once per project; the
    /// built-ins are always there, so the palette is usable even before the disk answers).
    fn ensure_templates(&mut self, cx: &mut Context<Self>) {
        let root = self.state.project_root.clone();
        if self.templates_loading || (self.templates_loaded && self.templates_root == root) {
            return;
        }
        self.templates_loading = true;
        let user = store::paths::app_data_dir_path()
            .ok()
            .map(|dir| dir.join("templates"));
        cx.spawn(async move |this, cx| {
            let scan_root = root.clone();
            let loaded =
                cx.background_executor()
                    .spawn(async move {
                        crate::templates::load_all(scan_root.as_deref(), user.as_deref())
                    })
                    .await;
            let _ = this.update(cx, move |c, cx| {
                let mut all = crate::templates::builtins();
                all.extend(loaded);
                c.templates = all;
                c.templates_loaded = true;
                c.templates_loading = false;
                c.templates_root = root;
                if c.slash.is_some() {
                    c.refresh_slash(cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens the placeholder form of `template` (never sends: it only fills the composer).
    pub fn open_template(&mut self, template: crate::templates::Template, cx: &mut Context<Self>) {
        self.popup = None;
        self.slash = None;
        self.field.update(cx, |f, _| f.set_capture_nav(false));
        let theme = self.theme;
        let placeholders = crate::templates::placeholders(&template.body);
        let mut fields = Vec::with_capacity(placeholders.len());
        for placeholder in &placeholders {
            let label = placeholder.label.clone();
            let field = cx.new(|cx| TextField::new(theme, cx).bare().placeholder(label));
            let sub = cx.subscribe(&field, |_, _f, _ev: &TextFieldEvent, cx| cx.notify());
            self._subs.push(sub);
            fields.push((placeholder.clone(), field));
        }
        let wants_files = placeholders.iter().any(|p| p.is_file);
        self.template_form = Some(TemplateForm {
            template,
            fields,
            files: None,
            focus_pending: true,
            error: None,
        });
        if wants_files && let Some(root) = self.state.project_root.clone() {
            cx.spawn(async move |this, cx| {
                let files =
                    cx.background_executor()
                        .spawn(async move {
                            crate::mentions::walk_files(&root, crate::mentions::MAX_FILES)
                        })
                        .await;
                let _ = this.update(cx, |c, cx| {
                    if let Some(form) = &mut c.template_form {
                        form.files = Some(Arc::new(files));
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn close_template(&mut self, cx: &mut Context<Self>) {
        if self.template_form.take().is_some() {
            cx.notify();
        }
    }

    /// "Rellenar": fills the composer with the template body (empty fields keep the form open).
    pub(crate) fn apply_template(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.template_form else {
            return;
        };
        let mut values = Vec::with_capacity(form.fields.len());
        let mut missing = false;
        for (placeholder, field) in &form.fields {
            let value = field.read(cx).text().trim().to_string();
            if value.is_empty() {
                missing = true;
            }
            values.push((placeholder.label.clone(), value));
        }
        if missing {
            if let Some(form) = &mut self.template_form {
                form.error = Some("Completa todos los campos".into());
            }
            cx.notify();
            return;
        }
        let body = crate::templates::fill(&form.template.body, &values);
        self.template_form = None;
        self.set_text(&body, cx);
        self.refocus_field = true;
        cx.notify();
    }

    /// A file placeholder was resolved: put the (project-relative) path in its field.
    pub(crate) fn pick_template_file(
        &mut self,
        field: &Entity<TextField>,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        field.update(cx, |f, cx| f.set_text(path, cx));
        if let Some(form) = &mut self.template_form {
            form.error = None;
        }
        cx.notify();
    }

    /// "Guardar como plantilla": writes the current text as a new `.md` in the project (or the
    /// user folder). The title comes from the first line.
    pub(crate) fn save_current_as_template(&mut self, cx: &mut Context<Self>) {
        let body = self.text(cx);
        if body.trim().is_empty() {
            self.notice = Some("Escribe algo antes de guardarlo como plantilla".into());
            cx.notify();
            return;
        }
        self.popup = None;
        let title = crate::templates::title_from_body(&body);
        let project = self.state.project_root.clone();
        let user_dir = store::paths::app_data_dir_path()
            .ok()
            .map(|dir| dir.join("templates"));
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let dir =
                        crate::templates::project_templates_dir(project.as_deref()).or(user_dir);
                    match dir {
                        Some(dir) => crate::templates::save_template(&dir, &title, None, &body)
                            .map_err(|e| e.to_string()),
                        None => Err("no hay una carpeta donde guardar la plantilla".to_string()),
                    }
                })
                .await;
            let _ = this.update(cx, move |c, cx| {
                c.notice = Some(match saved {
                    Ok(path) => {
                        format!("Plantilla guardada en {}", crate::util::tail_path(&path, 4)).into()
                    }
                    Err(e) => format!("No se pudo guardar la plantilla: {e}").into(),
                });
                c.reload_templates(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Re-reads the template folders after a save (background).
    fn reload_templates(&mut self, cx: &mut Context<Self>) {
        self.templates_loaded = false;
        self.ensure_templates(cx);
    }

    /// "Usar" in the catalog: puts `/name ` in the composer and closes the dialog.
    fn use_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        self.catalog = None;
        self.set_text(&format!("/{name} "), cx);
        self.refocus_field = true;
        cx.notify();
    }

    /// "Abrir SKILL.md" in the catalog: opens the file in the viewer.
    fn open_skill_md(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.catalog = None;
        let path = path.display().to_string();
        self.hub.update(cx, |h, cx| {
            h.emit_event(crate::hub::ChatEvent::OpenPath { path, line: None }, cx)
        });
        cx.notify();
    }

    /// "Copiar nombre" in the catalog.
    fn copy_skill_name(&mut self, name: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(name.to_string()));
    }

    /// The catalog's list for the typed search (only the cached index: no disk here).
    fn catalog_entries(&self, cx: &App) -> Vec<crate::slash::SkillEntry> {
        let index = crate::slash::index_for(self.state.project_root.as_deref());
        let query = self.catalog_search.read(cx).text().to_string();
        crate::slash::filter_skills(&index, &query, 200)
    }

    #[cfg(test)]
    pub(crate) fn catalog_count(&self, cx: &App) -> usize {
        self.catalog_entries(cx).len()
    }

    fn clear_skill_error(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.skill_form
            && form.error.is_some()
        {
            form.error = None;
            cx.notify();
        }
    }

    fn set_skill_error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.skill_form {
            form.error = Some(message.into());
        }
        cx.notify();
    }

    /// Reads a `SKILL.md` the user picks and fills the form with it (the user still confirms the
    /// scope and the save). No synthetic input: the picker is a normal file dialog.
    fn import_skill(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                let front = agents_driver::commands::parse_front(&text);
                let folder = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let name = front.name.unwrap_or(folder);
                let body = text
                    .split_once("\n---\n")
                    .map(|(_, rest)| rest.trim_start_matches(['\r', '\n']).to_string())
                    .unwrap_or_else(|| text.clone());
                let _ = this.update(cx, |c, cx| {
                    c.skill_name.update(cx, |f, cx| f.set_text(&name, cx));
                    c.skill_desc
                        .update(cx, |f, cx| f.set_text(&front.description, cx));
                    c.skill_body.update(cx, |f, cx| f.set_text(&body, cx));
                    c.clear_skill_error(cx);
                });
            }
        })
        .detach();
    }

    /// Saves the form as `<scope>/.claude/skills/<slug>/SKILL.md`. On success the skill is added
    /// to the palette immediately (its parameters come from the same front-matter parser the
    /// discovery uses) and the discovery cache is dropped so the next scan sees it too.
    fn create_skill(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.skill_form else { return };
        let user_scope = form.user_scope;
        let name = self.skill_name.read(cx).text().trim().to_string();
        let description = self.skill_desc.read(cx).text().trim().to_string();
        if name.is_empty() {
            self.set_skill_error("Ponle un nombre a la skill.", cx);
            return;
        }
        if description.is_empty() {
            self.set_skill_error("Escribe una descripción: así sabrás cuándo usarla.", cx);
            return;
        }
        let instructions = self.skill_body.read(cx).text().to_string();
        let scope = if user_scope {
            crate::slash::SkillScope::User
        } else {
            crate::slash::SkillScope::Project
        };
        let dir = crate::slash::skill_dir(
            scope,
            self.state.project_root.as_deref(),
            crate::slash::home_dir().as_deref(),
        );
        let Some(dir) = dir else {
            self.set_skill_error(
                if user_scope {
                    "No se encontró tu carpeta de usuario."
                } else {
                    "Este chat no tiene carpeta de proyecto."
                },
                cx,
            );
            return;
        };
        let file = match crate::slash::write_skill(&dir, &name, &description, &instructions) {
            Ok(file) => file,
            Err(e) => {
                self.set_skill_error(format!("No se pudo crear la skill: {e}"), cx);
                return;
            }
        };
        let slug = crate::slash::skill_slug(&name);
        let front = std::fs::read_to_string(&file)
            .map(|t| agents_driver::commands::parse_front(&t))
            .unwrap_or_else(|_| {
                agents_driver::commands::parse_front(&crate::slash::skill_markdown(
                    &slug,
                    &description,
                    &instructions,
                ))
            });
        let command = SlashCommand {
            name: front.name.unwrap_or_else(|| slug.clone()),
            description: front.description,
            hint: front.hint,
            origin: CommandOrigin::Skill,
            source: if user_scope {
                CommandSource::User
            } else {
                CommandSource::Project
            },
            model_invocable: front.model_invocable,
        };
        if !self.state.commands.iter().any(|c| c.name == command.name) {
            self.state.commands.push(command);
        }
        // The ChatView's own discovery cache is keyed by folder mtimes, but it may not rescan on
        // its own: drop it so the next refresh lists the new skill too.
        agents_driver::commands::invalidate();
        self.skill_form = None;
        self.set_text("/", cx);
        cx.notify();
    }

    /// Demos and screenshots: opens the "create a skill" dialog with the form empty.
    pub fn debug_open_skill_dialog(&mut self, cx: &mut Context<Self>) {
        self.open_skill_dialog(cx);
    }

    /// The palette's entries and the highlighted one.
    #[cfg(test)]
    pub(crate) fn slash_state(&self) -> Option<(Vec<String>, usize)> {
        self.slash
            .as_ref()
            .map(|s| (s.items.iter().map(|c| c.name.clone()).collect(), s.selected))
    }

    /// Opens the info popover (`/mcp`, `/context`) and asks the agent for fresh data.
    pub fn open_info(&mut self, cx: &mut Context<Self>) {
        self.popup = Some(Popup::Info);
        let caps = self.state.info.caps;
        if caps.context_usage {
            cx.emit(ComposerEvent::Control(
                agents_driver::ControlRequest::ContextUsage,
            ));
        }
        if caps.mcp {
            cx.emit(ComposerEvent::Control(
                agents_driver::ControlRequest::McpStatus,
            ));
        }
        cx.notify();
    }

    /// Recomputes the `@` picker from the text and the caret.
    fn refresh_mention(&mut self, cx: &mut Context<Self>) {
        let (text, caret) = {
            let f = self.field.read(cx);
            (f.text().to_string(), f.caret())
        };
        let Some(q) = mention_at(&text, caret) else {
            self.close_mention(cx);
            return;
        };
        // `@skill:name` lists skills instead of files, so a skill can be cited anywhere.
        let lower = q.query.to_ascii_lowercase();
        if lower.starts_with("skill:") {
            self.spawn_skill_load(self.state.project_root.clone(), false, cx);
            let index = crate::slash::index_for(self.state.project_root.as_deref());
            let items = crate::slash::skill_mentions(&index, &q.query[6..], MENTION_ROWS);
            let (selected, reset) = match &self.mention {
                Some(m) if m.query.range.start == q.range.start && m.query.query == q.query => {
                    (m.selected.min(items.len().saturating_sub(1)), false)
                }
                _ => (0, true),
            };
            if reset {
                self.mention_scroll
                    .set_offset(gpui::point(px(0.0), px(0.0)));
                self.mention_reveal = false;
            }
            self.mention = Some(Mention {
                query: q,
                items,
                selected,
                dronte_start: None,
                dronte: Vec::new(),
                loading_dronte: false,
            });
            self.field.update(cx, |f, _| f.set_capture_nav(true));
            cx.notify();
            return;
        }
        // Ambient context (`@git`, `@terminal`, `@error`, `@web`) first, then project files. The
        // git submenu needs the recent commits, which are loaded in the background (never here).
        let git_open = lower.starts_with("git") && !lower.contains(':');
        if git_open {
            self.ensure_git_log(cx);
        }
        let mut items =
            context::mention_items(&q.query, self.git_log.as_ref().map(|log| log.as_slice()));
        if let Some(root) = self.state.project_root.clone() {
            let files = self.hub.read(cx).files_for(&root);
            match files {
                Some(f) => items.extend(filter_files(&f, &q.query, MENTION_ROWS)),
                None => {
                    self.hub.update(cx, |h, cx| h.load_files(root, cx));
                }
            }
        }
        let prev = self
            .mention
            .as_ref()
            .filter(|m| m.query.range.start == q.range.start && m.query.query == q.query)
            .cloned();
        let mut dronte_start = None;
        let mut dronte = Vec::new();
        let mut loading_dronte = false;
        if let Some(p) = &prev {
            if p.dronte_start.is_some() {
                dronte_start = Some(items.len());
                dronte = p.dronte.clone();
                for c in &dronte {
                    items.push(c.label.clone());
                }
            }
            loading_dronte = p.loading_dronte;
        }
        let (selected, reset) = match &prev {
            Some(m) => (m.selected.min(items.len().saturating_sub(1)), false),
            None => (0, true),
        };
        if reset {
            self.mention_scroll
                .set_offset(gpui::point(px(0.0), px(0.0)));
            self.mention_reveal = false;
        }
        if prev.is_none() {
            loading_dronte = self.spawn_dronte_complete(q.query.clone(), cx);
        }
        let capture = !items.is_empty() || loading_dronte;
        self.mention = Some(Mention {
            query: q,
            items,
            selected,
            dronte_start,
            dronte,
            loading_dronte,
        });
        self.field.update(cx, |f, _| f.set_capture_nav(capture));
        cx.notify();
    }

    fn close_mention(&mut self, cx: &mut Context<Self>) {
        // Typing on closes the picker and cancels the pending Dronte debounce.
        self.dronte_complete_task = None;
        self.dronte_seq = self.dronte_seq.wrapping_add(1);
        if self.mention.take().is_some() {
            self.field.update(cx, |f, _| f.set_capture_nav(false));
            cx.notify();
        }
    }

    /// Inserts the chosen path (`index`, or the highlighted one) in place of the `@query`. A
    /// `skill:<name>` entry becomes `@skill:<name>` (expanded to its path when the message is sent).
    pub fn accept_mention(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let Some(m) = self.mention.take() else { return };
        let ix = index.unwrap_or(m.selected);
        let Some(item) = m.items.get(ix) else { return };
        if let Some(candidate) = m
            .dronte_start
            .and_then(|start| ix.checked_sub(start))
            .and_then(|offset| m.dronte.get(offset))
        {
            let token = format!("@{}", candidate.label);
            self.dronte_fichas
                .insert(token.clone(), candidate.mention.clone());
            self.dronte_cards.remove(&token);
            let insert = format!("{token} ");
            self.field.update(cx, |f, cx| {
                f.set_capture_nav(false);
                f.replace_range(m.query.range.clone(), &insert, cx);
            });
            self.mention = None;
            self.refresh_skill_highlights(cx);
            cx.notify();
            return;
        }
        // The ambient submenu root (`git`) stays open so its options can be picked next.
        if item == "ctx:git" {
            self.field.update(cx, |f, cx| {
                f.set_capture_nav(true);
                f.replace_range(m.query.range.clone(), "@git", cx);
            });
            self.mention = None;
            self.refresh_mention(cx);
            return;
        }
        let insert = if item.starts_with("skill:") || item.starts_with("git:") {
            format!("@{item} ")
        } else if let Some(rest) = item.strip_prefix("ctx:") {
            match rest {
                "terminal" => "@terminal ".to_string(),
                "error" => "@error ".to_string(),
                "web" => "@web:".to_string(),
                _ => return,
            }
        } else {
            format!("{} ", crate::mentions::format_mention(item))
        };
        self.field.update(cx, |f, cx| {
            f.set_capture_nav(false);
            f.replace_range(m.query.range.clone(), &insert, cx);
        });
        // `replace_range` re-ran the mention logic through `Changed`: the token is closed now.
        self.mention = None;
        cx.notify();
    }

    /// The `@` of the "mencionar archivo" menu entry.
    fn insert_at_sign(&mut self, cx: &mut Context<Self>) {
        self.popup = None;
        self.field.update(cx, |f, cx| f.insert("@", cx));
        cx.notify();
    }

    fn pick_files(&mut self, cx: &mut Context<Self>) {
        self.popup = None;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |c, cx| c.add_attachments(paths, cx));
            }
        })
        .detach();
        cx.notify();
    }

    /// Opens the model picker afresh: the list is checked in the background when it is older than ten
    /// minutes (`ensure_models`; no prompt is sent), the search is empty, the highlight is on the first
    /// row and the search field takes the keys on the next render.
    fn start_model_picker(&mut self, cx: &mut Context<Self>) {
        let (agent, root) = (self.state.agent.clone(), self.state.project_root.clone());
        self.hub
            .update(cx, |h, cx| h.ensure_models(&agent, root, cx));
        self.model_search.update(cx, |f, cx| f.set_text("", cx));
        self.model_cursor = 0;
        self.model_scroll_pending = true;
        self.model_focus_pending = true;
    }

    fn toggle_popup(&mut self, p: Popup, cx: &mut Context<Self>) {
        if p == Popup::Model {
            self.start_model_picker(cx);
        }
        self.popup = if self.popup.as_ref().map(std::mem::discriminant)
            == Some(std::mem::discriminant(&p))
        {
            None
        } else {
            Some(p)
        };
        cx.notify();
    }

    fn pick_agent(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if kind == self.state.agent {
            self.popup = None;
        } else {
            self.popup = Some(Popup::Handoff {
                agent: kind.clone(),
                preview: Preview::Loading,
            });
            cx.emit(ComposerEvent::PickAgent(kind));
        }
        cx.notify();
    }

    fn confirm_switch(&mut self, agent: AgentKind, cx: &mut Context<Self>) {
        self.popup = None;
        cx.emit(ComposerEvent::ConfirmSwitch { agent, model: None });
        cx.notify();
    }

    /// A very long text paste becomes a temporary attachment (a chip) instead of filling the
    /// field. Returns `true` when it did (the caller stops the normal paste). `None` / short
    /// texts are left to the field.
    fn paste_text_as_attachment(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) else {
            return false;
        };
        if !is_large_paste(&text) {
            return false;
        }
        match save_pasted_text(&text) {
            Ok(path) => {
                self.pasted.insert(path.clone(), text.lines().count());
                self.add_attachments(vec![path], cx);
                true
            }
            Err(e) => {
                log::warn!("composer: failed to save pasted text: {e}");
                false
            }
        }
    }

    /// The chip of a pasted text was clicked ("expandir"): its content goes back into the field
    /// and the attachment is dropped, so it can be edited or sent as a normal message.
    fn expand_pasted(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let current = self.text(cx);
        let merged = if current.trim().is_empty() {
            text
        } else {
            format!("{current}\n{text}")
        };
        self.set_text(&merged, cx);
        self.attachments.retain(|a| a != path);
        self.dronte_chips.remove(path);
        self.pasted.remove(path);
        cx.notify();
    }

    /// Checks the clipboard for pasted images (raw image data or copied image files).
    /// Returns `true` when at least one image was attached so the caller stops paste propagation
    /// before `TextField::on_paste` runs; returns `false` for plain text so normal paste works.
    fn paste_images_from_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        let paths = clipboard_images(cx);
        if paths.is_empty() {
            return false;
        }
        self.add_attachments(paths, cx);
        true
    }
}

/// The images of the clipboard (raw image data or copied image files), as files.
fn clipboard_images(cx: &App) -> Vec<PathBuf> {
    if let Some(item) = cx.read_from_clipboard() {
        let mut saved = Vec::new();
        for entry in item.entries() {
            if let ClipboardEntry::Image(image) = entry
                && !image.bytes.is_empty()
            {
                let ext = format_ext(image.format);
                match save_pasted_image(&image.bytes, ext) {
                    Ok(path) => saved.push(path),
                    Err(e) => log::warn!("composer: failed to save pasted image: {e}"),
                }
            }
        }
        if !saved.is_empty() {
            return saved;
        }
    }
    #[cfg(all(windows, not(test)))]
    if let Some(paths) = read_windows_clipboard_images() {
        return paths;
    }
    Vec::new()
}

/// What a paste attaches instead of typing, like the composer does: images, or a very long text
/// saved as a file. Empty for a normal paste.
pub fn clipboard_files(cx: &App) -> Vec<PathBuf> {
    let images = clipboard_images(cx);
    if !images.is_empty() {
        return images;
    }
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .filter(|text| is_large_paste(text))
        .and_then(|text| save_pasted_text(&text).ok())
        .into_iter()
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Secret scanner (docs/ECOSISTEMA.md 5.13)
// ---------------------------------------------------------------------------------------------

/// Text attachments larger than this are not read for the secret check.
const SECRET_SCAN_MAX: u64 = 1_000_000;

/// Scans the message and any attached text file with `secrets_core::scan_text`.
fn scan_message(text: &str, attachments: &[PathBuf]) -> Vec<secrets_core::Finding> {
    let mut found = secrets_core::scan_text(text, "mensaje");
    for path in attachments {
        if is_image_path(path) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > SECRET_SCAN_MAX {
            continue;
        }
        let Ok(body) = std::fs::read_to_string(path) else {
            continue;
        };
        let label = path.to_string_lossy().replace('\\', "/");
        found.extend(secrets_core::scan_text(&body, &label));
    }
    found.sort_by(|a, b| {
        (&a.file, a.line, a.column, a.rule).cmp(&(&b.file, b.line, b.column, b.rule))
    });
    found.dedup();
    found
}

// ---------------------------------------------------------------------------------------------
// Clipboard image helpers
// ---------------------------------------------------------------------------------------------

static PASTE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Whether `path` has a common raster image extension.
pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
    )
}

fn format_ext(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Gif => "gif",
        ImageFormat::Webp => "webp",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        ImageFormat::Svg => "svg",
    }
}

pub(crate) fn save_pasted_image(bytes: &[u8], ext: &str) -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(chat_core::pasted::PASTE_DIR);
    std::fs::create_dir_all(&dir)?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let seq = PASTE_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("pasted-image-{ts}-{seq}.{ext}"));
    std::fs::write(&path, bytes)?;
    Ok(path)
}

pub(crate) fn image_paths_from_drop(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| p.is_file() && is_image_path(p))
        .collect()
}

/// Pasted text longer than this many lines (or [`LARGE_PASTE_CHARS`] characters) becomes a
/// temporary text attachment instead of filling the field.
pub const LARGE_PASTE_LINES: usize = 40;
pub const LARGE_PASTE_CHARS: usize = 4000;

/// Whether a paste should be kept as an attachment (`> ~40 lines` or `> ~4000` characters).
pub fn is_large_paste(text: &str) -> bool {
    text.lines().count() > LARGE_PASTE_LINES || text.chars().count() > LARGE_PASTE_CHARS
}

/// Chip text of a pasted-text attachment.
pub fn pasted_text_label(lines: usize) -> String {
    format!("Texto pegado · {}", pasted_lines(lines))
}

fn pasted_lines(lines: usize) -> String {
    if lines == 1 {
        "1 línea".to_string()
    } else {
        format!("{lines} líneas")
    }
}

/// Saves `text` next to the pasted images (a temporary `.txt`).
pub(crate) fn save_pasted_text(text: &str) -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(chat_core::pasted::PASTE_DIR);
    std::fs::create_dir_all(&dir)?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let seq = PASTE_SEQ.fetch_add(1, Ordering::Relaxed);
    let prefix = chat_core::pasted::PASTED_TEXT_PREFIX;
    let path = dir.join(format!("{prefix}{ts}-{seq}.txt"));
    std::fs::write(&path, text)?;
    Ok(path)
}

/// Converts a Windows `CF_DIB` / `CF_DIBV5` memory block (a BMP without its 14-byte file header)
/// into PNG bytes.
pub(crate) fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    if (header_size as usize) < 40 || (header_size as usize) > dib.len() {
        return None;
    }
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);
    let color_table_entries = if clr_used > 0 {
        clr_used
    } else if bit_count <= 8 {
        1u32.checked_shl(bit_count as u32).unwrap_or(0)
    } else {
        0
    };
    let color_table_bytes = color_table_entries.checked_mul(4)?;
    // BITMAPINFOHEADER (40 bytes) with BI_BITFIELDS (3) is followed by 3 DWORD masks.
    let masks_bytes: u32 = if header_size == 40 && compression == 3 {
        12
    } else {
        0
    };
    let pixel_offset = 14u32
        .checked_add(header_size)?
        .checked_add(masks_bytes)?
        .checked_add(color_table_bytes)?;
    let file_size = 14u32.checked_add(u32::try_from(dib.len()).ok()?)?;

    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);

    let decoded = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).ok()?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

#[cfg(all(windows, not(test)))]
fn read_windows_clipboard_images() -> Option<Vec<PathBuf>> {
    use std::sync::LazyLock;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }

    static FMT_PNG: LazyLock<u32> =
        LazyLock::new(|| unsafe { RegisterClipboardFormatW(windows::core::w!("PNG")) });
    static FMT_JFIF: LazyLock<u32> =
        LazyLock::new(|| unsafe { RegisterClipboardFormatW(windows::core::w!("JFIF")) });
    static FMT_GIF: LazyLock<u32> =
        LazyLock::new(|| unsafe { RegisterClipboardFormatW(windows::core::w!("GIF")) });

    unsafe { OpenClipboard(None) }.ok()?;
    let _guard = Guard;

    let read_bytes = |fmt: u32| -> Option<Vec<u8>> {
        if fmt == 0 || unsafe { IsClipboardFormatAvailable(fmt) }.is_err() {
            return None;
        }
        let handle = unsafe { GetClipboardData(fmt) }.ok()?;
        let global = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(global) };
        if size == 0 {
            return None;
        }
        let ptr = unsafe { GlobalLock(global) };
        if ptr.is_null() {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) }.to_vec();
        let _ = unsafe { GlobalUnlock(global) };
        Some(bytes)
    };

    // 1. Copied image files from Explorer (CF_HDROP).
    if unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok()
        && let Ok(handle) = unsafe { GetClipboardData(CF_HDROP.0 as u32) }
    {
        let global = HGLOBAL(handle.0);
        let ptr = unsafe { GlobalLock(global) };
        if !ptr.is_null() {
            let hdrop = HDROP(ptr);
            let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = unsafe { DragQueryFileW(hdrop, i, None) } as usize;
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; len + 1];
                let copied = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) } as usize;
                if copied > 0 {
                    paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..copied])));
                }
            }
            let _ = unsafe { GlobalUnlock(global) };
            let imgs = image_paths_from_drop(paths);
            if !imgs.is_empty() {
                return Some(imgs);
            }
        }
    }

    // 2. If plain text is on the clipboard, let TextField paste it instead of hijacking
    //    spreadsheets or rich selections that also publish a fallback bitmap.
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_ok() {
        return None;
    }

    // 3. Raw encoded image formats or DIB/DIBV5 screenshots (Win+Shift+S, PrintScreen, Paint).
    for (fmt, ext) in [(*FMT_PNG, "png"), (*FMT_JFIF, "jpg"), (*FMT_GIF, "gif")] {
        if let Some(bytes) = read_bytes(fmt)
            && let Ok(path) = save_pasted_image(&bytes, ext)
        {
            return Some(vec![path]);
        }
    }
    for fmt in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
        if let Some(dib) = read_bytes(fmt)
            && let Some(png) = dib_to_png(&dib)
            && let Ok(path) = save_pasted_image(&png, "png")
        {
            return Some(vec![path]);
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

/// `8% ▬ 1M` plus its tooltip, or `None` while the agent has not reported a window.
/// `note`: a line of the tooltip about the compaction (the threshold, or why there is none).
fn context_meter(
    theme: &Theme,
    ctx: Option<ContextUsage>,
    compact: bool,
    note: Option<String>,
) -> Option<AnyElement> {
    let ctx = ctx?;
    let c = theme.colors;
    let ty = theme.typography;
    let pct = if ctx.percent > 0.0 && ctx.percent < 1.0 {
        "<1%".to_string()
    } else {
        format!("{}%", ctx.percent.round() as u32)
    };
    let mut tip = format!(
        "Contexto: {} de {} tokens ({pct})",
        format_tokens(ctx.used_tokens),
        format_tokens(ctx.window_tokens)
    );
    if let Some(note) = note {
        tip.push('\n');
        tip.push_str(&note);
    }
    let t = *theme;
    Some(
        div()
            .id("cmp-context")
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(6.0))
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .tooltip(Tooltip::text(&t, tip))
            .child(pct)
            .child(
                DitherMeter::new(theme)
                    .segments(6)
                    .value(Some((ctx.percent / 100.0).clamp(0.0, 1.0))),
            )
            .when(!compact, |d| d.child(format_window(ctx.window_tokens)))
            .into_any_element(),
    )
}

fn chevron(theme: &Theme) -> AnyElement {
    icon(Icon::ChevronDown, 14.0, theme.colors.muted).into_any_element()
}

/// The glyph, label and hint of an ambient `@` entry (`ctx:*` / `git:*`), or `None` for a file.
fn ambient_mention_row(
    item: &str,
    log: Option<&[git_svc::Commit]>,
    theme: &Theme,
) -> Option<(AnyElement, SharedString, Option<SharedString>)> {
    let c = theme.colors;
    let mk = |kind: Icon, label: String, hint: Option<String>| {
        (
            icon(kind, 16.0, c.muted).into_any_element(),
            SharedString::from(label),
            hint.map(SharedString::from),
        )
    };
    match item {
        "ctx:git" => Some(mk(
            Icon::GitBranch,
            "Cambios sin commit (diff)".to_string(),
            Some("git".to_string()),
        )),
        "ctx:terminal" => Some(mk(
            Icon::Terminal,
            "Salida del último comando".to_string(),
            Some("terminal".to_string()),
        )),
        "ctx:error" => Some(mk(
            Icon::Alert,
            "Último error".to_string(),
            Some("error".to_string()),
        )),
        "ctx:web" => Some(mk(
            Icon::ArrowUpRight,
            "Página web".to_string(),
            Some("web:<url>".to_string()),
        )),
        "git:diff" => Some(mk(
            Icon::GitBranch,
            "Cambios sin commit (diff)".to_string(),
            None,
        )),
        "git:last" => Some(mk(Icon::GitBranch, "Último commit".to_string(), None)),
        _ => {
            let rest = item.strip_prefix("git:")?;
            let commit =
                log.and_then(|l| l.iter().find(|c| c.short_hash == rest || c.hash == rest));
            let label = match commit {
                Some(cmt) => format!("{} · {}", cmt.short_hash, cmt.subject),
                None => rest.to_string(),
            };
            Some(mk(Icon::GitBranch, label, Some(format!("commit {rest}"))))
        }
    }
}

impl Composer {
    /// The hint that applies now (paste, attachments, new task), unless the user closed it.
    fn refresh_advice(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let sizes: Vec<(u64, bool)> = self
            .attachments
            .iter()
            .map(|p| {
                let bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                (bytes, is_image_path(p))
            })
            .collect();
        let hyg = &self.state.hygiene;
        let new_task = budget::looks_like_new_task(
            hyg.turns,
            self.state.context.map(|c| c.percent),
            &text,
            hyg.last_user.as_deref(),
        );
        let next = [
            budget::paste_advice(&text),
            budget::attachments_advice(&sizes),
            new_task.then_some(Advice::NewThread),
        ]
        .into_iter()
        .flatten()
        .find(|a| self.advice_closed & advice_bit(*a) == 0);
        if next != self.advice {
            self.advice = next;
            self.advice_why_open = false;
            cx.notify();
        }
    }

    fn close_advice(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = self.advice {
            self.advice_closed |= advice_bit(a);
        }
        self.refresh_advice(cx);
    }

    /// The action of the hint: copy the message (new task), keep the tail of a paste, or drop the
    /// attachments that weigh the most.
    pub(crate) fn run_advice(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.advice else {
            return;
        };
        match a {
            Advice::NewThread => {
                // The draft moves to a new thread of the same agent, model and project (not sent).
                let prefill = crate::hub::DraftPrefill {
                    project: self.state.project_root.clone(),
                    agent: self.state.agent.clone(),
                    model: self.state.model.clone(),
                    text: self.text(cx),
                    attachments: self.attachments.clone(),
                };
                self.attachments.clear();
                self.dronte_chips.clear();
                self.set_text("", cx);
                let hub = self.hub.clone();
                hub.update(cx, |h, cx| {
                    h.emit_event(ChatEvent::NewThreadFromDraft(prefill), cx)
                });
            }
            Advice::LargePaste { .. } => {
                let text = self.text(cx);
                let trimmed = budget::trim_terminal_output(&text).text;
                self.set_text(&trimmed, cx);
            }
            Advice::LargeAttachments { .. } => {
                self.attachments.retain(|p| {
                    let bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                    let img = is_image_path(p);
                    budget::estimate_file_tokens(bytes, img) < budget::ATTACH_ADVICE_TOKENS / 2
                        && !(img && bytes >= budget::IMAGE_ADVICE_BYTES)
                });
                self.dronte_chips
                    .retain(|p, _| self.attachments.contains(p));
            }
        }
        self.advice_closed |= advice_bit(a);
        self.refresh_advice(cx);
    }

    /// The hint above the field: one line, the action, "Por qué" and a close button.
    fn advice_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let a = self.advice?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (text, action) = match a {
            Advice::NewThread => (
                "¿Empezar un hilo nuevo? El hilo es largo y el mensaje parece otra tarea."
                    .to_string(),
                "Nuevo hilo con este mensaje",
            ),
            Advice::LargePaste { lines, tokens } => (
                format!(
                    "Pegado largo: {lines} líneas (≈{} tokens).",
                    budget::format_k(tokens)
                ),
                "Recortar",
            ),
            Advice::LargeAttachments { tokens, .. } => (
                format!(
                    "Adjuntos pesados: ≈{} tokens de contexto.",
                    budget::format_k(tokens)
                ),
                "Quitar pesados",
            ),
        };
        let why_open = self.advice_why_open;
        let row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(text)),
            )
            .child(
                Pill::compact("advice-act", &t)
                    .label(action)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.run_advice(cx))),
            )
            .children((a == Advice::NewThread).then(|| {
                // secondary: the text to the clipboard instead of moving it
                Pill::compact("advice-copy", &t)
                    .label("Copiar")
                    .tooltip("Copia el mensaje; el campo no cambia")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let text = this.text(cx);
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    }))
            }))
            .child(
                Pill::compact("advice-why", &t)
                    .label("Por qué")
                    .active(why_open)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.advice_why_open = !this.advice_why_open;
                        cx.notify();
                    })),
            )
            .child(
                IconButton::new("advice-x", &t, Icon::Close)
                    .size(18.0)
                    .icon_size(10.0)
                    .tooltip("Cerrar")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_advice(cx))),
            );
        let mut col = div().w_full().flex().flex_col().gap(px(4.0)).child(row);
        if why_open {
            col = col.child(
                div()
                    .w_full()
                    .font_family(ty.ui_family)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(budget::advice_why(a))),
            );
        }
        Some(col.into_any_element())
    }

    /// A one-line hint above the field: an ambient mention (`@git`, `@web`, …) was sent without
    /// expanding because it could not be read. Dismissable.
    fn notice_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.notice.clone()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        Some(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .font_family(ty.ui_family)
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(icon(Icon::Alert, 14.0, c.warning))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(text),
                )
                .child(
                    IconButton::new("cmp-notice-x", &t, Icon::Close)
                        .size(18.0)
                        .icon_size(10.0)
                        .tooltip("Cerrar")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.notice = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// The warning above the field when the message matched the secret scanner: one line, the
    /// rule, "Enviar igualmente" and "Ocultar" (`docs/ECOSISTEMA.md` 5.13).
    fn secret_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.secret_prompt.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut names: Vec<&str> = p.findings.iter().map(|f| f.name).collect();
        names.sort_unstable();
        names.dedup();
        let text = if names.len() == 1 {
            format!("Parece un secreto ({}). ¿Enviar igualmente?", names[0])
        } else {
            format!(
                "Parecen {} secretos ({}…). ¿Enviar igualmente?",
                p.findings.len(),
                names.first().copied().unwrap_or("varios")
            )
        };
        Some(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .font_family(ty.ui_family)
                .text_size(px(ty.ui_size_sm))
                .text_color(c.error)
                .child(icon(Icon::Alert, 14.0, c.error))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(SharedString::from(text)),
                )
                .child(
                    Pill::compact("secret-anyway", &t)
                        .label("Enviar igualmente")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.send_anyway(cx);
                        })),
                )
                .child(
                    Pill::compact("secret-hide", &t)
                        .label("Ocultar")
                        .tooltip("Cierra el aviso; el mensaje sigue en el campo")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.dismiss_secret(cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// The compaction action next to the context meter: "Compactar ahora" when the user must do
    /// it, or a small "· compactado" after one. Nothing else: the meter already shows the percent,
    /// and its tooltip explains the threshold ([`Self::compact_note`]).
    fn compact_chip(&self) -> Option<AnyElement> {
        let chip = self.state.hygiene.chip?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        if chip.compacted {
            return Some(
                div()
                    .id("cmp-compacted")
                    .flex_none()
                    .px(px(2.0))
                    .font_family(ty.ui_family)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .whitespace_nowrap()
                    .child("· compactado")
                    .into_any_element(),
            );
        }
        let (true, Some(id)) = (chip.can_compact, self.state.hygiene.thread) else {
            return None;
        };
        let hub = self.hub.clone();
        Some(
            Pill::compact("cmp-now", &t)
                .label("Compactar ahora")
                .tooltip("Pide al agente que compacte el contexto de este hilo")
                .on_click(move |_, _, cx| {
                    hub.update(cx, |h, _| {
                        let _ = h.compact_thread(id);
                    });
                })
                .into_any_element(),
        )
    }

    /// The tooltip line about the compaction of this thread's agent (`None` for a draft).
    fn compact_note(&self) -> Option<String> {
        let ci = self.state.hygiene.compact?;
        Some(if !ci.native {
            "Este agente no compacta desde Selachi: abre un hilo nuevo al llenarse.".to_string()
        } else if ci.enabled && ci.thread_on {
            format!(
                "Compactación automática al {} % (Ajustes › Agentes).",
                ci.at_percent
            )
        } else {
            format!(
                "Compactación manual: el botón aparece al {} %.",
                ci.at_percent
            )
        })
    }

    fn plan_bar(&self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (done, total) = plan.progress();
        let current = plan
            .items
            .iter()
            .find(|i| i.state == TaskState::InProgress)
            .or_else(|| plan.items.iter().find(|i| i.state != TaskState::Done))
            .map(|i| i.text.clone());
        let open = self.plan_open;
        let header = div()
            .id("cmp-plan-toggle")
            .h(px(34.0))
            .px(px(14.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .cursor_pointer()
            .text_size(px(ty.ui_size_md))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.plan_open = !this.plan_open;
                cx.notify();
            }))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.text)
                    .child(format!("{done}/{total}")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(c.muted)
                    .child(SharedString::from(match (&current, done == total) {
                        (_, true) => "Plan completado".to_string(),
                        (Some(cur), _) if !open => cur.clone(),
                        _ => "Plan".to_string(),
                    })),
            )
            .child(icon(
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                14.0,
                c.muted,
            ));
        let items = open.then(|| {
            div()
                .px(px(14.0))
                .pb(px(10.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(plan.items.iter().enumerate().map(|(i, item)| {
                    let glyph: AnyElement = match item.state {
                        TaskState::Done => {
                            icon(Icon::Check, 16.0, t.colors.success).into_any_element()
                        }
                        TaskState::InProgress => Spinner::new(c.accent).into_any_element(),
                        TaskState::Pending => div()
                            .size(px(16.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().size(px(8.0)).rounded_full().bg(c.surface_4))
                            .into_any_element(),
                    };
                    div()
                        .id(("plan-item", i))
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .text_size(px(ty.ui_size_md))
                        .text_color(if item.state == TaskState::Done {
                            c.muted
                        } else {
                            c.text
                        })
                        .child(glyph)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(SharedString::from(item.text.clone())),
                        )
                }))
        });
        div()
            .w_full()
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .flex()
            .flex_col()
            .child(header)
            .children(items)
            .into_any_element()
    }

    fn mention_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.mention.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        if m.items.is_empty() {
            let skills = m.query.query.to_ascii_lowercase().starts_with("skill:");
            let loading = !skills
                && m.loading_dronte
                && self
                    .state
                    .project_root
                    .as_ref()
                    .is_some_and(|r| self.hub.read(cx).files_for(r).is_none());
            let empty = if skills {
                "Sin skills que coincidan"
            } else if m.loading_dronte {
                "Buscando en Dronte…"
            } else {
                "Sin coincidencias"
            };
            return Some(
                div()
                    .absolute()
                    .bottom(relative(1.0))
                    .left(px(0.0))
                    .mb(px(8.0))
                    .w(px(420.0))
                    .max_w_full()
                    .p(px(6.0))
                    .rounded(px(Radius::SM))
                    .bg(c.surface_2)
                    .border_1()
                    .border_color(c.outline_soft)
                    .occlude()
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_color(c.muted)
                            .child(if loading {
                                "Buscando archivos…"
                            } else {
                                empty
                            }),
                    )
                    .into_any_element(),
            );
        }
        let mut rows: Vec<AnyElement> = Vec::with_capacity(m.items.len() + 1);
        let mut selected_child = None;
        let index = crate::slash::index_for(self.state.project_root.as_deref());
        let dronte_start = m.dronte_start;
        for (i, item) in m.items.iter().enumerate() {
            if Some(i) == dronte_start {
                rows.push(
                    div()
                        .debug_selector(|| "mention-dronte-header".to_string())
                        .px(px(10.0))
                        .pt(px(6.0))
                        .pb(px(2.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(Icon::Grid, 12.0, c.muted))
                        .child(
                            div()
                                .text_size(px(t.typography.ui_size_xs))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c.muted)
                                .child("Dronte"),
                        )
                        .into_any_element(),
                );
            }
            let dronte_candidate = dronte_start
                .filter(|start| i >= *start)
                .and_then(|start| m.dronte.get(i - start));
            let row_debug = match dronte_candidate {
                Some(candidate) => format!("mention-dronte-{}", candidate.label),
                None => format!("mention-{item}"),
            };
            let (lead, label, hint) = if let Some(candidate) = dronte_candidate {
                (
                    icon(Icon::Grid, 16.0, c.accent).into_any_element(),
                    SharedString::from(candidate.label.clone()),
                    candidate
                        .detail
                        .clone()
                        .filter(|d| !d.trim().is_empty())
                        .map(SharedString::from),
                )
            } else if let Some(name) = item.strip_prefix("skill:") {
                let entry = index.get(name);
                (
                    icon(Icon::Sparkle, 16.0, c.accent).into_any_element(),
                    SharedString::from(name.to_string()),
                    entry
                        .map(|e| e.description.clone())
                        .filter(|d| !d.trim().is_empty())
                        .map(SharedString::from),
                )
            } else if let Some(row) =
                ambient_mention_row(item, self.git_log.as_ref().map(|l| l.as_slice()), &t)
            {
                row
            } else {
                let name = file_name(item).to_string();
                let dir = item
                    .strip_suffix(name.as_str())
                    .unwrap_or("")
                    .trim_end_matches('/')
                    .to_string();
                (
                    crate::widgets::file_glyph(&name, c.muted),
                    SharedString::from(name),
                    (!dir.is_empty()).then(|| SharedString::from(dir)),
                )
            };
            if i == m.selected {
                selected_child = Some(rows.len());
            }
            rows.push(
                menu_row(
                    SharedString::from(format!("mention-row-{i}")),
                    &t,
                    Some(lead),
                    label,
                    hint,
                    i == m.selected,
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.accept_mention(Some(i), cx);
                    }),
                )
                .debug_selector(move || row_debug)
                .block_mouse_except_scroll()
                .into_any_element(),
            );
        }
        if std::mem::take(&mut self.mention_reveal)
            && let Some(ix) = selected_child
        {
            self.mention_scroll.scroll_to_item(ix);
        }
        Some(
            div()
                .absolute()
                .bottom(relative(1.0))
                .left(px(0.0))
                .mb(px(8.0))
                .w(px(420.0))
                .max_w_full()
                .p(px(6.0))
                .rounded(px(Radius::SM))
                .bg(c.surface_2)
                .border_1()
                .border_color(c.outline_soft)
                .occlude()
                .child(
                    ScrollArea::new("cmp-mention-scroll", &t)
                        .w_full()
                        .max_h(px(MENTION_MAX_H))
                        .track_scroll(self.mention_scroll.clone())
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn permission_popover(&self, pill_open: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let mode = self.state.permission;
        let this = cx.entity();
        let mut pill = Pill::new("cmp-perm", &t)
            .label(permission_label(mode))
            .child(chevron(&t))
            .tooltip(if self.state.can_edit_permission {
                permission_hint(mode).to_string()
            } else {
                "No se puede cambiar mientras el agente trabaja".to_string()
            });
        if is_dangerous(mode) {
            pill = pill.icon(Icon::Alert);
        }
        if self.state.can_edit_permission {
            pill =
                pill.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toggle_popup(Popup::Permission, cx)
                }));
        }
        Popover::new("cmp-perm-pop", &t)
            .open(pill_open && self.state.can_edit_permission)
            .placement(Placement::TopEnd)
            .width(300.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
            .trigger(pill)
            .children(PERMISSION_ORDER.iter().map(|m| {
                let m = *m;
                let lead = icon(
                    if is_dangerous(m) {
                        Icon::Alert
                    } else {
                        Icon::Check
                    },
                    16.0,
                    if is_dangerous(m) {
                        t.colors.warning
                    } else {
                        c.muted
                    },
                );
                menu_row(
                    ("perm", m as usize),
                    &t,
                    Some(lead.into_any_element()),
                    permission_label(m),
                    Some(permission_hint(m).into()),
                    m == mode,
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.popup = None;
                        if this.state.permission != m {
                            cx.emit(ComposerEvent::SetPermission(m));
                        }
                        cx.notify();
                    }),
                )
                .into_any_element()
            }))
            .into_any_element()
    }

    /// The rows of the model picker in the order they are shown and walked with the arrows. `None`
    /// is the agent's default row (shown while nothing is typed).
    fn model_choices(&self, cx: &App) -> Vec<Option<String>> {
        let hub = self.hub.read(cx);
        let catalog = hub.models_of(&self.state.agent);
        let query = self.model_search.read(cx).text().to_string();
        let groups = picker_groups(
            hub.models_of(&self.state.agent),
            &hub.model_prefs(&self.state.agent),
            &query,
        );
        let mut out = Vec::new();
        if query.trim().is_empty() {
            out.push(None);
            if let Some(cur) = self
                .state
                .model
                .as_deref()
                .filter(|cur| !catalog.iter().any(|m| m.id == *cur))
            {
                out.push(Some(cur.to_string()));
            }
        }
        out.extend(
            groups
                .iter()
                .flat_map(|g| g.rows.iter().map(|r| Some(r.id.clone()))),
        );
        out
    }

    /// Rows of the picker's scroll area (headers and rows, in order), and the child index of the
    /// highlighted row.
    fn model_list(&self, cx: &mut Context<Self>) -> (Vec<AnyElement>, Option<usize>) {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (catalog, prefs, status) = {
            let hub = self.hub.read(cx);
            (
                hub.models_of(&self.state.agent).to_vec(),
                hub.model_prefs(&self.state.agent),
                hub.models_status(&self.state.agent),
            )
        };
        let catalog_len = catalog.len();
        let query = self.model_search.read(cx).text().to_string();
        let groups = picker_groups(&catalog, &prefs, &query);
        let choices = self.model_choices(cx);
        let cursor = self.model_cursor.min(choices.len().saturating_sub(1));
        let current = self.state.model.clone();
        let mut items: Vec<AnyElement> = Vec::new();
        let mut cursor_child = None;
        let mut flat = 0usize;
        let header = |text: String| {
            div()
                .flex_none()
                .px(px(10.0))
                .pt(px(8.0))
                .pb(px(2.0))
                .font_family(ty.ui_family)
                .text_size(px(ty.ui_size_sm))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(c.muted)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(text)
                .into_any_element()
        };
        if query.trim().is_empty() {
            let (title, subtitle) = match prefs.default_model() {
                Some(d) => (
                    "Predeterminado del agente".to_string(),
                    format!("{} · elegido por ti", model_name(d)),
                ),
                None => (
                    "Predeterminado del agente".to_string(),
                    "El que usa el propio agente".to_string(),
                ),
            };
            if cursor == flat {
                cursor_child = Some(items.len());
            }
            items.push(self.model_row(
                ("mdl-default", 0),
                RowView {
                    id: None,
                    title: title.into(),
                    subtitle: Some(subtitle.into()),
                    tip: prefs.default.clone().into(),
                    selected: current.as_deref() == prefs.default_model(),
                    cursor: cursor == flat,
                    pin: None,
                },
                cx,
            ));
            flat += 1;
            if let Some(cur) = current
                .as_deref()
                .filter(|cur| catalog_len > 0 && !catalog.iter().any(|m| m.id == *cur))
            {
                if cursor == flat {
                    cursor_child = Some(items.len());
                }
                items.push(self.model_row(
                    ("mdl-current", 0),
                    RowView {
                        id: Some(cur.to_string()),
                        title: model_name(cur).to_string().into(),
                        subtitle: Some("No está en la lista del agente".into()),
                        tip: cur.to_string().into(),
                        selected: true,
                        cursor: cursor == flat,
                        pin: None,
                    },
                    cx,
                ));
                flat += 1;
            }
        }
        for g in &groups {
            items.push(header(g.header.clone()));
            for r in &g.rows {
                if cursor == flat {
                    cursor_child = Some(items.len());
                }
                let mut sub: Vec<String> = Vec::new();
                if r.default {
                    sub.push("predeterminado".into());
                }
                if let Some(s) = &r.subtitle {
                    sub.push(s.clone());
                }
                let ix = items.len();
                items.push(self.model_row(
                    ("mdl-row", ix),
                    RowView {
                        id: Some(r.id.clone()),
                        title: r.title.clone().into(),
                        subtitle: (!sub.is_empty()).then(|| sub.join(" · ").into()),
                        tip: r.id.clone().into(),
                        selected: current.as_deref() == Some(r.id.as_str()),
                        cursor: cursor == flat,
                        pin: Some(r.pinned),
                    },
                    cx,
                ));
                flat += 1;
            }
        }
        if items.is_empty() {
            let msg = if !query.trim().is_empty() {
                format!("Ningún modelo coincide con «{}»", query.trim())
            } else if status.busy {
                "Pidiendo la lista de modelos al agente…".to_string()
            } else if let Some(e) = &status.error {
                format!("No se pudo listar: {e}")
            } else {
                "El agente no ha listado modelos todavía".to_string()
            };
            items.push(
                div()
                    .px(px(10.0))
                    .py(px(10.0))
                    .font_family(ty.ui_family)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(msg)
                    .into_any_element(),
            );
        }
        (items, cursor_child)
    }

    /// One row of the picker: the name (ellipsis, the full id as tooltip), what adds to it, a check
    /// when it is the current model, and the star that pins it (`pin`: `Some(pinned)`).
    fn model_row(
        &self,
        key: (&'static str, usize),
        row: RowView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let ix = key.1;
        let id = row.id.clone();
        let select_id = id.clone();
        let mark = id.as_deref().map(ui_kit::AgentMark::from_model);
        let text = div()
            .id((key.0, ix + 1_000_000))
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.choose_model(select_id.clone(), cx)
            }))
            .child(
                div()
                    .id((key.0, ix + 2_000_000))
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(c.text)
                    .tooltip(Tooltip::text(&t, row.tip.clone()))
                    .child(row.title.clone()),
            )
            .when_some(row.subtitle.clone(), |d, s| {
                d.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(s),
                )
            });
        let star = row.pin.map(|pinned| {
            let pid = id.clone();
            let tip = if pinned {
                "Quitar de fijados"
            } else {
                "Fijar arriba"
            };
            div()
                .id((key.0, ix + 3_000_000))
                .size(px(26.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(Radius::PILL))
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_4))
                .tooltip(Tooltip::text(&t, tip))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(pid) = pid.clone() {
                        this.toggle_pin(pid, cx)
                    }
                }))
                .child(icon(
                    Icon::Star,
                    14.0,
                    if pinned { c.warning } else { c.muted },
                ))
        });
        let check = row
            .selected
            .then(|| icon(Icon::Check, 14.0, c.accent).into_any_element());
        div()
            .id(key.0)
            .flex_none()
            .w_full()
            .min_h(px(34.0))
            .px(px(8.0))
            .py(px(4.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(Radius::PILL))
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_md))
            .when(row.cursor, |d| d.bg(c.surface_3))
            .when(!row.cursor, |d| d.hover(move |s| s.bg(c.surface_2)))
            .when_some(mark, |d, m| d.child(ui_kit::agent_icon(m, 16.0, c.muted)))
            .child(text)
            .children(check)
            .children(star)
            .into_any_element()
    }

    fn model_popover(&mut self, open: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let this = cx.entity();
        let agent = self.state.agent.clone();
        let prefs = self.hub.read(cx).model_prefs(&agent);
        let status = self.hub.read(cx).models_status(&agent);
        let effective = self
            .state
            .model
            .clone()
            .or_else(|| prefs.default_model().map(str::to_string));
        let pill = Pill::new("cmp-model", &t)
            .label(model_label(effective.as_deref()))
            .child(chevron(&t))
            .tooltip("Modelo")
            .on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_popup(Popup::Model, cx)),
            );
        let (items, cursor_child) = self.model_list(cx);
        if let (true, Some(ix)) = (std::mem::take(&mut self.model_scroll_pending), cursor_child) {
            self.model_scroll.scroll_to_item(ix);
        }
        let cursor_choice = self
            .model_choices(cx)
            .get(self.model_cursor)
            .cloned()
            .flatten();
        let search = div()
            .mx(px(4.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(Radius::PILL))
            .bg(c.surface_3)
            .child(self.model_search.clone());
        let list = ScrollArea::new("mdl-scroll", &t)
            .w_full()
            .max_h(px(340.0))
            .track_scroll(self.model_scroll.clone())
            .children(items);
        let other = div()
            .mx(px(4.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(Radius::PILL))
            .bg(c.surface_3)
            .child(self.model_field.clone());
        let status_text = if status.busy {
            "Actualizando la lista…".to_string()
        } else if let Some(e) = &status.error {
            format!("No se pudo actualizar: {e}")
        } else if status.fetched_ms > 0 {
            ago_label(agents_driver::catalog::now_ms().saturating_sub(status.fetched_ms))
        } else {
            String::new()
        };
        let set_default = cursor_choice;
        let footer = div()
            .mx(px(4.0))
            .mt(px(4.0))
            .px(px(6.0))
            .py(px(4.0))
            .border_t_1()
            .border_color(c.outline_soft)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(ty.ui_family)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(status_text),
            )
            .child(
                GhostButton::new("mdl-default-here", &t, "Hacer predeterminado")
                    .tooltip("Usar como predeterminado de este agente")
                    .disabled(set_default.is_none())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(id) = set_default.clone() {
                            this.set_default_model(id, cx)
                        }
                    })),
            )
            .child(
                GhostButton::new("mdl-refresh", &t, "Actualizar")
                    .tooltip("Vuelve a pedir la lista al agente")
                    .disabled(status.busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let agent = this.state.agent.clone();
                        let root = this.state.project_root.clone();
                        this.hub
                            .update(cx, |h, cx| h.refresh_models(&agent, root, cx));
                        cx.notify();
                    })),
            );
        Popover::new("cmp-model-pop", &t)
            .open(open)
            .placement(Placement::TopEnd)
            .width(340.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
            .trigger(pill)
            .children([
                search.into_any_element(),
                list.into_any_element(),
                other.into_any_element(),
                footer.into_any_element(),
            ])
            .into_any_element()
    }

    /// Moves the highlight of the model picker, wrapping around.
    fn move_model_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let n = self.model_choices(cx).len();
        if n == 0 {
            return;
        }
        self.model_cursor = if down {
            (self.model_cursor + 1) % n
        } else {
            (self.model_cursor + n - 1) % n
        };
        self.model_scroll_pending = true;
        cx.notify();
    }

    /// Uses `choice` (`None` = the agent's default) for this composer and closes the picker. A model
    /// picked here moves to the top of the recents.
    fn choose_model(&mut self, choice: Option<String>, cx: &mut Context<Self>) {
        self.popup = None;
        match choice {
            None => {
                let default = self
                    .hub
                    .read(cx)
                    .model_prefs(&self.state.agent)
                    .default_model()
                    .map(str::to_string);
                cx.emit(ComposerEvent::SetModel(default));
            }
            Some(id) => {
                let agent = self.state.agent.clone();
                let used = id.clone();
                self.hub.update(cx, |h, cx| {
                    h.update_model_prefs(&agent, |p| p.note_used(&used), cx)
                });
                cx.emit(ComposerEvent::SetModel(Some(id)));
            }
        }
        cx.notify();
    }

    /// Stars or un-stars `id` for this agent.
    fn toggle_pin(&mut self, id: String, cx: &mut Context<Self>) {
        let agent = self.state.agent.clone();
        self.hub.update(cx, |h, cx| {
            h.update_model_prefs(&agent, |p| p.toggle_pin(&id), cx)
        });
        cx.notify();
    }

    /// Makes `id` the agent's default (new chats start with it) and uses it in this composer.
    fn set_default_model(&mut self, id: String, cx: &mut Context<Self>) {
        let agent = self.state.agent.clone();
        let (chosen, used) = (id.clone(), id.clone());
        self.hub.update(cx, |h, cx| {
            h.update_model_prefs(
                &agent,
                |p| {
                    p.default = chosen;
                    p.note_used(&used);
                },
                cx,
            )
        });
        self.popup = None;
        cx.emit(ComposerEvent::SetModel(Some(id)));
        cx.notify();
    }

    /// Tests: the rows of the model picker in walking order (`None` = the default row).
    #[cfg(test)]
    pub(crate) fn picker_choices(&self, cx: &App) -> Vec<Option<String>> {
        self.model_choices(cx)
    }

    /// Tests: the highlighted row of the model picker.
    #[cfg(test)]
    pub(crate) fn picker_cursor(&self) -> usize {
        self.model_cursor
    }

    /// Tests: is the model picker open?
    #[cfg(test)]
    pub(crate) fn picker_open(&self) -> bool {
        matches!(self.popup, Some(Popup::Model))
    }

    /// Tests: the picker's search field takes the keys, as it does when the picker opens.
    #[cfg(test)]
    pub(crate) fn focus_picker_search(&self, window: &mut Window, cx: &App) {
        self.model_search.read(cx).focus(window);
    }

    /// Tests: stars or un-stars a model, as the star button does.
    #[cfg(test)]
    pub(crate) fn pin_model(&mut self, id: &str, cx: &mut Context<Self>) {
        self.toggle_pin(id.to_string(), cx);
    }

    /// Keys of the picker's search field: arrows move, Enter uses, Shift+Enter makes default, Esc
    /// closes; typing starts again at the top.
    fn on_model_search(&mut self, ev: TextFieldEvent, cx: &mut Context<Self>) {
        match ev {
            TextFieldEvent::Changed => {
                self.model_cursor = 0;
                self.model_scroll_pending = true;
                cx.notify();
            }
            TextFieldEvent::Nav(Nav::Down) => self.move_model_cursor(true, cx),
            TextFieldEvent::Nav(Nav::Up) => self.move_model_cursor(false, cx),
            TextFieldEvent::Submit => {
                let choice = self.model_choices(cx).get(self.model_cursor).cloned();
                if let Some(choice) = choice {
                    self.choose_model(choice, cx);
                }
            }
            TextFieldEvent::SubmitReverse => {
                let choice = self.model_choices(cx).get(self.model_cursor).cloned();
                if let Some(Some(id)) = choice {
                    self.set_default_model(id, cx);
                }
            }
            TextFieldEvent::Cancel => self.close_popup(cx),
            _ => {}
        }
    }

    /// The effort pill (Bajo .. Máx). `None` (hidden) for agents without the knob.
    fn effort_popover(&self, open: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = self.theme;
        let catalog = self.hub.read(cx).models_of(&self.state.agent).to_vec();
        let levels = efforts_for(&self.state.agent, self.state.model.as_deref(), &catalog);
        if levels.is_empty() {
            return None;
        }
        let this = cx.entity();
        let current = self.state.effort.clone();
        let pill = Pill::new("cmp-effort", &t)
            .label(
                current
                    .as_deref()
                    .map_or_else(|| "Esfuerzo".to_string(), effort_label),
            )
            .child(chevron(&t))
            .tooltip("Esfuerzo de razonamiento")
            .on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_popup(Popup::Effort, cx)),
            );
        let mut rows: Vec<AnyElement> = vec![
            menu_row(
                "effort-default",
                &t,
                None,
                "Predeterminado del agente",
                None,
                current.is_none(),
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.popup = None;
                    cx.emit(ComposerEvent::SetEffort(None));
                    cx.notify();
                }),
            )
            .into_any_element(),
        ];
        for (value, label) in levels {
            rows.push(
                menu_row(
                    SharedString::from(format!("effort-{value}")),
                    &t,
                    None,
                    label,
                    None,
                    current.as_deref() == Some(value),
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.popup = None;
                        cx.emit(ComposerEvent::SetEffort(Some(value.to_string())));
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }
        Some(
            Popover::new("cmp-effort-pop", &t)
                .open(open)
                .placement(Placement::TopEnd)
                .width(220.0)
                .padding(6.0)
                .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
                .trigger(pill)
                .children(rows)
                .into_any_element(),
        )
    }

    /// The Claude account pill: only for Claude chats when accounts are configured.
    fn account_popover(&self, open: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = self.theme;
        let accounts = self.hub.read(cx).claude_accounts().to_vec();
        if accounts.is_empty() || self.state.agent != AgentKind::ClaudeCode {
            return None;
        }
        let this = cx.entity();
        let current = self.state.account.clone();
        let label = accounts
            .iter()
            .find(|a| Some(&a.config_dir) == current.as_ref())
            .map_or("Predeterminada", |a| a.name.as_str());
        let pill = Pill::new("cmp-account", &t)
            .label(label.to_string())
            .child(chevron(&t))
            .tooltip("Cuenta de Claude de este chat")
            .on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_popup(Popup::Account, cx)),
            );
        let mut choices: Vec<(String, Option<String>)> = vec![("Predeterminada".into(), None)];
        choices.extend(accounts.into_iter().map(|a| (a.name, Some(a.config_dir))));
        let rows: Vec<AnyElement> = choices
            .into_iter()
            .enumerate()
            .map(|(i, (name, dir))| {
                let selected = dir == current;
                menu_row(
                    SharedString::from(format!("account-{i}")),
                    &t,
                    None,
                    name,
                    None,
                    selected,
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.popup = None;
                        if !selected {
                            cx.emit(ComposerEvent::SetAccount(dir.clone()));
                        }
                        cx.notify();
                    }),
                )
                .into_any_element()
            })
            .collect();
        Some(
            Popover::new("cmp-account-pop", &t)
                .open(open)
                .placement(Placement::TopEnd)
                .width(220.0)
                .padding(6.0)
                .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
                .trigger(pill)
                .children(rows)
                .into_any_element(),
        )
    }

    fn agent_popover(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let ty = self.theme.typography;
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let cur = self
            .state
            .agents
            .iter()
            .find(|a| a.kind == self.state.agent)
            .cloned()
            .unwrap_or_else(|| AgentOption::new(self.state.agent.clone()));
        let mut pill = Pill::new("cmp-agent", &t)
            .brand(cur.mark().path())
            .child(chevron(&t))
            .tooltip(format!("Agente: {}", cur.label))
            .on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_popup(Popup::Agent, cx)),
            );
        if !compact {
            pill = pill.label(cur.label);
        }
        let open = matches!(self.popup, Some(Popup::Agent) | Some(Popup::Handoff { .. }));
        let body: Vec<AnyElement> = match &self.popup {
            Some(Popup::Handoff { agent, preview }) => {
                let label = self
                    .state
                    .agents
                    .iter()
                    .find(|a| &a.kind == agent)
                    .map(|a| a.label.to_string())
                    .unwrap_or_else(|| chat_core::agent_label(agent));
                let text: AnyElement = match preview {
                    Preview::Loading => div()
                        .text_color(c.muted)
                        .child("Preparando el resumen…")
                        .into_any_element(),
                    Preview::Empty => div()
                        .text_color(c.muted)
                        .child("Todavía no hay conversación que traspasar.")
                        .into_any_element(),
                    Preview::Text(s) => ScrollArea::new("handoff-text", &t)
                        .max_h(px(220.0))
                        .p(px(10.0))
                        .rounded(px(Radius::PILL))
                        .bg(c.surface_3)
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(s.clone()))
                        .into_any_element(),
                };
                let target = agent.clone();
                let ready = !matches!(preview, Preview::Loading);
                vec![
                    div()
                        .px(px(6.0))
                        .pt(px(4.0))
                        .pb(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("Cambiar a {label}")),
                        )
                        .child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .child(
                                    "El nuevo agente recibirá este resumen como primer mensaje:",
                                ),
                        )
                        .child(text)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.0))
                                .child(Button::tonal("handoff-cancel", &t, "Cancelar").on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.close_popup(cx)),
                                ))
                                .child(
                                    Button::primary("handoff-ok", &t, "Cambiar")
                                        .disabled(!ready)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.confirm_switch(target.clone(), cx);
                                            },
                                        )),
                                ),
                        )
                        .into_any_element(),
                ]
            }
            _ => {
                let rows = self
                    .state
                    .agents
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        let kind = a.kind.clone();
                        let hint: Option<SharedString> = if !a.available {
                            Some("No instalado".into())
                        } else {
                            a.version.clone().map(Into::into)
                        };
                        menu_row(
                            ("agent", i),
                            &t,
                            Some(ui_kit::agent_icon(a.mark(), 16.0, c.muted).into_any_element()),
                            a.label.clone(),
                            hint,
                            a.kind == self.state.agent,
                            a.available,
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.pick_agent(kind.clone(), cx)
                            }),
                        )
                        .block_mouse_except_scroll()
                        .into_any_element()
                    })
                    .collect::<Vec<_>>();
                vec![
                    ScrollArea::new("cmp-agent-scroll", &t)
                        .w_full()
                        .max_h(px(320.0))
                        .children(rows)
                        .into_any_element(),
                ]
            }
        };
        Popover::new("cmp-agent-pop", &t)
            .open(open)
            .placement(Placement::TopEnd)
            .width(if matches!(self.popup, Some(Popup::Handoff { .. })) {
                380.0
            } else {
                240.0
            })
            .padding(6.0)
            .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
            .trigger(pill)
            .children(body)
            .into_any_element()
    }

    /// The agent, model, effort and permission this composer is using.
    fn start_config(&self) -> crate::options::ChatStart {
        crate::options::ChatStart {
            agent: self.state.agent.clone(),
            model: self.state.model.clone(),
            effort: self.state.effort.clone(),
            permission: self.state.permission,
        }
    }

    fn plus_popover(&self, open: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let btn = IconButton::new("cmp-plus", &t, Icon::Plus)
            .size(32.0)
            .emphasize_on_hover(true)
            .tooltip("Adjuntar o mencionar archivos")
            .on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_popup(Popup::Plus, cx)),
            );
        Popover::new("cmp-plus-pop", &t)
            .open(open)
            .placement(Placement::TopStart)
            .width(260.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
            .trigger(btn)
            .child(menu_row(
                "plus-attach",
                &t,
                Some(icon(Icon::Files, 16.0, c.muted).into_any_element()),
                "Adjuntar archivos…",
                Some("Se envían como rutas en el mensaje".into()),
                false,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| this.pick_files(cx)),
            ))
            .child(menu_row(
                "plus-mention",
                &t,
                Some(icon(Icon::Search, 16.0, c.muted).into_any_element()),
                "Mencionar archivo",
                Some("Escribe @ y elige del proyecto".into()),
                false,
                self.state.project_root.is_some(),
                cx.listener(|this, _: &ClickEvent, _, cx| this.insert_at_sign(cx)),
            ))
            .child(menu_row(
                "plus-default",
                &t,
                Some(icon(Icon::Pin, 16.0, c.muted).into_any_element()),
                "Usar como predeterminada",
                Some(
                    "Los chats nuevos empezarán con este agente, modelo, esfuerzo y permiso".into(),
                ),
                false,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    let start = this.start_config();
                    this.popup = None;
                    cx.emit(ComposerEvent::UseAsDefault(start));
                    cx.notify();
                }),
            ))
            .child(menu_row(
                "plus-save-template",
                &t,
                Some(icon(Icon::Note, 16.0, c.muted).into_any_element()),
                "Guardar como plantilla…",
                Some("Guarda el texto actual en .selachi/templates".into()),
                false,
                !self.field.read(cx).is_blank(),
                cx.listener(|this, _: &ClickEvent, _, cx| this.save_current_as_template(cx)),
            ))
            .child(menu_row(
                "plus-new-like",
                &t,
                Some(icon(Icon::Chat, 16.0, c.muted).into_any_element()),
                "Nuevo chat igual que este",
                Some("Mismo agente, modelo, esfuerzo y permiso".into()),
                false,
                self.state.hygiene.thread.is_some(),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.popup = None;
                    cx.emit(ComposerEvent::NewLike);
                    cx.notify();
                }),
            ))
            .into_any_element()
    }

    /// The "Programar envío" clock button and its popover (see [`WhenPicker`]).
    fn schedule_popover(&self, open: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let this = cx.entity();
        let btn = IconButton::new("cmp-schedule", &t, Icon::History)
            .size(32.0)
            .emphasize_on_hover(true)
            .tooltip("Programar envío")
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.toggle_schedule(window, cx)
            }));
        let popover = Popover::new("cmp-schedule-pop", &t)
            .open(open)
            .placement(Placement::TopStart)
            .width(WHEN_PICKER_W + 2.0 * SCHEDULE_PAD)
            .padding(SCHEDULE_PAD)
            .on_dismiss(move |_, cx| this.update(cx, |c, cx| c.close_popup(cx)))
            .trigger(btn);
        let Some((when, _)) = self.when.as_ref().filter(|_| open) else {
            return popover.into_any_element();
        };
        let ready = self.has_content(cx);
        let header = match (ready, self.attachments.len()) {
            (false, _) => "Escribe antes el mensaje que quieres programar".to_string(),
            (true, 0) => "Enviar este mensaje más tarde".to_string(),
            (true, 1) => "Enviar este mensaje más tarde, con su adjunto".to_string(),
            (true, n) => format!("Enviar este mensaje más tarde, con sus {n} adjuntos"),
        };
        popover
            .child(
                div()
                    .px(px(4.0))
                    .pb(px(8.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(header)),
            )
            .child(when.clone())
            .child(
                div().mt(px(10.0)).flex().flex_row().justify_end().child(
                    Button::primary("sched-ok", &t, "Programar")
                        .disabled(!ready)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.schedule_picked(cx)),
                        ),
                ),
            )
            .into_any_element()
    }

    fn round_button(&self, mode: ButtonMode, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let (bg, fg) = match mode {
            ButtonMode::Disabled => (c.surface_3, c.muted),
            _ => (c.text, c.bg),
        };
        let inner: AnyElement = match mode {
            ButtonMode::Stop => icon(Icon::Stop, 16.0, fg).into_any_element(),
            _ => icon(Icon::Send, 16.0, fg).into_any_element(),
        };
        let tip = match mode {
            ButtonMode::Stop => "Detener",
            ButtonMode::Queue => "Poner en cola · Ctrl+Enter envía ahora",
            ButtonMode::Send => "Enviar (Enter)",
            ButtonMode::Disabled => "Escribe un mensaje",
        };
        div()
            .id("cmp-send")
            .occlude()
            .size(px(34.0))
            .flex_none()
            .rounded_full()
            .bg(bg)
            .flex()
            .items_center()
            .justify_center()
            .when(mode != ButtonMode::Disabled, |d| {
                d.cursor_pointer().hover(|s| s.opacity(0.88))
            })
            .tooltip(Tooltip::text(&t, tip))
            .child(inner)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.press_round_button(cx)))
            .into_any_element()
    }

    /// The width minus the card's horizontal padding: the exact width the text area must wrap at.
    fn field_width(&self) -> Option<f32> {
        self.measured.width().map(|w| (w - 2.0 * 16.0).max(0.0))
    }

    /// Invisible child of the (relative) root: draws once more when the composer's own width is not
    /// the one this frame was laid out with. The wrap width of the text area comes from the width
    /// measured on the previous frame (`MeasuredWidth`), and the window only draws on demand: in a
    /// chat that does not fill the window (a right panel opens, the chat is docked, a split
    /// resizes) the last frame of the resize would keep wrapping at the old width. One request per
    /// new width, so it can never keep the window drawing at rest.
    fn redraw_if_resized(&self) -> impl IntoElement + use<> {
        let laid_out = self.laid_out_w.clone();
        let asked = Rc::new(Cell::new(-1.0_f32));
        gpui::canvas(
            move |bounds, window, cx| {
                let w = f32::from(bounds.size.width);
                if (w - laid_out.get()).abs() > 0.5 && (w - asked.get()).abs() > 0.5 {
                    asked.set(w);
                    window.defer(cx, |window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
    }

    /// Highlight shown while a file from the viewer's tree (`ui_viewer::DraggedPath`) is dragged
    /// over the composer. `drop_hint` forces it for screenshots; a real drag turns it on itself.
    fn internal_drop_overlay(&self) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let accent: gpui::Hsla = c.accent.into();
        let wash = gpui::Hsla { a: 0.10, ..accent };
        let clear = gpui::Hsla { a: 0.0, ..accent };
        let outline = move |mut s: gpui::StyleRefinement, color: gpui::Hsla, fill: gpui::Hsla| {
            let w: gpui::AbsoluteLength = px(1.5).into();
            s.border_widths.top = Some(w);
            s.border_widths.right = Some(w);
            s.border_widths.bottom = Some(w);
            s.border_widths.left = Some(w);
            s.border_color = Some(color);
            s.background = Some(fill.into());
            s
        };
        let label = div()
            .px(px(12.0))
            .py(px(5.0))
            .rounded(px(10.0))
            .bg(c.surface_3)
            .text_color(c.text)
            .font_family(t.typography.ui_family)
            .text_size(px(t.typography.ui_size_sm))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .child("Soltar para mencionar");
        // Top-right corner: it never covers the text being typed nor the send button.
        let slot = div()
            .size_full()
            .flex()
            .items_start()
            .justify_end()
            .p(px(10.0))
            .child(label);
        let slot = if self.drop_hint {
            slot
        } else {
            slot.opacity(0.0)
                .drag_over::<ui_viewer::DraggedPath>(|s, _, _, _| s.opacity(1.0))
                .drag_over::<crate::dronte::DraggedTable>(|s, _, _, _| s.opacity(1.0))
        };
        let mut zone = div()
            .id("cmp-drop-internal")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .rounded(px(Radius::LG))
            .child(slot);
        if self.drop_hint {
            let st = zone.style();
            *st = outline(st.clone(), accent, wash);
            zone
        } else {
            zone.drag_over::<ui_viewer::DraggedPath>(move |s, _, _, _| outline(s, accent, wash))
                .drag_over::<crate::dronte::DraggedTable>(move |s, _, _, _| {
                    outline(s, accent, wash)
                })
                .border_color(clear)
        }
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let compact = self.measured.narrow(window);
        if std::mem::take(&mut self.refocus_field) {
            self.field.read(cx).focus(window);
        }
        if std::mem::take(&mut self.model_focus_pending) {
            self.model_search.read(cx).focus(window);
        }
        let focus_skill = self
            .skill_form
            .as_mut()
            .is_some_and(|f| std::mem::take(&mut f.focus_pending));
        if focus_skill {
            self.skill_name.read(cx).focus(window);
        }
        let focus_catalog = self
            .catalog
            .as_mut()
            .is_some_and(|f| std::mem::take(&mut f.focus_pending));
        if focus_catalog {
            self.catalog_search.read(cx).focus(window);
        }
        let focus_template = self.template_form.as_mut().and_then(|f| {
            if std::mem::take(&mut f.focus_pending) {
                f.fields.first().map(|(_, field)| field.clone())
            } else {
                None
            }
        });
        if let Some(field) = focus_template {
            field.read(cx).focus(window);
        }
        let mode = self.button_mode(cx);
        let popup = self.popup.clone();
        self.sync_thumbs(window, cx);
        // The text area wraps at the width it is given; the measured width is the previous
        // frame's. Lay it out at this frame's measured width (the redraw probe fixes the first
        // frame after a resize) so the wrap always follows the real box, not the window nor a
        // stale layout pass (see motion-kit's AreaElement: it paints the last measure pass).
        let field_w = self.field_width();
        self.laid_out_w.set(self.measured.width().unwrap_or(0.0));

        let chips = (!self.attachments.is_empty()).then(|| {
            ScrollArea::new("cmp-attach-scroll", &t)
                .w_full()
                .max_h(px(120.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .pb(px(8.0))
                .children(self.attachments.iter().map(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| p.display().to_string());
                    let close =
                        IconButton::new(format!("attach-x-{}", p.display()), &t, Icon::Close)
                            .size(18.0)
                            .icon_size(10.0)
                            .tooltip("Quitar")
                            .on_click({
                                let path = p.clone();
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.attachments.retain(|a| a != &path);
                                    this.dronte_chips.remove(&path);
                                    this.pasted.remove(&path);
                                    cx.notify();
                                })
                            });
                    if let Some(&lines) = self.pasted.get(p) {
                        let path = p.clone();
                        div()
                            .id(SharedString::from(format!("attach-paste-{}", p.display())))
                            .debug_selector(|| "pasted-text-chip".to_string())
                            .flex_none()
                            .h(px(36.0))
                            .px(px(8.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .rounded(px(Radius::CONTROL))
                            .bg(c.surface_3)
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .cursor_pointer()
                            .tooltip(Tooltip::text(
                                &t,
                                "Texto pegado como adjunto · clic para editar en el campo",
                            ))
                            .child(icon(Icon::Note, 14.0, c.muted))
                            .child(SharedString::from(match self.external_names.get(p) {
                                Some(name) => format!("{name} · {}", pasted_lines(lines)),
                                None => pasted_text_label(lines),
                            }))
                            .child(close)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.expand_pasted(&path, cx)
                            }))
                            .block_mouse_except_scroll()
                            .into_any_element()
                    } else if is_image_path(p) {
                        let open = p.clone();
                        div()
                            .id(SharedString::from(format!("attach-{}", p.display())))
                            .flex_none()
                            .h(px(36.0))
                            .pl(px(4.0))
                            .pr(px(6.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(Radius::CONTROL))
                            .bg(c.surface_3)
                            .overflow_hidden()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .tooltip(Tooltip::text(
                                &t,
                                format!("{} · clic para verla", p.display()),
                            ))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let _ = this;
                                cx.emit(ComposerEvent::OpenImage(open.clone()));
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(28.0))
                                    .rounded(px(Radius::CHIP))
                                    .overflow_hidden()
                                    .bg(c.surface_2)
                                    .child(match self.thumbs.get(p) {
                                        Some(Thumb::Ready(i)) => img(i.clone())
                                            .size(px(28.0))
                                            .flex_none()
                                            .object_fit(ObjectFit::Cover)
                                            .into_any_element(),
                                        _ => div().size(px(28.0)).into_any_element(),
                                    }),
                            )
                            .child(
                                div()
                                    .max_w(px(180.0))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(SharedString::from(name)),
                            )
                            .child(close)
                            .block_mouse_except_scroll()
                            .into_any_element()
                    } else if let Some(label) = self.dronte_chips.get(p).cloned() {
                        // A Dronte result (or SQL note): database glyph + its own label, and a
                        // button to create a task with its SQL.
                        let task_path = p.clone();
                        let task = div()
                            .id(SharedString::from(format!("attach-task-{}", p.display())))
                            .debug_selector(|| "dronte-attach-task".to_string())
                            .flex_none()
                            .size(px(18.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(Radius::CONTROL))
                            .cursor_pointer()
                            .text_color(c.muted)
                            .hover(move |s| s.bg(c.surface_2).text_color(c.text))
                            .tooltip(Tooltip::text(&t, "Crear tarea con esta query"))
                            .child(icon(Icon::Task, 12.0, c.muted))
                            .on_click(cx.listener(move |_this, _: &ClickEvent, _, cx| {
                                cx.emit(ComposerEvent::CreateTaskFromAttachment(task_path.clone()));
                            }));
                        div()
                            .id(SharedString::from(format!("attach-{}", p.display())))
                            .debug_selector(|| "dronte-attach-chip".to_string())
                            .flex_none()
                            .h(px(24.0))
                            .px(px(8.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .rounded(px(Radius::CONTROL))
                            .bg(c.surface_3)
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.text)
                            .tooltip(Tooltip::text(&t, p.display().to_string()))
                            .child(icon(Icon::Grid, 14.0, c.muted))
                            .child(label)
                            .child(task)
                            .child(close)
                            .block_mouse_except_scroll()
                            .into_any_element()
                    } else {
                        file_chip(&t, &name, c.text)
                            .flex_none()
                            .id(SharedString::from(format!("attach-{}", p.display())))
                            .tooltip(Tooltip::text(&t, p.display().to_string()))
                            .child(close)
                            .block_mouse_except_scroll()
                            .into_any_element()
                    }
                }))
        });

        // Narrow composers (a chat docked in the sidebar) wrap the controls. A wrap needs a real
        // width: left to flex sizing it is measured at min-content and every control takes its own
        // line, leaving a tall empty composer. The width is the text field's, minus the plus button
        // (32 px) and the gap (8 px).
        let controls_w = compact.then(|| self.field_width()).flatten();
        let mut plus = Some(self.plus_popover(matches!(popup, Some(Popup::Plus)), cx));
        // Narrow: the plus button wraps with the other controls, which then get the whole width.
        let outer_plus = if controls_w.is_none() {
            plus.take()
        } else {
            None
        };
        let group_plus = plus.take();
        let controls = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .children(outer_plus)
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .when_some(controls_w, |d, w| d.flex_none().w(px(w)).flex_wrap())
                    .when(controls_w.is_none(), |d| d.flex_1())
                    .items_center()
                    .justify_end()
                    .gap(px(2.0))
                    .children(group_plus)
                    // The mic joins the pills only when there is room; in a narrow composer an
                    // extra control would push the wrap to another row (Esc stops the dictation).
                    .when(!compact, |d| {
                        d.child(voice::mic_button(self, self.voice_recording(), cx))
                    })
                    .children(context_meter(
                        &t,
                        self.state.context,
                        compact,
                        self.compact_note(),
                    ))
                    .children(self.compact_chip())
                    .children(self.rules_chip(matches!(popup, Some(Popup::Rules)), cx))
                    .child(self.info_popover(matches!(popup, Some(Popup::Info)), cx))
                    .child(self.permission_popover(matches!(popup, Some(Popup::Permission)), cx))
                    .children(self.account_popover(matches!(popup, Some(Popup::Account)), cx))
                    .child(self.model_popover(matches!(popup, Some(Popup::Model)), cx))
                    .children(self.effort_popover(matches!(popup, Some(Popup::Effort)), cx))
                    .child(self.agent_popover(compact, cx))
                    .when(self.state.can_schedule, |d| {
                        d.child(self.schedule_popover(matches!(popup, Some(Popup::Schedule)), cx))
                    })
                    .child(self.compare_entry(compact, cx))
                    .child(div().w(px(6.0)).h(px(1.0)))
                    .child(self.round_button(mode, cx)),
            );

        let card = div()
            .relative()
            .debug_selector(|| "composer-card".to_string())
            .w_full()
            .min_w(px(0.0))
            .rounded(px(Radius::LG))
            .bg(c.surface_1)
            .px(px(16.0))
            .pt(px(14.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(self.dronte_strip_el())
            .children(chips)
            .children(self.skill_chips(cx))
            .children(self.dronte_mention_chips(cx))
            .children(self.advice_bar(cx))
            .children(self.voice_bar(cx))
            .children(self.notice_bar(cx))
            .children(self.secret_bar(cx))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .when_some(field_w, |d, w| d.w(px(w)))
                    .capture_action(cx.listener(|this, _: &text_act::Paste, _, cx| {
                        // A pasted image (or a very long text) becomes an attachment; anything
                        // else falls through to the field.
                        if this.paste_images_from_clipboard(cx) || this.paste_text_as_attachment(cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .child(self.field.clone()),
            )
            .child(controls)
            .children(self.dronte_hover_card(cx))
            .children(self.mention_overlay(cx))
            .children(self.slash_overlay(cx))
            .on_drop::<ui_viewer::DraggedPath>(cx.listener(
                |this, drag: &ui_viewer::DraggedPath, _, cx| this.add_dragged_path(&drag.path, cx),
            ))
            .on_drop::<crate::dronte::DraggedTable>(cx.listener(
                |this, drag: &crate::dronte::DraggedTable, _, cx| {
                    this.add_dragged_table(&drag.name, cx)
                },
            ))
            .child({
                let this = cx.entity();
                ui_kit::DropZone::new("composer-drop", &t, "Soltar para adjuntar")
                    .radius(Radius::LG)
                    .on_drop(move |paths, _, cx| this.update(cx, |c, cx| c.add_dropped(paths, cx)))
            })
            .child(self.internal_drop_overlay());

        let path_line = (self.state.branch.is_some() || self.state.path.is_some()).then(|| {
            div()
                .w_full()
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .font_family(ty.ui_family)
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .when_some(self.state.branch.clone(), |d, b| {
                    d.child(icon(Icon::GitBranch, 14.0, c.muted))
                        .child(div().flex_none().child(SharedString::from(b)))
                })
                .when_some(self.state.path.clone(), |d, p| {
                    d.child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(SharedString::from(tail_path(&p, 3))),
                    )
                })
        });

        let plan = self
            .state
            .plan
            .clone()
            .filter(|p| !p.items.is_empty())
            .map(|p| self.plan_bar(&p, cx));
        let skill_dialog = self.skill_dialog(cx);
        let catalog_dialog = self.catalog_dialog(cx);
        let template_dialog = self.template_dialog(cx);
        let dronte_dialog = self.dronte_rows_dialog(cx);

        div()
            .relative()
            .debug_selector(|| "composer-root".to_string())
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .font_family(ty.ui_family)
            .child(self.measured.probe())
            .child(self.redraw_if_resized())
            .children(plan)
            .child(card)
            .children(path_line)
            .children(skill_dialog)
            .children(catalog_dialog)
            .children(template_dialog)
            .children(dronte_dialog)
    }
}

impl Composer {
    /// The modal that asks for a template's placeholders (a file placeholder suggests the project
    /// files through the same search the `@` picker uses). "Rellenar" only fills the composer.
    fn template_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.template_form.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let title = form.template.title.clone();
        let icon_kind = form.template.icon;

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .text_color(c.text)
            .font_family(ty.ui_family);
        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(icon(icon_kind, 16.0, c.accent))
                .child(
                    div()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(
                            "Rellena los campos: el texto se pone en el compositor y no se envía.",
                        )),
                ),
        );
        for (ix, (placeholder, field)) in form.fields.iter().enumerate() {
            let mut column = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(placeholder.label.clone())),
                )
                .child(field.clone());
            if placeholder.is_file {
                let query = field.read(cx).text().to_string();
                let matches = form
                    .files
                    .as_deref()
                    .map(|files| crate::mentions::filter_files(files, &query, 4))
                    .unwrap_or_default();
                for (n, path) in matches.into_iter().enumerate() {
                    let field = field.clone();
                    let label = path.clone();
                    column = column.child(menu_row(
                        SharedString::from(format!("tpl-file-{ix}-{n}")),
                        &t,
                        Some(icon(Icon::Files, 14.0, c.muted).into_any_element()),
                        label,
                        None,
                        false,
                        true,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.pick_template_file(&field, &path, cx)
                        }),
                    ));
                }
            }
            body = body.child(column);
        }
        if let Some(error) = &form.error {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(Radius::CONTROL))
                    .bg(c.surface_2)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.error)
                    .child(error.clone()),
            );
        }

        let footer = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                GhostButton::new("tpl-cancel", &t, "Cancelar")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_template(cx))),
            )
            .child(
                Button::primary("tpl-apply", &t, "Rellenar")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.apply_template(cx))),
            );

        Some(
            Dialog::new("template-dialog", &t)
                .open(true)
                .width(560.0)
                .title(title)
                .description("Plantilla")
                .on_close({
                    let entity = cx.entity();
                    move |_window, cx| {
                        entity.update(cx, |c, cx| c.close_template(cx));
                    }
                })
                .child(body)
                .footer(footer)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use chat_core::ChatStore;
    use gpui::{ClipboardItem, Image, TestAppContext};

    use super::*;
    use crate::fake::{FactoryHandle, FakeFactory};

    fn tiny_png() -> Vec<u8> {
        let mut buf = Vec::new();
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 170, 255, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    fn tiny_dib_2x2_bgr24() -> Vec<u8> {
        // 40-byte BITMAPINFOHEADER + 2 rows of 2 BGR pixels (6 bytes + 2 bytes row padding each).
        let mut dib = Vec::with_capacity(40 + 16);
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&2i32.to_le_bytes()); // biWidth
        dib.extend_from_slice(&2i32.to_le_bytes()); // biHeight (bottom-up)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
        dib.extend_from_slice(&16u32.to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
        // 2 rows: BGR = (255, 170, 0) -> RGB = (0, 170, 255), plus 2 padding bytes per row.
        for _ in 0..2 {
            dib.extend_from_slice(&[255, 170, 0, 255, 170, 0, 0, 0]);
        }
        dib
    }

    #[test]
    fn is_image_path_matches_image_extensions_case_insensitively() {
        for ok in [
            "a.png",
            "SHOT.PNG",
            "photo.jpg",
            "photo.JPEG",
            "anim.gif",
            "pic.webp",
            "raw.bmp",
            "scan.tif",
            "scan.TIFF",
        ] {
            assert!(is_image_path(Path::new(ok)), "expected image: {ok}");
        }
        for no in ["main.rs", "README.md", "notes.txt", "noext", ""] {
            assert!(!is_image_path(Path::new(no)), "expected non-image: {no}");
        }
    }

    #[test]
    fn dib_to_png_converts_valid_dib_and_rejects_truncated() {
        assert!(dib_to_png(&[]).is_none());
        assert!(dib_to_png(&[0u8; 20]).is_none());

        let dib = tiny_dib_2x2_bgr24();
        let png = dib_to_png(&dib).expect("valid 24-bit DIB should encode to PNG");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap()
            .to_rgb8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 170, 255]);
    }

    #[test]
    fn image_paths_from_drop_filters_to_existing_image_files() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("shot.png");
        let jpg = dir.path().join("pic.JPG");
        let rs = dir.path().join("lib.rs");
        let missing = dir.path().join("gone.png");
        let subdir = dir.path().join("folder.png");
        std::fs::write(&png, tiny_png()).unwrap();
        std::fs::write(&jpg, b"jpg").unwrap();
        std::fs::write(&rs, b"fn f() {}").unwrap();
        std::fs::create_dir(&subdir).unwrap();

        let kept = image_paths_from_drop(vec![png.clone(), rs, missing, subdir, jpg.clone()]);
        assert_eq!(kept, vec![png, jpg]);
    }

    fn setup_composer(
        cx: &mut TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<Composer>,
        &mut gpui::VisualTestContext,
        Rc<RefCell<Vec<ComposerEvent>>>,
    ) {
        cx.update(crate::init);
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::builder()
            .path(dir.path().join("chat.db"))
            .factory(Arc::new(FactoryHandle(FakeFactory::silent())))
            .open()
            .unwrap();
        let hub = cx.update(|cx| ChatHub::create(store, Theme::dark(), cx));
        let (c, vcx) = cx.add_window_view(move |_, cx| Composer::new(hub, Theme::dark(), cx));
        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let sub = vcx.update(|_, cx| {
            cx.subscribe(&c, move |_, ev: &ComposerEvent, _| {
                log.borrow_mut().push(ev.clone());
            })
        });
        std::mem::forget(sub);
        vcx.update(|window, cx| c.read(cx).focus(window, cx));
        (dir, c, vcx, events)
    }

    /// A window with the composer docked at the bottom, the way the chat lays it out: the `/` and
    /// `@` popovers grow upwards and must stay on screen for the wheel to reach them.
    struct BottomHost {
        composer: Entity<Composer>,
    }

    impl Render for BottomHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .justify_end()
                .child(self.composer.clone())
        }
    }

    fn setup_composer_at_bottom(
        cx: &mut TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<Composer>,
        &mut gpui::VisualTestContext,
    ) {
        cx.update(crate::init);
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::builder()
            .path(dir.path().join("chat.db"))
            .factory(Arc::new(FactoryHandle(FakeFactory::silent())))
            .open()
            .unwrap();
        let hub = cx.update(|cx| ChatHub::create(store, Theme::dark(), cx));
        let composer = cx.new(|cx| Composer::new(hub, Theme::dark(), cx));
        let inside = composer.clone();
        let (_host, vcx) = cx.add_window_view(move |_, _| BottomHost { composer: inside });
        vcx.update(|window, cx| composer.read(cx).focus(window, cx));
        (dir, composer, vcx)
    }

    fn many_commands(n: usize) -> Vec<SlashCommand> {
        (0..n)
            .map(|i| {
                SlashCommand::new(
                    format!("skill-{i:02}"),
                    "descripción de una skill de ejemplo",
                    CommandOrigin::Skill,
                )
            })
            .collect()
    }

    fn wheel_down(vcx: &mut gpui::VisualTestContext, handle: &ScrollHandle) {
        let bounds = handle.bounds();
        vcx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        vcx.simulate_event(gpui::ScrollWheelEvent {
            position: bounds.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-240.0))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn slash_palette_scrolls_with_the_wheel_when_it_has_many_rows(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    commands: many_commands(60),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("/", cx);
        });
        vcx.run_until_parked();
        let handle = c.read_with(vcx, |c, _| c.slash_scroll.clone());
        assert!(
            handle.max_offset().height > px(0.0),
            "sixty rows must overflow the palette's max height: {:?}",
            handle.max_offset()
        );
        let before = handle.offset().y;
        wheel_down(vcx, &handle);
        assert!(
            handle.offset().y != before,
            "the wheel must move the palette"
        );
    }

    #[gpui::test]
    fn mention_picker_scrolls_when_it_has_many_files(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| {
            c.mention = Some(Mention {
                query: MentionQuery {
                    range: 0..1,
                    query: String::new(),
                },
                items: (0..40).map(|i| format!("src/file-{i:02}.rs")).collect(),
                selected: 0,
                dronte_start: None,
                dronte: Vec::new(),
                loading_dronte: false,
            });
            cx.notify();
        });
        vcx.run_until_parked();
        let handle = c.read_with(vcx, |c, _| c.mention_scroll.clone());
        assert!(
            handle.max_offset().height > px(0.0),
            "forty rows must overflow the mention picker"
        );
        let before = handle.offset().y;
        wheel_down(vcx, &handle);
        assert!(handle.offset().y != before, "the wheel must move the list");
    }

    #[gpui::test]
    fn walking_the_slash_palette_down_reveals_the_last_row(cx: &mut TestAppContext) {
        use ui_kit::testing::press;

        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    commands: many_commands(60),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("/", cx);
        });
        vcx.run_until_parked();
        let count = c
            .read_with(vcx, |c, _| c.slash_state())
            .expect("palette open")
            .0
            .len();
        assert_eq!(count, 60);
        for _ in 0..count - 1 {
            press(vcx, "down");
            vcx.run_until_parked();
        }
        let (_, selected) = c.read_with(vcx, |c, _| c.slash_state()).unwrap();
        assert_eq!(selected, count - 1, "the highlight reaches the last row");

        let handle = c.read_with(vcx, |c, _| c.slash_scroll.clone());
        assert!(handle.offset().y < px(0.0), "the list scrolled down");
        // `bounds_for_item` holds the unscrolled layout bounds: apply the scroll offset before
        // checking that the last row (one header row, then the 60 command rows) sits in view.
        let row = handle
            .bounds_for_item(count)
            .expect("the last row was laid out");
        let view = handle.bounds();
        let top = row.top() + handle.offset().y;
        let bottom = row.bottom() + handle.offset().y;
        assert!(
            top >= view.top() - px(1.0) && bottom <= view.bottom() + px(1.0),
            "the selected row is fully visible: row {top:?}..{bottom:?} in view {view:?}"
        );
    }

    #[gpui::test]
    fn a_plugin_skill_in_multi_line_text_shows_a_chip_and_x_removes_it(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| {
            let skill = SlashCommand {
                source: CommandSource::Plugin("dotnet".into()),
                ..SlashCommand::new("dotnet:dotnet-pinvoke", "p/invoke", CommandOrigin::Skill)
            };
            c.set_state(
                ComposerState {
                    commands: vec![skill],
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text(
                "asa
/dotnet:dotnet-pinvoke
/dot",
                cx,
            );
        });
        vcx.run_until_parked();
        let names = c.read_with(vcx, |c, cx| {
            c.cited_skills(cx)
                .into_iter()
                .map(|u| u.entry.name)
                .collect::<Vec<_>>()
        });
        assert_eq!(names, vec!["dotnet:dotnet-pinvoke".to_string()]);
        c.update(vcx, |c, cx| c.remove_skill("dotnet:dotnet-pinvoke", cx));
        assert_eq!(
            c.read_with(vcx, |c, cx| c.text(cx)),
            "asa
/dot"
        );
        assert!(c.read_with(vcx, |c, cx| c.cited_skills(cx).is_empty()));
    }

    #[gpui::test]
    fn a_slash_after_whitespace_offers_only_skills(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| {
            let skill = |name: &str| SlashCommand {
                source: CommandSource::Project,
                ..SlashCommand::new(name, "una skill", CommandOrigin::Skill)
            };
            c.set_state(
                ComposerState {
                    commands: vec![
                        SlashCommand::new("compact", "compacta", CommandOrigin::Builtin),
                        skill("deploy"),
                        skill("dotnet:csharp-scripts"),
                    ],
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("revisa /dot", cx);
        });
        vcx.run_until_parked();
        let (names, _) = c.read_with(vcx, |c, _| c.slash_state()).expect("open");
        assert_eq!(
            names,
            vec!["dotnet:csharp-scripts".to_string()],
            "only skills, filtered by the second word"
        );
        // A word with no matching skill leaves an empty (but open) palette without panicking.
        c.update(vcx, |c, cx| {
            c.set_text("revisa /zzz", cx);
            c.on_field(TextFieldEvent::Nav(Nav::Down), cx);
            c.on_field(TextFieldEvent::Nav(Nav::Up), cx);
        });
        vcx.run_until_parked();
        let (names, _) = c.read_with(vcx, |c, _| c.slash_state()).expect("open");
        assert!(names.is_empty());
        // The start of the message still offers every section.
        c.update(vcx, |c, cx| c.set_text("/co", cx));
        vcx.run_until_parked();
        let (names, _) = c.read_with(vcx, |c, _| c.slash_state()).expect("open");
        assert!(names.contains(&"compact".to_string()), "{names:?}");
    }

    #[gpui::test]
    fn the_add_skill_row_is_always_in_the_slash_menu(cx: &mut TestAppContext) {
        use ui_kit::testing::{bounds_of, click_id};

        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        // No commands at all: the Skills section is still painted, with the fixed row.
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    commands: Vec::new(),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("/", cx);
        });
        vcx.run_until_parked();
        let row = bounds_of(vcx, "slash-add-skill").expect("the add-skill row is painted");
        assert!(row.size.height > px(0.0), "the row has height: {row:?}");

        // A filter with no matches leaves the same fixed row (and nothing else).
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    commands: many_commands(3),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("/zzzzz", cx);
        });
        vcx.run_until_parked();
        let (names, selected) = c.read_with(vcx, |c, _| c.slash_state()).expect("open");
        assert!(names.is_empty(), "nothing matches /zzzzz");
        assert_eq!(selected, 0, "the only entry is the add-skill row");
        assert!(
            bounds_of(vcx, "slash-add-skill").is_some_and(|b| b.size.height > px(0.0)),
            "the row survives a filter with no matches"
        );

        // Choosing it opens the create-skill dialog.
        click_id(vcx, "slash-add-skill");
        assert!(c.read_with(vcx, |c, _| c.skill_form.is_some()));
    }

    #[gpui::test]
    fn the_slash_menu_scrolls_with_fifty_rows(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    commands: many_commands(50),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("/", cx);
        });
        vcx.run_until_parked();
        let handle = c.read_with(vcx, |c, _| c.slash_scroll.clone());
        assert!(
            handle.max_offset().height > px(0.0),
            "fifty rows must overflow the menu: {:?}",
            handle.max_offset()
        );
        let before = handle.offset().y;
        wheel_down(vcx, &handle);
        assert!(handle.offset().y != before, "the wheel moves the menu");
    }

    /// A temp repository with a `pdf` skill under the project.
    fn skill_project() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".git")).unwrap();
        let folder = root.path().join(".claude").join("skills").join("pdf");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\nname: pdf\ndescription: Lee y revisa PDFs\n---\n",
        )
        .unwrap();
        let path = root.path().to_path_buf();
        (root, path)
    }

    #[gpui::test]
    fn the_catalog_lists_and_filters_the_cached_skills(cx: &mut TestAppContext) {
        use ui_kit::testing::click_id;

        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        let (root, path) = skill_project();
        let index = crate::slash::SkillIndex::scan(Some(&path), None, None);
        crate::slash::put_index(Some(&path), index);
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    project_root: Some(path.clone()),
                    ..ComposerState::default()
                },
                cx,
            );
            c.open_catalog_dialog(cx);
        });
        vcx.run_until_parked();
        assert_eq!(c.read_with(vcx, |c, cx| c.catalog_count(cx)), 1);
        // The search narrows the list.
        c.update(vcx, |c, cx| {
            c.catalog_search.update(cx, |f, cx| f.set_text("zzz", cx));
        });
        vcx.run_until_parked();
        assert_eq!(c.read_with(vcx, |c, cx| c.catalog_count(cx)), 0);
        c.update(vcx, |c, cx| {
            c.catalog_search.update(cx, |f, cx| f.set_text("pdf", cx));
        });
        vcx.run_until_parked();
        // "Usar" inserts `/name ` and closes the dialog.
        click_id(vcx, "catalog-use-pdf");
        assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "/pdf ");
        assert!(c.read_with(vcx, |c, _| c.catalog.is_none()));
        let _ = root;
    }

    #[gpui::test]
    fn at_skill_lists_skills_and_expands_to_the_skill_md_on_send(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};

        let (_dir, c, vcx, events) = setup_composer(cx);
        let (root, path) = skill_project();
        let index = crate::slash::SkillIndex::scan(Some(&path), None, None);
        crate::slash::put_index(Some(&path), index);
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    project_root: Some(path.clone()),
                    ..ComposerState::default()
                },
                cx,
            );
        });
        type_text(vcx, "@skill:pdf");
        let (items, selected) = c
            .read_with(vcx, |c, _| c.mention_state().map(|(i, s)| (i.to_vec(), s)))
            .expect("the skill picker opened");
        assert_eq!(items, vec!["skill:pdf".to_string()]);
        assert_eq!(selected, 0);
        press(vcx, "tab");
        assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "@skill:pdf ");
        c.update(vcx, |c, cx| c.set_text("@skill:pdf revisa esto", cx));
        press(vcx, "enter");
        let sent = events.borrow().clone();
        let text = match sent.as_slice() {
            [ComposerEvent::Send { text, .. }] => text.clone(),
            other => panic!("expected one send, got {other:?}"),
        };
        assert!(
            text.contains("SKILL.md") && !text.contains("@skill:pdf"),
            "the mention expanded to the SKILL.md path: {text:?}"
        );
        drop(root);
    }

    #[gpui::test]
    fn creating_a_skill_writes_its_skill_md_and_lists_it_in_the_menu(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        let root = tempfile::tempdir().unwrap();
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    project_root: Some(root.path().to_path_buf()),
                    ..ComposerState::default()
                },
                cx,
            );
            c.open_skill_dialog(cx);
            c.skill_name.update(cx, |f, cx| f.set_text("Mi Skill", cx));
            c.skill_desc
                .update(cx, |f, cx| f.set_text("Hace algo útil", cx));
            c.skill_body.update(cx, |f, cx| f.set_text("Paso uno", cx));
            c.create_skill(cx);
        });
        let file = root
            .path()
            .join(".claude")
            .join("skills")
            .join("mi-skill")
            .join("SKILL.md");
        assert!(file.exists(), "the SKILL.md was written to {file:?}");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("name: mi-skill"));
        assert!(text.contains("description: \"Hace algo útil\""));
        assert!(text.contains("Paso uno"));
        assert!(c.read_with(vcx, |c, _| c.skill_form.is_none()));
        // The palette is refreshed with the new skill: it is there to pick right away.
        let (names, _) = c
            .read_with(vcx, |c, _| c.slash_state())
            .expect("palette reopened");
        assert!(
            names.iter().any(|n| n == "mi-skill"),
            "the new skill is listed: {names:?}"
        );
    }

    #[gpui::test]
    fn the_demo_palette_scrolls_to_its_last_skill(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| c.debug_slash_many(60, cx));
        vcx.run_until_parked();
        // The demo asks again after the first paint (see `debug_reveal_slash`).
        c.update(vcx, |c, cx| c.debug_reveal_slash(cx));
        vcx.run_until_parked();
        let (items, selected) = c.read_with(vcx, |c, _| c.slash_state()).expect("open");
        assert_eq!(items.len(), 60);
        assert_eq!(selected, 59);
        let handle = c.read_with(vcx, |c, _| c.slash_scroll.clone());
        // One "Skills · 60" header and 60 rows: children 0..60, the selected skill is the last one.
        let last = 60;
        let row = handle.bounds_for_item(last).expect("last row laid out");
        let view = handle.bounds();
        let top = row.top() + handle.offset().y;
        let bottom = row.bottom() + handle.offset().y;
        assert!(
            top >= view.top() - px(1.0) && bottom <= view.bottom() + px(1.0),
            "the highlighted last skill is in view: {top:?}..{bottom:?} in {view:?}"
        );
        // The rows after the header keep their minimum height and never paint over each other.
        let mut prev_bottom = None;
        for ix in 1..=last {
            let b = handle.bounds_for_item(ix).expect("row laid out");
            assert!(
                b.size.height >= px(31.0),
                "row {ix} keeps its 32 px minimum: {:?}",
                b.size.height
            );
            if let Some(pb) = prev_bottom {
                assert!(
                    b.top() >= pb - px(0.5),
                    "row {ix} starts below the previous one: {b:?} vs bottom {pb:?}"
                );
            }
            prev_bottom = Some(b.bottom());
        }
    }

    #[gpui::test]
    fn dropping_a_tree_row_mentions_it_relative_to_the_thread_root(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        let file = root.path().join("src").join("main.rs");
        std::fs::write(&file, "fn main() {}").unwrap();
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    project_root: Some(root.path().to_path_buf()),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("hola ", cx);
            c.add_dragged_path(&file, cx);
        });
        assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "hola @src/main.rs ");
    }

    #[gpui::test]
    fn dropping_a_tree_row_outside_the_root_uses_its_absolute_path(cx: &mut TestAppContext) {
        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = other.path().join("notes.md");
        std::fs::write(&file, "x").unwrap();
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    project_root: Some(root.path().to_path_buf()),
                    ..ComposerState::default()
                },
                cx,
            );
            c.add_dragged_path(&file, cx);
        });
        let text = c.read_with(vcx, |c, cx| c.text(cx));
        let abs = file.to_string_lossy().replace('\\', "/");
        assert!(
            text.contains(&abs) && text.starts_with('@'),
            "the mention falls back to an absolute path: {text:?}"
        );
    }

    #[gpui::test]
    fn filtering_the_slash_palette_scrolls_it_back_to_the_top(cx: &mut TestAppContext) {
        use ui_kit::testing::type_text;

        let (_dir, c, vcx) = setup_composer_at_bottom(cx);
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    commands: many_commands(60),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("/", cx);
        });
        vcx.run_until_parked();
        let handle = c.read_with(vcx, |c, _| c.slash_scroll.clone());
        wheel_down(vcx, &handle);
        assert!(handle.offset().y != px(0.0), "scrolled before filtering");

        type_text(vcx, "c");
        vcx.run_until_parked();
        let count = c
            .read_with(vcx, |c, _| c.slash_state())
            .expect("still open")
            .0
            .len();
        assert!(count > 0);
        assert_eq!(
            handle.offset().y,
            px(0.0),
            "a new filter starts the list at the top"
        );
    }

    #[test]
    fn page_keys_move_by_a_page_and_clamp_to_the_list() {
        assert_eq!(Composer::list_target("pagedown", 20, 0), Some(LIST_PAGE));
        assert_eq!(Composer::list_target("pagedown", 20, 18), Some(19));
        assert_eq!(Composer::list_target("pageup", 20, 3), Some(0));
        assert_eq!(Composer::list_target("home", 20, 9), Some(0));
        assert_eq!(Composer::list_target("end", 20, 0), Some(19));
        assert_eq!(Composer::list_target("end", 0, 0), None);
        assert_eq!(Composer::list_target("down", 20, 0), None);
    }

    #[gpui::test]
    fn ctrl_v_with_clipboard_image_attaches_and_is_removable(cx: &mut TestAppContext) {
        use ui_kit::testing::{click_id, press};

        let (_dir, c, vcx, events) = setup_composer(cx);
        let png = tiny_png();
        vcx.update(|window, cx| {
            c.read(cx).focus(window, cx);
            cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
                ImageFormat::Png,
                png.clone(),
            )));
        });

        press(vcx, "ctrl-v");

        let attached = c.read_with(vcx, |c, _| c.attachments().to_vec());
        assert_eq!(attached.len(), 1, "expected 1 pasted image attachment");
        assert!(is_image_path(&attached[0]));
        assert_eq!(std::fs::read(&attached[0]).unwrap(), png);
        assert_eq!(
            c.read_with(vcx, |c, cx| c.text(cx)),
            "",
            "image paste must not insert text"
        );

        // Sending emits the attached image path, then clears attachments.
        press(vcx, "enter");
        assert_eq!(
            *events.borrow(),
            vec![ComposerEvent::Send {
                text: String::new(),
                attachments: attached.clone(),
            }]
        );
        assert!(c.read_with(vcx, |c, _| c.attachments().is_empty()));

        // Paste again and verify removal via the chip's close button.
        press(vcx, "ctrl-v");
        let second = c.read_with(vcx, |c, _| c.attachments().to_vec());
        assert_eq!(second.len(), 1);
        vcx.run_until_parked();
        click_id(vcx, &format!("attach-x-{}", second[0].display()));
        assert!(c.read_with(vcx, |c, _| c.attachments().is_empty()));

        let _ = std::fs::remove_file(&attached[0]);
        let _ = std::fs::remove_file(&second[0]);
    }

    #[gpui::test]
    fn ctrl_v_with_plain_text_still_pastes_text(cx: &mut TestAppContext) {
        use ui_kit::testing::press;

        let (_dir, c, vcx, _events) = setup_composer(cx);
        vcx.update(|window, cx| {
            c.read(cx).focus(window, cx);
            cx.write_to_clipboard(ClipboardItem::new_string("hola selachi".into()));
        });

        press(vcx, "ctrl-v");

        assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "hola selachi");
        assert!(c.read_with(vcx, |c, _| c.attachments().is_empty()));
    }

    fn state_with_commands() -> ComposerState {
        use agents_driver::{CommandOrigin, SlashCommand};
        ComposerState {
            project_root: Some(PathBuf::from("/p")),
            commands: crate::slash::palette(
                &AgentKind::ClaudeCode,
                &[
                    SlashCommand::new("compact", "Compacta", CommandOrigin::Builtin),
                    SlashCommand::new("pdf", "Lee PDFs", CommandOrigin::Skill),
                ],
                &[],
            ),
            ..ComposerState::default()
        }
    }

    #[gpui::test]
    fn typing_a_slash_opens_the_palette_and_tab_inserts_the_command(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};
        let (_dir, c, vcx, _events) = setup_composer(cx);
        c.update(vcx, |c, cx| {
            c.set_state(state_with_commands(), cx);
        });
        type_text(vcx, "/");
        let (items, sel) = c
            .read_with(vcx, |c, _| c.slash_state())
            .expect("palette open");
        assert_eq!(sel, 0);
        assert!(items.contains(&"compact".to_string()) && items.contains(&"mcp".to_string()));
        type_text(vcx, "pd");
        let (items, _) = c.read_with(vcx, |c, _| c.slash_state()).unwrap();
        assert_eq!(items, vec!["pdf".to_string()]);
        press(vcx, "tab");
        assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "/pdf ");
        assert!(c.read_with(vcx, |c, _| c.slash_state()).is_none());
        // a path is not a command
        c.update(vcx, |c, cx| c.set_text("", cx));
        type_text(vcx, "/usr/b");
        assert!(c.read_with(vcx, |c, _| c.slash_state()).is_none());
    }

    #[gpui::test]
    fn slash_palette_lists_skills_grouped_by_source(cx: &mut TestAppContext) {
        use agents_driver::{CommandOrigin, CommandSource, SlashCommand};
        use ui_kit::testing::type_text;
        let skill = |name: &str, source: CommandSource| SlashCommand {
            source,
            ..SlashCommand::new(name, "desc", CommandOrigin::Skill)
        };
        let (_dir, c, vcx, _events) = setup_composer(cx);
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    commands: crate::slash::palette(
                        &AgentKind::ClaudeCode,
                        &[],
                        &[
                            skill("notes", CommandSource::User),
                            skill(
                                "superpowers:brainstorm",
                                CommandSource::Plugin("superpowers".into()),
                            ),
                            skill("deploy", CommandSource::Project),
                        ],
                    ),
                    ..ComposerState::default()
                },
                cx,
            );
        });
        type_text(vcx, "/");
        let (items, _) = c
            .read_with(vcx, |c, _| c.slash_state())
            .expect("palette open");
        let pos = |n: &str| items.iter().position(|i| i == n).expect(n);
        // Agent built-ins first, then the project's and the user's skills (each group gets a header).
        assert!(pos("mcp") < pos("deploy"));
        assert!(pos("deploy") < pos("notes"));
        assert!(items.contains(&"reload-skills".to_string()));
        // Typing narrows the list; the fuzzy match still finds the plugin skill.
        type_text(vcx, "sbs");
        let (items, _) = c.read_with(vcx, |c, _| c.slash_state()).unwrap();
        assert_eq!(items, vec!["superpowers:brainstorm".to_string()]);
    }

    #[gpui::test]
    fn enter_on_a_complete_command_sends_it(cx: &mut TestAppContext) {
        use ui_kit::testing::press;
        let (_dir, c, vcx, events) = setup_composer(cx);
        c.update(vcx, |c, cx| {
            c.set_state(state_with_commands(), cx);
            c.set_text("/compact", cx);
        });
        press(vcx, "enter");
        assert!(
            events
                .borrow()
                .iter()
                .any(|e| matches!(e, ComposerEvent::Send { text, .. } if text == "/compact"))
        );
    }

    #[gpui::test]
    fn a_secret_in_the_message_asks_before_sending(cx: &mut TestAppContext) {
        use ui_kit::testing::{click_id, press};
        let (_dir, c, vcx, events) = setup_composer(cx);
        // AWS's published example key: a fake value that only matches the rule's shape.
        c.update(vcx, |c, cx| {
            c.set_text("configura aws_access_key_id = AKIAIOSFODNN7EXAMPLE", cx);
        });
        press(vcx, "enter");
        assert!(
            events.borrow().is_empty(),
            "a secret is not sent without confirmation: {:?}",
            events.borrow()
        );
        assert_eq!(
            c.read_with(vcx, |c, _| c.secret_rule()),
            Some("aws-access-key")
        );
        vcx.run_until_parked();
        click_id(vcx, "secret-anyway");
        let got = events.borrow().clone();
        assert!(
            matches!(got.as_slice(), [ComposerEvent::Send { text, .. }] if text.contains("AKIAIOSFODNN7EXAMPLE")),
            "{got:?}"
        );
        assert!(c.read_with(vcx, |c, cx| c.text(cx)).is_empty());
    }

    #[gpui::test]
    fn hiding_the_secret_warning_keeps_the_text(cx: &mut TestAppContext) {
        use ui_kit::testing::{click_id, press};
        let (_dir, c, vcx, events) = setup_composer(cx);
        c.update(vcx, |c, cx| {
            c.set_text("sk_live_0123456789abcdefABCDEFGH", cx)
        });
        press(vcx, "enter");
        assert!(events.borrow().is_empty());
        assert!(c.read_with(vcx, |c, _| c.secret_rule()).is_some());
        vcx.run_until_parked();
        click_id(vcx, "secret-hide");
        assert!(events.borrow().is_empty(), "Ocultar does not send");
        assert_eq!(c.read_with(vcx, |c, _| c.secret_rule()), None);
        assert_eq!(
            c.read_with(vcx, |c, cx| c.text(cx)),
            "sk_live_0123456789abcdefABCDEFGH"
        );
    }

    #[gpui::test]
    fn a_secret_in_an_attached_text_file_also_asks(cx: &mut TestAppContext) {
        use ui_kit::testing::press;
        let (dir, c, vcx, events) = setup_composer(cx);
        let file = dir.path().join("notas.txt");
        std::fs::write(&file, "entorno\naws_access_key_id = AKIAIOSFODNN7EXAMPLE\n").unwrap();
        c.update(vcx, |c, cx| {
            c.add_dropped(&[file], cx);
            c.set_text("mira estas notas", cx);
        });
        press(vcx, "enter");
        assert!(events.borrow().is_empty());
        assert_eq!(
            c.read_with(vcx, |c, _| c.secret_rule()),
            Some("aws-access-key")
        );
    }

    #[gpui::test]
    fn dropping_attaches_files_and_mentions_project_folders(cx: &mut TestAppContext) {
        let (dir, c, vcx, _events) = setup_composer(cx);
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("my docs")).unwrap();
        std::fs::write(root.join("a.rs"), "x").unwrap();
        std::fs::write(root.join("my docs/b c.md"), "x").unwrap();
        std::fs::write(root.join("shot.png"), "x").unwrap();
        let outside = dir.path().join("elsewhere.txt");
        std::fs::write(&outside, "x").unwrap();
        c.update(vcx, |c, cx| {
            c.set_state(
                ComposerState {
                    project_root: Some(root.clone()),
                    ..ComposerState::default()
                },
                cx,
            );
            c.set_text("mira", cx);
            c.add_dropped(
                &[
                    root.join("a.rs"),
                    root.join("my docs"),
                    root.join("my docs/b c.md"),
                    root.join("shot.png"),
                    outside.clone(),
                ],
                cx,
            );
        });
        assert_eq!(c.read_with(vcx, |c, cx| c.text(cx)), "mira @\"my docs/\" ");
        assert_eq!(
            c.read_with(vcx, |c, _| c.attachments().to_vec()),
            vec![
                root.join("a.rs"),
                root.join("my docs/b c.md"),
                root.join("shot.png"),
                outside
            ]
        );
    }

    // ----- scheduled send --------------------------------------------------------------------

    fn scheduled_events(
        events: &Rc<RefCell<Vec<ComposerEvent>>>,
    ) -> Vec<(String, Vec<PathBuf>, i64)> {
        events
            .borrow()
            .iter()
            .filter_map(|e| match e {
                ComposerEvent::Schedule {
                    text,
                    attachments,
                    at_ms,
                } => Some((text.clone(), attachments.clone(), *at_ms)),
                _ => None,
            })
            .collect()
    }

    /// Opens "Programar envío", writes `expr` and presses "Programar".
    fn schedule(c: &Entity<Composer>, vcx: &mut gpui::VisualTestContext, expr: &str) {
        vcx.update(|window, cx| {
            c.update(cx, |c, cx| {
                c.toggle_schedule(window, cx);
                let when = c.when.as_ref().unwrap().0.clone();
                when.update(cx, |w, cx| w.set_expr(expr, cx));
                c.schedule_picked(cx);
            })
        });
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn scheduling_emits_the_message_and_the_time_and_clears_the_composer(cx: &mut TestAppContext) {
        let (dir, c, vcx, events) = setup_composer(cx);
        let file = dir.path().join("informe.pdf");
        c.update(vcx, |c, cx| {
            c.set_text("  revisa el PR  ", cx);
            c.add_attachments([file.clone()], cx);
        });
        let before = store::now_ms();
        schedule(&c, vcx, "en 30 min");
        let sent = scheduled_events(&events);
        assert_eq!(sent.len(), 1, "one Schedule event");
        assert_eq!(sent[0].0, "revisa el PR");
        assert_eq!(sent[0].1, [file]);
        let wait = sent[0].2 - before;
        assert!(
            (1_800_000..1_800_000 + 5_000).contains(&wait),
            "about 30 minutes ahead, got {wait} ms"
        );
        c.read_with(vcx, |c, cx| {
            assert_eq!(c.text(cx), "", "the text left the box");
            assert!(c.attachments().is_empty(), "and the files");
            assert!(c.popup.is_none() && c.when.is_none(), "the popover closed");
        });
        assert!(
            !events
                .borrow()
                .iter()
                .any(|e| matches!(e, ComposerEvent::Send { .. })),
            "nothing is sent now"
        );
    }

    #[gpui::test]
    fn files_alone_can_be_scheduled(cx: &mut TestAppContext) {
        let (dir, c, vcx, events) = setup_composer(cx);
        let file = dir.path().join("captura.png");
        c.update(vcx, |c, cx| c.add_attachments([file.clone()], cx));
        schedule(&c, vcx, "en 1 h");
        let sent = scheduled_events(&events);
        assert_eq!((sent[0].0.as_str(), &sent[0].1), ("", &vec![file]));
    }

    #[gpui::test]
    fn a_scheduled_message_with_a_secret_asks_first(cx: &mut TestAppContext) {
        let (dir, c, vcx, events) = setup_composer(cx);
        let file = dir.path().join("claves.env");
        std::fs::write(&file, "AWS=AKIAIOSFODNN7EXAMPLA\n").unwrap();
        c.update(vcx, |c, cx| {
            c.set_text("usa esto", cx);
            c.add_attachments([file.clone()], cx);
        });
        schedule(&c, vcx, "en 1 h");
        assert!(scheduled_events(&events).is_empty());
        assert!(c.read_with(vcx, |c, _| c.secret_rule().is_some()));
        c.update(vcx, |c, cx| c.send_anyway(cx));
        let sent = scheduled_events(&events);
        assert_eq!(sent.len(), 1, "scheduled, not sent");
        assert_eq!(sent[0].1, [file]);
    }

    #[gpui::test]
    fn a_time_that_is_not_understood_keeps_the_text_and_flags_the_error(cx: &mut TestAppContext) {
        let (_dir, c, vcx, events) = setup_composer(cx);
        c.update(vcx, |c, cx| c.set_text("hola", cx));
        schedule(&c, vcx, "cuando quieras");
        assert!(scheduled_events(&events).is_empty());
        c.read_with(vcx, |c, cx| {
            assert_eq!(c.text(cx), "hola");
            assert!(c.when.as_ref().unwrap().0.read(cx).error(cx).is_some());
            assert_eq!(c.popup, Some(Popup::Schedule));
        });
    }

    #[gpui::test]
    fn scheduling_an_empty_composer_does_nothing(cx: &mut TestAppContext) {
        let (_dir, c, vcx, events) = setup_composer(cx);
        schedule(&c, vcx, "en 1 h");
        assert!(scheduled_events(&events).is_empty());
    }

    #[test]
    fn only_long_pastes_become_attachments() {
        assert!(!is_large_paste("una línea"));
        assert!(!is_large_paste(&"x".repeat(LARGE_PASTE_CHARS)));
        assert!(is_large_paste(&"x".repeat(LARGE_PASTE_CHARS + 1)));
        let lines = (0..=LARGE_PASTE_LINES)
            .map(|i| format!("línea {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(is_large_paste(&lines));
        assert_eq!(pasted_text_label(1), "Texto pegado · 1 línea");
        assert_eq!(pasted_text_label(42), "Texto pegado · 42 líneas");
    }

    #[test]
    fn a_pasted_text_is_saved_where_the_chip_expects_it() {
        let text = "uno\ndos\ntres";
        let path = save_pasted_text(text).unwrap();
        assert!(path.starts_with(std::env::temp_dir().join("selachi-paste")));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("pasted-text-")
        );
        // The prompt inlines it (chat_core) instead of sending its path.
        assert_eq!(chat_core::pasted::read_inline(&path).as_deref(), Some(text));
        let _ = std::fs::remove_file(path);
    }
}
