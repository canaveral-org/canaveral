//! Control decides which service, grant and copy to advance. The worker
//! can only acknowledge that same outstanding operation on a fresh scan.
use super::{unavailable, Member, Reply, VolumeAuthority, WriterJob};
use crate::storage_host::ServiceVolumeStep;
use canaveral_domain::{
    volume_engine_id, volume_object, Applied, ErrorCode, Mutation, Object, PermanentWork,
    PlacementTime, QueryKind, RemoteVolumeWork, Store, Version, View, Volume, VolumeCopy,
    VolumeDispatch, VolumeEvent, VolumeExposure, VolumeOperation, VolumePlacement, VolumeState,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const DENIED: ErrorCode = ErrorCode::VolumeReportAuthority;
const HELD: ErrorCode = ErrorCode::VolumeNotReady;
const ATTACH: VolumeOperation = VolumeOperation::Attach {
    exposure: VolumeExposure::Path,
};

/// A receipt identifies an operation. Control supplies the report sequence,
/// consumer and event. A detach must echo the committed stop proof.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriterReceipt {
    volume: Uuid,
    copy: Uuid,
    permit: Version,
    epoch: Version,
    generation: Version,
    operation: Version,
    proof: Option<Uuid>,
    /// The volume could not grow yet: the disk under it is full. An earlier
    /// control refuses a receipt that says so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_room: bool,
}

impl WriterReceipt {
    fn for_dispatch(
        object: Object,
        copy: &VolumeCopy,
        dispatch: VolumeDispatch,
    ) -> Result<Self, ErrorCode> {
        let work = dispatch.consumer.ok_or(DENIED)?;
        if dispatch.epoch != copy.epoch
            || dispatch.engine_generation != copy.engine_generation
            || copy.dispatch != Some(dispatch)
            || copy.attachment.is_none_or(|a| a.work != work)
            || !matches!(
                (dispatch.operation, dispatch.proof_id),
                (ATTACH | VolumeOperation::Grow, None) | (VolumeOperation::Detach, Some(_))
            )
        {
            return Err(DENIED);
        }
        Ok(Self {
            volume: volume_engine_id(object),
            copy: copy.id,
            permit: work.permit.id,
            epoch: dispatch.epoch,
            generation: dispatch.generation,
            operation: dispatch.operation_id,
            proof: dispatch.proof_id,
            no_room: false,
        })
    }

    fn answers(&self, step: &RemoteVolumeWork) -> bool {
        let (RemoteVolumeWork::Grant { work }
        | RemoteVolumeWork::Prepare { work, .. }
        | RemoteVolumeWork::Grow { work, .. }
        | RemoteVolumeWork::Release { work, .. }) = step;
        work.permit.id == self.permit
    }

    #[cfg(target_os = "linux")]
    pub(super) fn no_room(&self) -> bool {
        self.no_room
    }

    #[cfg(target_os = "linux")]
    pub(in crate::storage_host) fn without_room(self) -> Self {
        Self {
            no_room: true,
            ..self
        }
    }
}

impl WriterJob {
    pub fn receipt(&self) -> Result<WriterReceipt, ErrorCode> {
        WriterReceipt::for_dispatch(self.object, &self.copy, self.copy.dispatch.ok_or(DENIED)?)
    }
}

impl Member<'_> {
    pub(super) async fn local_copy(
        &self,
        store: &impl Store,
        object: Object,
    ) -> Result<(canaveral_domain::Volume, VolumeCopy), ErrorCode> {
        if object.collection.project().map(|p| p.organisation_id) != Some(self.organisation_id) {
            return Err(DENIED);
        }
        let owner = VolumeAuthority { node: self.host };
        let View::VolumeCopy {
            volume,
            copy: Some(copy),
        } = owner
            .read(store, QueryKind::VolumeCopy { object })
            .await
            .map_err(unavailable)??
        else {
            return Err(HELD);
        };
        if copy.stale
            || copy.node != self.host
            || volume.spec.placement
                != (VolumePlacement::Local {
                    node_id: self.host.node_id,
                })
        {
            return Err(HELD);
        }
        Ok((*volume, *copy))
    }

    async fn grant_local(&self, store: &impl Store, work: PermanentWork) -> Result<(), ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let query = QueryKind::PermanentExecution {
            object: work.object,
            replica: work.replica,
        };
        let View::PermanentExecution(view) =
            owner.read(store, query).await.map_err(unavailable)??
        else {
            return Err(HELD);
        };
        if view.permit != Some(work.permit) || !view.runnable {
            return Err(HELD);
        }
        // A grant covers the whole replica. Never take a partial set or
        // strand a scheduled or replicated volume on this local-only path.
        for id in view.resource.spec.volume_ids() {
            self.local_copy(store, volume_object(view.resource.project, id))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn writer(
        &self,
        store: &impl Store,
        after: Option<Uuid>,
        receipt: Option<&WriterReceipt>,
        now: impl Fn() -> Result<PlacementTime, ErrorCode>,
        notify: impl Fn(),
    ) -> Result<Reply, ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let mut from = after;
        let (step, next_after) = loop {
            let query = QueryKind::RemoteVolumeWork {
                after: from,
                enrolment_key: self.enrolment_key.into(),
                controller: self.controller,
                time: now()?,
            };
            let View::RemoteVolumeWork { step, next_after } =
                owner.read(store, query).await.map_err(unavailable)??
            else {
                return Err(HELD);
            };
            // An earlier run can have got a step since the host asked for
            // this one. That one waits for its own turn.
            let other = match (&step, receipt) {
                (Some(step), Some(receipt)) => !receipt.answers(step.as_ref()),
                (None, Some(_)) => true,
                _ => false,
            };
            if !other || next_after.is_none() {
                break (step, next_after);
            }
            from = next_after;
        };
        let Some(step) = step else {
            return if receipt.is_some() {
                Err(DENIED)
            } else {
                Ok(Reply::Writer {
                    next_after,
                    job: None,
                })
            };
        };
        let outcome = self
            .advance_writer(store, *step, receipt, now, notify)
            .await;
        writer_page(next_after, receipt.is_some(), outcome)
    }

    async fn advance_writer(
        &self,
        store: &impl Store,
        step: RemoteVolumeWork,
        receipt: Option<&WriterReceipt>,
        now: impl Fn() -> Result<PlacementTime, ErrorCode>,
        notify: impl Fn(),
    ) -> Result<Option<Box<WriterJob>>, ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let (work, copies, operation) = match step {
            RemoteVolumeWork::Grant { work } => (work, None, ATTACH),
            RemoteVolumeWork::Prepare { work, copies } => (work, Some(copies), ATTACH),
            RemoteVolumeWork::Grow { work, copies } => (work, Some(copies), VolumeOperation::Grow),
            RemoteVolumeWork::Release { work, copies } => {
                (work, Some(copies), VolumeOperation::Detach)
            }
        };
        let releasing = operation == VolumeOperation::Detach;
        if work.node() != self.host
            || work.object.collection.project().map(|p| p.organisation_id)
                != Some(self.organisation_id)
        {
            return Err(DENIED);
        }
        let Some(copies) = copies else {
            if receipt.is_some() {
                return Err(DENIED);
            }
            self.grant_local(store, work).await?;
            self.admitted(store, now()?, None).await?;
            match owner
                .propose(
                    store,
                    Mutation::GrantVolumeAttachments { work },
                    None,
                    Uuid::new_v4(),
                )
                .await
                .map_err(unavailable)?
            {
                Applied::Empty => notify(),
                Applied::Rejected(code) => return Err(code),
                _ => return Err(HELD),
            }
            return Ok(None);
        };

        // Advance at most one copy of this committed set. Re-read it
        // even on acknowledgement. Nothing here accepts a worker path.
        for expected in copies {
            let object = expected.object;
            let (volume, copy) = self.local_copy(store, object).await?;
            copy.attachment.filter(|a| a.work == work).ok_or(HELD)?;
            if (copy.id, volume.generation, copy.epoch)
                != (expected.copy_id, expected.generation, expected.epoch)
            {
                return Err(HELD);
            }
            if done(operation, &volume, &copy)? {
                continue;
            }
            self.admitted(store, now()?, None).await?;
            if let Some(dispatch) = copy.dispatch {
                if dispatch.consumer != Some(work) {
                    return Err(DENIED);
                }
                let event = if let Some(receipt) = receipt {
                    let done = WriterReceipt {
                        no_room: false,
                        ..*receipt
                    };
                    if dispatch.operation != operation
                        || WriterReceipt::for_dispatch(object, &copy, dispatch)? != done
                        || (receipt.no_room && operation != VolumeOperation::Grow)
                    {
                        return Err(DENIED);
                    }
                    if receipt.no_room && copy.no_room {
                        return Ok(None);
                    }
                    Some(match operation {
                        VolumeOperation::Detach => VolumeEvent::Detached {
                            proof_id: dispatch.proof_id,
                        },
                        VolumeOperation::Grow if receipt.no_room => VolumeEvent::NoRoom,
                        VolumeOperation::Grow => VolumeEvent::Grown {
                            size_bytes: dispatch.size_bytes.ok_or(DENIED)?,
                        },
                        _ => VolumeEvent::Attached,
                    })
                } else if releasing && dispatch.operation == ATTACH {
                    // A stopped permit can still have an unanswered attach.
                    // Close it as uncertain. Never infer a successful unmount.
                    Some(VolumeEvent::DetachUnknown)
                } else {
                    None
                };
                if let Some(event) = event {
                    match owner
                        .report_service_volume::<()>(store, object, &copy, dispatch, event)
                        .await
                        .map_err(unavailable)?
                    {
                        ServiceVolumeStep::Pending => notify(),
                        ServiceVolumeStep::Rejected(code) => return Err(code),
                        _ => return Err(HELD),
                    }
                    return Ok(None);
                }
            }
            if receipt.is_some() {
                return Err(DENIED);
            }
            match owner
                .begin_writer(store, work, object, volume.generation, &copy, operation)
                .await
                .map_err(unavailable)?
            {
                ServiceVolumeStep::Released => {
                    notify();
                    return Ok(None);
                }
                ServiceVolumeStep::Ready(job) => {
                    self.admitted(store, now()?, None).await?;
                    return Ok(Some(Box::new(job)));
                }
                ServiceVolumeStep::Rejected(code) => return Err(code),
                _ => return Err(HELD),
            }
        }
        if receipt.is_some() {
            Err(DENIED)
        } else {
            Ok(None)
        }
    }
}

/// Whether this copy needs nothing more, so that the next one has its turn.
fn done(operation: VolumeOperation, volume: &Volume, copy: &VolumeCopy) -> Result<bool, ErrorCode> {
    if operation == VolumeOperation::Detach {
        return Ok(false);
    }
    let attachment = copy.attachment.ok_or(HELD)?;
    if attachment.held || volume.state != VolumeState::Desired {
        return Err(HELD);
    }
    let current = copy.observed_bytes == Some(volume.spec.size_bytes);
    if operation == VolumeOperation::Grow {
        return if attachment.attached {
            Ok(current)
        } else {
            Err(HELD)
        };
    }
    // It can have been asked to grow since it was attached. That happens once
    // the whole set is, so it must not hold up the others.
    if attachment.attached && copy.dispatch.is_none() {
        return Ok(true);
    }
    // Without room to grow, it starts at the size it has.
    if current || copy.no_room {
        Ok(false)
    } else {
        Err(HELD)
    }
}

// The run index can contain a held or non-local volume ahead of another
// service's detach. Advance only a read cursor past that run. Never turn
// a rejected receipt, lost authority or a store error into an acknowledgement.
fn writer_page(
    next_after: Option<Uuid>,
    reporting: bool,
    outcome: Result<Option<Box<WriterJob>>, ErrorCode>,
) -> Result<Reply, ErrorCode> {
    match (reporting, outcome) {
        (false, Err(HELD | ErrorCode::VolumeWriterBusy)) => Ok(Reply::Writer {
            next_after,
            job: None,
        }),
        (_, Err(code)) => Err(code),
        (false, Ok(job)) => Ok(Reply::Writer { next_after, job }),
        (true, Ok(None)) => Ok(Reply::Reported),
        (true, Ok(Some(_))) => Err(DENIED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{
        Batch, Collection, Command, Cursor, NodeActor, Outcome, PermanentKind, PermanentProtection,
        ProjectScope, Query, ReadResult, ReportPermit, Scope, ServiceVolumeCopy, StorageResult,
        Versioned,
    };
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn a_volume_that_grows_while_its_service_starts_lets_the_others_attach() {
        let waiting = |operation, desired: u64, attached: bool, no_room: bool| {
            let id = Uuid::from_u128(1);
            let node = json!({ "nodeId": id, "incarnation": 1 });
            let project = json!({ "organisationId": id, "projectId": id });
            let volume = serde_json::from_value(json!({
                "id": id, "project": project, "generation": 1, "version": 1, "state": "desired",
                "spec": { "sizeBytes": desired, "placement": { "kind": "scheduled" } },
                "observed": null, "conditions": [],
            }))
            .unwrap();
            let copy: VolumeCopy = serde_json::from_value(json!({
                "id": id, "node": node, "reservedBytes": desired, "engineGeneration": 1,
                "engineConsumer": id, "provisionStarted": true, "provisioned": true,
                "ownershipUncertain": false, "refusal": null, "stale": false,
                "answeredEpoch": 1, "observedBytes": 4096, "observedSequence": 1, "epoch": 2,
                "attachment": {
                    "work": {
                        "object": { "id": id, "collection": { "kind": "permanent",
                            "project": project, "resourceKind": "service" } },
                        "replica": 0,
                        "permit": { "id": 8, "node": node, "generation": 1,
                                    "reservationRevision": 2, "protection": "local" },
                    },
                    "attached": attached, "firstDispatch": 1, "refusedWithoutHolder": false,
                    "exposure": null, "held": false,
                },
                "dispatch": null,
                "noRoom": no_room,
            }))
            .unwrap();
            done(operation, &volume, &copy)
        };
        let turn = |operation, desired, attached| waiting(operation, desired, attached, false);
        assert_eq!(turn(ATTACH, 4096, false), Ok(false));
        assert_eq!(turn(ATTACH, 4096, true), Ok(true));
        assert_eq!(turn(ATTACH, 8192, true), Ok(true));
        // It first grows without a writer, unless its node has no room.
        assert_eq!(turn(ATTACH, 8192, false), Err(HELD));
        assert_eq!(waiting(ATTACH, 8192, false, true), Ok(false));
        assert_eq!(turn(VolumeOperation::Grow, 8192, true), Ok(false));
        assert_eq!(turn(VolumeOperation::Grow, 4096, true), Ok(true));
        assert_eq!(turn(VolumeOperation::Grow, 8192, false), Err(HELD));
    }

    /// The host asked for the step of the second run. Before its receipt
    /// arrives, the first run gets a step too.
    struct TwoRuns {
        steps: [RemoteVolumeWork; 2],
        cursors: [Uuid; 2],
        read: Mutex<Vec<QueryKind>>,
    }

    impl Store for TwoRuns {
        async fn propose(&self, _: Command) -> StorageResult<Outcome> {
            panic!("the receipt changes nothing yet")
        }
        async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
            self.read.lock().unwrap().push(query.kind.clone());
            let QueryKind::RemoteVolumeWork { after, .. } = query.kind else {
                return Ok(Err(HELD));
            };
            let next = after.map_or(Some(0), |after| {
                let at = self.cursors.iter().position(|cursor| *cursor == after);
                at.map(|at| at + 1).filter(|at| *at < self.steps.len())
            });
            Ok(Ok(Versioned {
                cursor: Cursor::default(),
                value: View::RemoteVolumeWork {
                    step: next.map(|at| Box::new(self.steps[at].clone())),
                    next_after: next.map(|at| self.cursors[at]),
                },
            }))
        }
        async fn changes(&self, _: Scope, _: Cursor) -> ReadResult<Batch> {
            panic!("a receipt follows no changes")
        }
    }

    #[tokio::test]
    async fn a_receipt_finds_its_run_behind_one_that_got_a_step_meanwhile() {
        let host = NodeActor {
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(3),
            project_id: Uuid::from_u128(4),
        };
        let release = |permit: Version| RemoteVolumeWork::Release {
            work: PermanentWork {
                object: Object {
                    collection: Collection::Permanent {
                        project,
                        resource_kind: PermanentKind::Service,
                    },
                    id: Uuid::from_u128(5),
                },
                replica: permit as u16,
                permit: ReportPermit {
                    id: permit,
                    reservation_revision: Some(1),
                    protection: PermanentProtection::Local,
                    node: host,
                    generation: 1,
                },
            },
            copies: vec![ServiceVolumeCopy {
                object: volume_object(project, Uuid::from_u128(permit.into())),
                copy_id: Uuid::from_u128(7),
                generation: 1,
                epoch: 1,
            }],
        };
        let store = TwoRuns {
            steps: [release(1), release(2)],
            cursors: [Uuid::from_u128(11), Uuid::from_u128(12)],
            read: Mutex::default(),
        };
        let member = Member {
            controller: host,
            host,
            enrolment_key: "key",
            organisation_id: project.organisation_id,
        };
        let time = || {
            Ok(PlacementTime {
                boot: Uuid::from_u128(1),
                elapsed_nanos: 1,
            })
        };
        let report = async |permit| {
            let receipt = WriterReceipt {
                volume: Uuid::nil(),
                copy: Uuid::from_u128(7),
                permit,
                epoch: 1,
                generation: 1,
                operation: 1,
                proof: None,
                no_room: false,
            };
            let reply = member.writer(&store, None, Some(&receipt), time, || {});
            let error = reply.await.unwrap_err();
            let read = std::mem::take(&mut *store.read.lock().unwrap());
            let copies = read.into_iter().filter_map(|kind| {
                let QueryKind::VolumeCopy { object } = kind else {
                    return None;
                };
                Some(object.id)
            });
            (error, copies.collect::<Vec<_>>())
        };
        // Each receipt reaches the volume of its own run, and only that one.
        for permit in [1, 2] {
            let volume = Uuid::from_u128(permit.into());
            assert_eq!(report(permit).await, (HELD, vec![volume]));
        }
        assert_eq!(report(3).await, (DENIED, vec![]));
    }

    #[test]
    fn held_writer_advances_only_the_read_cursor() {
        let next = Some(Uuid::new_v4());
        for code in [HELD, ErrorCode::VolumeWriterBusy] {
            assert!(matches!(
                writer_page(next, false, Err(code)),
                Ok(Reply::Writer { next_after, job: None }) if next_after == next
            ));
            assert!(matches!(writer_page(next, true, Err(code)), Err(err) if err == code));
        }
        for code in [DENIED, ErrorCode::Unavailable] {
            assert!(matches!(writer_page(next, false, Err(code)), Err(err) if err == code));
        }
    }
}
