//! Operators: the accounts that run the installation. An operator invites
//! another one with a one-time setup credential and can take the role away,
//! but never from the last one.

use super::session::person;
use super::tenant::any_object;
use super::*;
use crate::apply::mutation::{bumped, expect_version, expiry, free};

pub(super) fn operator_object(id: Uuid) -> Object {
    obj(Collection::Operators, id)
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    match &command.mutation {
        Mutation::InviteOperator {
            operator_id,
            setup,
            note,
        } => invite(
            reader,
            identity,
            *operator_id,
            setup,
            note.as_deref(),
            command.at,
        ),
        Mutation::RemoveOperator { operator_id } => {
            remove(reader, identity, *operator_id, command.if_match, command.at)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// The operator from the installation's setup, while nobody was invited yet.
/// It has no row of its own until the first invitation, and is then the only
/// operator, so the caller is that operator. Its row has the account's ID.
pub(in crate::apply) fn from_setup(
    reader: &impl Reader,
    identity: Identity,
) -> Decision<Option<Operator>> {
    if !identity.is_operator() || !reader.objects(Collection::Operators, None, 1)?.is_empty() {
        return Ok(None);
    }
    let id = person(identity)?;
    let Some(Resource::Account(account)) = resource(reader, Subject::Account(id))? else {
        return Err(StoreError::Corrupt.into());
    };
    Ok(Some(Operator {
        id,
        state: OperatorState::Active,
        account_id: Some(id),
        display_name: None,
        created_by: id,
        created_at: account.created_at,
        expires_at: None,
        joined_at: Some(account.created_at),
        removed_by: None,
        removed_at: None,
        note: None,
        version: 1,
    }))
}

/// One operator's row, for a caller who may read operators.
pub(in crate::apply) fn read(
    reader: &impl Reader,
    identity: Identity,
    id: Uuid,
) -> Decision<Resource> {
    match from_setup(reader, identity)? {
        Some(first) if first.id == id => Ok(Resource::Operator(first)),
        _ => required(reader, operator_object(id)),
    }
}

fn invite(
    reader: &impl Reader,
    identity: Identity,
    operator_id: Uuid,
    setup: &SetupGrant,
    note: Option<&str>,
    at: Timestamp,
) -> Decision<Plan> {
    if let Some(note) = note {
        validate_setup_note(note)?;
    }
    expiry(at, setup.expires_at, MAX_SETUP_LIFETIME)?;
    let object = operator_object(operator_id);
    free(reader, object)?;
    let key = SetupKey::new(setup.verifier);
    if records::contains(reader, key)? {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let first = from_setup(reader, identity)?;
    if first.as_ref().is_some_and(|first| first.id == operator_id) {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let mut plan = Plan::returning(
        Subject::Object(object),
        Resource::Operator(Operator {
            id: operator_id,
            state: OperatorState::Invited,
            account_id: None,
            display_name: None,
            created_by: person(identity)?,
            created_at: at,
            expires_at: Some(setup.expires_at),
            joined_at: None,
            removed_by: None,
            removed_at: None,
            note: note.map(str::to_owned),
            version: 1,
        }),
    );
    if let Some(first) = first {
        let object = operator_object(first.id);
        plan.upsert(Subject::Object(object), Resource::Operator(first));
    }
    records::stage(
        &mut plan,
        key,
        SetupRecord {
            expires_at: setup.expires_at,
            member: Some(object),
            audit: None,
            redeemed: false,
        },
    );
    records::stage(&mut plan, PendingSetupKey::new(object), setup.verifier);
    Ok(plan)
}

fn remove(
    reader: &impl Reader,
    identity: Identity,
    operator_id: Uuid,
    version: Option<Version>,
    at: Timestamp,
) -> Decision<Plan> {
    let remover = person(identity)?;
    let object = operator_object(operator_id);
    let Resource::Operator(operator) = read(reader, identity, operator_id)? else {
        return Err(StoreError::Corrupt.into());
    };
    if operator.state == OperatorState::Removed {
        return Err(ErrorCode::NotFound.into());
    }
    expect_version(operator.version, version)?;
    let mut plan = Plan::new(Applied::Empty);
    if operator.state == OperatorState::Active {
        let account_id = operator.account_id.ok_or(StoreError::Corrupt)?;
        // Whoever loses the role may still know the credentials they made.
        let mut others = false;
        let mut invitations = Vec::new();
        any_object(reader, Collection::Operators, |candidate, resource| {
            let Resource::Operator(value) = resource else {
                return Err(StoreError::Corrupt.into());
            };
            match value.state {
                OperatorState::Active => others |= candidate != object,
                OperatorState::Invited if value.created_by == account_id => {
                    invitations.push(value);
                }
                OperatorState::Invited | OperatorState::Removed => {}
            }
            Ok(false)
        })?;
        if !others {
            return Err(ErrorCode::LastOperator.into());
        }
        set_operator(reader, &mut plan, account_id, false)?;
        for invitation in invitations {
            end(&mut plan, invitation, remover, at)?;
        }
    }
    end(&mut plan, operator, remover, at)?;
    Ok(plan)
}

/// Records the end of an operator or an invitation. An open invitation's
/// credential stops working with it.
fn end(plan: &mut Plan, mut operator: Operator, remover: Uuid, at: Timestamp) -> Decision<()> {
    let object = operator_object(operator.id);
    if operator.state == OperatorState::Invited {
        records::stage_prune(plan, PendingSetupKey::new(object));
    }
    operator.state = OperatorState::Removed;
    operator.removed_by = Some(remover);
    operator.removed_at = Some(at);
    plan.upsert(
        Subject::Object(object),
        bumped(Resource::Operator(operator))?,
    );
    Ok(())
}

/// Whether the invitation in `object` waits for the credential `verifier`.
pub(super) fn invitation_open(
    reader: &impl Reader,
    object: Object,
    verifier: Verifier,
) -> StorageResult<bool> {
    Ok(
        matches!(object_resource(reader, object)?, Some(Resource::Operator(value))
            if value.state == OperatorState::Invited)
            && records::get(reader, PendingSetupKey::new(object))? == Some(verifier),
    )
}

/// Makes `account` the operator its invitation in `object` was for. A new
/// account already has the role from its own row.
pub(super) fn join(
    reader: &impl Reader,
    plan: &mut Plan,
    object: Object,
    account: Uuid,
    existing: bool,
    at: Timestamp,
) -> Decision<()> {
    let Resource::Operator(mut operator) = required(reader, object)? else {
        return Err(StoreError::Corrupt.into());
    };
    if existing {
        plan.outcome = Applied::Resource(set_operator(reader, plan, account, true)?);
    }
    operator.state = OperatorState::Active;
    operator.account_id = Some(account);
    operator.joined_at = Some(at);
    records::stage_prune(plan, PendingSetupKey::new(object));
    plan.upsert(
        Subject::Object(object),
        bumped(Resource::Operator(operator))?,
    );
    Ok(())
}

fn set_operator(
    reader: &impl Reader,
    plan: &mut Plan,
    account: Uuid,
    operator: bool,
) -> Decision<Resource> {
    let subject = Subject::Account(account);
    let Some(Resource::Account(mut value)) = resource(reader, subject)? else {
        return Err(StoreError::Corrupt.into());
    };
    if value.operator == operator {
        return Err(ErrorCode::AlreadyExists.into());
    }
    value.operator = operator;
    let value = bumped(Resource::Account(value))?;
    plan.upsert(subject, value.clone());
    Ok(value)
}
