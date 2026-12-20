//! Image metadata without decoding pixels, and thumbnail discovery.

use std::collections::HashSet;

use crate::alpha::find_alpha_item;
use crate::boxes::{Container, Property};
use crate::error::HeifError;
use crate::item::{check_image_item, coded_bit_depth, declared_image_size, transforms};
use crate::{color, ImageMetadata};

/// Metadata of one image item (the primary item or a thumbnail): display
/// size after the item's own transforms, coded bit depth, alpha, colour.
///
/// Runs the same item checks as a decode (codec, essential properties,
/// transform count), so an item that reads here is one decode will try.
pub fn item_metadata(container: &Container<'_>, item_id: u32) -> Result<ImageMetadata, HeifError> {
    check_image_item(container, item_id)?;
    let (mut width, mut height) = declared_image_size(container, item_id)?;
    for property in transforms(container, item_id)? {
        match property {
            Property::Clap {
                width_n,
                width_d,
                height_n,
                height_d,
                ..
            } => {
                if width_d == 0 || height_d == 0 {
                    return Err(HeifError::Invalid(
                        "clean aperture has a zero denominator".into(),
                    ));
                }
                let crop_width = (f64::from(width_n) / f64::from(width_d)).round() as u32;
                let crop_height = (f64::from(height_n) / f64::from(height_d)).round() as u32;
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

    Ok(ImageMetadata {
        width,
        height,
        bit_depth: coded_bit_depth(container, item_id)?,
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
