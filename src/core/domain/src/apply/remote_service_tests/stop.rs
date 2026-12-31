//! Stopping a service ends its replicas through the same confirmed cleanup as
//! a scale-down, keeps every setting and never starts it again by itself.

use super::*;
use crate::container::{VisitAction, VisitPlacement, plan_visit};

pub(super) fn execution(
    tx: &MemoryTransaction,
    object: Object,
    replica: u16,
) -> PermanentExecution {
    let View::PermanentExecution(view) = read_as(
        tx,
        Actor::Node(CONTROL),
        QueryKind::PermanentExecution { object, replica },
    )
    .unwrap() else {
        panic!("no execution");
    };
    *view
}

/// The slots one control pass walks, in its order.
fn walked(tx: &MemoryTransaction, object: Object) -> Vec<u16> {
    let View::PermanentReconcile { items, .. } = read_as(
        tx,
        Actor::Node(CONTROL),
        QueryKind::PermanentReconcile {
            after: None,
            limit: 10,
        },
    )
    .unwrap() else {
        panic!("no reconcile page");
    };
    let item = items.iter().find(|item| item.object == object).unwrap();
    item.retiring.into_iter().chain(0..item.replicas).collect()
}

/// Runs control's own planner over the service until it has nothing to do.
pub(super) fn drive(tx: &mut MemoryTransaction, object: Object) {
    for _ in 0..40 {
        let before = tx.change_bounds().unwrap().1;
        if permanent::row(tx, object).is_err() {
            return;
        }
        for replica in walked(tx, object) {
            if permanent::row(tx, object).is_err() {
                return;
            }
            let view = execution(tx, object, replica);
            let generation = view.resource.generation;
            let mut action = plan_visit(&view, None, replica);
            if action == VisitAction::ReadPlacement {
                let View::ServicePlacement {
                    images_pinned,
                    registry_allowed,
                    decision,
                } = placement(tx, object, replica)
                else {
                    panic!("no placement");
                };
                let facts = VisitPlacement {
                    images_pinned,
                    registry_allowed,
                    decision,
                };
                action = plan_visit(&view, Some(&facts), replica);
            }
            let request = match action {
                VisitAction::CleanupOffer { permit, .. } => RemotePlacement::Offer {
                    object,
                    replica,
                    generation: permit.generation,
                    node: permit.node,
                },
                VisitAction::Release { .. } => RemotePlacement::Release { object, replica },
                VisitAction::Replace => RemotePlacement::Replace { object, replica },
                VisitAction::Reserve {
                    node,
                    ledger_revision,
                } => RemotePlacement::Reserve {
                    object,
                    replica,
                    generation,
                    node,
                    ledger_revision,
                },
                VisitAction::StartOffer { node } => RemotePlacement::Offer {
                    object,
                    replica,
                    generation,
                    node,
                },
                VisitAction::ResolveImages { .. } => panic!("the registry was asked again"),
                VisitAction::AwaitReport => {
                    lost_node::settle(tx, object, replica);
                    continue;
                }
                VisitAction::Done | VisitAction::ReadPlacement => continue,
            };
            let applied = remote(tx, CONTROL, request);
            assert!(
                !matches!(applied, Applied::Rejected(code) if code != ErrorCode::PermanentBusy),
                "{action:?}: {applied:?}"
            );
        }
        if tx.change_bounds().unwrap().1 == before {
            return;
        }
    }
    panic!("control never settled");
}

pub(super) fn edit(
    tx: &mut MemoryTransaction,
    owner: Actor,
    object: Object,
    seq: u64,
    config: serde_json::Value,
) -> Applied {
    let version = permanent::row(tx, object).ok().unwrap().version;
    let patch = serde_json::json!({"workload":{"config":config}});
    at_committed_clock(
        tx,
        command(owner, seq, Some(version), patch_spec(object, patch)),
    )
}

pub(super) fn stop(
    tx: &mut MemoryTransaction,
    owner: Actor,
    object: Object,
    seq: u64,
) -> PermanentResource {
    resource_reply(edit(
        tx,
        owner,
        object,
        seq,
        serde_json::json!({"stopped":true}),
    ))
}

pub(super) fn start(
    tx: &mut MemoryTransaction,
    owner: Actor,
    object: Object,
    seq: u64,
) -> PermanentResource {
    resource_reply(edit(
        tx,
        owner,
        object,
        seq,
        serde_json::json!({"stopped":false}),
    ))
}

pub(super) fn work(tx: &MemoryTransaction, object: Object, replica: u16) -> PermanentWork {
    PermanentWork {
        object,
        replica,
        permit: permanent::report_permit(tx, object, replica)
            .unwrap()
            .unwrap(),
    }
}

/// Whether the node that holds `work` may run it.
pub(super) fn runnable(tx: &MemoryTransaction, work: PermanentWork) -> bool {
    let View::PermanentExecution(view) = read_as(
        tx,
        Actor::Node(work.node()),
        QueryKind::PermanentExecution {
            object: work.object,
            replica: work.replica,
        },
    )
    .unwrap() else {
        panic!("no execution");
    };
    view.permit == Some(work.permit) && view.runnable
}

pub(super) fn report(
    tx: &mut MemoryTransaction,
    work: PermanentWork,
    sequence: Version,
    result: RemoteResult,
) {
    let applied = remote(
        tx,
        CONTROL,
        RemotePlacement::Report {
            progress: RemoteProgress {
                work,
                sequence,
                result,
            },
            enrolment_key: HOST_KEY.into(),
        },
    );
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
}

/// Three running replicas: 0 and 2 on HOST, 1 on SECOND.
pub(super) fn running() -> (MemoryTransaction, Object, Actor, [PermanentWork; 3]) {
    let (mut tx, object, owner) = status_fixture(&[HOST, SECOND], 3);
    drive(&mut tx, object);
    let works = [0, 1, 2].map(|replica| work(&tx, object, replica));
    for work in works {
        report(&mut tx, work, 1, RemoteResult::Accepted);
        report(&mut tx, work, 2, RemoteResult::Started);
    }
    assert_eq!(works.map(|work| work.node()), [HOST, SECOND, HOST]);
    assert!(works.iter().all(|&work| runnable(&tx, work)));
    (tx, object, owner, works)
}

pub(super) fn held(tx: &MemoryTransaction, object: Object) -> u32 {
    let project = object.collection.project().unwrap();
    permanent::usage(tx, EphemeralScope::Project { project })
        .unwrap()
        .count
}

pub(super) fn only(value: &PermanentResource) -> &PermanentCondition {
    let [condition] = value.conditions.as_slice() else {
        panic!("one condition: {:?}", value.conditions);
    };
    condition
}

pub(super) fn tick(tx: &mut MemoryTransaction, seconds: u64) -> Timestamp {
    let later = maintenance::clock(tx).unwrap().at + seconds;
    maintenance::advance(tx, later).unwrap();
    later
}

/// What control answers a host that asks which images it should keep.
fn kept(
    tx: &MemoryTransaction,
    node: NodeActor,
    images: &[ProjectImage],
) -> Result<Vec<ProjectImage>, ErrorCode> {
    let images = images.iter().cloned().collect();
    let asked = QueryKind::PinnedImages { node, images };
    match read_as(tx, Actor::Internal, asked)? {
        View::PinnedImages(pinned) => Ok(pinned.into_iter().collect()),
        view => panic!("no image view: {view:?}"),
    }
}

#[test]
fn a_host_keeps_the_images_of_services_that_run_or_are_stopped() {
    let (mut tx, object, owner, works) = running();
    let project = object.collection.project().unwrap();
    let (_, descriptor) = images().pop_first().unwrap();
    let image = ProjectImage {
        project_id: project.project_id,
        digest: descriptor.root.digest,
    };
    let replaced = ProjectImage {
        digest: format!("sha256:{}", "b2".repeat(32)),
        ..image.clone()
    };
    // The same digest in a project whose services do not have it.
    let elsewhere = ProjectImage {
        project_id: id(4_321),
        ..image.clone()
    };
    let asked = [image.clone(), replaced, elsewhere];
    assert_eq!(kept(&tx, HOST, &asked), Ok(vec![image.clone()]));
    assert_eq!(kept(&tx, SECOND, &asked), Ok(vec![image.clone()]));
    assert_eq!(kept(&tx, HOST, &asked[1..]), Ok(Vec::new()));

    stop(&mut tx, owner, object, 50);
    for work in works {
        report(&mut tx, work, 3, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    assert_eq!(held(&tx, object), 0);
    assert_eq!(kept(&tx, HOST, &asked), Ok(vec![image.clone()]));

    // Only the host itself, for the organisation it works for.
    let before = NodeActor {
        incarnation: HOST.incarnation + 1,
        ..HOST
    };
    assert_eq!(kept(&tx, before, &asked), Err(ErrorCode::StaleIncarnation));
    let refused = QueryKind::PinnedImages {
        node: HOST,
        images: asked.iter().cloned().collect(),
    };
    assert_eq!(
        read_as(&tx, Actor::Node(SECOND), refused).unwrap_err(),
        ErrorCode::Unauthenticated
    );
    let mut other = fixture_node(&tx, SECOND);
    other.cluster.tenancy = NodeTenancy::Dedicated {
        organisation_id: id(8_765),
    };
    put_node(&mut tx, other);
    assert_eq!(kept(&tx, SECOND, &asked), Ok(Vec::new()));
    let many: Vec<_> = (0..=MAX_PROJECT_IMAGES as u128)
        .map(|project| ProjectImage {
            project_id: id(project),
            ..image.clone()
        })
        .collect();
    assert_eq!(kept(&tx, HOST, &many), Err(ErrorCode::InvalidRequest));
    assert_eq!(kept(&tx, HOST, &many[1..]), Ok(Vec::new()));

    // A deleted service needs no image.
    let version = permanent::row(&tx, object).ok().unwrap().version;
    at_committed_clock(
        &mut tx,
        command(
            owner,
            51,
            Some(version),
            Mutation::DeletePermanent { object },
        ),
    );
    drive(&mut tx, object);
    assert_eq!(kept(&tx, HOST, &asked), Ok(Vec::new()));
}

#[test]
fn a_stop_ends_every_replica_and_a_start_brings_the_same_service_back() {
    let (mut tx, object, owner, works) = running();
    let before = permanent::row(&tx, object).ok().unwrap();
    let asked = maintenance::clock(&tx).unwrap().at;
    let stopping = stop(&mut tx, owner, object, 50);
    assert_eq!(stopping.generation, before.generation);
    let PermanentConfig::Service(service) = &stopping.spec.workload else {
        unreachable!()
    };
    assert_eq!((service.replicas, service.stopped), (3, true));
    assert_eq!(only(&stopping).kind, PermanentConditionType::Stopping);
    assert_eq!(only(&stopping).reason, "replicas_stopping");
    assert_eq!(only(&stopping).since, Some(asked));
    // No replica may run or serve from this commit on, and each host still
    // gets its own work back so that it can end it.
    for work in works {
        assert!(!runnable(&tx, work));
        assert!(
            container::readiness::ready(&tx, object, work.replica, asked)
                .ok()
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(dispatch(&tx, SECOND, None).0.unwrap().work, works[1]);

    // A replica holds its room until its own host confirmed the end.
    drive(&mut tx, object);
    assert_eq!(held(&tx, object), 3);
    for replica in 0..3 {
        assert!(assigned(&tx, object, replica).is_some());
    }
    // The lowest one does not wait for the others.
    report(&mut tx, works[0], 3, RemoteResult::Absent);
    drive(&mut tx, object);
    assert_eq!(
        [0, 1, 2].map(|replica| assigned(&tx, object, replica).is_some()),
        [false, true, true]
    );
    let value = shown(&tx, owner, object);
    assert!(value.replica_steps.is_empty());
    assert_eq!(
        only(&value).message.as_deref(),
        Some("2 copies still have to stop.")
    );
    report(&mut tx, works[2], 3, RemoteResult::Absent);
    drive(&mut tx, object);
    assert_eq!(held(&tx, object), 2);

    // The last host is away: the service says whom it waits for.
    tick(&mut tx, 5);
    drive(&mut tx, object);
    let value = shown(&tx, owner, object);
    assert_eq!(only(&value).reason, "host_unreachable");
    assert_eq!(only(&value).since, Some(asked));
    assert_eq!(
        only(&value).message,
        Some(format!(
            "1 copy still has to stop. Waiting for contact with node {} to confirm it.",
            SECOND.node_id
        ))
    );
    assert_eq!(assigned(&tx, object, 1), Some(SECOND.node_id));
    // Nobody is told to wait for a node that was removed.
    let mut removed = tx.clone();
    let mut node = fixture_node(&removed, SECOND);
    node.cluster.state = NodeState::Removed;
    put_node(&mut removed, node);
    let value = shown(&removed, owner, object);
    assert_eq!(
        only(&value).message,
        Some(format!(
            "1 copy still has to stop. Control confirms it for node {}, which left the cluster, once nothing can run there any more.",
            SECOND.node_id
        ))
    );
    let gone = tick(&mut tx, 1);
    attest(&mut tx, HOST);
    attest(&mut tx, SECOND);
    report(&mut tx, works[1], 3, RemoteResult::Absent);
    drive(&mut tx, object);
    let stopped = shown(&tx, owner, object);
    assert_eq!(only(&stopped).kind, PermanentConditionType::Stopped);
    assert_eq!(only(&stopped).since, Some(gone));
    assert!(stopped.observed.is_empty());
    assert_eq!(held(&tx, object), 0);
    for host in [HOST, SECOND] {
        let ledger = mutation::cluster_view::ledger(&OwnerView::reader(&tx), host.node_id).unwrap();
        assert!(ledger.reservations.is_empty());
    }

    // Nothing but an edit starts it: control and a returning node find no
    // work, and an edit of another setting keeps it stopped.
    let revision = tx.change_bounds().unwrap().1;
    drive(&mut tx, object);
    assert_eq!(tx.change_bounds().unwrap().1, revision);
    for host in [HOST, SECOND] {
        assert!(dispatch(&tx, host, None).0.is_none());
    }
    let edited = resource_reply(edit(
        &mut tx,
        owner,
        object,
        51,
        serde_json::json!({"replicas":2}),
    ));
    assert_eq!(only(&edited), only(&stopped));
    assert_eq!(held(&tx, object), 0);

    // The images stay pinned, so the start does not ask the registry. A host
    // first confirms that the project's old network there is gone.
    for host in [HOST, SECOND] {
        confirm_network_cleanup(&mut tx, object, host);
    }
    let started = start(&mut tx, owner, object, 52);
    assert_eq!(started.generation, before.generation);
    assert!(
        serde_json::to_value(&started.spec).unwrap()["workload"]["config"]
            .get("stopped")
            .is_none()
    );
    assert_eq!(held(&tx, object), 2);
    drive(&mut tx, object);
    for replica in 0..2 {
        let next = work(&tx, object, replica);
        assert!(next.permit.id > works[2].permit.id);
        assert!(runnable(&tx, next));
    }
    assert!(
        !shown(&tx, owner, object)
            .conditions
            .iter()
            .any(|condition| condition.since.is_some())
    );
}

#[test]
fn a_start_waits_for_a_place_and_says_why() {
    let (mut tx, object, owner) = status_fixture(&[HOST], 1);
    stop(&mut tx, owner, object, 50);
    // Nothing had started, so no host has to confirm anything.
    drive(&mut tx, object);
    assert_eq!(
        only(&shown(&tx, owner, object)).kind,
        PermanentConditionType::Stopped
    );
    let mut node = fixture_node(&tx, HOST);
    node.cluster.placement.draining = true;
    put_node(&mut tx, node);
    start(&mut tx, owner, object, 51);
    drive(&mut tx, object);
    assert_eq!(
        steps(&tx, owner, object),
        [blocked(PlacementBlockReason::HostDraining)]
    );
}

#[test]
fn a_start_while_stopping_replaces_the_old_replicas_after_they_ended() {
    let (mut tx, object, owner, works) = running();
    stop(&mut tx, owner, object, 50);
    report(&mut tx, works[2], 3, RemoteResult::Absent);
    drive(&mut tx, object);
    let started = start(&mut tx, owner, object, 51);
    assert_eq!(started.generation, 2);
    drive(&mut tx, object);
    // The free slot is used at once; the others wait for their own host.
    assert_eq!(work(&tx, object, 2).permit.generation, 2);
    for old in &works[..2] {
        assert_eq!(work(&tx, object, old.replica), *old);
        assert!(!runnable(&tx, *old));
        report(&mut tx, *old, 3, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    confirm_network_cleanup(&mut tx, object, SECOND);
    drive(&mut tx, object);
    for replica in 0..3 {
        let next = work(&tx, object, replica);
        assert_eq!(next.permit.generation, 2);
        assert!(runnable(&tx, next));
    }
    assert_eq!(held(&tx, object), 3);
}

#[test]
fn a_start_with_fewer_replicas_retires_the_rest() {
    let (mut tx, object, owner, works) = running();
    stop(&mut tx, owner, object, 50);
    let started = resource_reply(edit(
        &mut tx,
        owner,
        object,
        51,
        serde_json::json!({"stopped":false,"replicas":1}),
    ));
    assert!(
        started
            .conditions
            .iter()
            .any(|condition| condition.kind == PermanentConditionType::ScalingDown)
    );
    for work in works {
        report(&mut tx, work, 3, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    assert_eq!(held(&tx, object), 1);
    assert_eq!(work(&tx, object, 0).permit.generation, 2);
    assert_eq!(assigned(&tx, object, 1), None);
}

#[test]
fn a_stop_during_a_start_and_during_an_edit_leaves_nothing_behind() {
    // Offered, but its host has not taken it yet.
    let (mut tx, object, owner) = status_fixture(&[HOST, SECOND], 2);
    drive(&mut tx, object);
    assert!(dispatch(&tx, HOST, None).0.is_some());
    stop(&mut tx, owner, object, 50);
    assert!(dispatch(&tx, HOST, None).0.is_none());
    drive(&mut tx, object);
    assert_eq!(held(&tx, object), 0);

    // An edit waits for its old replicas while the stop comes in.
    let (mut tx, object, owner, works) = running();
    let mut containers = permanent::row(&tx, object).ok().unwrap().spec;
    let PermanentConfig::Service(service) = &mut containers.workload else {
        unreachable!()
    };
    service.containers[0].args = Some(vec!["revised".into()]);
    let config = serde_json::json!({"containers":service.containers});
    assert_eq!(
        resource_reply(edit(&mut tx, owner, object, 50, config)).generation,
        2
    );
    let stopping = stop(&mut tx, owner, object, 51);
    assert_eq!(only(&stopping).kind, PermanentConditionType::Stopping);
    for work in works {
        report(&mut tx, work, 3, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    assert_eq!(
        only(&shown(&tx, owner, object)).kind,
        PermanentConditionType::Stopped
    );
    assert_eq!(held(&tx, object), 0);
}

#[test]
fn a_stopped_service_takes_edits_and_new_resources_only_once_it_is_stopped() {
    let (mut tx, object, owner, works) = running();
    let mut spec = permanent::row(&tx, object).ok().unwrap().spec;
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.containers[0].resources.cpu_millicores += 1;
    let larger = serde_json::json!({"containers":service.containers});
    service.containers[0].resources.cpu_millicores -= 1;
    service.containers[0].args = Some(vec!["revised".into()]);
    let revised = serde_json::json!({"containers":service.containers, "stopped":true});

    // One edit may stop the service and change what it runs.
    let stopping = resource_reply(edit(&mut tx, owner, object, 50, revised));
    assert_eq!(stopping.generation, 2);
    assert_eq!(only(&stopping).kind, PermanentConditionType::Stopping);
    assert_eq!(
        edit(&mut tx, owner, object, 51, larger.clone()),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    for work in works {
        report(&mut tx, work, 3, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    let edited = resource_reply(edit(&mut tx, owner, object, 52, larger));
    assert_eq!(edited.generation, 3);
    assert_eq!(only(&edited).kind, PermanentConditionType::Stopped);
    assert_eq!(held(&tx, object), 0);
}

#[test]
fn a_stopped_service_can_be_created_and_deleted_in_every_state() {
    let (mut tx, object, owner, works) = running();
    let mut spec = permanent::row(&tx, object).ok().unwrap().spec;
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.stopped = true;
    spec.name = "created-stopped".into();
    let other = Object {
        id: id(1_500),
        ..object
    };
    let created = resource_reply(at_committed_clock(
        &mut tx,
        command(
            owner,
            50,
            None,
            create(other, spec, PermanentManager::Direct),
        ),
    ));
    assert_eq!(only(&created).kind, PermanentConditionType::Stopped);
    assert_eq!(held(&tx, object), 3);

    stop(&mut tx, owner, object, 51);
    for (seq, object) in [(52, other), (53, object)] {
        let version = permanent::row(&tx, object).ok().unwrap().version;
        resource_reply(at_committed_clock(
            &mut tx,
            command(
                owner,
                seq,
                Some(version),
                Mutation::DeletePermanent { object },
            ),
        ));
    }
    drive(&mut tx, other);
    assert!(permanent::row(&tx, other).is_err());
    drive(&mut tx, object);
    assert!(permanent::row(&tx, object).is_ok());
    for work in works {
        report(&mut tx, work, 3, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    assert!(permanent::row(&tx, object).is_err());
    assert_eq!(held(&tx, object), 0);
}

#[test]
fn a_stop_releases_the_volume_only_after_its_cleanup_and_keeps_the_data() {
    let mut f = service_with_volume();
    let work = f.attach();
    report(&mut f.tx, work, 1, RemoteResult::Accepted);
    report(&mut f.tx, work, 2, RemoteResult::Started);
    let (object, owner) = (f.service, f.owner);
    stop(&mut f.tx, owner, object, 60);
    drive(&mut f.tx, object);
    assert_eq!(f.copy().attachment.unwrap().work, work);
    assert!(f.volume_work().is_none());
    report(&mut f.tx, work, 3, RemoteResult::Absent);
    drive(&mut f.tx, object);
    // Stopped, but the disk is still mounted on its host.
    assert_eq!(
        only(&shown(&f.tx, owner, object)).kind,
        PermanentConditionType::Stopping
    );
    assert_eq!(f.copy().attachment.unwrap().work, work);
    f.detach(work);
    drive(&mut f.tx, object);
    assert_eq!(
        only(&shown(&f.tx, owner, object)).kind,
        PermanentConditionType::Stopped
    );
    let copy = f.copy();
    assert!(copy.attachment.is_none());
    let View::Resource(Resource::Volume(volume)) =
        read_as(&f.tx, owner, QueryKind::Get(Subject::Object(f.volume))).unwrap()
    else {
        panic!("the volume is gone")
    };
    let version = volume.version;
    assert_eq!(
        at_committed_clock(
            &mut f.tx,
            command(
                owner,
                61,
                Some(version),
                Mutation::DeleteVolume { object: f.volume },
            )
        ),
        Applied::Rejected(ErrorCode::VolumeReferenced)
    );
    confirm_network_cleanup(&mut f.tx, object, SECOND);
    start(&mut f.tx, owner, object, 62);
    // The volume keeps the service on its node, which has to be in contact.
    assert!(matches!(
        steps(&f.tx, owner, object)[..],
        [RemotePlacementStep::Blocked { .. }]
    ));
    attest(&mut f.tx, SECOND);
    assert_eq!(steps(&f.tx, owner, object), [PENDING]);
    drive(&mut f.tx, object);
    let next = self::work(&f.tx, object, 0);
    assert_eq!(next.node(), SECOND);
    assert_eq!(f.copy().id, copy.id);
}

#[test]
fn a_planned_stop_or_start_names_no_lost_replica_while_its_host_answers() {
    let (mut tx, object, owner, works) = running();
    let holds = |tx: &MemoryTransaction| -> Vec<(String, Option<String>)> {
        shown(tx, owner, object)
            .conditions
            .into_iter()
            .filter(|condition| condition.kind == PermanentConditionType::HostUncertain)
            .map(|condition| (condition.reason, condition.message))
            .collect()
    };
    let lost = |work: PermanentWork, reason: &str| {
        let message = format!("Replica {}, permit {}", work.replica, work.permit.id);
        (reason.to_owned(), Some(message))
    };

    // Nobody asked for this one, so it shows although its host answers.
    let mut unplanned = tx.clone();
    report(&mut unplanned, works[1], 3, RemoteResult::Unknown);
    let supervision = [lost(works[1], PermanentHold::SUPERVISION_LOST)];
    assert_eq!(holds(&unplanned), supervision);

    // The same answer after a stop is the clean-up itself.
    stop(&mut tx, owner, object, 50);
    drive(&mut tx, object);
    report(&mut tx, works[1], 3, RemoteResult::Unknown);
    let runs = execution(&tx, object, 1).runs;
    let run = runs.iter().find(|run| run.work == works[1]).unwrap();
    assert_eq!(run.hold, Some(PermanentHold::Start));
    let value = shown(&tx, owner, object);
    assert_eq!(only(&value).kind, PermanentConditionType::Stopping);
    assert!(only(&value).choices.is_empty());

    // It shows as soon as the host is away, and when the end takes too long.
    let mut away = tx.clone();
    tick(&mut away, 5);
    assert_eq!(holds(&away), supervision);
    attest(&mut away, SECOND);
    assert!(holds(&away).is_empty());
    tick(&mut away, 116);
    attest(&mut away, SECOND);
    assert_eq!(holds(&away), supervision);

    // After a start the old replicas still have to go, and new ones follow.
    start(&mut tx, owner, object, 51);
    assert!(holds(&tx).is_empty());
    for (work, sequence) in [(works[0], 3), (works[1], 4), (works[2], 3)] {
        report(&mut tx, work, sequence, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    for host in [HOST, SECOND] {
        confirm_network_cleanup(&mut tx, object, host);
    }
    drive(&mut tx, object);
    let next = work(&tx, object, 1);
    assert!(next.permit.id > works[2].permit.id);
    report(&mut tx, next, 1, RemoteResult::Accepted);
    report(&mut tx, next, 2, RemoteResult::Unknown);
    assert!(holds(&tx).is_empty());
    assert!(
        shown(&tx, owner, object)
            .conditions
            .iter()
            .any(|condition| {
                condition.kind == PermanentConditionType::ReadinessPending
                    && condition.message.as_deref()
                        == Some("Waiting for confirmation of the start of replica 1")
            })
    );
    tick(&mut tx, 5);
    let host = next.node();
    let other = if host == HOST { SECOND } else { HOST };
    attest(&mut tx, other);
    assert_eq!(holds(&tx), [lost(next, PermanentHold::LAUNCH_UNCONFIRMED)]);
}

#[test]
fn a_replica_that_has_to_go_is_named_for_as_long_as_its_end_is_unconfirmed() {
    use PermanentConditionType::{DeletionPending, HostUncertain, ReadinessPending, ScalingDown};
    let (mut tx, object, owner, works) = running();
    report(&mut tx, works[1], 3, RemoteResult::Unknown);
    let version = permanent::row(&tx, object).ok().unwrap().version;
    let mut edited = tx.clone();
    let mut containers = serde_json::to_value(permanent::row(&tx, object).ok().unwrap().spec)
        .unwrap()["workload"]["config"]["containers"]
        .take();
    // A changed port requires the old copy to leave before any new one starts.
    containers[0]["ports"] = serde_json::json!([{"name":"extra","port":9091}]);
    let config = serde_json::json!({ "containers": containers });
    resource_reply(edit(&mut edited, owner, object, 50, config));
    let mut scaled = tx.clone();
    resource_reply(edit(
        &mut scaled,
        owner,
        object,
        50,
        serde_json::json!({"replicas":1}),
    ));
    let mut deleted = tx.clone();
    let delete = Mutation::DeletePermanent { object };
    let applied = at_committed_clock(&mut deleted, command(owner, 50, Some(version), delete));
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    // The start follows a stop that already took too long.
    let mut started = tx.clone();
    stop(&mut started, owner, object, 50);
    tick(&mut started, 3_600);
    start(&mut started, owner, object, 51);

    for (mut tx, carrier) in [
        (edited, ReadinessPending),
        (scaled, ScalingDown),
        (deleted, DeletionPending),
        (started, ReadinessPending),
    ] {
        // Contact with the host does not prove that its clean-up works.
        for (wait, sequence) in [(0, 3), (3_600, 4)] {
            tick(&mut tx, wait);
            attest(&mut tx, HOST);
            attest(&mut tx, SECOND);
            if carrier == ScalingDown {
                // The replica that stays keeps reporting.
                report(&mut tx, works[0], sequence, RemoteResult::Started);
            }
            let value = shown(&tx, owner, object);
            assert!(!value.conditions.iter().any(|c| c.kind == HostUncertain));
            let named = value.conditions.iter().find(|c| c.kind == carrier).unwrap();
            assert_eq!(
                named.message.as_deref(),
                Some("Waiting for confirmation of the end of replica 1"),
                "{carrier:?}"
            );
            let list = QueryKind::List {
                collection: object.collection,
                after: None,
                limit: 10,
            };
            let View::Page(page) = read_as(&tx, owner, list).unwrap() else {
                panic!("no page");
            };
            let Resource::Permanent(listed) = &page.items[0] else {
                panic!("no service");
            };
            assert!(!listed.conditions.iter().any(|c| c.kind == HostUncertain));
        }
        tick(&mut tx, 5);
        attest(&mut tx, HOST);
        let value = shown(&tx, owner, object);
        assert!(value.conditions.iter().any(|c| c.kind == HostUncertain));
    }
}
