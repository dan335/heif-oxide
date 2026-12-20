//! Checks and lookups shared by metadata reads and decodes, so both agree
//! on what an image item is and whether it can be handled.

use crate::boxes::{Container, Property};
use crate::bytes::fourcc_str;
use crate::error::HeifError;
use crate::grid::GridLayout;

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
/// payload's output size, or a coded item's `ispe`.
pub fn declared_image_size(
    container: &Container<'_>,
    item_id: u32,
) -> Result<(u32, u32), HeifError> {
    if &container.item(item_id)?.item_type == b"grid" {
        let layout = GridLayout::parse(&container.item_payload(item_id)?)?;
        return Ok((layout.output_width, layout.output_height));
    }
    container
        .ispe(item_id)
        .ok_or_else(|| HeifError::Invalid(format!("image item {item_id} has no ispe property")))
}
