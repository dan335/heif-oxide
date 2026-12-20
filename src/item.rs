//! Checks and lookups shared by metadata reads and decodes, so both agree
//! on what an image item is and whether it can be handled.

use crate::boxes::{Container, Property};
use crate::bytes::fourcc_str;
use crate::error::HeifError;
use crate::grid::GridLayout;
use crate::hevc;

/// Most transformative properties (`clap`/`irot`/`imir`) one item may carry.
const MAX_TRANSFORMS: usize = 4;

/// Reject items that carry an *essential* property we don't understand:
/// the spec forbids processing the item in that case, and silently wrong
/// output (e.g. an unapplied mandatory transform) is worse than an error.
pub fn check_essential_properties(
    container: &Container<'_>,
    item_id: u32,
) -> Result<(), HeifError> {
    for (essential, property) in container.item_properties(item_id) {
        if let (true, Property::Other(fourcc)) = (essential, property) {
            return Err(HeifError::Unsupported(format!(
                "essential item property '{}'",
                fourcc_str(*fourcc)
            )));
        }
    }
    Ok(())
}

/// The item's transformative properties, in association order (the order
/// they must be applied in).
pub fn transforms(container: &Container<'_>, item_id: u32) -> Result<Vec<Property>, HeifError> {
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
    Ok(transforms)
}

/// The item whose `hvcC` describes the coding of `item_id`: the item itself,
/// or for a grid its first tile (tiles of one grid share their coding).
pub fn coded_item(container: &Container<'_>, item_id: u32) -> Option<u32> {
    match &container.items.get(&item_id)?.item_type {
        b"grid" => container
            .referenced_items(item_id, b"dimg")
            .first()
            .copied(),
        _ => Some(item_id),
    }
}

/// The image size the container declares, before any transform: the grid
/// payload's output size, or a coded item's `ispe`. A coded item without
/// `ispe` (which the spec requires, but some writers omit) gets its SPS's
/// picture size instead.
pub fn declared_image_size(
    container: &Container<'_>,
    item_id: u32,
) -> Result<(u32, u32), HeifError> {
    if &container.item(item_id)?.item_type == b"grid" {
        let layout = GridLayout::parse(&container.item_payload(item_id)?)?;
        return Ok((layout.output_width, layout.output_height));
    }
    if let Some(size) = container.ispe(item_id) {
        return Ok(size);
    }
    container
        .hvcc(item_id)
        .and_then(|record| hevc::parse_hvcc(record).ok())
        .and_then(|config| config.sps())
        .map(|sps| (sps.width, sps.height))
        .ok_or_else(|| HeifError::Invalid(format!("image item {item_id} has no ispe property")))
}

/// The coded item behind `item_id` (see [`coded_item`]) and its luma bit
/// depth.
pub fn coded_bit_depth(container: &Container<'_>, item_id: u32) -> Result<u8, HeifError> {
    let coded = coded_item(container, item_id)
        .ok_or_else(|| HeifError::Invalid("grid has no tile references".into()))?;
    check_essential_properties(container, coded)?;
    let record = container
        .hvcc(coded)
        .ok_or_else(|| HeifError::Invalid(format!("coded item {coded} has no hvcC property")))?;
    Ok(hevc::parse_hvcc(record)?.luma_bit_depth())
}

/// Check that `item_id` is an image item this crate can decode (`hvc1` or
/// `grid`) with no unknown essential property.
pub fn check_image_item(container: &Container<'_>, item_id: u32) -> Result<(), HeifError> {
    match &container.item(item_id)?.item_type {
        b"hvc1" | b"grid" => check_essential_properties(container, item_id),
        other => Err(HeifError::UnsupportedCodec(fourcc_str(*other))),
    }
}
