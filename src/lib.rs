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
//! - Pictures are decoded from 4:2:0, 4:4:4 and monochrome (4:0:0) HEVC
//!   (some edited iPhone photos are 4:4:4; monochrome comes out as grey
//!   RGB); 4:2:2 streams are rejected with a clear error.
//! - An alpha auxiliary image that cannot be decoded (a 4:2:2 stream,
//!   another codec, a size that does not match the image) is skipped,
//!   yielding an image without alpha.
//! - AVIF (`av01` payloads) and JPEG-in-HEIF are rejected with a clear
//!   error, as are protected items and externally-referenced data.
//! - HDR transfer functions (PQ/HLG) are not tone-mapped; wide-gamut
//!   primaries are converted to sRGB assuming an sRGB-like transfer.

#![forbid(unsafe_code)]

mod alpha;
mod boxes;
mod bytes;
mod color;
mod decode;
mod error;
mod grid;
mod hevc;
mod item;
mod metadata;
mod parallel;
mod sps;
#[cfg(test)]
pub(crate) mod test_builder;
mod transform;

use std::path::Path;

pub use color::{ColorInfo, Nclx};
pub use error::HeifError;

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
    metadata::item_metadata(&container, container.primary_item)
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
    decode::decode_image_item(&container, container.primary_item, limits)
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
    Ok(metadata::thumbnail_candidates(&container)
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
    for (item_id, metadata) in metadata::thumbnail_candidates(&container) {
        if metadata.width.max(metadata.height) < min_long_edge {
            continue;
        }
        if let Ok(image) = decode::decode_image_item(&container, item_id, limits) {
            return Ok(Some(image));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
