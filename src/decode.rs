//! Decoding an image item to display-ready RGB: HEVC pictures (or grids of
//! them) to YUV, colour conversion, crop, alpha and orientation.

use crate::alpha::{decode_alpha_plane, interleave_alpha16, interleave_alpha8};
use crate::boxes::Container;
use crate::bytes::fourcc_str;
use crate::color::{self, RgbBuffer, YuvImage};
use crate::error::HeifError;
use crate::item::{check_essential_properties, declared_image_size, transforms};
use crate::{grid, hevc, parallel, transform, DecodedImage, Limits, Pixels};

/// Decode one image item (the primary item or a thumbnail) to display-ready
/// sRGB, applying its own transforms, colour description and alpha.
pub fn decode_image_item(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<DecodedImage, HeifError> {
    let transforms = transforms(container, item_id)?;
    // Decode the item to a YUV canvas (assembling grid tiles), plus the
    // declared output size the canvas is cropped to.
    let (yuv, out_w, out_h) = decode_item_yuv(container, item_id, limits)?;

    let color_info = color::container_color_info(container, item_id);
    let nclx = color::effective_nclx(container, item_id, &color_info);
    let rgb = color::yuv_to_rgb(&yuv, &nclx);

    // Optional alpha, decoded to a single channel matching the
    // pre-transform geometry.
    let alpha = decode_alpha_plane(container, item_id, out_w, out_h, limits);

    // Crop the canvas to its output size, interleave alpha, then apply the
    // orientation transforms.
    let (width, height, pixels) = match rgb {
        RgbBuffer::Rgb8(buf) => {
            let buf = transform::crop_top_left(&buf, yuv.width, 3, out_w, out_h);
            match &alpha {
                Some(a) => {
                    let (buf, w, h) = transform::apply_transforms(
                        interleave_alpha8(&buf, a),
                        out_w,
                        out_h,
                        4,
                        &transforms,
                    )?;
                    (w, h, Pixels::Rgba8(buf))
                }
                None => {
                    let (buf, w, h) =
                        transform::apply_transforms(buf, out_w, out_h, 3, &transforms)?;
                    (w, h, Pixels::Rgb8(buf))
                }
            }
        }
        RgbBuffer::Rgb16(buf) => {
            let buf = transform::crop_top_left(&buf, yuv.width, 3, out_w, out_h);
            match &alpha {
                Some(a) => {
                    let (buf, w, h) = transform::apply_transforms(
                        interleave_alpha16(&buf, a),
                        out_w,
                        out_h,
                        4,
                        &transforms,
                    )?;
                    (w, h, Pixels::Rgba16(buf))
                }
                None => {
                    let (buf, w, h) =
                        transform::apply_transforms(buf, out_w, out_h, 3, &transforms)?;
                    (w, h, Pixels::Rgb16(buf))
                }
            }
        }
    };

    Ok(DecodedImage {
        width: width as u32,
        height: height as u32,
        pixels,
        color: color_info,
    })
}

/// Decode any image item (a single `hvc1` picture or a `grid` of them) to
/// a YUV canvas. Returns `(canvas, output_width, output_height)`; for grids
/// the canvas is a whole number of tiles and `output_*` is the (smaller)
/// declared image size.
pub fn decode_item_yuv(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<(YuvImage, usize, usize), HeifError> {
    check_essential_properties(container, item_id)?;
    check_declared_pixels(container, item_id, limits)?;
    match &container.item(item_id)?.item_type {
        b"hvc1" => {
            let yuv = decode_coded_item(container, item_id, limits, true)?;
            let (w, h) = (yuv.width, yuv.height);
            Ok((yuv, w, h))
        }
        b"grid" => grid::decode_grid(container, item_id, limits),
        other => Err(HeifError::UnsupportedCodec(fourcc_str(*other))),
    }
}

/// Reject an item whose declared size exceeds the pixel limit before any
/// payload is decoded. A coded item whose size cannot be read from the
/// container is bounded later, by the HEVC decoder's limits on the actual
/// bitstream size.
fn check_declared_pixels(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<(), HeifError> {
    let (width, height) = match &container.item(item_id)?.item_type {
        b"hvc1" => match declared_image_size(container, item_id) {
            Ok(size) => size,
            Err(_) => return Ok(()),
        },
        b"grid" => declared_image_size(container, item_id)?,
        other => return Err(HeifError::UnsupportedCodec(fourcc_str(*other))),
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

/// Pictures smaller than this decode on one thread: starting the decoder's
/// worker threads costs more than a small picture takes to decode.
const MIN_THREADED_PIXELS: u64 = 1 << 20;

/// Decode one `hvc1` coded item via rust_h265. With `threaded`, a large
/// picture's rows are split across threads (grid tiles pass `false`: the
/// tiles themselves already run in parallel).
pub fn decode_coded_item(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
    threaded: bool,
) -> Result<YuvImage, HeifError> {
    check_essential_properties(container, item_id)?;
    let record = container
        .hvcc(item_id)
        .ok_or_else(|| HeifError::Invalid(format!("coded item {item_id} has no hvcC property")))?;
    let config = hevc::parse_hvcc(record)?;
    let payload = container.item_payload(item_id)?;
    let annex_b = hevc::build_annex_b(&config, &payload)?;
    let sps = config.sps();
    let large =
        sps.is_some_and(|sps| u64::from(sps.width) * u64::from(sps.height) >= MIN_THREADED_PIXELS);
    let threads = if threaded && large {
        parallel::thread_count()
    } else {
        1
    };
    let frame = hevc::decode_first_frame(&annex_b, limits, threads)?;
    // The frame reports only the luma depth; chroma's comes from the SPS
    // (trusted only when it agrees with the frame on luma).
    let chroma_bit_depth = sps
        .filter(|sps| sps.bit_depth_luma == frame.bit_depth)
        .map_or(frame.bit_depth, |sps| sps.bit_depth_chroma);
    YuvImage::from_frame(&frame, chroma_bit_depth)
}
