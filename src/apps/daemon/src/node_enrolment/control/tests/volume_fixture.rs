//! Real control transport and private volume engine. The parent test
//! supplies synthetic host inventories and a placement probe.
use super::*;
use crate::remote_placement::{boot_time, submit};
use canaveral_domain::VolumeCondition;
use canaverald::member_volumes::{MemberDisk, MoveNetwork, Moves, Reply, Request};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::sync::Mutex;

pub(in crate::node_enrolment) async fn run(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    target: NodeActor,
    (object, mut spec, images, placement, replicated): (
        Object,
        PermanentSpec,
        ServiceImages,
        VolumePlacement,
        bool,
    ),
    rpc: impl AsyncFn(usize, Uuid, Request) -> Result<Reply, ErrorCode>,
    renew: impl AsyncFn(),
) -> (tempfile::TempDir, Object, Request) {
    let scheduled = placement == VolumePlacement::Scheduled;
    let project = object.collection.project().unwrap();
    let tenant = project.organisation_id;
    let pin = volume_object(project, Uuid::new_v4());
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.containers[0].volumes.push(ServiceVolumeRef {
        id: pin.id,
        destination: Some("/data".into()),
    });
    for mutation in [
        Mutation::CreateVolume {
            snapshot_id: None,
            manager: Default::default(),
            object: pin,
            spec: VolumeSpec {
                name: String::new(),
                size_bytes: 8192,
                placement,
            },
        },
        Mutation::CreatePermanent {
            object,
            spec: Box::new(spec),
            manager: PermanentManager::Direct,
        },
    ] {
        let reply = propose(
            store,
            None,
            operator,
            mutation,
            operation(b"local pin fixture"),
        )
        .await
        .unwrap();
        assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
    }
    submit(
        store,
        replicated,
        controller,
        RemotePlacement::ResolveImages {
            failure: None,
            object,
            generation: 1,
            images: Some(images),
        },
        None,
    )
    .await
    .unwrap();
    let read = async |kind| {
        store
            .read(Query {
                actor: Actor::Node(controller),
                at: 0,
                kind,
            })
            .await
            .unwrap()
            .unwrap()
            .value
    };
    let allocation = if scheduled {
        renew().await;
        let View::VolumeAllocation(Some(plan)) = read(QueryKind::PlanVolume { object: pin }).await
        else {
            panic!("the scheduled fixture did not produce an allocation plan");
        };
        assert_eq!(plan.node, target);
        Some(plan)
    } else {
        None
    };
    let placement = async || {
        let View::ServicePlacement { decision, .. } = read(QueryKind::ServicePlacement {
            object,
            replica: 0,
            time: boot_time().unwrap(),
        })
        .await
        else {
            panic!("expected service placement")
        };
        decision
    };
    assert!(matches!(
        placement().await,
        PlacementDecision::Blocked {
            reason: ErrorCode::VolumeNotReady,
            ..
        }
    ));

    // The other equally capable peer cannot acquire this pin, and neither
    // worker can select a tenant different from its enrolled configuration.
    assert!(
        rpc(1, Uuid::new_v4(), Request::Floors { after: None })
            .await
            .is_err()
    );
    for _ in 0..3 {
        assert!(matches!(
            rpc(0, tenant, Request::Next { after: None }).await.unwrap(),
            Reply::Next {
                work: None,
                next_after: None
            }
        ));
    }
    assert!(matches!(
        read(QueryKind::VolumeCopy { object: pin }).await,
        View::VolumeCopy { copy: None, .. }
    ));

    // The domain fixtures exercise discovery. This fixture starts the
    // scheduled executor from the control's committed allocation.
    if let Some(plan) = allocation {
        let reply = store
            .propose(Command::V2(CommandV2 {
                actor: Actor::Node(controller),
                at: now(),
                operation: operation(b"allocate scheduled fixture copy"),
                if_match: Some(plan.volume_version),
                mutation: Mutation::AllocateVolume {
                    object: pin,
                    copy_id: Uuid::new_v4(),
                    node: plan.node,
                    expected_ledger: plan.ledger_revision,
                },
            }))
            .await
            .unwrap();
        assert!(
            matches!(reply, Outcome::V1(Applied::Resource(_))),
            "{reply:?}"
        );
    }
    #[cfg(target_os = "linux")]
    let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    #[cfg(not(target_os = "linux"))]
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut disk = MemberDisk::new(root.clone());
    let send = async |request| rpc(1, tenant, request).await;
    // Start observing before opening the scheduled disk. Its first work
    // page can already carry the provision. The pin walks its usual cursor.
    if !scheduled {
        disk.step(&send).await.unwrap();
        disk.step(&send).await.unwrap();
    }
    let mut dropped = None;
    for _ in 0..if scheduled { 4 } else { 1 } {
        if scheduled {
            renew().await;
        }
        let result = disk
            .step(async |request| {
                if let Request::Report { .. } = request {
                    dropped = Some(request);
                    return Err(ErrorCode::Unavailable);
                }
                send(request).await
            })
            .await;
        if dropped.is_some() {
            assert_eq!(result, Err(ErrorCode::Unavailable));
            break;
        }
        result.unwrap();
    }
    let lost = dropped.expect("engine completed before the transport cut");
    let View::VolumeCopy {
        copy: Some(copy), ..
    } = read(QueryKind::VolumeCopy { object: pin }).await
    else {
        panic!("missing committed dispatch")
    };
    assert_eq!(copy.node, target);
    assert!(!copy.provisioned);
    assert!(copy.dispatch.is_some());
    assert!(matches!(
        placement().await,
        PlacementDecision::Blocked { .. }
    ));
    // A reply from the other peer, or a stale operation from this one,
    // cannot confirm a copy.
    assert!(rpc(0, tenant, lost.clone()).await.is_err());
    let mut stale = lost.clone();
    if let Request::Report { call, .. } = &mut stale {
        call.epoch += 1;
    }
    assert!(send(stale).await.is_err());
    // A held report does not starve other copies in this pass.
    disk.step(async |request| {
        assert!(matches!(request, Request::Next { after } if after == Some(volume_engine_id(pin))));
        send(request).await
    })
    .await
    .unwrap();
    drop(disk);
    let mut disk = MemberDisk::new(root);
    disk.step(&send).await.unwrap();
    let mut replayed = false;
    disk.step(async |request| {
        if let Request::Report { .. } = request {
            assert_eq!(
                serde_json::to_value(&request).unwrap(),
                serde_json::to_value(&lost).unwrap()
            );
            replayed = true;
        }
        send(request).await
    })
    .await
    .unwrap();
    assert!(replayed);
    assert!(send(lost.clone()).await.is_err()); // no longer outstanding
    let View::VolumeCopy {
        copy: Some(ready), ..
    } = read(QueryKind::VolumeCopy { object: pin }).await
    else {
        panic!("lost allocation")
    };
    assert_eq!(ready.id, copy.id);
    assert_eq!(ready.observed_bytes, Some(8192));
    assert!(ready.dispatch.is_none() && ready.attachment.is_none());
    let decision = placement().await;
    assert!(
        matches!(decision, PlacementDecision::Place { node, .. } if node == target),
        "{decision:?}"
    );
    drop(disk);
    // The same enrolled host cannot replace a confirmed disk by an empty
    // directory. Recovery must check the controller's full floor snapshot.
    let empty = tempfile::tempdir_in(directory.path().parent().unwrap()).unwrap();
    let path = empty.path().canonicalize().unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut replacement = MemberDisk::new(path);
    assert_eq!(
        replacement.step(&send).await,
        Err(ErrorCode::VolumeNotReady)
    );
    (directory, pin, lost)
}

/// Take away the worker's volume budget and drain it. It gets no new volumes,
/// but either one alone must not stop the work on those it holds.
async fn close(store: &SqliteStore, operator: Actor, controller: NodeActor, worker: NodeActor) {
    let host = async || {
        let nodes = cluster(store).await.unwrap().nodes;
        nodes.into_iter().find(|n| n.id == worker.node_id).unwrap()
    };
    let open = host().await;
    let budgets = NodeBudgets {
        volume_bytes: 0,
        ..open.cluster.budgets
    };
    let configure = Mutation::ConfigureNode {
        node: worker,
        name: None,
        roles: None,
        budgets: Some(budgets),
        tenancy: None,
    };
    change(store, operator, Some(open.version), configure).await;
    let drain = Mutation::SetPlacementHold {
        node: worker,
        expected_revision: host().await.cluster.ledger_revision,
        hold: PlacementHold {
            fenced: false,
            draining: true,
        },
    };
    change(store, Actor::Node(controller), None, drain).await;
    let host = host().await.cluster;
    assert!(host.budgets.volume_bytes == 0 && host.placement.draining);
}

async fn change(store: &SqliteStore, actor: Actor, if_match: Option<Version>, mutation: Mutation) {
    let Outcome::V1(applied) = store
        .propose(Command::V2(CommandV2 {
            actor,
            at: now(),
            operation: operation(Uuid::new_v4().as_bytes()),
            if_match,
            mutation,
        }))
        .await
        .unwrap();
    assert!(
        !matches!(
            applied,
            Applied::Rejected(_) | Applied::PermanentVersionConflict { .. }
        ),
        "{applied:?}"
    );
}

/// Delete a volume that a service used and close its host before the host
/// hears about it. `disks` is the root on which `run` provisioned the volume.
pub(super) async fn removal(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    worker: NodeActor,
    (service, pin): (Object, Object),
    disks: &Path,
    rpc: impl AsyncFn(usize, Uuid, Request) -> Result<Reply, ErrorCode>,
) {
    use crate::remote_placement::PlacementReconciler;
    let tenant = pin.collection.project().unwrap().organisation_id;
    let read = async |kind| {
        store
            .read(Query {
                actor: Actor::Node(controller),
                at: 0,
                kind,
            })
            .await
            .unwrap()
            .map(|reply| reply.value)
    };
    let volume = async || read(QueryKind::VolumeCopy { object: pin }).await;
    let used = QueryKind::PermanentExecution {
        object: service,
        replica: 0,
    };
    let Ok(View::PermanentExecution(used)) = read(used).await else {
        panic!("missing service")
    };
    let delete = Mutation::DeletePermanent { object: service };
    change(store, operator, Some(used.resource.version), delete).await;
    let mut reconcile = PlacementReconciler::new(controller);
    for _ in 0..4 {
        reconcile.step(store, false, None, None).await.unwrap();
    }
    let Ok(View::VolumeCopy { volume: held, .. }) = volume().await else {
        panic!("missing volume")
    };
    let delete = Mutation::DeleteVolume { object: pin };
    change(store, operator, Some(held.version), delete).await;
    close(store, operator, controller, worker).await;
    assert!(matches!(
        volume().await,
        Ok(View::VolumeCopy { volume, copy: Some(_) }) if volume.state == VolumeState::Deleting
    ));

    let mut disk = MemberDisk::new(disks.canonicalize().unwrap());
    let send = async |request| rpc(1, tenant, request).await;
    disk.step(&send).await.unwrap(); // open against the floor snapshot
    disk.step(&send).await.unwrap(); // delete and report
    assert_eq!(volume().await.err(), Some(ErrorCode::NotFound));
    disk.step(&send).await.unwrap(); // nothing is left
}

// Model the worker's receipts here to test authority and transport. The
// native executor fixture exercises the actual writer and mount.
pub(in crate::node_enrolment) async fn writer(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    worker: NodeActor,
    (object, closed, replicated): (Object, bool, bool),
    rpc: impl AsyncFn(usize, Uuid, Request) -> Result<Reply, ErrorCode>,
    ready: impl AsyncFn() -> Option<canaveral_domain::PermanentWork>,
) {
    use crate::remote_placement::PlacementReconciler;
    use canaverald::member_volumes::WriterReceipt;
    let tenant = object.collection.project().unwrap().organisation_id;
    let step = |receipt: Option<WriterReceipt>| Request::Writer {
        after: None,
        receipt: receipt.map(Box::new),
    };
    let next = async || {
        let Reply::Writer { job, .. } = rpc(1, tenant, step(None)).await.unwrap() else {
            panic!("missing writer page")
        };
        job.map(|job| job.receipt().unwrap())
    };
    let execution = async || {
        let view = store
            .read(Query {
                actor: Actor::Node(worker),
                at: 0,
                kind: QueryKind::PermanentExecution { object, replica: 0 },
            })
            .await
            .unwrap()
            .unwrap()
            .value;
        let View::PermanentExecution(view) = view else {
            panic!("missing service")
        };
        view
    };
    let mut reconcile = PlacementReconciler::new(controller);
    for _ in 0..6 {
        reconcile.step(store, replicated, None, None).await.unwrap();
    }
    let permit = execution().await.permit.unwrap();
    assert!(ready().await.is_none());
    assert!(matches!(
        rpc(0, tenant, step(None)).await,
        Ok(Reply::Writer { job: None, .. })
    ));
    assert!(rpc(1, Uuid::new_v4(), step(None)).await.is_err());
    assert!(execution().await.granted_volumes.is_empty());
    assert!(next().await.is_none()); // commit the grant
    assert_eq!(execution().await.granted_volumes.len(), 1);
    let attach = next().await.expect("attach");
    assert_eq!(next().await, Some(attach)); // reply lost before the effect
    assert!(rpc(0, tenant, step(Some(attach))).await.is_err());
    let mut changed = serde_json::to_value(attach).unwrap();
    changed["epoch"] = serde_json::json!(0);
    let stale = serde_json::from_value(changed).unwrap();
    assert!(rpc(1, tenant, step(Some(stale))).await.is_err());
    assert!(ready().await.is_none());
    assert!(matches!(
        rpc(1, tenant, step(Some(attach))).await,
        Ok(Reply::Reported)
    ));
    assert!(rpc(1, tenant, step(Some(attach))).await.is_err());
    assert_eq!(ready().await.unwrap().permit, permit);
    assert!(next().await.is_none());
    // Only the node that has the volume mounted can say how full it is. The
    // requests of this test nearly reach the limit of a node, so ask once.
    let used = canaveral_domain::VolumeUsage {
        total_bytes: 1000,
        used_bytes: 950,
        available_bytes: 50,
    };
    let names = serde_json::to_value(attach).unwrap();
    let usage = || -> Request {
        serde_json::from_value(serde_json::json!({ "kind": "usage", "report": {
            "volume": names["volume"], "copy": names["copy"], "epoch": names["epoch"],
            "usage": used,
        }}))
        .unwrap()
    };
    assert!(rpc(0, tenant, usage()).await.is_err());
    assert!(matches!(rpc(1, tenant, usage()).await, Ok(Reply::Reported)));
    let service = execution().await.resource;
    let id = service.spec.volume_ids().into_iter().next().unwrap();
    let pin = canaveral_domain::volume_object(service.project, id);
    let volume = async || {
        let kind = QueryKind::VolumeCopy { object: pin };
        let actor = Actor::Node(worker);
        let query = Query { actor, at: 0, kind };
        match store.read(query).await.unwrap().unwrap().value {
            View::VolumeCopy { volume, .. } => *volume,
            _ => panic!("missing volume"),
        }
    };
    let told = volume().await;
    assert_eq!(told.usage, Some(used));
    assert!(told.conditions.contains(&VolumeCondition::NearlyFull));
    if closed {
        close(store, operator, controller, worker).await;
    } else {
        // The rest of this test needs a new share of the requests of a node.
        tokio::time::sleep(crate::node_enrolment::MIN_HEARTBEAT).await;
        // By now the node has to show again that it is there.
        assert_eq!(ready().await.unwrap().permit, permit);
        // Its host has no room to grow it now, and has it a moment later.
        let grow = Mutation::EditVolume {
            object: pin,
            name: None,
            size_bytes: Some(16384),
            manager: Default::default(),
        };
        change(store, operator, Some(told.version), grow).await;
        let grow = next().await.expect("grow");
        let mut full = serde_json::to_value(grow).unwrap();
        full["no_room"] = serde_json::json!(true);
        let full = serde_json::from_value(full).unwrap();
        let reply = rpc(1, tenant, step(Some(full))).await;
        assert!(matches!(reply, Ok(Reply::Reported)), "{reply:?}");
        let waits = volume().await.conditions;
        assert!(waits.contains(&VolumeCondition::NodeFull));
        assert!(waits.contains(&VolumeCondition::GrowthPending));
        let reply = rpc(1, tenant, step(Some(grow))).await;
        assert!(matches!(reply, Ok(Reply::Reported)), "{reply:?}");
        assert_eq!(volume().await.conditions, [VolumeCondition::NearlyFull]);
    }
    let version = execution().await.resource.version;
    let result = store
        .propose(Command::V2(CommandV2 {
            actor: operator,
            at: now(),
            operation: operation(b"withdraw writer fixture"),
            if_match: Some(version),
            mutation: Mutation::DeletePermanent { object },
        }))
        .await
        .unwrap();
    assert!(matches!(result, Outcome::V1(Applied::Resource(_))));
    assert!(next().await.is_none()); // deletion alone does not prove a stop
    submit(
        store,
        replicated,
        controller,
        RemotePlacement::Offer {
            object,
            replica: 0,
            generation: 1,
            node: permit.node,
        },
        None,
    )
    .await
    .unwrap();
    let detach = next().await.expect("detach after confirmed withdrawal");
    assert_ne!(attach, detach);
    assert!(rpc(1, tenant, step(Some(attach))).await.is_err());
    let mut changed = serde_json::to_value(detach).unwrap();
    changed["proof"] = serde_json::json!(Uuid::new_v4());
    assert!(
        rpc(
            1,
            tenant,
            step(Some(serde_json::from_value(changed).unwrap()))
        )
        .await
        .is_err()
    );
    assert_eq!(next().await, Some(detach));
    assert_eq!(execution().await.granted_volumes.len(), 1);
    let reply = rpc(1, tenant, step(Some(detach))).await;
    assert!(matches!(reply, Ok(Reply::Reported)), "{reply:?}");
    assert!(execution().await.granted_volumes.is_empty());
    assert!(rpc(1, tenant, step(Some(detach))).await.is_err());
}

pub(in crate::node_enrolment) async fn release_scheduled(
    store: &SqliteStore,
    controller: NodeActor,
    object: Object,
    worker: NodeActor,
    replicated: bool,
) {
    for action in [
        RemotePlacement::Offer {
            object,
            replica: 0,
            generation: 1,
            node: worker,
        },
        RemotePlacement::Release { object, replica: 0 },
        RemotePlacement::Release { object, replica: 0 },
    ] {
        submit(store, replicated, controller, action, None)
            .await
            .unwrap();
    }
}

/// Use the authenticated delete dispatch after the modeled writer receipts.
pub(in crate::node_enrolment) async fn delete_scheduled(
    store: &SqliteStore,
    operator: Actor,
    pin: Object,
    worker: NodeActor,
    rpc: impl AsyncFn(usize, Uuid, Request) -> Result<Reply, ErrorCode>,
    ready: impl AsyncFn() -> Option<PermanentWork>,
) {
    let copy = async || {
        store
            .read(Query {
                actor: Actor::Node(worker),
                at: 0,
                kind: QueryKind::VolumeCopy { object: pin },
            })
            .await
            .unwrap()
            .map(|view| view.value)
    };
    let View::VolumeCopy {
        volume,
        copy: Some(original),
    } = copy().await.unwrap()
    else {
        panic!("missing scheduled copy before deletion");
    };
    assert!(original.provisioned && original.attachment.is_none());
    change(
        store,
        operator,
        Some(volume.version),
        Mutation::DeleteVolume { object: pin },
    )
    .await;

    tokio::time::sleep(crate::node_enrolment::MIN_HEARTBEAT).await;
    assert!(ready().await.is_none());
    let tenant = pin.collection.project().unwrap().organisation_id;
    // The writer fixture models its attach, grow and detach receipts. Its
    // real provision journal has not executed those effects, so model the
    // last receipt too after verifying the authenticated delete dispatch.
    let Reply::Next {
        work: Some(work), ..
    } = rpc(1, tenant, Request::Next { after: None }).await.unwrap()
    else {
        panic!("no deletion was dispatched for the scheduled copy");
    };
    let encoded = serde_json::to_value(work).unwrap();
    let call: canaverald::storage_host::VolumeCall =
        serde_json::from_value(encoded["call"].clone()).unwrap();
    assert_eq!(call.volume, volume_engine_id(pin));
    assert_eq!(call.effect, canaverald::storage_host::VolumeEffect::Delete);
    assert!(matches!(
        rpc(
            1,
            tenant,
            Request::Report {
                after: None,
                call,
                event: VolumeEvent::Deleted
            }
        )
        .await,
        Ok(Reply::Reported)
    ));
    assert_eq!(copy().await.err(), Some(ErrorCode::NotFound));
}

/// Both hosts on this machine. The port is where the source last listened.
#[derive(Default)]
struct Loopback(Mutex<Option<SocketAddr>>);

impl MoveNetwork for Loopback {
    fn address(&self, _: NodeActor) -> std::net::IpAddr {
        [127, 0, 0, 1].into()
    }

    fn listen(&self) -> std::io::Result<TcpListener> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        *self.0.lock().unwrap() = Some(listener.local_addr()?);
        Ok(listener)
    }

    fn connect(&self, _: NodeActor) -> std::io::Result<TcpStream> {
        let address = *self.0.lock().unwrap();
        TcpStream::connect(address.ok_or(std::io::ErrorKind::ConnectionRefused)?)
    }
}

pub(super) fn loopback() -> [Arc<dyn MoveNetwork>; 2] {
    let network = Arc::new(Loopback::default());
    [network.clone(), network]
}

/// Move a volume from the second host to the first over the real control
/// transport, with both disks and the controller's own loop. Every host
/// restarts once on the way.
pub(super) async fn moved(
    store: &SqliteStore,
    (operator, controller, [to, from]): (Actor, NodeActor, [NodeActor; 2]),
    project: ProjectScope,
    networks: [Arc<dyn MoveNetwork>; 2],
    rpc: impl AsyncFn(usize, Uuid, Request) -> Result<Reply, ErrorCode>,
    poll: impl AsyncFn(),
) {
    let object = volume_object(project, Uuid::new_v4());
    let tenant = project.organisation_id;
    let create = Mutation::CreateVolume {
        snapshot_id: None,
        manager: PermanentManager::Direct,
        object,
        spec: VolumeSpec {
            name: "moving".into(),
            size_bytes: 8192,
            placement: VolumePlacement::Local {
                node_id: from.node_id,
            },
        },
    };
    let created = propose(store, None, operator, create, operation(b"moved volume")).await;
    assert!(matches!(created, Ok(Applied::Resource(_))));
    let copy = async |node| {
        let View::VolumeCopy { volume, copy } = store
            .read(Query {
                actor: Actor::Node(node),
                at: 0,
                kind: QueryKind::VolumeCopy { object },
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("expected a volume")
        };
        (*volume, copy)
    };

    let directories = [(); 2].map(|()| {
        #[cfg(target_os = "linux")]
        let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        #[cfg(not(target_os = "linux"))]
        let directory = tempfile::tempdir().unwrap();
        let mode = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(directory.path(), mode).unwrap();
        directory
    });
    let roots = [0, 1].map(|index: usize| directories[index].path().canonicalize().unwrap());
    let start = |index: usize| {
        MemberDisk::new(roots[index].clone()).with_moves(Some(Moves::new(networks[index].clone())))
    };
    let mut disks = [start(0), start(1)];
    let mut moves = crate::remote_placement::volume_moves::Moves::default();
    // One turn of everybody. A step that is held is tried again. A poll
    // renews the hosts' admission, which lasts five seconds.
    let mut polled = None;
    // What each host last answered, to tell why a move stands still.
    let answers = std::cell::Cell::new([(Ok(()), Ok(())); 2]);
    let mut turn = async |disks: &mut [MemberDisk; 2]| {
        if polled.is_none_or(|at: Instant| at.elapsed() > Duration::from_secs(1)) {
            poll().await;
            polled = Some(Instant::now());
        }
        for (index, disk) in disks.iter_mut().enumerate() {
            let send = async |request| rpc(index, tenant, request).await;
            let answer = (disk.step(&send).await, disk.move_step(&send).await);
            let mut all = answers.get();
            all[index] = answer;
            answers.set(all);
        }
        moves.step(store, controller, false, None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let file = |index: usize, volume: Uuid, copy: Uuid| {
        roots[index].join(format!("volume-{volume}-{copy}-1"))
    };
    let mut first = None;
    for _ in 0..200 {
        turn(&mut disks).await;
        first = copy(controller)
            .await
            .1
            .filter(|copy| copy.observed_bytes == Some(8192));
        if first.is_some() {
            break;
        }
    }
    let first = first.expect("the volume was not provisioned");
    let old = file(1, first.engine_volume(object), first.id);
    let disk = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
    disk.write_all_at(b"kept", 5000).unwrap();

    let id = Uuid::new_v4();
    let start_move = Mutation::StartVolumeMove {
        object,
        id,
        copy_id: Uuid::new_v4(),
        node_id: to.node_id,
        keep_seconds: 0,
    };
    let version = copy(controller).await.0.version;
    let started = store
        .propose(Command::V2(CommandV2 {
            actor: operator,
            at: now(),
            operation: operation(b"start move"),
            if_match: Some(version),
            mutation: start_move,
        }))
        .await
        .unwrap();
    assert!(
        matches!(started, Outcome::V1(Applied::Resource(_))),
        "{started:?}"
    );
    let mut phases = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    for turns in 0.. {
        turn(&mut disks).await;
        let status = copy(controller).await.0.relocation.unwrap();
        if Instant::now() > deadline {
            let copies = (copy(from).await.1, copy(to).await.1);
            panic!(
                "the move stands still: {status:?} {:?} {copies:?}",
                answers.get()
            );
        }
        if phases.last() != Some(&status.phase) {
            phases.push(status.phase);
            // Whatever ran is gone. Only the disks and control remain.
            disks[turns % 2] = start(turns % 2);
        }
        if status.phase == VolumeMovePhase::Ended {
            assert_eq!((status.moved, status.failure), (true, None));
            break;
        }
    }
    let (volume, current) = copy(controller).await;
    let current = current.unwrap();
    assert_eq!(
        volume.spec.placement,
        VolumePlacement::Local {
            node_id: to.node_id
        }
    );
    assert_eq!((current.node, current.observed_bytes), (to, Some(8192)));
    let content = std::fs::read(file(0, current.engine_volume(object), current.id)).unwrap();
    assert_eq!((content.len(), &content[5000..5004]), (8192, &b"kept"[..]));
    assert!(!old.exists(), "the previous copy was not removed");

    // Its node reports the used space under the name the copy has there. Here
    // nothing has it mounted, so control finds the volume and refuses that.
    tokio::time::sleep(crate::node_enrolment::MIN_HEARTBEAT).await;
    poll().await;
    let usage = async |volume: Uuid| {
        let report = serde_json::json!({ "kind": "usage", "report": {
            "volume": volume, "copy": current.id, "epoch": current.epoch,
            "usage": { "totalBytes": 1000, "usedBytes": 10, "availableBytes": 990 },
        }});
        rpc(0, tenant, serde_json::from_value(report).unwrap()).await
    };
    let answer = usage(current.engine_volume(object)).await;
    assert_eq!(answer.unwrap_err(), ErrorCode::VolumeReportStale);
    let answer = usage(canaveral_domain::volume_engine_id(object)).await;
    assert_eq!(answer.unwrap_err(), ErrorCode::VolumeReportAuthority);

    // A snapshot is made of the copy under that same name.
    let create = Mutation::CreateVolumeSnapshot {
        object: canaveral_domain::volume_snapshot_object(project, Uuid::new_v4()),
        volume_id: object.id,
    };
    let created = propose(store, None, operator, create, operation(b"snapshot it")).await;
    assert!(matches!(created, Ok(Applied::Resource(_))), "{created:?}");
    let asked = rpc(0, tenant, Request::Snapshot { after: None }).await;
    let asked = serde_json::to_value(asked.unwrap()).unwrap();
    let floor = &asked["work"]["task"]["floor"];
    let named = serde_json::json!([current.engine_volume(object), current.id]);
    let found = serde_json::json!([floor["volumeId"], floor["copyId"]]);
    assert_eq!(found, named, "{asked}");
}
