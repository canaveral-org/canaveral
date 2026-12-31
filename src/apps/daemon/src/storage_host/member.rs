//! Local volume work for an enrolled worker. Only the existing placement
//! connection carries these messages. Node identity comes from its peer
//! certificate. Hosts cannot submit store commands or filesystem paths.
use super::{FLOOR_PAGE, StorageHostError, StorageStep, VolumeAuthority, VolumeCall, VolumeHold};
use canaveral_domain::{
    Applied, ErrorCode, LocalVolumeCursor, Mutation, NodeActor, Object, PlacementTime, QueryKind,
    Store, Version, View, VolumeEngineFloor, VolumeEvent, VolumeMoveJob, VolumeMoveReport,
    VolumePlacement, VolumeSnapshotReport, VolumeState,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[cfg(any(target_os = "linux", target_os = "macos"))]
// Only the worker on Linux makes snapshots. The others can fill a volume.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
mod copies;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod disk;
mod snapshots;
#[cfg(target_os = "linux")]
pub use super::local::service::{not_held, release_mount};
#[cfg(target_os = "linux")]
pub use super::service::enrolled::ServiceWriters;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use disk::MemberDisk;
#[cfg(target_os = "linux")]
pub use disk::{EXTRA_PAUSE, Haste};
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod moving;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use moving::{MoveNetwork, Moves};
mod usage;
mod writer;
pub use super::service::WriterJob;
pub use snapshots::{SnapshotTask, SnapshotWork};
pub use usage::UsageReport;
pub use writer::WriterReceipt;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Floors {
        after: Option<Uuid>,
    },
    Next {
        after: Option<Uuid>,
    },
    Writer {
        after: Option<Uuid>,
        receipt: Option<Box<WriterReceipt>>,
    },
    Report {
        after: Option<Uuid>,
        call: VolumeCall,
        event: VolumeEvent,
    },
    /// The next half of a move that this node may run now.
    Move {
        after: Option<Uuid>,
    },
    /// What came of the half that `after` leads to.
    MoveReport {
        after: Option<Uuid>,
        id: Uuid,
        report: VolumeMoveReport,
    },
    Snapshot {
        after: Option<Uuid>,
    },
    SnapshotReport {
        id: Uuid,
        report: VolumeSnapshotReport,
    },
    Usage {
        report: UsageReport,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Floors {
        revision: Version,
        items: Vec<VolumeEngineFloor>,
        next_after: Option<Uuid>,
    },
    Next {
        next_after: Option<Uuid>,
        work: Option<Box<Work>>,
    },
    Writer {
        next_after: Option<Uuid>,
        job: Option<Box<WriterJob>>,
    },
    Move {
        next_after: Option<Uuid>,
        job: Option<Box<VolumeMoveJob>>,
    },
    Snapshot {
        next_after: Option<Uuid>,
        work: Option<Box<SnapshotWork>>,
    },
    Reported,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    call: VolumeCall,
    floor: VolumeEngineFloor,
    /// The snapshot that a new volume is filled from before it is reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restore: Option<Uuid>,
}

/// Constructed by the placement handler after authenticating the peer.
pub struct Member<'a> {
    pub controller: NodeActor,
    pub host: NodeActor,
    pub enrolment_key: &'a str,
    pub organisation_id: Uuid,
}

fn can_serve_copy(
    host: NodeActor,
    node: NodeActor,
    stale: bool,
    placement: VolumePlacement,
) -> bool {
    !stale
        && node == host
        && match placement {
            VolumePlacement::Scheduled => true,
            VolumePlacement::Local { node_id } => node_id == host.node_id,
            VolumePlacement::Replicated { .. } => false,
        }
}

/// The reason a control voter held a volume step. This is diagnostic only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkHold {
    Unallocated,
    Elsewhere,
    Held(&'static str),
    Refused(ErrorCode),
    StoreUnavailable,
}

impl WorkHold {
    fn step(step: StorageStep) -> Option<Self> {
        match step {
            StorageStep::Unallocated => Some(Self::Unallocated),
            StorageStep::Elsewhere => Some(Self::Elsewhere),
            StorageStep::Held(hold) => Some(Self::Held(match hold {
                // A healthy writer owns its attached copy and services it.
                VolumeHold::Attachment => return None,
                VolumeHold::Refused(_) => "engine_refused",
                VolumeHold::Stale => "stale_copy",
                VolumeHold::Floor => "engine_floor",
                VolumeHold::Fault(_) => "engine_fault",
                VolumeHold::Restore => "snapshot_restore",
            })),
            StorageStep::Rejected(code) => Some(Self::Refused(code)),
            _ => None,
        }
    }
}

fn unavailable(_: StorageHostError) -> ErrorCode {
    ErrorCode::Unavailable
}

enum AllocationCandidate {
    Ready(Object),
    Conflicted(Object),
}

impl Member<'_> {
    async fn admitted(
        &self,
        store: &impl Store,
        time: PlacementTime,
        cursor: Option<LocalVolumeCursor>,
    ) -> Result<(Option<AllocationCandidate>, Option<LocalVolumeCursor>), ErrorCode> {
        let control = VolumeAuthority {
            node: self.controller,
        };
        let query = QueryKind::EnrolledVolumeCandidate {
            host: self.host,
            enrolment_key: self.enrolment_key.into(),
            organisation_id: self.organisation_id,
            time,
            cursor,
        };
        match control.read(store, query).await.map_err(unavailable)?? {
            View::LocalVolumeCandidate { object, next } => {
                Ok((object.map(AllocationCandidate::Ready), next))
            }
            View::LocalVolumeConflict { object, next } => {
                Ok((Some(AllocationCandidate::Conflicted(object)), next))
            }
            _ => Err(ErrorCode::Unavailable),
        }
    }

    /// The node names a move only by its place in the list and its ID. What
    /// it may say about that move is for the committed record to decide.
    async fn moving(
        &self,
        store: &impl Store,
        after: Option<Uuid>,
        report: Option<(Uuid, VolumeMoveReport)>,
        notify: impl Fn(),
    ) -> Result<Reply, ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let View::VolumeMoveWork { work, next_after } = owner
            .read(store, QueryKind::VolumeMoveWork { after })
            .await
            .map_err(unavailable)??
        else {
            return Err(ErrorCode::Unavailable);
        };
        let work = work.map(|work| *work).filter(|(object, _)| {
            object.collection.project().map(|p| p.organisation_id) == Some(self.organisation_id)
        });
        let Some((id, report)) = report else {
            return Ok(Reply::Move {
                next_after,
                job: work.map(|(_, job)| Box::new(job)),
            });
        };
        let (object, _) = work
            .filter(|(_, job)| job.id == id)
            .ok_or(ErrorCode::VolumeReportStale)?;
        let mutation = Mutation::ReportVolumeMove { object, id, report };
        if let Applied::Rejected(code) = owner
            .propose(store, mutation, None, Uuid::new_v4())
            .await
            .map_err(unavailable)?
        {
            Err(code)
        } else {
            notify();
            Ok(Reply::Reported)
        }
    }

    /// The caller retains the allocation cursor on control. The worker
    /// advances independently through its own opaque floor IDs.
    pub async fn serve(
        &self,
        store: &impl Store,
        request: Request,
        cursor: &mut Option<LocalVolumeCursor>,
        now: impl Fn() -> Result<PlacementTime, ErrorCode>,
        notify: impl Fn(),
        note: impl Fn(Object, &'static str, Option<WorkHold>),
    ) -> Result<Reply, ErrorCode> {
        let (pin, next) = self.admitted(store, now()?, *cursor).await?;
        let owner = VolumeAuthority { node: self.host };
        let after = match request {
            Request::Writer { after, receipt } => {
                return self
                    .writer(store, after, receipt.as_deref(), now, notify)
                    .await;
            }
            Request::Move { after } => return self.moving(store, after, None, notify).await,
            Request::MoveReport { after, id, report } => {
                return self.moving(store, after, Some((id, report)), notify).await;
            }
            Request::Snapshot { after } => return self.snapshot(store, after, notify).await,
            Request::SnapshotReport { id, report } => {
                return self.report_snapshot(store, id, report, notify).await;
            }
            // On the heap, so that it does not add to the stack of every request.
            Request::Usage { report } => {
                return Box::pin(self.usage(store, report, notify)).await;
            }
            Request::Floors { after } => {
                let query = QueryKind::VolumeEngineFloors {
                    after,
                    limit: FLOOR_PAGE,
                };
                let View::VolumeEngineFloors(page) =
                    owner.read(store, query).await.map_err(unavailable)??
                else {
                    return Err(ErrorCode::Unavailable);
                };
                return Ok(Reply::Floors {
                    revision: page.revision,
                    items: page.items,
                    next_after: page.next_after,
                });
            }
            Request::Next { after } => {
                // A worker asks for a step only after opening its own root
                // against one consistent revision of all its floors.
                match pin {
                    Some(AllocationCandidate::Ready(object)) => {
                        let control = VolumeAuthority {
                            node: self.controller,
                        };
                        match control.allocate(store, object, self.host).await {
                            Ok(StorageStep::Allocated { .. }) => {
                                note(object, "allocate", None);
                                notify();
                            }
                            Ok(step) => note(object, "allocate", WorkHold::step(step)),
                            Err(error) => {
                                note(object, "allocate", Some(WorkHold::StoreUnavailable));
                                return Err(unavailable(error));
                            }
                        }
                    }
                    Some(AllocationCandidate::Conflicted(object)) => {
                        note(
                            object,
                            "allocate",
                            Some(WorkHold::Held("conflicting_copy_hosts")),
                        );
                    }
                    None => {}
                }
                *cursor = next;
                after
            }
            Request::Report { after, .. } => after,
        };
        // Repeat the scan on report. Never accept a project, volume key,
        // mutation or caller-supplied sequence number from the worker.
        let View::VolumeScan { object, next_after } = owner
            .read(store, QueryKind::VolumeScan { after })
            .await
            .map_err(unavailable)??
        else {
            return Err(ErrorCode::Unavailable);
        };
        let skip = || match request {
            Request::Next { .. } => Ok(Reply::Next {
                next_after,
                work: None,
            }),
            _ => Err(ErrorCode::VolumeReportAuthority),
        };
        let Some(object) = object else { return skip() };
        if object.collection.project().map(|p| p.organisation_id) != Some(self.organisation_id) {
            return skip();
        }
        let candidate = match owner.detached(store, object).await.map_err(unavailable)? {
            Ok(candidate) => candidate,
            Err(step) => {
                note(object, "disk", WorkHold::step(step));
                return skip();
            }
        };
        if !can_serve_copy(
            self.host,
            candidate.copy.node,
            candidate.copy.stale,
            candidate.volume.spec.placement,
        ) {
            note(
                object,
                "disk",
                Some(WorkHold::Refused(ErrorCode::VolumeReportAuthority)),
            );
            return skip();
        }
        if Some(candidate.copy.volume) != next_after
            || candidate
                .copy
                .dispatch
                .is_some_and(|d| d.consumer.is_some())
        {
            return skip();
        }
        if matches!(request, Request::Report { .. }) && candidate.copy.dispatch.is_none() {
            return Err(ErrorCode::VolumeReportAuthority);
        }
        // The worker says so again on every try. Only the first is a change.
        if candidate.copy.no_room
            && matches!(
                request,
                Request::Report {
                    event: VolumeEvent::NoRoom,
                    ..
                }
            )
        {
            return Ok(Reply::Reported);
        }
        self.admitted(store, now()?, None).await?;
        // One that is being deleted is not worth the copy.
        let wanted = candidate.volume.state == VolumeState::Desired;
        let job = match owner
            .dispatch(store, candidate)
            .await
            .map_err(unavailable)?
        {
            Ok(job) => job,
            Err(step) => {
                note(object, "disk", WorkHold::step(step));
                return skip();
            }
        };
        note(object, "disk", None);
        if job.dispatch.consumer.is_some() || job.floor.attach_authorized {
            return Err(ErrorCode::VolumeReportAuthority);
        }
        match request {
            Request::Next { .. } => {
                self.admitted(store, now()?, None).await?;
                Ok(Reply::Next {
                    next_after,
                    work: Some(Box::new(Work {
                        restore: job.dispatch.restore.filter(|_| wanted),
                        call: job.call,
                        floor: job.floor,
                    })),
                })
            }
            Request::Report { call, event, .. } if job.call == call => {
                match owner.report(store, job, event).await.map_err(unavailable)? {
                    StorageStep::Reported { .. } => {
                        notify();
                        Ok(Reply::Reported)
                    }
                    StorageStep::Rejected(code) => Err(code),
                    _ => Err(ErrorCode::VolumeNotReady),
                }
            }
            _ => Err(ErrorCode::VolumeReportAuthority),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_healthy_attachment_has_no_disk_warning() {
        assert_eq!(
            WorkHold::step(StorageStep::Held(VolumeHold::Attachment)),
            None
        );
        assert!(WorkHold::step(StorageStep::Held(VolumeHold::Stale)).is_some());
    }

    #[test]
    fn only_the_current_committed_copy_host_can_serve_a_scheduled_volume() {
        let host = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 2,
        };
        let other = NodeActor {
            node_id: Uuid::from_u128(2),
            ..host
        };
        let earlier = NodeActor {
            incarnation: 1,
            ..host
        };
        assert!(can_serve_copy(
            host,
            host,
            false,
            VolumePlacement::Scheduled
        ));
        assert!(can_serve_copy(
            host,
            host,
            false,
            VolumePlacement::Local {
                node_id: host.node_id
            }
        ));
        assert!(!can_serve_copy(
            host,
            other,
            false,
            VolumePlacement::Scheduled
        ));
        assert!(!can_serve_copy(
            host,
            earlier,
            false,
            VolumePlacement::Scheduled
        ));
        assert!(!can_serve_copy(
            host,
            host,
            true,
            VolumePlacement::Scheduled
        ));
        assert!(!can_serve_copy(
            host,
            host,
            false,
            VolumePlacement::Local {
                node_id: other.node_id
            }
        ));
        assert!(!can_serve_copy(
            host,
            host,
            false,
            VolumePlacement::Replicated { copies: 2 }
        ));
    }
}
