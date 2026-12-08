//! Renders `MdBlock`s with DM Sans (code blocks in Geist Mono, highlighted). Tonal surfaces only:
//! no divider lines (a rule is three pixel squares, a quote is a tonal card).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, FontStyle, FontWeight, HighlightStyle, InteractiveText, IntoElement,
    ParentElement as _, SharedString, StrikethroughStyle, Styled as _, StyledText, div, img,
    prelude::*, px, relative,
};
use theme::{Radius, Theme};
use ui_kit::{Gap, Icon, Segments, SelectableText, SelectionGroup, icon};
use viewer_svc::{MdAlign, MdBlock, MdInline, MdListItem, MdTable};

use crate::md_inline::{FlatInline, InlineStyle, flatten, is_openable};
use crate::spans::{LineSpans, overlay, prepare_line};
use crate::syntax::{color_for, is_italic};

/// Everything block rendering needs besides the blocks.
pub struct MdRender<'a> {
    pub theme: Theme,
    /// Directory of the markdown file, to resolve relative image paths.
    pub base_dir: Option<PathBuf>,
    /// Highlight spans of code blocks by their ordinal in document order.
    pub highlights: &'a HashMap<usize, Vec<LineSpans>>,
    next_id: Cell<usize>,
    next_code: Cell<usize>,
    in_list: Cell<bool>,
    /// Selection of the document, when its text is selectable.
    group: Option<SelectionGroup>,
    /// Text of every selectable segment in document order (the group's copy source).
    segs: RefCell<Segments>,
    gap: Cell<Gap>,
    /// Building the [`MdPlan`]: resolve images and record segment text, but paint nothing.
    planning: Cell<bool>,
    /// First segment / code block / image of the block being rendered ([`Self::for_block`]).
    seg_base: usize,
    seg_local: Cell<usize>,
    preplanned: bool,
    image_base: usize,
    next_image: Cell<usize>,
    /// Resolved image paths of the plan, looked up (never touched on disk) when rendering a block.
    image_paths: Option<&'a [Option<PathBuf>]>,
    /// Images resolved by the planning pass, in document order.
    images: RefCell<Vec<Option<PathBuf>>>,
}

impl<'a> MdRender<'a> {
    pub fn new(
        theme: Theme,
        base_dir: Option<PathBuf>,
        highlights: &'a HashMap<usize, Vec<LineSpans>>,
    ) -> Self {
        Self {
            theme,
            base_dir,
            highlights,
            next_id: Cell::new(0),
            next_code: Cell::new(0),
            in_list: Cell::new(false),
            group: None,
            segs: RefCell::new(Segments::new()),
            gap: Cell::new(Gap::Block),
            planning: Cell::new(false),
            seg_base: 0,
            seg_local: Cell::new(0),
            preplanned: false,
            image_base: 0,
            next_image: Cell::new(0),
            image_paths: None,
            images: RefCell::new(Vec::new()),
        }
    }

    /// Makes every text run selectable through `group` (call [`Self::finish`] after rendering).
    pub fn with_group(mut self, group: SelectionGroup) -> Self {
        self.group = Some(group);
        self
    }

    /// Renders one top-level block of an already planned document: the segment, code and image
    /// ordinals continue from `plan`, so no per-frame text collection or disk hit happens.
    pub fn for_block(
        mut self,
        plan: &'a MdPlan,
        block: usize,
        id_seed: usize,
    ) -> Self {
        self.seg_base = plan.seg_base[block];
        self.seg_local = Cell::new(0);
        self.preplanned = true;
        self.next_code = Cell::new(plan.code_base[block]);
        self.image_base = plan.image_base[block];
        self.next_image = Cell::new(self.image_base);
        self.image_paths = Some(&plan.images);
        self.next_id = Cell::new(id_seed);
        self
    }

    /// The dry pass that builds an [`MdPlan`]: records segment text and resolves image paths once.
    fn planning(mut self) -> Self {
        self.planning = Cell::new(true);
        self
    }

    fn seg(&self, text: &str) -> Option<usize> {
        if self.preplanned {
            let i = self.seg_local.get();
            self.seg_local.set(i + 1);
            return Some(self.seg_base + i);
        }
        if self.group.is_none() && !self.planning.get() {
            return None;
        }
        let gap = self.gap.replace(Gap::Line);
        Some(self.segs.borrow_mut().push(text.to_owned(), gap))
    }

    /// Resolved path of `src` (relative to the document): from the plan when rendering a block,
    /// else resolved now and recorded for the plan.
    fn image(&self, src: &str) -> Option<PathBuf> {
        let ix = self.next_image.get();
        self.next_image.set(ix + 1);
        if let Some(paths) = self.image_paths {
            return paths.get(ix).cloned().flatten();
        }
        let resolved = resolve_image(src, self.base_dir.as_deref());
        self.images.borrow_mut().push(resolved.clone());
        resolved
    }

    fn block_start(&self) {
        if !self.in_list.get() {
            self.gap.set(Gap::Block);
        }
    }

    fn id(&self) -> usize {
        let i = self.next_id.get();
        self.next_id.set(i + 1);
        i
    }
}

/// Per-document data computed once, when the markdown loads: the copy source of the selection,
/// where every top-level block starts (segments, highlighted code, images), and the resolved
/// image paths. Rendering a block only needs its row of this plan, so scrolling neither rebuilds
/// the whole document nor touches the disk for the images.
pub struct MdPlan {
    /// Every selectable segment of the document, in order (what `Ctrl+C` / `Ctrl+A` copy).
    pub segments: Segments,
    /// First segment of each top-level block.
    pub seg_base: Vec<usize>,
    /// First highlighted code block of each top-level block.
    pub code_base: Vec<usize>,
    /// First image of each top-level block.
    pub image_base: Vec<usize>,
    /// Resolved path of every image, in document order.
    pub images: Vec<Option<PathBuf>>,
}

impl MdPlan {
    /// Walks the document once: segments, ordinals and image paths, without painting.
    pub fn build(blocks: &[MdBlock], base_dir: Option<PathBuf>) -> Self {
        let empty = HashMap::new();
        let r = MdRender::new(Theme::dark(), base_dir, &empty).planning();
        let mut seg_base = Vec::with_capacity(blocks.len());
        let mut code_base = Vec::with_capacity(blocks.len());
        let mut image_base = Vec::with_capacity(blocks.len());
        for block in blocks {
            seg_base.push(r.segs.borrow().len());
            code_base.push(r.next_code.get());
            image_base.push(r.next_image.get());
            drop(render_block(block, &r));
        }
        Self {
            segments: r.segs.into_inner(),
            seg_base,
            code_base,
            image_base,
            images: r.images.into_inner(),
        }
    }

    /// Number of top-level blocks (the count of the virtual list).
    pub fn block_count(&self) -> usize {
        self.seg_base.len()
    }
}

/// Resolves the path of an image: absolute as is, relative to `base_dir`; only existing files.
pub fn resolve_image(src: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    if src.contains("://") {
        return None;
    }
    let p = PathBuf::from(src);
    let resolved = if p.is_absolute() {
        Some(p)
    } else {
        base_dir.map(|d| d.join(&p))
    };
    resolved.filter(|p| p.is_file())
}

/// Ordinals are assigned in document order, depth first; the viewer uses this to know which
/// code blocks to highlight in the background.
pub fn code_blocks(blocks: &[MdBlock]) -> Vec<(usize, String, String)> {
    fn walk(blocks: &[MdBlock], out: &mut Vec<(usize, String, String)>) {
        for b in blocks {
            match b {
                MdBlock::CodeBlock { lang, text } => {
                    out.push((out.len(), lang.clone().unwrap_or_default(), text.clone()))
                }
                MdBlock::List { items, .. } => items.iter().for_each(|i| walk(&i.blocks, out)),
                MdBlock::Quote(inner) => walk(inner, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(blocks, &mut out);
    out
}

pub fn render_blocks(blocks: &[MdBlock], r: &MdRender<'_>) -> Vec<AnyElement> {
    blocks.iter().map(|b| render_block(b, r)).collect()
}

fn inline_styles(
    flat: &FlatInline,
    theme: &Theme,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let c = theme.colors;
    flat.runs
        .iter()
        .map(|(range, s): &(std::ops::Range<usize>, InlineStyle)| {
            let mut h = HighlightStyle::default();
            if s.bold {
                h.font_weight = Some(FontWeight::SEMIBOLD);
            }
            if s.italic {
                h.font_style = Some(FontStyle::Italic);
            }
            if s.strike {
                h.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(c.muted.into()),
                });
            }
            if s.code {
                h.background_color = Some(c.surface_3.into());
                h.color = Some(c.error.into());
            }
            if s.link {
                h.color = Some(c.accent.into());
                h.underline = Some(gpui::UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(c.accent.into()),
                    wavy: false,
                });
            }
            (range.clone(), h)
        })
        .collect()
}

/// Inline content as one text element (links are clickable).
fn inline_el(inlines: &[MdInline], r: &MdRender<'_>) -> AnyElement {
    let flat = flatten(inlines);
    if r.planning.get() {
        r.seg(&flat.text);
        return div().into_any_element();
    }
    let styles = inline_styles(&flat, &r.theme);
    if let (Some(group), Some(seg)) = (&r.group, r.seg(&flat.text)) {
        return SelectableText::new(group, seg, SharedString::from(flat.text.clone()))
            .with_highlights(styles)
            .links(flat.links)
            .into_any_element();
    }
    let text = StyledText::new(SharedString::from(flat.text)).with_highlights(styles);
    if flat.links.is_empty() {
        return text.into_any_element();
    }
    let (ranges, urls): (Vec<_>, Vec<_>) = flat.links.into_iter().unzip();
    InteractiveText::new(("md-text", r.id()), text)
        .on_click(ranges, move |ix, _, cx| {
            if let Some(url) = urls.get(ix).filter(|u| is_openable(u)) {
                cx.open_url(url);
            }
        })
        .into_any_element()
}

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 26.0,
        2 => 21.0,
        3 => 18.0,
        4 => 16.0,
        _ => 15.0,
    }
}

/// Paints one top-level block (a virtual-list row) with the precomputed [`MdPlan`].
pub fn render_block(block: &MdBlock, r: &MdRender<'_>) -> AnyElement {
    let theme = r.theme;
    let c = theme.colors;
    r.block_start();
    match block {
        MdBlock::Heading { level, inlines } => div()
            .mt(px(if *level <= 2 { 22.0 } else { 14.0 }))
            .mb(px(6.0))
            .text_size(px(heading_size(*level)))
            .font_weight(if *level <= 3 {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .line_height(relative(1.3))
            .text_color(c.text)
            .child(inline_el(inlines, r))
            .into_any_element(),
        MdBlock::Paragraph(inlines) => div()
            .my(px(5.0))
            .text_size(px(r.theme.typography.ui_size_lg))
            .line_height(relative(1.6))
            .text_color(c.text)
            .child(inline_el(inlines, r))
            .into_any_element(),
        MdBlock::CodeBlock { lang, text } => code_block(lang.as_deref(), text, r),
        MdBlock::List {
            ordered,
            start,
            items,
        } => {
            let rows: Vec<AnyElement> = items
                .iter()
                .enumerate()
                .map(|(i, item)| list_item(*ordered, *start + i as u64, item, r))
                .collect();
            div()
                .my(px(5.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(rows)
                .into_any_element()
        }
        MdBlock::Quote(inner) => div()
            .my(px(8.0))
            .px(px(16.0))
            .py(px(6.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_1)
            .text_color(c.muted)
            .flex()
            .flex_col()
            .children(render_blocks(inner, r))
            .into_any_element(),
        MdBlock::Rule => div()
            .my(px(18.0))
            .flex()
            .flex_row()
            .gap(px(6.0))
            .children((0..3).map(|i| {
                div()
                    .size(px(4.0))
                    .bg(if i == 1 { c.outline } else { c.surface_4 })
            }))
            .into_any_element(),
        MdBlock::Table(t) => table(t, r),
        MdBlock::Image { src, alt } => image_block(src, alt, r),
        MdBlock::Html(h) => div()
            .my(px(6.0))
            .font_family(theme.typography.mono_family)
            .text_size(px(r.theme.typography.ui_size_sm))
            .text_color(c.outline)
            .child(SharedString::from(h.trim_end().to_owned()))
            .into_any_element(),
    }
}

fn code_block(lang: Option<&str>, text: &str, r: &MdRender<'_>) -> AnyElement {
    let theme = r.theme;
    let c = theme.colors;
    let ordinal = r.next_code.get();
    r.next_code.set(ordinal + 1);
    if r.planning.get() {
        for line in text.trim_end_matches('\n').split('\n') {
            let prepared = prepare_line(line, &[], crate::spans::MAX_LINE_BYTES);
            r.seg(&prepared.text);
        }
        return div().into_any_element();
    }
    let spans = r.highlights.get(&ordinal);
    let lines: Vec<AnyElement> = text
        .trim_end_matches('\n')
        .split('\n')
        .enumerate()
        .map(|(i, line)| {
            let base: LineSpans = spans.and_then(|s| s.get(i)).cloned().unwrap_or_default();
            let prepared = crate::spans::prepare_line(line, &base, crate::spans::MAX_LINE_BYTES);
            let styled = overlay::<_, ()>(&prepared.spans, &[], prepared.text.len())
                .into_iter()
                .filter_map(|(range, kind, _)| {
                    let kind = kind?;
                    let h = HighlightStyle {
                        color: color_for(kind, &theme).map(Into::into),
                        font_style: is_italic(kind).then_some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    };
                    Some((range, h))
                })
                .collect::<Vec<_>>();
            div()
                .h(px(19.0))
                .whitespace_nowrap()
                .child(match (&r.group, r.seg(&prepared.text)) {
                    (Some(group), Some(seg)) => {
                        SelectableText::new(group, seg, SharedString::from(prepared.text))
                            .with_highlights(styled)
                            .into_any_element()
                    }
                    _ => StyledText::new(SharedString::from(prepared.text))
                        .with_highlights(styled)
                        .into_any_element(),
                })
                .into_any_element()
        })
        .collect();
    div()
        .my(px(8.0))
        .p(px(14.0))
        .rounded(px(Radius::SM))
        .bg(c.surface_1)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .when_some(lang.filter(|l| !l.is_empty()), |d, l| {
            d.child(
                div()
                    .mb(px(4.0))
                    .text_size(px(r.theme.typography.ui_size_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c.outline)
                    .child(SharedString::from(l.to_owned())),
            )
        })
        .child(
            div()
                .overflow_hidden()
                .font_family(theme.typography.mono_family)
                .text_size(px(r.theme.typography.mono_size))
                .text_color(c.text)
                .flex()
                .flex_col()
                .children(lines),
        )
        .into_any_element()
}

/// One row of the markdown virtual list: a top-level block inside a full-width flex column. Laid
/// out bare (as a list row is), a block whose root is a flex box (lists, tables, code, quotes,
/// rules) sizes to its max-content width — overflowing the viewport and getting clipped, or
/// shrinking and wrapping its columns badly. The flex column stretches it, reproducing the old
/// single-flow layout (`flex().flex_col().children(blocks)`).
pub fn block_row(block: &MdBlock, r: &MdRender<'_>) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .child(render_block(block, r))
        .into_any_element()
}

fn list_item(ordered: bool, number: u64, item: &MdListItem, r: &MdRender<'_>) -> AnyElement {
    let c = r.theme.colors;
    let marker: AnyElement = match item.checked {
        Some(done) => div()
            .mt(px(4.0))
            .size(px(16.0))
            .flex_none()
            .rounded(px(Radius::CHIP))
            .bg(c.surface_3)
            .flex()
            .items_center()
            .justify_center()
            .when(done, |d| d.child(icon(Icon::Check, 12.0, c.text)))
            .into_any_element(),
        None if ordered => div()
            .flex_none()
            .w(px(22.0))
            .text_size(px(r.theme.typography.ui_size_lg))
            .line_height(relative(1.6))
            .text_color(c.muted)
            .child(SharedString::from(format!("{number}.")))
            .into_any_element(),
        None => div()
            .flex_none()
            .w(px(22.0))
            .pt(px(11.0))
            .child(div().size(px(5.0)).rounded_full().bg(c.outline))
            .into_any_element(),
    };
    let was = r.in_list.replace(true);
    let body = render_blocks(&item.blocks, r);
    r.in_list.set(was);
    div()
        .flex()
        .flex_row()
        .gap(px(8.0))
        .pl(px(6.0))
        .child(marker)
        .child(div().flex_1().min_w_0().flex().flex_col().children(body))
        .into_any_element()
}

fn table(t: &MdTable, r: &MdRender<'_>) -> AnyElement {
    let c = r.theme.colors;
    let cell = |inlines: &[MdInline],
                align: MdAlign,
                header: bool,
                row: usize,
                col: usize|
     -> AnyElement {
        if col > 0 {
            r.gap.set(Gap::Tab);
        } else if row > 0 {
            r.gap.set(Gap::Line);
        }
        let d = div()
            .flex_1()
            .min_w_0()
            .px(px(12.0))
            .py(px(8.0))
            .flex()
            .text_size(px(r.theme.typography.ui_size_body))
            .when(header, |d| d.font_weight(FontWeight::MEDIUM))
            .text_color(if header { c.text } else { c.muted });
        let d = match align {
            MdAlign::Right => d.justify_end(),
            MdAlign::Center => d.justify_center(),
            _ => d,
        };
        d.child(inline_el(inlines, r)).into_any_element()
    };
    let align = |i: usize| t.aligns.get(i).copied().unwrap_or(MdAlign::None);
    let header = div().flex().flex_row().bg(c.surface_2).children(
        t.header
            .iter()
            .enumerate()
            .map(|(i, h)| cell(h, align(i), true, 0, i)),
    );
    let rows = t.rows.iter().enumerate().map(|(ri, row)| {
        div().flex().flex_row().children(
            row.iter()
                .enumerate()
                .map(|(i, h)| cell(h, align(i), false, ri + 1, i)),
        )
    });
    div()
        .my(px(8.0))
        .rounded(px(Radius::SM))
        .bg(c.surface_1)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header)
        .children(rows)
        .into_any_element()
}

fn image_block(src: &str, alt: &str, r: &MdRender<'_>) -> AnyElement {
    let c = r.theme.colors;
    match r.image(src) {
        Some(path) => div()
            .my(px(8.0))
            .child(
                img(path)
                    .max_w_full()
                    .max_h(px(420.0))
                    .rounded(px(Radius::CONTROL)),
            )
            .into_any_element(),
        None => div()
            .my(px(6.0))
            .text_size(px(r.theme.typography.ui_size_md))
            .text_color(c.outline)
            .child(SharedString::from(format!("[imagen: {alt}]")))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use viewer_svc::markdown_blocks;

    #[test]
    fn code_blocks_are_numbered_in_document_order_including_nested_ones() {
        let md = "```rust\nfn a() {}\n```\n\ntext\n\n- item\n\n  ```json\n  {}\n  ```\n\n> ```toml\n> a = 1\n> ```\n";
        let blocks = markdown_blocks(md);
        let found = code_blocks(&blocks);
        let langs: Vec<_> = found.iter().map(|(i, l, _)| (*i, l.as_str())).collect();
        assert_eq!(langs, vec![(0, "rust"), (1, "json"), (2, "toml")]);
    }

    #[test]
    fn heading_sizes_shrink() {
        assert!(heading_size(1) > heading_size(2));
        assert!(heading_size(2) > heading_size(3));
        assert_eq!(heading_size(6), heading_size(5));
    }

    #[test]
    fn images_are_resolved_by_the_plan_not_by_the_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pic.png");
        std::fs::write(&path, b"png").unwrap();
        let blocks = markdown_blocks("![alt](pic.png)");

        let plan = MdPlan::build(&blocks, Some(dir.path().to_path_buf()));
        assert_eq!(plan.images, vec![Some(path.clone())]);

        // Once planned, the file disappearing must not go back to the disk: no `base_dir` at all.
        std::fs::remove_file(&path).unwrap();
        let highlights = HashMap::new();
        let r = MdRender::new(Theme::dark(), None, &highlights).for_block(&plan, 0, 0);
        assert_eq!(r.image("pic.png"), Some(path));
    }

    #[test]
    fn the_plan_splits_the_document_into_top_level_blocks() {
        let blocks = markdown_blocks("# T\n\npara *x*\n\n- a\n- b\n\n```\ncode\n```\n");
        let plan = MdPlan::build(&blocks, None);
        assert_eq!(plan.block_count(), blocks.len());
        assert_eq!(plan.seg_base[0], 0);
        assert_eq!(plan.segments.len(), 5, "title, paragraph, two items, one code line");

        let highlights = HashMap::new();
        for (ix, block) in blocks.iter().enumerate() {
            let r = MdRender::new(Theme::dark(), None, &highlights).for_block(&plan, ix, 0);
            drop(render_block(block, &r));
            let next = plan.seg_base.get(ix + 1).copied().unwrap_or(plan.segments.len());
            assert_eq!(
                plan.seg_base[ix] + r.seg_local.get(),
                next,
                "block {ix} covers its planned segments"
            );
            assert!(r.segs.borrow().is_empty(), "a preplanned block collects nothing");
        }
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use gpui::{AvailableSpace, Context, Render, TestAppContext, Window, size};
    use std::cell::RefCell;
    use std::rc::Rc;
    use viewer_svc::MdInline;

    fn avail(w: f32) -> gpui::Size<AvailableSpace> {
        size(AvailableSpace::Definite(px(w)), AvailableSpace::MinContent)
    }

    /// A flex-root block laid out bare (as the virtual list does): it sizes to its max-content
    /// width instead of the viewport — the regression this view had.
    fn flex_block() -> MdBlock {
        MdBlock::Table(MdTable {
            aligns: vec![MdAlign::None, MdAlign::None],
            header: vec![
                vec![MdInline::Text("ElementId".into())],
                vec![MdInline::Text("MSI".into())],
            ],
            rows: vec![vec![
                vec![MdInline::Text("Identidad estable".into())],
                vec![MdInline::Text("123".into())],
            ]],
        })
    }

    struct Probe {
        out: Rc<RefCell<Vec<(String, f32)>>>,
    }

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let highlights = HashMap::new();
            let theme = Theme::dark();
            let consts = 400.0;
            let mut record = |name: &str, el: &mut AnyElement| {
                let s = el.layout_as_root(avail(consts), window, cx);
                self.out
                    .borrow_mut()
                    .push((name.to_string(), f32::from(s.width)));
            };
            let mut raw = render_block(&flex_block(), &MdRender::new(theme, None, &highlights));
            record("raw", &mut raw);
            let mut row = block_row(&flex_block(), &MdRender::new(theme, None, &highlights));
            record("row", &mut row);
            div()
        }
    }

    #[gpui::test]
    async fn a_row_stretches_flex_blocks_to_the_viewport_width(cx: &mut TestAppContext) {
        let out = Rc::new(RefCell::new(Vec::new()));
        let sink = out.clone();
        let (_v, vcx) = ui_kit::testing::open_window(cx, move |_, _| Probe { out: sink });
        vcx.update(|_, _| {});
        let done = out.borrow().clone();
        let width = |name: &str| done.iter().find(|(n, _)| n == name).map(|(_, w)| *w);
        assert_ne!(
            width("raw"),
            Some(400.0),
            "a bare flex block does not fill the viewport"
        );
        assert_eq!(width("row"), Some(400.0), "the row fills the viewport");
    }
}
