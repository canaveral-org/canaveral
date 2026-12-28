//! The committed-state authority the order worker reads and writes through.

use super::AuthorityError;
use canaveral_domain::{
    Actor, Applied, Command, CommandV2, HostnameQuery, Mutation, NodeActor, Outcome, Query,
    QueryKind, Store, Timestamp, View, EARLIEST_CERTIFICATE_DATE,
};
use canaveral_store::{replication::LeaderCommandAuthority, SqliteStore};
use std::future::Future;

/// Reads and leader-fenced commits for the order worker.
///
/// The futures are `Send` because an authority request may hold one while it
/// authorises a finalisation.
pub(super) trait OrderControl: Sync {
    fn read(&self, kind: QueryKind) -> impl Future<Output = Result<View, AuthorityError>> + Send;
    fn clock(&self) -> impl Future<Output = Result<Timestamp, AuthorityError>> + Send;
    /// The committed time of day, for certificate dates only.
    fn today(&self) -> impl Future<Output = Result<Timestamp, AuthorityError>> + Send;
    fn check_leader(&self) -> impl Future<Output = Result<(), AuthorityError>> + Send;
    fn commit(
        &self,
        mutation: Mutation,
    ) -> impl Future<Output = Result<Applied, AuthorityError>> + Send;
    /// The node recorded as the verifier of a refreshed proof.
    fn verifier(&self) -> NodeActor;
}

/// The production control: the local store under one leader term.
pub(super) struct LeaderControl<'a> {
    pub(super) store: &'a SqliteStore,
    pub(super) leader: LeaderCommandAuthority,
}

impl OrderControl for LeaderControl<'_> {
    async fn read(&self, kind: QueryKind) -> Result<View, AuthorityError> {
        self.store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind,
            })
            .await
            .map_err(|_| AuthorityError::Unavailable)?
            .map(|reply| reply.value)
            .map_err(|_| AuthorityError::Unavailable)
    }

    async fn clock(&self) -> Result<Timestamp, AuthorityError> {
        if let View::Clock(clock) = self.read(QueryKind::Clock).await? {
            Ok(clock)
        } else {
            Err(AuthorityError::Unavailable)
        }
    }

    async fn today(&self) -> Result<Timestamp, AuthorityError> {
        let (clock, ahead) = certificate_clock(self).await?;
        Ok(clock.saturating_add_signed(ahead.unwrap_or(0)))
    }

    async fn check_leader(&self) -> Result<(), AuthorityError> {
        if self.store.leader_command_authority().await.ok() == Some(self.leader)
            && self
                .store
                .ephemeral_clock_available()
                .await
                .unwrap_or(false)
        {
            Ok(())
        } else {
            Err(AuthorityError::Unavailable)
        }
    }

    async fn commit(&self, mutation: Mutation) -> Result<Applied, AuthorityError> {
        let Outcome::V1(outcome) = self
            .store
            .propose_leader_command(self.leader, command(mutation))
            .await
            .map_err(|_| AuthorityError::Unavailable)?
            .outcome;
        if let Applied::Rejected(_) = outcome {
            return Err(AuthorityError::Unavailable);
        }
        Ok(outcome)
    }

    fn verifier(&self) -> NodeActor {
        NodeActor {
            node_id: self.leader.leader.node_id,
            incarnation: self.leader.leader.incarnation,
        }
    }
}

/// How far the committed time of day may be off before the leader corrects it.
const CLOCK_SLACK_SECONDS: u64 = 10;

/// Commit the leader's time of day once, and again when it moved against the
/// service clock: after a stop of control, or when the date was set. Returns
/// whether the date can be right.
pub(super) async fn keep_certificate_clock(
    control: &impl OrderControl,
    time_of_day: Timestamp,
) -> Result<bool, AuthorityError> {
    let possible = time_of_day >= EARLIEST_CERTIFICATE_DATE;
    let (clock, ahead) = certificate_clock(control).await?;
    let known = ahead.map(|ahead| clock.saturating_add_signed(ahead));
    if known.is_some_and(|known| known.abs_diff(time_of_day) <= CLOCK_SLACK_SECONDS) {
        return Ok(possible);
    }
    control
        .commit(Mutation::SetCertificateClock { time_of_day })
        .await?;
    if let Some(known) = known {
        tracing::info!(
            condition = "certificate_clock_corrected",
            seconds = i128::from(time_of_day) - i128::from(known),
            "the time of day moved against the service clock"
        );
    }
    Ok(possible)
}

async fn certificate_clock(
    control: &(impl OrderControl + ?Sized),
) -> Result<(Timestamp, Option<i64>), AuthorityError> {
    let query = QueryKind::Hostname(HostnameQuery::CertificateClock);
    match control.read(query).await? {
        View::CertificateClock { clock, ahead } => Ok((clock, ahead)),
        _ => Err(AuthorityError::Unavailable),
    }
}

pub(super) fn command(mutation: Mutation) -> Command {
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation,
    })
}
