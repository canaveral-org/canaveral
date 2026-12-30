//! Moves of a volume to another node, over HTTP and from the command line.

use super::*;

const SIZE: u64 = 4096;

/// The operations that these tests check, in the order of `requests` below.
pub(super) const OPERATIONS: &[&str] = &[
    "previewVolumeMove",
    "startVolumeMove",
    "removeVolumeMoveCopy",
    "cancelVolumeMove",
];

fn boot(elapsed_nanos: u64) -> PlacementTime {
    PlacementTime {
        boot: id(9070),
        elapsed_nanos,
    }
}

/// A volume on one of two worker nodes that could both hold it.
struct Pair {
    control: NodeActor,
    from: NodeActor,
    to: NodeActor,
    volume: Object,
}

impl Pair {
    async fn build(f: &Fixture) -> Self {
        let local = volume_matrix_node(f, f.node).await;
        let control = NodeActor {
            node_id: f.node,
            incarnation: local.cluster.incarnation,
        };
        let pair = Self {
            control,
            from: worker(f, &local, 9061, "BwcH").await,
            to: worker(f, &local, 9062, "CAgI").await,
            volume: volume_object(f.project, id(9063)),
        };
        let object = pair.volume;
        let created = proposal(
            &f.s,
            session_actor(f.auth("project_admin")),
            Mutation::CreateVolume {
                manager: PermanentManager::Direct,
                snapshot_id: None,
                object,
                spec: VolumeSpec {
                    name: "moving".into(),
                    size_bytes: SIZE,
                    placement: VolumePlacement::Local {
                        node_id: pair.from.node_id,
                    },
                },
            },
            None,
            time(),
        )
        .await;
        let Applied::Resource(Resource::Volume(volume)) = created else {
            panic!("volume was not created")
        };
        let ledger = volume_matrix_node(f, pair.from.node_id).await;
        proposal(
            &f.s,
            Actor::Node(control),
            Mutation::AllocateVolume {
                object,
                copy_id: id(9064),
                node: pair.from,
                expected_ledger: ledger.cluster.ledger_revision,
            },
            Some(volume.version),
            time(),
        )
        .await;
        pair.provision(f, pair.from).await;
        pair
    }

    /// Both nodes are on the cluster network for the next five seconds.
    async fn reachable(&self, f: &Fixture) {
        for node in [self.from, self.to] {
            let identity_revision = volume_matrix_node(f, node.node_id)
                .await
                .cluster
                .identity
                .revision;
            let View::Clock(clock) = self.read(f, Actor::Internal, QueryKind::Clock).await else {
                panic!("missing cluster clock")
            };
            proposal(
                &f.s,
                Actor::Internal,
                Mutation::RemotePlacement {
                    controller: self.control,
                    time: boot(1),
                    action: Box::new(RemotePlacement::AttestMesh {
                        node,
                        identity_revision,
                        expires_at: clock + 5,
                        observed: boot(1),
                    }),
                    secret_files: true,
                    service_steps: true,
                },
                None,
                time(),
            )
            .await;
        }
    }

    async fn read(&self, f: &Fixture, actor: Actor, kind: QueryKind) -> View {
        let query = Query {
            actor,
            at: time(),
            kind,
        };
        f.s.read(query).await.unwrap().unwrap().value
    }

    async fn copy(&self, f: &Fixture, node: NodeActor) -> (Volume, VolumeCopy) {
        let object = self.volume;
        let query = QueryKind::VolumeCopy { object };
        match self.read(f, Actor::Node(node), query).await {
            View::VolumeCopy {
                volume,
                copy: Some(copy),
            } => (*volume, *copy),
            _ => panic!("the node has no copy"),
        }
    }

    async fn node(&self, f: &Fixture, node: NodeActor, mutation: Mutation) -> Applied {
        proposal(&f.s, Actor::Node(node), mutation, None, time()).await
    }

    async fn provision(&self, f: &Fixture, node: NodeActor) {
        let object = self.volume;
        let (volume, copy) = self.copy(f, node).await;
        let begin = Mutation::BeginVolumeOperation {
            object,
            copy_id: copy.id,
            generation: volume.generation,
            epoch: copy.epoch,
            operation: VolumeOperation::Provision,
        };
        let Applied::VolumeDispatch(dispatch) = self.node(f, node, begin).await else {
            panic!("the node may not make its copy")
        };
        let report = VolumeReport {
            operation_id: dispatch.operation_id,
            copy_id: copy.id,
            generation: dispatch.generation,
            epoch: dispatch.epoch,
            sequence: 1,
            consumer: None,
            event: VolumeEvent::Provisioned { size_bytes: SIZE },
        };
        self.node(f, node, Mutation::ReportVolume { object, report })
            .await;
    }

    /// Both nodes and the controller do their part of move `id`.
    async fn finish(&self, f: &Fixture, id: Uuid) {
        let object = self.volume;
        let digest = Fingerprint::of(b"content");
        let report = |report| Mutation::ReportVolumeMove { object, id, report };
        self.provision(f, self.to).await;
        for word in [
            VolumeMoveReport::Access { digest },
            VolumeMoveReport::FirstCopied {
                sent_bytes: SIZE,
                seconds: 2,
            },
        ] {
            self.node(f, self.to, report(word)).await;
        }
        self.reachable(f).await;
        let give_up = false;
        let advance = Mutation::AdvanceVolumeMove {
            object,
            id,
            give_up,
        };
        self.node(f, self.control, advance).await;
        let epoch = self.copy(f, self.from).await.1.epoch;
        let proof = VolumeMoveProof { epoch, digest };
        self.node(f, self.from, report(VolumeMoveReport::Sent { proof }))
            .await;
        self.node(f, self.to, report(VolumeMoveReport::Received { digest }))
            .await;
    }
}

async fn worker(f: &Fixture, local: &Node, number: u128, key: &str) -> NodeActor {
    let control = NodeActor {
        node_id: f.node,
        incarnation: local.cluster.incarnation,
    };
    let ca = local.cluster.control_ca.as_ref().unwrap();
    let issuer = ControlCaIssuer {
        node_id: f.node,
        ca_fingerprint: ca.fingerprint().to_owned(),
    };
    let host = NodeActor {
        node_id: id(number),
        incarnation: 1,
    };
    let token = verifier(CredentialKind::Join, &credential(CredentialKind::Join));
    let host_roles = BTreeSet::from([HostRole::Volume, HostRole::Container]);
    proposal(
        &f.s,
        f.operator,
        Mutation::CreateJoinToken {
            id: id(number + 100),
            verifier: token,
            ttl_seconds: None,
            name: None,
            roles: Some(NodeRoles {
                control: false,
                host: host_roles,
            }),
        },
        None,
        time(),
    )
    .await;
    proposal(
        &f.s,
        Actor::Join(token),
        Mutation::EnrolNode {
            node_id: host.node_id,
            previous_incarnation: None,
            name: format!("Worker {number}"),
            inventory: NodeInventory {
                features: [VOLUME_MOVE_FEATURE.to_owned()].into(),
                platform: HostPlatform::Linux,
                disk: Some(DiskInventory {
                    total_bytes: 4 * SIZE,
                    available_bytes: 4 * SIZE,
                }),
                ..local.inventory.clone()
            },
            mesh_public_key: format!("{}{}=", key.repeat(10), &key[..3]),
            enrolment_public_key: None,
            endpoints: vec![format!("wg://192.0.2.{}:51820", number - 9050)],
        },
        None,
        time(),
    )
    .await;
    let activate = Mutation::ActivateNode {
        node: host,
        certificate_fingerprint: format!("worker-{number}-cert"),
        certificate_issuer: issuer,
        control_ca: None,
    };
    let active = proposal(&f.s, Actor::Node(control), activate, None, time()).await;
    let Applied::Resource(Resource::Node(active)) = active else {
        panic!("worker did not activate")
    };
    let configure = Mutation::ConfigureNode {
        node: host,
        name: None,
        roles: None,
        budgets: Some(NodeBudgets {
            volume_bytes: 2 * SIZE,
            ..Default::default()
        }),
        tenancy: Some(NodeTenancy::Dedicated {
            organisation_id: f.org,
        }),
    };
    proposal(&f.s, f.operator, configure, Some(active.version), time()).await;
    host
}

/// The whole life of a move as a person follows it. A repeated request
/// answers as the first did, and a cancelled move leaves the volume alone.
#[tokio::test]
async fn a_volume_moves_and_its_previous_copy_is_removed_over_http() {
    let f = Fixture::build().await;
    let pair = Pair::build(&f).await;
    let server = f.serve().await;
    let admin = f.auth("project_admin");
    let volume = format!("{}/volumes/{}", f.project_path(), pair.volume.id);
    let get = || async { server.send(Method::GET, &volume, admin, None, None).await };
    let version = |reply: &Reply| reply.json()["version"].as_u64();
    let to = json!({"nodeId":pair.to.node_id,"keepSeconds":60});

    pair.reachable(&f).await;
    let preview = format!("{volume}/move-preview?nodeId={}", pair.to.node_id);
    let preview = server.send(Method::GET, &preview, admin, None, None).await;
    preview.assert_status(200);
    assert_eq!(
        preview.json(),
        json!({"block":null,"sizeBytes":SIZE,"services":[],"copySeconds":1,"downtimeSeconds":31})
    );
    let same = format!("{volume}/move-preview?nodeId={}", pair.from.node_id);
    let same = server.send(Method::GET, &same, admin, None, None).await;
    assert_eq!(same.json()["block"], "same_node");
    let unnamed = format!("{volume}/move-preview");
    server
        .send(Method::GET, &unnamed, admin, None, None)
        .await
        .code(ErrorCode::InvalidRequest);

    // Cancelled before the target knew of its copy: over at once.
    let first = format!("{volume}/moves/{}", id(9071));
    let before = get().await;
    assert!(before.json().get("move").is_none());
    server
        .send(Method::PUT, &first, admin, Some(to.clone()), None)
        .await
        .code(ErrorCode::PreconditionRequired);
    let operation = id(9072);
    let start = || {
        let (to, version) = (Some(to.clone()), version(&before));
        server.send_id(Method::PUT, &first, admin, to, version, operation)
    };
    let started = start().await;
    started.assert_status(200);
    assert_eq!(started.json()["move"]["phase"], "copying");
    assert_eq!(start().await.bytes, started.bytes);
    server
        .send(
            Method::PUT,
            &format!("{volume}/moves/{}", id(9073)),
            admin,
            Some(to.clone()),
            version(&started),
        )
        .await
        .code(ErrorCode::VolumeMoving);
    for _ in 0..2 {
        let cancelled = server.send(Method::DELETE, &first, admin, None, None).await;
        cancelled.assert_status(200);
        assert_eq!(cancelled.json()["move"]["phase"], "ended");
        assert_eq!(cancelled.json()["move"]["failure"], "cancelled");
        assert_eq!(cancelled.json()["spec"], before.json()["spec"]);
    }

    let second = format!("{volume}/moves/{}", id(9074));
    let previous = format!("{second}/previous-copy");
    pair.reachable(&f).await;
    let current = version(&get().await);
    server
        .send(Method::PUT, &second, admin, Some(to), current)
        .await
        .assert_status(200);
    server
        .send(Method::DELETE, &previous, admin, None, None)
        .await
        .code(ErrorCode::VolumeMoving);
    pair.finish(&f, id(9074)).await;
    let moved = get().await.json();
    assert_eq!(
        moved["spec"]["placement"],
        json!({"kind":"local","nodeId":pair.to.node_id})
    );
    assert_eq!(moved["move"]["phase"], "keeping");
    assert_eq!(moved["move"]["moved"], true);
    server
        .send(Method::DELETE, &second, admin, None, None)
        .await
        .code(ErrorCode::VolumeMoveFinished);
    server
        .send(
            Method::DELETE,
            &format!("{previous}?evenIfLast=perhaps"),
            admin,
            None,
            None,
        )
        .await
        .code(ErrorCode::InvalidRequest);
    pair.reachable(&f).await;
    for query in ["", "", "?evenIfLast=true"] {
        let path = format!("{previous}{query}");
        let removing = server.send(Method::DELETE, &path, admin, None, None).await;
        removing.assert_status(200);
        assert_eq!(removing.json()["move"]["phase"], "removing");
    }
    server.stop().await;
}

/// Only who may change the volume may move it, and a stranger learns nothing.
#[tokio::test]
async fn a_volume_move_is_for_those_who_may_change_the_volume() {
    let mut f = Fixture::build().await;
    let pair = Pair::build(&f).await;
    access_table::add_callers(&mut f).await;
    let server = f.serve().await;
    let mut answers = access_table::Answers::new();
    let operations: Vec<_> = OPERATIONS
        .iter()
        .map(|name| {
            let (_, _, operation) = operations()
                .find(|(_, _, operation)| operation["operationId"] == *name)
                .unwrap();
            (operation, &operation["x-authorization"][0])
        })
        .collect();
    let base = format!("{}/volumes", f.project_path());
    let requests = |volume: Uuid, number: u128| {
        let volume = format!("{base}/{volume}");
        let (to, one) = (pair.to.node_id, format!("{volume}/moves/{}", id(number)));
        [
            (Method::GET, format!("{volume}/move-preview?nodeId={to}")),
            (Method::PUT, one.clone()),
            (Method::DELETE, format!("{one}/previous-copy")),
            (Method::DELETE, one),
        ]
    };
    let send = async |actor, method: Method, path: &str, version| {
        let put = method == Method::PUT;
        let body = put.then(|| json!({"nodeId":pair.to.node_id}));
        let version = put.then_some(version);
        server
            .send(method, path, f.auth(actor), body, version)
            .await
    };
    let version = async || {
        let path = format!("{base}/{}", pair.volume.id);
        let reply = send("project_admin", Method::GET, &path, 0).await;
        reply.json()["version"].as_u64().unwrap()
    };
    let actors = f.auth.keys().copied().collect::<Vec<_>>();
    let allowed = ["project_admin", "permanent_key"];
    let before = version().await;
    for actor in actors.iter().filter(|actor| !allowed.contains(actor)) {
        let unknown = requests(id(9999), 9075);
        for ((known, unknown), (operation, policy)) in
            std::iter::zip(requests(pair.volume.id, 9075), unknown).zip(&operations)
        {
            let reply = send(actor, known.0.clone(), &known.1, before).await;
            answers.check(operation, policy, actor, reply.status);
            assert!(
                matches!(reply.status, 401 | 403 | 404),
                "{actor} {} {}",
                known.0,
                known.1
            );
            if *actor == "foreign_organisation_owner" {
                let absent = send(actor, unknown.0, &unknown.1, before).await;
                reply.identical_missing(&absent);
            }
        }
    }
    assert_eq!(version().await, before);
    for (number, actor) in (9076..).zip(allowed) {
        pair.reachable(&f).await;
        let now = version().await;
        for ((method, path), (operation, policy)) in requests(pair.volume.id, number)
            .into_iter()
            .zip(&operations)
        {
            let waits = path.ends_with("previous-copy");
            let previews = method == Method::GET;
            let reply = send(actor, method, &path, now).await;
            if previews {
                // This key can write but not read the project.
                let (told, json) = (actor == "project_admin", reply.json());
                assert_eq!(json.get("sizeBytes").is_some(), told);
                assert_eq!(json.get("services").is_some(), told);
                assert_eq!(json["downtimeSeconds"], 31);
            }
            if waits {
                reply.code(ErrorCode::VolumeMoving);
            } else {
                reply.assert_status(200);
            }
            // Both answers come after the question who may ask.
            answers.check(operation, policy, actor, 200);
        }
    }
    answers.finish();
    server.stop().await;
}

#[tokio::test]
async fn volume_move_cli_previews_moves_and_removes_the_previous_copy() {
    let f = Fixture::build().await;
    let pair = Pair::build(&f).await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let bearer = f.auth("project_admin").0.as_deref().unwrap();
    let token = bearer.strip_prefix("Bearer ").unwrap();
    let saved = json!({"token":token,"origin":server.base});
    private_test_file(&session, &saved.to_string());
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let volume = pair.volume.id.to_string();
    let run = async |tail: &[&str]| {
        let scope = ["volume", "--organisation", &org, "--project", &project];
        let command = [tail[0], &volume];
        cli(
            &server,
            &session,
            &[&scope[..], &command, &tail[1..]].concat(),
        )
        .await
    };
    let node = pair.to.node_id.to_string();
    let (first, second) = (id(9080).to_string(), id(9081).to_string());

    pair.reachable(&f).await;
    let preview = run(&["move-preview", "--node", &node]).await;
    assert_eq!(preview["block"], Value::Null);
    let version = run(&["show"]).await["version"].to_string();
    let start = ["move", "--node", &node, "--version", &version, "--move-id"];
    let started = run(&[&start[..], &[&first]].concat()).await;
    assert_eq!(started["move"]["id"], first);
    assert_eq!(started["move"]["keepSeconds"], VOLUME_MOVE_KEEP_SECONDS);
    let cancelled = run(&["cancel-move", "--move-id", &first]).await;
    assert_eq!(cancelled["move"]["failure"], "cancelled");

    pair.reachable(&f).await;
    let version = cancelled["version"].to_string();
    let start = ["move", "--node", &node, "--version", &version, "--move-id"];
    run(&[&start[..], &[&second, "--keep-seconds", "60"]].concat()).await;
    pair.finish(&f, id(9081)).await;
    let remove = ["remove-previous-copy", "--move-id", &second];
    let removing = run(&[&remove[..], &["--even-if-last"]].concat()).await;
    assert_eq!(removing["move"]["keepSeconds"], 60);
    assert_eq!(removing["move"]["phase"], "removing");
    server.stop().await;
}

/// The contract names every state that a move can be in.
#[test]
fn every_volume_move_state_is_in_the_contract() {
    use VolumeMoveBlock::*;
    use VolumeMoveFailure::*;
    let names = |schema: &str| contract()["components"]["schemas"][schema]["enum"].clone();
    assert_eq!(names("VolumeMovePhase"), json!(VolumeMovePhase::ALL));
    assert_eq!(
        names("VolumeMoveFailure"),
        json!([
            Cancelled,
            SourceFailed,
            TargetFailed,
            TargetFull,
            ChecksumMismatch,
            TimedOut
        ])
    );
    assert_eq!(
        names("VolumeMoveBlock"),
        json!([
            MoveInProgress,
            SnapshotInProgress,
            VolumeNotReady,
            PlacementUnsupported,
            SameNode,
            NodeNotFound,
            NodeUnsuitable,
            NodeUnavailable,
            SourceUnavailable,
            NodeOutdated,
            NodeFull,
            SeveralVolumes,
            ServiceDoesNotFit
        ])
    );
}
