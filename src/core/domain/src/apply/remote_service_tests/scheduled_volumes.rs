use super::*;

struct Fixture {
    tx: MemoryTransaction,
    service: Object,
    owner: Actor,
    desired: PermanentSpec,
    sequence: u64,
}

impl Fixture {
    fn new() -> Self {
        let (mut tx, service, owner, desired) = fixture_with_hosts(&[HOST, SECOND], 1, None);
        for actor in [HOST, SECOND] {
            Self::room(&mut tx, actor, 8192);
            attest(&mut tx, actor);
        }
        Self {
            tx,
            service,
            owner,
            desired,
            sequence: 10,
        }
    }

    fn room(tx: &mut MemoryTransaction, actor: NodeActor, bytes: u64) {
        let mut node = fixture_node(tx, actor);
        node.cluster.roles.host.insert(HostRole::Volume);
        node.cluster.budgets.volume_bytes = bytes;
        node.inventory.disk = Some(DiskInventory {
            total_bytes: 32768,
            available_bytes: 32768,
        });
        put_node(tx, node);
    }

    fn volume(&mut self, number: u128) -> Object {
        let object = volume_object(self.service.collection.project().unwrap(), id(number));
        self.sequence += 1;
        assert!(matches!(
            run(
                &mut self.tx,
                command(
                    self.owner,
                    self.sequence,
                    None,
                    Mutation::CreateVolume {
                        object,
                        spec: VolumeSpec {
                            name: String::new(),
                            placement: VolumePlacement::Scheduled,
                            size_bytes: 4096,
                        },
                        snapshot_id: None,
                        manager: PermanentManager::Direct,
                    },
                ),
            ),
            Applied::Resource(Resource::Volume(_))
        ));
        object
    }

    fn attach(&mut self, volumes: &[Object]) {
        let PermanentConfig::Service(service) = &mut self.desired.workload else {
            unreachable!()
        };
        service.containers[0].volumes = volumes
            .iter()
            .map(|volume| ServiceVolumeRef {
                id: volume.id,
                destination: None,
            })
            .collect();
        edit_consumer(
            &mut self.tx,
            self.service,
            self.owner,
            &self.desired,
            &mut self.sequence,
        );
        for actor in [HOST, SECOND] {
            attest(&mut self.tx, actor);
        }
    }

    fn plan(&self, object: Object) -> Option<VolumeAllocation> {
        planned_volume(&self.tx, object)
    }

    fn allocate(&mut self, object: Object, plan: VolumeAllocation) {
        self.sequence += 1;
        assert!(matches!(
            run(
                &mut self.tx,
                command(
                    Actor::Node(CONTROL),
                    self.sequence,
                    Some(plan.volume_version),
                    Mutation::AllocateVolume {
                        object,
                        node: plan.node,
                        expected_ledger: plan.ledger_revision,
                        copy_id: id(50_000 + u128::from(self.sequence)),
                    },
                ),
            ),
            Applied::Resource(Resource::Volume(_))
        ));
    }
}

pub(super) fn edit_consumer(
    tx: &mut MemoryTransaction,
    object: Object,
    owner: Actor,
    desired: &PermanentSpec,
    sequence: &mut u64,
) {
    *sequence += 1;
    let version = permanent::row(tx, object).ok().unwrap().version;
    resource_reply(run(
        tx,
        command(
            owner,
            *sequence,
            Some(version),
            Mutation::EditPermanent {
                object,
                manager: PermanentManager::Direct,
                patch: serde_json::to_value(desired).unwrap(),
            },
        ),
    ));
}

pub(super) fn planned_volume(tx: &MemoryTransaction, object: Object) -> Option<VolumeAllocation> {
    let View::VolumeAllocation(plan) =
        read_as(tx, Actor::Node(CONTROL), QueryKind::PlanVolume { object }).unwrap()
    else {
        panic!("expected volume placement");
    };
    plan
}

#[test]
fn scheduled_volume_waits_for_a_consumer() {
    let mut f = Fixture::new();
    let volume = f.volume(1500);
    assert_eq!(f.plan(volume), None);
    f.attach(&[volume]);
    assert_eq!(f.plan(volume).unwrap().node, HOST);
}

#[test]
fn scheduled_volume_skips_a_host_without_live_mesh_admission() {
    let mut f = Fixture::new();
    let volume = f.volume(1500);
    f.attach(&[volume]);
    let mut dead = fixture_node(&f.tx, HOST);
    // Loss of the advertised identity invalidates the old live grant.
    dead.cluster.identity.revision += 1;
    put_node(&mut f.tx, dead);
    assert_eq!(f.plan(volume).unwrap().node, SECOND);
}

#[test]
fn scheduled_volume_skips_the_wrong_architecture() {
    let mut f = Fixture::new();
    let volume = f.volume(1500);
    f.attach(&[volume]);
    let mut wrong = fixture_node(&f.tx, HOST);
    wrong.inventory.architecture = "x86_64".into();
    put_node(&mut f.tx, wrong);
    assert_eq!(f.plan(volume).unwrap().node, SECOND);
}

#[test]
fn scheduled_volume_needs_room_for_the_workload() {
    let mut f = Fixture::new();
    let volume = f.volume(1500);
    let PermanentConfig::Service(service) = &mut f.desired.workload else {
        unreachable!()
    };
    service.containers[0].resources.memory_bytes = 128;
    f.attach(&[volume]);
    let healthy = fixture_node(&f.tx, HOST);
    let mut cpu_full = healthy.clone();
    cpu_full.cluster.budgets.permanent.cpu_millicores = 0;
    put_node(&mut f.tx, cpu_full);
    assert_eq!(f.plan(volume).unwrap().node, SECOND);
    let mut memory_full = healthy;
    memory_full.cluster.budgets.permanent.memory_bytes = 0;
    put_node(&mut f.tx, memory_full);
    assert_eq!(f.plan(volume).unwrap().node, SECOND);
}

#[test]
fn scheduled_volumes_fit_together_before_either_is_allocated() {
    let mut f = Fixture::new();
    Fixture::room(&mut f.tx, HOST, 4096);
    let first = f.volume(1500);
    let second = f.volume(1501);
    f.attach(&[first, second]);
    assert_eq!(f.plan(first).unwrap().node, SECOND);
    assert_eq!(f.plan(second).unwrap().node, SECOND);
}

#[test]
fn scheduled_volume_added_later_follows_the_existing_copy() {
    let mut f = Fixture::new();
    let first = f.volume(1500);
    let second = f.volume(1501);
    f.attach(&[first]);
    let mut first_host = fixture_node(&f.tx, HOST);
    first_host.inventory.architecture = "x86_64".into();
    put_node(&mut f.tx, first_host.clone());
    let allocated = f.plan(first).unwrap();
    assert_eq!(allocated.node, SECOND);
    f.allocate(first, allocated);
    first_host.inventory.architecture = "aarch64".into();
    put_node(&mut f.tx, first_host);

    f.attach(&[first, second]);
    assert_eq!(f.plan(second).unwrap().node, SECOND);
}

#[test]
fn a_new_plan_changes_target_if_the_first_host_stops_answering() {
    let mut f = Fixture::new();
    let volume = f.volume(1500);
    f.attach(&[volume]);
    let initial = f.plan(volume).unwrap();
    assert_eq!(initial.node, HOST);

    for _ in 0..5 {
        let expected_at = maintenance::clock(&f.tx).unwrap().at;
        let result = apply(
            &mut f.tx,
            Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 0,
                operation: None,
                if_match: None,
                mutation: Mutation::AdvanceClock {
                    expected_at,
                    elapsed_seconds: 1,
                },
            }),
        )
        .unwrap();
        assert_eq!(result, Outcome::V1(Applied::Empty));
    }
    attest(&mut f.tx, SECOND);
    let retry = f.plan(volume).unwrap();
    assert_eq!(retry.node, SECOND);
    assert_eq!(retry.volume_version, initial.volume_version);
    f.allocate(volume, retry);
}

#[test]
fn scheduled_volume_discovery_preserves_control_local_work() {
    let mut f = Fixture::new();
    let volume = f.volume(1500);
    f.attach(&[volume]);
    let mut host = fixture_node(&f.tx, HOST);
    host.cluster.roles.control = true;
    put_node(&mut f.tx, host);
    let cursor = Some(LocalVolumeCursor::Volumes {
        project: volume.collection.project().unwrap(),
        after: None,
    });
    let local = read_as(
        &f.tx,
        Actor::Node(HOST),
        QueryKind::LocalVolumeCandidate { cursor },
    )
    .unwrap();
    assert!(
        matches!(local, View::LocalVolumeCandidate { object: Some(found), .. } if found == volume)
    );
}

#[test]
fn independent_scheduled_volumes_spread_across_hosts() {
    let mut f = Fixture::new();
    let first = f.volume(1500);
    let second = f.volume(1501);
    f.attach(&[first]);
    let plan = f.plan(first).unwrap();
    assert_eq!(plan.node, HOST);
    f.allocate(first, plan);

    f.service.id = id(1510);
    f.desired.name = "second-service".into();
    f.sequence += 1;
    resource_reply(run(
        &mut f.tx,
        command(
            f.owner,
            f.sequence,
            None,
            create(f.service, f.desired.clone(), PermanentManager::Direct),
        ),
    ));
    f.attach(&[second]);
    assert_eq!(f.plan(second).unwrap().node, SECOND);
}
