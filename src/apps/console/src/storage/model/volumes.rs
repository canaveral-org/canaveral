//! The volumes of a project, ready to show: each with the services that use it.

use canaveral_sdk::types::{Id, Node, VolumePlacement, VolumeResource};

use crate::model::{databases::ServiceName, look::Tone, text::volumes as words};

/// One volume. The API gives it no name, so it goes by the folder that its
/// services know it as.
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
                name: if folders.is_empty() {
                    words::name(volume)
                } else {
                    folders.join(", ")
                },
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
    fn a_volume_goes_by_its_folder_and_names_who_uses_it() {
        let services = [
            service("web", UPLOADS),
            service("worker", UPLOADS),
            service("api", NODE),
        ];
        let row = row(json!({}), Some(&services));
        assert_eq!(row.name, "/var/lib/uploads");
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
        assert_eq!(held.name, "/var/lib/uploads");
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
        assert_eq!(row.name, "volume-000000000001");
    }
}
