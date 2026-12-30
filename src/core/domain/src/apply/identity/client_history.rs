//! Durable connection facts. Session authorisation reads do not write history.

use super::{records::*, *};
use crate::client_history::{CLIENT_HISTORY_BATCH, CLIENT_HISTORY_CAP, CLIENT_HISTORY_DAYS};
use std::collections::BTreeMap;

pub(in crate::apply) fn prepare(reader: &impl Reader, command: &CommandV2) -> Decision<Plan> {
    let Mutation::RecordClientHistory { rows } = &command.mutation else {
        return Err(StoreError::Corrupt.into());
    };
    if rows.is_empty() || rows.len() > CLIENT_HISTORY_BATCH || rows.iter().any(|row| !row.valid()) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let now = super::super::maintenance::clock(reader)?.at;
    if now == 0 {
        return Err(ErrorCode::ServiceClockUnavailable.into());
    }
    let mut projects = BTreeMap::<ProjectScope, Vec<_>>::new();
    for row in rows {
        projects.entry(row.project).or_default().push(row);
    }
    let mut plan = Plan::new(Applied::Empty);
    for (project, mut new) in projects {
        new.sort_by_key(|row| row.position());
        let index_key = ClientHistoryIndexKey::new(project);
        let mut index = records::get(reader, index_key)?.unwrap_or_default();
        let mut pending = BTreeMap::<Uuid, ClientHistoryRow>::new();
        let floor = now.saturating_sub(CLIENT_HISTORY_DAYS);
        for row in new {
            let position = row.position();
            if position.at <= floor || index.discarded_through.is_some_and(|last| position <= last)
            {
                continue;
            }
            let old = pending.get(&row.id).cloned().or(records::get(
                reader,
                ClientHistoryRowKey::new(project, row.id),
            )?);
            if let Some(old) = old {
                if old.principal != row.principal
                    || old.device_id != row.device_id
                    || old.project != row.project
                    || old.port != row.port
                    || old.service_id != row.service_id
                    || old.started_at != row.started_at
                    || old.attempts != row.attempts
                {
                    return Err(ErrorCode::OperationConflict.into());
                }
                // A replay of an open observation cannot undo the close.
                if old.ended_at.is_some() {
                    continue;
                }
            } else {
                let position_index = index.positions.binary_search(&position).unwrap_err();
                index.positions.insert(position_index, position);
            }
            pending.insert(row.id, row.clone());
        }
        let excess = (index.positions.len().saturating_sub(CLIENT_HISTORY_CAP))
            .max(index.positions.partition_point(|entry| entry.at <= floor));
        let omitted: Vec<_> = index.positions.drain(..excess).collect();
        for position in omitted {
            index.discarded_through = Some(position);
            let key = ClientHistoryRowKey::new(project, position.id);
            let row = match pending.remove(&position.id) {
                Some(row) => row,
                None => records::get(reader, key)?.ok_or(StoreError::Corrupt)?,
            };
            index.mark_omitted(row.principal, now);
            records::stage_prune(&mut plan, key);
        }
        index.trim_omitted(floor);
        for (id, row) in pending {
            records::stage(&mut plan, ClientHistoryRowKey::new(project, id), row);
        }
        records::stage(&mut plan, index_key, index);
    }
    Ok(plan)
}

pub(in crate::apply) fn read(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    mine: bool,
    before: Option<ClientHistoryPosition>,
    limit: u16,
) -> Decision<View> {
    if mine {
        check(reader, identity, Action::ReadMe, Target::Public)?;
    } else {
        check(
            reader,
            identity,
            Action::ReadClientHistory,
            Target::Project(project),
        )
        .map_err(|error| match error {
            Failure::Rejected(ErrorCode::Forbidden) => ErrorCode::NotFound.into(),
            error => error,
        })?;
    }
    let Identity::Person { account, .. } = identity else {
        return Err(ErrorCode::NotFound.into());
    };
    let limit = crate::apply::page_size(limit)?;
    let index = records::get(reader, ClientHistoryIndexKey::new(project))?.unwrap_or_default();
    let floor = super::super::maintenance::clock(reader)?
        .at
        .saturating_sub(CLIENT_HISTORY_DAYS);
    let mut personal_omission = index
        .omitted_people
        .get(&account)
        .is_some_and(|at| *at > floor);
    let known_omission = index.discarded_through.is_some()
        || index
            .positions
            .first()
            .is_some_and(|entry| entry.at <= floor);
    let mut items = Vec::new();
    let mut next_before = None;
    for position in index.positions.into_iter().rev() {
        if position.at <= floor && !mine {
            break;
        }
        let row = records::get(reader, ClientHistoryRowKey::new(project, position.id))?
            .ok_or(StoreError::Corrupt)?;
        if mine && row.principal != ClientHistoryPrincipal::Account(account) {
            continue;
        }
        if position.at <= floor {
            personal_omission = true;
            break;
        }
        if before.is_some_and(|before| position >= before) {
            continue;
        }
        if items.len() == limit {
            next_before = items.last().map(ClientHistoryRow::position);
            break;
        }
        items.push(row);
    }
    Ok(View::ClientHistory(ClientHistoryPage {
        items,
        next_before,
        // A personal page never reports traffic volumes for other people.
        history_truncated: if mine {
            personal_omission
        } else {
            known_omission
        },
    }))
}

/// Visits a project with retained rows once a day, including idle projects.
pub(in crate::apply) fn prune(
    tx: &mut impl Transaction,
    project: ProjectScope,
) -> StorageResult<bool> {
    let key = ClientHistoryIndexKey::new(project);
    let Some(mut index) = records::get(tx, key)? else {
        return Ok(false);
    };
    let now = super::super::maintenance::clock(tx)?.at;
    let floor = now.saturating_sub(CLIENT_HISTORY_DAYS);
    let expired = index.positions.partition_point(|entry| entry.at <= floor);
    let omitted: Vec<_> = index.positions.drain(..expired).collect();
    for position in omitted {
        index.discarded_through = Some(position);
        let row_key = ClientHistoryRowKey::new(project, position.id);
        let row = records::get(tx, row_key)?.ok_or(StoreError::Corrupt)?;
        index.mark_omitted(row.principal, now);
        records::prune_now(tx, row_key)?;
    }
    let before = index.omitted_people.len();
    index.trim_omitted(floor);
    if expired > 0 || before != index.omitted_people.len() {
        tx.put(
            RecordKey::ClientHistoryIndex(project),
            Record::ClientHistoryIndex(index.clone()),
        )?;
    }
    Ok(!index.positions.is_empty() || !index.omitted_people.is_empty())
}
