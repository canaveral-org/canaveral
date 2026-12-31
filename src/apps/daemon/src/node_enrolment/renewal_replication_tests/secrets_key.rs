//! Every control node comes to have the key of the installation's secrets, and
//! only control nodes do.

use super::*;
use crate::service_secrets::Custody;
use canaveral_domain::{ProjectScope, Query, QueryKind, SecretsKeyChange, SecretsKeyId, View};
use canaverald::{
    ControlMembershipRequest, SecretCustody, SecretIntent,
    control_membership::{SharedKey, execute},
};
use std::path::{Path, PathBuf};

fn key_file(voter: &TestVoter) -> PathBuf {
    voter.directory.path().join("secrets-key")
}

fn offered(voter: &TestVoter) -> PathBuf {
    voter.directory.path().join("secrets-key.offered")
}

/// Seal a new value as the API does, and name the key it was sealed with.
async fn seal(custody: &Custody) -> Result<SecretsKeyId, ErrorCode> {
    let intent = SecretIntent {
        project: ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        },
        secret_id: Uuid::from_u128(3),
        operation_id: Uuid::from_u128(4),
        revision: 1,
        name: Some("token"),
        value: b"synthetic",
    };
    let (sealed, _) = custody.seal(intent).await?;
    Ok(sealed.key_id())
}

async fn await_sharing(custody: &Custody) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if custody
                .share_once()
                .await
                .is_ok_and(|missing| missing.is_empty())
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("all current control nodes receive the key");
}

fn same_key(left: &Path, right: &Path) -> bool {
    std::fs::read(left).unwrap() == std::fs::read(right).unwrap()
}

#[tokio::test]
async fn control_nodes_share_the_secrets_key_and_never_vote_without_it() {
    let _cluster = CLUSTER.lock().await;
    let (voters, stores, network, _checkpoint, _operator) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let custodies = voters
        .iter()
        .zip(&stores)
        .map(|(voter, store)| Arc::new(Custody::new(store.clone(), key_file(voter))))
        .collect::<Vec<_>>();
    let id = |index: usize| voters[index].subject.node_id;
    let leader = elected(&voters, &stores, None).await;
    let (follower, third) = ((leader + 1) % 3, (leader + 2) % 3);

    // The others run an earlier version, so only one disk would have the key.
    custodies[leader].listen();
    for index in [leader, follower] {
        assert_eq!(
            seal(&custodies[index]).await,
            Err(ErrorCode::SecretsSingleControl)
        );
    }
    assert!(voters.iter().all(|voter| !key_file(voter).exists()));

    // One of three may be away. A follower takes the first secret.
    custodies[follower].listen();
    let key = seal(&custodies[follower]).await.unwrap();
    assert_eq!(seal(&custodies[leader]).await, Ok(key));
    assert!(same_key(
        &key_file(&voters[leader]),
        &key_file(&voters[follower])
    ));
    let unavailable = Err(ErrorCode::SecretsKeyUnavailable);
    assert_eq!(seal(&custodies[third]).await, unavailable);

    // It gets the key as soon as it answers, from any other control node.
    custodies[third].listen();
    let missing = custodies[follower].share_once().await.unwrap();
    assert!(missing.is_empty(), "{missing:?}");
    assert!(offered(&voters[third]).exists());
    assert_eq!(seal(&custodies[third]).await, Ok(key));
    assert!(!offered(&voters[third]).exists());

    // A file with another key stays as it is, and the others hear of it.
    let file = key_file(&voters[third]);
    let kept = file.with_extension("kept");
    std::fs::rename(&file, &kept).unwrap();
    let mut other = std::fs::read(&kept).unwrap();
    *other.last_mut().unwrap() ^= 1;
    crate::private_file::write_durable(&file, &other, false).unwrap();
    let restarted = Arc::new(Custody::new(stores[third].clone(), file.clone()));
    assert_eq!(seal(&restarted).await, unavailable);
    let missing = custodies[leader].share_once().await.unwrap();
    assert_eq!(missing, [id(third)].into());
    assert_eq!(std::fs::read(&file).unwrap(), other);
    std::fs::remove_file(&file).unwrap();

    // Without a vote and without the key, it gets no vote.
    let store: &SqliteStore = &stores[leader];
    let all = (0..3).map(id).collect::<BTreeSet<_>>();
    commit_membership(
        store,
        MembershipChange::Transition {
            voters: [id(leader), id(follower)].into(),
            departing: [(id(third), DepartingVoter::RetainLearner { keep_ca: true })].into(),
        },
        400,
        &voters,
    )
    .await;
    let prepare = async |operation, voters: &BTreeSet<Uuid>, departing| {
        let request = ControlMembershipRequest::Prepare {
            expected_revision: store.view().await.unwrap().committed.revision.unwrap(),
            change: MembershipChange::Transition {
                voters: voters.clone(),
                departing,
            },
        };
        let secrets: &dyn SharedKey = &*custodies[leader];
        let archive = async |_| panic!("a prepared change needs no signature yet");
        execute(
            store,
            Uuid::from_u128(operation),
            request,
            Some(secrets),
            archive,
        )
        .await
        .map_err(|refusal| refusal.code)
    };
    assert_eq!(
        prepare(401, &all, BTreeMap::new()).await.unwrap_err(),
        ErrorCode::SecretsKeyUnavailable
    );

    // A node without a vote gets the key too, then the vote is allowed.
    await_sharing(&custodies[leader]).await;
    assert!(same_key(
        &offered(&voters[third]),
        &key_file(&voters[leader])
    ));
    let mut allowed = prepare(402, &all, BTreeMap::new()).await;
    while allowed == Err(ErrorCode::OperationConflict) {
        // It still catches up with the change that took its vote.
        tokio::time::sleep(Duration::from_millis(100)).await;
        allowed = prepare(402, &all, BTreeMap::new()).await;
    }
    let position = serde_json::from_value(allowed.unwrap()["position"].clone()).unwrap();
    store
        .abort_membership(Uuid::from_u128(402), position)
        .await
        .unwrap();

    // A removed node gets nothing, even with everything else in place.
    commit_membership(
        store,
        MembershipChange::RemoveLearner {
            identity: store.view().await.unwrap().committed.learners[&id(third)].identity,
        },
        403,
        &voters,
    )
    .await;
    std::fs::remove_file(offered(&voters[third])).unwrap();
    for custody in &custodies {
        let _ = custody.share_once().await;
    }
    assert!(!offered(&voters[third]).exists() && !key_file(&voters[third]).exists());

    // Without a majority nobody gets it either.
    std::fs::remove_file(key_file(&voters[follower])).unwrap();
    network.cut(id(leader), id(follower), true);
    assert!(custodies[leader].share_once().await.is_err());
    assert!(!offered(&voters[follower]).exists() && !key_file(&voters[follower]).exists());
}

#[tokio::test]
async fn key_replacement_waits_for_an_absent_control_and_survives_election() {
    let _cluster = CLUSTER.lock().await;
    let (voters, stores, network, _checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let custodies: Vec<_> = voters
        .iter()
        .zip(&stores)
        .map(|(voter, store)| Arc::new(Custody::new(store.clone(), key_file(voter))))
        .collect();
    let id = |index: usize| voters[index].subject.node_id;
    let leader = elected(&voters, &stores, None).await;
    let absent = (leader + 2) % 3;
    for (index, custody) in custodies.iter().enumerate() {
        if index != absent {
            custody.listen();
        }
    }
    let old = seal(&custodies[leader]).await.unwrap();
    assert_eq!(
        tests::setup_write(
            &stores[leader],
            None,
            operator,
            Mutation::ReplaceSecretsKey,
            operation(510)
        )
        .await,
        Applied::Empty,
    );
    let state = |index: usize| {
        let store = &stores[index];
        async move {
            let reply = store
                .read(Query {
                    actor: Actor::Internal,
                    at: 0,
                    kind: QueryKind::SecretsKey,
                })
                .await
                .unwrap()
                .unwrap();
            let View::SecretsKey(Some(state)) = reply.value else {
                panic!("no secrets key")
            };
            state
        }
    };
    custodies[leader].rotate_once().await.unwrap();
    custodies[leader].rotate_once().await.unwrap();
    let distributing = state(leader).await;
    assert_eq!(distributing.sealing(), old);
    assert_eq!(distributing.rotation.unwrap().waiting, [id(absent)]);
    custodies[absent].listen();
    custodies[leader].rotate_once().await.unwrap();
    let sealing = state(leader).await;
    let new = sealing.sealing();
    assert_ne!(old, new);
    assert_eq!(
        sealing.change(),
        Some(SecretsKeyChange::Sealing { to: new, left: 0 })
    );

    for index in (0..3).filter(|index| *index != leader) {
        network.cut(id(index), id(leader), true);
        network.cut(id(leader), id(index), true);
    }
    let successor = elected(&voters, &stores, Some(leader)).await;
    custodies[successor].rotate_once().await.unwrap();
    custodies[successor].rotate_once().await.unwrap();
    let waiting = state(successor).await;
    assert_eq!(
        waiting.change(),
        Some(SecretsKeyChange::Sealing { to: new, left: 0 })
    );
    assert_eq!(waiting.rotation.as_ref().unwrap().waiting, [id(leader)]);
    assert!(waiting.allows(old));
    assert_eq!(seal(&custodies[successor]).await, Ok(new));
    for index in (0..3).filter(|index| *index != leader) {
        network.cut(id(index), id(leader), false);
        network.cut(id(leader), id(index), false);
    }
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let current = elected(&voters, &stores, None).await;
            let _ = custodies[current].rotate_once().await;
            if state(current).await.change() == Some(SecretsKeyChange::Complete) {
                break;
            }
        }
    })
    .await
    .expect("retirement resumes when the isolated controller returns");
    for custody in custodies {
        assert_eq!(seal(&custody).await, Ok(new));
    }
    assert!(same_key(&key_file(&voters[0]), &key_file(&voters[1])));
    assert!(same_key(&key_file(&voters[0]), &key_file(&voters[2])));
}

#[tokio::test]
async fn key_replacement_checks_keys_when_voters_join_or_leave() {
    let _cluster = CLUSTER.lock().await;
    let (voters, stores, _network, _checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let custodies: Vec<_> = voters
        .iter()
        .zip(&stores)
        .map(|(voter, store)| Arc::new(Custody::new(store.clone(), key_file(voter))))
        .collect();
    for custody in &custodies {
        custody.listen();
    }
    let id = |index: usize| voters[index].subject.node_id;
    let leader = elected(&voters, &stores, None).await;
    let learner = (leader + 1) % 3;
    let store = &stores[leader];
    let custody = &custodies[leader];
    let all: BTreeSet<_> = (0..3).map(id).collect();
    let pair = &all - &BTreeSet::from([id(learner)]);
    let old = seal(custody).await.unwrap();
    commit_membership(
        store,
        MembershipChange::Transition {
            voters: pair.clone(),
            departing: [(id(learner), DepartingVoter::RetainLearner { keep_ca: true })].into(),
        },
        530,
        &voters,
    )
    .await;
    assert_eq!(
        tests::setup_write(
            store,
            None,
            operator,
            Mutation::ReplaceSecretsKey,
            operation(531)
        )
        .await,
        Applied::Empty,
    );
    custody.rotate_once().await.unwrap();
    custody.rotate_once().await.unwrap();
    let next = seal(custody).await.unwrap();
    assert_ne!(next, old);
    assert_eq!(
        custody.allows_voters(&pair, &all).await,
        Err(ErrorCode::SecretsKeyUnavailable),
    );
    await_sharing(custody).await;
    custody.allows_voters(&pair, &all).await.unwrap();
    // A proposed voter needs both keys during sealing. Check the two keys
    // independently, with the other key and both existing voters present.
    for key in [old, next] {
        let held = tempfile::tempdir().unwrap();
        let original = voters[learner].directory.path();
        let mut moved = Vec::new();
        for entry in std::fs::read_dir(original).unwrap() {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("secrets-key")
                && std::fs::read(entry.path())
                    .is_ok_and(|bytes| crate::service_secrets::backup_key_matches(&bytes, key))
            {
                let saved = held.path().join(entry.file_name());
                std::fs::rename(entry.path(), &saved).unwrap();
                moved.push((saved, entry.path()));
            }
        }
        assert!(!moved.is_empty());
        assert_eq!(
            custody.allows_voters(&pair, &all).await,
            Err(ErrorCode::SecretsKeyUnavailable)
        );
        for (saved, original) in moved {
            std::fs::rename(saved, original).unwrap();
        }
        custody.allows_voters(&pair, &all).await.unwrap();
    }
    commit_membership(
        store,
        MembershipChange::Transition {
            voters: all.clone(),
            departing: BTreeMap::new(),
        },
        532,
        &voters,
    )
    .await;
    assert_eq!(seal(&custodies[learner]).await, Ok(next));
    custody.allows_voters(&all, &pair).await.unwrap();
    commit_membership(
        store,
        MembershipChange::Transition {
            voters: pair,
            departing: [(id(learner), DepartingVoter::Remove)].into(),
        },
        533,
        &voters,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            custody.rotate_once().await.unwrap();
            let state = store.read(Query { actor: Actor::Internal, at: 0, kind: QueryKind::SecretsKey })
                .await.unwrap().unwrap().value;
            if matches!(state, View::SecretsKey(Some(state)) if state.change() == Some(SecretsKeyChange::Complete)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("rotation completes with just the current voters");

    // Rotate again after removal. Even a process on the departed machine
    // with an earlier key and a live listener receives no replacement.
    assert_eq!(
        tests::setup_write(
            store,
            None,
            operator,
            Mutation::ReplaceSecretsKey,
            operation(534)
        )
        .await,
        Applied::Empty,
    );
    custody.rotate_once().await.unwrap();
    custody.rotate_once().await.unwrap();
    let latest = seal(custody).await.unwrap();
    assert_ne!(latest, next);
    assert!(custody.share_once().await.unwrap().is_empty());
    assert_ne!(seal(&custodies[learner]).await, Ok(latest));
}

#[tokio::test]
async fn key_replacement_resumes_after_leader_loss_at_each_phase() {
    let _cluster = CLUSTER.lock().await;
    for steps in [0_u128, 1, 2, 3] {
        let (voters, stores, network, _checkpoint, operator) = fixed_voters_with_clock(
            VoterFixture::Membership,
            Arc::new(TokioClock),
            tempfile::tempdir,
        )
        .await;
        let custodies: Vec<_> = voters
            .iter()
            .zip(&stores)
            .map(|(voter, store)| Arc::new(Custody::new(store.clone(), key_file(voter))))
            .collect();
        for custody in &custodies {
            custody.listen();
        }
        let leader = elected(&voters, &stores, None).await;
        let old = seal(&custodies[leader]).await.unwrap();
        let change = async |index: usize| {
            let state = stores[index]
                .read(Query {
                    actor: Actor::Internal,
                    at: 0,
                    kind: QueryKind::SecretsKey,
                })
                .await
                .unwrap()
                .unwrap()
                .value;
            let View::SecretsKey(Some(state)) = state else {
                panic!("no project secrets key");
            };
            state.change().unwrap()
        };
        assert_eq!(
            tests::setup_write(
                &stores[leader],
                None,
                operator,
                Mutation::ReplaceSecretsKey,
                operation(610 + steps)
            )
            .await,
            Applied::Empty,
        );
        for _ in 0..steps {
            custodies[leader].rotate_once().await.unwrap();
        }
        let phase = change(leader).await;
        assert!(
            matches!(
                (steps, phase),
                (0, SecretsKeyChange::Asked)
                    | (1, SecretsKeyChange::Distributing { .. })
                    | (2, SecretsKeyChange::Sealing { left: 0, .. })
                    | (3, SecretsKeyChange::Retiring { .. })
            ),
            "rotation did not reach phase {steps}",
        );

        let id = |index: usize| voters[index].subject.node_id;
        let peers = (0..3).filter(|index| *index != leader);
        for index in peers.clone() {
            network.cut(id(index), id(leader), true);
            network.cut(id(leader), id(index), true);
        }
        let successor = elected(&voters, &stores, Some(leader)).await;
        custodies[successor].rotate_once().await.unwrap();
        assert_ne!(change(successor).await, SecretsKeyChange::Complete);
        for index in peers {
            network.cut(id(index), id(leader), false);
            network.cut(id(leader), id(index), false);
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                // In the distribution phase the returned node can be the
                // only holder of the candidate. A follower can pass it on.
                for custody in &custodies {
                    let _ = custody.share_once().await;
                }
                let current = elected(&voters, &stores, None).await;
                let _ = custodies[current].rotate_once().await;
                if change(current).await == SecretsKeyChange::Complete {
                    assert_ne!(seal(&custodies[current]).await.unwrap(), old);
                    break;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("rotation stalled after election in phase {steps}"));
    }
}
