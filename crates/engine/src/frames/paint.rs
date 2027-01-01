//! The frames for the rasterizer (ADR 0031 section 4): [`FrameSource`] gives
//! the paint crate the resources of a document, with the display lists of
//! its frames, without engine types in that crate.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use swb_dom::NodeId;
use swb_layout::Point;
use swb_paint::{DecodedImage, DisplayList, FrameContent, ImageRef, ImageSource, VectorCache};
use swb_style::Rgba;

use super::{FrameId, Frames};
use crate::resources::{Images, ShownImages};

/// The images of the document of frame `frame`, and its frames.
pub(crate) struct FrameSource<'a> {
    images: &'a Images,
    frames: &'a Frames,
    frame: FrameId,
}

impl<'a> FrameSource<'a> {
    /// The source of frame `frame`, whose document has `images`.
    pub(crate) fn new(images: &'a Images, frames: &'a Frames, frame: FrameId) -> Self {
        FrameSource {
            images,
            frames,
            frame,
        }
    }
}

impl ImageSource for FrameSource<'_> {
    fn image(&self, image: &ImageRef) -> Option<&DecodedImage> {
        self.images.image(image)
    }

    fn vector_cache(&self) -> Option<&VectorCache> {
        self.images.vector_cache()
    }

    fn raster_cache(&self) -> Option<&swb_paint::RasterCache> {
        self.images.raster_cache()
    }

    fn frame(&self, node: NodeId) -> Option<FrameContent<'_>> {
        let child = self.frames.by_container(self.frame, node)?;
        let record = self.frames.get(child)?;
        let doc = record.doc.as_deref()?;
        Some(FrameContent {
            list: doc.display_list.as_deref()?,
            ends: &doc.list_ends,
            scroll: doc.scroll,
            canvas: record.canvas,
            source: Box::new(FrameSource::new(&doc.images, self.frames, child)),
            generation: subtree_generation(self.frames, child),
        })
    }

    fn rounds_size(&self, image: &ImageRef) -> bool {
        self.images.rounds_size(image)
    }

    fn generation(&self, image: &ImageRef) -> u64 {
        self.images.generation(image)
    }

    fn shared(&self) -> Option<Box<dyn ImageSource + Sync + '_>> {
        let mut contents = HashMap::new();
        for id in self.frames.descendants_post_order(self.frame) {
            let Some(record) = self.frames.get(id) else {
                continue;
            };
            let (Some(parent), Some(node)) = (record.parent, record.container) else {
                continue;
            };
            let Some(doc) = record.doc.as_deref() else {
                continue;
            };
            let Some(list) = doc.display_list.as_deref() else {
                continue;
            };
            let content = SharedFrame {
                frame: id,
                list,
                ends: &doc.list_ends,
                scroll: doc.scroll,
                canvas: record.canvas,
                images: doc.images.shown(),
                generation: subtree_generation(self.frames, id),
            };
            contents.insert((parent, node), content);
        }
        Some(Box::new(SharedFrameSource {
            images: self.images.shown(),
            frame: self.frame,
            contents: Arc::new(contents),
        }))
    }
}

/// What a raster reads of a frame's document.
struct SharedFrame<'a> {
    frame: FrameId,
    list: &'a DisplayList,
    ends: &'a [usize],
    scroll: Point,
    canvas: Option<Rgba>,
    images: ShownImages<'a>,
    /// As [`FrameSource`] gives it: the key of a composited layer that the
    /// frame is in reads it.
    generation: u64,
}

/// [`FrameSource`] for the threads of one raster (ADR 0082): the frames
/// inside `frame`, looked up once before the threads start (a document holds
/// values of the JavaScript engine, which belong to one thread).
struct SharedFrameSource<'a> {
    images: ShownImages<'a>,
    frame: FrameId,
    /// By the frame and the `iframe` element in its document.
    contents: Arc<HashMap<(FrameId, NodeId), SharedFrame<'a>>>,
}

impl ImageSource for SharedFrameSource<'_> {
    fn image(&self, image: &ImageRef) -> Option<&DecodedImage> {
        self.images.image(image)
    }

    fn vector_cache(&self) -> Option<&VectorCache> {
        self.images.vector_cache()
    }

    fn raster_cache(&self) -> Option<&swb_paint::RasterCache> {
        self.images.raster_cache()
    }

    fn rounds_size(&self, image: &ImageRef) -> bool {
        self.images.rounds_size(image)
    }

    fn generation(&self, image: &ImageRef) -> u64 {
        self.images.generation(image)
    }

    fn frame(&self, node: NodeId) -> Option<FrameContent<'_>> {
        let content = self.contents.get(&(self.frame, node))?;
        Some(FrameContent {
            list: content.list,
            ends: content.ends,
            scroll: content.scroll,
            canvas: content.canvas,
            source: Box::new(SharedFrameSource {
                images: content.images,
                frame: content.frame,
                contents: Arc::clone(&self.contents),
            }),
            generation: content.generation,
        })
    }

    fn shared(&self) -> Option<Box<dyn ImageSource + Sync + '_>> {
        Some(Box::new(self))
    }
}

/// A number that changes when what the frame `frame` or a frame inside it
/// draws changes: the paint stamps of their documents, their viewports and
/// canvases (ADR 0044 section 18).
fn subtree_generation(frames: &Frames, frame: FrameId) -> u64 {
    let mut hasher = DefaultHasher::new();
    let mut ids = frames.descendants_post_order(frame);
    ids.push(frame);
    for id in ids {
        let Some(record) = frames.get(id) else {
            continue;
        };
        id.hash(&mut hasher);
        record.has_box.hash(&mut hasher);
        record.viewport.width.to_bits().hash(&mut hasher);
        record.viewport.height.to_bits().hash(&mut hasher);
        record.canvas.hash(&mut hasher);
        record
            .doc
            .as_deref()
            .map(crate::document::DocumentState::paint_generation)
            .hash(&mut hasher);
    }
    hasher.finish()
}
