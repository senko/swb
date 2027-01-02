//! The drawing commands of inline SVG content for a content box of a given
//! size: transforms composed into one matrix per shape, percentages
//! resolved, paints resolved to colors, clip paths resolved to regions. The
//! same pass gives the bounding boxes of the elements (for the box dump).
//!
//! Painting follows SVG 2 §13 (<https://svgwg.org/svg2-draft/painting.html>):
//! a shape fills, then strokes. `fill-opacity` and `stroke-opacity` apply
//! to each paint on its own; `opacity` applies to the shape or group as a
//! whole (a layer), except for a shape with only one paint, where it is
//! the same as multiplying the paint's alpha. Shapes with `visibility`
//! other than `visible` draw nothing; their descendants can.
//!
//! Percentages (SVG 2 §8.9, <https://svgwg.org/svg2-draft/coords.html#Units>)
//! refer to the width, the height or the normalized diagonal
//! (`sqrt((w² + h²) / 2)`) of the `viewBox` if there is one, else of the
//! content box. `transform` uses the view box as the reference box
//! (`transform-box: view-box`, the initial value) with its origin at the
//! origin of the user space.
//!
//! Bounding boxes (measured in Chromium 148, `tools/probes/inline-svg.json`,
//! cases `box-*`): the box of an element is its fill bounding box (curves
//! by their extrema, no stroke, no clip, no `visibility`) under the
//! element's full matrix. A group's box is its matrix applied to the union
//! of its children's boxes in the group's user space. Shapes that draw
//! nothing still have a box (a `rect` with a zero or negative size keeps
//! its position and a zero size), but only shapes with a real extent
//! take part in the union: a `rect`, `circle` or `ellipse` of size zero,
//! a path without data and an empty group do not; a path of one point and a
//! `line` do (also of length zero).

use std::collections::HashMap;
use std::sync::Arc;

use swb_dom::NodeId;
use swb_style::{
    ComputedStyle, FillRule, LengthPercentage, MixBlendMode, PointerEvents, Rgba, ShapeRendering,
    StrokeLinecap, StrokeLinejoin, SvgPaint, VectorEffect, Visibility,
};

use super::clip::{ClipEnv, ClipRegion, MAX_CLIP_SHAPES, rect_region, resolve};
use super::path::{self, SvgPath};
use super::text::{PlacedText, place};
use super::{
    Geometry, Group, GroupKind, Node, Shape, SvgContent, SymbolView, resolve_point,
    view_box_transform,
};
use crate::geom::{Matrix, Point, Rect, Size, clamp_length};
use crate::positioned::style_transform;

/// The stroke of a shape, in user units.
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    /// The stroke width (positive).
    pub width: f32,
    /// The line cap.
    pub cap: StrokeLinecap,
    /// The line join.
    pub join: StrokeLinejoin,
    /// The miter limit (at least 1).
    pub miter_limit: f32,
    /// The dash lengths (an even number, not all zero), or `None` for a
    /// solid stroke.
    pub dashes: Option<Arc<[f32]>>,
    /// The distance into the dash pattern at the start of the path.
    pub dash_offset: f32,
}

impl StrokeStyle {
    /// Multiplies the dash lengths and the offset by `scale`.
    fn scale_dashes(&mut self, scale: f32) {
        if let Some(dashes) = &self.dashes {
            self.dashes = Some(dashes.iter().map(|d| d * scale).collect());
        }
        self.dash_offset *= scale;
    }
}

/// What a shape reacts to at a point: its fill, its stroke, or both
/// (`pointer-events`, SVG 2 §16.4).
#[derive(Clone, Debug, PartialEq)]
pub struct HitShape {
    /// The shape element.
    pub node: NodeId,
    /// The path in user units.
    pub path: Arc<SvgPath>,
    /// From user units to the content box.
    pub transform: Matrix,
    /// The fill rule if the fill takes part.
    pub fill: Option<FillRule>,
    /// The stroke width in user units if the stroke takes part.
    pub stroke_width: Option<f32>,
}

/// One drawing command of SVG content.
#[derive(Clone, Debug, PartialEq)]
pub enum SvgDrawItem {
    /// Start a group that is composited with the opacity and the blend
    /// mode (`mix-blend-mode`).
    PushOpacity(f32, MixBlendMode),
    /// End the innermost opacity group.
    PopOpacity,
    /// Start clipping to a region.
    PushClip(ClipRegion),
    /// End the innermost clip.
    PopClip,
    /// Fill a path.
    Fill {
        /// The path in user units.
        path: Arc<SvgPath>,
        /// From user units to the content box (its top-left corner is the
        /// origin).
        transform: Matrix,
        /// The color, with `fill-opacity` (and a folded `opacity`).
        color: Rgba,
        /// The fill rule.
        rule: FillRule,
        /// False for `shape-rendering: optimizeSpeed` and `crispEdges`:
        /// the edges are not anti-aliased.
        anti_alias: bool,
    },
    /// Stroke a path.
    Stroke {
        /// The path in user units.
        path: Arc<SvgPath>,
        /// From user units to the content box.
        transform: Matrix,
        /// The color, with `stroke-opacity` (and a folded `opacity`).
        color: Rgba,
        /// The stroke in user units (the transform applies to it).
        stroke: Arc<StrokeStyle>,
        /// See `Fill`.
        anti_alias: bool,
    },
    /// The area of a shape that mouse events find (no pixels).
    Hit(Box<HitShape>),
}

/// The basis of percentages: the width and height of the SVG viewport and
/// its normalized diagonal.
#[derive(Clone, Copy, Default)]
pub(super) struct Viewport {
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) diagonal: f32,
}

/// The geometry of one shape for a viewport.
pub(super) struct ShapeGeometry {
    /// The path, if the shape draws.
    pub(super) path: Option<Arc<SvgPath>>,
    /// The fill bounding box (a point or a line for a degenerate shape).
    pub(super) bbox: Rect,
    /// True if the box takes part in the box of the parent group.
    pub(super) contributes: bool,
    /// For a `<text>`: its pieces placed in the viewport.
    pub(super) text: Option<Arc<PlacedText>>,
}

impl ShapeGeometry {
    /// A shape with this `path` (if it draws) and fill box, which takes part
    /// in the box of the parent group.
    fn shape(path: Option<Arc<SvgPath>>, bbox: Rect) -> Self {
        ShapeGeometry {
            path,
            bbox,
            contributes: true,
            text: None,
        }
    }

    /// A shape that draws nothing and does not take part in the box of the
    /// parent group; `bbox` is its box.
    fn nothing(bbox: Rect) -> Self {
        ShapeGeometry {
            path: None,
            bbox,
            contributes: false,
            text: None,
        }
    }
}

/// What the pass over the nodes found out about each node.
#[derive(Clone)]
struct Resolved {
    /// The element's own `transform` (the translation for the group of a
    /// `use`).
    own: Matrix,
    /// From the element's user space (after its own transform) to the
    /// content box.
    total: Matrix,
    /// The fill bounding box in the element's user space; for a group, the
    /// union of its children's boxes. `None` if there is none.
    bbox: Option<Rect>,
    /// The stroke bounding box in the element's user space: the fill box
    /// grown by half the stroke width of a shape that strokes (the reference
    /// box of the basic shapes of `clip-path`); for a group, the union of
    /// its children's.
    stroke_bbox: Option<Rect>,
    /// For a `use` element without content: where its box is.
    empty_offset: Option<Matrix>,
    /// For a shape.
    geometry: Option<Arc<ShapeGeometry>>,
    /// The basis of the percentages of the node and the reference box of
    /// its `transform`: those of the nearest viewport around it.
    viewport: Viewport,
    reference: Rect,
    /// For the instance of a `symbol`: the matrix of the space around the
    /// viewport and the viewport rectangle in it.
    view_rect: Option<(Matrix, Rect)>,
}

impl Resolved {
    fn none() -> Self {
        Resolved {
            own: Matrix::IDENTITY,
            total: Matrix::IDENTITY,
            bbox: None,
            stroke_bbox: None,
            empty_offset: None,
            geometry: None,
            viewport: Viewport::default(),
            reference: Rect::default(),
            view_rect: None,
        }
    }
}

/// A group that the pass over the nodes has not left yet.
struct Open {
    index: usize,
    /// The union so far of the children's boxes, in the group's user space.
    acc: Option<Rect>,
    /// The same for the stroke boxes.
    stroke_acc: Option<Rect>,
    /// The matrix of the group around it.
    outer: Matrix,
    /// The translation of the `use` element inside, once it is known.
    offset: Option<Matrix>,
    /// For the instance of a `symbol`: the viewport and reference box
    /// around it, which apply again after it.
    outer_space: Option<(Viewport, Rect)>,
}

/// The viewport, the matrix of the user space of the `<svg>` and the
/// reference box of `transform`.
#[derive(Clone, Copy)]
struct Space {
    base: Matrix,
    viewport: Viewport,
    reference: Rect,
}

impl SvgContent {
    /// True if an element of the content has a `mix-blend-mode`: the
    /// element blends with what the `<svg>` element's stacking context
    /// painted below it.
    pub fn has_blend(&self) -> bool {
        self.nodes.iter().any(|node| match node {
            Node::BeginGroup(group) => group.style.as_ref().is_some_and(|s| s.has_blend_mode()),
            Node::Shape(shape) => shape.style.has_blend_mode(),
            Node::EndGroup => false,
        })
    }

    /// A viewport with a width or height of 0 has no `viewBox` transform:
    /// the user space is the viewport's (measured in Chromium 148, with
    /// `viewBox` origins and `preserveAspectRatio` values; the max-width
    /// of 100% of a player icon in a box of width 0 makes such a viewport).
    /// The percentages still refer to the `viewBox` size (`svg-percent-zero`
    /// in `tools/probes/css-videojs-2c.json`).
    fn space(&self, size: Size) -> Space {
        let (base, reference) = match self.view_box {
            Some(vb) => {
                let base = if size.width > 0.0 && size.height > 0.0 {
                    view_box_transform(vb, self.preserve_aspect_ratio, size)
                } else {
                    Matrix::IDENTITY
                };
                (base, Size::new(vb.width, vb.height))
            }
            None => (Matrix::IDENTITY, size),
        };
        Space {
            base,
            viewport: Viewport {
                width: reference.width,
                height: reference.height,
                diagonal: f32::midpoint(reference.width.powi(2), reference.height.powi(2)).sqrt(),
            },
            reference: Rect::new(0.0, 0.0, reference.width, reference.height),
        }
    }

    /// The matrices, geometry and bounding box of every node, for a
    /// content box of `size`; one entry per node, in the same order.
    fn resolve(&self, space: &Space) -> Vec<Resolved> {
        let mut out: Vec<Resolved> = Vec::with_capacity(self.nodes.len());
        let mut open: Vec<Open> = Vec::new();
        let mut parent = space.base;
        // The viewport that applies at the node: the `<svg>` element's, or
        // that of the innermost symbol instance.
        let mut cur = *space;
        for node in &self.nodes {
            match node {
                Node::BeginGroup(group) => {
                    let (own, view) = group_transform(group, &cur);
                    let total = parent.multiply(&own);
                    let mut frame = Open {
                        index: out.len(),
                        acc: None,
                        stroke_acc: None,
                        outer: parent,
                        offset: None,
                        outer_space: None,
                    };
                    out.push(Resolved {
                        own,
                        total,
                        viewport: cur.viewport,
                        reference: cur.reference,
                        view_rect: view.as_ref().map(|v| (parent.multiply(&v.space), v.rect)),
                        ..Resolved::none()
                    });
                    if let Some(SymbolSpace {
                        viewport: inner, ..
                    }) = view
                    {
                        frame.outer_space = Some((cur.viewport, cur.reference));
                        cur.viewport = inner;
                        cur.reference = Rect::new(0.0, 0.0, inner.width, inner.height);
                    }
                    open.push(frame);
                    parent = total;
                }
                Node::EndGroup => {
                    out.push(Resolved::none());
                    let Some(frame) = open.pop() else {
                        continue;
                    };
                    parent = frame.outer;
                    if let Some((viewport, reference)) = frame.outer_space {
                        cur.viewport = viewport;
                        cur.reference = reference;
                    }
                    close_group(&mut out, &mut open, &frame, self);
                }
                Node::Shape(shape) => {
                    let own = own_transform(&Matrix::IDENTITY, &shape.style, cur.reference);
                    let total = parent.multiply(&own);
                    let geometry = match &shape.geometry {
                        Geometry::Text(block) => text_geometry(block, &shape.style, cur.viewport),
                        other => shape_geometry(other, cur.viewport),
                    };
                    let contribution = geometry.contributes.then(|| own.map_rect(&geometry.bbox));
                    let stroke_bbox = stroke_box(&shape.style, cur.viewport, geometry.bbox);
                    let stroke_contribution =
                        geometry.contributes.then(|| own.map_rect(&stroke_bbox));
                    if let Some(top) = open.last_mut() {
                        top.acc = union(top.acc, contribution);
                        top.stroke_acc = union(top.stroke_acc, stroke_contribution);
                    }
                    out.push(Resolved {
                        own,
                        total,
                        bbox: Some(geometry.bbox),
                        stroke_bbox: Some(stroke_bbox),
                        geometry: Some(Arc::new(geometry)),
                        viewport: cur.viewport,
                        reference: cur.reference,
                        ..Resolved::none()
                    });
                }
            }
        }
        out
    }

    /// The drawing commands of the content for a content box of `size`,
    /// appended to `out`. Groups are balanced.
    pub fn draw(&self, size: Size, out: &mut Vec<SvgDrawItem>) {
        let space = self.space(size);
        let resolved = self.resolve(&space);
        let mut shapes_left = MAX_CLIP_SHAPES;
        let mut warned = false;
        let mut env = ClipEnv {
            viewport: space.viewport,
            reference: space.reference,
            shapes_left: &mut shapes_left,
            warned: &mut warned,
        };
        // Whether each open group pushed a layer, how many clips it pushed,
        // and the opacity that applied to the paints before it.
        let mut stack: Vec<(bool, usize, f32)> = Vec::new();
        // The opacity of the groups without a layer, which multiplies the
        // alpha of each paint.
        let mut folded = 1.0_f32;
        for (node, r) in self.nodes.iter().zip(&resolved) {
            env.viewport = r.viewport;
            env.reference = r.reference;
            match node {
                Node::BeginGroup(group) => {
                    let mut clips = usize::from(push_clip(group.clip.as_deref(), r, &mut env, out));
                    if let Some(region) = view_clip(group, r) {
                        out.push(SvgDrawItem::PushClip(region));
                        clips += 1;
                    }
                    let opacity = group.style.as_ref().map_or(1.0, |s| s.opacity);
                    let blend = group
                        .style
                        .as_ref()
                        .map_or(MixBlendMode::Normal, |s| s.mix_blend_mode);
                    let layer = group.layer && (opacity < 1.0 || blend != MixBlendMode::Normal);
                    stack.push((layer, clips, folded));
                    if layer {
                        out.push(SvgDrawItem::PushOpacity(opacity, blend));
                    } else if opacity < 1.0 {
                        folded *= opacity.max(0.0);
                    }
                }
                Node::EndGroup => {
                    if let Some((layer, clips, outer_folded)) = stack.pop() {
                        folded = outer_folded;
                        if layer {
                            out.push(SvgDrawItem::PopOpacity);
                        }
                        out.extend((0..clips).map(|_| SvgDrawItem::PopClip));
                    }
                }
                Node::Shape(shape) => {
                    let clipped = push_clip(shape.clip.as_deref(), r, &mut env, out);
                    draw_shape(shape, r, folded, out);
                    if clipped {
                        out.push(SvgDrawItem::PopClip);
                    }
                }
            }
        }
        while let Some((layer, clips, _)) = stack.pop() {
            if layer {
                out.push(SvgDrawItem::PopOpacity);
            }
            out.extend((0..clips).map(|_| SvgDrawItem::PopClip));
        }
    }

    /// The bounding box of every element of the `<svg>` that has a box in
    /// Chromium (`g`, `a`, `use` and the shapes; not the elements in a
    /// copy that a `use` draws), in the coordinates of the content box of
    /// size `size`, for the box dump.
    pub fn element_boxes(&self, size: Size) -> Vec<(NodeId, Rect)> {
        let space = self.space(size);
        let resolved = self.resolve(&space);
        let mut boxes = Vec::new();
        for (node, r) in self.nodes.iter().zip(&resolved) {
            let Some(id) = element_of(node) else {
                continue;
            };
            let local = r.bbox.unwrap_or_else(|| {
                r.empty_offset
                    .map_or_else(Rect::default, |m| m.map_rect(&Rect::default()))
            });
            boxes.push((id, r.total.map_rect(&local)));
        }
        boxes
    }

    /// The elements of [`SvgContent::element_boxes`], without the boxes.
    pub(crate) fn nodes_with_boxes(&self) -> impl Iterator<Item = NodeId> {
        self.nodes.iter().filter_map(element_of)
    }

    /// For scripts (`getBBox`, `getTotalLength`): for each element that
    /// draws here, the fill bounding box in its user space (without its own
    /// transform) and, for a shape, the length of its path; under `None`,
    /// the box of the content in the user space of the `<svg>`. One call
    /// serves all the elements of the `<svg>`, so a script that asks for
    /// many of them resolves the content once.
    pub fn script_geometry(&self, size: Size) -> HashMap<Option<NodeId>, (Rect, f32)> {
        let space = self.space(size);
        let resolved = self.resolve(&space);
        let mut all = HashMap::new();
        // The union of the top-level boxes.
        let mut depth = 0_usize;
        let mut union_box: Option<Rect> = None;
        for (n, r) in self.nodes.iter().zip(&resolved) {
            let id = match n {
                Node::BeginGroup(group) => {
                    if depth == 0 {
                        union_box = union(union_box, r.bbox.map(|b| r.own.map_rect(&b)));
                    }
                    depth += 1;
                    group.node
                }
                Node::EndGroup => {
                    depth = depth.saturating_sub(1);
                    None
                }
                Node::Shape(shape) => {
                    let contributes = r.geometry.as_ref().is_some_and(|g| g.contributes);
                    if depth == 0 && contributes {
                        union_box = union(union_box, r.bbox.map(|b| r.own.map_rect(&b)));
                    }
                    shape.node
                }
            };
            if let Some(id) = id {
                let length = r
                    .geometry
                    .as_ref()
                    .and_then(|g| g.path.as_ref())
                    .map_or(0.0, |p| p.length());
                // The first entry of an element wins.
                all.entry(Some(id))
                    .or_insert((r.bbox.unwrap_or_default(), length));
            }
        }
        all.insert(None, (union_box.unwrap_or_default(), 0.0));
        all
    }
}

/// The element that a node of the content belongs to: none for the end of a
/// group and for the copies that a `use` draws.
fn element_of(node: &Node) -> Option<NodeId> {
    match node {
        Node::BeginGroup(group) => group.node,
        Node::Shape(shape) => shape.node,
        Node::EndGroup => None,
    }
}

/// Ends the group `frame`: stores its box and adds it to the group around.
fn close_group(out: &mut [Resolved], open: &mut [Open], frame: &Open, content: &SvgContent) {
    let Some(Node::BeginGroup(group)) = content.nodes.get(frame.index) else {
        return;
    };
    let Some(r) = out.get_mut(frame.index) else {
        return;
    };
    r.bbox = frame.acc;
    r.stroke_bbox = frame.stroke_acc;
    r.empty_offset = frame.offset;
    let Some(top) = open.last_mut() else {
        return;
    };
    // The translation group of a `use` tells the `use` where it is.
    if matches!(group.kind, GroupKind::UseOffset(_)) {
        top.offset = Some(r.own);
    }
    if let Some(b) = r.bbox {
        top.acc = union(top.acc, Some(r.own.map_rect(&b)));
    }
    if let Some(b) = r.stroke_bbox {
        top.stroke_acc = union(top.stroke_acc, Some(r.own.map_rect(&b)));
    }
}

/// The fill box `bbox` of a shape grown by half its stroke width, if it
/// strokes. (The exact stroke box of a slanted line is tighter at its
/// ends; a rectangle's is exact.)
fn stroke_box(style: &ComputedStyle, viewport: Viewport, bbox: Rect) -> Rect {
    let strokes = style.stroke.used_color(style.color).is_some();
    match stroke_style(style, viewport).filter(|_| strokes) {
        Some(s) => {
            let half = s.width / 2.0;
            Rect::new(
                bbox.x - half,
                bbox.y - half,
                bbox.width + s.width,
                bbox.height + s.width,
            )
        }
        None => bbox,
    }
}

fn union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(&b)),
        (a, b) => a.or(b),
    }
}

/// The viewport of a symbol instance, from [`symbol_transform`].
struct SymbolSpace {
    /// The matrix of the space of the viewport, in the space around the
    /// group: the `transform` of the symbol, then the translation by its
    /// `x` and `y`.
    space: Matrix,
    /// The viewport rectangle at the origin of that space.
    rect: Rect,
    /// The viewport that the content sees.
    viewport: Viewport,
}

/// The matrix of a group's own `transform`, or the translation of a
/// `use` element, or the `transform`, position and `viewBox` transform of
/// a symbol instance; for the last, also its [`SymbolSpace`].
fn group_transform(group: &Group, space: &Space) -> (Matrix, Option<SymbolSpace>) {
    match &group.kind {
        GroupKind::UseOffset((x, y)) => {
            let m = Matrix::translate(
                x.resolve(space.viewport.width),
                y.resolve(space.viewport.height),
            );
            return (m, None);
        }
        GroupKind::Symbol(view) => {
            let transform = group
                .style
                .as_ref()
                .map(|style| own_transform(&Matrix::IDENTITY, style, space.reference));
            return symbol_transform(view, transform.unwrap_or(Matrix::IDENTITY), space);
        }
        GroupKind::Plain => {}
    }
    let m = match &group.style {
        Some(style) => own_transform(&Matrix::IDENTITY, style, space.reference),
        None => Matrix::IDENTITY,
    };
    (m, None)
}

/// The viewport of a symbol instance: its rectangle at the origin of the
/// space that the `transform` of the symbol and its `x` and `y` make, the
/// `viewBox` transform into it, and the viewport that the content sees:
/// the `viewBox` size, else the viewport size (SVG 2 §8.2, §8.9). Chromium
/// applies the `transform` of the symbol and shifts the viewport by `x` and
/// `y` (measured, `tools/probes/svg-symbol.json`, cases `sym-xy-*`,
/// `sym-transform-*`).
fn symbol_transform(
    view: &SymbolView,
    transform: Matrix,
    space: &Space,
) -> (Matrix, Option<SymbolSpace>) {
    let width = clamp_length(view.width.resolve(space.viewport.width));
    let height = clamp_length(view.height.resolve(space.viewport.height));
    let rect = Rect::new(0.0, 0.0, width, height);
    let shift = Matrix::translate(
        view.x.resolve(space.viewport.width),
        view.y.resolve(space.viewport.height),
    );
    let placed = transform.multiply(&shift);
    let (m, inner) = match view.view_box {
        Some(vb) if width > 0.0 && height > 0.0 => (
            view_box_transform(vb, view.preserve_aspect_ratio, Size::new(width, height)),
            (vb.width, vb.height),
        ),
        _ => (Matrix::IDENTITY, (width, height)),
    };
    let viewport = Viewport {
        width: inner.0,
        height: inner.1,
        diagonal: f32::midpoint(inner.0.powi(2), inner.1.powi(2)).sqrt(),
    };
    (
        placed.multiply(&m),
        Some(SymbolSpace {
            space: placed,
            rect,
            viewport,
        }),
    )
}

/// The clip to the viewport of a symbol instance: the viewport rectangle if
/// the content is clipped; an empty one hides the content whatever the
/// `overflow` (a size of zero disables rendering, SVG 2 §5.6).
fn view_clip(group: &Group, r: &Resolved) -> Option<ClipRegion> {
    let GroupKind::Symbol(view) = &group.kind else {
        return None;
    };
    let (matrix, rect) = r.view_rect.as_ref()?;
    let empty = !(rect.width > 0.0 && rect.height > 0.0);
    (view.clip || empty).then(|| rect_region(matrix, *rect))
}

/// Resolves the clip path of the node with `r` and pushes the command;
/// true if it pushed one.
fn push_clip(
    clip: Option<&super::ClipDef>,
    r: &Resolved,
    env: &mut ClipEnv<'_>,
    out: &mut Vec<SvgDrawItem>,
) -> bool {
    let Some(region) = clip.and_then(|c| resolve(c, &r.total, (r.bbox, r.stroke_bbox), env, 0))
    else {
        return false;
    };
    out.push(SvgDrawItem::PushClip(region));
    true
}

/// `outer` followed by the element's own `transform`.
fn own_transform(outer: &Matrix, style: &ComputedStyle, reference: Rect) -> Matrix {
    if style.transform.is_empty() {
        *outer
    } else {
        outer.multiply(&style_transform(style, reference))
    }
}

/// A path to paint with its transform and style: the path of a shape, or a
/// piece of a text.
struct Part {
    path: Arc<SvgPath>,
    transform: Matrix,
    style: Arc<ComputedStyle>,
}

/// What `shape` paints: its path, or the pieces of its text.
fn parts_of(shape: &Shape, geometry: &ShapeGeometry, total: Matrix) -> Vec<Part> {
    if let Some(text) = &geometry.text {
        return text
            .pieces
            .iter()
            .filter_map(|piece| {
                Some(Part {
                    path: Arc::clone(piece.path.as_ref()?),
                    transform: total.multiply(&Matrix::translate(piece.offset.x, piece.offset.y)),
                    style: Arc::clone(&piece.style),
                })
            })
            .collect();
    }
    geometry
        .path
        .iter()
        .map(|path| Part {
            path: Arc::clone(path),
            transform: total,
            style: Arc::clone(&shape.style),
        })
        .collect()
}

/// The fill color of `style` with `fill-opacity`, if it fills.
fn fill_color(style: &ComputedStyle) -> Option<Rgba> {
    style
        .fill
        .used_color(style.color)
        .map(|c| with_alpha(c, style.fill_opacity))
        .filter(|c| !c.is_transparent())
}

/// The stroke color of `style` with `stroke-opacity` and its stroke, if it
/// strokes.
fn stroke_of(style: &ComputedStyle, viewport: Viewport) -> Option<(Rgba, StrokeStyle)> {
    stroke_style(style, viewport).and_then(|s| {
        style
            .stroke
            .used_color(style.color)
            .map(|c| (with_alpha(c, style.stroke_opacity), s))
            .filter(|(c, _)| !c.is_transparent())
    })
}

/// The commands of one shape.
///
/// `folded` is the opacity of the enclosing groups that have no layer.
fn draw_shape(shape: &Shape, r: &Resolved, folded: f32, out: &mut Vec<SvgDrawItem>) {
    let viewport = r.viewport;
    let style = &shape.style;
    let Some(geometry) = r.geometry.as_ref() else {
        return;
    };
    let hit_path = match &geometry.text {
        Some(text) => text.hit.as_ref(),
        None => geometry.path.as_ref(),
    };
    let Some(hit_path) = hit_path else {
        return;
    };
    if let Some(node) = shape.node.or(shape.hit) {
        hit_shape(node, style, hit_path, r.total, viewport, out);
    }
    let parts = parts_of(shape, geometry, r.total);
    let anti_alias = !matches!(
        style.shape_rendering,
        ShapeRendering::OptimizeSpeed | ShapeRendering::CrispEdges
    );
    let opacity = style.opacity;
    // With one paint, the opacity multiplies its alpha; with two, the
    // shape is a group. A shape with a `mix-blend-mode` is a group too. A
    // text is a group whenever it is translucent: its pieces can have
    // their own paints and its glyphs can overlap.
    let blend = style.mix_blend_mode;
    let two = opacity < 1.0
        && (geometry.text.is_some()
            || fill_color(style).is_some() && stroke_of(style, viewport).is_some());
    let layer = shape.layered && (two || blend != MixBlendMode::Normal);
    let paint_opacity = if layer { folded } else { opacity * folded };
    let mut inner = Vec::new();
    for part in &parts {
        paint_part(
            &mut inner,
            part,
            shape,
            viewport,
            (paint_opacity, anti_alias),
        );
    }
    if inner.is_empty() {
        return;
    }
    if layer {
        out.push(SvgDrawItem::PushOpacity(opacity, blend));
    }
    out.append(&mut inner);
    if layer {
        out.push(SvgDrawItem::PopOpacity);
    }
}

/// The fill and the stroke of one part, with `paint_opacity` folded into
/// the alpha.
fn paint_part(
    out: &mut Vec<SvgDrawItem>,
    part: &Part,
    shape: &Shape,
    viewport: Viewport,
    (paint_opacity, anti_alias): (f32, bool),
) {
    let style = &part.style;
    if style.visibility != Visibility::Visible {
        return;
    }
    let fold = |c: Rgba| with_alpha(c, paint_opacity);
    if let Some(color) = fill_color(style).map(fold) {
        out.push(SvgDrawItem::Fill {
            path: Arc::clone(&part.path),
            transform: part.transform,
            color,
            rule: style.fill_rule,
            anti_alias,
        });
    }
    let Some((color, mut stroke)) = stroke_of(style, viewport) else {
        return;
    };
    if let Some(scale) = dash_scale(shape.path_length, &part.path) {
        stroke.scale_dashes(scale);
    }
    let (path, transform) = if style.vector_effect == VectorEffect::NonScalingStroke {
        // The stroke is made in the space of the content box (SVG 2
        // §13.8): the path goes there, and the width and dashes stay.
        match part.path.transformed(&part.transform) {
            Some(path) => (Arc::new(path), Matrix::IDENTITY),
            None => return,
        }
    } else {
        (Arc::clone(&part.path), part.transform)
    };
    out.push(SvgDrawItem::Stroke {
        path,
        transform,
        color: fold(color),
        stroke: Arc::new(stroke),
        anti_alias,
    });
}

/// The factor that `pathLength` gives to the dash lengths and the offset: the
/// length of the path over the author's length (SVG 2 §8.9.2).
fn dash_scale(path_length: Option<f32>, path: &SvgPath) -> Option<f32> {
    let author = path_length?;
    let length = path.length();
    let scale = length / author;
    (length > 0.0 && scale.is_finite() && scale > 0.0).then_some(scale)
}

/// The hit command of a shape element, if `pointer-events` lets its fill
/// or stroke take part (SVG 2 §16.4).
fn hit_shape(
    node: NodeId,
    style: &ComputedStyle,
    path: &Arc<SvgPath>,
    transform: Matrix,
    viewport: Viewport,
    out: &mut Vec<SvgDrawItem>,
) {
    let visible = style.visibility == Visibility::Visible;
    let fill_painted = !matches!(style.fill, SvgPaint::None);
    let stroke_painted = !matches!(style.stroke, SvgPaint::None);
    let (fill, stroke) = match style.pointer_events {
        // An element that a modal dialog makes inert gets no hit either.
        _ if style.modal_inert => (false, false),
        PointerEvents::None => (false, false),
        PointerEvents::Auto | PointerEvents::VisiblePainted => {
            (visible && fill_painted, visible && stroke_painted)
        }
        PointerEvents::VisibleFill => (visible, false),
        PointerEvents::VisibleStroke => (false, visible),
        PointerEvents::Visible => (visible, visible),
        PointerEvents::Painted => (fill_painted, stroke_painted),
        PointerEvents::Fill => (true, false),
        PointerEvents::Stroke => (false, true),
        PointerEvents::All => (true, true),
    };
    let stroke_width = stroke
        .then(|| style.stroke_width.resolve(viewport.diagonal))
        .filter(|w| *w > 0.0 && w.is_finite());
    if !fill && stroke_width.is_none() {
        return;
    }
    out.push(SvgDrawItem::Hit(Box::new(HitShape {
        node,
        path: Arc::clone(path),
        transform,
        fill: fill.then_some(style.fill_rule),
        stroke_width,
    })));
}

/// `color` with its alpha multiplied by `alpha`.
fn with_alpha(color: Rgba, alpha: f32) -> Rgba {
    if alpha >= 1.0 {
        return color;
    }
    Rgba {
        a: (f32::from(color.a) * alpha.max(0.0)).round() as u8,
        ..color
    }
}

/// The stroke of `style`, or `None` if its width is 0.
fn stroke_style(style: &ComputedStyle, viewport: Viewport) -> Option<StrokeStyle> {
    let width = style.stroke_width.resolve(viewport.diagonal);
    if !(width > 0.0 && width.is_finite()) {
        return None;
    }
    Some(StrokeStyle {
        width,
        cap: style.stroke_linecap,
        join: style.stroke_linejoin,
        miter_limit: style.stroke_miterlimit.max(1.0),
        dashes: dashes(&style.stroke_dasharray, viewport.diagonal),
        dash_offset: style.stroke_dashoffset.resolve(viewport.diagonal),
    })
    .filter(|s| s.dash_offset.is_finite())
}

/// The dash lengths of a `stroke-dasharray`, repeated to an even count
/// (SVG 2 §13.5.7); `None` for a solid stroke (`none`, or all zero).
fn dashes(array: &[LengthPercentage], diagonal: f32) -> Option<Arc<[f32]>> {
    let values: Vec<f32> = array.iter().map(|v| v.resolve(diagonal).max(0.0)).collect();
    let sum: f32 = values.iter().sum();
    if !(sum > 0.0 && sum.is_finite()) {
        return None;
    }
    let repeat = if values.len() % 2 == 1 { 2 } else { 1 };
    Some(
        values
            .iter()
            .cycle()
            .take(values.len() * repeat)
            .copied()
            .collect(),
    )
}

/// The places of the pieces of a `<text>` with `style` and the box of the
/// text, for a viewport.
fn text_geometry(
    block: &super::text::TextBlock,
    style: &ComputedStyle,
    viewport: Viewport,
) -> ShapeGeometry {
    let placed = place(block, style, viewport);
    ShapeGeometry {
        path: None,
        bbox: placed.bbox.unwrap_or_default(),
        contributes: placed.bbox.is_some(),
        text: placed.bbox.is_some().then(|| Arc::new(placed)),
    }
}

/// The path and the bounding box of a shape, for a viewport.
pub(super) fn shape_geometry(geometry: &Geometry, viewport: Viewport) -> ShapeGeometry {
    let size = (viewport.width, viewport.height);
    // Basic shapes have at most 10 segments; their count was charged to
    // the document when the content was built.
    let mut budget = 16;
    let point_box = |p: Point| Rect::new(p.x, p.y, 0.0, 0.0);
    let finite = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    match geometry {
        Geometry::Path(p) => {
            ShapeGeometry::shape(Some(Arc::clone(p)), p.fill_bounds().unwrap_or_default())
        }
        Geometry::Point(Some(p)) => ShapeGeometry::shape(None, point_box(*p)),
        // The pieces of a text are placed by `text_geometry`.
        Geometry::Text(_) | Geometry::Point(None) => ShapeGeometry::nothing(Rect::default()),
        Geometry::Rect {
            x,
            y,
            width,
            height,
            rx,
            ry,
        } => {
            let origin = resolve_point(x, y, size);
            let corner = resolve_point(width, height, size);
            let (w, h) = (finite(corner.x), finite(corner.y));
            let bbox = Rect::new(origin.x, origin.y, w, h);
            if !(w > 0.0 && h > 0.0) {
                return ShapeGeometry::nothing(bbox);
            }
            // SVG 2 §10.2: `auto` takes the other radius; both are
            // clamped to half the size.
            let (rx, ry) = radii(rx.as_ref(), ry.as_ref(), viewport);
            let (rx, ry) = (rx.min(w / 2.0), ry.min(h / 2.0));
            ShapeGeometry::shape(
                path::rect_path(bbox, rx, ry, &mut budget).map(Arc::new),
                bbox,
            )
        }
        Geometry::Circle { cx, cy, r } => {
            let c = resolve_point(cx, cy, size);
            let r = finite(r.resolve(viewport.diagonal));
            ellipse(c, r, r, &mut budget)
        }
        Geometry::Ellipse { cx, cy, rx, ry } => {
            let c = resolve_point(cx, cy, size);
            let (rx, ry) = radii(rx.as_ref(), ry.as_ref(), viewport);
            ellipse(c, finite(rx), finite(ry), &mut budget)
        }
        Geometry::Line { x1, y1, x2, y2 } => {
            let from = resolve_point(x1, y1, size);
            let to = resolve_point(x2, y2, size);
            let bbox = Rect::new(
                from.x.min(to.x),
                from.y.min(to.y),
                (to.x - from.x).abs(),
                (to.y - from.y).abs(),
            );
            ShapeGeometry::shape(path::line_path(from, to, &mut budget).map(Arc::new), bbox)
        }
    }
}

/// The resolved radii `rx`, `ry` of a `rect` or `ellipse`: `auto` takes
/// the other radius, both `auto` give 0 (SVG 2 §10.2).
fn radii(
    rx: Option<&LengthPercentage>,
    ry: Option<&LengthPercentage>,
    viewport: Viewport,
) -> (f32, f32) {
    let rx = rx.map(|v| v.resolve(viewport.width));
    let ry = ry.map(|v| v.resolve(viewport.height));
    match (rx, ry) {
        (Some(rx), Some(ry)) => (rx, ry),
        (Some(r), None) | (None, Some(r)) => (r, r),
        (None, None) => (0.0, 0.0),
    }
}

/// An ellipse (or circle) of radii `rx`, `ry` (not negative) around `c`.
fn ellipse(c: Point, rx: f32, ry: f32, budget: &mut usize) -> ShapeGeometry {
    let bbox = Rect::new(c.x - rx, c.y - ry, 2.0 * rx, 2.0 * ry);
    if !(rx > 0.0 && ry > 0.0) {
        return ShapeGeometry::nothing(Rect::new(c.x, c.y, 0.0, 0.0));
    }
    ShapeGeometry::shape(
        path::ellipse_path(c.x, c.y, rx, ry, budget).map(Arc::new),
        bbox,
    )
}
