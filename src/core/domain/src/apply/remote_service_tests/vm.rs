//! A Linux VM goes to the host that keeps its disk, through the same
//! reservation, permit, lease and cleanup as a service.

use super::stop::{drive, execution, held, only, report, runnable, start, stop, tick, work};
use super::*;
use crate::container::{VisitAction, plan_visit};

/// A VM whose disk is a volume on SECOND, and hosts that can both run VMs.
pub(super) fn vm_with_disk() -> ServiceWithVolume {
    let (mut tx, other_service, owner, _) = fixture_with_hosts(&[HOST, SECOND], 1, None);
    let project = other_service.collection.project().unwrap();
    let vm = object(project, PermanentKind::Vm, 1_402);
    let volume = volume_object(project, id(1_403));
    give_volume_room(&mut tx, 4096);
    provision_service_volume(&mut tx, owner, volume, id(1_404), 2);
    let mut desired = spec(PermanentKind::Vm, 10);
    desired.name = "build-box".into();
    let PermanentConfig::Vm(settings) = &mut desired.workload else {
        unreachable!()
    };
    settings.secrets.clear();
    settings.volumes.push(VolumeRef { id: volume.id });
    resource_reply(run(
        &mut tx,
        command(
            owner,
            6,
            None,
            create(vm, desired, PermanentManager::Direct),
        ),
    ));
    attest(&mut tx, HOST);
    attest(&mut tx, SECOND);
    ServiceWithVolume {
        tx,
        owner,
        other_service,
        service: vm,
        volume,
    }
}

/// The VM runs on SECOND, under the lease of that host's executor.
pub(super) fn running_vm() -> (ServiceWithVolume, PermanentWork) {
    let mut f = vm_with_disk();
    for host in [HOST, SECOND] {
        report_features(&mut f.tx, host, &[LINUX_VM_FEATURE]);
    }
    drive(&mut f.tx, f.service);
    let work = work(&f.tx, f.service, 0);
    f.attach_to(work);
    report(&mut f.tx, work, 1, RemoteResult::Accepted);
    let offered = dispatch(&f.tx, SECOND, None).0.unwrap();
    let admission = container_admission(
        work,
        container_launch_digest(&offered.spec, &offered.images),
    );
    assert_eq!(checked_admission(&f.tx, &admission), Ok(()));
    let Outcome::V1(admitted) = apply(
        &mut f.tx,
        Command::V2(CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::AdmitProtectedExecution { admission },
        }),
    )
    .unwrap();
    assert_eq!(admitted, Applied::Empty);
    report(&mut f.tx, work, 2, RemoteResult::Started);
    (f, work)
}

pub(super) fn retired_lease(tx: &MemoryTransaction, work: PermanentWork) -> bool {
    crate::cluster_records::retired_container_execution(tx, work)
        .unwrap()
        .is_some()
}

#[test]
fn a_linux_vm_waits_for_the_host_with_its_disk_and_runs_there() {
    let mut f = vm_with_disk();
    let vm = f.service;
    // Neither host's software knows VMs, and the first one lacks the disk.
    assert!(matches!(
        steps(&f.tx, f.owner, vm)[..],
        [RemotePlacementStep::Blocked { .. }]
    ));
    let mut diskless = f.tx.clone();
    let mut node = fixture_node(&diskless, HOST);
    node.cluster.roles.host.remove(&HostRole::Vm);
    put_node(&mut diskless, node);
    assert_eq!(
        steps(&diskless, f.owner, vm),
        [blocked(PlacementBlockReason::HostOutdated)]
    );
    // Another host cannot help: the disk is not there. The reason names what
    // the host with the disk lacks.
    report_features(&mut f.tx, HOST, &[LINUX_VM_FEATURE]);
    assert_eq!(
        steps(&f.tx, f.owner, vm),
        [blocked(PlacementBlockReason::HostOutdated)]
    );
    drive(&mut f.tx, vm);
    assert_eq!(assigned(&f.tx, vm, 0), None);
    report_features(
        &mut f.tx,
        SECOND,
        &[VM_RUNTIME_ABSENT, SERVICE_IMAGE_FEATURE],
    );
    assert_eq!(
        steps(&f.tx, f.owner, vm),
        [blocked(PlacementBlockReason::RoleMissing)]
    );
    report_features(&mut f.tx, SECOND, &[LINUX_VM_FEATURE]);
    assert_eq!(steps(&f.tx, f.owner, vm), [PENDING]);

    drive(&mut f.tx, vm);
    let work = work(&f.tx, vm, 0);
    assert_eq!(steps(&f.tx, f.owner, vm), [placed(SECOND)]);
    // The disk comes before the start.
    assert!(dispatch(&f.tx, SECOND, None).0.is_none());
    // A host that lost its runtime since does not get to hold it.
    report_features(&mut f.tx, SECOND, &[VM_RUNTIME_BROKEN]);
    assert_eq!(f.volume_work(), None);
    assert_eq!(
        steps(&f.tx, f.owner, vm),
        [blocked(PlacementBlockReason::RoleMissing)]
    );
    report_features(&mut f.tx, SECOND, &[LINUX_VM_FEATURE]);
    assert_eq!(f.volume_work(), Some(RemoteVolumeWork::Grant { work }));
    f.attach_to(work);
    let offered = dispatch(&f.tx, SECOND, None).0.unwrap();
    assert_eq!(offered.spec.kind(), PermanentKind::Vm);
    assert!(offered.images.is_empty());
    report(&mut f.tx, work, 1, RemoteResult::Accepted);

    // The lease is for this VM as written, on a host that may run VMs.
    let admission = |spec: &PermanentSpec| {
        container_admission(work, container_launch_digest(spec, &offered.images))
    };
    assert_eq!(checked_admission(&f.tx, &admission(&offered.spec)), Ok(()));
    let mut larger = offered.spec.clone();
    let PermanentConfig::Vm(settings) = &mut larger.workload else {
        unreachable!()
    };
    settings.resources.cpu_millicores += 1;
    assert_eq!(
        checked_admission(&f.tx, &admission(&larger)),
        Err(LeaseRefusal::NotAdmitted)
    );
    let mut node = fixture_node(&f.tx, SECOND);
    node.cluster.roles.host.remove(&HostRole::Vm);
    put_node(&mut f.tx, node);
    assert_eq!(
        checked_admission(&f.tx, &admission(&offered.spec)),
        Err(LeaseRefusal::NotAdmitted)
    );
}

#[test]
fn a_linux_vm_looks_up_the_names_of_its_project() {
    let (mut f, work) = running_vm();
    let names = |tx: &_, work: PermanentWork| {
        read_as(
            tx,
            Actor::Node(work.node()),
            QueryKind::ProjectEndpoints { consumer: work },
        )
        .map(|view| {
            let View::ProjectEndpoints(page) = view else {
                panic!("no project view");
            };
            let names = crate::network::project_endpoint_aliases(tx, &page).unwrap();
            assert_eq!(names.len(), page.endpoints.len());
            (page.endpoints.iter().map(|row| row.service_id)).collect::<Vec<_>>()
        })
    };
    // It is one of the names itself, until its host has not been heard for
    // a while. That never spoils the names of the others.
    let vm = f.service.id;
    // It and a service of the project find each other.
    let mut both = f.tx.clone();
    let service = f.other_service;
    let pinned = RemotePlacement::ResolveImages {
        failure: None,
        object: service,
        generation: 1,
        images: Some(images()),
    };
    resource_reply(remote(&mut both, CONTROL, pinned));
    for host in [HOST, SECOND] {
        let mut features = SERVICE_FEATURES.to_vec();
        features.push(LINUX_VM_FEATURE);
        report_features(&mut both, host, &features);
        attest(&mut both, host);
    }
    drive(&mut both, service);
    let server = self::work(&both, service, 0);
    for (sequence, result) in [(1, RemoteResult::Accepted), (2, RemoteResult::Started)] {
        report(&mut both, server, sequence, result);
    }
    let mut all = vec![vm, service.id];
    all.sort_unstable();
    for asking in [work, server] {
        assert_eq!(names(&both, asking), Ok(all.clone()));
    }
    // It does so from a host that runs VMs only, and only while it runs.
    let mut node = fixture_node(&f.tx, SECOND);
    node.cluster.roles.host.remove(&HostRole::Container);
    put_node(&mut f.tx, node);
    assert_eq!(names(&f.tx, work), Ok(vec![vm]));
    let mut silent = f.tx.clone();
    tick(&mut silent, 60);
    assert_eq!(names(&silent, work), Ok(vec![]));
    let mut other = work;
    other.permit.id += 1;
    assert_eq!(names(&f.tx, other), Err(ErrorCode::NotFound));
    stop(&mut f.tx, f.owner, f.service, 50);
    assert_eq!(names(&f.tx, work), Err(ErrorCode::NotFound));
}

#[test]
fn a_host_that_runs_only_vms_joins_the_network_of_its_project() {
    let (mut f, _) = running_vm();
    let project = f.service.collection.project().unwrap();
    // HOST holds an address there that belongs to no VM.
    let mut plan = Plan::new(Applied::Empty);
    assert!(project_network::reserve(&mut plan, &f.tx, project, HOST, id(1_405)).is_ok());
    for (key, value) in plan.writes {
        f.tx.put(key, value).unwrap();
    }
    for host in [HOST, SECOND] {
        let mut node = fixture_node(&f.tx, host);
        assert!(node.cluster.roles.host.remove(&HostRole::Container));
        put_node(&mut f.tx, node);
    }
    let network = committed_project_network(&f.tx, project).unwrap().unwrap();
    let mut activate = |node| {
        let slice = network.slices().find(|slice| slice.node == node).unwrap();
        let command = Command::V2(CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::RemotePlacement {
                controller: CONTROL,
                time: SAMPLE,
                action: Box::new(RemotePlacement::ActivateNetwork {
                    project,
                    node,
                    generation: slice.generation,
                    range_base: "10.161.0.0".parse().unwrap(),
                    range_prefix: 24,
                }),
                secret_files: true,
                service_steps: false,
            },
        });
        // The log applies a leader's command under these rules.
        let Outcome::V1(outcome) =
            apply_under(&mut f.tx, command, CommandRules::OwnersBuild).unwrap();
        outcome
    };
    assert_eq!(
        activate(HOST),
        Applied::Rejected(ErrorCode::PermanentReportAuthority)
    );
    assert_eq!(activate(SECOND), Applied::Empty);
}

#[test]
fn a_linux_vm_that_ended_by_itself_starts_again_beside_its_disk() {
    let (mut f, first) = running_vm();
    let vm = f.service;
    // A VM is one machine: there is no second member to report.
    assert_eq!(
        remote(
            &mut f.tx,
            CONTROL,
            RemotePlacement::Report {
                progress: RemoteProgress {
                    work: first,
                    sequence: 3,
                    result: RemoteResult::Exited {
                        container: 1,
                        exit_status: 0,
                    },
                },
                enrolment_key: HOST_KEY.into(),
            },
        ),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    report(
        &mut f.tx,
        first,
        3,
        RemoteResult::Exited {
            container: 0,
            exit_status: 0,
        },
    );
    assert!(retired_lease(&f.tx, first));
    resource_reply(f.cleanup());
    f.detach(first);
    resource_reply(f.cleanup());

    // Its room is kept while it waits for its turn.
    let view = execution(&f.tx, vm, 0);
    assert!(view.restart_blocked && view.restart_reserved);
    drive(&mut f.tx, vm);
    assert_eq!(assigned(&f.tx, vm, 0), Some(SECOND.node_id));
    assert!(permanent::report_permit(&f.tx, vm, 0).unwrap().is_none());
    tick(&mut f.tx, 10);
    attest(&mut f.tx, SECOND);
    drive(&mut f.tx, vm);
    let next = work(&f.tx, vm, 0);
    assert_eq!(next.node(), SECOND);
    assert!(next.permit.id > first.permit.id);
    assert!(runnable(&f.tx, next));
}

#[test]
fn a_linux_vm_turned_off_gives_back_its_room_and_keeps_its_disk() {
    let (mut f, first) = running_vm();
    let vm = f.service;
    let before = held(&f.tx, vm);
    let off = stop(&mut f.tx, f.owner, vm, 50);
    assert_eq!(only(&off).kind, PermanentConditionType::Stopping);
    assert!(!runnable(&f.tx, first));
    drive(&mut f.tx, vm);
    assert_eq!(held(&f.tx, vm), before);
    report(&mut f.tx, first, 3, RemoteResult::Absent);
    assert!(retired_lease(&f.tx, first));
    drive(&mut f.tx, vm);
    // The disk is still in use until its host let go of it.
    assert_eq!(assigned(&f.tx, vm, 0), Some(SECOND.node_id));
    f.detach(first);
    drive(&mut f.tx, vm);
    assert_eq!(
        only(&shown(&f.tx, f.owner, vm)).kind,
        PermanentConditionType::Stopped
    );
    assert_eq!(assigned(&f.tx, vm, 0), None);
    assert_eq!(held(&f.tx, vm), before - 1);
    let disk = f.copy();

    confirm_network_cleanup(&mut f.tx, vm, SECOND);
    start(&mut f.tx, f.owner, vm, 51);
    // The disk keeps the VM on its host, which has to be in contact.
    attest(&mut f.tx, SECOND);
    drive(&mut f.tx, vm);
    let next = work(&f.tx, vm, 0);
    assert_eq!(next.node(), SECOND);
    assert!(next.permit.id > first.permit.id);
    assert_eq!(f.copy(), disk);
}

fn door(tx: &MemoryTransaction, actor: Actor, vm: Object) -> Result<ClientTarget, ErrorCode> {
    let kind = QueryKind::VmTarget {
        object: vm,
        door: VmDoor::Screen,
    };
    read_as(tx, actor, kind).map(|view| match view {
        View::ClientTarget(target) => target,
        other => panic!("{other:?}"),
    })
}

#[test]
fn only_an_admin_of_its_project_enters_a_running_vm() {
    let (mut f, first) = running_vm();
    let vm = f.service;
    let project = vm.collection.project().unwrap();
    let expected = ClientTarget {
        principal: ClientPrincipal::Account(id(120)),
        door: ClientDoor::Screen {},
        copies: vec![first],
    };
    assert_eq!(door(&f.tx, f.owner, vm), Ok(expected.clone()));
    let ssh = QueryKind::VmTarget {
        object: vm,
        door: VmDoor::Ssh,
    };
    let View::ClientTarget(ssh) = read_as(&f.tx, f.owner, ssh).unwrap() else {
        panic!("a client target")
    };
    assert_eq!(ssh.door, ClientDoor::Port(22));
    // A service has no screen.
    assert_eq!(
        door(&f.tx, f.owner, f.other_service),
        Err(ErrorCode::NotFound)
    );

    let (person, account) = put_person(&mut f.tx, 77, false);
    let (operator, _) = put_person(&mut f.tx, 78, true);
    assert_eq!(door(&f.tx, person, vm), Err(ErrorCode::NotFound));
    assert_eq!(door(&f.tx, operator, vm), Err(ErrorCode::NotFound));
    for (role, allowed) in [
        (ProjectRole::Admin, true),
        (ProjectRole::Member, false),
        (ProjectRole::Viewer, false),
    ] {
        put_tenant(
            &mut f.tx,
            project,
            &[
                (id(120), OrganisationRole::Owner, ProjectRole::Admin),
                (account, OrganisationRole::Member, role),
            ],
        );
        let entered = door(&f.tx, person, vm);
        let expected = if allowed {
            Ok(ClientTarget {
                principal: ClientPrincipal::Account(account),
                ..expected.clone()
            })
        } else {
            // They do not learn that it exists.
            Err(ErrorCode::NotFound)
        };
        assert_eq!(entered, expected, "{role:?}");
    }

    // A machine that is turned off lets nobody in.
    stop(&mut f.tx, f.owner, vm, 60);
    assert_eq!(door(&f.tx, f.owner, vm).unwrap().copies, []);
}

#[test]
fn a_restored_linux_vm_starts_again_beside_its_disk() {
    use super::restored_control::{MARGIN, offer_again, restore};
    let (mut f, first) = running_vm();
    let vm = f.service;
    let disk = f.copy();
    let superseded = restore(&mut f.tx);
    assert_eq!((superseded.executions, superseded.volumes), (1, 1));
    assert!(retired_lease(&f.tx, first));
    // A host that ran a later edit refuses it unless its generation is higher.
    let raised = first.permit.generation + MARGIN;
    let value = permanent::row(&f.tx, vm).ok().unwrap();
    assert_eq!(value.generation, raised);
    let released = f.copy();
    assert_eq!((released.attachment, released.dispatch), (None, None));
    assert!(released.epoch >= disk.epoch + MARGIN);
    assert_eq!(released.id, disk.id);

    attest(&mut f.tx, HOST);
    attest(&mut f.tx, SECOND);
    let permit = offer_again(&mut f.tx, vm).unwrap();
    let next = work(&f.tx, vm, 0);
    assert_eq!((next.permit, next.node()), (permit, SECOND));
    assert!(next.permit.id > first.permit.id + MARGIN);
    assert_eq!(next.permit.generation, raised);
    let grant = Mutation::GrantVolumeAttachments { work: next };
    assert_eq!(f.on_host(20, grant), Applied::Empty);
    let exposure = VolumeExposure::Path;
    let attach = f.begin(21, VolumeOperation::Attach { exposure });
    let Applied::VolumeDispatch(attach) = attach else {
        panic!("{attach:?}")
    };
    assert!(attach.epoch > disk.epoch + MARGIN);
    assert_eq!(attach.consumer, Some(next));
    assert!(matches!(
        f.report_volume(22, VolumeEvent::Attached),
        Applied::Resource(Resource::Volume(_))
    ));
    attest(&mut f.tx, SECOND);
    assert_eq!(dispatch(&f.tx, SECOND, None).0.unwrap().work, next);
}

#[test]
fn a_restored_linux_vm_that_was_turned_off_stays_off() {
    use super::restored_control::restore;
    let (mut f, first) = running_vm();
    let vm = f.service;
    stop(&mut f.tx, f.owner, vm, 50);
    assert_eq!(restore(&mut f.tx).executions, 1);
    assert!(retired_lease(&f.tx, first));
    attest(&mut f.tx, SECOND);
    drive(&mut f.tx, vm);
    assert_eq!(assigned(&f.tx, vm, 0), None);
    assert_eq!(
        only(&shown(&f.tx, f.owner, vm)).kind,
        PermanentConditionType::Stopped
    );
}

/// A drain moves services one by one, but a VM has nowhere to go: its host
/// ends it with the next floor, not once its lease has run out.
#[test]
fn a_linux_vm_leaves_a_draining_host_at_once() {
    let (mut f, first) = running_vm();
    let floor = |tx: &MemoryTransaction| {
        read_as(
            tx,
            Actor::Internal,
            QueryKind::ContainerFenceFloor {
                node: SECOND,
                executions: vec![id(33)],
            },
        )
        .unwrap()
    };
    assert!(runnable(&f.tx, first));
    assert_eq!(floor(&f.tx), View::ContainerFenceFloor(Vec::new()));
    set_draining(&mut f, 60, true);
    assert_eq!(floor(&f.tx), View::ContainerFenceFloor(vec![id(33)]));
    assert!(!runnable(&f.tx, first));
}

/// A machine holds its place for a virtual machine also while that is off, and
/// says so to an operator only.
#[test]
fn a_host_says_what_it_holds_until_that_is_gone() {
    let (mut f, _) = running_vm();
    let held = |tx: &MemoryTransaction, actor| {
        let kind = QueryKind::NodeWork {
            node_id: SECOND.node_id,
        };
        read_as(tx, actor, kind)
    };
    let operator = Actor::Session(verifier(1));
    let View::NodeWork(seen) = held(&f.tx, operator).unwrap() else {
        panic!("not the work of a machine")
    };
    assert!(!seen.draining);
    let kinds: Vec<_> = seen.work.iter().map(|work| work.kind).collect();
    assert_eq!(kinds, [canaveral_domain_cluster::WorkKind::Vm]);
    // Without a role it takes no work, and nobody can drain it.
    let mut roleless = f.tx.clone();
    let mut node = fixture_node(&roleless, SECOND);
    node.cluster.roles.host.clear();
    put_node(&mut roleless, node);
    let View::NodeWork(seen) = held(&roleless, operator).unwrap() else {
        panic!("not the work of a machine")
    };
    assert!(seen.draining);
    set_draining(&mut f, 60, true);
    let View::NodeWork(seen) = held(&f.tx, operator).unwrap() else {
        panic!("not the work of a machine")
    };
    assert_eq!((seen.draining, seen.work.len()), (true, 1));
    assert!(held(&f.tx, Actor::Node(SECOND)).is_err());
}

fn set_draining(f: &mut ServiceWithVolume, at: u64, draining: bool) {
    let version = fixture_node(&f.tx, SECOND).version;
    let drain = Mutation::SetNodeDraining {
        node: SECOND,
        draining,
    };
    let drained = run(
        &mut f.tx,
        command(Actor::Session(verifier(1)), at, Some(version), drain),
    );
    assert!(matches!(drained, Applied::Resource(Resource::Node(_))));
    // The host stays in contact.
    attest(&mut f.tx, SECOND);
}

/// What an upgrade waits for before it takes the machine down.
fn still_leaving(f: &ServiceWithVolume) -> usize {
    let View::NodeMaintenance(report) = read_as(
        &f.tx,
        Actor::Session(verifier(1)),
        QueryKind::NodeMaintenance,
    )
    .unwrap() else {
        panic!("not a maintenance report")
    };
    let host = report
        .items
        .iter()
        .find(|entry| entry.node_id == SECOND.node_id);
    host.unwrap().leaving.len()
}

/// The first offer after the VM ended, or never started, only clears its old
/// permit, and control asks for it by itself.
fn clear_permit(f: &mut ServiceWithVolume, old: PermanentWork) {
    let next = plan_visit(&execution(&f.tx, old.object, 0), None, 0);
    assert!(matches!(next, VisitAction::CleanupOffer { .. }), "{next:?}");
    assert!(matches!(offer_again(f, old), Applied::Resource(_)));
}

fn offer_again(f: &mut ServiceWithVolume, old: PermanentWork) -> Applied {
    let offer = RemotePlacement::Offer {
        object: old.object,
        replica: 0,
        generation: old.permit.generation,
        node: old.node(),
    };
    remote(&mut f.tx, CONTROL, offer)
}

/// A host reports only on work that control still hands it.
fn handed_out(f: &ServiceWithVolume, work: PermanentWork) -> bool {
    let next = dispatch(&f.tx, work.node(), None).0;
    next.is_some_and(|next| next.work == work)
}

/// The VM is off and nothing of it holds the host back. Its disk keeps it
/// there, and the host takes nothing new.
fn assert_drained(f: &mut ServiceWithVolume, old: PermanentWork) {
    assert_eq!(still_leaving(f), 0, "the machine can go down now");
    assert_eq!(
        offer_again(f, old),
        Applied::Rejected(ErrorCode::PermanentReportAuthority)
    );
    assert_eq!(dispatch(&f.tx, SECOND, None).0, None);
}

fn assert_back(f: &mut ServiceWithVolume, old: PermanentWork, disk: Uuid) {
    drive(&mut f.tx, old.object);
    let next = work(&f.tx, old.object, 0);
    assert_eq!(next.node(), SECOND);
    assert!(next.permit.id > old.permit.id);
    assert_eq!(f.copy().id, disk);
}

/// The host says that the VM ended while it drains or only afterwards. Either
/// way the VM stays off during the drain and comes back beside its disk.
#[test]
fn a_linux_vm_comes_back_after_its_host_was_drained() {
    for ended_during_the_drain in [true, false] {
        let (mut f, first) = running_vm();
        let disk = f.copy().id;
        set_draining(&mut f, 60, true);
        assert_eq!(still_leaving(&f), 1);
        assert!(handed_out(&f, first));
        if ended_during_the_drain {
            report(&mut f.tx, first, 3, RemoteResult::Absent);
            assert!(retired_lease(&f.tx, first));
            f.detach(first);
            clear_permit(&mut f, first);
            assert_drained(&mut f, first);
        }
        set_draining(&mut f, 61, false);
        if !ended_during_the_drain {
            assert!(!runnable(&f.tx, first));
            assert!(handed_out(&f, first));
            report(&mut f.tx, first, 3, RemoteResult::Absent);
            assert!(retired_lease(&f.tx, first));
            f.detach(first);
        }
        assert_back(&mut f, first, disk);
    }
}

/// The drain can begin before the host took the VM, which can take a while
/// when its disk is prepared first.
#[test]
fn a_linux_vm_that_a_drain_caught_before_its_start_comes_back() {
    for cleared_during_the_drain in [true, false] {
        let mut f = vm_with_disk();
        for host in [HOST, SECOND] {
            report_features(&mut f.tx, host, &[LINUX_VM_FEATURE]);
        }
        drive(&mut f.tx, f.service);
        let first = work(&f.tx, f.service, 0);
        let disk = f.copy().id;
        set_draining(&mut f, 60, true);
        assert_eq!(still_leaving(&f), 1);
        assert!(!handed_out(&f, first));
        if cleared_during_the_drain {
            clear_permit(&mut f, first);
            assert_drained(&mut f, first);
        }
        set_draining(&mut f, 61, false);
        assert_back(&mut f, first, disk);
    }
}

/// Here the host has already attached the disk. Its permit stays until the
/// host let go of it.
#[test]
fn a_linux_vm_that_a_drain_caught_with_its_disk_attached_comes_back() {
    let mut f = vm_with_disk();
    for host in [HOST, SECOND] {
        report_features(&mut f.tx, host, &[LINUX_VM_FEATURE]);
    }
    drive(&mut f.tx, f.service);
    let first = work(&f.tx, f.service, 0);
    let disk = f.copy().id;
    f.attach_to(first);
    set_draining(&mut f, 60, true);
    let asked = offer_again(&mut f, first);
    assert!(!matches!(asked, Applied::Rejected(_)), "{asked:?}");
    assert_eq!(work(&f.tx, f.service, 0), first, "the disk is still there");
    f.detach(first);
    clear_permit(&mut f, first);
    assert_drained(&mut f, first);
    set_draining(&mut f, 61, false);
    assert_back(&mut f, first, disk);
}

/// The host cannot look an own image up, so it comes with the work.
#[test]
fn a_vm_brings_the_address_of_its_own_image_to_its_host() {
    let mut f = vm_with_disk();
    let project = f.service.collection.project().unwrap();
    let elsewhere = ProjectScope {
        project_id: id(1_411),
        ..project
    };
    let Some(Resource::Permanent(vm)) = object_resource(&f.tx, f.service).unwrap() else {
        panic!("expected the VM");
    };
    let PermanentConfig::Vm(settings) = &vm.spec.workload else {
        unreachable!()
    };
    let image = settings.boot.image().id;
    let spec = OwnImageSpec {
        name: "Our base".into(),
        architecture: "aarch64".into(),
        source: "https://images.example.com/base.qcow2".into(),
        checksum: format!("sha256:{}", "ab".repeat(32)),
        download_bytes: None,
        format: OwnImageFormat::Qcow2,
    };
    for host in [HOST, SECOND] {
        report_features(&mut f.tx, host, &[LINUX_VM_FEATURE]);
    }
    drive(&mut f.tx, f.service);
    f.attach_to(work(&f.tx, f.service, 0));
    // The same ID in another project says nothing about this one.
    for (project, expected) in [(elsewhere, None), (project, Some(&spec))] {
        put_resource(
            &mut f.tx,
            Subject::Object(own_image_object(project, image)),
            Resource::OwnImage(Box::new(OwnImage {
                id: image,
                project,
                version: 1,
                spec: spec.clone(),
            })),
        );
        let offered = dispatch(&f.tx, SECOND, None).0.unwrap();
        assert_eq!(offered.own_image.as_deref(), expected);
        // An executor from before this field reads the work without it.
        let written = serde_json::to_value(&offered).unwrap();
        assert_eq!(written.get("ownImage").is_some(), expected.is_some());
    }
}

/// A supervisor starts a VM that moves between hosts. What the executor says
/// about its own runtime means nothing for it.
#[test]
fn a_vm_of_a_supervisor_needs_no_runtime_of_the_executor() {
    let mut f = vm_with_disk();
    report_features(&mut f.tx, SECOND, &[LINUX_VM_FEATURE]);
    drive(&mut f.tx, f.service);
    let lacks = |tx: &MemoryTransaction| {
        let value = permanent::row(tx, f.service).ok().unwrap();
        crate::apply::container::placement::lacks_runtime(tx, SECOND.node_id, f.service, &value)
            .unwrap()
    };
    assert!(!lacks(&f.tx));
    for reported in [VM_RUNTIME_ABSENT, VM_RUNTIME_BROKEN] {
        report_features(&mut f.tx, SECOND, &[reported]);
        assert!(lacks(&f.tx));
        let mut moves = f.tx.clone();
        moves
            .put(
                RecordKey::PermanentProtection(f.service),
                Record::PermanentProtection(PermanentProtection::FailoverProtected),
            )
            .unwrap();
        assert!(!lacks(&moves));
    }
}
