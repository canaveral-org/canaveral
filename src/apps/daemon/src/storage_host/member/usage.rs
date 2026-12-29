//! The space in a mounted volume, as its worker sees it.
use super::{unavailable, Member, Reply, VolumeAuthority};
use canaveral_domain::{
    Applied, ErrorCode, Mutation, QueryKind, Store, Version, View, VolumeUsage,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// It names the attachment by the engine's own IDs. Control finds the project
/// and the volume in what this node may hold.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageReport {
    pub(crate) volume: Uuid,
    pub(crate) copy: Uuid,
    pub(crate) epoch: Version,
    pub(crate) usage: VolumeUsage,
}

impl Member<'_> {
    pub(super) async fn usage(
        &self,
        store: &impl Store,
        report: UsageReport,
        notify: impl Fn(),
    ) -> Result<Reply, ErrorCode> {
        const DENIED: ErrorCode = ErrorCode::VolumeReportAuthority;
        let owner = VolumeAuthority { node: self.host };
        // The scan answers with the first volume after a position.
        let after = report.volume.as_u128().checked_sub(1).map(Uuid::from_u128);
        let View::VolumeScan {
            object: Some(object),
            next_after,
        } = owner
            .read(store, QueryKind::VolumeScan { after })
            .await
            .map_err(unavailable)??
        else {
            return Err(DENIED);
        };
        if next_after != Some(report.volume) {
            return Err(DENIED);
        }
        self.local_copy(store, object).await?;
        let mutation = Mutation::ReportVolumeUsage {
            object,
            copy_id: report.copy,
            epoch: report.epoch,
            usage: report.usage,
        };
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
