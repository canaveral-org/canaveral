//! The organisation whose containers this host runs. The operator dedicates
//! the node to it at control, so the host asks control instead of having it
//! written into a file by hand. The first answer stays: the container journal
//! and the disks on this host belong to that organisation.

use super::*;

const FILE: &str = "organisation.json";

/// The configured organisation, or the one control named before.
pub(in crate::node_enrolment) fn known(
    queue: &std::path::Path,
    configured: Option<Uuid>,
) -> Result<Option<Uuid>, Failure> {
    match configured {
        Some(organisation) => Ok(Some(organisation)),
        None => load(&queue.join(FILE)),
    }
}

/// Ask control once, and keep what it says. `None` while the node serves
/// every organisation.
pub(in crate::node_enrolment) async fn ask(
    queue: &std::path::Path,
    member: &member::MemberState,
    key: &KeyPair,
) -> Result<Option<Uuid>, Failure> {
    let (probe, _unused) = mesh::probe_channel();
    let request = placement::Request::Tenancy {
        nonce: Uuid::new_v4(),
    };
    let placement::Reply::Tenancy {
        organisation_id, ..
    } = member::contact_placement(member, key, request, probe).await?
    else {
        return Err(crypto_error());
    };
    if let Some(organisation) = organisation_id {
        save(&queue.join(FILE), &organisation, false)?;
    }
    Ok(organisation_id)
}
