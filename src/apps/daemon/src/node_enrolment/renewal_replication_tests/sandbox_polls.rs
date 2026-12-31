use super::*;
use crate::node_enrolment::{
    microvm,
    microvm_agents::{AgentRequest, MicroVms},
};
use canaverald::TargetConnector;

#[tokio::test]
async fn a_healthy_follower_cannot_schedule_sandboxes() {
    let _cluster = CLUSTER.lock().await;
    let (voters, stores, _network, _, _) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let leader = elected(&voters, &stores, None).await;
    let follower = (leader + 1) % voters.len();
    // The clock is available through the follower. Only the scheduler's
    // local leadership check should refuse this step.
    assert!(
        canaverald::control_features::require_ephemeral_clock(&stores[follower])
            .await
            .is_ok()
    );
    crate::microvm_scheduler::tests::check_follower(
        &stores[follower],
        voters[follower].subject.actor(),
    )
    .await;
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_sandbox_worker_with_a_follower_first_offers_to_every_control() {
    let _cluster = CLUSTER.lock().await;
    let (mut voters, stores, network, checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let leader = elected(&voters, &stores, None).await;
    let follower = (leader + 1) % voters.len();
    let mut endpoints: Vec<_> = voters.iter().map(TestVoter::address).collect();
    let mut servers: Vec<_> = voters
        .iter_mut()
        .zip(&stores)
        .map(|(voter, store)| {
            let microvms = Arc::<MicroVms>::default();
            let listener = Listener {
                socket: voter.listener.take(),
                replicated: true,
                microvms: microvms.clone(),
                ..Listener::new(None)
            };
            let (stop, receiver) = tokio::sync::watch::channel(());
            let directory = voter.directory.path().to_owned();
            let store = store.clone();
            let task = tokio::spawn(async move {
                listen(listener, store, &directory, true, 600, None, receiver).await;
            });
            (microvms, stop, task)
        })
        .collect();
    let inventory = NodeInventory {
        platform: HostPlatform::Linux,
        architecture: "aarch64".into(),
        logical_cpus: 2,
        memory_bytes: 1 << 30,
        gpu_memory_bytes: None,
        reported_at: 1,
        disk: Some(DiskInventory {
            total_bytes: 8 << 30,
            available_bytes: 8 << 30,
        }),
        os_name: None,
        os_version: None,
        virtualisation: None,
        health: None,
        features: Default::default(),
    };
    let (key, worker) = tests::enrol_host(
        &stores[leader],
        operator,
        &inventory,
        endpoints[leader],
        &checkpoint.authorities.values().cloned().collect::<Vec<_>>(),
        [33; 32],
        (HostRole::Vm, None),
    )
    .await;
    let through = stores[leader].leader_barrier().await.unwrap().through.index;
    wait_applied(&stores, through).await;
    let follower_endpoint = endpoints[follower];
    let old_endpoint = endpoints[leader];
    let identities: Vec<_> = voters.iter().map(|voter| voter.subject.actor()).collect();
    endpoints.swap(0, follower);
    let subject = worker.subject;
    let home = private_scratch();
    let member = MemberState::enrolled_fixture(
        home.path(),
        &key,
        worker.clone(),
        &checkpoint,
        endpoints.clone(),
    );
    let project = ProjectScope {
        organisation_id: Uuid::new_v4(),
        project_id: Uuid::new_v4(),
    };
    let resources = Resources {
        cpu_millicores: 1000,
        memory_bytes: 256 << 20,
        disk_bytes: 128 << 20,
        gpu_memory_bytes: 0,
    };
    let worker_version =
        super::super::renewal_tests::fixture_node(&stores[leader], subject.node_id)
            .await
            .version;
    for (mutation, if_match) in [
        (
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Sandboxes".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
            None,
        ),
        (
            Mutation::CreateProject {
                project,
                name: "Environments".into(),
                first_owner_id: Uuid::new_v4(),
            },
            None,
        ),
        (
            Mutation::ConfigureNode {
                node: subject.actor(),
                name: None,
                roles: None,
                budgets: Some(NodeBudgets {
                    ephemeral: resources,
                    ..NodeBudgets::default()
                }),
                tenancy: None,
            },
            Some(worker_version),
        ),
    ] {
        change(&stores[follower], operator, mutation, if_match).await;
    }
    let image = EphemeralImage {
        project: Some(project),
        architecture: inventory.architecture,
        name: "small".into(),
    };
    let offer = microvm::Capacity {
        vcpus: 1,
        memory_mib: 256,
        images: [image.clone()].into(),
    };
    let mut poller = microvm::Polls::default();
    let request = |reports| Request::MicroVmV1 {
        poll: microvm::Poll {
            capacity: Some(offer.clone()),
            reports,
        },
    };
    let (tickets, mut received) = tokio::sync::mpsc::unbounded_channel();
    let asked = move |endpoint, agents: Vec<AgentRequest>| {
        for agent in agents {
            let _ = tickets.send((endpoint, agent));
        }
    };
    let poll = async |poller: &mut microvm::Polls, reports, phase: &str| {
        let member = member.clone();
        let request = request(reports);
        poller
            .exchange(member, subject, request, || Ok(()), asked.clone())
            .await
            .unwrap_or_else(|error| panic!("{phase}: {error:?}"))
            .0
    };
    let spec = EphemeralSpec {
        kind: EphemeralKind::LinuxSandbox,
        image: image.name.clone(),
        image_source: ImageSource::Installation,
        architecture: image.architecture.clone(),
        workload_kind: WorkloadKind::General,
        resources,
        duration_seconds: 300,
        access: Default::default(),
        priority: 1,
        level: None,
        preemptible: false,
        pause_at_end: false,
        queue_deadline: now() + 300,
    };
    let first = Uuid::new_v4();
    change(
        &stores[follower],
        operator,
        Mutation::SubmitEphemeral {
            project,
            request_id: first,
            spec: spec.clone(),
        },
        None,
    )
    .await;

    tokio::time::timeout(SETTLE_LIMIT, async {
        while !servers
            .iter()
            .all(|(microvms, _, _)| microvms.reaches(subject.actor()))
        {
            let _ = poller
                .exchange(
                    member.clone(),
                    subject,
                    request(vec![]),
                    || Ok(()),
                    asked.clone(),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the worker did not contact every control");
    for (store, (microvms, _, _)) in stores.iter().zip(&servers) {
        let choices = read(
            store,
            operator,
            QueryKind::EphemeralChoices {
                project,
                offers: microvms.offers.current(),
            },
        )
        .await;
        let View::EphemeralChoices(choices) = choices else {
            panic!("no choices: {choices:?}");
        };
        assert!(choices.iter().any(|choice| choice.image == image.name));
    }
    let mut schedulers = tokio::task::JoinSet::new();
    for ((microvms, _, _), (store, controller)) in
        servers.iter().zip(stores.iter().zip(&identities))
    {
        let (offers, store, controller) = (microvms.offers.clone(), store.clone(), *controller);
        schedulers.spawn(async move {
            crate::microvm_scheduler::run(&store, controller, true, &offers, None).await;
        });
    }
    let admitted = tokio::time::timeout(SETTLE_LIMIT, async {
        loop {
            let reply = poll(&mut poller, vec![], "waiting for admission").await;
            if let Some(lease) = reply.leases.into_iter().find(|lease| lease.id == first) {
                break lease;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("the leader did not admit the worker's request");
    assert_eq!(admitted.state, EphemeralState::Admitted);
    let lease = admitted.lease.unwrap();
    let report = microvm::Report {
        project,
        request_id: first,
        generation: admitted.generation,
        lease_id: lease.id,
        outcome: microvm::LeaseOutcome::Ready,
        report_id: Some(Uuid::new_v4()),
        startup_millis: Some(352),
        admitted_at: Some(lease.admitted_at),
    };
    let ready = poll(&mut poller, vec![report], "reporting the first start")
        .await
        .leases
        .remove(0);
    assert_eq!(ready.state, EphemeralState::Ready);
    change(
        &stores[follower],
        operator,
        Mutation::PauseEphemeral {
            project,
            request_id: first,
            generation: ready.generation,
        },
        None,
    )
    .await;
    let paused = microvm::Report {
        outcome: microvm::LeaseOutcome::Paused,
        report_id: Some(Uuid::new_v4()),
        startup_millis: None,
        admitted_at: None,
        ..report
    };
    let lease = poll(&mut poller, vec![paused], "reporting the pause")
        .await
        .leases
        .remove(0);
    assert_eq!(lease.state, EphemeralState::Paused);
    change(
        &stores[follower],
        operator,
        Mutation::ResumeEphemeral {
            project,
            request_id: first,
            generation: lease.generation,
        },
        None,
    )
    .await;
    let resumed = tokio::time::timeout(SETTLE_LIMIT, async {
        loop {
            let request = poll(&mut poller, vec![], "waiting for readmission")
                .await
                .leases
                .remove(0);
            if request.state == EphemeralState::Admitted {
                break request.lease.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("the leader did not readmit the paused lease");
    let report = microvm::Report {
        report_id: Some(Uuid::new_v4()),
        admitted_at: Some(resumed.admitted_at),
        ..report
    };
    let ready = poll(&mut poller, vec![report], "reporting the resumed start")
        .await
        .leases
        .remove(0);
    assert_eq!(ready.state, EphemeralState::Ready);
    let retried = poll(&mut poller, vec![paused], "replaying the earlier pause")
        .await
        .leases
        .remove(0);
    assert_eq!(
        retried, ready,
        "retrying a pause must preserve the resumed lease"
    );
    let lease = ready.lease.unwrap();
    let waiting = Uuid::new_v4();
    change(
        &stores[follower],
        operator,
        Mutation::SubmitEphemeral {
            project,
            request_id: waiting,
            spec,
        },
        None,
    )
    .await;
    for (store, (microvms, _, _)) in stores.iter().zip(&servers) {
        let View::EphemeralPlacement(explanation) = read(
            store,
            operator,
            QueryKind::ExplainEphemeral {
                project,
                request_id: waiting,
                offers: microvms.offers.for_explanation(),
            },
        )
        .await
        else {
            panic!("the control did not explain the waiting request");
        };
        assert!(!explanation.fits);
        assert_eq!(explanation.reason, Some(ErrorCode::Unavailable));
    }

    // The service on a follower must get its own ticket back, even when
    // the reply used for lease actions came from elsewhere.
    let mut agent = servers[follower].0.connect(LeaseTarget {
        node: subject.actor(),
        scope: LeaseScope {
            project,
            request_id: first,
            lease_id: lease.id,
        },
    });
    assert!(futures_util::poll!(&mut agent).is_pending());
    tokio::time::timeout(SETTLE_LIMIT, async {
        let ticket = loop {
            let _ = poller
                .exchange(
                    member.clone(),
                    subject,
                    request(vec![]),
                    || Ok(()),
                    asked.clone(),
                )
                .await;
            if let Ok(ticket) = received.try_recv() {
                break ticket;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(ticket.0, follower_endpoint);
        assert_eq!(ticket.1.lease_id, lease.id);
        let mut guest = member::connect_as(&member, subject, std::slice::from_ref(&ticket.0))
            .await
            .unwrap();
        write_frame(
            &mut guest,
            &Request::MicroVmAgentV1 {
                ticket: ticket.1.ticket,
            },
            REQUEST_LIMIT,
        )
        .await
        .unwrap();
        let reply: Reply = read_frame(&mut guest, REPLY_LIMIT).await.unwrap();
        assert!(matches!(reply, Reply::MicroVmAgentV1 {}));
        // The guest-agent stream starts with its generation after enrolment.
        guest.write_u64(1).await.unwrap();
        guest.flush().await.unwrap();
        assert_eq!(agent.await.unwrap().generation.get(), 1);
    })
    .await
    .expect("the follower did not connect to the guest");

    // Leave the former leader's listener reachable, with a stale snapshot.
    for (index, voter) in voters.iter().enumerate() {
        if index != leader {
            network.cut(voter.subject.node_id, identities[leader].node_id, true);
            network.cut(identities[leader].node_id, voter.subject.node_id, true);
        }
    }
    let successor = elected(&voters, &stores, Some(leader)).await;
    let renewed = change(
        &stores[successor],
        operator,
        Mutation::RenewEphemeral {
            project,
            request_id: first,
            generation: ready.generation,
            deadline: lease.deadline + 30,
        },
        None,
    )
    .await;
    let Applied::Resource(Resource::Ephemeral(renewed)) = renewed else {
        panic!("renewal did not apply: {renewed:?}");
    };
    let stale = microvm::Polls::default();
    let (stale, fresh) = tokio::join!(
        async {
            let mut stale = stale;
            stale
                .exchange(
                    member.only_at(old_endpoint),
                    subject,
                    request(vec![]),
                    || Ok(()),
                    asked.clone(),
                )
                .await
        },
        async {
            let answer = tokio::time::timeout(
                Duration::from_secs(3),
                poll(&mut poller, vec![report], "reporting through the successor"),
            )
            .await
            .expect("the stale voter delayed healthy polling");
            answer
                .leases
                .into_iter()
                .find(|lease| lease.id == first)
                .unwrap()
        },
    );
    assert!(stale.is_err(), "an isolated voter answered with old leases");
    assert_eq!(
        fresh, *renewed,
        "a retried report must preserve the same ready lease and deadline"
    );

    let successor_offers = servers[successor].0.offers.clone();
    let (microvms, stopped, task) = servers.swap_remove(leader);
    drop(microvms);
    stopped.send(()).unwrap();
    task.await.unwrap();
    // The worker can list the dead endpoint first and still refresh the new
    // leader's offer, while keeping the same lease and its renewed deadline.
    endpoints.retain(|endpoint| *endpoint != old_endpoint);
    endpoints.insert(0, old_endpoint);
    let reordered = private_scratch();
    let member =
        MemberState::enrolled_fixture(reordered.path(), &key, worker, &checkpoint, endpoints);
    successor_offers.withdraw(subject.node_id);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let (answer, ()) = poller
                .exchange(
                    member.clone(),
                    subject,
                    request(vec![]),
                    || Ok(()),
                    asked.clone(),
                )
                .await
                .unwrap();
            assert_eq!(answer.leases.as_slice(), std::slice::from_ref(&fresh));
            if successor_offers
                .current()
                .iter()
                .any(|offer| offer.images.contains(&image))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the worker did not refresh its offer with the new leader");
    schedulers.shutdown().await;
    for (_, stop, task) in servers {
        stop.send(()).unwrap();
        task.await.unwrap();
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

async fn read(store: &SqliteStore, actor: Actor, kind: QueryKind) -> View {
    store
        .read(Query { actor, kind, at: 0 })
        .await
        .unwrap()
        .unwrap()
        .value
}

async fn change(
    store: &SqliteStore,
    actor: Actor,
    mutation: Mutation,
    if_match: Option<u64>,
) -> Applied {
    let id = Uuid::new_v4();
    let Outcome::V1(applied) = store
        .propose(Command::V2(CommandV2 {
            actor,
            at: now(),
            if_match,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            mutation,
        }))
        .await
        .unwrap();
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    applied
}
