//! The volumes of a project, ready to show: each with the services that use it.

use canaveral_sdk::types::{
    Id, Node, PermanentManager, VolumeCondition, VolumePlacement, VolumeResource, VolumeState,
};

use crate::model::{
    databases::ServiceName,
    errors::{self, Wording},
    look::{self, Tone},
    service_forms::label,
    text::volumes as words,
    volume_use::{self, GB, LARGEST},
};

/// How much room is left in a volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    Enough,
    /// Less than a tenth, which is when the API calls it nearly full.
    Little,
    /// Less than a hundredth. A machine reports again only after a hundredth
    /// more is used, so what is left may be gone since.
    Hardly,
}

/// What the filesystem in a volume last said of its space. It keeps a part of
/// the size for itself, so used and free do not add up to the size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    pub used: u64,
    pub free: u64,
    /// How much of what can be used is used.
    pub share: Option<f32>,
    pub room: Room,
}

impl Space {
    /// None while no machine has measured it.
    pub fn of(volume: &VolumeResource) -> Option<Self> {
        let usage = volume.usage.as_ref()?;
        let (used, free) = (usage.used_bytes, usage.available_bytes);
        let room = if free < usage.total_bytes.div_ceil(100) {
            Room::Hardly
        } else if free < usage.total_bytes / 10 {
            Room::Little
        } else {
            Room::Enough
        };
        Some(Self {
            used,
            free,
            share: look::share(used as f64, used as f64 + free as f64),
            room,
        })
    }
}

/// The name that someone gave it. One that nobody named is called after its
/// ID, which says nothing.
pub fn given_name(volume: &VolumeResource) -> Option<&str> {
    let name = volume.spec.name.as_str();
    (name != words::unnamed(volume.id)).then_some(name)
}

/// What a volume is called: its own name, or else the folders that its
/// services know it as.
pub fn name(volume: &VolumeResource, folders: &[&str]) -> String {
    match given_name(volume) {
        Some(name) => name.into(),
        None if folders.is_empty() => volume.spec.name.clone(),
        None => folders.join(", "),
    }
}

/// Whether people change a volume here. One that a stack manages is changed in
/// that stack: a change here would keep the stack from changing it again.
pub fn changes(volume: &VolumeResource) -> bool {
    volume.state == VolumeState::Desired && !managed(volume)
}

/// Whether a volume can be made larger here.
pub fn grows(volume: &VolumeResource) -> bool {
    changes(volume) && volume.spec.size_bytes + GB <= LARGEST
}

pub(crate) fn unsettled(volume: &VolumeResource) -> bool {
    use VolumeCondition::{AllocationPending, DeletionPending, GrowthPending, ProvisionPending};
    volume.state == VolumeState::Deleting
        || volume.conditions.iter().any(|condition| {
            matches!(
                condition,
                AllocationPending | ProvisionPending | GrowthPending | DeletionPending
            )
        })
        || volume
            .observed
            .as_ref()
            .and_then(|seen| seen.size_bytes)
            .is_some_and(|size| size < volume.spec.size_bytes)
}

/// Whether a volume can be removed here, with everything in it. Not while a
/// service or a virtual machine names it, which is `used`, and not while its
/// machine holds it for something, or may still do so.
pub fn removes(volume: &VolumeResource, used: bool) -> bool {
    use VolumeCondition::{AttachmentPending, DetachUnconfirmed};
    let holds = |one: &VolumeCondition| matches!(one, AttachmentPending | DetachUnconfirmed);
    let attached = volume.observed.as_ref().is_some_and(|seen| seen.attached);
    let held = attached || volume.conditions.iter().any(holds);
    changes(volume) && volume.drift.is_none() && !used && !held
}

/// Reads the name of a volume that a person typed.
pub fn new_name(text: &str) -> Result<String, Wording> {
    match text.trim() {
        name if label(name) => Ok(name.into()),
        _ => Err(errors::VOLUME_NAME_INVALID),
    }
}

/// How much room is left in a volume, once it has said so.
pub fn room(volume: &VolumeResource) -> Option<Room> {
    Space::of(volume).map(|space| space.room)
}

/// The size to propose for a larger volume, in whole GB: twice what it has.
pub fn larger(volume: &VolumeResource) -> u64 {
    let twice = volume.spec.size_bytes.saturating_mul(2).min(LARGEST);
    twice.div_ceil(GB)
}

/// Reads the new size of a volume, in GB, that a person typed.
pub fn growth(text: &str, volume: &VolumeResource) -> Result<u64, Wording> {
    let bytes = volume_use::size(text).map_err(|_| errors::GROWTH_INVALID)?;
    if bytes <= volume.spec.size_bytes {
        return Err(errors::growth_too_small(&words::size(volume)));
    }
    Ok(bytes)
}

/// Whether something else than people changes it.
pub fn managed(volume: &VolumeResource) -> bool {
    !matches!(volume.managed_by, PermanentManager::Direct(_))
}

/// One volume, by its name.
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeRow {
    pub id: Id,
    pub name: String,
    pub size: String,
    pub tone: Tone,
    pub state: String,
    /// The services that use it, by name, or `None` while they are not known.
    pub services: Option<Vec<String>>,
    /// Whether a node holds it for something that runs there.
    pub attached: bool,
    /// The machine it was put on, when its name is known.
    pub node: Option<String>,
}

pub fn volume_rows(
    volumes: &[VolumeResource],
    services: Option<&[ServiceName]>,
    nodes: &[Node],
) -> Vec<VolumeRow> {
    volumes
        .iter()
        .map(|volume| {
            let using = |service: &&ServiceName| {
                let mut used = service.volumes.iter();
                used.any(|used| used.id == volume.id)
            };
            let users = services.map(|services| services.iter().filter(using));
            let mut folders: Vec<_> = users
                .clone()
                .into_iter()
                .flatten()
                .flat_map(|service| &service.volumes)
                .filter(|used| used.id == volume.id)
                .filter_map(|used| used.folder.as_deref())
                .collect();
            folders.sort_unstable();
            folders.dedup();
            let services: Option<Vec<_>> =
                users.map(|users| users.map(|service| service.name.clone()).collect());
            let used = services.as_ref().map(|services| !services.is_empty());
            let (tone, state) = words::state(volume, used);
            let node = match &volume.spec.placement {
                VolumePlacement::Local(local) => nodes.iter().find(|node| node.id == local.node_id),
                _ => None,
            };
            VolumeRow {
                id: volume.id,
                name: name(volume, &folders),
                size: words::size(volume),
                tone,
                state,
                services,
                attached: volume.observed.as_ref().is_some_and(|seen| seen.attached),
                node: node.map(|node| node.name.clone()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::databases::UsedVolume;
    use serde_json::json;

    const UPLOADS: &str = "7a000000-0000-4000-8000-000000000001";
    const NODE: &str = "5a000000-0000-4000-8000-000000000001";

    fn volume(changes: serde_json::Value) -> VolumeResource {
        let mut volume = json!({
            "id": UPLOADS, "version": 2, "generation": 1, "state": "desired", "conditions": [],
            "observed": { "attached": true, "copyId": NODE, "sizeBytes": 10_737_418_240_u64 },
            "project": { "organisationId": NODE, "projectId": NODE },
            "managedBy": { "kind": "direct" }, "drift": null, "usage": null,
            "spec": { "name": "uploads", "sizeBytes": 10_737_418_240_u64,
                      "placement": { "kind": "local", "nodeId": NODE } },
        });
        for (name, value) in changes.as_object().unwrap() {
            volume[name] = value.clone();
        }
        serde_json::from_value(volume).unwrap()
    }

    fn service(name: &str, volume: &str) -> ServiceName {
        ServiceName {
            id: NODE.parse().unwrap(),
            name: name.into(),
            leaving: false,
            stopped: false,
            ports: None,
            volumes: vec![UsedVolume {
                id: volume.parse().unwrap(),
                folder: Some("/var/lib/uploads".into()),
            }],
        }
    }

    fn row(changes: serde_json::Value, services: Option<&[ServiceName]>) -> VolumeRow {
        volume_rows(&[volume(changes)], services, &[]).remove(0)
    }

    #[test]
    fn a_volume_goes_by_its_name_and_says_who_uses_it() {
        let services = [
            service("web", UPLOADS),
            service("worker", UPLOADS),
            service("api", NODE),
        ];
        let unnamed = json!({ "spec": { "name": "volume-7a000000000040008000000000000001",
            "sizeBytes": 10_737_418_240_u64, "placement": { "kind": "scheduled" } } });
        assert_eq!(row(unnamed, Some(&services)).name, "/var/lib/uploads");
        let row = row(json!({}), Some(&services));
        assert_eq!(row.name, "uploads");
        assert_eq!(row.size, "10 GB");
        assert_eq!(row.services, Some(vec!["web".into(), "worker".into()]));
        assert_eq!((row.tone, row.state.as_str()), (Tone::Active, "In use"));
        // The name of its node is not known, so none is made up.
        assert_eq!(row.node, None);
    }

    #[test]
    fn a_volume_that_goes_or_has_trouble_says_so() {
        let state = |changes| {
            let row = row(changes, Some(&[]));
            (row.tone, row.state)
        };
        assert_eq!(
            state(json!({ "state": "deleting" })),
            (Tone::Busy, "Being removed".into())
        );
        assert_eq!(
            state(json!({ "conditions": ["growth_pending", "unavailable"] })),
            (Tone::Danger, "Not available".into())
        );
        // One that this Console does not know counts least.
        assert_eq!(
            state(json!({ "conditions": ["moved_away"] })),
            (Tone::Idle, "Other state (moved_away)".into())
        );
        assert_eq!(
            state(json!({ "conditions": ["moved_away", "growth_pending"] })),
            (Tone::Busy, "Growing".into())
        );
        assert_eq!(
            state(json!({ "conditions": ["provision_pending", "restore_pending"] })),
            (Tone::Busy, "Being filled from a snapshot".into())
        );
        assert_eq!(
            state(json!({ "conditions": ["nearly_full", "management_drift"] })),
            (Tone::Warning, "Nearly full".into())
        );
        assert_eq!(
            state(json!({ "conditions": ["node_full", "provision_pending"] })),
            (Tone::Warning, "Its machine is full".into())
        );
        assert_eq!(
            state(json!({ "conditions": ["management_drift"] })),
            state(json!({}))
        );
        let idle = json!({ "observed": { "attached": false, "copyId": NODE, "sizeBytes": null } });
        assert_eq!(state(idle), (Tone::Idle, "Not attached".into()));
        assert_eq!(
            state(json!({ "observed": null })),
            (Tone::Idle, "Not reported yet".into())
        );
    }

    #[test]
    fn a_volume_that_something_else_holds_is_not_called_unused() {
        // A virtual machine can hold it, and only the services are known here.
        let held = row(json!({}), Some(&[]));
        assert_eq!((held.tone, held.state.as_str()), (Tone::Idle, "Attached"));
        assert_eq!(words::nobody(&held), words::MAYBE_MACHINE);
        assert!(!words::row_name(&held).contains("not used"));

        // A service that is being removed holds it until it is gone.
        let leaving = [service("web", UPLOADS).leave()];
        let held = row(json!({}), Some(&leaving));
        assert_eq!(held.name, "uploads");
        assert_eq!(held.state, "In use");
        assert_eq!(words::users(&held).as_deref(), Some("web (being removed)"));

        let idle = json!({ "observed": { "attached": false, "copyId": NODE, "sizeBytes": null } });
        assert_eq!(words::nobody(&row(idle, Some(&[]))), words::UNUSED);
    }

    #[test]
    fn a_volume_does_not_claim_to_be_unused_before_the_services_are_read() {
        let idle = json!({ "observed": { "attached": false, "copyId": NODE, "sizeBytes": null } });
        let row = row(idle, None);
        assert_eq!(row.services, None);
        assert_eq!(row.state, "Not attached");
        assert_eq!(row.name, "uploads");
    }

    fn used(used: u64, free: u64) -> VolumeResource {
        volume(json!({
            "conditions": if free < 10 { json!(["nearly_full"]) } else { json!([]) },
            "usage": { "totalBytes": 100, "usedBytes": used, "availableBytes": free },
        }))
    }

    #[test]
    fn the_space_of_a_volume_is_what_can_still_be_used() {
        assert_eq!(Space::of(&volume(json!({}))), None);
        // The filesystem keeps 5 of the 100 for itself.
        let space = Space::of(&used(38, 57)).unwrap();
        assert_eq!((space.share, space.room), (Some(0.4), Room::Enough));
        let room = |full, free| Space::of(&used(full, free)).unwrap().room;
        assert_eq!(room(85, 10), Room::Enough);
        assert_eq!(room(86, 9), Room::Little);
        assert_eq!(room(94, 1), Room::Little);
        assert_eq!(room(95, 0), Room::Hardly);
        let state = |volume| {
            let row = volume_rows(&[volume], None, &[]).remove(0);
            (row.tone, row.state)
        };
        assert_eq!(state(used(86, 9)), (Tone::Warning, "Nearly full".into()));
        assert_eq!(state(used(95, 0)), (Tone::Danger, "Full".into()));
        let mut stuck = used(95, 0);
        stuck
            .conditions
            .push(canaveral_sdk::types::VolumeCondition::NodeFull);
        assert_eq!(state(stuck), (Tone::Danger, "Full".into()));
        // What happens to it says more than how full it is.
        let mut growing = used(95, 0);
        growing
            .conditions
            .insert(0, canaveral_sdk::types::VolumeCondition::GrowthPending);
        assert_eq!(state(growing), (Tone::Busy, "Growing".into()));
    }

    #[test]
    fn a_volume_only_grows_and_in_whole_gb() {
        let ten = volume(json!({}));
        assert!(grows(&ten));
        assert_eq!(larger(&ten), 20);
        let stack = json!({ "kind": "stack", "id": "3c000000-0000-4000-8000-000000000001" });
        assert!(!grows(&volume(json!({ "managedBy": stack }))));
        for typed in ["20", " 20 GB ", "20gb"] {
            assert_eq!(growth(typed, &ten), Ok(20 << 30), "{typed}");
        }
        for typed in [
            "",
            "GB",
            "0",
            "1.5",
            "-20",
            "20 MB",
            "1025",
            "99999999999999999999",
            "é€",
        ] {
            assert_eq!(growth(typed, &ten), Err(errors::GROWTH_INVALID), "{typed}");
        }
        for typed in ["10", "9"] {
            let refused = growth(typed, &ten).unwrap_err();
            assert_eq!(refused.then, "Enter more than the 10 GB that it has now.");
        }
        let sized = |bytes: u64| {
            volume(json!({ "spec": { "name": "uploads", "sizeBytes": bytes,
                                     "placement": { "kind": "scheduled" } } }))
        };
        // Half a GB doubles to one, and the largest does not grow.
        assert_eq!(larger(&sized(512 << 20)), 1);
        assert_eq!(larger(&sized(700 << 30)), 1024);
        assert!(!grows(&sized(LARGEST)));
        assert!(!grows(&volume(json!({ "state": "deleting" }))));
    }

    #[test]
    fn a_name_is_one_that_the_api_takes() {
        assert_eq!(new_name(" uploads-2 "), Ok("uploads-2".into()));
        let long = "a".repeat(64);
        for typed in [
            "", " ", "Uploads", "up loads", "-uploads", "uploads-", &long,
        ] {
            let refused = Err(errors::VOLUME_NAME_INVALID);
            assert_eq!(new_name(typed), refused, "{typed}");
        }
    }

    #[test]
    fn only_a_volume_that_nothing_uses_can_be_removed() {
        let free = json!({ "attached": false, "copyId": NODE, "sizeBytes": null });
        let idle = volume(json!({ "observed": free }));
        assert!(removes(&idle, false));
        assert!(!removes(&idle, true));
        // No machine has made it yet, so nothing is in it.
        assert!(removes(&volume(json!({ "observed": null })), false));
        // Its machine has not let go of it.
        assert!(!removes(&volume(json!({})), false));
        let stack = json!({ "kind": "stack", "id": NODE });
        for other in [
            json!({ "observed": free, "state": "deleting" }),
            json!({ "observed": free, "conditions": ["attachment_pending"] }),
            json!({ "observed": free, "conditions": ["detach_unconfirmed"] }),
            json!({ "observed": free, "managedBy": stack }),
            json!({ "observed": free, "drift": { "kind": "direct" } }),
        ] {
            assert!(!removes(&volume(other.clone()), false), "{other}");
        }
    }

    #[test]
    fn what_goes_with_a_volume_is_said_before_it_is_removed() {
        let measured = words::removing(&used(38, 57));
        assert!(measured.contains("38 bytes"), "{measured}");
        assert!(measured.contains("gone for good"), "{measured}");
        assert!(!words::removing(&volume(json!({}))).contains("last used"));
    }
}
