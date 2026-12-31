use super::*;

/// Identify the writers named in a read-only apply preview. The full plan
/// validates these handoffs before they can change anything.
pub(super) fn preview_returns(
    manager: PermanentManager,
    current: &BTreeMap<String, Vec<PermanentResource>>,
    desired: &BTreeMap<&str, BTreeSet<Uuid>>,
    removals: &[String],
    wanted: &PermanentSpec,
) -> Vec<Object> {
    let volumes = wanted.volume_ids();
    current
        .values()
        .flatten()
        .filter(|row| {
            if row.managed_by != manager
                || row.state != PermanentState::Desired
                || row.spec.name == wanted.name
            {
                return false;
            }
            let old_volumes = row.spec.volume_ids();
            let gives_volume = old_volumes.intersection(&volumes).any(|volume| {
                desired
                    .get(row.spec.name.as_str())
                    .is_some_and(|next| !next.contains(volume))
            });
            gives_volume || removals.contains(&row.spec.name) && !old_volumes.is_disjoint(&volumes)
        })
        .map(permanent::resource_object)
        .collect()
}

pub(super) fn prepare(
    target: ReleaseTarget<'_>,
    plan: &mut Plan,
    reader: &impl Reader,
    release: &mut StackRelease,
    current: &BTreeMap<String, Vec<PermanentResource>>,
) -> Decision<Vec<StackVolumeTransfer>> {
    let mut desired = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let staged = resources::Overlay::new(reader, &plan.writes);
    for member in &release.services {
        let version = history::release_version(
            &staged,
            service(target.project, member.service),
            member.revision,
        )?;
        let volumes = if version.spec.stopped() {
            BTreeSet::new()
        } else {
            version.spec.volume_ids()
        };
        for &volume in &volumes {
            if owners
                .insert(volume, &member.name)
                .is_some_and(|earlier| earlier != &member.name)
            {
                return Err(ErrorCode::VolumeWriterBusy.into());
            }
        }
        desired.insert(&member.name, volumes);
    }
    let mut transfers = Vec::new();
    for row in current
        .values()
        .flatten()
        .filter(|row| row.state == PermanentState::Desired && !row.spec.stopped())
    {
        let mut receivers = row
            .spec
            .volume_ids()
            .into_iter()
            .filter_map(|volume| owners.get(&volume).copied())
            .filter(|receiver| **receiver != row.spec.name)
            .collect::<BTreeSet<_>>();
        let Some(receiver) = receivers.pop_first() else {
            continue;
        };
        if !receivers.is_empty() || row.managed_by != target.manager() {
            return Err(ErrorCode::VolumeWriterBusy.into());
        }
        if !release.removed_services.contains(&row.spec.name)
            && !desired.contains_key(&row.spec.name)
        {
            return Err(ErrorCode::VolumeWriterBusy.into());
        }
        transfers.push((row, receiver.clone()));
    }
    // A donor is parked before its receiver starts, and receives its own new
    // settings after that receiver has passed readiness.
    let mut ordered = Vec::new();
    let mut pending = release.services.clone();
    while !pending.is_empty() {
        let ready = pending
            .iter()
            .position(|member| {
                transfers.iter().all(|(donor, receiver)| {
                    donor.spec.name != member.name
                        || !pending.iter().any(|other| other.name == *receiver)
                })
            })
            .ok_or(ErrorCode::VolumeSwapUnsupported)?;
        ordered.push(pending.remove(ready));
    }
    release.services = ordered;
    let mut result = Vec::with_capacity(transfers.len());
    for (row, receiver) in transfers {
        let object = service(target.project, row.id);
        let revision = history::pin_release(plan, reader, object, version_of(reader, row)?)?;
        if !release.interrupted_services.contains(&row.spec.name) {
            release.interrupted_services.push(row.spec.name.clone());
        }
        result.push(StackVolumeTransfer {
            donor: StackReleaseMember {
                name: row.spec.name.clone(),
                service: row.id,
                revision,
                images: BTreeMap::new(),
                adopt: false,
                overwrite: false,
                expected_state: Some(service_state(row)?),
            },
            receiver,
        });
    }
    Ok(result)
}

pub(super) fn has_parked_donors(
    work: &StackReleaseWork,
    progress: &StackReleaseProgress,
    receiver: &str,
) -> bool {
    work.transfers.iter().any(|transfer| {
        transfer.receiver == receiver && progress.parked.contains_key(&transfer.donor.service)
    })
}

pub(super) fn park(
    target: ReleaseTarget<'_>,
    plan: &mut Plan,
    reader: &impl Reader,
    release: &mut StackRelease,
    progress: &mut StackReleaseProgress,
    work: &StackReleaseWork,
    receiver: &str,
) -> Decision<bool> {
    for transfer in work
        .transfers
        .iter()
        .filter(|transfer| transfer.receiver == receiver)
    {
        let donor = &transfer.donor;
        let object = service(target.project, donor.service);
        let row = permanent::row(reader, object)?;
        let current = service_state(&row)?;
        if let Some(parked) = progress.parked.get(&donor.service) {
            if &current != parked {
                return Err(ErrorCode::PermanentManagementConflict.into());
            }
            if row
                .conditions
                .iter()
                .any(|condition| condition.kind == PermanentConditionType::Stopped)
            {
                continue;
            }
            let deadline = progress
                .deadline
                .get_or_insert(target.at.saturating_add(PROGRESS_WAIT_SECONDS));
            return if target.at < *deadline {
                Ok(false)
            } else {
                Err(ErrorCode::PermanentBusy.into())
            };
        }
        if Some(current) != donor.expected_state {
            return Err(ErrorCode::PermanentManagementConflict.into());
        }
        let mut version = history::release_version(reader, object, donor.revision)?;
        let PermanentConfig::Service(service) = &mut version.spec.workload else {
            return Err(StoreError::Corrupt.into());
        };
        service.stopped = true;
        let (mut staged, _) = target.install_settings(
            reader,
            object,
            false,
            &version,
            release.created_by.as_ref(),
        )?;
        history::set_stack_stopped(&mut staged, reader, object, true)?;
        let Applied::Resource(Resource::Permanent(parked)) = &staged.outcome else {
            return Err(StoreError::Corrupt.into());
        };
        progress
            .parked
            .insert(donor.service, service_state(parked)?);
        progress.deadline = Some(target.at.saturating_add(PROGRESS_WAIT_SECONDS));
        plan.absorb(Owner::Container, staged);
        target.record_step(
            reader,
            release,
            &donor.name,
            StackReleaseStepAction::Parking,
        )?;
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn restore(
    target: ReleaseTarget<'_>,
    plan: &mut Plan,
    reader: &impl Reader,
    release: &mut StackRelease,
    progress: &mut StackReleaseProgress,
    work: &StackReleaseWork,
    receiver: &str,
) -> Decision<()> {
    let reason = progress.recovering.ok_or(StoreError::Corrupt)?;
    let transfer = work.transfers.iter().find(|transfer| {
        transfer.receiver == receiver && progress.parked.contains_key(&transfer.donor.service)
    });
    let outcome = match transfer {
        Some(transfer) => {
            let donor = &transfer.donor;
            let object = service(target.project, donor.service);
            let version = history::release_version(reader, object, donor.revision)?;
            let previous = progress.donor_wait.clone();
            let attempt = if let Some(wait) = &mut progress.donor_wait {
                target.install(
                    plan,
                    reader,
                    false,
                    &version,
                    wait,
                    release.created_by.as_ref(),
                )
            } else {
                let row = permanent::row(reader, object)?;
                if Some(service_state(&row)?) != progress.parked.get(&donor.service).copied() {
                    Err(ErrorCode::PermanentManagementConflict.into())
                } else {
                    target
                        .install_settings(
                            reader,
                            object,
                            false,
                            &version,
                            release.created_by.as_ref(),
                        )
                        .and_then(|(staged, installed)| {
                            let generation = release_generation(&staged)?;
                            plan.absorb(Owner::Container, staged);
                            progress.donor_wait = Some(StackReleaseWait {
                                service: donor.service,
                                generation,
                                installed,
                                ..StackReleaseWait::default()
                            });
                            Ok(false)
                        })
                }
            };
            let attempt = check_recovery_progress(
                target.at,
                attempt,
                previous.as_ref(),
                progress.donor_wait.as_ref(),
                &mut progress.progress_at,
                &mut progress.room_since,
            );
            let ready = progress.donor_wait.as_ref().map_or(0, |wait| wait.ready);
            let deadline = if progress.room_since.is_some() {
                progress.deadline = None;
                Timestamp::MAX
            } else {
                target.deadline(
                    reader,
                    progress.donor_wait.as_ref(),
                    &mut progress.deadline,
                    ready > previous.as_ref().map_or(0, |wait| wait.ready),
                )?
            };
            match attempt {
                Ok(true) => {
                    target.record_step(
                        reader,
                        release,
                        &donor.name,
                        StackReleaseStepAction::Restored,
                    )?;
                    progress.parked.remove(&donor.service);
                    progress.donor_wait = None;
                    progress.deadline = None;
                    progress.progress_at = None;
                    return Ok(());
                }
                Ok(false) | Err(Failure::Rejected(ErrorCode::PermanentBusy))
                    if target.at < deadline =>
                {
                    return Ok(());
                }
                Ok(false) => Some(ErrorCode::ReleaseServiceUnready),
                Err(Failure::Rejected(code)) => Some(code),
                Err(error) => return Err(error),
            }
        }
        None => None,
    };
    mark_recovery_wait(release, receiver, outcome);
    target.record_step(reader, release, receiver, StackReleaseStepAction::Stopped)?;
    release.result = StackReleaseResult::Stopped {
        service: receiver.to_owned(),
        reason,
        recovery_error: outcome,
    };
    Ok(())
}
