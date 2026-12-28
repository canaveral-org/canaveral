//! A fourth node stages its learner replica against three voters.

use super::*;
use crate::node_enrolment::private_scratch;

/// A private state directory under `parent` holding the control CA that
/// `control-request` wrote in `source`.
fn staged_directory(parent: &Path, source: &Path) -> std::path::PathBuf {
    let state = parent.join("state");
    crate::private_file::private_state_dir(&state).unwrap();
    if source != parent {
        std::fs::copy(source.join(CA_FILE), state.join(CA_FILE)).unwrap();
    }
    state
}

/// Repeats `read` while it finds no leader. A busy machine can hold up the
/// leader for longer than its lease.
async fn from_leader<T>(read: impl AsyncFn() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            match read().await {
                Some(value) => break value,
                None => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("the voters answer again")
}

async fn current_cluster(store: &SqliteStore) -> Cluster {
    from_leader(async || match cluster_for(store, true).await {
        Err(Failure::Api(ErrorCode::Unavailable)) => None,
        read => Some(read.unwrap()),
    })
    .await
}

/// What the voters hold about `node` from its own reports.
async fn reported(store: &SqliteStore, node: SubjectId) -> (bool, bool) {
    let read = from_leader(async || {
        let query = Query {
            actor: Actor::Internal,
            at: now(),
            kind: QueryKind::HostContact { node: node.actor() },
        };
        match store.read(query).await {
            Err(canaveral_domain::StoreError::Unavailable) => None,
            read => Some(read.unwrap().unwrap()),
        }
    })
    .await;
    let View::HostContact(contact) = read.value else {
        panic!("host contact read returned another view");
    };
    let current = current_cluster(store).await;
    let record = current
        .nodes
        .iter()
        .find(|record| record.id == node.node_id)
        .unwrap();
    (
        contact.is_some(),
        record.cluster.control_set_confirmation.is_some(),
    )
}

/// When `node` last reported its machine, as the voters know it.
async fn last_report(store: &SqliteStore, node: SubjectId) -> u64 {
    let current = current_cluster(store).await;
    let record = current
        .nodes
        .iter()
        .find(|record| record.id == node.node_id);
    record.unwrap().inventory.reported_at
}

/// Control records no report of a node without a vote (see the test below),
/// so the node's own store takes it, until the node votes and its host role
/// reports. Without that report it shows as away after 45 seconds.
#[tokio::test]
async fn a_control_node_reports_from_its_own_store_until_it_votes() {
    let _cluster = CLUSTER.lock().await;
    let (mut voters, mut stores, network, _, operator) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let leader = elected(&voters, &stores, None).await;
    let joined = TestVoter::new(90, tempfile::tempdir().unwrap()).await;
    enrol_voter(&stores[leader], operator, &voters[0], &joined, 3).await;
    let enrolled_at = last_report(&stores[leader], joined.subject).await;
    let peer = joined.peer();
    let change = MembershipChange::AddLearner {
        peer: peer.clone(),
        ca: joined.ca.certificate.clone(),
        endpoints: vec![joined.address()],
        leaf_spki: Some(joined.leaf_key.subject_public_key_info()),
    };
    commit_membership(&stores[leader], change, 400, &voters).await;
    let marker = StoreMarker {
        installation_id: joined.subject.installation_id,
        node_id: joined.subject.node_id,
        epoch: 1,
    };
    let options = joined
        .options(&network, &voters[leader], OrdinaryRenewal::Disabled)
        .await;
    let own = SqliteStore::create_replicated_learner(joined.path(), marker, options)
        .await
        .unwrap();
    let own = Arc::new(own);
    stores.push(own.clone());
    let admitted = stores[leader]
        .view()
        .await
        .unwrap()
        .committed
        .revision
        .unwrap();
    wait_applied(&stores, admitted.index).await;

    let node = canaverald::NodeIdentity::from_local_replica(joined.subject.actor());
    assert!(reports_from_its_store(&own, node.actor()).await);
    for (voter, store) in voters.iter().zip(&stores) {
        assert!(!reports_from_its_store(store, voter.subject.actor()).await);
    }
    let reporting = node.report(&*own, joined.directory.path(), None, true, async || {
        reports_from_its_store(&own, node.actor()).await
    });
    let recorded = async {
        while last_report(&stores[leader], joined.subject).await <= enrolled_at {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(45), async {
        tokio::select! {
            () = reporting => unreachable!("the report ended"),
            () = recorded => {}
        }
    })
    .await
    .expect("a control node without a vote shows as away");
    let current = current_cluster(&stores[leader]).await;
    assert!(current.nodes.iter().any(|record| {
        record.id == joined.subject.node_id
            && record.inventory.features.contains(EXECUTOR_VOLUMES_FEATURE)
    }));

    voters.push(joined);
    let change = MembershipChange::Transition {
        voters: voters.iter().map(|voter| voter.subject.node_id).collect(),
        departing: BTreeMap::new(),
    };
    commit_membership(&stores[leader], change, 410, &voters).await;
    let voting = stores[leader]
        .view()
        .await
        .unwrap()
        .committed
        .revision
        .unwrap();
    wait_applied(&stores, voting.index).await;
    assert!(!reports_from_its_store(&own, node.actor()).await);

    drop(own);
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}

/// A three-voter installation with ordinary renewal and protected failover
/// admits c4 as a learner. c4 then stages its replica the way
/// `serve --stage-join` does, once contacting a follower first and once the
/// leader first. The store lets no voter relay a report for a replication
/// member, so a follower used to refuse the contact and staging never
/// finished. Either voter now returns only the committed trust that admits
/// c4, with a renewed certificate, and neither writes a report for it.
#[tokio::test]
async fn staged_learner_takes_its_admission_from_a_follower_or_the_leader() {
    let _cluster = CLUSTER.lock().await;
    let (mut voters, stores, _network, checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::LeaseAware(LossVoters::with_failover(true)),
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let leader = elected(&voters, &stores, None).await;
    let follower = (leader + 1) % voters.len();
    let other = (leader + 2) % voters.len();
    let address = voters.iter().map(TestVoter::address).collect::<Vec<_>>();

    // c4 enrols as a host with the control role, as the lab's spare does.
    let c4 = TestVoter::new(90, private_scratch()).await;
    enrol_voter(&stores[leader], operator, &voters[0], &c4, 3).await;
    let certificate = voters[0].ca.issue(c4.subject, &c4.leaf_key, 600).unwrap();
    let state = staged_directory(c4.directory.path(), c4.directory.path());
    let staged = MemberState::enrolled_fixture(
        &state,
        &c4.leaf_key,
        certificate.clone(),
        &checkpoint,
        vec![address[follower], address[leader], address[other]],
    );
    let bind = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let request = BootstrapReplica::learner_request(&state, bind, vec![c4.address()]).unwrap();
    let change: MembershipChange = serde_json::from_value(request).unwrap();
    commit_membership(&stores[leader], change, 400, &voters).await;

    // The same enrolled node, staged from a copy that contacts the leader first.
    let copy_parent = private_scratch();
    let copy = staged_directory(copy_parent.path(), &state);
    let leader_first = MemberState::enrolled_fixture(
        &copy,
        &c4.leaf_key,
        certificate.clone(),
        &checkpoint,
        vec![address[leader], address[follower], address[other]],
    );

    let servers = voters
        .iter_mut()
        .zip(&stores)
        .map(|(voter, store)| voter.serve_with(store.clone(), OrdinaryRenewal::LeaseAware))
        .collect::<Vec<_>>();
    for (directory, member, first) in [
        (state.as_path(), staged, "follower"),
        (copy.as_path(), leader_first, "leader"),
    ] {
        let replica = tokio::time::timeout(
            DEADLINE * 2,
            BootstrapReplica::prepare_learner(
                directory,
                &directory.join("store/store.sqlite3"),
                Some(bind),
                member,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("staging through the {first} first did not finish"))
        .unwrap_or_else(|error| panic!("staging through the {first} first failed: {error}"));
        drop(replica);
        let saved = MemberState::read(directory).unwrap().unwrap();
        let (pinned, renewed) = saved.pins();
        let pinned = pinned.unwrap();
        assert_eq!(
            pinned
                .peers
                .get(&c4.subject.node_id)
                .map(|peer| peer.identity),
            Some(c4.subject.replication_identity()),
            "staging through the {first} first did not pin the admission"
        );
        assert!(pinned.position.index > checkpoint.position.index);
        assert_ne!(
            renewed.unwrap().certificate,
            certificate.certificate,
            "staging through the {first} first did not renew the certificate"
        );
    }
    for store in &stores {
        assert_eq!(
            reported(store, c4.subject).await,
            (false, false),
            "a voter wrote a report for the staged learner"
        );
    }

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
