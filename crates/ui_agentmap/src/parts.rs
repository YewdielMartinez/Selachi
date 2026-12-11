//! Small pieces shared by the tree, the graph, the timeline and the inspector.

use gpui::{AnyElement, IntoElement, ParentElement, SharedString, Styled, div, px};
use theme::{Radius, Rgba, Theme};
use ui_kit::{Icon, StatusGlyph, icon};

use crate::fmt;
use crate::tree::{MapNode, NodeStatus};

/// Color that carries a status (glyphs, timeline bars).
pub fn status_color(theme: &Theme, status: NodeStatus) -> Rgba {
    let c = theme.colors;
    match status {
        NodeStatus::Running => c.accent,
        NodeStatus::Waiting => c.warning,
        NodeStatus::Done => c.success,
        NodeStatus::Failed
        | NodeStatus::TimedOut
        | NodeStatus::OverBudget
        | NodeStatus::Refused => c.error,
        // Not a failure of the agent: the run lost its process (warning hue). Distinct from the
        // running accent, the done green and the failed red.
        NodeStatus::Interrupted => c.warning,
        NodeStatus::Cancelled | NodeStatus::Idle => c.muted,
    }
}

/// Muted status color for external nodes (same hue at reduced alpha so they read as secondary).
pub fn node_status_color(theme: &Theme, node: &MapNode) -> Rgba {
    let base = status_color(theme, node.status);
    if node.is_external() {
        Rgba { a: 0.55, ..base }
    } else {
        base
    }
}

/// The status mark of a row: the kit glyph, or the status word for states without a glyph
/// (cancelled).
pub fn status_mark(theme: &Theme, status: NodeStatus) -> Option<AnyElement> {
    let c = theme.colors;
    if let Some(g) = status.glyph() {
        return Some(StatusGlyph::new(theme, g).into_any_element());
    }
    match status {
        NodeStatus::Interrupted => Some(icon(Icon::Stop, 16.0, c.warning).into_any_element()),
        NodeStatus::Cancelled => Some(icon(Icon::Close, 16.0, c.muted).into_any_element()),
        _ => None,
    }
}

/// The leading mark of a node: the agent's, or the terminal icon for a terminal tab.
pub fn lead_mark(theme: &Theme, node: &MapNode, size: f32) -> AnyElement {
    let c = theme.colors;
    let color = if node.is_root() { c.text } else { c.muted };
    match &node.key {
        crate::tree::NodeKey::Tab(_) => icon(Icon::Terminal, size, color).into_any_element(),
        crate::tree::NodeKey::Team(s) => icon(
            if s.contains('/') {
                Icon::Node
            } else {
                Icon::Delegate
            },
            size,
            color,
        )
        .into_any_element(),
        _ => ui_kit::agent_icon(node.mark, size, color).into_any_element(),
    }
}

/// `worktree` chip: folder icon and the folder name.
pub fn worktree_pill(theme: &Theme, path: &std::path::Path) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    div()
        .flex_none()
        .max_w(px(132.0))
        .h(px(20.0))
        .px(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .rounded(px(Radius::CHIP))
        .bg(c.surface_3)
        .text_size(px(ty.ui_size_xs))
        .text_color(c.muted)
        .child(icon(Icon::Folder, 12.0, c.muted))
        .child(
            div()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(SharedString::from(fmt::leaf(path))),
        )
        .into_any_element()
}

/// Longest a text chip grows before it cuts its text with an ellipsis.
pub const CHIP_MAX_W: f32 = 180.0;

/// A rounded text chip (`launcher`, `perfil`).
pub fn chip(theme: &Theme, text: impl Into<SharedString>) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    div()
        .flex_none()
        .max_w(px(CHIP_MAX_W))
        .h(px(20.0))
        .px(px(7.0))
        .flex()
        .items_center()
        .rounded(px(Radius::CHIP))
        .bg(c.surface_3)
        .text_size(px(ty.ui_size_xs))
        .text_color(c.text)
        .child(
            // one row, cut with an ellipsis when the text is longer than the chip may be
            div()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(text.into()),
        )
        .into_any_element()
}

/// Muted badge marking a process launched directly outside the Selachi harness.
pub fn external_badge(theme: &Theme) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    div()
        .flex_none()
        .h(px(18.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .rounded(px(Radius::CHIP))
        .bg(c.surface_2)
        .text_size(px(ty.ui_size_xs))
        .text_color(c.muted)
        .child(div().whitespace_nowrap().child("Fuera de Selachi"))
        .into_any_element()
}

/// Metrics of a node in display order:
/// * Harness nodes: duration, tokens, cost, files.
/// * External nodes: duration, CPU %, RAM, none.
pub fn metrics(node: &MapNode, now_ms: i64) -> [Option<String>; 4] {
    if let Some(ext) = node.external() {
        return [
            node.duration_ms(now_ms).map(fmt::duration_ms),
            ext.cpu_pct.map(fmt::cpu),
            (ext.rss_bytes > 0).then(|| fmt::bytes(ext.rss_bytes)),
            None,
        ];
    }
    if let Some(sub) = node.subagent() {
        // the tokens stay in the kind so the session totals do not count them twice
        return [
            Some(fmt::duration_ms(sub.elapsed_ms(now_ms))),
            Some(sub.total_tokens())
                .filter(|t| *t > 0)
                .map(fmt::tokens),
            None,
            None,
        ];
    }
    [
        node.duration_ms(now_ms).map(fmt::duration_ms),
        node.tokens.filter(|t| *t > 0).map(fmt::tokens),
        node.cost_usd.filter(|c| *c > 0.0).map(fmt::cost),
        (node.files > 0).then(|| fmt::files(node.files)),
    ]
}

/// Model and effort as a small chip (`gpt-5 · alto`): the second thing to read in a row, after the
/// task. Truncates with an ellipsis inside `max_w`.
pub fn model_chip(theme: &Theme, text: impl Into<SharedString>, max_w: f32) -> AnyElement {
    let c = theme.colors;
    let ty = theme.typography;
    div()
        .flex_none()
        .max_w(px(max_w))
        .h(px(18.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .rounded(px(Radius::CHIP))
        .bg(c.surface_3)
        .text_size(px(ty.ui_size_xs))
        .text_color(c.muted)
        .child(
            // The ellipsis needs a box that can shrink below its text (as in `chip`): text placed
            // straight in the flex row was only clipped ("gemini-3-pro · r").
            div()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(text.into()),
        )
        .into_any_element()
}

/// A small filled dot in the color of a status (graph cards: it scales with the zoom).
pub fn status_dot(theme: &Theme, node: &MapNode, size: f32) -> AnyElement {
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(node_status_color(theme, node))
        .into_any_element()
}
