//! End-to-end decode tests: real x265-encoded codestreams (committed under
//! `testdata/`, generated losslessly from flat frames with exactly known
//! plane values) wrapped into HEIC containers by `test_builder`.

use super::*;
use crate::alpha::{decode_alpha_plane, find_alpha_item};
use crate::test_builder as tb;
use crate::{boxes, hevc};

use tb::{fixture_item, TestItem};

/// BT.601 limited-range nclx — matches how the flat fixtures were authored.
fn nclx_601() -> Vec<u8> {
    tb::colr_nclx(1, 13, 6, false)
}

fn assert_flat_rgb8(image: &DecodedImage, expected: [u8; 3], tolerance: i16) {
    let Pixels::Rgb8(buf) = &image.pixels else {
        panic!("expected Rgb8 pixels");
    };
    assert_eq!(buf.len(), (image.width * image.height * 3) as usize);
    for px in buf.as_chunks::<3>().0 {
        for c in 0..3 {
            assert!(
                (px[c] as i16 - expected[c] as i16).abs() <= tolerance,
                "pixel {:?} != {:?}",
                &px[..3],
                expected
            );
        }
    }
}

/// Build a single-`hvc1` HEIC around a fixture codestream.
fn single_item_heic(fixture: &str) -> Vec<u8> {
    let (hvcc, payload) = fixture_item(fixture);
    let items = [TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload,
        props: vec![(true, hvcc), (false, tb::ispe(64, 64)), (false, nclx_601())],
    }];
    tb::make_heic(&items, 1, &[])
}

/// Build a 1x2 grid HEIC (left/right fixture tiles) with `extra_grid_props`
/// appended to the grid item's property list.
fn grid_heic(
    left: &str,
    right: &str,
    out_w: u16,
    out_h: u16,
    extra_grid_props: Vec<(bool, Vec<u8>)>,
) -> Vec<u8> {
    let (hvcc_l, payload_l) = fixture_item(left);
    let (hvcc_r, payload_r) = fixture_item(right);
    let mut grid_props = vec![
        (false, tb::ispe(out_w as u32, out_h as u32)),
        (false, nclx_601()),
    ];
    grid_props.extend(extra_grid_props);
    let items = [
        TestItem::grid(1, (1, 2), (out_w, out_h), grid_props),
        TestItem {
            id: 2,
            item_type: *b"hvc1",
            payload: payload_l,
            props: vec![(true, hvcc_l), (false, tb::ispe(64, 64))],
        },
        TestItem {
            id: 3,
            item_type: *b"hvc1",
            payload: payload_r,
            props: vec![(true, hvcc_r), (false, tb::ispe(64, 64))],
        },
    ];
    tb::make_heic(&items, 1, &[(*b"dimg", 1, vec![2, 3])])
}

/// Sample a pixel from an Rgb8 image.
fn px(image: &DecodedImage, x: u32, y: u32) -> [u8; 3] {
    let Pixels::Rgb8(buf) = &image.pixels else {
        panic!("expected Rgb8");
    };
    let i = ((y * image.width + x) * 3) as usize;
    [buf[i], buf[i + 1], buf[i + 2]]
}

fn is_reddish(p: [u8; 3]) -> bool {
    p[0] > 200 && p[1] < 50 && p[2] < 50
}

fn is_bluish(p: [u8; 3]) -> bool {
    p[2] > 200 && p[0] < 50 && p[1] < 50
}

/// A single flat-red picture decodes to the hand-computed sRGB value.
#[test]
fn decodes_single_hvc1_item() {
    let image = decode_bytes(&single_item_heic("flat_red_64")).expect("decode");
    assert_eq!((image.width, image.height), (64, 64));
    assert_eq!(image.channels(), 3);
    assert_flat_rgb8(&image, [254, 0, 0], 1);
    // The colr box was found and reported.
    let nclx = image.color.nclx.expect("nclx");
    assert_eq!(nclx.matrix, 6);
    assert!(!nclx.full_range);
}

/// Grid assembly: red tile left, blue tile right, cropped from the 128x64
/// canvas to a declared 100x50 output.
#[test]
fn decodes_grid_with_crop() {
    let file = grid_heic("flat_red_64", "flat_blue_64", 100, 50, vec![]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (100, 50));
    // Probe just inside each tile — the boundary column itself legitimately
    // blends chroma from both tiles (bilinear 4:2:0 upsampling).
    assert!(is_reddish(px(&image, 10, 25)), "{:?}", px(&image, 10, 25));
    assert!(is_reddish(px(&image, 60, 25)), "{:?}", px(&image, 60, 25));
    assert!(is_bluish(px(&image, 68, 25)), "{:?}", px(&image, 68, 25));
    assert!(is_bluish(px(&image, 99, 49)), "{:?}", px(&image, 99, 49));
}

/// irot on the grid item rotates the assembled image: after 90° CCW the
/// right (blue) half becomes the top half.
#[test]
fn applies_grid_rotation() {
    let file = grid_heic(
        "flat_red_64",
        "flat_blue_64",
        100,
        50,
        vec![(true, tb::irot(1))],
    );
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (50, 100));
    assert!(is_bluish(px(&image, 25, 5)), "{:?}", px(&image, 25, 5));
    assert!(is_reddish(px(&image, 25, 95)), "{:?}", px(&image, 25, 95));
}

/// imir axis 1 exchanges left and right of the assembled image; axis 0
/// exchanges top and bottom, which leaves a left|right split where it was.
/// (Checked against libheif, which decodes the same files this way.)
#[test]
fn applies_grid_mirror() {
    let file = grid_heic(
        "flat_red_64",
        "flat_blue_64",
        100,
        50,
        vec![(true, tb::imir(1))],
    );
    let image = decode_bytes(&file).expect("decode");
    assert!(is_bluish(px(&image, 5, 25)), "{:?}", px(&image, 5, 25));
    assert!(is_reddish(px(&image, 95, 25)), "{:?}", px(&image, 95, 25));

    let file = grid_heic(
        "flat_red_64",
        "flat_blue_64",
        100,
        50,
        vec![(true, tb::imir(0))],
    );
    let image = decode_bytes(&file).expect("decode");
    assert!(is_reddish(px(&image, 5, 25)), "{:?}", px(&image, 5, 25));
    assert!(is_bluish(px(&image, 95, 25)), "{:?}", px(&image, 95, 25));
}

/// A 10-bit source comes out as full-scale Rgb16.
#[test]
fn decodes_ten_bit_to_rgb16() {
    let items = [TestItem::coded(
        1,
        "flat_mid_64_10bit",
        vec![(false, nclx_601())],
    )];
    let image = decode_bytes(&tb::make_heic(&items, 1, &[])).expect("decode");
    assert_eq!(image.bit_depth(), 16);
    let Pixels::Rgb16(buf) = &image.pixels else {
        panic!("expected Rgb16");
    };
    // Limited-range 10-bit Y=512 → (512-64)/876 → 33516 at u16 scale.
    for &s in buf {
        assert!((s as i32 - 33516).abs() <= 2, "sample {s}");
    }
}

/// A 4:2:0-coded alpha auxiliary is decoded and interleaved.
#[test]
fn decodes_alpha_auxiliary() {
    let items = [
        TestItem::coded(1, "flat_red_64", vec![(false, nclx_601())]),
        TestItem::coded(
            2,
            "flat_gray_64",
            vec![(
                false,
                tb::full_box(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"),
            )],
        ),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"auxl", 2, vec![1])]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!(image.channels(), 4);
    let Pixels::Rgba8(buf) = &image.pixels else {
        panic!("expected Rgba8");
    };
    // Alpha = luma 128 read full-range → 128; colour channels still red.
    for p in buf.as_chunks::<4>().0 {
        assert!((p[0] as i16 - 254).abs() <= 1 && p[1] <= 1 && p[2] <= 1);
        assert!((p[3] as i16 - 128).abs() <= 1, "alpha {}", p[3]);
    }
}

#[test]
fn rejects_amplifying_grids_before_decoding() {
    let items = [
        TestItem::grid(1, (1, 2), (128, 64), vec![]),
        TestItem {
            id: 2,
            item_type: *b"hvc1",
            payload: vec![0; 16],
            props: vec![],
        },
    ];
    let duplicate_file = tb::make_heic(&items, 1, &[(*b"dimg", 1, vec![2, 2])]);
    assert!(matches!(
        decode_bytes(&duplicate_file),
        Err(HeifError::Invalid(message)) if message.contains("duplicate tile")
    ));

    let items = [TestItem::grid(1, (33, 33), (1, 1), vec![])];
    assert!(matches!(
        decode_bytes(&tb::make_heic(&items, 1, &[])),
        Err(HeifError::Invalid(message)) if message.contains("maximum is 1024")
    ));

    let items = [
        TestItem::grid(1, (1, 2), (1, 1), vec![]),
        TestItem {
            id: 2,
            item_type: *b"hvc1",
            payload: vec![0; 16],
            props: vec![(false, tb::ispe(10_000, 10_000))],
        },
        TestItem {
            id: 3,
            item_type: *b"hvc1",
            payload: vec![0; 16],
            props: vec![(false, tb::ispe(10_000, 10_000))],
        },
    ];
    let oversized_tiles = tb::make_heic(&items, 1, &[(*b"dimg", 1, vec![2, 3])]);
    assert!(matches!(
        decode_bytes(&oversized_tiles),
        Err(HeifError::Invalid(message)) if message.contains("tile images exceed")
    ));
}

#[test]
fn rejects_excessive_transforms_before_decoding() {
    let (hvcc, _) = fixture_item("flat_red_64");
    let mut props = vec![(true, hvcc), (false, tb::ispe(64, 64))];
    props.extend((0..5).map(|_| (false, tb::irot(1))));
    let items = [TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload: vec![0; 16],
        props,
    }];
    let file = tb::make_heic(&items, 1, &[]);
    assert!(matches!(
        decode_bytes(&file),
        Err(HeifError::Invalid(message)) if message.contains("5 transforms")
    ));
    // read_metadata applies the same check.
    assert!(matches!(
        read_metadata(&file),
        Err(HeifError::Invalid(message)) if message.contains("5 transforms")
    ));
}

#[test]
fn rejects_oversized_image_before_decoding() {
    let items = [TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload: vec![0; 16],
        props: vec![(false, tb::ispe(65, 64))],
    }];
    let limits = Limits {
        max_pixels: 64 * 64,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&tb::make_heic(&items, 1, &[]), &limits),
        Err(HeifError::ImageTooLarge {
            width: 65,
            height: 64,
            max_pixels: 4096,
        })
    ));
}

#[test]
fn default_limits() {
    let limits = Limits::default();
    assert_eq!(limits.max_pixels, 100_000_000);
    assert_eq!(limits.max_grid_tiles, 1024);
    assert_eq!(limits.max_item_payload_bytes, 256 * 1024 * 1024);
    assert_eq!(limits.max_picture_memory_bytes, 512 * 1024 * 1024);
}

/// `max_pixels` lowers the per-picture bound but never raises it past the
/// largest picture an HEVC level allows — the default (sized for whole grid
/// canvases) must not loosen what a single picture may allocate.
#[test]
fn per_picture_pixel_bound_is_capped() {
    const HEVC_MAX_LUMA_PICTURE_SIZE: u64 = 35_651_584;
    assert_eq!(
        hevc::max_picture_pixels(&Limits::default()),
        HEVC_MAX_LUMA_PICTURE_SIZE
    );
    let huge = Limits {
        max_pixels: usize::MAX,
        ..Limits::default()
    };
    assert_eq!(hevc::max_picture_pixels(&huge), HEVC_MAX_LUMA_PICTURE_SIZE);
    let small = Limits {
        max_pixels: 4096,
        ..Limits::default()
    };
    assert_eq!(hevc::max_picture_pixels(&small), 4096);
}

#[test]
fn decodes_image_at_pixel_limit() {
    let limits = Limits {
        max_pixels: 64 * 64,
        ..Limits::default()
    };
    let image = decode_bytes_with(&single_item_heic("flat_red_64"), &limits).expect("decode");
    assert_eq!((image.width, image.height), (64, 64));
    assert_flat_rgb8(&image, [254, 0, 0], 1);
}

#[test]
fn rejects_spoofed_dimensions_using_bitstream_pixel_limit() {
    let items = [TestItem::coded(
        1,
        "flat_red_64",
        vec![(false, tb::ispe(8, 8))],
    )];
    let file = tb::make_heic(&items, 1, &[]);
    assert_eq!(decode_bytes(&file).expect("decode").width, 64);
    let limits = Limits {
        max_pixels: 256,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&file, &limits),
        Err(HeifError::Codec(_))
            | Err(HeifError::ImageTooLarge {
                width: 64,
                height: 64,
                max_pixels: 256,
            })
    ));
}

/// Without `ispe`, the SPS's picture size stands in for the declared size,
/// so the limit still applies before decoding.
#[test]
fn enforces_pixel_limit_without_ispe() {
    let items = [TestItem::coded(1, "flat_red_64", vec![(false, nclx_601())])];
    let file = tb::make_heic(&items, 1, &[]);
    let limits = Limits {
        max_pixels: 256,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&file, &limits),
        Err(HeifError::ImageTooLarge {
            width: 64,
            height: 64,
            max_pixels: 256,
        })
    ));
    let metadata = read_metadata(&file).expect("metadata without ispe");
    assert_eq!((metadata.width, metadata.height), (64, 64));
    let image = decode_bytes(&file).expect("decode without ispe");
    assert_eq!((image.width, image.height), (64, 64));
    assert_flat_rgb8(&image, [254, 0, 0], 1);
}

#[test]
fn enforces_bitstream_pixel_limit_on_grid_tiles() {
    let items = [
        TestItem::grid(1, (1, 1), (8, 8), vec![]),
        TestItem::coded(2, "flat_red_64", vec![(false, tb::ispe(8, 8))]),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"dimg", 1, vec![2])]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (8, 8));
    let limits = Limits {
        max_pixels: 256,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&file, &limits),
        Err(HeifError::Codec(_))
            | Err(HeifError::ImageTooLarge {
                width: 64,
                height: 64,
                max_pixels: 256,
            })
    ));
}

#[test]
fn enforces_actual_grid_aggregate_before_cropping() {
    let items = [
        TestItem::grid(
            1,
            (1, 2),
            (8, 8),
            vec![(false, tb::ispe(8, 8)), (false, nclx_601())],
        ),
        TestItem::coded(2, "flat_red_64", vec![(false, tb::ispe(8, 8))]),
        TestItem::coded(3, "flat_red_64", vec![(false, tb::ispe(8, 8))]),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"dimg", 1, vec![2, 3])]);
    let mut limits = Limits {
        max_pixels: 4096,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&file, &limits),
        Err(HeifError::Codec(_))
    ));
    limits.max_pixels = 8192;
    let image = decode_bytes_with(&file, &limits).expect("decode at actual grid aggregate limit");
    assert_eq!((image.width, image.height), (8, 8));
    assert_flat_rgb8(&image, [254, 0, 0], 1);
}

#[test]
fn propagates_pixel_limit_to_alpha_decoder() {
    let items = [
        TestItem::coded(1, "flat_red_64", vec![(false, nclx_601())]),
        TestItem::coded(
            2,
            "flat_gray_64",
            vec![(
                false,
                tb::full_box(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"),
            )],
        ),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"auxl", 2, vec![1])]);
    let container = boxes::parse(&file).expect("parse");
    let limits = Limits {
        max_pixels: 256,
        ..Limits::default()
    };
    assert!(decode_alpha_plane(&container, 1, 64, 64, &limits).is_none());
    let alpha = decode_alpha_plane(&container, 1, 64, 64, &Limits::default())
        .expect("decode alpha with default limits");
    assert_eq!(alpha.len(), 64 * 64);
    for sample in alpha {
        assert!((i32::from(sample) - 128 * 257).abs() <= 257);
    }
}

#[test]
fn rejects_grid_output_above_pixel_limit_before_decoding() {
    let items = [TestItem::grid(
        1,
        (1, 1),
        (65, 64),
        vec![(false, tb::ispe(8, 8))],
    )];
    let limits = Limits {
        max_pixels: 64 * 64,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&tb::make_heic(&items, 1, &[]), &limits),
        Err(HeifError::ImageTooLarge {
            width: 65,
            height: 64,
            max_pixels: 4096,
        })
    ));
}

#[test]
fn enforces_custom_picture_memory_limit() {
    let file = single_item_heic("flat_red_64");
    let mut limits = Limits {
        max_picture_memory_bytes: 1,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&file, &limits),
        Err(HeifError::Codec(_))
    ));
    limits.max_picture_memory_bytes = Limits::default().max_picture_memory_bytes;
    decode_bytes_with(&file, &limits).expect("decode with default picture memory limit");
}

#[test]
fn enforces_custom_grid_tile_limit() {
    let file = grid_heic("flat_red_64", "flat_blue_64", 100, 50, vec![]);
    let mut limits = Limits {
        max_grid_tiles: 1,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&file, &limits),
        Err(HeifError::Invalid(message)) if message.contains("maximum is 1")
    ));
    limits.max_grid_tiles = 2;
    let image = decode_bytes_with(&file, &limits).expect("decode at tile limit");
    assert_eq!((image.width, image.height), (100, 50));
}

#[test]
fn enforces_custom_item_payload_limit() {
    let payload_len = fixture_item("flat_red_64").1.len();
    let items = [TestItem::coded(
        1,
        "flat_red_64",
        vec![(false, tb::ispe(64, 64)), (false, nclx_601())],
    )];
    let file = tb::make_heic(&items, 1, &[]);
    let mut limits = Limits {
        max_item_payload_bytes: payload_len - 1,
        ..Limits::default()
    };
    assert!(matches!(
        decode_bytes_with(&file, &limits),
        Err(HeifError::Invalid(_))
    ));
    limits.max_item_payload_bytes = payload_len;
    let image = decode_bytes_with(&file, &limits).expect("decode at payload limit");
    assert_flat_rgb8(&image, [254, 0, 0], 1);
}

#[test]
fn reads_metadata_without_decoding_pixels() {
    let (hvcc, _) = fixture_item("flat_red_64");
    let items = [TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload: vec![0xFF],
        props: vec![(true, hvcc), (false, tb::ispe(64, 48)), (false, nclx_601())],
    }];
    let metadata = read_metadata(&tb::make_heic(&items, 1, &[])).expect("metadata");
    assert_eq!((metadata.width, metadata.height), (64, 48));
    assert_eq!(metadata.bit_depth, 8);
    assert!(!metadata.has_alpha);
    assert_eq!(metadata.color.nclx.expect("nclx").matrix, 6);
}

#[test]
fn reads_grid_metadata_with_orientation() {
    let file = grid_heic(
        "flat_red_64",
        "flat_blue_64",
        100,
        50,
        vec![(true, tb::irot(1))],
    );
    let metadata = read_metadata(&file).expect("metadata");
    assert_eq!((metadata.width, metadata.height), (50, 100));
    assert_eq!(metadata.bit_depth, 8);
}

#[test]
fn reads_ten_bit_and_alpha_metadata() {
    // Make the hvcC claim 8 bits: the SPS inside it says 10, and wins.
    let (mut hvcc_main, payload_main) = fixture_item("flat_mid_64_10bit");
    assert_eq!(hvcc_main[8 + 17], 0xFA, "builder writes the SPS bit depth");
    hvcc_main[8 + 17] = 0xF8;
    let items = [
        TestItem {
            id: 1,
            item_type: *b"hvc1",
            payload: payload_main,
            props: vec![(true, hvcc_main), (false, tb::ispe(64, 64))],
        },
        TestItem::coded(
            2,
            "flat_gray_64",
            vec![(
                false,
                tb::full_box(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"),
            )],
        ),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"auxl", 2, vec![1])]);
    let metadata = read_metadata(&file).expect("metadata");
    assert_eq!(metadata.bit_depth, 10);
    assert!(metadata.has_alpha);
}

/// Non-HEVC primary items are rejected with the codec named.
#[test]
fn rejects_av01_item() {
    let items = [TestItem {
        id: 1,
        item_type: *b"av01",
        payload: vec![0; 16],
        props: vec![],
    }];
    match decode_bytes(&tb::make_heic(&items, 1, &[])) {
        Err(HeifError::UnsupportedCodec(codec)) => assert_eq!(codec, "av01"),
        other => panic!("expected UnsupportedCodec, got {:?}", other.err()),
    }
}

/// Unknown *essential* properties abort the decode (spec-required).
#[test]
fn rejects_unknown_essential_property() {
    let items = [TestItem::coded(
        1,
        "flat_red_64",
        vec![(true, tb::plain_box(b"zzzz", &[1, 2, 3]))],
    )];
    match decode_bytes(&tb::make_heic(&items, 1, &[])) {
        Err(HeifError::Unsupported(msg)) => assert!(msg.contains("zzzz"), "{msg}"),
        other => panic!("expected Unsupported, got {:?}", other.err()),
    }
}

/// Corrupt HEVC payload bytes surface as a codec error, not a panic.
#[test]
fn corrupt_payload_is_an_error() {
    let mut item = TestItem::coded(1, "flat_red_64", vec![]);
    // Scramble the slice data (keep the first length prefix plausible).
    for b in item.payload.iter_mut().skip(8) {
        *b ^= 0xA5;
    }
    assert!(decode_bytes(&tb::make_heic(&[item], 1, &[])).is_err());
}

/// A 4:4:4 codestream decodes to the same red as its 4:2:0 twin.
#[test]
fn decodes_444_chroma() {
    let image = decode_bytes(&single_item_heic("flat_red_64_444")).expect("decode");
    assert_eq!((image.width, image.height), (64, 64));
    assert_flat_rgb8(&image, [254, 0, 0], 1);
}

/// A grid of 4:4:4 tiles assembles on a 4:4:4 canvas.
#[test]
fn decodes_444_grid() {
    let file = grid_heic("flat_red_64_444", "flat_red_64_444", 128, 64, vec![]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (128, 64));
    assert_flat_rgb8(&image, [254, 0, 0], 1);
}

/// A grid that mixes 4:2:0 and 4:4:4 tiles is rejected.
#[test]
fn rejects_grid_with_mixed_chroma_formats() {
    let file = grid_heic("flat_red_64", "flat_red_64_444", 128, 64, vec![]);
    match decode_bytes(&file) {
        Err(HeifError::Invalid(msg)) => assert!(msg.contains("mixed chroma"), "{msg}"),
        other => panic!("expected Invalid, got {:?}", other.err()),
    }
}

/// `flat_full_range_64` is a flat Y=60 Cb=110 Cr=160 picture whose SPS VUI
/// signals what an iPhone writes: full range, BT.601 matrix, Display P3
/// primaries. Decoded with that description it is this sRGB colour; with
/// the limited-range BT.709 defaults it would be [109, 38, 13].
const FULL_RANGE_P3_RGB: [u8; 3] = [114, 38, 22];

/// A file with no `colr` nclx box takes range, matrix and primaries from
/// the bitstream's VUI instead of assuming limited-range BT.709.
#[test]
fn bitstream_colour_is_used_without_nclx() {
    let items = [TestItem::coded(
        1,
        "flat_full_range_64",
        vec![(false, tb::ispe(64, 64))],
    )];
    let image = decode_bytes(&tb::make_heic(&items, 1, &[])).expect("decode");
    assert_flat_rgb8(&image, FULL_RANGE_P3_RGB, 1);
    // `color.nclx` reports the container, which declared nothing.
    assert!(image.color.nclx.is_none());
}

/// The iPhone layout: a grid whose only `colr` is an ICC profile. The
/// tiles' VUI still drives the conversion.
#[test]
fn bitstream_colour_is_used_for_grid_with_icc_only() {
    let icc = tb::plain_box(b"colr", b"prof\0\0\0\0");
    let items = [
        TestItem::grid(
            1,
            (1, 2),
            (100, 50),
            vec![(false, tb::ispe(100, 50)), (false, icc)],
        ),
        TestItem::coded(2, "flat_full_range_64", vec![(false, tb::ispe(64, 64))]),
        TestItem::coded(3, "flat_full_range_64", vec![(false, tb::ispe(64, 64))]),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"dimg", 1, vec![2, 3])]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (100, 50));
    assert_flat_rgb8(&image, FULL_RANGE_P3_RGB, 1);
    assert!(image.color.icc_present);
    assert!(image.color.nclx.is_none());
}

/// A container nclx box, when present, wins over the bitstream's VUI.
#[test]
fn container_nclx_overrides_bitstream_colour() {
    // single_item_heic attaches a limited-range BT.601 sRGB nclx.
    let image = decode_bytes(&single_item_heic("flat_full_range_64")).expect("decode");
    assert_flat_rgb8(&image, [102, 32, 15], 1);
    assert!(image.color.nclx.is_some());
}

/// Not a test: writes a small complete `.heic` (the flat-red codestream in
/// a single-item container) to `testdata/` for downstream consumers that
/// want a committed end-to-end fixture. Run explicitly with
/// `cargo test generate_sample_heic -- --ignored`.
#[test]
#[ignore = "fixture generator, writes into testdata/"]
fn generate_sample_heic() {
    let file = single_item_heic("flat_red_64");
    decode_bytes(&file).expect("generated fixture must decode");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/flat_red_64.heic");
    std::fs::write(path, file).expect("write fixture");
}

/// `to_f32_interleaved` and `to_rgba8` round sensibly.
#[test]
fn conversion_helpers() {
    let image = decode_bytes(&single_item_heic("flat_gray_64")).expect("decode");
    let f = image.to_f32_interleaved();
    assert_eq!(f.len(), 64 * 64 * 3);
    assert!((f[0] - 130.0 / 255.0).abs() < 0.01);
    let rgba = image.to_rgba8();
    assert_eq!(rgba.len(), 64 * 64 * 4);
    assert_eq!(rgba[3], 255);
}

/// Property boxes with their essential flags, as `TestItem::props` takes them.
type Props = Vec<(bool, Vec<u8>)>;

/// A 64x64 blue primary picture (item 1) plus one `thmb`-referenced item per
/// entry of `thumbs`: `(fixture, extra properties)`, numbered from 10. Extra
/// properties follow the thumbnail's hvcC and 64x64 ispe.
fn heic_with_thumbnails(primary_props: Props, thumbs: Vec<(&str, Props)>) -> Vec<u8> {
    let (hvcc, payload) = fixture_item("flat_blue_64");
    let mut props = vec![(true, hvcc), (false, tb::ispe(64, 64)), (false, nclx_601())];
    props.extend(primary_props);
    let mut items = vec![TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload,
        props,
    }];
    let mut refs = Vec::new();
    for (i, (fixture, extra)) in thumbs.into_iter().enumerate() {
        let id = 10 + i as u32;
        let (hvcc, payload) = fixture_item(fixture);
        let mut props = vec![(true, hvcc), (false, tb::ispe(64, 64))];
        props.extend(extra);
        items.push(TestItem {
            id,
            item_type: *b"hvc1",
            payload,
            props,
        });
        refs.push((*b"thmb", id, vec![1]));
    }
    tb::make_heic(&items, 1, &refs)
}

/// The smallest thumbnail that is large enough wins; none large enough
/// gives `None`.
#[test]
fn decodes_smallest_sufficient_thumbnail() {
    let file = heic_with_thumbnails(
        vec![],
        vec![
            ("flat_red_64", vec![(false, nclx_601())]),
            (
                "flat_green_64",
                vec![(false, nclx_601()), (true, tb::clap(32, 32))],
            ),
        ],
    );
    let listed: Vec<(u32, u32)> = thumbnails(&file)
        .expect("thumbnails")
        .iter()
        .map(|t| (t.width, t.height))
        .collect();
    assert_eq!(listed, vec![(32, 32), (64, 64)]);

    let small = decode_thumbnail(&file, 0)
        .expect("decode")
        .expect("thumbnail");
    assert_eq!((small.width, small.height), (32, 32));
    assert!(px(&small, 16, 16)[1] > 200, "{:?}", px(&small, 16, 16));

    let large = decode_thumbnail(&file, 33)
        .expect("decode")
        .expect("thumbnail");
    assert_eq!((large.width, large.height), (64, 64));
    assert_flat_rgb8(&large, [254, 0, 0], 1);

    assert!(decode_thumbnail(&file, 65).expect("decode").is_none());
}

#[test]
fn file_without_thumbnails_gives_none() {
    let file = single_item_heic("flat_red_64");
    assert!(thumbnails(&file).expect("thumbnails").is_empty());
    assert!(decode_thumbnail(&file, 0).expect("decode").is_none());
}

/// A thumbnail with an essential property we don't understand is not a
/// candidate; the file still decodes through another thumbnail.
#[test]
fn skips_thumbnail_with_unknown_essential_property() {
    let file = heic_with_thumbnails(
        vec![],
        vec![
            (
                "flat_green_64",
                vec![
                    (true, tb::clap(32, 32)),
                    (true, tb::plain_box(b"zzzz", &[1, 2, 3])),
                ],
            ),
            ("flat_red_64", vec![(false, nclx_601())]),
        ],
    );
    assert_eq!(thumbnails(&file).expect("thumbnails").len(), 1);
    let image = decode_thumbnail(&file, 0)
        .expect("decode")
        .expect("thumbnail");
    assert_flat_rgb8(&image, [254, 0, 0], 1);
}

/// A thumbnail whose payload fails to decode is passed over for the next
/// larger one, and with none left the answer is `None`, not an error.
#[test]
fn falls_back_past_a_thumbnail_that_fails_to_decode() {
    let (hvcc, _) = fixture_item("flat_green_64");
    let broken = TestItem {
        id: 10,
        item_type: *b"hvc1",
        payload: vec![0, 0, 0, 4, 0xFF, 0xFF, 0xFF, 0xFF],
        props: vec![(true, hvcc), (false, tb::ispe(32, 32))],
    };
    let main = TestItem::coded(1, "flat_blue_64", vec![(false, tb::ispe(64, 64))]);
    let red = TestItem::coded(
        11,
        "flat_red_64",
        vec![(false, tb::ispe(64, 64)), (false, nclx_601())],
    );
    let refs = [(*b"thmb", 10, vec![1]), (*b"thmb", 11, vec![1])];
    let file = tb::make_heic(&[main, broken, red], 1, &refs);
    let image = decode_thumbnail(&file, 0)
        .expect("decode")
        .expect("thumbnail");
    assert_flat_rgb8(&image, [254, 0, 0], 1);

    let only_broken = tb::make_heic(
        &[
            TestItem {
                id: 1,
                item_type: *b"hvc1",
                payload: fixture_item("flat_blue_64").1,
                props: vec![(true, fixture_item("flat_blue_64").0)],
            },
            TestItem {
                id: 10,
                item_type: *b"hvc1",
                payload: vec![0, 0, 0, 4, 0xFF, 0xFF, 0xFF, 0xFF],
                props: vec![
                    (true, fixture_item("flat_green_64").0),
                    (false, tb::ispe(32, 32)),
                ],
            },
        ],
        1,
        &[(*b"thmb", 10, vec![1])],
    );
    assert!(decode_thumbnail(&only_broken, 0).expect("decode").is_none());
}

/// A thumbnail carries its own transforms; the primary item's do not apply
/// to it.
#[test]
fn thumbnail_uses_its_own_transforms() {
    let file = heic_with_thumbnails(
        vec![(true, tb::irot(1))],
        vec![("flat_red_64", vec![(true, tb::clap(64, 32))])],
    );
    let image = decode_thumbnail(&file, 0)
        .expect("decode")
        .expect("thumbnail");
    assert_eq!((image.width, image.height), (64, 32));

    let file = heic_with_thumbnails(
        vec![],
        vec![(
            "flat_red_64",
            vec![(true, tb::clap(64, 32)), (true, tb::irot(1))],
        )],
    );
    let listed = thumbnails(&file).expect("thumbnails");
    assert_eq!((listed[0].width, listed[0].height), (32, 64));
    let image = decode_thumbnail(&file, 0)
        .expect("decode")
        .expect("thumbnail");
    assert_eq!((image.width, image.height), (32, 64));
}

/// Like iPhone thumbnails: no nclx box, so the thumbnail's own bitstream
/// colour drives the conversion.
#[test]
fn thumbnail_uses_bitstream_colour_without_nclx() {
    let file = heic_with_thumbnails(vec![], vec![("flat_full_range_64", vec![])]);
    let image = decode_thumbnail(&file, 0)
        .expect("decode")
        .expect("thumbnail");
    assert_flat_rgb8(&image, FULL_RANGE_P3_RGB, 1);
    assert!(image.color.nclx.is_none());
}

/// `thmb` references to some other item are not thumbnails of the primary.
#[test]
fn ignores_thumbnails_of_other_items() {
    let items = [
        TestItem::coded(1, "flat_blue_64", vec![(false, tb::ispe(64, 64))]),
        TestItem::coded(10, "flat_red_64", vec![(false, tb::ispe(64, 64))]),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"thmb", 10, vec![7])]);
    assert!(thumbnails(&file).expect("thumbnails").is_empty());
    assert!(decode_thumbnail(&file, 0).expect("decode").is_none());
}

/// A committed file written by libheif (see `testdata/make_libheif_fixtures.py`).
fn libheif_file(name: &str) -> Vec<u8> {
    let path = format!("{}/testdata/{name}.heic", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(path).expect("read libheif fixture")
}

/// libheif's own decode of a fixture: `(width, height, pixels)`, holding
/// every 4th pixel of every 4th row with `channels` samples of
/// `sample_bytes` bytes each.
fn libheif_reference(
    name: &str,
    channels: usize,
    sample_bytes: usize,
) -> (u32, u32, Vec<Vec<u32>>) {
    let path = format!("{}/testdata/{name}.ref", env!("CARGO_MANIFEST_DIR"));
    let data = std::fs::read(path).expect("read libheif reference");
    let width = u32::from(u16::from_be_bytes([data[0], data[1]]));
    let height = u32::from(u16::from_be_bytes([data[2], data[3]]));
    let pixels = data[4..]
        .chunks_exact(channels * sample_bytes)
        .map(|pixel| {
            pixel
                .chunks_exact(sample_bytes)
                .map(|s| s.iter().fold(0u32, |acc, &b| (acc << 8) | u32::from(b)))
                .collect()
        })
        .collect();
    (width, height, pixels)
}

/// The positions the reference files sample, in their order.
fn reference_positions(width: u32, height: u32) -> impl Iterator<Item = (u32, u32)> {
    (0..height)
        .step_by(4)
        .flat_map(move |y| (0..width).step_by(4).map(move |x| (x, y)))
}

/// A libheif-muxed grid (64x64 tiles, cropped canvas, irot from EXIF
/// orientation, a thumbnail) decodes to what libheif decodes, give or take
/// chroma upsampling.
#[test]
fn matches_libheif_on_its_grid_file() {
    let file = libheif_file("libheif_grid");
    let (width, height, reference) = libheif_reference("libheif_grid", 3, 1);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (width, height));
    let mut worst = 0;
    for ((x, y), expected) in reference_positions(width, height).zip(&reference) {
        let got = px(&image, x, y);
        for c in 0..3 {
            let diff = (i64::from(got[c]) - i64::from(expected[c])).abs();
            worst = worst.max(diff);
            assert!(diff <= 3, "({x}, {y}): {got:?} vs libheif {expected:?}");
        }
    }
    eprintln!("worst difference from libheif: {worst}");

    let metadata = read_metadata(&file).expect("metadata");
    assert_eq!((metadata.width, metadata.height), (width, height));
    assert_eq!(metadata.bit_depth, 8);
    assert!(!metadata.has_alpha);

    // The thumbnail is listed and decodes with the same orientation.
    let listed = thumbnails(&file).expect("thumbnails");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].width.max(listed[0].height), 48);
    let thumbnail = decode_thumbnail(&file, 0)
        .expect("decode")
        .expect("thumbnail");
    assert_eq!(
        (thumbnail.width, thumbnail.height),
        (listed[0].width, listed[0].height)
    );
    assert!(thumbnail.width < thumbnail.height, "thumbnail not rotated");
}

/// A libheif-written 10-bit file with alpha, which libheif codes as a
/// monochrome (4:0:0) picture: colour and alpha match libheif at 16 bits.
#[test]
fn matches_libheif_on_its_ten_bit_file() {
    let file = libheif_file("libheif_10bit_alpha");
    let (width, height, reference) = libheif_reference("libheif_10bit_alpha", 4, 2);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (width, height));
    let Pixels::Rgba16(buf) = &image.pixels else {
        panic!("expected Rgba16");
    };
    for ((x, y), expected) in reference_positions(width, height).zip(&reference) {
        let i = ((y * width + x) * 4) as usize;
        for c in 0..4 {
            // Colour differs by chroma upsampling. Alpha is the same
            // decoded sample, widened to 16 bits a little differently.
            let tolerance = if c < 3 { 3 * 257 } else { 64 };
            let diff = (i64::from(buf[i + c]) - i64::from(expected[c])).abs();
            assert!(
                diff <= tolerance,
                "({x}, {y}) channel {c}: {} vs libheif {}",
                buf[i + c],
                expected[c]
            );
        }
    }

    let metadata = read_metadata(&file).expect("metadata");
    assert_eq!(metadata.bit_depth, 10);
    assert!(metadata.has_alpha);
}

/// The alpha picture of the libheif 10-bit fixture as an `hvc1` item of its
/// own, with `props` after its hvcC: a monochrome (4:0:0) 10-bit 96x64
/// codestream holding a gradient from 0 on the left to full scale on the
/// right.
fn monochrome_item(id: u32, props: Props) -> TestItem {
    let file = libheif_file("libheif_10bit_alpha");
    let container = boxes::parse(&file).expect("parse");
    let alpha = find_alpha_item(&container, container.primary_item).expect("alpha item");
    let record = container.hvcc(alpha).expect("hvcC");
    let sps = hevc::parse_hvcc(record)
        .expect("parse hvcC")
        .sps()
        .expect("SPS");
    assert_eq!(
        (
            sps.chroma_format_idc,
            sps.bit_depth_luma,
            sps.width,
            sps.height
        ),
        (0, 10, 96, 64)
    );
    let mut all = vec![(true, tb::plain_box(b"hvcC", record))];
    all.extend(props);
    TestItem {
        id,
        item_type: *b"hvc1",
        payload: container.item_payload(alpha).expect("payload"),
        props: all,
    }
}

/// libheif's decode of that gradient (the fixture's alpha channel) at
/// `(x, y)`, which must be one of the reference positions.
fn monochrome_reference(x: u32, y: u32) -> i64 {
    let (width, _, reference) = libheif_reference("libheif_10bit_alpha", 4, 2);
    i64::from(reference[((y / 4) * width.div_ceil(4) + x / 4) as usize][3])
}

/// Full-range nclx, so that a grey level is the luma sample scaled to 16
/// bits, as alpha is.
fn nclx_full_range() -> Vec<u8> {
    tb::colr_nclx(1, 13, 6, true)
}

/// A monochrome picture as the image itself decodes to grey.
#[test]
fn decodes_monochrome_picture() {
    let item = monochrome_item(1, vec![(false, nclx_full_range())]);
    let file = tb::make_heic(&[item], 1, &[]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (96, 64));
    let Pixels::Rgb16(buf) = &image.pixels else {
        panic!("expected Rgb16");
    };
    for (x, y) in reference_positions(96, 64) {
        let p = &buf[((y * 96 + x) * 3) as usize..][..3];
        assert!(
            p[0] == p[1] && p[1] == p[2],
            "({x}, {y}): {p:?} is not grey"
        );
        let expected = monochrome_reference(x, y);
        assert!(
            (i64::from(p[0]) - expected).abs() <= 64,
            "({x}, {y}): {} vs libheif {expected}",
            p[0]
        );
    }
    // The gradient really is one: dark on the left, light on the right.
    assert!(buf[0] < 2000 && buf[95 * 3] > 63000);

    let metadata = read_metadata(&file).expect("metadata");
    assert_eq!((metadata.width, metadata.height), (96, 64));
    assert_eq!(metadata.bit_depth, 10);
    assert!(!metadata.has_alpha);
}

/// With no nclx box the monochrome picture's range comes from its SPS VUI
/// or the limited-range default, as for colour: it still decodes to grey.
#[test]
fn decodes_monochrome_picture_without_nclx() {
    let file = tb::make_heic(&[monochrome_item(1, vec![])], 1, &[]);
    let image = decode_bytes(&file).expect("decode");
    let Pixels::Rgb16(buf) = &image.pixels else {
        panic!("expected Rgb16");
    };
    assert_eq!(buf.len(), 96 * 64 * 3);
    assert!(buf
        .as_chunks::<3>()
        .0
        .iter()
        .all(|p| p[0] == p[1] && p[1] == p[2]));
    assert!(buf[0] < 2000 && buf[95 * 3] > 63000);
}

/// A grid of monochrome tiles assembles on a canvas without chroma and is
/// cropped like any other.
#[test]
fn decodes_monochrome_grid() {
    let items = [
        TestItem::grid(
            1,
            (1, 2),
            (150, 60),
            vec![(false, tb::ispe(150, 60)), (false, nclx_full_range())],
        ),
        monochrome_item(2, vec![(false, tb::ispe(96, 64))]),
        monochrome_item(3, vec![(false, tb::ispe(96, 64))]),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"dimg", 1, vec![2, 3])]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.width, image.height), (150, 60));
    let Pixels::Rgb16(buf) = &image.pixels else {
        panic!("expected Rgb16");
    };
    let grey = |x: u32, y: u32| {
        let p = &buf[((y * 150 + x) * 3) as usize..][..3];
        assert!(
            p[0] == p[1] && p[1] == p[2],
            "({x}, {y}): {p:?} is not grey"
        );
        i64::from(p[0])
    };
    for (x, y) in reference_positions(96, 60) {
        let expected = monochrome_reference(x, y);
        assert!((grey(x, y) - expected).abs() <= 64, "({x}, {y})");
        // The second tile repeats the gradient, as far as the crop shows it.
        if x + 96 < 150 {
            assert_eq!(grey(x + 96, y), grey(x, y), "({x}, {y})");
        }
    }
}

/// An 8-bit picture takes a 10-bit monochrome alpha, scaled to 8 bits.
#[test]
fn decodes_monochrome_alpha_at_another_bit_depth() {
    let aux = (
        false,
        tb::full_box(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"),
    );
    let items = [
        TestItem::grid(
            1,
            (1, 2),
            (96, 64),
            vec![(false, tb::ispe(96, 64)), (false, nclx_601())],
        ),
        TestItem::coded(2, "flat_red_64", vec![]),
        TestItem::coded(3, "flat_red_64", vec![]),
        monochrome_item(4, vec![aux]),
    ];
    let refs = [(*b"dimg", 1, vec![2, 3]), (*b"auxl", 4, vec![1])];
    let image = decode_bytes(&tb::make_heic(&items, 1, &refs)).expect("decode");
    assert_eq!((image.width, image.height), (96, 64));
    let Pixels::Rgba8(buf) = &image.pixels else {
        panic!("expected Rgba8");
    };
    for (x, y) in reference_positions(96, 64) {
        let p = &buf[((y * 96 + x) * 4) as usize..][..4];
        assert!((i16::from(p[0]) - 254).abs() <= 1 && p[1] <= 1 && p[2] <= 1);
        let expected = monochrome_reference(x, y) >> 8;
        assert!(
            (i64::from(p[3]) - expected).abs() <= 1,
            "({x}, {y}): alpha {} vs libheif {expected}",
            p[3]
        );
    }
}

/// A 10-bit picture with an 8-bit 4:2:0 alpha comes out as Rgba16, alpha
/// scaled to the full 16-bit range.
#[test]
fn decodes_ten_bit_with_alpha_to_rgba16() {
    let items = [
        TestItem::coded(1, "flat_mid_64_10bit", vec![(false, nclx_601())]),
        TestItem::coded(
            2,
            "flat_gray_64",
            vec![(
                false,
                tb::full_box(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"),
            )],
        ),
    ];
    let file = tb::make_heic(&items, 1, &[(*b"auxl", 2, vec![1])]);
    let image = decode_bytes(&file).expect("decode");
    assert_eq!((image.channels(), image.bit_depth()), (4, 16));
    let Pixels::Rgba16(buf) = &image.pixels else {
        panic!("expected Rgba16");
    };
    for p in buf.as_chunks::<4>().0 {
        assert!((i32::from(p[0]) - 33516).abs() <= 2, "colour {}", p[0]);
        assert!((i32::from(p[3]) - 128 * 257).abs() <= 257, "alpha {}", p[3]);
    }
    let rgba = image.to_rgba8();
    assert_eq!(rgba.len(), 64 * 64 * 4);
    assert!((i16::from(rgba[3]) - 128).abs() <= 1);
}

/// read_metadata predicts the decoded size for every mix of crop, rotation
/// and mirror, in any order.
#[test]
fn metadata_size_matches_decoded_size_for_all_transforms() {
    let cases: Vec<Props> = vec![
        vec![],
        vec![(true, tb::irot(1))],
        vec![(true, tb::irot(2))],
        vec![(true, tb::irot(3))],
        vec![(true, tb::imir(0))],
        vec![(true, tb::imir(1))],
        vec![(true, tb::clap(60, 40))],
        vec![(true, tb::clap(60, 40)), (true, tb::irot(1))],
        vec![(true, tb::irot(1)), (true, tb::clap(40, 60))],
        vec![(true, tb::irot(3)), (true, tb::imir(1))],
        vec![
            (true, tb::clap(99, 21)),
            (true, tb::irot(1)),
            (true, tb::imir(0)),
        ],
    ];
    for transforms in cases {
        let description = format!("{} transforms", transforms.len());
        let file = grid_heic("flat_red_64", "flat_blue_64", 100, 50, transforms);
        let metadata = read_metadata(&file).expect("metadata");
        let image = decode_bytes(&file).expect("decode");
        assert_eq!(
            (metadata.width, metadata.height),
            (image.width, image.height),
            "{description}"
        );
    }
}

/// Corrupted and truncated files (committed fixtures with bytes flipped or
/// cut off) give errors or images, never panics.
#[test]
fn mutated_files_never_panic() {
    let mut files = vec![
        libheif_file("libheif_grid"),
        libheif_file("libheif_10bit_alpha"),
        grid_heic(
            "flat_red_64",
            "flat_blue_64",
            100,
            50,
            vec![(true, tb::irot(1))],
        ),
    ];
    files.push(single_item_heic("flat_red_64_444"));
    // Below the size that decodes on several threads: a corrupt picture
    // decoded with threads runs to its end before reporting the error,
    // which makes hundreds of them slow in a debug build.
    // `corrupt_threaded_picture_is_an_error` covers that path.
    let limits = Limits {
        max_pixels: 1 << 19,
        max_item_payload_bytes: 1 << 20,
        ..Limits::default()
    };
    let exercise = |data: &[u8]| {
        let _ = decode_bytes_with(data, &limits);
        let _ = read_metadata(data);
        let _ = thumbnails(data);
        let _ = decode_thumbnail_with(data, 0, &limits);
    };
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for file in &files {
        for len in (0..file.len()).step_by(file.len() / 64 + 1) {
            exercise(&file[..len]);
        }
        for _ in 0..200 {
            let mut mutated = file.clone();
            for _ in 0..=next() % 4 {
                let at = (next() % mutated.len() as u64) as usize;
                mutated[at] ^= (next() % 255 + 1) as u8;
            }
            exercise(&mutated);
        }
    }
}

/// A 1024x1024 single picture is large enough to decode on several
/// threads, and comes out the same as on one.
#[test]
fn decodes_large_single_picture_on_threads() {
    let image = decode_bytes(&libheif_file("libheif_1024")).expect("decode");
    assert_eq!((image.width, image.height), (1024, 1024));
    // The pattern: red rises left to right, green top to bottom.
    assert!(px(&image, 0, 0)[0] < 16, "{:?}", px(&image, 0, 0));
    assert!(px(&image, 1023, 0)[0] > 240, "{:?}", px(&image, 1023, 0));
    assert!(px(&image, 0, 1023)[1] > 240, "{:?}", px(&image, 0, 1023));

    let file = libheif_file("libheif_1024");
    let container = boxes::parse(&file).expect("parse");
    let id = container.primary_item;
    let threaded = crate::decode::decode_coded_item(&container, id, &Limits::default(), true)
        .expect("threaded");
    let single = crate::decode::decode_coded_item(&container, id, &Limits::default(), false)
        .expect("single thread");
    assert!(threaded.y == single.y && threaded.u == single.u && threaded.v == single.v);
}

/// Slice data errors in a picture decoded on several threads surface after
/// the decode finishes, and still fail it.
#[test]
fn corrupt_threaded_picture_is_an_error() {
    let mut file = libheif_file("libheif_1024");
    let container = boxes::parse(&file).expect("parse");
    let location = &container.locations[&container.primary_item];
    let (offset, length) = location.extents[0];
    let start = (location.base_offset + offset) as usize;
    let end = start + length as usize;
    // Keep the first NAL's length prefix and slice header; scramble the rest.
    for byte in &mut file[start + 64..end] {
        *byte ^= 0x5A;
    }
    assert!(decode_bytes(&file).is_err());
}
