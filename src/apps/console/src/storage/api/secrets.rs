//! The changes of the passwords and keys of a project: make one, give one a
//! new value and delete one. No answer holds a value.

use canaveral_sdk::{
    types::{Id, SecretPatch, SecretPut},
    Secret, Uuid,
};
use gpui_kit::App;

use super::{
    changes::{client, send},
    MutationId,
};
use crate::model::errors::Wording;

/// Stores a value under a name: `createSecret`, with a new ID, which this
/// returns. No service has it yet.
pub fn create_secret(
    (organisation, project): (Id, Id),
    name: String,
    value: &Secret,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<(MutationId, Id), Wording> {
    let id = Uuid::new_v4();
    let body = SecretPut {
        name,
        value_base64: value.to_base64(),
    };
    let call = client(cx)?.create_secret(organisation, project, id, body);
    Ok((send(call, false, reload, cx), id))
}

/// Replaces the value of a secret: `replaceSecret` on the version that was
/// read, so that nobody writes over a value that they did not know of.
pub fn replace_secret(
    (organisation, project, secret): (Id, Id, Id),
    version: u64,
    value: &Secret,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let body = SecretPatch {
        value_base64: value.to_base64(),
    };
    let call = client(cx)?.replace_secret(organisation, project, secret, version, body);
    Ok(send(call, true, reload, cx))
}

/// Deletes a secret with its value: `deleteSecret` on the version that was
/// read. The API refuses it while a service uses the secret.
pub fn delete_secret(
    (organisation, project, secret): (Id, Id, Id),
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.delete_secret(organisation, project, secret, version);
    Ok(send(call, true, reload, cx))
}
