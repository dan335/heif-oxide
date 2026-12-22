//! YUV→RGB conversion tests against hand-computed reference values.

use super::*;

/// Flat 4:2:0 image helper: every luma sample `y`, every chroma sample
/// `u`/`v`.
fn flat(width: usize, height: usize, bit_depth: u8, y: u16, u: u16, v: u16) -> YuvImage {
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    YuvImage {
        width,
        height,
        bit_depth,
        chroma_bit_depth: bit_depth,
        chroma_shift_w: 1,
        chroma_shift_h: 1,
        monochrome: false,
        y: vec![y; width * height],
        u: vec![u; cw * ch],
        v: vec![v; cw * ch],
    }
}

/// Flat 4:4:4 image helper: chroma planes at full resolution.
fn flat_444(width: usize, height: usize, bit_depth: u8, y: u16, u: u16, v: u16) -> YuvImage {
    YuvImage {
        width,
        height,
        bit_depth,
        chroma_bit_depth: bit_depth,
        chroma_shift_w: 0,
        chroma_shift_h: 0,
        monochrome: false,
        y: vec![y; width * height],
        u: vec![u; width * height],
        v: vec![v; width * height],
    }
}

/// Flat monochrome (4:0:0) image helper: luma only.
fn flat_mono(width: usize, height: usize, bit_depth: u8, y: u16) -> YuvImage {
    YuvImage {
        width,
        height,
        bit_depth,
        chroma_bit_depth: bit_depth,
        chroma_shift_w: 0,
        chroma_shift_h: 0,
        monochrome: true,
        y: vec![y; width * height],
        u: Vec::new(),
        v: Vec::new(),
    }
}

fn as_rgb8(buf: RgbBuffer) -> Vec<u8> {
    match buf {
        RgbBuffer::Rgb8(v) => v,
        RgbBuffer::Rgb16(_) => panic!("expected 8-bit output"),
    }
}

fn assert_flat_rgb(buf: &[u8], expected: [u8; 3], tolerance: i16) {
    for px in buf.as_chunks::<3>().0 {
        for c in 0..3 {
            let diff = (px[c] as i16 - expected[c] as i16).abs();
            assert!(
                diff <= tolerance,
                "pixel {:?} != expected {:?}",
                &px[..3],
                expected
            );
        }
    }
}

/// Limited-range mid gray: Y=128 → (128-16)/219 = 0.51142 → 130.
#[test]
fn limited_range_gray() {
    let img = flat(4, 4, 8, 128, 128, 128);
    let nclx = Nclx {
        matrix: 6,
        full_range: false,
        ..Nclx::default()
    };
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx)), [130, 130, 130], 1);
}

/// Full-range gray passes through numerically: Y=128 → 128.
#[test]
fn full_range_gray() {
    let img = flat(4, 4, 8, 128, 128, 128);
    let nclx = Nclx {
        matrix: 6,
        full_range: true,
        ..Nclx::default()
    };
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx)), [128, 128, 128], 1);
}

/// BT.601 limited-range pure red: YCbCr (81, 90, 240) → RGB (254, 0, 0).
/// (Reference values derived by hand from the Kr=0.299/Kb=0.114 equations.)
#[test]
fn bt601_limited_red() {
    let img = flat(4, 4, 8, 81, 90, 240);
    let nclx = Nclx {
        matrix: 6,
        full_range: false,
        ..Nclx::default()
    };
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx)), [254, 0, 0], 1);
}

/// BT.601 limited-range pure green and blue.
#[test]
fn bt601_limited_green_blue() {
    let nclx = Nclx {
        matrix: 6,
        full_range: false,
        ..Nclx::default()
    };
    let green = flat(4, 4, 8, 145, 54, 34);
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&green, &nclx)), [0, 255, 1], 1);
    let blue = flat(4, 4, 8, 41, 240, 110);
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&blue, &nclx)), [0, 0, 255], 1);
}

/// A 10-bit source produces full-scale u16 output: limited-range Y=512 →
/// (512-64)/876 = 0.511416 → 33516.
#[test]
fn ten_bit_outputs_rgb16() {
    let img = flat(4, 4, 10, 512, 512, 512);
    let nclx = Nclx {
        matrix: 6,
        full_range: false,
        ..Nclx::default()
    };
    match yuv_to_rgb(&img, &nclx) {
        RgbBuffer::Rgb16(v) => {
            for &s in &v {
                assert!((s as i32 - 33516).abs() <= 2, "sample {s}");
            }
        }
        RgbBuffer::Rgb8(_) => panic!("expected 16-bit output"),
    }
}

/// Display P3 primaries change the output: a saturated-but-in-gamut red
/// becomes *more* saturated when reinterpreted from the wider P3 gamut
/// into sRGB (R rises, G falls). Sanity check, not a colorimetric one.
#[test]
fn p3_primaries_shift_colors() {
    // Full-range BT.601 encoding of R'G'B' = (0.60, 0.30, 0.30):
    // Y' = 0.299*.6+0.587*.3+0.114*.3 = 0.3897 → 99.4
    // Cb = (0.3 - 0.3897)/1.772 * 255 + 128 = 115.1
    // Cr = (0.6 - 0.3897)/1.402 * 255 + 128 = 166.3
    let img = flat(4, 4, 8, 99, 115, 166);
    let srgb_tagged = Nclx {
        primaries: 1,
        matrix: 6,
        full_range: true,
        ..Nclx::default()
    };
    let p3_tagged = Nclx {
        primaries: 12,
        matrix: 6,
        full_range: true,
        ..Nclx::default()
    };
    let srgb = as_rgb8(yuv_to_rgb(&img, &srgb_tagged));
    let p3 = as_rgb8(yuv_to_rgb(&img, &p3_tagged));
    assert!(p3[0] > srgb[0], "P3 red should map above sRGB red");
    assert!(p3[1] < srgb[1], "P3 green should map below sRGB green");
}

/// Grid blitting places tiles at the right plane offsets, chroma included.
#[test]
fn blit_places_tiles() {
    let left = flat(2, 2, 8, 10, 20, 30);
    let mut canvas = YuvImage::black_like(4, 2, &left);
    let right = flat(2, 2, 8, 40, 50, 60);
    canvas.blit(&left, 0, 0).unwrap();
    canvas.blit(&right, 2, 0).unwrap();
    assert_eq!(canvas.y, vec![10, 10, 40, 40, 10, 10, 40, 40]);
    assert_eq!(canvas.u, vec![20, 50]);
    assert_eq!(canvas.v, vec![30, 60]);
}

/// Odd blit offsets (which would shear the chroma grid) are rejected.
#[test]
fn blit_rejects_odd_offsets() {
    let tile = flat(2, 2, 8, 0, 0, 0);
    let mut canvas = YuvImage::black_like(4, 4, &tile);
    assert!(canvas.blit(&tile, 1, 0).is_err());
    assert!(canvas.blit(&tile, 0, 1).is_err());
}

/// 4:4:4 tiles carry one chroma sample per pixel, so any offset aligns.
#[test]
fn blit_places_444_tiles_at_odd_offsets() {
    let left = flat_444(1, 1, 8, 10, 20, 30);
    let mut canvas = YuvImage::black_like(2, 1, &left);
    canvas.blit(&left, 0, 0).unwrap();
    canvas.blit(&flat_444(1, 1, 8, 40, 50, 60), 1, 0).unwrap();
    assert_eq!(canvas.y, vec![10, 40]);
    assert_eq!(canvas.u, vec![20, 50]);
    assert_eq!(canvas.v, vec![30, 60]);
}

/// A tile in a canvas of another chroma format (4:2:0, 4:4:4 or
/// monochrome) is rejected.
#[test]
fn blit_rejects_mixed_chroma_formats() {
    let tiles = [
        flat(2, 2, 8, 0, 0, 0),
        flat_444(2, 2, 8, 0, 0, 0),
        flat_mono(2, 2, 8, 0),
    ];
    for (i, like) in tiles.iter().enumerate() {
        let mut canvas = YuvImage::black_like(4, 4, like);
        for (j, tile) in tiles.iter().enumerate() {
            assert_eq!(canvas.blit(tile, 0, 0).is_ok(), i == j, "{j} into {i}");
        }
    }
}

/// Monochrome tiles assemble on a canvas with no chroma planes, at any
/// offset.
#[test]
fn blit_places_monochrome_tiles() {
    let left = flat_mono(1, 2, 8, 10);
    let mut canvas = YuvImage::black_like(2, 2, &left);
    assert!(canvas.u.is_empty() && canvas.v.is_empty());
    canvas.blit(&left, 0, 0).unwrap();
    canvas.blit(&flat_mono(1, 2, 8, 40), 1, 0).unwrap();
    assert_eq!(canvas.y, vec![10, 40, 10, 40]);
    assert!(canvas.u.is_empty() && canvas.v.is_empty());
}

/// A monochrome picture is grey, with the same range expansion as luma in
/// a colour picture. The matrix and primaries change nothing.
#[test]
fn monochrome_is_gray() {
    for (matrix, primaries) in [(6, 1), (1, 1), (0, 1), (6, 12), (9, 9)] {
        let nclx = |full_range| Nclx {
            primaries,
            matrix,
            full_range,
            ..Nclx::default()
        };
        let img = flat_mono(3, 2, 8, 128);
        assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx(false))), [130; 3], 0);
        assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx(true))), [128; 3], 0);
        // Outside the limited range: clamped to black and white.
        let black = flat_mono(1, 1, 8, 4);
        assert_eq!(as_rgb8(yuv_to_rgb(&black, &nclx(false))), [0; 3]);
        let white = flat_mono(1, 1, 8, 250);
        assert_eq!(as_rgb8(yuv_to_rgb(&white, &nclx(false))), [255; 3]);
    }
}

/// 10-bit monochrome gives 16-bit grey: limited-range Y=512 is
/// (512-64)/876 → 33516, full-range Y=1023 is white.
#[test]
fn ten_bit_monochrome_outputs_rgb16() {
    let rgb16 = |y, full_range| {
        let nclx = Nclx {
            full_range,
            ..Nclx::default()
        };
        match yuv_to_rgb(&flat_mono(2, 2, 10, y), &nclx) {
            RgbBuffer::Rgb16(v) => v,
            RgbBuffer::Rgb8(_) => panic!("expected 16-bit output"),
        }
    };
    assert_eq!(rgb16(512, false), [33516; 12]);
    assert_eq!(rgb16(1023, true), [65535; 12]);
}

/// 4:4:4 chroma is read per pixel: a red pixel next to a gray one keeps
/// both colours, with no chroma shared between them.
#[test]
fn yuv_444_keeps_per_pixel_chroma() {
    let mut img = flat_444(2, 1, 8, 0, 0, 0);
    img.y = vec![81, 128];
    img.u = vec![90, 128];
    img.v = vec![240, 128];
    let nclx = Nclx {
        matrix: 6,
        full_range: false,
        ..Nclx::default()
    };
    let rgb = as_rgb8(yuv_to_rgb(&img, &nclx));
    assert_flat_rgb(&rgb[..3], [254, 0, 0], 1);
    assert_flat_rgb(&rgb[3..], [130, 130, 130], 1);
}

/// The interpolated transfer tables track the exact sRGB curves to far
/// better than one 16-bit code value (1/65535 ≈ 1.5e-5), end to end.
#[test]
fn srgb_tables_match_exact_curves() {
    let tables = SrgbTables::get();
    let samples = 200_003; // not a multiple of the table size
    for i in 0..=samples {
        let v = i as f32 / samples as f32;
        let exact = srgb_to_linear(v);
        let got = tables.decode(v);
        assert!(
            (got - exact).abs() < 1e-6,
            "to_linear({v}): {got} vs {exact}"
        );
        let exact = linear_to_srgb(v);
        let got = tables.encode(v);
        assert!(
            (got - exact).abs() < 1e-6,
            "from_linear({v}): {got} vs {exact}"
        );
    }
    // Both ends are exact, and nothing indexes past the tables.
    assert_eq!(tables.decode(0.0), 0.0);
    assert_eq!(tables.encode(0.0), 0.0);
    assert!((tables.decode(1.0) - 1.0).abs() < 1e-6);
    assert!((tables.encode(1.0) - 1.0).abs() < 1e-6);
}

/// Matrix coefficients 0 stores G, B and R in the Y, Cb and Cr planes.
#[test]
fn identity_matrix_reads_planes_as_gbr() {
    let full = Nclx {
        matrix: 0,
        full_range: true,
        ..Nclx::default()
    };
    let img = flat_444(2, 2, 8, 200, 50, 100);
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &full)), [100, 200, 50], 0);

    // Limited range expands each plane from 16..: G over 219 codes, R and B
    // over 224, as libheif does.
    let limited = Nclx {
        matrix: 0,
        full_range: false,
        ..Nclx::default()
    };
    let img = flat_444(2, 2, 8, 235, 16, 240);
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &limited)), [255, 255, 0], 0);
}

/// Unspecified and unsupported matrix codes, and the default description,
/// use BT.601 like libheif.
#[test]
fn unspecified_matrix_is_bt601() {
    let img = flat(4, 4, 8, 81, 90, 240);
    for matrix in [2, 3, 8, 99] {
        let nclx = Nclx {
            matrix,
            ..Nclx::default()
        };
        assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx)), [254, 0, 0], 1);
    }
    assert_eq!(Nclx::default().matrix, 6);
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &Nclx::default())), [254, 0, 0], 1);
}

/// BT.709 and BT.2020 weights decode their own encodings of pure red.
#[test]
fn bt709_and_bt2020_red() {
    // Limited-range 8-bit Y'CbCr of R'G'B' = (1, 0, 0) per matrix.
    for (matrix, (y, cb, cr)) in [(1, (63, 102, 240)), (9, (74, 97, 240))] {
        let nclx = Nclx {
            matrix,
            ..Nclx::default()
        };
        let img = flat(4, 4, 8, y, cb, cr);
        assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx)), [255, 0, 0], 2);
    }
}

/// Chroma coded at a different bit depth from luma is scaled by its own
/// depth: 8-bit luma with 10-bit chroma decodes like all-8-bit.
#[test]
fn chroma_bit_depth_differs_from_luma() {
    let mut img = flat(4, 4, 8, 81, 360, 960);
    img.chroma_bit_depth = 10;
    let nclx = Nclx {
        matrix: 6,
        ..Nclx::default()
    };
    assert_flat_rgb(&as_rgb8(yuv_to_rgb(&img, &nclx)), [254, 0, 0], 1);
}

/// A grid canvas starts with neutral chroma at the chroma bit depth.
#[test]
fn black_canvas_uses_chroma_bit_depth() {
    let mut tile = flat(2, 2, 8, 0, 0, 0);
    tile.chroma_bit_depth = 10;
    let canvas = YuvImage::black_like(2, 2, &tile);
    assert_eq!(canvas.u, vec![512]);
    assert_eq!(canvas.v, vec![512]);
}
