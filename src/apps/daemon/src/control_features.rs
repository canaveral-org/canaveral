use canaveral_domain::Command;
use canaveral_store::{
    replication::{LeaderCommandAuthority, LeaderCommandReceipt},
    SqliteStore,
};

/// Each signing voter verifies applied authority before renewing a lease.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OrdinaryRenewal {
    #[default]
    Disabled,
    FixedEpoch,
    Automatic,
    LeaseAware,
}

impl OrdinaryRenewal {
    pub fn follows_roster(self) -> bool {
        matches!(self, Self::Automatic | Self::LeaseAware)
    }

    pub fn enabled(self) -> bool {
        self != Self::Disabled
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlFeatureRefusal {
    ControlStateUnavailable,
}

impl ControlFeatureRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::ControlStateUnavailable => "control_state_unavailable",
        }
    }
}

/// Permits one submission in the observed, committed configuration.
pub struct EphemeralClockPermit {
    revision: canaveral_store::replication::Revision,
}

impl EphemeralClockPermit {
    pub fn revision(&self) -> canaveral_store::replication::Revision {
        self.revision
    }

    pub async fn authority(
        &self,
        store: &SqliteStore,
    ) -> Result<LeaderCommandAuthority, ControlFeatureRefusal> {
        let authority = store
            .leader_command_authority()
            .await
            .map_err(|_| ControlFeatureRefusal::ControlStateUnavailable)?;
        if authority.membership != self.revision {
            return Err(ControlFeatureRefusal::ControlStateUnavailable);
        }
        Ok(authority)
    }

    /// Submit a command that is bound to the committed clock.
    /// The store revalidates the authority at the assigned log index.
    pub async fn propose(
        self,
        store: &SqliteStore,
        command: Command,
    ) -> Result<LeaderCommandReceipt, ControlFeatureRefusal> {
        let authority = self.authority(store).await?;
        store
            .propose_leader_command(authority, command)
            .await
            .map_err(|_| ControlFeatureRefusal::ControlStateUnavailable)
    }
}

pub async fn require_ephemeral_clock(
    store: &SqliteStore,
) -> Result<EphemeralClockPermit, ControlFeatureRefusal> {
    let snapshot = store
        .read_control_snapshot()
        .await
        .map_err(|_| ControlFeatureRefusal::ControlStateUnavailable)?
        .ok_or(ControlFeatureRefusal::ControlStateUnavailable)?;
    let view = store
        .view()
        .await
        .map_err(|_| ControlFeatureRefusal::ControlStateUnavailable)?;
    if view.effective.revision != Some(snapshot.membership)
        || view.committed.revision != view.effective.revision
    {
        return Err(ControlFeatureRefusal::ControlStateUnavailable);
    }
    Ok(EphemeralClockPermit {
        revision: snapshot.membership,
    })
}
