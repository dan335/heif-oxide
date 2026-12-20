//! Alpha auxiliary images (`auxl` references with an alpha `auxC` type).

use crate::boxes::{Container, Property};
use crate::decode::decode_item_yuv;
use crate::transform::crop_top_left;
use crate::Limits;

/// The alpha auxiliary item attached to `item_id`, if any.
pub fn find_alpha_item(container: &Container<'_>, item_id: u32) -> Option<u32> {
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

/// Decode the alpha auxiliary image of `item_id` into a u16 plane
/// (full-scale 0..65535) matching the master's pre-transform output size.
///
/// `None` when there is no alpha or it fails in any way (an undecodable
/// codec, a size mismatch, a limit): alpha is a best-effort enhancement,
/// never a reason to fail the whole image.
pub fn decode_alpha_plane(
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
    let plane = crop_top_left(&yuv.y, yuv.width, 1, out_w, out_h);
    Some(
        plane
            .iter()
            .map(|&s| ((s as f32 / max) * 65535.0 + 0.5) as u16)
            .collect(),
    )
}

/// Interleave a u16 alpha plane into an 8-bit RGB buffer.
pub fn interleave_alpha8(rgb: &[u8], alpha: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
    for (px, &a) in rgb.as_chunks::<3>().0.iter().zip(alpha) {
        out.extend_from_slice(px);
        out.push((a >> 8) as u8);
    }
    out
}

/// Interleave a u16 alpha plane into a 16-bit RGB buffer.
pub fn interleave_alpha16(rgb: &[u16], alpha: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
    for (px, &a) in rgb.as_chunks::<3>().0.iter().zip(alpha) {
        out.extend_from_slice(px);
        out.push(a);
    }
    out
}
