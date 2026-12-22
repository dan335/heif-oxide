//! Colour: choosing an item's colour description, and converting planar
//! YCbCr to interleaved display-ready RGB.
//!
//! Decoded HEVC frames arrive as planar YCbCr (4:2:0 or 4:4:4) or as a
//! single luma plane (monochrome, 4:0:0), 8 to 12 bits. This module holds them in a uniform u16-plane representation (so grid
//! tiles can be blitted into one canvas regardless of storage width), then
//! converts to interleaved RGB using the `colr`/nclx colour description (or,
//! when the container has none, the equivalent fields from the HEVC SPS
//! VUI):
//!
//! - matrix coefficients (BT.601 / BT.709 / BT.2020, identity, and others;
//!   unspecified means BT.601) and full/limited range select the
//!   YCbCr→R'G'B' math;
//! - colour primaries 12 (Display P3 — the iPhone default) and 9 (BT.2020)
//!   are converted to sRGB primaries through linear light, so output is
//!   always display-ready sRGB;
//! - the transfer curve is treated as sRGB for that linearization (correct
//!   for Apple files, which tag transfer 13 = sRGB; a reasonable
//!   approximation for BT.709-tagged content).
//!
//! 4:2:0 chroma is upsampled bilinearly assuming HEVC's default siting
//! (co-sited with luma horizontally on the left, centred vertically).
//! Monochrome pictures become grey: R = G = B = luma.

use rust_h265::Frame;

use crate::boxes::{ColorProperty, Container, Property};
use crate::error::HeifError;
use crate::{hevc, item, parallel};

/// The `colr` nclx colour description (CICP code points, H.273 numbering).
#[derive(Debug, Clone, Copy)]
pub struct Nclx {
    /// Colour primaries (1 = BT.709/sRGB, 9 = BT.2020, 12 = Display P3).
    pub primaries: u16,
    /// Transfer characteristics (1 = BT.709, 13 = sRGB, 16 = PQ, 18 = HLG).
    pub transfer: u16,
    /// Matrix coefficients (0 = identity/GBR, 1 = BT.709, 6 = BT.601,
    /// 9 = BT.2020).
    pub matrix: u16,
    /// Full-range samples rather than limited ("video") range.
    pub full_range: bool,
}

/// Defaults when a file carries no colour information: sRGB primaries and
/// transfer, BT.601 matrix, limited range. This is what libheif assumes
/// (with libde265, whose SPS defaults to limited range), and limited range
/// is H.265's inferred `video_full_range_flag`.
impl Default for Nclx {
    fn default() -> Self {
        Nclx {
            primaries: 1,
            transfer: 13,
            matrix: 6,
            full_range: false,
        }
    }
}

/// What the container declared about colour, for callers that want to know
/// what conversions were applied. Pixels are always delivered as sRGB.
#[derive(Debug, Clone, Default)]
pub struct ColorInfo {
    /// The `colr` nclx description, if present. When it is absent the
    /// decoder falls back to the colour signalling inside the HEVC
    /// bitstream (the SPS VUI), and only then to its defaults (BT.601
    /// matrix, limited range, sRGB primaries).
    pub nclx: Option<Nclx>,
    /// An ICC profile was present (noted, not applied).
    pub icc_present: bool,
}

/// What the container declares about an item's colour: its own `colr`
/// boxes, and for a grid without an nclx box, its first tile's.
pub fn container_color_info(container: &Container<'_>, item_id: u32) -> ColorInfo {
    let mut info = ColorInfo::default();
    let visit = |id: u32, info: &mut ColorInfo| {
        for (_, property) in container.item_properties(id) {
            match property {
                Property::Colr(ColorProperty::Nclx {
                    primaries,
                    transfer,
                    matrix,
                    full_range,
                }) => {
                    info.nclx.get_or_insert(Nclx {
                        primaries: *primaries,
                        transfer: *transfer,
                        matrix: *matrix,
                        full_range: *full_range,
                    });
                }
                Property::Colr(ColorProperty::Icc) => info.icc_present = true,
                _ => {}
            }
        }
    };
    visit(item_id, &mut info);
    if info.nclx.is_none() {
        if let Some(first_tile) = container.referenced_items(item_id, b"dimg").first() {
            visit(*first_tile, &mut info);
        }
    }
    info
}

/// The colour description to convert an item with: the container's nclx
/// if it declares one, else what the coded picture's SPS VUI signals
/// (H.265 §E.2.1) over the defaults.
///
/// iPhone photos are the common VUI case: they carry an ICC profile instead
/// of nclx, and their bitstream says full range, BT.601 matrix, Display P3
/// primaries. Treating them as the limited-range default crushes shadows
/// and clips highlights.
pub fn effective_nclx(container: &Container<'_>, item_id: u32, declared: &ColorInfo) -> Nclx {
    declared
        .nclx
        .unwrap_or_else(|| bitstream_nclx(container, item_id))
}

/// Best-effort: a missing or unparseable SPS leaves the defaults in place.
fn bitstream_nclx(container: &Container<'_>, item_id: u32) -> Nclx {
    /// CICP code point meaning "unspecified": carries no information.
    const UNSPECIFIED: u8 = 2;

    let mut nclx = Nclx::default();
    let vui = item::coded_item(container, item_id)
        .and_then(|coded| container.hvcc(coded))
        .and_then(|record| hevc::parse_hvcc(record).ok())
        .and_then(|config| config.sps())
        .and_then(|sps| sps.colour);
    if let Some(vui) = vui {
        nclx.full_range = vui.full_range;
        if let Some((primaries, transfer, matrix)) = vui.description {
            if primaries != UNSPECIFIED {
                nclx.primaries = u16::from(primaries);
            }
            if transfer != UNSPECIFIED {
                nclx.transfer = u16::from(transfer);
            }
            if matrix != UNSPECIFIED {
                nclx.matrix = u16::from(matrix);
            }
        }
    }
    nclx
}

/// Planar YCbCr image, 4:2:0, 4:4:4 or monochrome, with u16 sample storage
/// (holds 8-bit values unscaled; the bit depths say how many bits are
/// meaningful).
pub struct YuvImage {
    pub width: usize,
    pub height: usize,
    /// Luma bit depth.
    pub bit_depth: u8,
    /// Chroma bit depth (`BitDepthC`). Normally the luma depth, but HEVC
    /// may code chroma at a different one.
    pub chroma_bit_depth: u8,
    /// `log2(SubWidthC)` / `log2(SubHeightC)`: 1 for a subsampled chroma
    /// dimension (both in 4:2:0), 0 for full resolution (both in 4:4:4).
    pub chroma_shift_w: u32,
    pub chroma_shift_h: u32,
    /// A 4:0:0 picture: luma only. The chroma planes are empty and the
    /// chroma shifts and bit depth mean nothing.
    pub monochrome: bool,
    /// Luma plane, `width * height`.
    pub y: Vec<u16>,
    /// Chroma planes, `chroma_width() * chroma_height()`; empty when
    /// monochrome.
    pub u: Vec<u16>,
    pub v: Vec<u16>,
}

/// The chroma layout of the formats rust_h265 decodes (spec table 6-1), as
/// `(monochrome, chroma_shift_w, chroma_shift_h)`: 4:2:0 halves both chroma
/// dimensions, 4:4:4 keeps them at full size, 4:0:0 has no chroma at all.
fn chroma_layout(chroma_format_idc: u32) -> Result<(bool, u32, u32), HeifError> {
    match chroma_format_idc {
        0 => Ok((true, 0, 0)),
        1 => Ok((false, 1, 1)),
        3 => Ok((false, 0, 0)),
        other => Err(HeifError::Unsupported(format!(
            "HEVC chroma_format_idc {other} (only 4:0:0, 4:2:0 and 4:4:4 are supported)"
        ))),
    }
}

/// Samples in one chroma plane of a `width` x `height` picture.
fn chroma_plane_size(
    width: usize,
    height: usize,
    (monochrome, chroma_shift_w, chroma_shift_h): (bool, u32, u32),
) -> (usize, usize) {
    if monochrome {
        (0, 0)
    } else {
        (
            width.div_ceil(1 << chroma_shift_w),
            height.div_ceil(1 << chroma_shift_h),
        )
    }
}

impl YuvImage {
    fn chroma_layout(&self) -> (bool, u32, u32) {
        (self.monochrome, self.chroma_shift_w, self.chroma_shift_h)
    }

    /// Width of each chroma plane (0 when monochrome).
    pub fn chroma_width(&self) -> usize {
        chroma_plane_size(self.width, self.height, self.chroma_layout()).0
    }

    /// Height of each chroma plane (0 when monochrome).
    pub fn chroma_height(&self) -> usize {
        chroma_plane_size(self.width, self.height, self.chroma_layout()).1
    }

    /// An all-black canvas, used as the target for grid assembly, with the
    /// bit depths and chroma layout of `tile` (one of the tiles that are
    /// blitted in).
    pub fn black_like(width: usize, height: usize, tile: &YuvImage) -> Self {
        let (cw, ch) = chroma_plane_size(width, height, tile.chroma_layout());
        // Black in YCbCr is Y=0 (or 16 in limited range — irrelevant, every
        // canvas pixel gets overwritten by a tile), Cb=Cr=half scale.
        let half = 1u16 << (tile.chroma_bit_depth - 1);
        YuvImage {
            width,
            height,
            bit_depth: tile.bit_depth,
            chroma_bit_depth: tile.chroma_bit_depth,
            chroma_shift_w: tile.chroma_shift_w,
            chroma_shift_h: tile.chroma_shift_h,
            monochrome: tile.monochrome,
            y: vec![0; width * height],
            u: vec![half; cw * ch],
            v: vec![half; cw * ch],
        }
    }

    /// Wrap a decoded `rust_h265::Frame`, normalizing both storage widths to
    /// u16 and validating the plane sizes. The frame reports only the luma
    /// bit depth, so the chroma depth comes from the SPS.
    pub fn from_frame(frame: &Frame, chroma_bit_depth: u8) -> Result<Self, HeifError> {
        if !(8..=16).contains(&chroma_bit_depth) {
            return Err(HeifError::Codec(format!(
                "chroma bit depth {chroma_bit_depth}"
            )));
        }
        let layout = chroma_layout(frame.chroma_format_idc)?;
        let (monochrome, chroma_shift_w, chroma_shift_h) = layout;
        let width = frame.width as usize;
        let height = frame.height as usize;
        // Monochrome frames come with empty chroma planes.
        let (cw, ch) = chroma_plane_size(width, height, layout);
        let widen = |plane: &rust_h265::PixelData,
                     expect: usize,
                     name: &str|
         -> Result<Vec<u16>, HeifError> {
            let out: Vec<u16> = match plane {
                rust_h265::PixelData::U8(v) => v.iter().map(|&s| s as u16).collect(),
                rust_h265::PixelData::U16(v) => v.clone(),
            };
            if out.len() != expect {
                return Err(HeifError::Codec(format!(
                    "decoded {name} plane is {} samples, expected {expect}",
                    out.len()
                )));
            }
            Ok(out)
        };
        Ok(YuvImage {
            width,
            height,
            bit_depth: frame.bit_depth,
            chroma_bit_depth,
            chroma_shift_w,
            chroma_shift_h,
            monochrome,
            y: widen(&frame.y, width * height, "luma")?,
            u: widen(&frame.u, cw * ch, "Cb")?,
            v: widen(&frame.v, cw * ch, "Cr")?,
        })
    }

    /// Copy `tile` into this canvas with its top-left at `(x, y)` (luma
    /// coordinates), clipping to the canvas edges. `(x, y)` must be a
    /// multiple of the chroma subsampling so the chroma grids stay aligned —
    /// grid tiling guarantees this for every sane file (tile offsets are
    /// multiples of the tile size).
    pub fn blit(&mut self, tile: &YuvImage, x: usize, y: usize) -> Result<(), HeifError> {
        if tile.chroma_layout() != self.chroma_layout() {
            return Err(HeifError::Invalid(
                "grid tiles with mixed chroma formats".into(),
            ));
        }
        if !x.is_multiple_of(1 << self.chroma_shift_w)
            || !y.is_multiple_of(1 << self.chroma_shift_h)
        {
            return Err(HeifError::Unsupported(
                "grid tiles at offsets that misalign the chroma grid".into(),
            ));
        }
        if tile.bit_depth != self.bit_depth
            || (!self.monochrome && tile.chroma_bit_depth != self.chroma_bit_depth)
        {
            return Err(HeifError::Invalid(
                "grid tiles with mixed bit depths".into(),
            ));
        }
        // Luma rows.
        let copy_w = tile.width.min(self.width.saturating_sub(x));
        let copy_h = tile.height.min(self.height.saturating_sub(y));
        for row in 0..copy_h {
            let src = &tile.y[row * tile.width..row * tile.width + copy_w];
            let dst_start = (y + row) * self.width + x;
            self.y[dst_start..dst_start + copy_w].copy_from_slice(src);
        }
        // Chroma rows (both planes share geometry; none when monochrome).
        let (xc, yc) = (x >> self.chroma_shift_w, y >> self.chroma_shift_h);
        let (scw, dcw) = (tile.chroma_width(), self.chroma_width());
        let copy_cw = scw.min(dcw.saturating_sub(xc));
        let copy_ch = tile
            .chroma_height()
            .min(self.chroma_height().saturating_sub(yc));
        for row in 0..copy_ch {
            let s = row * scw;
            let d = (yc + row) * dcw + xc;
            self.u[d..d + copy_cw].copy_from_slice(&tile.u[s..s + copy_cw]);
            self.v[d..d + copy_cw].copy_from_slice(&tile.v[s..s + copy_cw]);
        }
        Ok(())
    }
}

/// Interleaved RGB output buffer; storage width follows the source bit
/// depth (8-bit sources → `Rgb8`, 10/12-bit → `Rgb16` scaled to 0..65535).
pub enum RgbBuffer {
    Rgb8(Vec<u8>),
    Rgb16(Vec<u16>),
}

/// How a picture's Y'CbCr samples map back to R'G'B'.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Matrix {
    /// A luma/colour-difference matrix with these Kr/Kb weights.
    Weights { kr: f32, kb: f32 },
    /// Matrix coefficients 0 (identity): the planes hold G, B and R.
    Identity,
}

/// The matrix for a CICP `matrix_coefficients` code (H.273 Table 4).
///
/// Unspecified, reserved and unsupported codes use BT.601, as libheif does:
/// it is what HEIF writers mean when they leave the matrix out.
fn matrix(matrix_coefficients: u16, primaries: u16) -> Matrix {
    const BT601: Matrix = Matrix::Weights {
        kr: 0.299,
        kb: 0.114,
    };
    const BT709: Matrix = Matrix::Weights {
        kr: 0.2126,
        kb: 0.0722,
    };
    const BT2020: Matrix = Matrix::Weights {
        kr: 0.2627,
        kb: 0.0593,
    };
    match matrix_coefficients {
        0 => Matrix::Identity,
        1 => BT709,
        4 => Matrix::Weights { kr: 0.30, kb: 0.11 }, // FCC
        5 | 6 => BT601,                              // Apple HEIC tags 6
        7 => Matrix::Weights {
            kr: 0.212,
            kb: 0.087,
        }, // SMPTE 240M
        9 | 10 => BT2020,
        // Chromaticity-derived: the weights follow from the primaries.
        12 | 13 => match primaries {
            1 => BT709,
            9 => BT2020,
            12 => Matrix::Weights {
                kr: 0.228_975,
                kb: 0.079_287,
            }, // Display P3
            _ => BT601,
        },
        _ => BT601,
    }
}

/// sRGB EOTF (decode gamma) for one channel.
fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// sRGB OETF (encode gamma) for one channel.
fn linear_to_srgb(v: f32) -> f32 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// Interpolated lookup tables for the two sRGB transfer curves.
///
/// The gamut conversion needs three decodes and three encodes per pixel.
/// Calling `powf` for each one adds roughly half again to the time of a
/// whole 24-megapixel decode; linear interpolation over these tables
/// reproduces the exact curves to well under 1/100 of a 16-bit code value.
struct SrgbTables {
    /// `srgb_to_linear(i / STEPS)`.
    to_linear: Vec<f32>,
    /// `linear_to_srgb((i / STEPS)²)`. Indexing by the square root of the
    /// linear value flattens the curve's steep start, so a uniformly
    /// spaced table stays accurate in the shadows.
    from_linear_sqrt: Vec<f32>,
}

impl SrgbTables {
    /// Intervals per table (each table has `STEPS + 1` entries).
    const STEPS: usize = 4096;

    /// The process-wide tables, built on first use.
    fn get() -> &'static SrgbTables {
        static TABLES: std::sync::OnceLock<SrgbTables> = std::sync::OnceLock::new();
        TABLES.get_or_init(|| {
            let at = |i: usize| i as f32 / Self::STEPS as f32;
            SrgbTables {
                to_linear: (0..=Self::STEPS).map(|i| srgb_to_linear(at(i))).collect(),
                from_linear_sqrt: (0..=Self::STEPS)
                    .map(|i| linear_to_srgb(at(i) * at(i)))
                    .collect(),
            }
        })
    }

    /// Interpolate `table` at `position`, which must be within 0.0..=1.0.
    fn lookup(table: &[f32], position: f32) -> f32 {
        let scaled = position * Self::STEPS as f32;
        let index = (scaled as usize).min(Self::STEPS - 1);
        let low = table[index];
        low + (table[index + 1] - low) * (scaled - index as f32)
    }

    /// sRGB EOTF for a value within 0.0..=1.0.
    fn decode(&self, v: f32) -> f32 {
        Self::lookup(&self.to_linear, v)
    }

    /// sRGB OETF for a value within 0.0..=1.0.
    fn encode(&self, v: f32) -> f32 {
        Self::lookup(&self.from_linear_sqrt, v.sqrt())
    }
}

/// Linear-light RGB→RGB matrix converting the tagged primaries to sRGB,
/// or `None` when the pixels are already sRGB (or we don't know better).
fn primaries_to_srgb_matrix(primaries: u16) -> Option<[[f32; 3]; 3]> {
    match primaries {
        // Display P3 (D65) → sRGB.
        12 => Some([
            [1.224_940_2, -0.224_940_18, 0.0],
            [-0.042_056_95, 1.042_056_9, 0.0],
            [-0.019_637_55, -0.078_636_05, 1.098_273_6],
        ]),
        // BT.2020 → sRGB.
        9 => Some([
            [1.660_491, -0.587_641_1, -0.072_849_86],
            [-0.124_550_47, 1.132_899_9, -0.008_349_42],
            [-0.018_150_76, -0.100_578_9, 1.118_729_7],
        ]),
        _ => None,
    }
}

/// Convert a monochrome image to interleaved RGB: every pixel is the grey
/// R' = G' = B' = Y', after range expansion.
///
/// Nothing else in the colour description applies. With no colour
/// difference every matrix gives that grey, and a grey stays the same grey
/// under the gamut conversions, whose primaries all share the D65 white.
fn gray_to_rgb(img: &YuvImage, nclx: &Nclx) -> RgbBuffer {
    let (y_off, y_span) = if nclx.full_range {
        (0.0, ((1u32 << img.bit_depth) - 1) as f32)
    } else {
        let scale = (1u32 << (img.bit_depth - 8)) as f32;
        (16.0 * scale, 219.0 * scale)
    };
    let level = |sample: u16| ((f32::from(sample) - y_off) / y_span).clamp(0.0, 1.0);
    if img.bit_depth == 8 {
        let gray = |&sample: &u16| [(level(sample) * 255.0 + 0.5) as u8; 3];
        RgbBuffer::Rgb8(img.y.iter().flat_map(gray).collect())
    } else {
        let gray = |&sample: &u16| [(level(sample) * 65535.0 + 0.5) as u16; 3];
        RgbBuffer::Rgb16(img.y.iter().flat_map(gray).collect())
    }
}

/// Convert a YUV image to interleaved RGB, applying the nclx description.
///
/// Row-parallel across available cores — a 12-megapixel conversion is a
/// few hundred milliseconds single-threaded, which is worth splitting.
pub fn yuv_to_rgb(img: &YuvImage, nclx: &Nclx) -> RgbBuffer {
    if img.monochrome {
        return gray_to_rgb(img, nclx);
    }
    let matrix = matrix(nclx.matrix, nclx.primaries);
    let primaries_matrix = primaries_to_srgb_matrix(nclx.primaries);
    let srgb = SrgbTables::get();

    // Range expansion: limited range puts Y in [16..235]*2^(d-8) and chroma
    // in [16..240]*2^(d-8); full range uses the whole code range. Luma and
    // chroma each follow their own bit depth.
    let y_scale = (1u32 << (img.bit_depth - 8)) as f32;
    let y_max = ((1u32 << img.bit_depth) - 1) as f32;
    let c_scale = (1u32 << (img.chroma_bit_depth - 8)) as f32;
    let c_max = ((1u32 << img.chroma_bit_depth) - 1) as f32;
    let (y_off, y_span, c_span) = if nclx.full_range {
        (0.0, y_max, c_max)
    } else {
        (16.0 * y_scale, 219.0 * y_scale, 224.0 * c_scale)
    };
    // Colour differences are centred: at 2^(d-1) exactly in full range,
    // 128*2^(d-8) (the same value) in limited range. Identity-coded planes
    // hold plain B and R, offset like luma.
    let c_off = match (matrix, nclx.full_range) {
        (Matrix::Identity, true) => 0.0,
        (Matrix::Identity, false) => 16.0 * c_scale,
        (Matrix::Weights { .. }, _) => 128.0 * c_scale,
    };

    let cw = img.chroma_width();
    let ch = img.chroma_height();
    let w = img.width;
    let is_8bit = img.bit_depth == 8;
    let mut out8 = if is_8bit {
        vec![0u8; w * img.height * 3]
    } else {
        Vec::new()
    };
    let mut out16 = if is_8bit {
        Vec::new()
    } else {
        vec![0u16; w * img.height * 3]
    };

    // One closure converts a strip of rows [row_start, row_end) into the
    // matching slice of the output buffer; threads each take a strip.
    let convert_rows = |row_start: usize, rows8: &mut [u8], rows16: &mut [u16]| {
        for (local_row, y_coord) in (row_start..).enumerate().take(if is_8bit {
            rows8.len() / (w * 3)
        } else {
            rows16.len() / (w * 3)
        }) {
            // Vertical chroma position: subsampled (4:2:0) samples are
            // centred between luma rows, so luma row y maps to chroma
            // coordinate (y - 0.5) / 2; full-resolution (4:4:4) samples are
            // co-sited, so row y maps to y.
            let cy = if img.chroma_shift_h == 1 {
                (y_coord as f32 - 0.5) / 2.0
            } else {
                y_coord as f32
            }
            .clamp(0.0, (ch - 1) as f32);
            let cy0 = cy.floor() as usize;
            let cy1 = (cy0 + 1).min(ch - 1);
            let fy = cy - cy0 as f32;
            for x in 0..w {
                // Horizontal chroma position: co-sited left → chroma sample
                // i sits at luma column i * SubWidthC, so column x maps to
                // x / 2 in 4:2:0 and to x in 4:4:4.
                let cx =
                    (x as f32 / (1u32 << img.chroma_shift_w) as f32).clamp(0.0, (cw - 1) as f32);
                let cx0 = cx.floor() as usize;
                let cx1 = (cx0 + 1).min(cw - 1);
                let fx = cx - cx0 as f32;

                let sample = |plane: &[u16]| -> f32 {
                    let s00 = plane[cy0 * cw + cx0] as f32;
                    let s01 = plane[cy0 * cw + cx1] as f32;
                    let s10 = plane[cy1 * cw + cx0] as f32;
                    let s11 = plane[cy1 * cw + cx1] as f32;
                    s00 * (1.0 - fx) * (1.0 - fy)
                        + s01 * fx * (1.0 - fy)
                        + s10 * (1.0 - fx) * fy
                        + s11 * fx * fy
                };

                let yv = ((img.y[y_coord * w + x] as f32 - y_off) / y_span).clamp(0.0, 1.0);
                let cb = (sample(&img.u) - c_off) / c_span;
                let cr = (sample(&img.v) - c_off) / c_span;

                let (mut r, mut g, mut b) = match matrix {
                    // Standard YCbCr → R'G'B' from the Kr/Kb weights.
                    Matrix::Weights { kr, kb } => {
                        let r = yv + 2.0 * (1.0 - kr) * cr;
                        let b = yv + 2.0 * (1.0 - kb) * cb;
                        (r, (yv - kr * r - kb * b) / (1.0 - kr - kb), b)
                    }
                    Matrix::Identity => (cr, yv, cb),
                };

                if let Some(m) = &primaries_matrix {
                    // Convert wide-gamut primaries to sRGB through linear
                    // light, clamping out-of-gamut results.
                    let rl = srgb.decode(r.clamp(0.0, 1.0));
                    let gl = srgb.decode(g.clamp(0.0, 1.0));
                    let bl = srgb.decode(b.clamp(0.0, 1.0));
                    r = srgb.encode((m[0][0] * rl + m[0][1] * gl + m[0][2] * bl).clamp(0.0, 1.0));
                    g = srgb.encode((m[1][0] * rl + m[1][1] * gl + m[1][2] * bl).clamp(0.0, 1.0));
                    b = srgb.encode((m[2][0] * rl + m[2][1] * gl + m[2][2] * bl).clamp(0.0, 1.0));
                }

                let i = local_row * w * 3 + x * 3;
                if is_8bit {
                    rows8[i] = (r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    rows8[i + 1] = (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    rows8[i + 2] = (b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                } else {
                    rows16[i] = (r.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
                    rows16[i + 1] = (g.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
                    rows16[i + 2] = (b.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
                }
            }
        }
    };

    let rows_per_strip = img.height.div_ceil(parallel::thread_count()).max(1);
    let strip_len = rows_per_strip * w * 3;
    if is_8bit {
        parallel::for_each_chunk(&mut out8, strip_len, |index, strip| {
            convert_rows(index * rows_per_strip, strip, &mut []);
        });
        RgbBuffer::Rgb8(out8)
    } else {
        parallel::for_each_chunk(&mut out16, strip_len, |index, strip| {
            convert_rows(index * rows_per_strip, &mut [], strip);
        });
        RgbBuffer::Rgb16(out16)
    }
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod tests;
