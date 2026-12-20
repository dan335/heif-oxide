//! Image metadata without decoding pixels, and thumbnail discovery.

use std::collections::HashSet;

use crate::alpha::find_alpha_item;
use crate::boxes::{Container, Property};
use crate::bytes::fourcc_str;
use crate::error::HeifError;
use crate::item::{check_essential_properties, declared_image_size};
use crate::{color, hevc, ImageMetadata};

/// Metadata of one image item (the primary item or a thumbnail): display
/// size after the item's own transforms, coded bit depth, alpha, colour.
pub fn item_metadata(container: &Container<'_>, item_id: u32) -> Result<ImageMetadata, HeifError> {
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

    let coded_item = match &container.item(item_id)?.item_type {
        b"hvc1" => item_id,
        b"grid" => container
            .referenced_items(item_id, b"dimg")
            .into_iter()
            .next()
            .ok_or_else(|| HeifError::Invalid("grid has no tile references".into()))?,
        other => return Err(HeifError::UnsupportedCodec(fourcc_str(*other))),
    };
    check_essential_properties(container, coded_item)?;
    let record = container.hvcc(coded_item).ok_or_else(|| {
        HeifError::Invalid(format!("coded item {coded_item} has no hvcC property"))
    })?;
    let bit_depth = hevc::parse_hvcc(record)?.bit_depth;

    Ok(ImageMetadata {
        width,
        height,
        bit_depth,
        has_alpha: find_alpha_item(container, item_id).is_some(),
        color: color::container_color_info(container, item_id),
    })
}

/// Thumbnails of the primary item (`thmb` references pointing at it) that
/// look decodable, with their metadata, smallest first.
pub fn thumbnail_candidates(container: &Container<'_>) -> Vec<(u32, ImageMetadata)> {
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
