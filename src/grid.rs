//! `grid` derived items: a canvas assembled from equally sized coded tiles,
//! row-major, cropped to the declared output size (ISO 23008-12 §6.6.2.3).

use std::collections::HashSet;

use crate::boxes::Container;
use crate::bytes::Reader;
use crate::color::YuvImage;
use crate::decode::decode_coded_item;
use crate::error::HeifError;
use crate::item::declared_image_size;
use crate::{parallel, Limits};

/// The ImageGrid item payload (§6.6.2.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridLayout {
    pub rows: usize,
    pub cols: usize,
    pub output_width: u32,
    pub output_height: u32,
}

impl GridLayout {
    pub fn parse(payload: &[u8]) -> Result<Self, HeifError> {
        let mut r = Reader::new(payload, "grid item payload");
        let _version = r.u8()?;
        let flags = r.u8()?;
        let rows = usize::from(r.u8()?) + 1;
        let cols = usize::from(r.u8()?) + 1;
        // flags bit 0: output dimensions are 32-bit rather than 16-bit.
        let (output_width, output_height) = if flags & 1 != 0 {
            (r.u32()?, r.u32()?)
        } else {
            (u32::from(r.u16()?), u32::from(r.u16()?))
        };
        Ok(GridLayout {
            rows,
            cols,
            output_width,
            output_height,
        })
    }
}

/// Decode a `grid` item: decode every referenced tile (in parallel) and blit
/// them row-major into one canvas. Returns `(canvas, output_width,
/// output_height)`; the canvas is a whole number of tiles, so it can be
/// larger than the output size it is later cropped to.
pub fn decode_grid(
    container: &Container<'_>,
    item_id: u32,
    limits: &Limits,
) -> Result<(YuvImage, usize, usize), HeifError> {
    let layout = GridLayout::parse(&container.item_payload(item_id)?)?;
    let (rows, cols) = (layout.rows, layout.cols);
    let out_w = layout.output_width as usize;
    let out_h = layout.output_height as usize;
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

    let tiles_per_thread = tiles.len().div_ceil(parallel::thread_count());
    let mut slots: Vec<Option<Result<YuvImage, HeifError>>> = Vec::new();
    slots.resize_with(tiles.len(), || None);
    parallel::for_each_chunk(&mut slots, tiles_per_thread, |chunk_index, chunk| {
        let first = chunk_index * tiles_per_thread;
        for (slot, tile_id) in chunk.iter_mut().zip(&tiles[first..]) {
            *slot = Some(decode_coded_item(container, *tile_id, tile_limits, false));
        }
    });
    let decoded = slots
        .into_iter()
        .map(|slot| slot.expect("every tile slot is filled"))
        .collect::<Result<Vec<_>, _>>()?;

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
        decoded[0].chroma_bit_depth,
        decoded[0].chroma_shift_w,
        decoded[0].chroma_shift_h,
    );
    for (i, tile) in decoded.iter().enumerate() {
        canvas.blit(tile, (i % cols) * tile_w, (i / cols) * tile_h)?;
    }
    Ok((canvas, out_w, out_h))
}
