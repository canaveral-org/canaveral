use super::*;
use crate::node_enrolment::member::{MemberState, poll_client};
use canaverald::client_stream::{Answer, Offer, OpenFailure, Relay};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The real listener and a host's own certificate on both ends of the
/// connection that ends up carrying a client's bytes.
#[tokio::test]
async fn a_client_connection_reaches_only_the_dedicated_host_it_is_for() {
    tokio::time::timeout(Duration::from_secs(60), client_connection())
        .await
        .expect("the client connection hung");
}

async fn client_connection() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        checkpoint,
        operator,
        ..
    } = RenewalFixture::start_with(CompactionOptions::default(), None, false).await;
    let endpoint = listener.local_addr().unwrap();
    let relay = Arc::<Relay>::default();
    let (stop, receiver) = tokio::sync::watch::channel(());
    let server = {
        let listener = Listener {
            socket: Some(listener),
            replicated: true,
            renewal: OrdinaryRenewal::FixedEpoch,
            test_renewal_lane: Some(Arc::new(renewal::Lane::new(OrdinaryRenewal::FixedEpoch))),
            clients: Arc::clone(&relay),
            ..Listener::new(None)
        };
        let (store, path) = (store.clone(), directory.path().to_owned());
        let signal = Some(ChangeSignal::default());
        tokio::spawn(async move {
            listen(listener, store, &path, true, 600, signal, receiver).await;
        })
    };
    let inventory = NodeInventory {
        platform: HostPlatform::Linux,
        architecture: "aarch64".into(),
        logical_cpus: 2,
        memory_bytes: 1 << 30,
        gpu_memory_bytes: None,
        reported_at: 1,
        disk: None,
        os_name: None,
        os_version: None,
        virtualisation: None,
        health: None,
        features: Default::default(),
    };
    let (key, host) = tests::enrol_host(
        &store,
        operator,
        &inventory,
        endpoint,
        std::slice::from_ref(&authority.certificate),
        [21; 32],
        (HostRole::Container, None),
    )
    .await;
    let subject = host.subject;
    let home = tempfile::tempdir().unwrap();
    let state = MemberState::enrolled_fixture(home.path(), &key, host, &checkpoint, vec![endpoint]);
    let organisation_id = Uuid::from_u128(91);
    let offer = |organisation_id, node| Offer {
        work: PermanentWork {
            object: Object {
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id,
                        project_id: Uuid::from_u128(92),
                    },
                    resource_kind: PermanentKind::Service,
                },
                id: Uuid::from_u128(93),
            },
            replica: 0,
            permit: ReportPermit {
                id: 1,
                reservation_revision: Some(1),
                protection: PermanentProtection::Local,
                node,
                generation: 1,
            },
        },
        door: ClientDoor::Port(8080),
    };
    let own = offer(organisation_id, subject.actor());

    // A host that serves no organisation gets no work.
    {
        let waiting = relay.open(own);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(waiting.as_mut()).is_pending());
        assert!(poll_client(&state, subject, &key).await.is_err());
        assert!(futures_util::poll!(waiting.as_mut()).is_pending());
    }

    let version = fixture_node(&store, subject.node_id).await.version;
    for (mutation, if_match) in [
        (
            Mutation::CreateOrganisation {
                organisation_id,
                name: "Client fixture".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
            None,
        ),
        (
            Mutation::ConfigureNode {
                node: subject.actor(),
                name: None,
                roles: None,
                budgets: Some(NodeBudgets::default()),
                tenancy: Some(NodeTenancy::Dedicated { organisation_id }),
            },
            Some(version),
        ),
    ] {
        let applied = settle(
            &store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                if_match,
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
                }),
                mutation,
            }),
        )
        .await;
        assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    }

    // The same offer now arrives, and the connection carries its bytes.
    let (tunnel, mut host) = tokio::join!(relay.open(own), async {
        let (received, mut stream) = poll_client(&state, subject, &key).await.unwrap().unwrap();
        assert_eq!(received, own);
        write_frame(&mut stream, &Answer::Ready, REPLY_LIMIT)
            .await
            .unwrap();
        // The service may speak first, right behind the answer.
        stream.write_all(b"welcome").await.unwrap();
        stream.flush().await.unwrap();
        stream
    });
    let mut tunnel = tunnel.unwrap();
    tunnel.write_all(b"hello").await.unwrap();
    tunnel.shutdown().await.unwrap();
    let mut request = Vec::new();
    host.read_to_end(&mut request).await.unwrap();
    assert_eq!(request, b"hello");
    host.write_all(b" back").await.unwrap();
    host.shutdown().await.unwrap();
    let mut answer = Vec::new();
    tunnel.read_to_end(&mut answer).await.unwrap();
    assert_eq!(answer, b"welcome back");

    // A copy that does not accept is told apart from a host that is away.
    let (refused, ()) = tokio::join!(relay.open(own), async {
        let (_, mut stream) = poll_client(&state, subject, &key).await.unwrap().unwrap();
        write_frame(&mut stream, &Answer::Refused, REPLY_LIMIT)
            .await
            .unwrap();
    });
    assert_eq!(refused.err(), Some(OpenFailure::Refused));

    // Work of an organisation that this host does not serve never leaves
    // control, and neither does work of the machine's earlier membership.
    let foreign = relay.open(offer(Uuid::from_u128(94), subject.actor()));
    let (foreign, polled) = tokio::join!(foreign, poll_client(&state, subject, &key));
    assert_eq!(foreign.err(), Some(OpenFailure::Unreachable));
    assert!(polled.unwrap().is_none());
    let earlier = NodeActor {
        incarnation: subject.incarnation + 1,
        ..subject.actor()
    };
    let other = relay.open(offer(organisation_id, earlier));
    let (other, polled) = tokio::join!(other, poll_client(&state, subject, &key));
    assert_eq!(other.err(), Some(OpenFailure::Unreachable));
    assert!(polled.unwrap().is_none());

    drop(stop);
    server.await.unwrap();
}
