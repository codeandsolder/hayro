use hayro_font::{FontCache, FontGlyph, hayro_cmap::BfString};
use hayro_syntax::object::{Dict, FromBytes};
use std::sync::Arc;

#[test]
fn explicit_width_slots_preserve_character_positions() {
    let dict = Dict::from_bytes(
        b"<< /Subtype /Type3 /FirstChar 65 /LastChar 69 /Widths [100 null 300 999 0 R 500] /MissingWidth 42 >>",
    )
    .unwrap();
    let font = FontCache::new()
        .font(&dict, &Arc::new(|_| None), &Arc::new(|_| None))
        .unwrap();
    for (code, expected) in [
        (64, 42.),
        (65, 100.),
        (66, 42.),
        (67, 300.),
        (68, 42.),
        (69, 500.),
        (70, 42.),
    ] {
        let FontGlyph::Type3(glyph) = font.glyph(font.map_code(code), code) else {
            panic!("expected a Type 3 glyph");
        };
        assert!(
            (glyph.advance_width() - expected).abs() < 0.001,
            "code {code}"
        );
    }
}

#[test]
fn width_ranges_are_limited_to_simple_font_codes() {
    for (dictionary, expected) in [
        (b"<< /Subtype /Type3 /FirstChar 9223372036854775807 /LastChar 9223372036854775807 /Widths [100] /MissingWidth 42 >>".as_slice(), 42.),
        (b"<< /Subtype /Type3 /FirstChar 255 /LastChar 9223372036854775807 /Widths [100 200] /MissingWidth 42 >>".as_slice(), 100.),
    ] {
        let dict = Dict::from_bytes(dictionary).unwrap();
        let font = FontCache::new()
            .font(&dict, &Arc::new(|_| None), &Arc::new(|_| None))
            .unwrap();
        let FontGlyph::Type3(glyph) = font.glyph(font.map_code(255), 255) else {
            panic!("expected a Type 3 glyph");
        };
        assert!((glyph.advance_width() - expected).abs() < 0.001);
    }
}

#[test]
fn differences_do_not_wrap_or_assign_invalid_codes() {
    let dict = Dict::from_bytes(b"<< /Subtype /Type3 /Encoding << /Differences [ /X 255 /A /Z 9223372036854775807 /Z -1 /Z /Y 65.5 /Z 65 /B 999 0 R /Z 67 /D ] >> >>").unwrap();
    let font = FontCache::new()
        .font(&dict, &Arc::new(|_| None), &Arc::new(|_| None))
        .unwrap();
    for (code, expected) in [
        (0, None),
        (255, Some('A')),
        (65, Some('B')),
        (66, None),
        (67, Some('D')),
    ] {
        let FontGlyph::Type3(glyph) = font.glyph(font.map_code(code), code) else {
            panic!("expected a Type 3 glyph");
        };
        assert_eq!(
            glyph.as_unicode(),
            expected.map(BfString::Char),
            "code {code}"
        );
    }
}
