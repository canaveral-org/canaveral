//! Account devices are bound to a normal authenticated session at first use.

use super::{records::*, *};
use crate::client_devices::{valid_label, CLIENT_DEVICE_DAY, CLIENT_DEVICE_IDLE};

/// A session copied after it has started to be used must not create another
/// device, and a session left signed in may not silently register a device.
const FRESH_SIGN_IN: u64 = 5 * 60;

fn time(reader: &impl Reader) -> Decision<Timestamp> {
    let at = super::super::maintenance::clock(reader)?.at;
    if at == 0 {
        return Err(ErrorCode::ServiceClockUnavailable.into());
    }
    Ok(at)
}

fn session(reader: &impl Reader, actor: Actor) -> Decision<Session> {
    let Actor::Session(verifier) = actor else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    records::get(reader, SessionKey::new(verifier))?
        .map(|row| row.session)
        .ok_or_else(|| ErrorCode::Unauthenticated.into())
}

fn account(identity: Identity, requested: Option<Uuid>) -> Decision<Uuid> {
    let Identity::Person {
        account, operator, ..
    } = identity
    else {
        return Err(ErrorCode::NotFound.into());
    };
    if requested.is_some() && !operator {
        return Err(ErrorCode::NotFound.into());
    }
    Ok(requested.unwrap_or(account))
}

fn fresh(session: &Session, now: Timestamp) -> Decision<()> {
    if now.saturating_sub(session.created_at) > FRESH_SIGN_IN {
        return Err(ErrorCode::ClientDeviceSignIn.into());
    }
    Ok(())
}

pub(in crate::apply) fn list(reader: &impl Reader, identity: Identity) -> Decision<View> {
    super::check(reader, identity, Action::ReadMe, Target::Public)?;
    let key = ClientDevicesKey::new(account(identity, None)?);
    let rows = records::get(reader, key)?.unwrap_or_default();
    Ok(View::ClientDevices(
        rows.into_iter().map(|row| row.device).collect(),
    ))
}

/// Checks a private service connection in the same store read as its project
/// authorization. The queued use command rechecks these conditions on apply.
pub(in crate::apply) fn check(
    reader: &impl Reader,
    actor: Actor,
    proof: ClientDeviceProof,
) -> Decision<bool> {
    let session = session(reader, actor)?;
    let now = time(reader)?;
    if records::get(
        reader,
        ClientDeviceBindingKey::new(session.account_id, session.id),
    )? != Some(proof.id)
    {
        return Err(ErrorCode::ClientDeviceRevoked.into());
    }
    let devices =
        records::get(reader, ClientDevicesKey::new(session.account_id))?.unwrap_or_default();
    let row = devices
        .iter()
        .find(|row| row.device.id == proof.id && row.verifier.matches(proof.verifier))
        .ok_or(ErrorCode::ClientDeviceRevoked)?;
    if now >= row.device.expires_at {
        return Err(ErrorCode::ClientDeviceSignIn.into());
    }
    Ok(now.saturating_sub(row.device.last_used_at) >= CLIENT_DEVICE_DAY)
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let mut plan = Plan::new(Applied::Empty);
    match &command.mutation {
        Mutation::BindClientDevice {
            proof,
            name,
            platform,
            new_registration,
        } => {
            let session = session(reader, command.actor)?;
            let now = time(reader)?;
            let binding = ClientDeviceBindingKey::new(session.account_id, session.id);
            let existing = records::get(reader, binding)?;
            if existing.is_some_and(|id| id != proof.id) {
                return Err(ErrorCode::ClientDeviceSignIn.into());
            }
            let key = ClientDevicesKey::new(session.account_id);
            let mut rows = records::get(reader, key)?.unwrap_or_default();
            match rows.binary_search_by_key(&proof.id, |row| row.device.id) {
                Ok(index) => {
                    let row = &mut rows[index];
                    if !row.verifier.matches(proof.verifier) {
                        return Err(ErrorCode::ClientDeviceRevoked.into());
                    }
                    if now >= row.device.expires_at {
                        fresh(&session, now)?;
                        if existing.is_some() || session.created_at < row.device.expires_at {
                            return Err(ErrorCode::ClientDeviceSignIn.into());
                        }
                        row.device.last_used_at = now;
                        row.device.expires_at = now.saturating_add(CLIENT_DEVICE_IDLE);
                        records::stage(&mut plan, key, rows);
                    }
                }
                Err(_) => {
                    if existing.is_some() || !new_registration {
                        return Err(ErrorCode::ClientDeviceRevoked.into());
                    }
                    fresh(&session, now)?;
                    if proof.id.is_nil() || !valid_label(name) || !valid_label(platform) {
                        return Err(ErrorCode::InvalidRequest.into());
                    }
                    rows.retain(|row| row.device.expires_at > now);
                    if rows.len() >= MAX_CLIENT_DEVICES {
                        return Err(ErrorCode::ClientDeviceLimit.into());
                    }
                    let index = rows.partition_point(|row| row.device.id < proof.id);
                    rows.insert(
                        index,
                        ClientDeviceRecord {
                            device: ClientDevice {
                                id: proof.id,
                                name: name.clone(),
                                platform: platform.clone(),
                                created_at: now,
                                last_used_at: now,
                                expires_at: now.saturating_add(CLIENT_DEVICE_IDLE),
                            },
                            verifier: proof.verifier,
                        },
                    );
                    records::stage(&mut plan, key, rows);
                }
            }
            if existing.is_none() {
                records::stage(&mut plan, binding, proof.id);
            }
        }
        Mutation::UseClientDevice { proof } => {
            if check(reader, command.actor, *proof)? {
                let session = session(reader, command.actor)?;
                let now = time(reader)?;
                let key = ClientDevicesKey::new(session.account_id);
                let mut rows = records::get(reader, key)?.ok_or(StoreError::Corrupt)?;
                let row = rows
                    .iter_mut()
                    .find(|row| row.device.id == proof.id)
                    .ok_or(StoreError::Corrupt)?;
                row.device.last_used_at = now;
                row.device.expires_at = now.saturating_add(CLIENT_DEVICE_IDLE);
                records::stage(&mut plan, key, rows);
            }
        }
        Mutation::RemoveClientDevice {
            account_id,
            device_id,
        } => {
            let key = ClientDevicesKey::new(account(identity, *account_id)?);
            let mut rows = records::get(reader, key)?.unwrap_or_default();
            let index = rows
                .binary_search_by_key(device_id, |row| row.device.id)
                .map_err(|_| ErrorCode::NotFound)?;
            rows.remove(index);
            if rows.is_empty() {
                records::stage_prune(&mut plan, key);
            } else {
                records::stage(&mut plan, key, rows);
            }
        }
        _ => return Err(StoreError::Corrupt.into()),
    }
    Ok(plan)
}
