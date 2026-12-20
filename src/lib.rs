//! # heif-oxide
//!
//! Pure-Rust HEIF/HEIC still-image decoder — no C dependencies, permissively
//! licensed (MIT OR Apache-2.0).
//!
//! Parses the ISOBMFF/HEIF container (ISO/IEC 23008-12) and decodes the HEVC
//! payload with [`rust_h265`], covering what real-world HEIC files use:
//!
//! - **iPhone photos**: grid-tiled primary images (tiles decoded in
//!   parallel), `irot`/`imir`/`clap` orientation, Display P3 → sRGB colour
//!   conversion, 8- and 10-bit HEVC.
//! - Single-picture `hvc1` files from other cameras and encoders.
//!
//! Output is display-ready sRGB, 8-bit (`Rgb8`) or 16-bit (`Rgb16`, for
//! 10/12-bit sources). Sample range, matrix and primaries come from the
//! container's `colr` nclx box or, when a file has none (iPhone photos carry
//! an ICC profile instead), from the HEVC bitstream's own VUI signalling.
//!
//! ```no_run
//! let image = heif_oxide::decode_file("photo.heic").unwrap();
//! println!("{}x{}, {} channels", image.width, image.height, image.channels());
//! let rgba = image.to_rgba8();
//! ```
//!
//! [`read_metadata`] returns the dimensions, bit depth, alpha presence and
//! colour information without decoding any pixels.
//!
//! For previews, [`decode_thumbnail`] decodes the file's embedded thumbnail
//! (312×416 on iPhone photos, a few milliseconds) when it is large enough,
//! and [`thumbnails`] lists the thumbnails without decoding them.
//!
//! ## Untrusted input
//!
//! Every decode runs under resource [`Limits`]: pixel counts (checked against
//! the HEVC bitstream, not just what the container declares), grid tile
//! count, assembled payload size and per-picture decoder memory.
//! [`decode_bytes`] and [`decode_file`] use [`Limits::default`]; a server
//! taking uploads can tighten them with [`decode_bytes_with`] (and
//! [`decode_thumbnail_with`] for thumbnails). Exceeding a limit is an
//! ordinary `Err`.
//!
//! ## Limitations
//!
//! - Decode only — there is no pure-Rust HEVC encoder to pair with.
//! - Pictures are decoded from 4:2:0 and 4:4:4 HEVC (some edited iPhone
//!   photos are 4:4:4); 4:2:2 streams are rejected with a clear error.
//! - Alpha auxiliary images are decoded when they are 4:2:0- or 4:4:4-coded;
//!   the more common monochrome (4:0:0) alpha is skipped (the underlying
//!   HEVC decoder does not support monochrome), yielding an image without
//!   alpha.
//! - AVIF (`av01` payloads) and JPEG-in-HEIF are rejected with a clear
//!   error, as are protected items and externally-referenced data.
//! - HDR transfer functions (PQ/HLG) are not tone-mapped; wide-gamut
//!   primaries are converted to sRGB assuming an sRGB-like transfer.

mod boxes;
mod bytes;
mod color;
mod error;
mod hevc;
mod sps;
#[cfg(test)]
pub(crate) mod test_builder;
mod transform;

use std::collections::HashSet;
use std::path::Path;

use boxes::{ColorProperty, Container, Property};
use color::{RgbBuffer, YuvImage};

pub use color::Nclx;
pub use error::HeifError;

const MAX_TRANSFORMS: usize = 4;

/// Resource limits applied before allocating item payloads and decoded pictures.
///
/// The struct is `#[non_exhaustive]`, so outside this crate it cannot be
/// built with a struct literal: start from [`Limits::default`] and set the
/// fields to change.
///
/// ```
/// let mut limits = heif_oxide::Limits::default();
/// limits.max_pixels = 24_000_000;
/// limits.max_grid_tiles = 256;
/// # let data: Vec<u8> = Vec::new();
/// let result = heif_oxide::decode_bytes_with(&data, &limits);
/// # assert!(result.is_err());
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Limits {
    /// Maximum pixels in a coded picture or a complete grid canvas, before
    /// cropping. A single coded picture is additionally capped at 35,651,584
    /// pixels, the largest picture any HEVC level allows, however high this
    /// is set.
    pub max_pixels: usize,
    /// Maximum number of tiles referenced by a grid.
    pub max_grid_tiles: usize,
    /// Maximum assembled payload size for each item, including repeated extents.
    pub max_item_payload_bytes: usize,
    /// Maximum HEVC-estimated memory for one picture, not the entire decode.
    pub max_picture_memory_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pixels: 100_000_000,
            max_grid_tiles: 1024,
            max_item_payload_bytes: 256 * 1024 * 1024,
            max_picture_memory_bytes: 512 * 1024 * 1024,
        }
    }
}

/// Interleaved pixel data. 8-bit sources produce the `*8` variants; 10- and
/// 12-bit sources produce `*16` (samples scaled to the full 0..65535 range).
/// `Rgba*` appears only when the file carries a decodable alpha auxiliary.
pub enum Pixels {
    /// 8-bit RGB, three samples per pixel.
    Rgb8(Vec<u8>),
    /// 8-bit RGBA, four samples per pixel.
    Rgba8(Vec<u8>),
    /// 16-bit RGB, three samples per pixel.
    Rgb16(Vec<u16>),
    /// 16-bit RGBA, four samples per pixel.
    Rgba16(Vec<u16>),
}

/// What the container declared about colour, for callers that want to know
/// what conversions were applied. Pixels are always delivered as sRGB.
#[derive(Debug, Clone, Default)]
pub struct ColorInfo {
    /// The `colr` nclx description, if present. When it is absent the
    /// decoder falls back to the colour signalling inside the HEVC
    /// bitstream (the SPS VUI), and only then to its defaults (BT.709
    /// matrix, limited range, sRGB primaries).
    pub nclx: Option<Nclx>,
    /// An ICC profile was present (noted, not applied).
    pub icc_present: bool,
}

/// Basic information about a HEIF image, read without decoding its pixels.
#[derive(Debug, Clone)]
pub struct ImageMetadata {
    /// Display width after clean-aperture and orientation transforms.
    pub width: u32,
    /// Display height after clean-aperture and orientation transforms.
    pub height: u32,
    /// Source bits per color sample, normally 8, 10, or 12.
    pub bit_depth: u8,
    /// Whether the container declares an alpha auxiliary image.
    pub has_alpha: bool,
    /// The container's declared color information.
    pub color: ColorInfo,
}

/// A decoded HEIF image: display-ready sRGB with orientation applied.
pub struct DecodedImage {
    /// Width in pixels, after cropping and orientation.
    pub width: u32,
    /// Height in pixels, after cropping and orientation.
    pub height: u32,
    /// Interleaved samples, row-major from the top-left corner.
    pub pixels: Pixels,
    /// What the container declared about colour.
    pub color: ColorInfo,
}

impl DecodedImage {
    /// 3 (RGB) or 4 (RGBA).
    pub fn channels(&self) -> u32 {
        match self.pixels {
            Pixels::Rgb8(_) | Pixels::Rgb16(_) => 3,
            Pixels::Rgba8(_) | Pixels::Rgba16(_) => 4,
        }
    }

    /// Bits per sample in the returned buffers (8 or 16).
    pub fn bit_depth(&self) -> u32 {
        match self.pixels {
            Pixels::Rgb8(_) | Pixels::Rgba8(_) => 8,
            Pixels::Rgb16(_) | Pixels::Rgba16(_) => 16,
        }
    }

    /// Interleaved samples normalized to 0.0..=1.0, preserving channel count.
    pub fn to_f32_interleaved(&self) -> Vec<f32> {
        match &self.pixels {
            Pixels::Rgb8(v) | Pixels::Rgba8(v) => v.iter().map(|&s| s as f32 / 255.0).collect(),
            Pixels::Rgb16(v) | Pixels::Rgba16(v) => v.iter().map(|&s| s as f32 / 65535.0).collect(),
        }
    }

    /// Interleaved RGBA, 8 bits per sample (alpha 255 when absent).
    pub fn to_rgba8(&self) -> Vec<u8> {
        let n = (self.width * self.height) as usize;
        let mut out = Vec::with_capacity(n * 4);
        match &self.pixels {
            Pixels::Rgb8(v) => {
                for px in v.as_chunks::<3>().0 {
                    out.extend_from_slice(px);
                    out.push(255);
                }
            }
            Pixels::Rgba8(v) => out.extend_from_slice(v),
            Pixels::Rgb16(v) => {
                for px in v.as_chunks::<3>().0 {
                    out.extend(px.iter().map(|&s| (s >> 8) as u8));
                    out.push(255);
                }
            }
            Pixels::Rgba16(v) => out.extend(v.iter().map(|&s| (s >> 8) as u8)),
        }
        out
    }
}

/// Decode a HEIF/HEIC file from disk, with [`Limits::default`].
pub fn decode_file<P: AsRef<Path>>(path: P) -> Result<DecodedImage, HeifError> {
    decode_bytes(&std::fs::read(path)?)
}

/// Read basic image metadata without decoding the HEVC pixel data.
pub fn read_metadata(data: &[u8]) -> Result<ImageMetadata, HeifError> {
    let container = boxes::parse(data)?;
    item_metadata(&container, container.primary_item)
}

/// Decode a HEIF/HEIC file already in memory, with [`Limits::default`].
pub fn decode_bytes(data: &[u8]) -> Result<DecodedImage, HeifError> {
    decode_bytes_with(data, &Limits::default())
}

/// Decode an in-memory HEIF/HEIC file with caller-supplied resource limits.
///
/// Pixel limits cover coded pictures and the complete grid canvas, before crops
/// and orientation. HEVC memory limits apply per picture, not to total memory.
pub fn decode_bytes_with(data: &[u8], limits: &Limits) -> Result<DecodedImage, HeifError> {
    let container = boxes::parse_with_limits(data, limits.max_item_payload_bytes)?;
    decode_image_item(&container, container.primary_item, limits)
}

/// List the primary image's embedded thumbnails, smallest first, without
/// decoding any pixels.
///
/// Each entry describes a thumbnail as [`decode_thumbnail`] would return it:
/// display size after the thumbnail's own crop and orientation, bit depth,
/// alpha and colour. Thumbnails this crate cannot decode (another codec, an
/// unknown essential property, a malformed item) are left out. A file with
/// no thumbnails gives an empty list.
pub fn thumbnails(data: &[u8]) -> Result<Vec<ImageMetadata>, HeifError> {
    let container = boxes::parse(data)?;
    Ok(thumbnail_candidates(&container)
        .into_iter()
        .map(|(_, metadata)| metadata)
        .collect())
}

/// Decode the smallest embedded thumbnail whose longer side is at least
/// `min_long_edge` pixels, with [`Limits::default`].
///
/// iPhone photos carry a small thumbnail (a few hundred pixels across) that
/// decodes in a few milliseconds, against hundreds of milliseconds for the
/// full 12–48 MP picture. The result is display-ready like [`decode_bytes`]:
/// sRGB, with the thumbnail's own orientation applied, so it matches the
/// primary image's orientation.
///
/// Returns `Ok(None)` when no thumbnail is large enough, or when none can be
/// decoded; decode the full image with [`decode_bytes`] then, and scale it
/// down yourself. No resampling is done here: a thumbnail comes back at its
/// stored size, which may be larger than `min_long_edge`.
///
/// ```no_run
/// let data = std::fs::read("photo.heic").unwrap();
/// let preview = match heif_oxide::decode_thumbnail(&data, 256).unwrap() {
///     Some(thumbnail) => thumbnail,
///     None => heif_oxide::decode_bytes(&data).unwrap(),
/// };
/// ```
pub fn decode_thumbnail(
    data: &[u8],
    min_long_edge: u32,
) -> Result<Option<DecodedImage>, HeifError> {
    decode_thumbnail_with(data, min_long_edge, &Limits::default())
}

/// [`decode_thumbnail`] with caller-supplied resource limits.
///
/// A thumbnail that exceeds a limit is passed over like any other thumbnail
/// that fails to decode; the next larger one is tried.
pub fn decode_thumbnail_with(
    data: &[u8],
    min_long_edge: u32,
    limits: &Limits,
) -> Result<Option<DecodedImage>, HeifError> {
    let container = boxes::parse_with_limits(data, limits.max_item_payload_bytes)?;
    for (item_id, metadata) in thumbnail_candidates(&container) {
        if metadata.width.max(metadata.height) < min_long_edge {
            continue;
        }
        if let Ok(image) = decode_image_item(&container, item_id, limits) {
            return Ok(Some(image));
        }
    }
    Ok(None)
}

/// Thumbnails of the primary item (`thmb` references pointing at it) that
/// look decodable, with their metadata, smallest first.
fn thumbnail_candidates(container: &Container<'_>) -> Vec<(u32, ImageMetadata)> {
    let primary = container.primary_item;
    let mut seen = HashSet::new();
    let mut candidates: Vec<(u32, ImageMetadata)> = container
        .references
        .iter()
        .filter(|reference| {
            &reference.ref_type == b"thmb"
                && reference.from_item != primary
                && reference.to_items.contains(&primary)
        })
        .map(|reference| reference.from_item)
        .filter(|&item_id| seen.insert(item_id))
        .filter_map(|item_id| {
            item_metadata(container, item_id)
                .ok()
                .map(|metadata| (item_id, metadata))
        })
        .collect();
    candidates.sort_by_key(|(item_id, metadata)| {
        (
            metadata.width.max(metadata.height),
            u64::from(metadata.width) * u64::from(metadata.height),
            *item_id,
        )
    });
    candidates
}

/// Decode one image item (the primary item or a thumbnail) to display-ready
/// sRGB, applying its own transforms, colour description and alpha.
fn decode_image_item(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<DecodedImage, HeifError> {
    let transforms: Vec<Property> = container
        .item_properties(item_id)
        .filter(|(_, property)| {
            matches!(
                property,
                Property::Clap { .. } | Property::Irot { .. } | Property::Imir { .. }
            )
        })
        .map(|(_, property)| property.clone())
        .collect();
    if transforms.len() > MAX_TRANSFORMS {
        return Err(HeifError::Invalid(format!(
            "image item {item_id} has {} transforms; maximum is {MAX_TRANSFORMS}",
            transforms.len()
        )));
    }
    // Decode the item to a YUV canvas (assembling grid tiles), plus
    // the declared output size the canvas is cropped to.
    let (yuv, out_w, out_h) = decode_item_yuv(container, item_id, limits)?;

    // Colour description: the item's own colr wins (for a grid, the grid
    // item's); tiles may carry their own — used as fallback. Without any nclx box, the coded
    // picture's own VUI signalling decides.
    let color_info = collect_color_info(container, item_id);
    let nclx = color_info
        .nclx
        .unwrap_or_else(|| bitstream_nclx(container, item_id));

    let rgb = color::yuv_to_rgb(&yuv, &nclx);

    // Optional alpha auxiliary image, decoded to a single channel matching
    // the pre-transform geometry. `None` on any failure — alpha is a
    // best-effort enhancement, never a reason to fail the whole file.
    let alpha = decode_alpha_plane(container, item_id, out_w, out_h, limits);

    // Finish per storage width: crop the grid canvas to its output size,
    // interleave alpha, apply orientation transforms.
    let (width, height, pixels) = match rgb {
        RgbBuffer::Rgb8(buf) => {
            let buf = transform::crop_top_left(&buf, yuv.width, 3, out_w, out_h);
            let (buf, has_alpha) = match &alpha {
                Some(a) => (interleave_alpha8(&buf, a), true),
                None => (buf, false),
            };
            let channels = if has_alpha { 4 } else { 3 };
            let (buf, w, h) =
                transform::apply_transforms(buf, out_w, out_h, channels, &transforms)?;
            (
                w,
                h,
                if has_alpha {
                    Pixels::Rgba8(buf)
                } else {
                    Pixels::Rgb8(buf)
                },
            )
        }
        RgbBuffer::Rgb16(buf) => {
            let buf = transform::crop_top_left(&buf, yuv.width, 3, out_w, out_h);
            let (buf, has_alpha) = match &alpha {
                Some(a) => (interleave_alpha16(&buf, a), true),
                None => (buf, false),
            };
            let channels = if has_alpha { 4 } else { 3 };
            let (buf, w, h) =
                transform::apply_transforms(buf, out_w, out_h, channels, &transforms)?;
            (
                w,
                h,
                if has_alpha {
                    Pixels::Rgba16(buf)
                } else {
                    Pixels::Rgb16(buf)
                },
            )
        }
    };

    Ok(DecodedImage {
        width: width as u32,
        height: height as u32,
        pixels,
        color: color_info,
    })
}

fn declared_image_size(container: &Container<'_>, item_id: u32) -> Result<(u32, u32), HeifError> {
    let info = container
        .items
        .get(&item_id)
        .ok_or_else(|| HeifError::Invalid(format!("item {item_id} not in iinf")))?;
    if &info.item_type == b"grid" {
        let payload = container.item_payload(item_id)?;
        let mut r = bytes::Reader::new(&payload, "grid item payload");
        r.u8()?;
        let flags = r.u8()?;
        r.skip(2)?;
        return if flags & 1 != 0 {
            Ok((r.u32()?, r.u32()?))
        } else {
            Ok((r.u16()? as u32, r.u16()? as u32))
        };
    }
    container
        .find_property(item_id, |property| match property {
            Property::Ispe { width, height } => Some((*width, *height)),
            _ => None,
        })
        .ok_or_else(|| HeifError::Invalid(format!("image item {item_id} has no ispe property")))
}

/// Metadata of one image item (the primary item or a thumbnail): display
/// size after the item's own transforms, coded bit depth, alpha, colour.
fn item_metadata(container: &Container<'_>, item_id: u32) -> Result<ImageMetadata, HeifError> {
    check_essential_properties(container, item_id)?;

    let (mut width, mut height) = declared_image_size(container, item_id)?;
    for (_, property) in container.item_properties(item_id) {
        match property {
            Property::Clap {
                width_n,
                width_d,
                height_n,
                height_d,
                ..
            } => {
                if *width_d == 0 || *height_d == 0 {
                    return Err(HeifError::Invalid(
                        "clean aperture has a zero denominator".into(),
                    ));
                }
                let crop_width = (f64::from(*width_n) / f64::from(*width_d)).round() as u32;
                let crop_height = (f64::from(*height_n) / f64::from(*height_d)).round() as u32;
                if crop_width == 0 || crop_height == 0 || crop_width > width || crop_height > height
                {
                    return Err(HeifError::Invalid(format!(
                        "clean aperture {crop_width}x{crop_height} outside image {width}x{height}"
                    )));
                }
                width = crop_width;
                height = crop_height;
            }
            Property::Irot { angle } if angle % 2 == 1 => {
                std::mem::swap(&mut width, &mut height);
            }
            _ => {}
        }
    }

    let coded_item = match container.items.get(&item_id) {
        Some(info) if &info.item_type == b"hvc1" => item_id,
        Some(info) if &info.item_type == b"grid" => container
            .referenced_items(item_id, b"dimg")
            .into_iter()
            .next()
            .ok_or_else(|| HeifError::Invalid("grid has no tile references".into()))?,
        Some(info) => {
            return Err(HeifError::UnsupportedCodec(bytes::fourcc_str(
                info.item_type,
            )))
        }
        None => return Err(HeifError::Invalid(format!("item {item_id} not in iinf"))),
    };
    check_essential_properties(container, coded_item)?;
    let bit_depth = container
        .find_property(coded_item, |property| match property {
            Property::HvcC(record) => Some(hevc::hvcc_bit_depth(record)),
            _ => None,
        })
        .ok_or_else(|| {
            HeifError::Invalid(format!("coded item {coded_item} has no hvcC property"))
        })??;

    Ok(ImageMetadata {
        width,
        height,
        bit_depth,
        has_alpha: find_alpha_item(container, item_id).is_some(),
        color: collect_color_info(container, item_id),
    })
}

fn check_declared_pixels(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<(), HeifError> {
    let info = container
        .items
        .get(&item_id)
        .ok_or_else(|| HeifError::Invalid(format!("item {item_id} not in iinf")))?;
    if !matches!(&info.item_type, b"hvc1" | b"grid") {
        return Err(HeifError::UnsupportedCodec(bytes::fourcc_str(
            info.item_type,
        )));
    }
    let (width, height) = if &info.item_type == b"hvc1" {
        match container.find_property(item_id, |property| match property {
            Property::Ispe { width, height } => Some((*width, *height)),
            _ => None,
        }) {
            Some(size) => size,
            None => return Ok(()),
        }
    } else {
        declared_image_size(container, item_id)?
    };
    if u64::from(width) * u64::from(height) > limits.max_pixels as u64 {
        return Err(HeifError::ImageTooLarge {
            width,
            height,
            max_pixels: limits.max_pixels,
        });
    }
    Ok(())
}

/// Reject items that carry an *essential* property we don't understand —
/// the spec forbids processing the item in that case, and silently wrong
/// output (e.g. an unapplied mandatory transform) is worse than an error.
fn check_essential_properties(container: &Container<'_>, item_id: u32) -> Result<(), HeifError> {
    for (essential, property) in container.item_properties(item_id) {
        if essential {
            if let Property::Other(fourcc) = property {
                return Err(HeifError::Unsupported(format!(
                    "essential item property '{}'",
                    bytes::fourcc_str(*fourcc)
                )));
            }
        }
    }
    Ok(())
}

/// Decode any image item — a single `hvc1` picture or a `grid` of them —
/// to a YUV canvas. Returns `(canvas, output_width, output_height)`; for
/// grids the canvas is a whole number of tiles and `output_*` is the
/// (smaller) declared image size.
fn decode_item_yuv(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<(YuvImage, usize, usize), HeifError> {
    let info = container
        .items
        .get(&item_id)
        .ok_or_else(|| HeifError::Invalid(format!("item {item_id} not in iinf")))?;
    check_essential_properties(container, item_id)?;
    check_declared_pixels(container, item_id, limits)?;
    match &info.item_type {
        b"hvc1" => {
            let yuv = decode_coded_item(container, item_id, limits)?;
            let (w, h) = (yuv.width, yuv.height);
            Ok((yuv, w, h))
        }
        b"grid" => decode_grid(container, item_id, limits),
        other => Err(HeifError::UnsupportedCodec(bytes::fourcc_str(*other))),
    }
}

/// Decode one `hvc1` coded item via rust_h265.
fn decode_coded_item(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<YuvImage, HeifError> {
    check_essential_properties(container, item_id)?;
    let hvcc_record = container
        .find_property(item_id, |p| match p {
            Property::HvcC(record) => Some(record.clone()),
            _ => None,
        })
        .ok_or_else(|| HeifError::Invalid(format!("coded item {item_id} has no hvcC property")))?;
    let config = hevc::parse_hvcc(&hvcc_record)?;
    let payload = container.item_payload(item_id)?;
    let annex_b = hevc::build_annex_b(&config, &payload)?;
    let frame = hevc::decode_first_frame(&annex_b, limits)?;
    YuvImage::from_frame(&frame)
}

/// Decode a `grid` derived item: parse its payload, decode every referenced
/// tile (in parallel), and blit them row-major into one canvas.
fn decode_grid(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<(YuvImage, usize, usize), HeifError> {
    // ImageGrid payload (ISO 23008-12 §6.6.2.3.2).
    let payload = container.item_payload(item_id)?;
    let mut r = bytes::Reader::new(&payload, "grid item payload");
    let _version = r.u8()?;
    let flags = r.u8()?;
    let rows = r.u8()? as usize + 1;
    let cols = r.u8()? as usize + 1;
    // flags bit 0: output dimensions are 32-bit rather than 16-bit.
    let (out_w, out_h) = if flags & 1 != 0 {
        (r.u32()? as usize, r.u32()? as usize)
    } else {
        (r.u16()? as usize, r.u16()? as usize)
    };
    if out_w == 0 || out_h == 0 {
        return Err(HeifError::Invalid("grid output size is zero".into()));
    }

    let max_grid_tiles = limits.max_grid_tiles;
    let max_pixels = limits.max_pixels;
    let tile_count = rows
        .checked_mul(cols)
        .filter(|&count| count <= max_grid_tiles)
        .ok_or_else(|| {
            HeifError::Invalid(format!(
                "grid declares {rows}x{cols} tiles; maximum is {max_grid_tiles}"
            ))
        })?;
    out_w
        .checked_mul(out_h)
        .filter(|&pixels| pixels <= max_pixels)
        .ok_or_else(|| {
            HeifError::Invalid(format!(
                "grid output {out_w}x{out_h} exceeds {max_pixels} pixels"
            ))
        })?;

    let tiles = container.referenced_items(item_id, b"dimg");
    if tiles.len() != tile_count {
        return Err(HeifError::Invalid(format!(
            "grid declares {rows}x{cols} tiles but references {}",
            tiles.len()
        )));
    }
    let mut unique_tiles = HashSet::with_capacity(tiles.len());
    if tiles.iter().any(|tile| !unique_tiles.insert(*tile)) {
        return Err(HeifError::Invalid(
            "grid contains duplicate tile references".into(),
        ));
    }
    let mut declared_tile_pixels = 0u64;
    for tile in &tiles {
        let (width, height) = declared_image_size(container, *tile)?;
        declared_tile_pixels = declared_tile_pixels
            .checked_add(u64::from(width) * u64::from(height))
            .filter(|&pixels| pixels <= max_pixels as u64)
            .ok_or_else(|| {
                HeifError::Invalid(format!("grid tile images exceed {max_pixels} pixels"))
            })?;
    }

    // Tiles must have identical geometry; bound their combined allocation even
    // when their declared sizes understate the bitstream dimensions.
    let mut tile_limits = limits.clone();
    tile_limits.max_pixels /= tile_count;
    let tile_limits = &tile_limits;

    #[cfg(target_family = "wasm")]
    let decoded = tiles
        .iter()
        .map(|tile_id| decode_coded_item(container, *tile_id, tile_limits))
        .collect::<Result<Vec<_>, _>>()?;

    #[cfg(not(target_family = "wasm"))]
    let decoded = {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let chunk_size = tiles.len().div_ceil(threads).max(1);
        let mut results: Vec<Option<Result<YuvImage, HeifError>>> = Vec::new();
        results.resize_with(tiles.len(), || None);
        std::thread::scope(|s| {
            for (tile_chunk, result_chunk) in
                tiles.chunks(chunk_size).zip(results.chunks_mut(chunk_size))
            {
                s.spawn(move || {
                    for (tile_id, slot) in tile_chunk.iter().zip(result_chunk.iter_mut()) {
                        *slot = Some(decode_coded_item(container, *tile_id, tile_limits));
                    }
                });
            }
        });

        let mut decoded = Vec::with_capacity(tiles.len());
        for slot in results {
            decoded.push(slot.expect("every tile chunk was processed")?);
        }
        decoded
    };

    // All tiles must agree on geometry; the canvas is a whole number of
    // tiles, cropped to (out_w, out_h) later in RGB space.
    let tile_w = decoded[0].width;
    let tile_h = decoded[0].height;
    if decoded
        .iter()
        .any(|t| t.width != tile_w || t.height != tile_h)
    {
        return Err(HeifError::Invalid("grid tiles have differing sizes".into()));
    }
    let canvas_w = tile_w
        .checked_mul(cols)
        .ok_or_else(|| HeifError::Invalid("grid canvas width overflows".into()))?;
    let canvas_h = tile_h
        .checked_mul(rows)
        .ok_or_else(|| HeifError::Invalid("grid canvas height overflows".into()))?;
    canvas_w
        .checked_mul(canvas_h)
        .filter(|&pixels| pixels <= max_pixels)
        .ok_or_else(|| {
            HeifError::Invalid(format!(
                "grid canvas {canvas_w}x{canvas_h} exceeds {max_pixels} pixels"
            ))
        })?;
    if canvas_w < out_w || canvas_h < out_h {
        return Err(HeifError::Invalid(format!(
            "grid canvas {canvas_w}x{canvas_h} smaller than declared output {out_w}x{out_h}"
        )));
    }
    let mut canvas = YuvImage::black(
        canvas_w,
        canvas_h,
        decoded[0].bit_depth,
        decoded[0].chroma_shift_w,
        decoded[0].chroma_shift_h,
    );
    for (i, tile) in decoded.iter().enumerate() {
        canvas.blit(tile, (i % cols) * tile_w, (i / cols) * tile_h)?;
    }
    Ok((canvas, out_w, out_h))
}

/// Colour description for the decode: the item's own `colr` if present,
/// else (for a grid) the first tile's.
fn collect_color_info(container: &Container<'_>, item_id: u32) -> ColorInfo {
    let mut info = ColorInfo::default();
    let visit = |id: u32, info: &mut ColorInfo| {
        for (_, property) in container.item_properties(id) {
            if let Property::Colr(c) = property {
                match c {
                    ColorProperty::Nclx {
                        primaries,
                        transfer,
                        matrix,
                        full_range,
                    } => {
                        if info.nclx.is_none() {
                            info.nclx = Some(Nclx {
                                primaries: *primaries,
                                transfer: *transfer,
                                matrix: *matrix,
                                full_range: *full_range,
                            });
                        }
                    }
                    ColorProperty::Icc => info.icc_present = true,
                }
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

fn find_alpha_item(container: &Container<'_>, item_id: u32) -> Option<u32> {
    container
        .references
        .iter()
        .find(|reference| {
            &reference.ref_type == b"auxl"
                && reference.to_items.contains(&item_id)
                && container
                    .find_property(reference.from_item, |property| match property {
                        Property::AuxC(urn) => {
                            Some(urn.contains("alpha") || urn == "urn:mpeg:hevc:2015:auxid:1")
                        }
                        _ => None,
                    })
                    .unwrap_or(false)
        })
        .map(|reference| reference.from_item)
}

/// Colour description for a file with no `colr` nclx box: whatever the
/// coded picture's SPS VUI signals (H.265 §E.2.1), over the defaults.
///
/// iPhone photos are the common case — they carry an ICC profile instead of
/// nclx, and their bitstream says full range, BT.601 matrix, Display P3
/// primaries. Treating them as the limited-range default crushes shadows
/// and clips highlights.
///
/// Best-effort: a missing or unparseable SPS leaves the defaults in place.
fn bitstream_nclx(container: &Container<'_>, item_id: u32) -> Nclx {
    /// CICP code point meaning "unspecified" — carries no information.
    const UNSPECIFIED: u8 = 2;

    let mut nclx = Nclx::default();
    // The coded picture is the item itself, or — for a grid — its
    // first tile (tiles of one grid share their coding parameters).
    let coded_item = match container.items.get(&item_id) {
        Some(info) if &info.item_type == b"grid" => container
            .referenced_items(item_id, b"dimg")
            .first()
            .copied(),
        Some(_) => Some(item_id),
        None => None,
    };
    let vui = coded_item
        .and_then(|item| {
            container.find_property(item, |p| match p {
                Property::HvcC(record) => Some(record.clone()),
                _ => None,
            })
        })
        .and_then(|record| hevc::parse_hvcc(&record).ok())
        .and_then(|config| {
            config
                .parameter_sets
                .iter()
                .find(|nal| sps::is_sps(nal))
                .and_then(|nal| sps::vui_colour(nal))
        });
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

/// Try to decode an alpha auxiliary image into a u16 plane (full-scale
/// 0..65535) matching the master's pre-transform output size.
fn decode_alpha_plane(
    container: &Container<'_>,
    item_id: u32,
    out_w: usize,
    out_h: usize,
    limits: &Limits,
) -> Option<Vec<u16>> {
    let aux_item = find_alpha_item(container, item_id)?;
    let (yuv, aux_w, aux_h) = decode_item_yuv(container, aux_item, limits).ok()?;
    if aux_w != out_w || aux_h != out_h {
        return None;
    }
    // Alpha lives in the luma plane, full range (0 = transparent). Crop the
    // (possibly grid-)canvas to the output size and scale to u16.
    let max = ((1u32 << yuv.bit_depth) - 1) as f32;
    let plane = transform::crop_top_left(&yuv.y, yuv.width, 1, out_w, out_h);
    Some(
        plane
            .iter()
            .map(|&s| ((s as f32 / max) * 65535.0 + 0.5) as u16)
            .collect(),
    )
}

/// Interleave a u16 alpha plane into an 8-bit RGB buffer.
fn interleave_alpha8(rgb: &[u8], alpha: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
    for (px, &a) in rgb.as_chunks::<3>().0.iter().zip(alpha.iter()) {
        out.extend_from_slice(px);
        out.push((a >> 8) as u8);
    }
    out
}

/// Interleave a u16 alpha plane into a 16-bit RGB buffer.
fn interleave_alpha16(rgb: &[u16], alpha: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
    for (px, &a) in rgb.as_chunks::<3>().0.iter().zip(alpha.iter()) {
        out.extend_from_slice(px);
        out.push(a);
    }
    out
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
