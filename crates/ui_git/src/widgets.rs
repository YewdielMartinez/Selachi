//! Small, stateless elements of the panel: file rows, the diff card, the review / result cards.
//!
//! No dividers (DESIGN.md): groups are separated by tone and spacing. The only accent is the
//! focus ring, the dirty dot and the cursor; the single `accent_strong` button is "Commit".

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Entity, FontWeight, HighlightStyle, Hsla, IntoElement,
    MouseButton, ParentElement, Pixels, Point, Rgba, SharedString, StatefulInteractiveElement,
    Styled, StyledText, Window, div, prelude::*, px,
};
use theme::{Radius, Theme, rgb};
use ui_kit::{
    Button, EmptyState, FileIcon, GhostButton, Icon, IconButton, Spinner, Tooltip, VirtualList,
    file_icon, icon,
};
use viewer_svc::{HighlightKind, LineKind};

use crate::cmd::GitOp;
use crate::data::DiffTarget;
use crate::diffview::{DiffRow, PreviewLine};
use crate::fmt::path_label;
use crate::gate::{Gate, LineKind as ReviewKind, Review};
use crate::model::{DiffSlot, DiffState, GitModel, GitignoreConfirm};
use crate::sections::{FileRow, Section};

/// Height of a diff line.
pub const DIFF_ROW_H: f32 = 18.0;
/// Diff lines shown before the card scrolls.
const DIFF_MAX_VISIBLE: usize = 14;
/// Lines of one kind listed on a review card before "... y N más".
const REVIEW_MAX: usize = 6;

pub type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// A right press on a row: opens the list's shared menu at that point (window coordinates).
pub type OnMenu = Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App) + 'static>;

/// A terminal palette slot: only for syntax colors; status colors are theme roles.
fn ansi(theme: &Theme, i: usize) -> Rgba {
    rgb(theme.terminal.ansi[i])
}

pub fn alpha(c: Rgba, a: f32) -> Rgba {
    Rgba { a, ..c }
}

/// Background of an added / removed diff line (a low-alpha tint of the terminal's green / red).
pub fn diff_tint(theme: &Theme, kind: LineKind) -> Option<Rgba> {
    let a = match theme.mode {
        theme::Mode::Light => 0.16,
        _ => 0.13,
    };
    match kind {
        LineKind::Added => Some(alpha(theme.colors.success, a)),
        LineKind::Removed => Some(alpha(theme.colors.error, a)),
        LineKind::Context => None,
    }
}

fn syntax_color(theme: &Theme, kind: HighlightKind) -> Option<Hsla> {
    let c = theme.colors;
    let rgba = match kind {
        HighlightKind::Keyword => ansi(theme, 5),
        HighlightKind::String => ansi(theme, 2),
        HighlightKind::Comment | HighlightKind::Operator | HighlightKind::Punctuation => c.muted,
        HighlightKind::Function | HighlightKind::Property => ansi(theme, 4),
        HighlightKind::Type => ansi(theme, 6),
        HighlightKind::Number | HighlightKind::Constant | HighlightKind::Attribute => {
            ansi(theme, 3)
        }
        HighlightKind::Tag => ansi(theme, 1),
        HighlightKind::Variable | HighlightKind::Plain => return None,
    };
    Some(rgba.into())
}

/// Color of the status letter of a file row.
pub fn letter_color(theme: &Theme, letter: char) -> Rgba {
    match letter {
        'M' => theme.colors.warning,
        'A' | 'U' => theme.colors.success,
        'D' => theme.colors.error,
        'R' => theme.colors.info,
        'C' => ansi(theme, 6),
        'T' => ansi(theme, 5),
        '!' => theme.colors.error,
        _ => theme.colors.muted,
    }
}

pub fn letter_pill(theme: &Theme, letter: char) -> impl IntoElement + use<> {
    let color = letter_color(theme, letter);
    div()
        .size(px(18.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(Radius::CHIP))
        .bg(alpha(color, 0.16))
        .text_color(color)
        .text_size(px(theme.typography.ui_size_xs))
        .font_weight(FontWeight::MEDIUM)
        .child(letter.to_string())
}

/// Small text chip ("auto", "actual").
pub fn tag(theme: &Theme, text: impl Into<SharedString>) -> gpui::Div {
    let c = theme.colors;
    div()
        .h(px(18.0))
        .flex_none()
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(Radius::PILL))
        .bg(c.surface_3)
        .text_size(px(theme.typography.ui_size_xs))
        .text_color(c.muted)
        .child(text.into())
}

/// A 22 px quiet square with a pixel icon picked by `glyph` (`+` stage, `−` unstage, `×` close,
/// `↻` refresh).
///
/// Built on [`IconButton`] with `passthrough` so a wheel over it still scrolls the list around it.
pub fn mini_button(
    id: impl Into<SharedString>,
    theme: &Theme,
    glyph: &'static str,
    tip: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> IconButton {
    let (pixel, icon_size) = match glyph {
        "+" => (Icon::Stage, 16.0),
        "−" => (Icon::Unstage, 16.0),
        "×" => (Icon::Close, 10.0),
        _ => (Icon::Update, 16.0),
    };
    IconButton::new(id, theme, pixel)
        .size(22.0)
        .icon_size(icon_size)
        .passthrough(true)
        .tooltip(tip)
        .on_click(on_click)
}

/// Section header: collapse chevron, title, count and an optional action on the right.
pub fn section_header(
    id: &str,
    theme: &Theme,
    title: &str,
    count: Option<usize>,
    collapsed: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    action: Option<(&'static str, OnClick)>,
) -> gpui::Div {
    let c = theme.colors;
    let toggle = div()
        .id(SharedString::from(format!("{id}-toggle")))
        .block_mouse_except_scroll()
        .flex_1()
        .min_w_0()
        .h(px(26.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .child(icon(
            if collapsed {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            },
            16.0,
            c.muted,
        ))
        .child(
            div()
                .text_size(px(theme.typography.ui_size_sm))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.muted)
                .child(title.to_string()),
        )
        .when_some(count, |d, n| {
            d.child(
                div()
                    .px(px(6.0))
                    .h(px(16.0))
                    .flex()
                    .items_center()
                    .rounded(px(Radius::CONTROL))
                    .bg(c.surface_3)
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(n.to_string()),
            )
        })
        .on_click(move |e, w, cx| on_toggle(e, w, cx));
    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(toggle)
        .when_some(action, |d, (label, f)| {
            d.child(
                GhostButton::new(SharedString::from(format!("{id}-action")), theme, label)
                    .on_click(move |e, w, cx| f(e, w, cx)),
            )
        })
}

/// Truncated path, directory muted and file name strong.
fn path_text(theme: &Theme, text: &str, budget: usize) -> impl IntoElement + use<> {
    let c = theme.colors;
    let l = path_label(text, budget);
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(theme.typography.ui_size_md))
        .child(
            div()
                .flex()
                .flex_row()
                .child(div().text_color(c.muted).child(l.dir))
                .child(div().text_color(c.text).child(l.name)),
        )
}

fn counts_text(theme: &Theme, row: &FileRow) -> Option<AnyElement> {
    let mono = theme.typography.mono_family;
    match (row.counts, row.counted) {
        (Some((a, d)), _) => Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .gap(px(6.0))
                .font_family(mono)
                .text_size(px(theme.typography.ui_size_xs))
                .child(
                    div()
                        .text_color(theme.colors.success)
                        .child(format!("+{a}")),
                )
                .child(div().text_color(theme.colors.error).child(format!("−{d}")))
                .into_any_element(),
        ),
        (None, true) => Some(
            div()
                .flex_none()
                .text_size(px(theme.typography.ui_size_xs))
                .text_color(theme.colors.muted)
                .child("bin")
                .into_any_element(),
        ),
        (None, false) => None,
    }
}

/// The "..." button of a row that only shows while the pointer is over the row (`group` names the
/// row's hover group). The menu does not depend on the button, so it stays open when the pointer
/// leaves.
pub fn hover_only(button: AnyElement, group: &'static str) -> AnyElement {
    div()
        .flex_none()
        .opacity(0.0)
        .group_hover(group, |s| s.opacity(1.0))
        .child(button)
        .into_any_element()
}

/// One file of the Changes list. `on_open` toggles its diff; `action` is the `+` / `−` button;
/// `on_menu` opens the list's shared right-click menu (one menu per list, not one per row).
#[allow(clippy::too_many_arguments)] // every argument is a distinct paint input of one row
pub fn file_row(
    theme: &Theme,
    id: SharedString,
    row: &FileRow,
    selected: bool,
    compact: bool,
    budget: usize,
    on_open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    action: Option<AnyElement>,
    on_menu: Option<OnMenu>,
) -> gpui::Div {
    let c = theme.colors;
    let row_selector = id.to_string();
    let main = div()
        .id(id)
        .debug_selector(move || row_selector)
        .block_mouse_except_scroll()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .child(letter_pill(theme, row.letter))
        .when(!compact, |d| {
            d.child(file_icon(FileIcon::for_path(&row.path), 16.0, c.muted))
        })
        .child(path_text(theme, &row.text, budget))
        .when(!compact, |d| {
            d.when_some(counts_text(theme, row), |d, t| d.child(t))
        })
        .on_click(move |e, w, cx| on_open(e, w, cx));
    // `main` blocks the mouse for the row behind it, so both take the right press.
    let menu_main = on_menu.clone();
    let main = main.when_some(menu_main, |d, f| {
        d.on_mouse_down(MouseButton::Right, move |e, w, cx| {
            cx.stop_propagation();
            f(e.position, w, cx);
        })
    });
    div()
        .when_some(on_menu, |d, f| {
            d.on_mouse_down(MouseButton::Right, move |e, w, cx| {
                cx.stop_propagation();
                f(e.position, w, cx);
            })
        })
        .group("git-file-row")
        .w_full()
        .h(px(28.0))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .pl(px(6.0))
        .pr(px(2.0))
        .rounded(px(Radius::CONTROL))
        .when(selected, |d| d.bg(c.surface_3))
        .when(!selected, |d| d.hover(move |s| s.bg(c.surface_2)))
        .child(main)
        .when_some(action, |d, a| d.child(a))
}

// ---------------------------------------------------------------------------------------------
// Diff card
// ---------------------------------------------------------------------------------------------

/// The small "Preparar bloque" / "Quitar bloque" button at the right of a hunk header.
fn hunk_button(
    theme: &Theme,
    id: SharedString,
    path: &std::path::Path,
    index: usize,
    header: &str,
    unstage: bool,
    model: &Entity<GitModel>,
) -> AnyElement {
    let c = theme.colors;
    let op = GitOp::StageHunk {
        path: path.to_path_buf(),
        index,
        header: header.to_owned(),
        unstage,
    };
    let model = model.clone();
    div()
        .id(id)
        .block_mouse_except_scroll()
        .flex_none()
        .h(px(DIFF_ROW_H - 2.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .rounded(px(Radius::CHIP))
        .cursor_pointer()
        .font_family(theme.typography.ui_family)
        .text_size(px(theme.typography.ui_size_xs))
        .text_color(c.text)
        .hover(move |s| s.bg(c.surface_3))
        .tooltip(Tooltip::text(
            theme,
            if unstage {
                "Quitar solo este bloque de staged (git apply --cached -R)"
            } else {
                "Preparar solo este bloque (git apply --cached)"
            },
        ))
        .on_click(move |_, _, cx| model.update(cx, |m, cx| m.request(op.clone(), cx)))
        .child(if unstage {
            "Quitar bloque"
        } else {
            "Preparar bloque"
        })
        .into_any_element()
}

fn diff_line(theme: &Theme, row: &DiffRow, hunk_action: Option<AnyElement>) -> AnyElement {
    let c = theme.colors;
    let mono = theme.typography.mono_family;
    let base = div()
        .w_full()
        .h(px(DIFF_ROW_H))
        .flex()
        .flex_row()
        .items_center()
        .font_family(mono)
        .text_size(px(theme.typography.ui_size_sm));
    match row {
        DiffRow::Hunk(h) => base
            .px(px(8.0))
            .gap(px(8.0))
            .text_size(px(theme.typography.ui_size_xs))
            .text_color(c.muted)
            .child(div().flex_1().min_w_0().child(h.clone()))
            .when_some(hunk_action, |d, a| d.child(a))
            .into_any_element(),
        DiffRow::More(n) => base
            .px(px(8.0))
            .text_size(px(theme.typography.ui_size_xs))
            .text_color(c.muted)
            .child(format!("… {n} líneas más (usa «Ampliar»)"))
            .into_any_element(),
        DiffRow::Line(PreviewLine {
            kind,
            num,
            text,
            spans,
            secret,
        }) => {
            let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = spans
                .iter()
                .filter_map(|(r, k)| {
                    syntax_color(theme, *k).map(|color| {
                        (
                            r.clone(),
                            HighlightStyle {
                                color: Some(color),
                                ..HighlightStyle::default()
                            },
                        )
                    })
                })
                .collect();
            let tint = diff_tint(theme, *kind);
            let secret_bg = alpha(
                c.error,
                if theme.mode == theme::Mode::Light {
                    0.18
                } else {
                    0.15
                },
            );
            base.when_some(tint, |d, t| d.bg(t))
                .when(*secret, |d| d.bg(secret_bg))
                .child(
                    div()
                        .w(px(16.0))
                        .flex_none()
                        .flex()
                        .justify_center()
                        .when(*secret, |d| d.child(icon(Icon::Alert, 12.0, c.error))),
                )
                .child(
                    div()
                        .w(px(38.0))
                        .flex_none()
                        .pr(px(8.0))
                        .flex()
                        .justify_end()
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(alpha(c.muted, 0.7))
                        .child(num.map_or_else(String::new, |n| n.to_string())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(c.text)
                        .child(
                            StyledText::new(if text.is_empty() {
                                " ".to_string()
                            } else {
                                text.clone()
                            })
                            .with_highlights(highlights),
                        ),
                )
                .into_any_element()
        }
    }
}

/// The inline diff of the selected file, with "Abrir", "Ampliar" and "Agente".
pub fn diff_card(
    theme: &Theme,
    slot: &DiffSlot,
    compact: bool,
    model: &Entity<GitModel>,
) -> AnyElement {
    let c = theme.colors;
    let shell = div()
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(8.0))
        .rounded(px(Radius::PILL))
        .bg(c.surface_0);
    let note = |text: String| {
        div()
            .px(px(6.0))
            .py(px(4.0))
            .text_size(px(theme.typography.ui_size_sm))
            .text_color(c.muted)
            .child(text)
    };
    let preview = match &slot.state {
        DiffState::Loading => {
            return shell
                .child(note("Cargando diff…".into()))
                .into_any_element();
        }
        DiffState::Failed(e) => {
            return shell
                .child(note(format!("No se pudo leer el diff: {e}")))
                .into_any_element();
        }
        DiffState::Ready(p) => p.clone(),
    };
    let path = slot.target.path().to_path_buf();
    let header = {
        let (m1, m2, m3) = (model.clone(), model.clone(), model.clone());
        let (p1, p2) = (path.clone(), path);
        let line = preview.first_line;
        div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(2.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(60.0))
                    .px(px(4.0))
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .font_family(theme.typography.mono_family)
                    .text_size(px(theme.typography.ui_size_xs))
                    .child(
                        div()
                            .text_color(c.success)
                            .child(format!("+{}", preview.added)),
                    )
                    .child(
                        div()
                            .text_color(c.error)
                            .child(format!("−{}", preview.removed)),
                    ),
            )
            .child(
                GhostButton::new("diff-open", theme, "Abrir").on_click(move |_, _, cx| {
                    m1.update(cx, |m, cx| m.open_file(&p1, line, cx));
                }),
            )
            .when(!compact, |d| {
                d.child(GhostButton::new("diff-expand", theme, "Ampliar").on_click(
                    move |_, _, cx| {
                        m2.update(cx, |m, cx| m.open_diff(&p2, cx));
                    },
                ))
            })
            .child(
                GhostButton::new("diff-agent", theme, "Agente")
                    .tooltip("Enviar este diff a un agente")
                    .on_click(move |_, _, cx| m3.update(cx, |m, cx| m.ask_agent(cx))),
            )
    };
    if preview.binary {
        return shell
            .child(header)
            .child(note("Archivo binario: no hay vista previa".into()))
            .into_any_element();
    }
    if preview.is_empty() {
        return shell
            .child(header)
            .child(note("Sin diferencias".into()))
            .into_any_element();
    }
    let rows = preview.rows.clone();
    let visible = rows.len().min(DIFF_MAX_VISIBLE);
    let t = *theme;
    let list_id: SharedString = format!("diff-{}", slot.target.path().display()).into();
    // Hunk by hunk staging: only for the staged / unstaged diff of a tracked file.
    let hunks = match &slot.target {
        DiffTarget::Working {
            section: Section::Staged,
            path,
        } => Some((path.clone(), true)),
        DiffTarget::Working {
            section: Section::Changes,
            path,
        } => Some((path.clone(), false)),
        _ => None,
    };
    let model = model.clone();
    let list = VirtualList::new(list_id, rows.len(), DIFF_ROW_H, move |range, _, _| {
        range
            .filter_map(|i| rows.get(i).map(|r| (i, r)))
            .map(|(i, r)| {
                let action = match (r, &hunks) {
                    (DiffRow::Hunk(h), Some((path, unstage))) => {
                        // The index of this hunk among the hunks of the diff (the rows before it).
                        let n = rows[..i]
                            .iter()
                            .filter(|r| matches!(r, DiffRow::Hunk(_)))
                            .count();
                        let id = SharedString::from(format!("hunk-{n}"));
                        Some(hunk_button(&t, id, path, n, h, *unstage, &model))
                    }
                    _ => None,
                };
                diff_line(&t, r, action)
            })
            .collect()
    })
    .w_full()
    .h(px(visible as f32 * DIFF_ROW_H))
    .rounded(px(Radius::CHIP))
    .overflow_hidden();
    shell.child(header).child(list).into_any_element()
}

// ---------------------------------------------------------------------------------------------
// Review and result cards
// ---------------------------------------------------------------------------------------------

fn kind_label(theme: &Theme, kind: ReviewKind) -> (&'static str, Rgba) {
    match kind {
        ReviewKind::Create => ("recrea", theme.colors.success),
        ReviewKind::Overwrite => ("sobrescribe", theme.colors.warning),
        ReviewKind::Delete => ("elimina", theme.colors.error),
        ReviewKind::Skip => ("omite", theme.colors.muted),
        ReviewKind::Warn => ("", theme.colors.warning),
        ReviewKind::Info => ("", theme.colors.muted),
    }
}

fn review_lines(theme: &Theme, review: &Review) -> Vec<AnyElement> {
    let c = theme.colors;
    let mut out: Vec<AnyElement> = Vec::new();
    // Group by kind so a long restore shows 6 of each and "y N más".
    for kind in [
        ReviewKind::Warn,
        ReviewKind::Create,
        ReviewKind::Overwrite,
        ReviewKind::Delete,
        ReviewKind::Skip,
        ReviewKind::Info,
    ] {
        let of_kind: Vec<_> = review.lines.iter().filter(|l| l.kind == kind).collect();
        let (label, color) = kind_label(theme, kind);
        for l in of_kind.iter().take(REVIEW_MAX) {
            let row = div()
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .text_size(px(theme.typography.ui_size_sm));
            let row = match kind {
                ReviewKind::Warn => row
                    .text_color(c.text)
                    .child(
                        div()
                            .pt(px(1.0))
                            .flex_none()
                            .child(icon(Icon::Alert, 16.0, color)),
                    )
                    .child(div().flex_1().min_w_0().child(l.text.clone())),
                ReviewKind::Info => row
                    .text_color(c.muted)
                    .child(div().flex_1().min_w_0().child(l.text.clone())),
                _ => row
                    .child(div().w(px(70.0)).flex_none().text_color(color).child(label))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(theme.typography.mono_family)
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.text)
                            .child(l.text.clone()),
                    ),
            };
            out.push(row.into_any_element());
        }
        if of_kind.len() > REVIEW_MAX {
            out.push(
                div()
                    .pl(px(if matches!(kind, ReviewKind::Warn | ReviewKind::Info) {
                        24.0
                    } else {
                        78.0
                    }))
                    .text_size(px(theme.typography.ui_size_xs))
                    .text_color(c.muted)
                    .child(format!("… y {} más", of_kind.len() - REVIEW_MAX))
                    .into_any_element(),
            );
        }
    }
    out
}

pub(crate) fn card_shell(theme: &Theme, danger: bool) -> gpui::Div {
    let c = theme.colors;
    let bg = if danger {
        alpha(c.error, 0.10)
    } else {
        c.surface_2
    };
    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .rounded(px(Radius::SM))
        .bg(bg)
}

/// The confirmation card, the "comprobando" / "ejecutando" states and the result banner of the
/// operation in `gate`, when it belongs in `slot`.
pub fn gate_card(
    theme: &Theme,
    gate: &Gate,
    slot: crate::cmd::Slot,
    model: &Entity<GitModel>,
) -> Option<AnyElement> {
    let c = theme.colors;
    let title = |text: String| {
        div()
            .text_size(px(theme.typography.ui_size_md))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c.text)
            .child(text)
    };
    match gate {
        Gate::Idle => None,
        Gate::Preflighting { op, .. } if op.slot() == slot => Some(
            card_shell(theme, false)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(Spinner::new(c.accent))
                        .child(
                            div()
                                .text_size(px(theme.typography.ui_size_sm))
                                .text_color(c.muted)
                                .child(format!("Comprobando {}…", op.title().to_lowercase())),
                        ),
                )
                .into_any_element(),
        ),
        Gate::Running { op } if op.slot() == slot => Some(
            card_shell(theme, false)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(Spinner::new(c.accent))
                        .child(
                            div()
                                .text_size(px(theme.typography.ui_size_sm))
                                .text_color(c.muted)
                                .child(format!("{}…", op.title())),
                        ),
                )
                .into_any_element(),
        ),
        Gate::Confirm { op, review } if op.slot() == slot => {
            let (m_ok, m_no) = (model.clone(), model.clone());
            let blocked = review.blocked.clone();
            let mut card = card_shell(theme, review.danger)
                .child(title(review.title.clone()))
                .children(review_lines(theme, review));
            let secrets = review.secrets.clone();
            if !secrets.is_empty() {
                card = card.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(theme.typography.ui_size_sm))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.error)
                        .child(icon(Icon::Alert, 16.0, c.error))
                        .child(format!(
                            "Posibles secretos en lo preparado ({})",
                            secrets.len()
                        )),
                );
                for (ix, finding) in secrets.iter().enumerate().take(REVIEW_MAX) {
                    let (m_ver, m_ign) = (model.clone(), model.clone());
                    let path = std::path::PathBuf::from(&finding.file);
                    let line = finding.line;
                    card = card.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(theme.typography.ui_size_sm))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_family(theme.typography.mono_family)
                                    .text_size(px(theme.typography.ui_size_xs))
                                    .text_color(c.text)
                                    .child(finding.label()),
                            )
                            .child(
                                GhostButton::new(format!("secret-view-{ix}"), theme, "Ver")
                                    .on_click(move |_, _, cx| {
                                        m_ver.update(cx, |m, cx| {
                                            m.open_file(&path, Some(line), cx);
                                        });
                                    }),
                            )
                            .child(
                                GhostButton::new(
                                    format!("secret-ignore-{ix}"),
                                    theme,
                                    "Ignorar este",
                                )
                                .on_click(move |_, _, cx| {
                                    m_ign.update(cx, |m, cx| m.allow_secret(ix, cx));
                                }),
                            ),
                    );
                }
                if secrets.len() > REVIEW_MAX {
                    card = card.child(
                        div()
                            .pl(px(22.0))
                            .text_size(px(theme.typography.ui_size_xs))
                            .text_color(c.muted)
                            .child(format!("… y {} más", secrets.len() - REVIEW_MAX)),
                    );
                }
                if review.secret_override {
                    card = card.child(
                        div()
                            .text_size(px(theme.typography.ui_size_sm))
                            .text_color(c.warning)
                            .child(format!(
                                "Se confirmará igualmente con {} detectado(s)",
                                secrets.len()
                            )),
                    );
                } else {
                    let m_any = model.clone();
                    card = card.child(div().flex().flex_row().items_center().gap(px(6.0)).child(
                        GhostButton::new("secret-anyway", theme, "Commitear igualmente").on_click(
                            move |_, _, cx| {
                                m_any.update(cx, |m, cx| m.override_secrets(cx));
                            },
                        ),
                    ));
                }
            }
            if let Some(stat) = &review.stat {
                let lines: Vec<&str> = stat.lines().collect();
                let shown = lines.iter().take(6).copied().collect::<Vec<_>>().join("\n");
                let more = lines.len().saturating_sub(6);
                card = card.child(
                    div()
                        .w_full()
                        .p(px(8.0))
                        .rounded(px(Radius::CONTROL))
                        .bg(c.surface_0)
                        .overflow_hidden()
                        .font_family(theme.typography.mono_family)
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(if more > 0 {
                            format!("{shown}\n… y {more} líneas más")
                        } else {
                            shown
                        }),
                );
            }
            if let Some(why) = blocked.clone() {
                card = card.child(
                    div()
                        .text_size(px(theme.typography.ui_size_sm))
                        .text_color(c.error)
                        .child(why),
                );
            }
            let confirm = Button::primary("gate-confirm", theme, review.confirm_label.clone())
                .disabled(blocked.is_some())
                .on_click(move |_, _, cx| m_ok.update(cx, |m, cx| m.confirm(cx)));
            let cancel = GhostButton::new("gate-cancel", theme, "Cancelar")
                .on_click(move |_, _, cx| m_no.update(cx, |m, cx| m.dismiss(cx)));
            Some(
                card.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(confirm)
                        .child(cancel),
                )
                .into_any_element(),
            )
        }
        Gate::Done { op, outcome } if op.slot() == slot => {
            let (m_close, m_retry) = (model.clone(), model.clone());
            let color = if outcome.ok { c.success } else { c.error };
            let mut card = card_shell(theme, false).child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(div().pt(px(1.0)).flex_none().child(icon(
                        if outcome.ok { Icon::Check } else { Icon::Alert },
                        16.0,
                        color,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(theme.typography.ui_size_sm))
                            .text_color(c.text)
                            .child(outcome.summary.clone()),
                    ),
            );
            if !outcome.detail.is_empty() {
                card = card.child(
                    div()
                        .w_full()
                        .max_h(px(110.0))
                        .overflow_hidden()
                        .font_family(theme.typography.mono_family)
                        .text_size(px(theme.typography.ui_size_xs))
                        .text_color(c.muted)
                        .child(outcome.detail.clone()),
                );
            }
            let retry = outcome.retry.is_some();
            Some(
                card.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .when(retry, |d| {
                            d.child(
                                Button::tonal("gate-retry", theme, "Reintentar en terminal")
                                    .tooltip("Lo ejecuta visible en la terminal (útil si pide credenciales)")
                                    .on_click(move |_, _, cx| m_retry.update(cx, |m, cx| m.retry_in_terminal(cx))),
                            )
                        })
                        .child(GhostButton::new("gate-close", theme, "Cerrar").on_click(move |_, _, cx| m_close.update(cx, |m, cx| m.dismiss(cx)))),
                )
                .into_any_element(),
            )
        }
        _ => None,
    }
}

/// Confirmation for a path that is already tracked: add the `.gitignore` line and, optionally,
/// stop tracking it without deleting it from disk.
pub fn gitignore_card(
    theme: &Theme,
    pending: &GitignoreConfirm,
    model: &Entity<GitModel>,
) -> AnyElement {
    let c = theme.colors;
    let name = pending.path.file_name().map_or_else(
        || pending.path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let untrack = model.clone();
    let add = model.clone();
    let cancel = model.clone();
    card_shell(theme, false)
        .child(
            div()
                .text_size(px(theme.typography.ui_size_sm))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.text)
                .child("Ya está en git"),
        )
        .child(
            div()
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(c.muted)
                .child(format!(
                    "«{name}» ya está en git. ¿Dejar de seguirlo también? El archivo se queda en disco."
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    Button::tonal("gitignore-untrack", theme, "Añadir y dejar de seguir").on_click(
                        move |_, _, cx| untrack.update(cx, |m, cx| m.confirm_gitignore(true, cx)),
                    ),
                )
                .child(
                    Button::tonal("gitignore-add", theme, "Solo añadir").on_click(move |_, _, cx| {
                        add.update(cx, |m, cx| m.confirm_gitignore(false, cx))
                    }),
                )
                .child(
                    GhostButton::new("gitignore-cancel", theme, "Cancelar")
                        .on_click(move |_, _, cx| {
                            cancel.update(cx, |m, cx| m.cancel_gitignore(cx))
                        }),
                ),
        )
        .into_any_element()
}

/// Plain error line of a quiet operation.
pub fn quiet_error_card(theme: &Theme, text: &str, model: &Entity<GitModel>) -> AnyElement {
    let c = theme.colors;
    let m = model.clone();
    card_shell(theme, true)
        .child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(
                    div()
                        .pt(px(1.0))
                        .flex_none()
                        .child(icon(Icon::Alert, 16.0, c.error)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme.typography.ui_size_sm))
                        .text_color(c.text)
                        .child(text.to_string()),
                )
                .child(mini_button(
                    "quiet-close",
                    theme,
                    "×",
                    "Cerrar",
                    move |_, _, cx| m.update(cx, |m, cx| m.dismiss(cx)),
                )),
        )
        .into_any_element()
}

/// Muted centered message ("Sin cambios", "Esto no es un repositorio").
pub fn empty_state(theme: &Theme, title: &str, hint: &str) -> AnyElement {
    EmptyState::new(theme, title.to_string())
        .body(hint.to_string())
        .into_any_element()
}

/// Target a file row opens.
pub fn working_target(row: &FileRow) -> DiffTarget {
    DiffTarget::Working {
        section: row.section,
        path: row.path.clone(),
    }
}
