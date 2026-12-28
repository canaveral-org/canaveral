//! Real control transport and private volume engine. The parent test
//! supplies synthetic host inventories and a placement probe.
use super::*;
use crate::remote_placement::{boot_time, submit};
use canaverald::member_volumes::{MemberDisk, Reply, Request};
use std::os::unix::fs::PermissionsExt;

pub(super) async fn run(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    target: NodeActor,
    (object, mut spec, images): (Object, PermanentSpec, ServiceImages),
    rpc: impl AsyncFn(usize, Uuid, Request) -> Result<Reply, ErrorCode>,
) {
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
            manager: Default::default(),
            object: pin,
            spec: VolumeSpec {
                name: String::new(),
                size_bytes: 8192,
                placement: VolumePlacement::Local {
                    node_id: target.node_id,
                },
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
        false,
        controller,
        RemotePlacement::ResolveImages {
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
    assert!(rpc(1, Uuid::new_v4(), Request::Floors { after: None })
        .await
        .is_err());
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

    #[cfg(target_os = "linux")]
    let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    #[cfg(not(target_os = "linux"))]
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut disk = MemberDisk::new(root.clone());
    let send = async |request| rpc(1, tenant, request).await;
    disk.step(&send).await.unwrap(); // open against the entire floor snapshot
    disk.step(&send).await.unwrap(); // descend into the project
    let mut dropped = None;
    let result = disk
        .step(async |request| {
            if let Request::Report { .. } = request {
                dropped = Some(request);
                return Err(ErrorCode::Unavailable);
            }
            send(request).await
        })
        .await;
    assert_eq!(result, Err(ErrorCode::Unavailable));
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
    assert!(send(lost).await.is_err()); // no longer outstanding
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
}

// Model the worker's receipts here to test authority and transport. The
// native executor fixture exercises the actual writer and mount.
pub(super) async fn writer(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    worker: NodeActor,
    object: Object,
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
        reconcile.step(store, false, None, None).await.unwrap();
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
    let used = canaveral_domain::VolumeUsage {
        total_bytes: 1000,
        used_bytes: 950,
        available_bytes: 50,
    };
    let usage = |epoch: Option<u64>| -> Request {
        let names = serde_json::to_value(attach).unwrap();
        let epoch = epoch.map_or(names["epoch"].clone(), |epoch| serde_json::json!(epoch));
        serde_json::from_value(serde_json::json!({ "kind": "usage", "report": {
            "volume": names["volume"], "copy": names["copy"], "epoch": epoch, "usage": used,
        }}))
        .unwrap()
    };
    assert!(rpc(1, tenant, usage(None)).await.is_err());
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
    // Only the node that has the volume mounted can say how full it is.
    assert!(rpc(0, tenant, usage(None)).await.is_err());
    assert!(rpc(1, Uuid::new_v4(), usage(None)).await.is_err());
    assert!(rpc(1, tenant, usage(Some(1))).await.is_err());
    for _ in 0..2 {
        assert!(matches!(
            rpc(1, tenant, usage(None)).await,
            Ok(Reply::Reported)
        ));
    }
    let service = execution().await.resource;
    let id = service.spec.volume_ids().into_iter().next().unwrap();
    let pin = canaveral_domain::volume_object(service.project, id);
    let kind = QueryKind::VolumeCopy { object: pin };
    let actor = Actor::Node(worker);
    let query = Query { actor, at: 0, kind };
    let View::VolumeCopy { volume, .. } = store.read(query).await.unwrap().unwrap().value else {
        panic!("missing volume")
    };
    assert_eq!(volume.usage, Some(used));
    let nearly_full = canaveral_domain::VolumeCondition::NearlyFull;
    assert!(volume.conditions.contains(&nearly_full));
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
        false,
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
    assert!(rpc(
        1,
        tenant,
        step(Some(serde_json::from_value(changed).unwrap()))
    )
    .await
    .is_err());
    assert_eq!(next().await, Some(detach));
    assert_eq!(execution().await.granted_volumes.len(), 1);
    assert!(matches!(
        rpc(1, tenant, step(Some(detach))).await,
        Ok(Reply::Reported)
    ));
    assert!(execution().await.granted_volumes.is_empty());
    assert!(rpc(1, tenant, step(Some(detach))).await.is_err());
}
