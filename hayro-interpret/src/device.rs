use crate::font::GlyphRun;
use crate::x_object::soft_mask::SoftMask;
use crate::{BlendMode, ClipPath, FillRule, Image};
use crate::{DrawMode, DrawProps, ImageDrawProps};
use core::ops::Range;
use hayro_syntax::object::{Dict, ObjectIdentifier};
use kurbo::{BezPath, Rect, Shape};

/// The kind of interpreted content stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentKind {
    /// Concatenated page content streams.
    Page,
    /// Form `XObject` or appearance stream.
    Form,
    /// Annotation invocation.
    Annotation,
    /// Type 3 glyph program.
    Type3,
    /// Tiling pattern cell.
    Pattern,
}

/// Source of one interpreter invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentSource {
    /// Kind of content.
    pub kind: ContentKind,
    /// Object identity, if the content is indirect.
    pub object: Option<ObjectIdentifier>,
}

/// A position within a decoded content stream.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OperatorLocation {
    /// Zero-based instruction ordinal.
    pub index: usize,
    /// Decoded byte range, including operands.
    pub span: Range<usize>,
}

/// One invocation in the nesting path of a paint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContentFrame {
    /// Stream identity.
    pub source: ContentSource,
    /// Invocation number within the parent instruction, or at the root.
    pub invocation: usize,
    /// Current instruction, if any.
    pub operator: Option<OperatorLocation>,
}

/// Identifies a paint callback within a specific invocation of an instruction.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PaintAddress {
    /// Outer-to-inner invocation path.
    pub frames: Vec<ContentFrame>,
    /// Paint callback number within the innermost instruction.
    pub paint: usize,
}

/// Shared address tracking for inspecting and filtering the same callbacks.
#[derive(Default, Debug)]
pub struct ContentTrace {
    frames: Vec<ContentFrame>,
    counters: Vec<(usize, usize)>,
    root: usize,
}

impl ContentTrace {
    /// Begin an invocation.
    pub fn begin(&mut self, source: ContentSource) {
        let next = self
            .counters
            .last_mut()
            .map_or(&mut self.root, |(child, _)| child);
        let invocation = *next;
        *next += 1;
        self.frames.push(ContentFrame {
            source,
            invocation,
            operator: None,
        });
        self.counters.push((0, 0));
    }

    /// Record the current instruction.
    pub fn operator(&mut self, location: OperatorLocation) {
        if let Some(frame) = self.frames.last_mut() {
            frame.operator = Some(location);
        }
        if let Some(counters) = self.counters.last_mut() {
            *counters = (0, 0);
        }
    }

    /// End an invocation.
    pub fn end(&mut self) {
        self.frames.pop();
        self.counters.pop();
    }

    /// Return the current invocation path.
    pub fn frames(&self) -> &[ContentFrame] {
        &self.frames
    }

    /// Identify the next paint callback and advance its ordinal.
    pub fn paint(&mut self) -> PaintAddress {
        let paint = self.counters.last_mut().map_or(0, |(_, paint)| {
            let ordinal = *paint;
            *paint += 1;
            ordinal
        });
        PaintAddress {
            frames: self.frames.clone(),
            paint,
        }
    }
}

/// A trait for a device that can be used to process PDF drawing instructions.
pub trait Device<'a> {
    /// Enter an interpreted content invocation, with its exact decoded stream
    /// bytes where applicable. Annotation containers have no stream of their own.
    fn begin_content(&mut self, _source: ContentSource, _decoded: Option<&[u8]>) {}
    /// Record the instruction about to execute.
    fn content_operator(&mut self, _location: OperatorLocation) {}
    /// Leave the current content invocation.
    fn end_content(&mut self) {}
    /// Draw a path.
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode);
    /// Push a new clip path to the clip stack.
    fn push_clip_path(&mut self, clip_path: &ClipPath);
    /// Push a rectangular clip to the clip stack.
    fn push_clip_rect(&mut self, rect: &Rect) {
        self.push_clip_path(&ClipPath {
            path: rect.to_path(0.1),
            fill: FillRule::NonZero,
        });
    }
    /// Push a new transparency group to the blend stack.
    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        isolated: bool,
        knockout: bool,
    );
    /// Draw a run of positioned glyphs.
    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    );
    /// Draw an image.
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>);
    /// Pop the last clip path or clip rectangle from the clip stack.
    fn pop_clip(&mut self);
    /// Pop the last transparency group from the blend stack.
    fn pop_transparency_group(&mut self);
    /// Draw a rectangle directly, without going through the general path pipeline.
    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        self.draw_path(&rect.to_path(0.1), props, draw_mode);
    }
    /// Called at the start of a marked-content sequence with its tag and property list.
    fn begin_marked_content(&mut self, _tag: &[u8], _properties: Option<&Dict<'_>>) {}
    /// Called at the end of a marked content sequence (EMC).
    fn end_marked_content(&mut self) {}
}

/// A device that discards all drawing operations.
pub struct DummyDevice;

impl Device<'_> for DummyDevice {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'_>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'_>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, '_>, _: DrawProps<'_>, _: &DrawMode) {}
    fn draw_image(&mut self, _: Image<'_, '_>, _: ImageDrawProps<'_>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}
