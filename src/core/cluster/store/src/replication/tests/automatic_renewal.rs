use super::*;

fn automatic(group: &Group) {
    for gate in &group.gates {
        gate.automatic_renewal.store(true, Ordering::Release);
    }
}

fn cut(group: &Group, lost: usize, blocked: bool) {
    for index in 0..group.identities.len() {
        if index != lost {
            group.network.cut(group.id(lost), group.id(index), blocked);
            group.network.cut(group.id(index), group.id(lost), blocked);
        }
    }
}

async fn ready(store: &SqliteStore) -> StorageResult<bool> {
    let authority = store.leader_command_authority().await?;
    store.automatic_ordinary_renewal_ready(authority).await
}

#[tokio::test(start_paused = true)]
async fn renewal_starts_with_every_voter_and_keeps_quorum_after_restarts() {
    for count in 1..=3 {
        let mut group = Group::start_group(9610 + count as u64, count, GateMode::Test, true).await;
        automatic(&group);
        if count == 3 {
            cut(&group, 2, true);
            assert!(!ready(group.node(0)).await.unwrap_or(false));
            cut(&group, 2, false);
        }
        assert!(ready(group.node(0)).await.unwrap(), "{count} voters");
        let mut durable = 0;
        for index in 0..count {
            let store = group.node(index);
            if super::super::activation::latest(&store.database, group.identities[index])
                .unwrap()
                .is_some()
            {
                durable += 1;
            }
        }
        assert!(durable > count / 2);
        if count == 3 {
            // A locally disabled voter still follows Raft, but does not count
            // as able to renew. Restart with its old local proof in place.
            group.gates[2].renewal_off.store(true, Ordering::Release);
            group.stop(2).await;
            group.restart(2).await;
            let issued = tokio::time::timeout(Duration::from_secs(2), ready(group.node(0))).await;
            assert_eq!(issued.unwrap(), Ok(true));
            group.gates[2].renewal_off.store(false, Ordering::Release);
            group.stop(2).await;
            group.restart(2).await;
            group
                .applied(
                    2,
                    group.node(0).leader_barrier().await.unwrap().through.index,
                )
                .await;

            // Both surviving voters must be able to renew in a fresh term,
            // even though one of them may not have witnessed the first round.
            cut(&group, 0, true);
            tokio::time::sleep(Duration::from_secs(95)).await;
            let new = group.leader(0).await;
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), ready(group.node(new)))
                    .await
                    .unwrap(),
                Ok(true),
            );
        }
        group.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn renewal_witness_survives_reopen_but_does_not_follow_a_file_copy() {
    let mut group = Group::start_group(9614, 1, GateMode::Test, true).await;
    automatic(&group);
    assert!(ready(group.node(0)).await.unwrap());
    let owner = group.identities[0];
    let installed = group.path(0);
    let mut witness = installed.as_os_str().to_os_string();
    witness.push("-renewal-activation");
    let witness = std::path::PathBuf::from(witness);
    let recorded = super::super::activation::latest(&group.node(0).database, owner)
        .unwrap()
        .unwrap();
    let mut before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&witness).unwrap()).unwrap();
    // With birth time, a device number change does not change file identity.
    if !before["database"]["created"].is_null() {
        let device = before["database"]["device"].as_u64().unwrap();
        before["database"]["device"] = serde_json::json!(device ^ 1);
        std::fs::write(&witness, serde_json::to_vec(&before).unwrap()).unwrap();
    }
    // Open using the same options as a gate unaware of automatic renewal.
    group.gates[0]
        .automatic_renewal
        .store(false, Ordering::Release);
    group.stop(0).await;
    group.restart(0).await;
    assert_eq!(
        super::super::activation::latest(&group.node(0).database, owner).unwrap(),
        Some(recorded),
    );
    let next_epoch = PeerIdentity {
        epoch: owner.epoch + 1,
        ..owner
    };
    assert_eq!(
        super::super::activation::latest(&group.node(0).database, next_epoch).unwrap(),
        None,
    );
    group.stop(0).await;

    let copied = tempfile::tempdir().unwrap();
    let database = copied.path().join(installed.file_name().unwrap());
    std::fs::copy(installed, &database).unwrap();
    std::fs::copy(&witness, copied.path().join(witness.file_name().unwrap())).unwrap();
    let copied = SqliteStore::open_replicated(
        database,
        StoreMarker {
            installation_id: owner.installation_id,
            node_id: owner.node_id,
            epoch: owner.epoch,
        },
        group.restart_options(0).await,
    )
    .await
    .unwrap();
    assert_eq!(
        super::super::activation::latest(&copied.database, owner).unwrap(),
        None
    );
    copied.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn renewal_witnesses_survive_removing_or_replacing_a_dead_voter() {
    for replace in [false, true] {
        let count = if replace { 4 } else { 3 };
        let group =
            Group::start_config(9620 + u64::from(replace), count, 3, GateMode::Test, true).await;
        automatic(&group);
        assert!(ready(group.node(0)).await.unwrap());
        cut(&group, 2, true);
        tokio::time::sleep(Duration::from_secs(95)).await;
        let old_leader = group.leader(2).await;
        let survivor = 1 - old_leader;
        let store = group.node(old_leader);
        assert!(ready(store).await.unwrap());

        let mut target = group.ids(&[0, 1]);
        if replace {
            target.insert(group.id(3));
        }
        let stable = store.view().await.unwrap().committed.revision.unwrap();
        let change = MembershipIntent {
            operation_id: Uuid::from_u128(55_923),
            expected_revision: stable,
            change: MembershipChange::Transition {
                voters: target.clone(),
                departing: [(group.id(2), DepartingVoter::Remove)].into(),
            },
        };
        store.prepare_membership(change.clone()).await.unwrap();
        assert!(matches!(
            store.apply_membership(change.operation_id, stable).await,
            Err(MembershipError::CheckpointRequired(_))
        ));
        let joint = store.view().await.unwrap().committed.revision.unwrap();
        group.applied(survivor, joint.index).await;
        assert!(ready(store).await.unwrap());
        // The departed voter remains unavailable throughout the joint step.
        tokio::time::sleep(Duration::from_secs(95)).await;
        assert!(ready(store).await.unwrap());

        store
            .raft
            .trigger()
            .transfer_leader(group.id(survivor))
            .await
            .unwrap();
        let leader = group.leader(old_leader).await;
        assert!(ready(group.node(leader)).await.unwrap());
        apply_test_membership(group.node(leader), change.operation_id, joint)
            .await
            .unwrap();
        group.await_configuration(leader, &target).await;
        assert!(ready(group.node(leader)).await.unwrap());
        group.close().await;
    }
}

#[tokio::test]
async fn a_slow_renewal_witness_does_not_block_writes_during_demotion() {
    // The change needs both of the voters that stay, so a slow witness on
    // either one can delay finalization. Their ordinary Raft writes can
    // still make progress while that witness is parked.
    for slow in [0, 1] {
        let group = Group::start_group(9616 + slow as u64, 3, GateMode::Test, true).await;
        automatic(&group);
        let leader = group.node(0);
        assert!(ready(leader).await.unwrap());
        let stable = leader.view().await.unwrap().committed.revision.unwrap();
        let target = group.ids(&[0, 1]);
        let intent = MembershipIntent {
            operation_id: Uuid::from_u128(55_924),
            expected_revision: stable,
            change: MembershipChange::Transition {
                voters: target.clone(),
                departing: [(group.id(2), DepartingVoter::RetainLearner { keep_ca: true })].into(),
            },
        };
        leader.prepare_membership(intent.clone()).await.unwrap();
        let Err(MembershipError::CheckpointRequired(_)) =
            leader.apply_membership(intent.operation_id, stable).await
        else {
            panic!("the joint configuration must commit before it can be finalized");
        };
        let joint = leader.view().await.unwrap().committed.revision.unwrap();
        group.applied(1, joint.index).await;

        let pause = Pause::default();
        let lane = group.node(slow).replication.as_ref().unwrap();
        *lane.pause_renewal_witness.lock().unwrap() = Some(pause.clone());
        let mut finalizing = Box::pin(apply_test_membership(leader, intent.operation_id, joint));
        let parked = tokio::select! {
            entered = tokio::time::timeout(TEST_TIMEOUT, pause.entered.notified()) => entered.is_ok(),
            outcome = &mut finalizing => {
                pause.resume.notify_one();
                panic!("finalization did not wait for voter {slow}'s witness: {outcome:?}");
            }
        };
        if !parked {
            pause.resume.notify_one();
            panic!("finalization never reached voter {slow}'s witness write");
        }
        let started = tokio::time::Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(1), leader.propose(edit(1))).await;
        pause.resume.notify_one();
        eprintln!(
            "ordinary write while voter {slow}'s witness was paused: {:?}",
            started.elapsed()
        );
        assert!(
            matches!(
                result,
                Ok(Ok(Outcome::V1(canaveral_domain::Applied::Resource(_))))
            ),
            "voter {slow}'s witness delayed an ordinary write: {result:?}"
        );
        finalizing.await.unwrap();
        group.await_configuration(0, &target).await;
        assert!(ready(leader).await.unwrap());
        group.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn renewal_replaces_an_unreadable_witness_while_its_leader_is_live() {
    let group = Group::start_group(9615, 2, GateMode::Test, true).await;
    automatic(&group);
    assert!(ready(group.node(0)).await.unwrap());
    let voter = group.node(1);
    let owner = group.identities[1];
    let recorded = super::super::activation::latest(&voter.database, owner)
        .unwrap()
        .unwrap();
    let mut file = group.path(1).into_os_string();
    file.push("-renewal-activation");
    std::fs::write(std::path::PathBuf::from(file), b"unreadable witness").unwrap();
    assert_eq!(
        super::super::activation::latest(&voter.database, owner).unwrap(),
        None
    );
    assert!(ready(group.node(0)).await.unwrap());
    tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            if super::super::activation::latest(&voter.database, owner).unwrap() == Some(recorded) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the active leader did not restore the witness");
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn witness_copy_failure_only_blocks_first_activation() {
    let group = Group::start_group(9618, 3, GateMode::Test, true).await;
    automatic(&group);
    let leader = group.node(0);
    let one = super::super::activation::witness_path(&group.node(1).database);
    let two = super::super::activation::witness_path(&group.node(2).database);
    // A directory at the witness path makes its atomic replacement fail.
    for path in [&one, &two] {
        std::fs::create_dir(path).unwrap();
    }
    assert_eq!(ready(leader).await, Ok(false));
    for path in [&one, &two] {
        std::fs::remove_dir(path).unwrap();
    }
    assert_eq!(ready(leader).await, Ok(true));
    if one.is_file() {
        std::fs::remove_file(&one).unwrap();
    }
    std::fs::create_dir(&one).unwrap();
    cut(&group, 2, true);
    for _ in 0..12 {
        assert_eq!(ready(leader).await, Ok(true));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(one.is_dir(), "the witness path must still refuse writes");
    group.close().await;
}

#[tokio::test]
async fn membership_and_witness_reads_do_not_wait_for_the_sqlite_writer() {
    let group = Group::start_group(9619, 3, GateMode::Test, true).await;
    automatic(&group);
    let leader = group.node(0);
    let lane = leader.replication.as_ref().unwrap();
    let authority = leader.leader_command_authority().await.unwrap();
    let position = LogPosition {
        term: authority.membership.term,
        leader: authority.membership.leader,
        index: authority.membership.index,
    };
    let pause = Pause::default();
    let writer = tokio::spawn({
        let pause = pause.clone();
        let db = leader.database.clone();
        async move {
            db.run(move |_| {
                pause.block();
                Ok(())
            })
            .await
        }
    });
    let entered = tokio::time::timeout(TEST_TIMEOUT, pause.entered.notified()).await;
    if entered.is_err() {
        pause.resume.notify_one();
        panic!("the SQLite writer did not reach the regression test hold");
    }
    let reads = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(
            leader.read_control_state(),
            leader.committed_trust_evidence(position),
            lane.membership_seal_required(),
            lane.activation_lineage(authority.membership),
            lane.remember_activation(authority.leader, authority),
        )
    })
    .await;
    pause.resume.notify_one();
    writer.await.unwrap().unwrap();
    let (control, evidence, seal, lineage, witness) =
        reads.expect("preflight and evidence reads waited for the SQLite writer");
    assert!(control.unwrap().pending.is_none());
    assert_eq!(evidence.unwrap().position, position);
    assert_eq!(seal, Ok(false));
    assert_eq!(lineage.unwrap().first(), Some(&authority.membership));
    assert!(witness.unwrap());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn renewal_opt_out_hands_over_once_and_remains_eligible_as_a_fallback() {
    let group = Group::start_group(9622, 3, GateMode::Test, true).await;
    automatic(&group);
    let source = group.node(0);
    let lane = source.replication.as_ref().unwrap();
    let before = source.leader_command_authority().await.unwrap();
    group.gates[0].renewal_off.store(true, Ordering::Release);
    // Give the enabled peers a deliberately slow election. The retired
    // leader must stay out of the way past a full normal election window.
    for index in [1, 2] {
        group.gates[index]
            .postpone_campaign
            .store(true, Ordering::Release);
    }
    let started = tokio::time::Instant::now();
    lane.transfer_to_enabled_voter().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    assert_eq!(
        source.raft.metrics().borrow_watched().current_term,
        before.term,
        "the opted-out leader campaigned before an enabled voter could take over"
    );
    for index in [1, 2] {
        group.gates[index]
            .postpone_campaign
            .store(false, Ordering::Release);
    }
    let successor = group.leader(0).await;
    let enabled = group.node(successor);
    let current = enabled.leader_command_authority().await.unwrap();
    assert_eq!(current.term, before.term + 1);
    assert!(matches!(
        enabled.propose(edit(1)).await.unwrap(),
        Outcome::V1(canaveral_domain::Applied::Resource(_))
    ));
    let elapsed = started.elapsed();
    assert!(
        elapsed <= Duration::from_secs(2),
        "handover took {elapsed:?} to accept a write, including 1.1 s of simulated election delay"
    );
    eprintln!("handover reached the first accepted write in {elapsed:?}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(enabled.leader_command_authority().await.unwrap(), current);

    // In a quorum with one enabled voter unable to campaign, the opted-out
    // voter can still take over rather than leaving the store unavailable.
    let other = 3 - successor;
    group.gates[other]
        .postpone_campaign
        .store(true, Ordering::Release);
    cut(&group, successor, true);
    assert_eq!(group.leader(successor).await, 0);
    assert!(matches!(
        source.propose(edit(2)).await.unwrap(),
        Outcome::V1(canaveral_domain::Applied::Resource(_))
    ));
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn normal_renewal_handover_accepts_a_write_within_one_second() {
    let group = Group::start_group(9623, 3, GateMode::Test, true).await;
    automatic(&group);
    let source = group.node(0);
    let lane = source.replication.as_ref().unwrap();
    let before = source.leader_barrier().await.unwrap();
    for index in [1, 2] {
        group.applied(index, before.through.index).await;
    }
    group.gates[0].renewal_off.store(true, Ordering::Release);
    let started = tokio::time::Instant::now();
    let first = tokio::time::timeout(Duration::from_secs(1), async {
        lane.transfer_to_enabled_voter().await.unwrap();
        let successor = group.node(group.leader(0).await);
        assert_eq!(
            successor.leader_command_authority().await.unwrap().term,
            before.through.term + 1
        );
        successor.propose(edit(1)).await
    })
    .await
    .expect("normal handover did not accept a write within a second");
    assert!(matches!(
        first.unwrap(),
        Outcome::V1(canaveral_domain::Applied::Resource(_))
    ));
    eprintln!(
        "normal handover reached the first accepted write in {:?}",
        started.elapsed()
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn all_off_failover_accepts_a_write_without_a_handoff_delay() {
    let group = Group::start_group(9624, 3, GateMode::Test, true).await;
    automatic(&group);
    for gate in &group.gates {
        gate.renewal_off.store(true, Ordering::Release);
    }
    let before = group.node(0).leader_command_authority().await.unwrap();
    cut(&group, 0, true);
    let started = tokio::time::Instant::now();
    let write = tokio::time::timeout(Duration::from_secs(2), async {
        let successor = group.node(group.leader(0).await);
        assert!(successor.leader_command_authority().await.unwrap().term > before.term);
        successor.propose(edit(1)).await
    })
    .await
    .expect("an unrelated failover waited for the handoff grace");
    assert!(matches!(
        write.unwrap(),
        Outcome::V1(canaveral_domain::Applied::Resource(_))
    ));
    eprintln!(
        "all-off failover accepted a write in {:?}",
        started.elapsed()
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn sole_off_voter_restarts_without_a_handoff_delay() {
    let mut group = Group::start_group(9625, 1, GateMode::Test, true).await;
    automatic(&group);
    group.gates[0].renewal_off.store(true, Ordering::Release);
    group.stop(0).await;
    let started = tokio::time::Instant::now();
    let write = tokio::time::timeout(Duration::from_secs(2), async {
        group.restart(0).await;
        group.leader(usize::MAX).await;
        group.node(0).propose(edit(1)).await
    })
    .await
    .expect("a sole voter waited for the handoff grace after restarting");
    assert!(matches!(
        write.unwrap(),
        Outcome::V1(canaveral_domain::Applied::Resource(_))
    ));
    eprintln!("sole off voter accepted a write in {:?}", started.elapsed());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn an_active_leader_can_report_ready_while_its_own_witness_is_locked() {
    let group = Group::start_group(9626, 3, GateMode::Test, true).await;
    automatic(&group);
    let leader = group.node(0);
    assert!(ready(leader).await.unwrap());
    let locked = leader.database.lock_renewal_witness().await;
    let result = tokio::time::timeout(Duration::from_secs(1), ready(leader)).await;
    drop(locked);
    assert_eq!(result.unwrap(), Ok(true));
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn a_parked_witness_probe_yields_to_each_callers_deadline() {
    let group = Group::start_group(9633, 3, GateMode::Test, true).await;
    automatic(&group);
    let leader = group.node(0);
    let authority = leader.leader_command_authority().await.unwrap();
    assert!(
        leader
            .automatic_ordinary_renewal_ready(authority)
            .await
            .unwrap()
    );
    let before = leader.health().await.unwrap().last_applied;
    let second = group.node(1).database.lock_renewal_witness().await;
    let third = group.node(2).database.lock_renewal_witness().await;
    let probes = &leader.replication.as_ref().unwrap().readiness_probes;
    let started = tokio::time::Instant::now();
    let server = async {
        let answer = tokio::time::timeout(
            Duration::from_millis(75),
            leader.automatic_ordinary_renewal_ready(authority),
        )
        .await;
        (answer, started.elapsed())
    };
    let client = async {
        let answer = tokio::time::timeout(
            Duration::from_millis(25),
            leader.automatic_ordinary_renewal_ready(authority),
        )
        .await;
        assert_eq!(probes.joiners(authority), 1, "the callers share one probe");
        (answer, started.elapsed())
    };
    let ((server, server_elapsed), (client, client_elapsed)) = tokio::join!(biased; server, client);
    assert!(server.is_err());
    assert!(client.is_err());
    assert_eq!(server_elapsed, Duration::from_millis(75));
    assert_eq!(client_elapsed, Duration::from_millis(25));
    assert_eq!(probes.joiners(authority), 0);
    drop((second, third));
    assert!(
        leader
            .automatic_ordinary_renewal_ready(authority)
            .await
            .unwrap()
    );
    assert_eq!(leader.health().await.unwrap().last_applied, before);
    eprintln!(
        "parked renewal witness: one shared probe, client {client_elapsed:?}, server {server_elapsed:?}, zero applied entries"
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn shared_readiness_is_refused_when_the_leader_changes_during_the_probe() {
    let group = Group::start_group(9630, 3, GateMode::Test, true).await;
    automatic(&group);
    let old = group.node(0);
    let authority = old.leader_command_authority().await.unwrap();
    assert!(
        old.automatic_ordinary_renewal_ready(authority)
            .await
            .unwrap()
    );

    // Both remote mode replies need their local witness lock. Pausing them
    // leaves time for callers to join and a different voter to win an election.
    let second = group.node(1).database.lock_renewal_witness().await;
    let third = group.node(2).database.lock_renewal_witness().await;
    let mut checks = Box::pin(futures_util::future::join_all(
        (0..4).map(|_| old.automatic_ordinary_renewal_ready(authority)),
    ));
    let probes = &old.replication.as_ref().unwrap().readiness_probes;
    let move_leader = async {
        while probes.joiners(authority) < 3 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        cut(&group, 0, true);
        let next = group.leader(0).await;
        let next_authority = group.node(next).leader_command_authority().await.unwrap();
        assert_ne!(authority, next_authority);
        cut(&group, 0, false);
        old.raft
            .wait(Some(TEST_TIMEOUT))
            .metrics(
                |metrics| metrics.current_term >= next_authority.term,
                "old voter follows",
            )
            .await
            .unwrap();
        next
    };
    let (results, next) = tokio::time::timeout(TEST_TIMEOUT, async {
        tokio::join!(&mut checks, move_leader)
    })
    .await
    .unwrap();
    assert!(results.into_iter().all(|result| result != Ok(true)));
    assert_eq!(probes.joiners(authority), 0);
    drop(checks);
    drop((second, third));
    assert!(ready(group.node(next)).await.unwrap());
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn concurrent_readiness_keeps_the_enabled_majority_with_one_voter_off() {
    let group = Group::start_group(9631, 3, GateMode::Test, true).await;
    automatic(&group);
    let leader = group.node(0);
    let authority = leader.leader_command_authority().await.unwrap();
    assert!(
        leader
            .automatic_ordinary_renewal_ready(authority)
            .await
            .unwrap()
    );
    group.gates[2].renewal_off.store(true, Ordering::Release);
    group
        .network
        .set_latency(group.id(1), group.id(0), Duration::from_millis(25));
    let results = futures_util::future::join_all(
        (0..64).map(|_| leader.automatic_ordinary_renewal_ready(authority)),
    )
    .await;
    assert!(results.into_iter().all(|result| result == Ok(true)));
    group.gates[1].renewal_off.store(true, Ordering::Release);
    assert_eq!(
        ready(leader).await,
        Ok(false),
        "the completed probe was reused"
    );
    group.close().await;
}

#[tokio::test]
async fn a_contended_local_witness_is_checked_before_the_repair_syncs() {
    let group = Group::start_group(9632, 3, GateMode::Test, true).await;
    automatic(&group);
    let leader = group.node(0);
    assert!(ready(leader).await.unwrap());
    let witnessed = (1..=2)
        .find(|&index| {
            super::super::activation::latest(&group.node(index).database, group.identities[index])
                .unwrap()
                .is_some()
        })
        .unwrap();
    cut(&group, 3 - witnessed, true);
    let pause = Pause::default();
    let lane = leader.replication.as_ref().unwrap();
    *lane.pause_renewal_witness.lock().unwrap() = Some(pause.clone());
    let locked = leader.database.lock_renewal_witness().await;
    assert!(ready(leader).await.unwrap());
    drop(locked);
    let entered = tokio::time::timeout(Duration::from_secs(2), pause.entered.notified()).await;
    pause.resume.notify_one();
    assert!(
        entered.is_err(),
        "background repair synced a durable local witness"
    );
    group.close().await;
}
