use super::{
    super::renewal_tests::{admit_with_permit, place_host_vm_with_tenant},
    *,
};
use canaveral_supervisor::{Instant as LeaseInstant, Timing, TimingLimits, renewal::RenewalGrant};
use futures_util::future::join_all;

const BURST: usize = 64;
const EXECUTIONS_PER_HOST: usize = 8;
const SECOND: u64 = 1_000_000_000;

struct Load {
    voters: Vec<TestVoter>,
    stores: Vec<Arc<SqliteStore>>,
    network: MemoryNetwork,
    checkpoint: Checkpoint,
    leader: usize,
    lane: Arc<renewal::Lane>,
    heartbeats: Vec<Heartbeat>,
}

impl Load {
    async fn start(count: usize) -> Self {
        let (voters, stores, network, checkpoint, operator) = fixed_voters_with_clock(
            VoterFixture::AutomaticLoad,
            Arc::new(TokioClock),
            tempfile::tempdir,
        )
        .await;
        let leader = elected(&voters, &stores, None).await;
        let voter = &voters[leader];
        let store = &stores[leader];
        let host_count = count.div_ceil(EXECUTIONS_PER_HOST);
        let hosts = enrol_vm_hosts(
            store,
            operator,
            &voters[0].ca,
            voter.directory.path(),
            host_count as u128,
        )
        .await;
        // Share the tenant and spread the executions across hosts. Recreating
        // the tenant per VM would exhaust the operator's setup receipts.
        let mut heartbeats = Vec::with_capacity(count);
        for index in 0..count {
            let subject = hosts[index % hosts.len()].1.subject;
            let slot = (index as u128) << 32;
            let vm = place_host_vm_with_tenant(store, operator, subject, slot, index == 0).await;
            let mut heartbeat = heartbeat_for(subject, &checkpoint);
            heartbeat.execution.target.workload = vm.workload_id;
            heartbeat.execution.generation = Uuid::from_u128(30_000 + index as u128);
            admit_with_permit(store, subject, heartbeat, vm.permit.id).await;
            heartbeats.push(heartbeat);
        }
        let samples = AtomicU64::new(1);
        let mut lane = renewal::Lane::for_integration_test(OrdinaryRenewal::Automatic);
        lane.test_clock = Some(Arc::new(move || {
            (
                Uuid::from_u128(700),
                LeaseInstant(samples.fetch_add(1, Ordering::Relaxed)),
            )
        }));
        let authority = store.leader_command_authority().await.unwrap();
        assert!(
            store
                .automatic_ordinary_renewal_ready(authority)
                .await
                .unwrap()
        );
        Self {
            voters,
            stores,
            network,
            checkpoint,
            leader,
            lane: Arc::new(lane),
            heartbeats,
        }
    }

    async fn wave(&self, heartbeats: &[Heartbeat], delay: bool) -> (Vec<RenewalGrant>, usize) {
        let signer = &self.voters[self.leader].ca;
        let store = &self.stores[self.leader];
        let authority = store.leader_command_authority().await.unwrap();
        if delay {
            for (index, voter) in self.voters.iter().enumerate() {
                if index != self.leader {
                    for _ in 0..16 {
                        self.network
                            .fault_next(
                                voter.subject.node_id,
                                authority.leader.node_id,
                                FaultAction::Delay(Duration::from_millis(25)),
                            )
                            .unwrap();
                    }
                }
            }
        }
        let mut grants = vec![None; heartbeats.len()];
        let mut waiting = (0..heartbeats.len()).collect::<Vec<_>>();
        let mut retries = 0;
        for retry in [false, true] {
            if retry {
                retries = waiting.len();
            }
            if waiting.is_empty() {
                break;
            }
            let replies = join_all(waiting.iter().map(|&index| {
                renewal::grant(
                    store,
                    &self.checkpoint,
                    heartbeats[index],
                    (&signer.certificate, &signer.private_key),
                    renewal::Attempt::new(authority.term, retry),
                    &self.lane,
                )
            }))
            .await;
            waiting = waiting
                .into_iter()
                .zip(replies)
                .filter_map(|(index, reply)| match reply {
                    Ok(reply @ Reply::Renewal { .. }) => {
                        let grant = verified_grant(reply, &self.checkpoint);
                        assert_eq!(grant.heartbeat, heartbeats[index]);
                        grants[index] = Some(grant);
                        None
                    }
                    Ok(Reply::RenewalRefused {
                        reason: renewal::Refused::Unavailable,
                        ..
                    })
                    | Err(renewal::Refused::Unavailable | renewal::Refused::Busy) => Some(index),
                    Ok(_) => panic!("expected a grant or retryable refusal"),
                    Err(reason) => panic!("unexpected renewal refusal: {reason:?}"),
                })
                .collect();
        }
        assert!(
            waiting.is_empty(),
            "{} of {} renewals failed after a retry",
            waiting.len(),
            heartbeats.len()
        );
        (grants.into_iter().map(Option::unwrap).collect(), retries)
    }

    async fn round(
        &self,
        challenge: u64,
        sent: LeaseInstant,
        width: usize,
        delay: bool,
    ) -> Vec<RenewalGrant> {
        let requests = self
            .heartbeats
            .iter()
            .map(|&heartbeat| {
                let mut heartbeat = heartbeat;
                heartbeat.request.sent = sent;
                heartbeat.request.challenge = challenge;
                heartbeat
            })
            .collect::<Vec<_>>();
        let mut grants = Vec::new();
        let mut retries = 0;
        let started = std::time::Instant::now();
        for wave in requests.chunks(width) {
            let (mut renewed, tried_again) = self.wave(wave, delay).await;
            retries += tried_again;
            grants.append(&mut renewed);
        }
        eprintln!(
            "renewal round {challenge}: {} grants, {retries} retries in {:?}",
            grants.len(),
            started.elapsed()
        );
        assert!(retries <= 4, "{retries} requests needed a second attempt");
        grants
    }

    async fn close(self) {
        for store in self.stores {
            Arc::into_inner(store).unwrap().shutdown().await.unwrap();
        }
    }
}

#[test]
fn sixty_four_concurrent_heartbeats_receive_grants_with_delayed_voters() {
    tests::run_large_fixture(|| async {
        let _cluster = CLUSTER.lock().await;
        let fixture = Load::start(BURST).await;
        assert_eq!(
            fixture.round(1, LeaseInstant(100), BURST, true).await.len(),
            BURST
        );
        fixture.close().await;
    });
}

#[test]
fn two_hundred_running_executions_keep_their_leases_under_renewal_load() {
    tests::run_large_fixture(|| async {
        let _cluster = CLUSTER.lock().await;
        let fixture = Load::start(200).await;
        let timing = Timing::new(TimingLimits {
            fast_rate_ppm: 1_001_000,
            max_duration_ns: LEASE_DURATION_NS,
            initiation_real_ns: 500_000_000,
            completion_host_ns: 8 * SECOND,
            lost_host_ns: 250_000_000,
            timer_quantum_ns: 25_000_000,
        })
        .unwrap();
        let deadlines = |grants: Vec<RenewalGrant>| {
            grants
                .iter()
                .map(|grant| {
                    timing
                        .deadline(
                            grant.heartbeat.request.sent,
                            grant.heartbeat.policy.duration.0,
                        )
                        .unwrap()
                        .due
                })
                .collect::<Vec<_>>()
        };

        // Bring each execution up with a signed, committed grant. The lease
        // timeline then advances by exactly 30 seconds in each loaded round.
        let mut due = deadlines(fixture.round(1, LeaseInstant(100), 4, false).await);
        let initial_due = due[0];
        for round in 1..=2 {
            let sent = LeaseInstant(round * 30 * SECOND + 100);
            assert!(due.iter().all(|deadline| sent < *deadline));
            let next = deadlines(fixture.round(1 + round, sent, BURST, true).await);
            assert_eq!(next.len(), 200);
            assert!(
                due.iter()
                    .zip(&next)
                    .all(|(previous, renewed)| renewed > previous)
            );
            due = next;
        }
        assert!(
            due.into_iter()
                .all(|deadline| deadline.0 > initial_due.0 + SECOND)
        );
        fixture.close().await;
    });
}
