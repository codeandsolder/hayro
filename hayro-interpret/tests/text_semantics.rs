//! Text rendering and deferred clipping behavior through real PDF content.

mod support;

use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, Paint, SoftMask,
    font::{Glyph, GlyphRun},
    interpret_page,
    kurbo::{Affine, BezPath, Rect, Shape},
};
use hayro_syntax::Pdf;
use support::{pdf, stream};

#[derive(Debug, PartialEq)]
struct ProgramPaint {
    bounds: Rect,
    color: [u8; 4],
}

#[derive(Default)]
struct Capture {
    programs: Vec<ProgramPaint>,
    outline_bounds: Vec<Rect>,
    invisible_codes: Vec<u32>,
    clips: Vec<(usize, BezPath)>,
}

impl<'a> Device<'a> for Capture {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
        let Paint::Color(color) = props.paint else {
            panic!("fixture unexpectedly selected a pattern");
        };
        self.programs.push(ProgramPaint {
            bounds: (props.transform * path.clone()).bounding_box(),
            color: color.to_rgba().to_rgba8(),
        });
    }

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        for glyph in run.glyphs() {
            if matches!(mode, DrawMode::Invisible) {
                self.invisible_codes.push(glyph.char_code());
                continue;
            }
            match &**glyph {
                Glyph::Outline(outline) => self
                    .outline_bounds
                    .push((props.transform * glyph.transform() * outline.outline()).bounding_box()),
                Glyph::Type3(program) => {
                    program.interpret(self, props.transform, glyph.transform(), &props.paint);
                }
            }
        }
    }

    fn push_clip_path(&mut self, clip: &ClipPath) {
        self.clips
            .push((self.outline_bounds.len(), clip.path.clone()));
    }

    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn pop_transparency_group(&mut self) {}
}

fn fixture(content: &[u8]) -> Pdf {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /T 5 0 R /F 8 0 R >> /XObject << /Nested 9 0 R >> >> >>".to_vec(),
        stream("", content),
        b"<< /Type /Font /Subtype /Type3 /FontBBox [0 0 7 11] /FontMatrix [0.125 0 0 0.125 0 0] /FirstChar 65 /LastChar 66 /Widths [7 9] /Encoding << /Differences [65 /A /B] >> /CharProcs << /A 6 0 R /B 7 0 R >> /Resources << >> >>".to_vec(),
        stream("", b"7 0 0 0 7 11 d1 0 0 7 11 re f"),
        stream("", b"9 0 d0 0 1 0 rg 0 0 7 11 re f"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /Font << /F 8 0 R >> >>", b"BT /F 10 Tf 7 Tr 100 100 Td (a) Tj"),
    ])
}

fn capture(content: &[u8]) -> Capture {
    let doc = fixture(content);
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 200.0, 200.0),
        &cache,
        doc.xref(),
        InterpreterSettings::default(),
    );
    let mut capture = Capture::default();
    interpret_page(&doc.pages()[0], &mut context, &mut capture);
    capture
}

#[test]
fn type3_programs_paint_once_with_nonstroking_color_in_every_visible_mode() {
    // Different inherited stroke/fill colors expose a wrong stroke-mode
    // dispatch. A colored glyph must still use its own color.
    let baseline = capture(b"0 0 1 rg 1 0 0 RG BT /T 10 Tf 0 Tr 10 20 Td (AB) Tj ET");
    assert_eq!(baseline.programs.len(), 2);
    assert_eq!(baseline.programs[0].color, [0, 0, 255, 255]);
    assert_eq!(baseline.programs[1].color, [0, 255, 0, 255]);
    assert_eq!(
        baseline.programs[0].bounds,
        Rect::new(10.0, 20.0, 18.75, 33.75)
    );
    assert_eq!(
        baseline.programs[1].bounds,
        Rect::new(18.75, 20.0, 27.5, 33.75)
    );
    for mode in 1..=7 {
        let input = format!("0 0 1 rg 1 0 0 RG BT /T 10 Tf {mode} Tr 10 20 Td (AB) Tj ET");
        let result = capture(input.as_bytes());
        assert!(result.clips.is_empty(), "mode {mode}");
        if mode == 3 {
            assert!(result.programs.is_empty());
            assert_eq!(result.invisible_codes, [65, 66]);
        } else {
            assert_eq!(result.programs, baseline.programs, "mode {mode}");
            assert!(result.invisible_codes.is_empty());
        }
    }
}

#[test]
fn text_clips_accumulate_in_paint_coordinates_and_survive_graphics_restore() {
    let result = capture(b"BT /F 10 Tf 4 Tr 1 0 0 1 10 20 Tm (a) Tj q 1 0 0 1 50 0 cm 1 0 0 1 10 20 Tm (a) Tj Q ET BT 0 Tr 1 0 0 1 100 100 Tm (a) Tj ET");
    assert_eq!(result.outline_bounds.len(), 3);
    assert_eq!(result.clips.len(), 1);
    let first = result.outline_bounds[0];
    let second = result.outline_bounds[1];
    assert!((second.x0 - first.x0 - 50.0).abs() < 1e-8);
    assert!((second.x1 - first.x1 - 50.0).abs() < 1e-8);
    let (paint_count, clip) = &result.clips[0];
    assert_eq!(*paint_count, 2, "text clipping must take effect at ET");
    assert_eq!(clip.bounding_box(), first.union(second));
}

#[test]
fn incomplete_nested_text_clip_cannot_escape_its_content_invocation() {
    // This malformed form ends inside BT. Its pending text clip must not
    // become a page clip at the caller's next ET.
    let result = capture(b"/Nested Do BT /F 10 Tf 0 Tr 10 20 Td (a) Tj ET");
    assert_eq!(result.clips.len(), 1, "only the form BBox clip");
    assert_eq!(
        result.clips[0].1.bounding_box(),
        Rect::new(0.0, 0.0, 200.0, 200.0)
    );
    assert_eq!(result.outline_bounds.len(), 1);
}

#[test]
fn empty_text_clip_does_not_change_the_current_clip() {
    let result = capture(b"BT /F 10 Tf 7 Tr 10 20 Td ( ) Tj ET BT 0 Tr 10 20 Td (a) Tj ET");
    assert!(result.clips.is_empty());
    assert_eq!(result.outline_bounds.len(), 1);
}
