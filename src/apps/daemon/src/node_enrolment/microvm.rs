//! MicroVMs between a worker and control. The worker's microVM process opens
//! every connection: it says what it can start now and what became of its
//! leases, and control answers with every lease the node still holds.

use super::{
    microvm_agents::{AgentRequest, MicroVms},
    *,
};
use canaveral_domain::{
    EphemeralImage, EphemeralKind, EphemeralOffer, EphemeralRequest, Resources, WorkloadKind,
};
use std::{collections::BTreeSet, path::PathBuf};

/// Bounds that keep a poll within one request frame.
pub(super) const MAX_IMAGES: usize = 32;
pub(super) const MAX_IMAGE_NAME: usize = 128;
pub(super) const MAX_REPORTS: usize = 16;
pub(super) const REPLY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Poll {
    /// Absent while the node cannot start a microVM. Without images it can
    /// start only what it paused before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) capacity: Option<Capacity>,
    pub(super) reports: Vec<Report>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Capacity {
    pub(super) vcpus: u16,
    pub(super) memory_mib: u64,
    pub(super) images: BTreeSet<EphemeralImage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Report {
    pub(super) project: ProjectScope,
    pub(super) request_id: Uuid,
    pub(super) generation: u64,
    pub(super) lease_id: Uuid,
    pub(super) outcome: LeaseOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) startup_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) admitted_at: Option<canaveral_domain::Timestamp>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LeaseOutcome {
    /// The guest's agent answered.
    Ready,
    /// The microVM ended early or never started, and nothing of it is left.
    Failed,
    /// The lease had ended, and nothing of the microVM is left.
    Removed,
    /// The microVM is stopped, and its disk is kept.
    Paused,
    /// The microVM is stopped, and the node does not find its disk now.
    PausedWithoutFiles,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Leases {
    /// The committed clock, read after the leases.
    pub(super) at: canaveral_domain::Timestamp,
    pub(super) leases: Vec<EphemeralRequest>,
    /// Connections to agents that the node must open now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) agents: Vec<AgentRequest>,
}

impl Report {
    fn mutation(self) -> Mutation {
        let Self {
            project,
            request_id,
            generation,
            lease_id,
            outcome,
            startup_millis,
            admitted_at,
        } = self;
        match outcome {
            LeaseOutcome::Ready => Mutation::ReadyEphemeral {
                project,
                request_id,
                generation,
                lease_id,
                startup_millis,
                admitted_at,
            },
            LeaseOutcome::Failed => Mutation::FailEphemeral {
                project,
                request_id,
                generation,
                lease_id,
            },
            LeaseOutcome::Removed => Mutation::DestroyEphemeral {
                project,
                request_id,
                generation,
                lease_id,
            },
            LeaseOutcome::Paused | LeaseOutcome::PausedWithoutFiles => Mutation::PausedEphemeral {
                project,
                request_id,
                generation,
                lease_id,
                files_missing: outcome == LeaseOutcome::PausedWithoutFiles,
            },
        }
    }
}

/// Answer one poll of an authenticated node.
pub(super) async fn answer(
    store: &canaveral_store::SqliteStore,
    signal: Option<&canaverald::ChangeSignal>,
    microvms: &MicroVms,
    controller: NodeActor,
    node: NodeActor,
    poll: Poll,
) -> Result<Leases, Failure> {
    let valid = poll.capacity.as_ref().is_none_or(|capacity| {
        capacity.images.len() <= MAX_IMAGES
            && capacity
                .images
                .iter()
                .all(|image| image.project.is_some() && image.name.len() <= MAX_IMAGE_NAME)
    });
    if !valid {
        return Err(Failure::Api(ErrorCode::InvalidRequest));
    }
    microvms.offers.polled(node);
    commit(store, signal, node, poll.reports).await?;
    match poll.capacity {
        Some(capacity) => microvms.offers.record(EphemeralOffer {
            node,
            kind: EphemeralKind::LinuxSandbox,
            workload_kind: WorkloadKind::General,
            access: BTreeSet::new(),
            largest: Resources {
                cpu_millicores: u64::from(capacity.vcpus) * 1000,
                memory_bytes: capacity.memory_mib.saturating_mul(1 << 20),
                // The node's disk budget bounds this.
                disk_bytes: u64::MAX,
                gpu_memory_bytes: 0,
            },
            images: capacity.images,
        }),
        None => microvms.offers.withdraw(node.node_id),
    }
    let leases = held(store, controller, node).await?;
    Ok(Leases {
        agents: microvms.polled(node),
        ..leases
    })
}

/// Commit what a node reports about its own leases.
pub(super) async fn commit(
    store: &canaveral_store::SqliteStore,
    signal: Option<&canaverald::ChangeSignal>,
    node: NodeActor,
    reports: Vec<Report>,
) -> Result<(), Failure> {
    if reports.len() > MAX_REPORTS {
        return Err(Failure::Api(ErrorCode::InvalidRequest));
    }
    for report in reports {
        let id = Uuid::new_v4();
        let operation = Operation {
            id,
            fingerprint: Fingerprint::of(id.as_bytes()),
        };
        let actor = Actor::Node(node);
        match control::propose(store, signal, actor, report.mutation(), Some(operation)).await {
            // The request moved on. The leases below say how.
            Ok(_) | Err(Failure::Api(ErrorCode::EphemeralTransition | ErrorCode::NotFound)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Every lease that the node still holds.
pub(super) async fn held(
    store: &canaveral_store::SqliteStore,
    controller: NodeActor,
    node: NodeActor,
) -> Result<Leases, Failure> {
    let reply = store
        .read(Query {
            actor: Actor::Node(controller),
            at: 0,
            kind: QueryKind::NodeEphemerals { node },
        })
        .await
        .map_err(|_| Failure::Api(ErrorCode::Unavailable))?
        .map_err(Failure::Api)?;
    let View::NodeEphemerals(leases) = reply.value else {
        return Err(crypto_error());
    };
    Ok(Leases {
        at: placement::committed_clock(store).await?,
        leases,
        agents: vec![],
    })
}

/// Ask control for the leases of the node that `member` is, over that node's
/// own certificate.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(super) async fn exchange(
    member: Result<(MemberState, SubjectId), Failure>,
    request: Request,
) -> Result<Leases, Failure> {
    let (state, subject) = member?;
    let mut stream = member::connect_as(&state, subject).await?;
    write_frame(&mut stream, &request, REQUEST_LIMIT).await?;
    match read_frame(&mut stream, REPLY_BYTES).await? {
        Reply::MicroVmV1 { leases } | Reply::SimulatorsV1 { leases } => Ok(leases),
        Reply::Rejected { code } => Err(Failure::Api(code)),
        _ => Err(crypto_error()),
    }
}

/// When a worker offers its measured start times again after a failed poll. An
/// older control and a short network failure look the same, so the wait starts
/// at a second and doubles up to a minute.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(super) struct StartupRetry(Option<(tokio::time::Instant, Duration)>);

#[cfg(any(target_os = "linux", test))]
impl StartupRetry {
    fn due(&self) -> bool {
        self.0
            .is_none_or(|(at, _)| tokio::time::Instant::now() >= at)
    }

    fn later(&mut self) {
        let wait = self.0.map_or(Duration::from_secs(1), |(_, last)| {
            (last * 2).min(Duration::from_secs(60))
        });
        self.0 = Some((tokio::time::Instant::now() + wait, wait));
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) async fn poll_with_startup(
    poll: Poll,
    measurements: &[Report],
    retry: &mut StartupRetry,
    mut send: impl AsyncFnMut(Poll) -> Result<Leases, Failure>,
) -> Result<(Leases, bool), Failure> {
    let has_measurements = !measurements.is_empty()
        || poll
            .reports
            .iter()
            .any(|report| report.startup_millis.is_some());
    if !has_measurements {
        return send(poll).await.map(|answer| (answer, true));
    }

    let try_measurements = retry.due();
    if try_measurements {
        let mut measured = poll.clone();
        measured.reports.extend_from_slice(measurements);
        if let Ok(answer) = send(measured).await {
            *retry = StartupRetry::default();
            return Ok((answer, true));
        }
    }

    // Earlier control rejects reports with fields it cannot read.
    let mut plain = poll;
    for report in &mut plain.reports {
        report.startup_millis = None;
        report.admitted_at = None;
    }
    let answer = send(plain).await?;
    if try_measurements {
        retry.later();
    }
    Ok((answer, false))
}

/// Runs microVMs on this enrolled Linux worker.
#[derive(clap::Args)]
pub(crate) struct Host {
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    pub(super) state_dir: PathBuf,
    /// The node's microVM settings and images. Without the file the node
    /// offers no image.
    #[arg(long, default_value = "/etc/canaveral/microvm.json")]
    pub(super) config: PathBuf,
}

#[cfg(not(target_os = "linux"))]
impl Host {
    pub(crate) async fn run(self) -> Result<(), Failure> {
        Err(local("microvm_host_requires_linux"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_ready_poll_retries_without_its_measurement_then_offers_it_again() {
        use tokio::time::advance;

        let report = Report {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from_u128(2),
            },
            request_id: Uuid::from_u128(3),
            generation: 1,
            lease_id: Uuid::from_u128(4),
            outcome: LeaseOutcome::Ready,
            startup_millis: Some(412),
            admitted_at: Some(10),
        };
        let pending = Report {
            request_id: Uuid::from_u128(5),
            lease_id: Uuid::from_u128(6),
            ..report
        };
        let plain = Report {
            startup_millis: None,
            admitted_at: None,
            ..report
        };
        let poll = Poll {
            capacity: None,
            reports: vec![report],
        };
        let reply = || Leases {
            at: 11,
            leases: vec![],
            agents: vec![],
        };
        let mut retry = StartupRetry::default();
        let mut sent = Vec::new();

        let failed = poll_with_startup(poll.clone(), &[pending], &mut retry, async |poll| {
            sent.push(poll.reports);
            Err(Failure::Network)
        })
        .await;
        assert!(matches!(failed, Err(Failure::Network)));
        assert_eq!(sent, [vec![report, pending], vec![plain]]);
        assert!(retry.due());
        sent.clear();

        let (_, accepted) = poll_with_startup(poll.clone(), &[pending], &mut retry, async |poll| {
            sent.push(poll.reports);
            if sent.len() == 1 {
                Err(Failure::Api(ErrorCode::InvalidRequest))
            } else {
                Ok(reply())
            }
        })
        .await
        .unwrap();
        assert!(!accepted);
        assert_eq!(sent, [vec![report, pending], vec![plain]]);
        assert!(!retry.due());
        let old_wire = serde_json::to_value(plain).unwrap();
        assert!(old_wire.get("startupMillis").is_none());
        assert!(old_wire.get("admittedAt").is_none());
        sent.clear();

        advance(Duration::from_millis(999)).await;
        let ordinary = Poll {
            capacity: None,
            reports: vec![],
        };
        let (_, accepted) = poll_with_startup(
            ordinary.clone(),
            &[report, pending],
            &mut retry,
            async |poll| {
                sent.push(poll.reports);
                Ok(reply())
            },
        )
        .await
        .unwrap();
        assert!(!accepted);
        assert_eq!(sent, [vec![]]);
        sent.clear();

        advance(Duration::from_millis(1)).await;
        let (_, accepted) =
            poll_with_startup(ordinary, &[report, pending], &mut retry, async |poll| {
                sent.push(poll.reports);
                Ok(reply())
            })
            .await
            .unwrap();
        assert!(accepted);
        assert_eq!(sent, [vec![report, pending]]);
        assert!(retry.due());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_start_time_is_offered_less_and_less_often() {
        let mut retry = StartupRetry::default();
        for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
            retry.later();
            tokio::time::advance(Duration::from_secs(seconds) - Duration::from_millis(1)).await;
            assert!(!retry.due(), "before {seconds} s");
            tokio::time::advance(Duration::from_millis(1)).await;
            assert!(retry.due(), "after {seconds} s");
        }
    }
}
