//! The check-mode compare of two fragment trees: the first difference of a
//! tree that a shortcut made and a full layout, as a path of child indices
//! and what differs. [`FragmentTree::first_difference`] checks a paint-only
//! refresh (ADR 0044 section 9),
//! [`FragmentTree::first_layout_difference`] a layout with a store (ADR
//! 0080).

use std::sync::Arc;

use swb_style::ComputedStyle;

use crate::columns::{FlowInfo, Fragmentation};
use crate::fragment::{BoxFragment, Fragment, FragmentTree, TextFragment};
use crate::geom::Rect;

/// Which fields must be equal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Compare {
    /// What scripts, paint and hit testing read. Scrollable overflow compares
    /// within 0.01 px: the paint-only refresh adds up the extents again.
    Visible,
    /// Every field.
    All,
}

impl FragmentTree {
    /// The first difference between this tree and `other`, as a path of
    /// child indices and what differs; `None` if they are equal. The
    /// check mode of the engine compares the refreshed tree with a full
    /// layout. Scrollable overflow compares within 0.01 px: the refresh
    /// adds up the extents again.
    pub fn first_difference(&self, other: &FragmentTree) -> Option<String> {
        self.difference(other, Compare::Visible)
    }

    /// As [`FragmentTree::first_difference`], for all fields of all
    /// fragments and with exact numbers.
    pub fn first_layout_difference(&self, other: &FragmentTree) -> Option<String> {
        self.difference(other, Compare::All)
    }

    fn difference(&self, other: &FragmentTree, compare: Compare) -> Option<String> {
        let FragmentTree {
            root: _,
            top_layer: _,
            canvas_background,
            scroll_size,
            viewport_overflow,
            viewport_scrollbar_hidden,
            viewport_scrollbar_colors,
            viewport,
            scale,
        } = self;
        if *scroll_size != other.scroll_size {
            return Some(format!(
                "scroll size {scroll_size:?} against {:?}",
                other.scroll_size
            ));
        }
        if *viewport_overflow != other.viewport_overflow
            || *viewport_scrollbar_hidden != other.viewport_scrollbar_hidden
            || *viewport_scrollbar_colors != other.viewport_scrollbar_colors
            || *viewport != other.viewport
            || *scale != other.scale
        {
            return Some("the viewport state".to_owned());
        }
        match (canvas_background, &other.canvas_background) {
            (None, None) => {}
            (Some(a), Some(b)) if a.source == b.source => {
                if let Some(d) = style_difference(&a.style, &b.style) {
                    return Some(format!("canvas background style: {d}"));
                }
            }
            _ => return Some("the canvas background source".to_owned()),
        }
        let (a, b): (Vec<_>, Vec<_>) = (self.roots().collect(), other.roots().collect());
        if a.len() != b.len() || self.root.is_some() != other.root.is_some() {
            return Some(format!("{} roots against {}", a.len(), b.len()));
        }
        for (i, (x, y)) in a.into_iter().zip(b).enumerate() {
            if let Some(d) = box_difference(x, y, compare, &mut vec![i]) {
                return Some(d);
            }
        }
        None
    }
}

/// The first line that differs between the pretty debug output of two
/// values, with the lines before it as context.
fn debug_difference(a: &impl std::fmt::Debug, b: &impl std::fmt::Debug) -> String {
    let (a, b) = (format!("{a:#?}"), format!("{b:#?}"));
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let Some(at) = a.iter().zip(&b).position(|(x, y)| x != y) else {
        return format!("{} lines against {}", a.len(), b.len());
    };
    let context = a[at.saturating_sub(6)..at]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" / ");
    format!("{context} / {} -> {}", a[at].trim(), b[at].trim())
}

/// The first line that differs between the debug output of two styles,
/// or `None` if the styles are equal.
fn style_difference(a: &Arc<ComputedStyle>, b: &Arc<ComputedStyle>) -> Option<String> {
    if Arc::ptr_eq(a, b) || **a == **b {
        return None;
    }
    Some(debug_difference(&**a, &**b))
}

fn rect_near(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() < 0.01
        && (a.y - b.y).abs() < 0.01
        && (a.width - b.width).abs() < 0.01
        && (a.height - b.height).abs() < 0.01
}

fn overflow_near(a: Option<Rect>, b: Option<Rect>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => rect_near(a, b),
        _ => false,
    }
}

fn children_difference(
    a: &[Fragment],
    b: &[Fragment],
    what: &str,
    compare: Compare,
    path: &mut Vec<usize>,
) -> Option<String> {
    if a.len() != b.len() {
        return Some(format!("{path:?}: {} {what} against {}", a.len(), b.len()));
    }
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        path.push(i);
        let found = match (x, y) {
            (Fragment::Box(x), Fragment::Box(y)) => box_difference(x, y, compare, path),
            (Fragment::Text(x), Fragment::Text(y)) => text_difference(x, y, path),
            _ => Some(format!("{path:?}: a box against a text")),
        };
        path.pop();
        if found.is_some() {
            return found;
        }
    }
    None
}

fn box_difference(
    a: &BoxFragment,
    b: &BoxFragment,
    compare: Compare,
    path: &mut Vec<usize>,
) -> Option<String> {
    let BoxFragment {
        node,
        pseudo,
        style,
        border_rect,
        border,
        padding,
        content,
        children,
        first_baseline,
        last_baseline,
        is_inline,
        scrollable_overflow,
        overflow_base,
        in_positioned_inline,
        hanging_from,
        is_root,
        hidden,
        ellipsized,
        fragmentation,
        // They can be set without cause.
        marks: _,
    } = a;
    let all = compare == Compare::All;
    let found = if *node != b.node || *pseudo != b.pseudo {
        Some("the element".to_owned())
    } else if let Some(d) = style_difference(style, &b.style) {
        Some(format!("style: {d}"))
    } else if *border_rect != b.border_rect {
        Some(format!(
            "border box {border_rect:?} against {:?}",
            b.border_rect
        ))
    } else if *border != b.border || *padding != b.padding {
        Some("border or padding".to_owned())
    } else if *content != b.content {
        Some(format!(
            "content: {}",
            debug_difference(content, &b.content)
        ))
    } else if *first_baseline != b.first_baseline
        || *last_baseline != b.last_baseline
        || *is_inline != b.is_inline
        || *in_positioned_inline != b.in_positioned_inline
        || *hanging_from != b.hanging_from
        || *is_root != b.is_root
        || *ellipsized != b.ellipsized
    {
        Some("baselines or flags".to_owned())
    } else if a.slice() != b.slice()
        || a.column_rules() != b.column_rules()
        || all && !same_fragmentation(fragmentation.as_deref(), b.fragmentation.as_deref())
    {
        Some("columns".to_owned())
    } else if all && *overflow_base != b.overflow_base {
        Some("the base of the scrollable overflow".to_owned())
    } else if !if all {
        *scrollable_overflow == b.scrollable_overflow
    } else {
        overflow_near(*scrollable_overflow, b.scrollable_overflow)
    } {
        Some(format!(
            "scrollable overflow {scrollable_overflow:?} against {:?}",
            b.scrollable_overflow
        ))
    } else if hidden.is_some() != b.hidden.is_some() {
        Some("hidden contents".to_owned())
    } else {
        None
    };
    if let Some(what) = found {
        return Some(format!("{path:?} (node {node:?}): {what}"));
    }
    if let Some(d) = children_difference(children, &b.children, "children", compare, path) {
        return Some(d);
    }
    let (x, y) = (hidden.as_ref()?, b.hidden.as_ref()?);
    children_difference(x, y, "hidden children", compare, path)
}

/// True if two boxes have the same column data. Strips are not compared: they
/// are an input of the columns, whose boxes are.
fn same_fragmentation(a: Option<&Fragmentation>, b: Option<&Fragmentation>) -> bool {
    let (a, b) = match (a, b) {
        (None, None) => return true,
        (Some(a), Some(b)) => (a, b),
        _ => return false,
    };
    let Fragmentation { slice, rules, flow } = a;
    let same_flow = match (flow, &b.flow) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let FlowInfo {
                lines,
                height,
                shift,
                spanner,
                strip,
            } = a;
            *lines == b.lines
                && *height == b.height
                && *shift == b.shift
                && *spanner == b.spanner
                && strip.is_some() == b.strip.is_some()
        }
        _ => false,
    };
    *slice == b.slice && *rules == b.rules && same_flow
}

fn text_difference(a: &TextFragment, b: &TextFragment, path: &mut Vec<usize>) -> Option<String> {
    let TextFragment {
        node,
        style,
        rect,
        baseline,
        font,
        font_size,
        glyphs,
        text,
        carets,
        line_top,
        line_height,
        ellipsized,
    } = a;
    let found = if *node != b.node || *text != b.text {
        "the text".to_owned()
    } else if let Some(d) = style_difference(style, &b.style) {
        format!("style: {d}")
    } else if *rect != b.rect
        || *baseline != b.baseline
        || *font != b.font
        || *font_size != b.font_size
        || *glyphs != b.glyphs
        || *carets != b.carets
        || *line_top != b.line_top
        || *line_height != b.line_height
        || *ellipsized != b.ellipsized
    {
        "geometry or glyphs".to_owned()
    } else {
        return None;
    };
    Some(format!("{path:?} (text of node {node:?}): {found}"))
}
