//! Voters that a change removes sign the configuration they leave, over the
//! real listener. Without a quorum read they sign nothing but committed steps.

use super::*;

/// What `endpoint` answers when asked for the step after `anchor`. Like a
/// host, it asks again when a busy voter missed the connection's deadline.
async fn step_after(
    endpoint: SocketAddr,
    root: &PublicControlCa,
    host: &(KeyPair, Issued),
    anchor: control_proof::Position,
) -> Result<Option<Proof>, ErrorCode> {
    let answer = async {
        loop {
            let request = Request::Checkpoint { anchor };
            let identity = Some((&host.0, &host.1));
            match promise::exchange_request(endpoint, root, identity, request).await {
                Ok(reply) => return reply,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(60), answer)
        .await
        .expect("the voter gave no answer")
    {
        Reply::Checkpoint { proof } => Ok(proof),
        Reply::Rejected { code } => Err(code),
        _ => panic!("expected a checkpoint reply"),
    }
}

/// Three voters become one while one of the departing voters is cut off, so
/// the change needs the signature of the other. That one lost its vote with
/// the joint configuration and cannot do a quorum read any more.
#[tokio::test]
async fn departing_voter_signs_the_step_it_cannot_read_from_a_quorum() {
    let _cluster = CLUSTER.lock().await;
    let (mut voters, stores, network, three, operator) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let last = elected(&voters, &stores, None).await;
    let (departing, absent) = ((last + 1) % 3, (last + 2) % 3);
    let host = enrol_vm_hosts(
        &stores[last],
        operator,
        &voters[0].ca,
        voters[0].directory.path(),
        1,
    )
    .await
    .remove(0);
    let applied = stores[last].leader_barrier().await.unwrap().through.index;
    wait_applied(&stores, applied).await;
    let endpoints = voters.iter().map(TestVoter::address).collect::<Vec<_>>();
    let roots = voters
        .iter()
        .map(|voter| voter.ca.certificate.clone())
        .collect::<Vec<_>>();
    let ids = voters
        .iter()
        .map(|voter| voter.subject.node_id)
        .collect::<Vec<_>>();
    let mut servers = Vec::new();
    for (voter, store) in voters.iter_mut().zip(&stores) {
        servers.push(voter.serve_with(store.clone(), OrdinaryRenewal::Disabled));
    }
    let ask = |voter: usize, anchor| step_after(endpoints[voter], &roots[voter], &host, anchor);

    // A voter publishes its own CA through the leader before it answers anyone.
    // One that is cut off before that stays silent, so wait for all three. With
    // a quorum each of them confirms that nothing follows the three voters.
    for voter in [last, departing, absent] {
        tokio::time::timeout(Duration::from_secs(60), async {
            while !matches!(ask(voter, three.position).await, Ok(None)) {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("voter {voter} never confirmed the three voters"));
    }
    for other in [last, departing] {
        network.cut(ids[absent], ids[other], true);
        network.cut(ids[other], ids[absent], true);
    }
    let mut steps = Vec::new();
    commit_membership_signed_by(
        &stores[last],
        MembershipChange::Transition {
            voters: [ids[last]].into(),
            departing: [departing, absent]
                .map(|voter| (ids[voter], DepartingVoter::Remove))
                .into(),
        },
        230,
        async |position| {
            wait_applied(std::slice::from_ref(&stores[departing]), position.index).await;
            let evidence = stores[last]
                .committed_trust_evidence(position)
                .await
                .unwrap();
            let anchor = control_proof::predecessor_checkpoint(&evidence)
                .unwrap()
                .unwrap()
                .position;
            let expected = control_proof::proof_from_evidence(evidence)
                .unwrap()
                .checkpoint;
            let mut signatures = BTreeMap::new();
            for voter in [last, departing, absent] {
                match ask(voter, anchor).await {
                    Ok(Some(proof)) => {
                        assert_eq!(proof.checkpoint, expected, "voter {voter}");
                        signatures.extend(proof.signatures);
                    }
                    Err(ErrorCode::Unavailable) if voter == absent => {}
                    other => panic!("voter {voter}: {other:?}"),
                }
            }
            steps.push((anchor, expected, signatures.clone()));
            signatures
        },
    )
    .await;
    let current = control_proof::current(&stores[last]).await.unwrap();
    assert_eq!(current.voter_sets, vec![BTreeSet::from([ids[last]])]);

    // Three voters were signed by the voters that could reach them, also by
    // the one that was cut off after it applied that step.
    let [
        (joint, first, first_signatures),
        (anchor, second, second_signatures),
    ] = &steps[..]
    else {
        panic!("expected two archived steps, got {}", steps.len());
    };
    assert_eq!(first, &three);
    assert!(first_signatures.contains_key(&ids[absent]));
    assert_eq!(anchor, &three.position);
    assert_eq!(second.voter_sets.len(), 2);
    assert_eq!(
        second_signatures.keys().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from([ids[last], ids[departing]])
    );

    // The cut-off voter repeats its committed step word for word. It does not
    // know the next one and never claims that there is none.
    let repeated = ask(absent, *joint).await.unwrap().unwrap();
    assert_eq!(&repeated.checkpoint, first);
    assert_eq!(
        ask(absent, three.position).await,
        Err(ErrorCode::Unavailable)
    );

    for (stop, server) in servers {
        stop.send(()).unwrap();
        server.await.unwrap();
    }
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
