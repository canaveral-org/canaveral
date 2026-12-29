//! What the Console says where a service gets a volume or loses it.

use super::services;
use crate::model::{
    format,
    volume_use::{Offer, PER_CONTAINER},
};
use canaveral_sdk::types::{Node, ServiceResource};

/// What a volume is for, while a service has none.
pub const NONE: &str =
    "What the app writes is gone when a copy is replaced. A volume keeps the files of one folder.";
/// Why a service with several copies has no button for it.
pub const ONE_COPY: &str =
    "Only a service with one copy can have a volume, because one copy writes to it.";

pub const NEW: &str = "New volume";
pub const NEW_INTRO: &str =
    "Room on a machine that stays when the app is replaced. After this, you give it to the service.";
/// A volume without a name goes by its folder.
pub const NAME_FIELD: &str = "Name, such as uploads (you can leave it empty)";
pub const SIZE_FIELD: &str = "Size in GB";
/// The size that is proposed.
pub const SIZE: &str = "10";
pub const MACHINE_CHOICE: &str = "Machine";
pub const MAKE: &str = "Make";

pub const USE: &str = "Use one of the project";
pub const GIVE: &str = "Give";
pub const GIVE_TITLE: &str = "Give a volume to the service";
pub const GIVE_INTRO: &str =
    "This replaces the copy that runs with one that has the volume. The app is away for a moment.";
pub const GIVE_LATER_INTRO: &str = "The service has the volume when it starts again.";
pub const VOLUME_CHOICE: &str = "Volume";
pub const WRITER_CHOICE: &str = "Container";
pub const FOLDER_FIELD: &str = "Folder in the app, such as /data";
/// The folder that is proposed.
pub const FOLDER: &str = "/data";
/// What happens with files that the image has in the folder.
pub const HIDES: &str =
    "Files that the app already has in this folder are hidden while it has the volume.";
/// A service without a volume goes where its first one is.
pub const FOLLOWS: &str = "The service then runs on the machine that has the volume. If that machine has too little room left, the app stays away until it has more.";

pub const TAKE: &str = "Take away";
pub const TAKE_TITLE: &str = "Take a volume from the service";
pub const TAKE_INTRO: &str =
    "This replaces the copy that runs with one that does not have the files. An app that needs them may not start.";
pub const TAKE_LATER_INTRO: &str =
    "The service does not have the files when it starts again. An app that needs them may not start.";
/// What becomes of the data.
pub const KEPT: &str =
    "The volume stays in the project with everything in it. You can give it back.";
/// The same for the last volume of a service, for someone who may give it back
/// only while the service runs on its machine.
pub const KEPT_THERE: &str =
    "The volume stays in the project with everything in it. Without it, the service may start on another machine. Then only an operator can give it back.";

/// Why nothing can be added.
pub fn full(several: bool) -> String {
    let each = if several {
        "Each container"
    } else {
        "A service"
    };
    format!("It cannot have more volumes. {each} takes at most {PER_CONTAINER}.")
}

/// A volume to choose, such as "uploads, 10 GB, on Birch".
pub fn offer(offer: &Offer, nodes: &[Node]) -> String {
    let mut words = vec![offer.name.clone(), format::bytes(offer.size)];
    let node = nodes.iter().find(|node| Some(node.id) == offer.machine);
    words.extend(node.map(|node| format!("on {}", node.name)));
    words.join(", ")
}

/// Where a new volume goes, for whoever may know the machines.
pub fn goes(machine: &str) -> String {
    format!("It goes on {machine}, where the service is.")
}

/// The words of a button, with the folder that it is for.
pub fn named(words: &str, folder: &str) -> String {
    format!("{words}: {folder}")
}

/// The note of the dialog that takes a volume away. `nodes` are the machines,
/// for whoever may see them.
pub fn taking(folder: &str, service: &ServiceResource, nodes: &[Node]) -> Vec<String> {
    let containers = service.spec.workload.config.containers.iter();
    let last = containers.map(|one| one.volumes.len()).sum::<usize>() <= 1;
    let kept = match last && nodes.is_empty() {
        true => KEPT_THERE,
        false => KEPT,
    };
    let mut note = vec![folder.to_owned(), kept.into()];
    note.extend(services::managed(service));
    note
}
