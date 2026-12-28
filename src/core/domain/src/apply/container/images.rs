//! Which of a host's images a service can still start from.

use crate::apply::endpoint_projection::{every_row, service_object};
use crate::apply::*;
use canaveral_domain_container::{ProjectImage, MAX_PROJECT_IMAGES};
use std::collections::BTreeSet;

/// How many services one read looks at. With more it fails, and the host keeps
/// every image it does not know about.
const MAX_SERVICES: usize = 4096;

/// Those of `images` that a service in their project is pinned to, whether it
/// runs or is stopped, for the organisation `node` works for.
pub(in crate::apply) fn pinned(
    reader: &impl Reader,
    node: NodeActor,
    images: &BTreeSet<ProjectImage>,
) -> Decision<BTreeSet<ProjectImage>> {
    if images.len() > MAX_PROJECT_IMAGES {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let node = mutation::cluster_view::node_at(reader, node)?;
    let NodeTenancy::Dedicated { organisation_id } = node.cluster.tenancy else {
        return Err(ErrorCode::NotFound.into());
    };
    let projects: BTreeSet<_> = images.iter().map(|image| image.project_id).collect();
    let mut pinned = BTreeSet::new();
    let mut budget = MAX_SERVICES;
    for project_id in projects {
        let project = ProjectScope {
            organisation_id,
            project_id,
        };
        let services = Collection::PermanentLive {
            project,
            resource_kind: PermanentKind::Service,
        };
        let complete = every_row(reader, services, &mut budget, |service, _| {
            let service = service_object(project, service.id);
            let pins = storage::latest_images(reader, service)?.unwrap_or_default();
            pinned.extend(pins.into_values().map(|pin| ProjectImage {
                project_id,
                digest: pin.root.digest,
            }));
            Ok(())
        })?;
        if !complete {
            return Err(ErrorCode::Unavailable.into());
        }
    }
    pinned.retain(|image| images.contains(image));
    Ok(pinned)
}
