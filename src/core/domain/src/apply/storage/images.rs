//! Image pin custody. Storage keeps which images a permanent service
//! generation is pinned to. Whether a registry may be used is Container
//! policy and stays with the remote service owner.

use super::keys::PinsKey;
use super::*;

/// The images pinned for `generation` of `object`, if that generation has
/// been resolved.
pub(in crate::apply) fn pinned_images(
    reader: &impl Reader,
    object: Object,
    generation: Version,
) -> StorageResult<Option<ServiceImages>> {
    let current = view(reader)
        .get(&PinsKey(object))?
        .flatten()
        .filter(|pins| pins.generation == generation);
    match current {
        Some(pins) => Ok(Some(pins.images)),
        // A copy of an earlier version keeps the images it started with.
        None => container::rollout::images(reader, object, generation),
    }
}

/// The images `object` was last pinned to, for whichever generation.
pub(in crate::apply) fn latest_images(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Option<ServiceImages>> {
    let pins = view(reader).get(&PinsKey(object))?.flatten();
    Ok(pins.map(|pins| pins.images))
}

/// Pins `images` for `generation` of `object`.
pub(in crate::apply) fn pin_images(
    plan: &mut Plan,
    object: Object,
    generation: Version,
    images: ServiceImages,
) {
    stage(
        plan,
        PinsKey(object),
        Some(PinnedServiceImages { generation, images }),
    );
}

/// Forgets the image pin of a deleted `object`.
pub(in crate::apply) fn forget_images(plan: &mut Plan, object: Object) {
    stage(plan, PinsKey(object), None);
}
