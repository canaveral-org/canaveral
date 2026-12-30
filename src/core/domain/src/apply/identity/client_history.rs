//! Durable connection facts. Session authorisation reads do not write history.

use super::{records::*, *};
use crate::client_history::{CLIENT_HISTORY_BATCH, CLIENT_HISTORY_CAP, CLIENT_HISTORY_DAYS};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

pub(in crate::apply) fn prepare(reader: &impl Reader, command: &CommandV2) -> Decision<Plan> {
    let Mutation::RecordClientHistory { rows } = &command.mutation else {
        return Err(StoreError::Corrupt.into());
    };
    if rows.is_empty() || rows.len() > CLIENT_HISTORY_BATCH {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let now = super::super::maintenance::clock(reader)?.at;
    if now == 0 {
        return Err(ErrorCode::ServiceClockUnavailable.into());
    }
    let mut projects = BTreeMap::<ProjectScope, Vec<_>>::new();
    for row in rows.iter().filter(|row| row.valid()) {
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
            if position.at <= floor
                || index.discarded_through.is_some_and(|last| position <= last)
                || index.evicted.contains(&position)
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
                    // Keep the first committed facts for this receipt. One inconsistent
                    // retry must not block other receipts in the same journal batch.
                    continue;
                }
                // A replay of an open observation cannot undo the close.
                if old.ended_at.is_some() {
                    continue;
                }
            } else {
                let position_index = index.positions.binary_search(&position).unwrap_err();
                index.positions.insert(position_index, position);
                index.retained_principals.insert(row.id, row.principal);
            }
            pending.insert(row.id, row.clone());
        }
        let expired = index.positions.partition_point(|entry| entry.at <= floor);
        let expired: Vec<_> = index.positions.drain(..expired).collect();
        if let Some(position) = expired.last() {
            index.discarded_through = Some(*position);
        }
        let evicted = evict(reader, project, &mut index)?;
        for position in expired.into_iter().chain(evicted) {
            let key = ClientHistoryRowKey::new(project, position.id);
            let principal = match index.retained_principals.remove(&position.id) {
                Some(principal) => principal,
                None => {
                    records::get(reader, key)?
                        .ok_or(StoreError::Corrupt)?
                        .principal
                }
            };
            pending.remove(&position.id);
            index.mark_omitted(principal, now);
            records::stage_prune(&mut plan, key);
        }
        index.trim_omitted(floor);
        index.trim_evicted(floor);
        for (id, row) in pending {
            records::stage(&mut plan, ClientHistoryRowKey::new(project, id), row);
        }
        records::stage(&mut plan, index_key, index);
    }
    Ok(plan)
}

/// Drop from the largest retained share. With equal shares, take the oldest
/// row first. The retained index is capped, and the ordering changes only for
/// the principal whose oldest row was removed.
fn evict(
    reader: &impl Reader,
    project: ProjectScope,
    index: &mut ClientHistoryIndex,
) -> StorageResult<BTreeSet<ClientHistoryPosition>> {
    let excess = index.positions.len().saturating_sub(CLIENT_HISTORY_CAP);
    if excess == 0 {
        return Ok(BTreeSet::new());
    }
    let mut by_principal = BTreeMap::<_, VecDeque<_>>::new();
    for position in &index.positions {
        // Older indexes have no principal cache. Read each missing entry once.
        let principal = match index.retained_principals.entry(position.id) {
            std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::btree_map::Entry::Vacant(entry) => *entry.insert(
                records::get(reader, ClientHistoryRowKey::new(project, position.id))?
                    .ok_or(StoreError::Corrupt)?
                    .principal,
            ),
        };
        by_principal
            .entry(principal)
            .or_default()
            .push_back(*position);
    }
    let mut order = by_principal
        .iter()
        .map(|(principal, positions)| (Reverse(positions.len()), positions[0], *principal))
        .collect::<BTreeSet<_>>();
    let mut removed = BTreeSet::new();
    for _ in 0..excess {
        let (_, oldest, principal) = order.pop_first().ok_or(StoreError::Corrupt)?;
        removed.insert(oldest);
        let positions = by_principal
            .get_mut(&principal)
            .ok_or(StoreError::Corrupt)?;
        positions.pop_front();
        if let Some(next) = positions.front() {
            order.insert((Reverse(positions.len()), *next, principal));
        }
    }
    index
        .positions
        .retain(|position| !removed.contains(position));
    index.evicted.extend(&removed);
    Ok(removed)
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
        || !index.evicted.is_empty()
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
        index.retained_principals.remove(&position.id);
        records::prune_now(tx, row_key)?;
    }
    let before = (index.omitted_people.len(), index.evicted.len());
    index.trim_omitted(floor);
    index.trim_evicted(floor);
    if expired > 0 || before != (index.omitted_people.len(), index.evicted.len()) {
        tx.put(
            RecordKey::ClientHistoryIndex(project),
            Record::ClientHistoryIndex(index.clone()),
        )?;
    }
    Ok(
        !index.positions.is_empty()
            || !index.omitted_people.is_empty()
            || !index.evicted.is_empty(),
    )
}
