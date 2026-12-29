//! Control names the snapshot and the copy. The worker answers for the same
//! one, and control finds it again before it records that.
use super::{unavailable, Member, Reply, VolumeAuthority};
use canaveral_domain::{
    volume_snapshot_engine_id, Applied, ErrorCode, Mutation, Object, QueryKind, Store, View,
    VolumeEngineFloor, VolumeSnapshotJob, VolumeSnapshotReport, VolumeSnapshotTask,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const DENIED: ErrorCode = ErrorCode::VolumeReportAuthority;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotWork {
    /// The snapshot's name in the engine.
    pub(super) id: Uuid,
    pub(super) task: SnapshotTask,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SnapshotTask {
    Create { floor: VolumeEngineFloor },
    Remove,
}

/// The cursor right before `id`, so that the next page starts with it.
pub(super) fn before(id: Uuid) -> Option<Uuid> {
    id.as_u128().checked_sub(1).map(Uuid::from_u128)
}

impl Member<'_> {
    async fn next_snapshot(
        &self,
        store: &impl Store,
        after: Option<Uuid>,
    ) -> Result<(Option<VolumeSnapshotJob>, Option<Uuid>, Option<Object>), ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let query = QueryKind::VolumeSnapshotWork { after };
        let View::VolumeSnapshotWork {
            job,
            next_after,
            due,
        } = owner.read(store, query).await.map_err(unavailable)??
        else {
            return Err(ErrorCode::Unavailable);
        };
        let job = job.filter(|job| {
            job.object
                .collection
                .project()
                .map(|project| project.organisation_id)
                == Some(self.organisation_id)
                && Some(volume_snapshot_engine_id(job.object)) == next_after
        });
        Ok((job, next_after, due))
    }

    pub(super) async fn snapshot(
        &self,
        store: &impl Store,
        after: Option<Uuid>,
        notify: impl Fn(),
    ) -> Result<Reply, ErrorCode> {
        let (mut job, mut next_after, due) = self.next_snapshot(store, after).await?;
        if let Some(object) = due {
            let mutation = Mutation::RunVolumeSnapshotSchedule {
                object,
                snapshot_id: Uuid::new_v4(),
            };
            let owner = VolumeAuthority { node: self.host };
            // Something else can have changed the volume. The next request
            // looks again.
            if owner
                .propose(store, mutation, None, Uuid::new_v4())
                .await
                .map_err(unavailable)?
                == Applied::Empty
            {
                notify();
                (job, next_after, _) = self.next_snapshot(store, after).await?;
            }
        }
        let mut work = None;
        if let (Some(job), Some(id)) = (job, next_after) {
            let task = match job.task {
                VolumeSnapshotTask::Remove => Some(SnapshotTask::Remove),
                VolumeSnapshotTask::Create { volume, copy_id } => {
                    let owner = VolumeAuthority { node: self.host };
                    let query = QueryKind::VolumeCopy { object: volume };
                    let View::VolumeCopy { copy, .. } =
                        owner.read(store, query).await.map_err(unavailable)??
                    else {
                        return Err(ErrorCode::Unavailable);
                    };
                    // The engine has another name for a volume that moved.
                    match copy.filter(|copy| copy.id == copy_id) {
                        Some(copy) => {
                            let volume_id = copy.engine_volume(volume);
                            let query = QueryKind::VolumeEngineFloor { volume_id };
                            let View::VolumeEngineFloor(floor) =
                                owner.read(store, query).await.map_err(unavailable)??
                            else {
                                return Err(ErrorCode::Unavailable);
                            };
                            floor
                                .filter(|floor| floor.copy_id == copy_id && !floor.deleted)
                                .map(|floor| SnapshotTask::Create { floor })
                        }
                        None => None,
                    }
                }
            };
            work = task.map(|task| Box::new(SnapshotWork { id, task }));
        }
        Ok(Reply::Snapshot { next_after, work })
    }

    pub(super) async fn report_snapshot(
        &self,
        store: &impl Store,
        id: Uuid,
        report: VolumeSnapshotReport,
        notify: impl Fn(),
    ) -> Result<Reply, ErrorCode> {
        let (job, next_after, _) = self.next_snapshot(store, before(id)).await?;
        let job = job.filter(|_| next_after == Some(id)).ok_or(DENIED)?;
        let mutation = Mutation::ReportVolumeSnapshot {
            object: job.object,
            report,
        };
        let owner = VolumeAuthority { node: self.host };
        match owner
            .propose(store, mutation, None, Uuid::new_v4())
            .await
            .map_err(unavailable)?
        {
            Applied::Empty => {
                notify();
                Ok(Reply::Reported)
            }
            Applied::Rejected(code) => Err(code),
            _ => Err(ErrorCode::VolumeNotReady),
        }
    }
}
