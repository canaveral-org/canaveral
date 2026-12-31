use super::*;
use std::fs;
use std::sync::{Arc, Mutex};

fn n(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn network(value: u128) -> Network {
    Network {
        project: ProjectId::try_from(Uuid::from_u128(value)).unwrap(),
        generation: n(1),
    }
}

fn spec(network: Network, number: u128) -> AttachmentSpec {
    AttachmentSpec {
        network,
        attachment: AttachmentId::try_from(Uuid::from_u128(number)).unwrap(),
        assignment: AssignmentId::try_from(Uuid::from_u128(number + 100)).unwrap(),
        service: "web".to_owned().try_into().unwrap(),
        replica: format!("web-{number}").try_into().unwrap(),
        egress: Egress::None,
        deadline: None,
    }
}

fn now(tick: u64) -> Deadline {
    Deadline {
        clock: Uuid::from_u128(192),
        millis: n(tick),
    }
}

#[derive(Default)]
struct Fixture {
    projects: BTreeMap<Network, Inventory>,
    boot: Option<Uuid>,
    removed: BTreeSet<Network>,
    calls: usize,
    lose_reply: bool,
    unavailable: bool,
    fail_project: Option<Network>,
    reject: Option<Refusal>,
    vanished: BTreeSet<AttachmentId>,
    partial_attach: bool,
    partial_port: Option<AttachmentId>,
    /// Hold the next renewal inside the engine for this long, after
    /// saying so on the channel.
    stall: Option<(std::time::Duration, std::sync::mpsc::Sender<()>)>,
    /// A routed engine: slices are routed over the mesh namespace.
    routed: bool,
    /// The boot clock reading, when a test moves it past the first tick.
    tick: Option<u64>,
    /// Addresses whose tracked flows were drained.
    drained: Vec<Ipv4Addr>,
}

#[derive(Default, Clone)]
struct Fake(Arc<Mutex<Fixture>>);

impl Engine for Fake {
    type Target = u64;
    fn target_identity(&self, value: &u64) -> Result<TargetIdentity, Error> {
        Ok(TargetIdentity {
            device: 1,
            inode: *value,
        })
    }
    fn now(&self) -> Result<Deadline, Error> {
        let engine = self.0.lock().unwrap();
        let mut clock = now(engine.tick.unwrap_or(1));
        if let Some(boot) = engine.boot {
            clock.clock = boot;
        }
        Ok(clock)
    }
    fn admit(&self, _: &AttachmentSpec, _: &u64) -> Result<(), Refusal> {
        self.0.lock().unwrap().reject.map_or(Ok(()), Err)
    }
    fn apply(
        &mut self,
        _: Uuid,
        effect: &Effect,
        before: Option<&Inventory>,
        after: &Inventory,
        _: Option<&u64>,
    ) -> Result<Confirmation, Error> {
        if matches!(effect, Effect::RenewDeadline(..)) {
            let stall = self.0.lock().unwrap().stall.take();
            if let Some((pause, started)) = stall {
                started.send(()).unwrap();
                std::thread::sleep(pause);
            }
        }
        let mut engine = self.0.lock().unwrap();
        if engine.unavailable
            || matches!(effect, Effect::RenewDeadline(endpoint, _)
                if engine.vanished.contains(&endpoint.spec.attachment))
            || (!matches!(effect, Effect::Fence(..))
                && (engine.fail_project == Some(after.network)
                    || engine.projects.get(&after.network) != before))
        {
            return Ok(Confirmation::Unknown);
        }
        engine.calls += 1;
        if let Effect::Attach(endpoint, ..) = effect {
            // A vanished peer stays in the rule inventory. Only the new
            // link is required for an Attach result.
            if engine.partial_port.is_some() || engine.vanished.contains(&endpoint.spec.attachment)
            {
                return Ok(Confirmation::Unknown);
            }
            if std::mem::take(&mut engine.partial_attach) {
                engine.partial_port = Some(endpoint.spec.attachment);
                return Ok(Confirmation::Unknown);
            }
        }
        if matches!(effect, Effect::Remove(..)) {
            engine.projects.remove(&after.network);
            engine.removed.insert(after.network);
        } else {
            let mut installed = after.clone();
            if matches!(effect, Effect::Fence(..)) {
                // A fence writes rules for the ports that still exist.
                let vanished = &engine.vanished;
                installed
                    .endpoints
                    .retain(|endpoint| !vanished.contains(&endpoint.spec.attachment));
            }
            engine.projects.insert(after.network, installed);
            if let Effect::Detach(endpoint) = effect {
                engine.vanished.remove(&endpoint.spec.attachment);
            }
        }
        let lost = std::mem::take(&mut engine.lose_reply);
        Ok(if lost {
            Confirmation::Unknown
        } else {
            Confirmation::Confirmed
        })
    }
    fn confirm(
        &mut self,
        _: Uuid,
        effect: &Effect,
        after: &Inventory,
    ) -> Result<Confirmation, Error> {
        let engine = self.0.lock().unwrap();
        let confirmed = match effect {
            Effect::Remove(..) => engine.removed.contains(&after.network),
            Effect::Attach(endpoint, ..) | Effect::RenewDeadline(endpoint, _) => {
                !engine.vanished.contains(&endpoint.spec.attachment)
                    && engine.projects.get(&after.network) == Some(after)
            }
            _ => engine.projects.get(&after.network) == Some(after),
        };
        Ok(if confirmed && !engine.unavailable {
            Confirmation::Confirmed
        } else {
            Confirmation::Unknown
        })
    }
    fn recover(
        &mut self,
        root: Uuid,
        effect: &Effect,
        before: Option<&Inventory>,
        after: &Inventory,
    ) -> Result<Confirmation, Error> {
        if self.confirm(root, effect, after)? == Confirmation::Confirmed {
            return Ok(Confirmation::Confirmed);
        }
        if matches!(effect, Effect::RenewDeadline(..)) {
            let mut engine = self.0.lock().unwrap();
            if engine.unavailable {
                return Ok(Confirmation::Unknown);
            }
            engine
                .projects
                .insert(after.network, before.ok_or(Error::Engine)?.clone());
            return Ok(Confirmation::Absent);
        }
        if let Effect::Attach(endpoint, ..) = effect {
            let mut engine = self.0.lock().unwrap();
            if engine.unavailable {
                return Ok(Confirmation::Unknown);
            }
            if engine.partial_port == Some(endpoint.spec.attachment) {
                engine.partial_port = None;
            }
            if engine.projects.get(&after.network) == Some(after)
                && engine.vanished.remove(&endpoint.spec.attachment)
            {
                engine
                    .projects
                    .insert(after.network, before.ok_or(Error::Engine)?.clone());
            }
            return Ok(if engine.projects.get(&after.network) == before {
                Confirmation::Absent
            } else {
                Confirmation::Unknown
            });
        }
        self.apply(root, effect, before, after, None)
    }
    fn gone(&mut self, _: Uuid, inventories: &[Inventory]) -> Result<bool, Error> {
        let engine = self.0.lock().unwrap();
        Ok(!engine.unavailable
            && engine.partial_port.is_none()
            // Local bridges and routed slices live in different namespaces;
            // an engine cannot certify the absence of the other mode's state.
            && inventories.iter().all(|inventory| {
                inventory.subnet.routed() == engine.routed
                    && !engine.projects.contains_key(&inventory.network)
            }))
    }
    fn check_range(&self, _: Uuid, _: Range, _: &[Inventory]) -> Result<(), Error> {
        Ok(())
    }
    fn routed(&self) -> bool {
        self.0.lock().unwrap().routed
    }
    fn drain_address(&self, address: Ipv4Addr) -> Result<(), Error> {
        self.0.lock().unwrap().drained.push(address);
        Ok(())
    }
    fn check_routed_range(&self, _: Uuid, _: Subnet, _: &[Inventory]) -> Result<(), Error> {
        if self.routed() {
            Ok(())
        } else {
            Err(Error::InvalidRange)
        }
    }
    fn audit(&mut self, root: Uuid, inventory: &Inventory) -> Result<Confirmation, Error> {
        if inventory.endpoints.iter().any(|endpoint| {
            self.0
                .lock()
                .unwrap()
                .vanished
                .contains(&endpoint.spec.attachment)
        }) {
            return Ok(Confirmation::Unknown);
        }
        self.confirm(
            root,
            &Effect::Ensure(inventory.network, inventory.subnet),
            inventory,
        )
    }
}

const RANGE: Range = Range {
    base: Ipv4Addr::new(10, 70, 0, 0),
    prefix: 24,
    project_prefix: 30,
};

fn directory() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

fn opened(
    dir: &tempfile::TempDir,
    engine: &Fake,
    floors: &AuthorityFloors,
) -> ProjectNetworks<Fake> {
    ProjectNetworks::open(
        &dir.path().canonicalize().unwrap(),
        RANGE,
        floors,
        engine.clone(),
    )
    .unwrap()
}

fn run(driver: &mut ProjectNetworks<Fake>, index: u64, command: Command) -> Outcome {
    let floors = driver.floors.clone();
    run_with(driver, index, command, &floors)
}

fn run_with(
    driver: &mut ProjectNetworks<Fake>,
    index: u64,
    command: Command,
    floors: &AuthorityFloors,
) -> Outcome {
    let target = match command {
        Command::Attach(_) | Command::AttachRouted(..) => Some(index),
        _ => None,
    };
    driver
        .execute(n(index), command, target.as_ref(), floors)
        .unwrap()
}

fn attach(
    driver: &mut ProjectNetworks<Fake>,
    index: u64,
    spec: AttachmentSpec,
) -> (AttachmentHandle, Ipv4Addr) {
    let Outcome::Attached(handle, address) = run(driver, index, Command::Attach(spec)) else {
        panic!("attachment was not created")
    };
    (handle, address)
}

fn detach(driver: &mut ProjectNetworks<Fake>, index: u64, handle: AttachmentHandle) -> Outcome {
    run(
        driver,
        index,
        Command::Detach(
            handle,
            DetachProof {
                retired: handle,
                evidence: n(index),
            },
        ),
    )
}

#[test]
fn every_operation_replays_and_conflicts_are_bound() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    let planned = run(&mut driver, 1, Command::Ensure(network));
    assert!(matches!(planned, Outcome::Ensured(_)));
    let endpoint = spec(network, 11);
    let (handle, address) = attach(&mut driver, 2, endpoint.clone());
    let commands = [
        (Command::Ensure(network), planned),
        (
            Command::Attach(endpoint.clone()),
            Outcome::Attached(handle, address),
        ),
        (Command::Ready(handle, true), Outcome::Updated),
        (
            Command::Detach(
                handle,
                DetachProof {
                    retired: handle,
                    evidence: n(4),
                },
            ),
            Outcome::Detached,
        ),
        (
            Command::Fence(network, endpoint.assignment),
            Outcome::Fenced,
        ),
        (Command::Remove(network), Outcome::Removed),
        (Command::Observe(network), Outcome::Observed(Vec::new())),
        (Command::Recover, Outcome::Observed(Vec::new())),
        (Command::Seal(n(1)), Outcome::Sealed),
    ];
    for (offset, (command, expected)) in commands.into_iter().enumerate() {
        let id = offset as u64 + 1;
        let mut floors = AuthorityFloors::empty();
        if let Command::Seal(through) = command {
            floors.sealed_through = Some(through);
        }
        assert_eq!(
            run_with(&mut driver, id, command.clone(), &floors),
            expected
        );
        drop(driver);
        driver = opened(&dir, &engine, &floors);
        assert_eq!(run(&mut driver, id, command), expected);
        assert_eq!(
            run(&mut driver, id, Command::Seal(n(12))),
            Outcome::Refused(Refusal::Conflict)
        );
    }
    assert_eq!(
        run(&mut driver, 1, Command::Ensure(network)),
        Outcome::Refused(Refusal::Retired)
    );
    assert_eq!(engine.0.lock().unwrap().calls, 6);
}

#[test]
fn journal_cuts_keep_intent_and_order_effects() {
    use journal::Boundary::*;
    let expected = [
        StageCommitted,
        WatermarkCommitted,
        CheckpointCommitted,
        Dispatch,
        StageCommitted,
        WatermarkCommitted,
        CheckpointCommitted,
    ];
    for cut in 0..=expected.len() {
        let dir = directory();
        let engine = Fake::default();
        let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
        driver.journal.trace.clear();
        driver.journal.cut = (cut < expected.len()).then_some(cut);
        let network = network(1);
        let result = driver.execute(
            n(1),
            Command::Ensure(network),
            None,
            &AuthorityFloors::empty(),
        );
        assert_eq!(result.is_err(), cut < expected.len());
        assert_eq!(
            driver.journal.trace,
            expected[..(cut + 1).min(expected.len())]
        );
        let calls = usize::from(cut >= 4);
        assert_eq!(engine.0.lock().unwrap().calls, calls);
        drop(driver);
        let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
        run(&mut driver, 9, Command::Recover);
        let replay = run(&mut driver, 1, Command::Ensure(network));
        assert!(matches!(replay, Outcome::Ensured(_)));
        assert_eq!(engine.0.lock().unwrap().calls, 1);
    }
}

#[test]
fn address_reuse_requires_proven_detach() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    let (first, address) = attach(&mut driver, 2, spec(network, 11));
    assert_eq!(
        run(&mut driver, 3, Command::Remove(network)),
        Outcome::Refused(Refusal::NotEmpty)
    );
    assert_eq!(
        run(&mut driver, 4, Command::Attach(spec(network, 12))),
        Outcome::Refused(Refusal::Capacity)
    );
    engine.0.lock().unwrap().lose_reply = true;
    assert_eq!(
        detach(&mut driver, 5, first),
        Outcome::Refused(Refusal::Held)
    );
    assert_eq!(
        run(&mut driver, 6, Command::Attach(spec(network, 12))),
        Outcome::Refused(Refusal::Held)
    );
    drop(driver);
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    run(&mut driver, 7, Command::Recover);
    assert_eq!(detach(&mut driver, 5, first), Outcome::Detached);
    assert_eq!(
        run(&mut driver, 8, Command::Attach(spec(network, 11))),
        Outcome::Refused(Refusal::Retired)
    );
    let (second, reused) = attach(&mut driver, 9, spec(network, 12));
    assert_eq!(reused, address);
    assert_ne!(second, first);
    assert_eq!(
        run(
            &mut driver,
            10,
            Command::Detach(
                second,
                DetachProof {
                    retired: first,
                    evidence: n(10)
                }
            )
        ),
        Outcome::Refused(Refusal::InvalidProof)
    );
}

#[test]
fn scoped_ready_names_withdraw_at_deadline_and_fence() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    let b = network(2);
    run(&mut driver, 1, Command::Ensure(a));
    run(&mut driver, 2, Command::Ensure(b));
    let mut first = spec(a, 11);
    first.deadline = Some(now(8));
    let (x, ip_a) = attach(&mut driver, 3, first.clone());
    let (y, ip_b) = attach(&mut driver, 4, spec(b, 12));
    let name = "web".to_owned().try_into().unwrap();
    assert!(driver.lookup(a, &name, now(2)).is_empty());
    assert_eq!(
        run(&mut driver, 5, Command::Ready(x, true)),
        Outcome::Updated
    );
    assert_eq!(
        run(&mut driver, 6, Command::Ready(y, true)),
        Outcome::Updated
    );
    assert_eq!(driver.lookup(a, &name, now(2)), [ip_a]);
    assert_eq!(driver.lookup(b, &name, now(2)), [ip_b]);
    assert_ne!(ip_a, ip_b);
    assert!(driver.lookup(a, &name, now(8)).is_empty());
    assert_eq!(
        run(&mut driver, 7, Command::Ready(y, false)),
        Outcome::Updated
    );
    assert!(driver.lookup(b, &name, now(2)).is_empty());
    assert_eq!(
        run(&mut driver, 8, Command::Fence(a, first.assignment)),
        Outcome::Fenced
    );
    assert!(driver.lookup(a, &name, now(2)).is_empty());
    assert_eq!(
        run(&mut driver, 9, Command::Ready(x, true)),
        Outcome::Refused(Refusal::Expired)
    );
}

/// A process that takes over a running workload starts from the deadline
/// that is installed, and finds nothing once that has passed or the
/// attachment is on its way out.
#[test]
fn a_later_process_finds_a_live_attachment_with_its_newest_deadline() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let mut driver = opened(&dir, &engine, &floors);
    let id = network(1);
    run(&mut driver, 1, Command::Ensure(id));
    let mut requested = spec(id, 12);
    requested.deadline = Some(now(8_000));
    let (handle, address) = attach(&mut driver, 2, requested.clone());
    assert_eq!(
        driver
            .renew_deadline(handle, now(8_000), now(10_000), &floors)
            .unwrap(),
        Outcome::Updated
    );
    drop(driver);

    let mut driver = opened(&dir, &engine, &floors);
    let found = driver
        .live_attachment(id, handle, &floors)
        .unwrap()
        .unwrap();
    assert_eq!(found.address, address);
    assert_eq!(found.spec.deadline, Some(now(10_000)));
    assert_eq!(
        driver
            .renew_deadline(handle, now(10_000), now(12_000), &floors)
            .unwrap(),
        Outcome::Updated
    );
    let other = AttachmentHandle {
        token: Uuid::new_v4(),
        ..handle
    };
    let mut live = |handle| driver.live_attachment(id, handle, &floors).unwrap();
    assert_eq!(live(other), None);
    engine.0.lock().unwrap().tick = Some(12_000);
    assert_eq!(live(handle), None);
    engine.0.lock().unwrap().tick = None;
    assert!(live(handle).is_some());
    assert_eq!(
        run(&mut driver, 3, Command::Fence(id, requested.assignment)),
        Outcome::Fenced
    );
    assert_eq!(driver.live_attachment(id, handle, &floors).unwrap(), None);
}

#[test]
fn renewal_flushes_intent_and_never_resurrects_an_attachment() {
    use journal::Boundary::*;
    let boundaries = [
        StageCommitted,
        WatermarkCommitted,
        CheckpointCommitted,
        Dispatch,
        StageCommitted,
        WatermarkCommitted,
        CheckpointCommitted,
    ];
    let floors = AuthorityFloors::empty();
    for cut in 0..=boundaries.len() {
        let dir = directory();
        let engine = Fake::default();
        let mut driver = opened(&dir, &engine, &floors);
        let id = network(1);
        run(&mut driver, 1, Command::Ensure(id));
        assert!(driver.active_subnet(id, &floors).unwrap().is_some());
        let mut requested = spec(id, 12);
        requested.deadline = Some(now(8_000));
        let (handle, address) = attach(&mut driver, 2, requested.clone());
        assert_eq!(
            run(&mut driver, 3, Command::Ready(handle, true)),
            Outcome::Updated
        );
        let other = AttachmentHandle {
            token: Uuid::new_v4(),
            ..handle
        };
        assert_eq!(
            driver
                .renew_deadline(other, now(8_000), now(10_000), &floors)
                .unwrap(),
            Outcome::Refused(Refusal::Stale)
        );
        let calls = engine.0.lock().unwrap().calls;
        driver.journal.trace.clear();
        driver.journal.cut = (cut < boundaries.len()).then_some(cut);
        let result = driver.renew_deadline(handle, now(8_000), now(10_000), &floors);
        assert_eq!(result.is_err(), cut < boundaries.len());
        assert_eq!(
            driver.journal.trace,
            boundaries[..(cut + 1).min(boundaries.len())]
        );
        assert_eq!(
            engine.0.lock().unwrap().calls,
            calls + usize::from(cut >= 4)
        );
        drop(driver);
        let mut driver = opened(&dir, &engine, &floors);
        // Reopening first reads back the pending operation. The fake engine
        // does not retry if the new deadline was never dispatched.
        run(&mut driver, 4, Command::Recover);
        let name = "web".to_owned().try_into().unwrap();
        if cut >= 4 {
            assert_eq!(driver.lookup(id, &name, now(8_001)), [address]);
            assert_eq!(driver.state.receipts.len(), 4);
        }
        let mut fenced = floors.clone();
        fenced.fenced_assignments.insert(requested.assignment);
        assert!(matches!(
            driver.renew_deadline(handle, now(10_000), now(12_000), &fenced),
            Ok(Outcome::Refused(Refusal::Held))
        ));
        assert_eq!(
            driver
                .execute(
                    n(5),
                    Command::Fence(id, requested.assignment),
                    None,
                    &fenced
                )
                .unwrap(),
            Outcome::Fenced
        );
        assert_eq!(
            driver
                .renew_deadline(handle, now(10_000), now(12_000), &fenced)
                .unwrap(),
            Outcome::Refused(Refusal::Expired)
        );
        assert!(driver.lookup(id, &name, now(9_000)).is_empty());
    }
}

/// A container that ends during its renewal leaves the renewal unfinished, and
/// the fence that follows leaves its port out of the rules. Its cleanup and the
/// other containers of the project must not wait for that renewal forever.
#[test]
fn a_renewal_cut_short_by_the_end_of_its_container_can_be_cleaned_up() {
    let floors = AuthorityFloors::empty();
    for restart in [false, true] {
        let dir = directory();
        let engine = Fake::default();
        let mut driver = opened(&dir, &engine, &floors);
        let id = network(1);
        run(&mut driver, 1, Command::Ensure(id));
        let mut requested = spec(id, 12);
        requested.deadline = Some(now(8_000));
        let (handle, _) = attach(&mut driver, 2, requested.clone());
        engine
            .0
            .lock()
            .unwrap()
            .vanished
            .insert(handle.attachment());
        assert_eq!(
            driver
                .renew_deadline(handle, now(8_000), now(10_000), &floors)
                .unwrap(),
            Outcome::Refused(Refusal::Held)
        );
        if restart {
            // The restarted daemon cannot reach the kernel at first.
            engine.0.lock().unwrap().unavailable = true;
            drop(driver);
            driver = opened(&dir, &engine, &floors);
            engine.0.lock().unwrap().unavailable = false;
        }
        assert!(driver.state.pending.contains_key(&id.project));
        assert_eq!(
            run(&mut driver, 3, Command::Fence(id, requested.assignment)),
            Outcome::Fenced
        );
        assert_eq!(
            detach(&mut driver, 5, handle),
            Outcome::Refused(Refusal::Held)
        );
        driver.settle(id.project, &floors).unwrap();
        assert!(driver.state.pending.is_empty());
        let restored = engine.0.lock().unwrap().projects[&id].endpoints[0].clone();
        assert_eq!(restored.spec.deadline, Some(now(8_000)));
        assert_eq!(restored.state, EndpointState::Fenced);
        assert_eq!(detach(&mut driver, 5, handle), Outcome::Detached);
        attach(&mut driver, 6, spec(id, 13));
    }
}

/// A clean-up in one project must not hold the renewals of its neighbour, which
/// has a container of its own that ended and waits for its clean-up.
#[test]
fn settling_one_project_leaves_the_renewals_of_another_alone() {
    let floors = AuthorityFloors::empty();
    let dir = directory();
    let engine = Fake::default();
    let range = Range {
        project_prefix: 28,
        ..RANGE
    };
    let path = dir.path().canonicalize().unwrap();
    let mut driver = ProjectNetworks::open(&path, range, &floors, engine.clone()).unwrap();
    let timed = |id, number| {
        let mut spec = spec(id, number);
        spec.deadline = Some(now(8_000));
        spec
    };
    let (own, other) = (network(1), network(2));
    run(&mut driver, 1, Command::Ensure(own));
    run(&mut driver, 2, Command::Ensure(other));
    let (ended, _) = attach(&mut driver, 3, timed(own, 11));
    let (running, _) = attach(&mut driver, 4, timed(other, 12));
    let (gone, _) = attach(&mut driver, 5, timed(other, 13));
    for handle in [ended, gone] {
        let mut engine = engine.0.lock().unwrap();
        engine.vanished.insert(handle.attachment());
    }
    let renew = |driver: &mut ProjectNetworks<Fake>, handle, from, to| {
        driver
            .renew_deadline(handle, now(from), now(to), &floors)
            .unwrap()
    };
    let held = Outcome::Refused(Refusal::Held);
    assert_eq!(renew(&mut driver, ended, 8_000, 9_000), held);
    driver.settle(own.project, &floors).unwrap();
    assert!(driver.state.pending.is_empty());
    assert_eq!(detach(&mut driver, 6, ended), Outcome::Detached);
    assert_eq!(renew(&mut driver, running, 8_000, 9_000), Outcome::Updated);
    // Recovery of the whole host does hold it.
    run(&mut driver, 7, Command::Recover);
    assert_eq!(renew(&mut driver, running, 9_000, 10_000), held);
}

/// The container that waits for its clean-up can keep running for a while. Its
/// neighbour in the same project has to renew in the meantime.
#[test]
fn a_neighbour_renews_after_settling_and_before_the_detach() {
    let floors = AuthorityFloors::empty();
    let dir = directory();
    let engine = Fake::default();
    let range = Range {
        project_prefix: 28,
        ..RANGE
    };
    let path = dir.path().canonicalize().unwrap();
    let mut driver = ProjectNetworks::open(&path, range, &floors, engine.clone()).unwrap();
    let id = network(1);
    run(&mut driver, 1, Command::Ensure(id));
    let [ending, running] = [11, 12].map(|number| {
        let mut spec = spec(id, number.into());
        spec.deadline = Some(now(8_000));
        attach(&mut driver, number, spec).0
    });
    let renew = |driver: &mut ProjectNetworks<Fake>| {
        driver
            .renew_deadline(running, now(8_000), now(9_000), &floors)
            .unwrap()
    };
    // The kernel cannot be reached: the renewal and the fence stay unfinished.
    engine.0.lock().unwrap().unavailable = true;
    let held = Outcome::Refused(Refusal::Held);
    assert_eq!(renew(&mut driver), held);
    let fence = Command::Fence(id, ending.assignment);
    assert_eq!(run(&mut driver, 13, fence.clone()), held);
    driver.settle(id.project, &floors).unwrap();
    assert_eq!(renew(&mut driver), held);

    engine.0.lock().unwrap().unavailable = false;
    driver.settle(id.project, &floors).unwrap();
    assert_eq!(run(&mut driver, 13, fence), Outcome::Fenced);
    assert_eq!(renew(&mut driver), Outcome::Updated);
    assert_eq!(detach(&mut driver, 14, ending), Outcome::Detached);
}

/// Each attachment renews its deadline every few seconds. An SD card cannot
/// take three flushed transactions for each half of a renewal.
#[test]
fn renewals_leave_both_databases_alone_and_survive_a_restart() {
    use journal::Boundary::{Dispatch, RenewalKept};
    let floors = AuthorityFloors::empty();
    let boundaries = [RenewalKept, Dispatch, RenewalKept];
    for cut in 0..=boundaries.len() {
        let dir = directory();
        let memory = directory();
        let live = memory.path().join("network");
        let engine = Fake::default();
        let open = || {
            let root = dir.path().canonicalize().unwrap();
            ProjectNetworks::open_with_live(&root, Some(&live), RANGE, &floors, engine.clone())
                .unwrap()
        };
        let mut driver = open();
        let id = network(1);
        run(&mut driver, 1, Command::Ensure(id));
        let mut requested = spec(id, 12);
        requested.deadline = Some(now(8_000));
        let (handle, address) = attach(&mut driver, 2, requested);
        run(&mut driver, 3, Command::Ready(handle, true));
        let databases = || {
            [".network.sqlite", ".network-watermark.sqlite"].map(|name| {
                let path = dir.path().join(name);
                let modified = path.metadata().unwrap().modified().unwrap();
                (fs::read(path).unwrap(), modified)
            })
        };
        let settled = databases();
        for tick in 8..50 {
            assert_eq!(
                driver
                    .renew_deadline(
                        handle,
                        now(tick * 1_000),
                        now(tick * 1_000 + 1_000),
                        &floors
                    )
                    .unwrap(),
                Outcome::Updated
            );
        }
        driver.journal.trace.clear();
        driver.journal.cut = (cut < boundaries.len()).then_some(cut);
        let result = driver.renew_deadline(handle, now(50_000), now(51_000), &floors);
        assert_eq!(result.is_err(), cut < boundaries.len());
        assert_eq!(
            driver.journal.trace,
            boundaries[..(cut + 1).min(boundaries.len())]
        );
        assert_eq!(databases(), settled);
        drop(driver);

        // A restarted process recognises what is installed and goes on.
        let mut driver = open();
        run(&mut driver, 4, Command::Recover);
        let name = "web".to_owned().try_into().unwrap();
        assert_eq!(driver.lookup(id, &name, now(49_999)), [address]);
        let reached = if cut >= 2 { 51_000 } else { 50_000 };
        assert_eq!(
            driver.lookup(id, &name, now(reached - 1)),
            [address],
            "cut {cut}"
        );
        assert!(driver.lookup(id, &name, now(reached)).is_empty());
        assert_eq!(
            driver
                .renew_deadline(handle, now(reached), now(60_000), &floors)
                .unwrap(),
            Outcome::Updated
        );

        // Any other change is durable and ends the state in memory.
        let kept = fs::read(&live).unwrap();
        run(&mut driver, 5, Command::Ready(handle, false));
        drop(driver);
        fs::write(&live, kept).unwrap();
        let mut driver = open();
        assert!(driver.lookup(id, &name, now(9_000)).is_empty());
        run(&mut driver, 6, Command::Ready(handle, true));
        driver
            .renew_deadline(handle, now(60_000), now(70_000), &floors)
            .unwrap();
        drop(driver);

        // Without it, installed deadlines are unexplained and nothing serves.
        let kept = fs::read(&live).unwrap();
        fs::remove_file(&live).unwrap();
        assert!(open().lookup(id, &name, now(9_000)).is_empty());
        fs::write(&live, &kept[..kept.len() - 1]).unwrap();
        assert!(open().lookup(id, &name, now(9_000)).is_empty());

        // A power cut takes it with the network, which is then retired.
        fs::remove_file(&live).unwrap();
        {
            let mut engine = engine.0.lock().unwrap();
            engine.boot = Some(Uuid::from_u128(193));
            engine.projects.clear();
        }
        let driver = open();
        assert!(driver.state.projects[&id.project].removed);
        assert_eq!(driver.state.boot, Uuid::from_u128(193));
    }
}

/// Without a directory in memory a renewal is saved as any other change.
#[test]
fn renewals_stay_durable_without_a_directory_in_memory() {
    let floors = AuthorityFloors::empty();
    let dir = directory();
    let live = dir.path().join("absent").join("network");
    let engine = Fake::default();
    let root = dir.path().canonicalize().unwrap();
    let mut driver =
        ProjectNetworks::open_with_live(&root, Some(&live), RANGE, &floors, engine.clone())
            .unwrap();
    let id = network(1);
    run(&mut driver, 1, Command::Ensure(id));
    let mut requested = spec(id, 12);
    requested.deadline = Some(now(8_000));
    let (handle, address) = attach(&mut driver, 2, requested);
    run(&mut driver, 3, Command::Ready(handle, true));
    driver
        .renew_deadline(handle, now(8_000), now(9_000), &floors)
        .unwrap();
    drop(driver);
    let name = "web".to_owned().try_into().unwrap();
    assert_eq!(
        opened(&dir, &engine, &floors).lookup(id, &name, now(8_999)),
        [address]
    );
}

/// The previous version knows only the durable deadlines. It trusts no
/// installed port that was renewed since, and cleanup clears each of them.
#[test]
fn a_version_without_renewals_in_memory_recovers_by_fencing() {
    let floors = AuthorityFloors::empty();
    let (dir, memory) = (directory(), directory());
    let live = memory.path().join("network");
    let engine = Fake::default();
    let root = dir.path().canonicalize().unwrap();
    let mut driver =
        ProjectNetworks::open_with_live(&root, Some(&live), RANGE, &floors, engine.clone())
            .unwrap();
    let id = network(1);
    run(&mut driver, 1, Command::Ensure(id));
    let mut requested = spec(id, 12);
    requested.deadline = Some(now(8_000));
    let (handle, _) = attach(&mut driver, 2, requested.clone());
    run(&mut driver, 3, Command::Ready(handle, true));
    driver
        .renew_deadline(handle, now(8_000), now(9_000), &floors)
        .unwrap();
    drop(driver);

    let mut previous = opened(&dir, &engine, &floors);
    assert!(previous.state.projects[&id.project].held);
    run(&mut previous, 4, Command::Fence(id, requested.assignment));
    assert!(!previous.state.projects[&id.project].held);
    detach(&mut previous, 5, handle);
    attach(&mut previous, 6, spec(id, 13));
}

#[test]
fn committed_floors_survive_restoring_both_databases() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let own = network(1);
    let paths = [".network.sqlite", ".network-watermark.sqlite"];
    let predecessor = paths.map(|name| fs::read(dir.path().join(name)).unwrap());
    let mut committed = AuthorityFloors::empty();
    committed.sealed_through = Some(n(1));
    assert_eq!(
        run_with(&mut driver, 2, Command::Seal(n(1)), &committed),
        Outcome::Sealed
    );
    drop(driver);
    for (path, old) in paths.into_iter().zip(predecessor) {
        fs::write(dir.path().join(path), old).unwrap();
    }
    let retired = spec(own, 11).attachment;
    let floors = AuthorityFloors {
        sealed_through: Some(n(1)),
        generations: BTreeMap::from([(own.project, n(2))]),
        retired_attachments: BTreeSet::from([retired]),
        fenced_assignments: BTreeSet::new(),
        retired_networks: BTreeSet::from([own]),
    };
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(
        run(&mut driver, 1, Command::Ensure(own)),
        Outcome::Refused(Refusal::Retired)
    );
    assert_eq!(
        run(&mut driver, 2, Command::Ensure(own)),
        Outcome::Refused(Refusal::Stale)
    );
    let current = Network {
        generation: n(2),
        ..own
    };
    assert!(matches!(
        run(&mut driver, 3, Command::Ensure(current)),
        Outcome::Ensured(_)
    ));
    assert_eq!(
        run(&mut driver, 4, Command::Attach(spec(current, 11))),
        Outcome::Refused(Refusal::Retired)
    );
    drop(driver);
    fs::remove_file(dir.path().join(crate::journal::CHECKPOINT)).unwrap();
    assert!(matches!(
        ProjectNetworks::open(&dir.path().canonicalize().unwrap(), RANGE, &floors, engine),
        Err(Error::Journal)
    ));
}

#[test]
fn committed_prefix_precedes_seal_and_can_be_retried() {
    let dir = directory();
    let engine = Fake::default();
    let mut floors = AuthorityFloors::empty();
    floors.sealed_through = Some(n(1));
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(
        run(&mut driver, 3, Command::Seal(n(2))),
        Outcome::Refused(Refusal::UncommittedSeal)
    );
    assert!(matches!(
        run(&mut driver, 2, Command::Ensure(network(1))),
        Outcome::Ensured(_)
    ));
    floors.sealed_through = Some(n(2));
    assert_eq!(
        run_with(&mut driver, 3, Command::Seal(n(2)), &floors),
        Outcome::Sealed
    );
}

#[test]
fn missing_databases_cannot_initialize_an_owned_root() {
    let dir = directory();
    let engine = Fake::default();
    let path = dir.path().canonicalize().unwrap();
    drop(opened(&dir, &engine, &AuthorityFloors::empty()));
    for name in [".network.sqlite", ".network-watermark.sqlite"] {
        fs::remove_file(dir.path().join(name)).unwrap();
    }
    assert!(matches!(
        ProjectNetworks::open(&path, RANGE, &AuthorityFloors::empty(), engine),
        Err(Error::Journal)
    ));
}

#[test]
fn root_and_refusal_reserve_fail_closed() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    assert!(matches!(
        ProjectNetworks::open(Path::new("relative"), RANGE, &floors, engine.clone()),
        Err(Error::PrivateRoot)
    ));
    let mut driver = opened(&dir, &engine, &floors);
    for id in 2..=(MAX_RECEIPTS + RESERVED_REFUSALS + 1) as u64 {
        driver.state.receipts.insert(
            n(id),
            Receipt {
                fingerprint: [0; 32],
                outcome: Outcome::Refused(Refusal::Capacity),
            },
        );
    }
    let next = n((MAX_RECEIPTS + RESERVED_REFUSALS + 2) as u64);
    assert!(matches!(
        driver.execute(next, Command::Ensure(network(1)), None, &floors),
        Err(Error::ReceiptCapacity)
    ));
    let mut committed = floors;
    committed.sealed_through = Some(n(1));
    assert!(matches!(
        driver.execute(next, Command::Seal(n(1)), None, &committed),
        Err(Error::ReceiptCapacity)
    ));
    assert_eq!(engine.0.lock().unwrap().calls, 0);
}

#[test]
fn reopening_withholds_names_until_engine_inventory_agrees() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let mut driver = opened(&dir, &engine, &floors);
    let project = network(1);
    run(&mut driver, 1, Command::Ensure(project));
    let endpoint = spec(project, 11);
    let name = endpoint.service.clone();
    let (handle, address) = attach(&mut driver, 2, endpoint);
    assert_eq!(
        run(&mut driver, 3, Command::Ready(handle, true)),
        Outcome::Updated
    );
    assert_eq!(driver.lookup(project, &name, now(2)), vec![address]);
    drop(driver);
    engine.0.lock().unwrap().unavailable = true;
    let mut driver = opened(&dir, &engine, &floors);
    assert!(driver.lookup(project, &name, now(2)).is_empty());
    engine.0.lock().unwrap().unavailable = false;
    assert!(matches!(
        run(&mut driver, 4, Command::Recover),
        Outcome::Observed(_)
    ));
    assert_eq!(driver.lookup(project, &name, now(2)), vec![address]);
}

#[test]
fn inputs_and_limits_fail_closed() {
    let dir = directory();
    let fake = Fake::default();
    let path = dir.path().canonicalize().unwrap();
    assert!(ProjectId::try_from(Uuid::nil()).is_err());
    for name in ["", "-edge", "A", "escaped.cvl", "with/slash", "trailing-"] {
        assert!(EndpointName::try_from(name.to_owned()).is_err());
    }
    assert!(matches!(
        ProjectNetworks::open(
            &path,
            Range {
                base: Ipv4Addr::new(8, 8, 0, 0),
                ..RANGE
            },
            &AuthorityFloors::empty(),
            fake.clone()
        ),
        Err(Error::InvalidRange)
    ));
    let mut driver = opened(&dir, &fake, &AuthorityFloors::empty());
    let a = network(1);
    run(&mut driver, 1, Command::Ensure(a));
    assert_eq!(
        driver
            .execute(
                n(2),
                Command::Attach(spec(a, 12)),
                None,
                &AuthorityFloors::empty()
            )
            .unwrap(),
        Outcome::Refused(Refusal::InvalidTarget)
    );
    assert_eq!(
        run(&mut driver, 3, Command::Ensure(a)),
        Outcome::Refused(Refusal::Stale)
    );
    let floors = AuthorityFloors {
        retired_networks: BTreeSet::from([a]),
        ..AuthorityFloors::empty()
    };
    assert!(matches!(
        driver.execute(n(4), Command::Observe(a), None, &floors),
        Err(Error::AuthorityFloor)
    ));
    assert_eq!(fake.0.lock().unwrap().calls, 1);
}

#[test]
fn pending_project_does_not_block_another_projects_fence() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    let b = network(2);
    run(&mut driver, 1, Command::Ensure(b));
    let (handle, _) = attach(&mut driver, 2, spec(b, 10));
    assert_eq!(
        run(&mut driver, 3, Command::Ready(handle, true)),
        Outcome::Updated
    );
    engine.0.lock().unwrap().fail_project = Some(a);
    assert_eq!(
        run(&mut driver, 4, Command::Ensure(a)),
        Outcome::Refused(Refusal::Held)
    );
    assert_eq!(
        run(&mut driver, 5, Command::Fence(b, handle.assignment)),
        Outcome::Fenced
    );
    assert!(
        driver
            .lookup(b, &"web".to_owned().try_into().unwrap(), now(1))
            .is_empty()
    );
}

#[test]
fn rejected_attach_never_reserves_or_dispatches() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    for (id, refusal) in [(2, Refusal::InvalidTarget), (3, Refusal::Expired)] {
        engine.0.lock().unwrap().reject = Some(refusal);
        assert_eq!(
            run(&mut driver, id, Command::Attach(spec(network, 11))),
            Outcome::Refused(refusal)
        );
        assert!(driver.state.pending.is_empty());
        assert_eq!(engine.0.lock().unwrap().calls, 1);
    }
    engine.0.lock().unwrap().reject = None;
    attach(&mut driver, 4, spec(network, 11));
}

#[test]
fn fence_tightens_held_project_and_recovery_cannot_reopen_it() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    let (handle, _) = attach(&mut driver, 2, spec(network, 11));
    run(&mut driver, 3, Command::Ready(handle, true));
    engine.0.lock().unwrap().fail_project = Some(network);
    assert_eq!(
        detach(&mut driver, 4, handle),
        Outcome::Refused(Refusal::Held)
    );
    assert_eq!(
        run(&mut driver, 5, Command::Fence(network, handle.assignment)),
        Outcome::Fenced
    );
    assert!(
        engine.0.lock().unwrap().projects[&network]
            .endpoints
            .is_empty()
    );
    assert!(
        driver
            .lookup(network, &"web".to_owned().try_into().unwrap(), now(1))
            .is_empty()
    );
    engine.0.lock().unwrap().fail_project = None;
    run(&mut driver, 6, Command::Recover);
    assert_eq!(detach(&mut driver, 4, handle), Outcome::Detached);
    let mut attempt = spec(network, 12);
    attempt.assignment = handle.assignment;
    assert_eq!(
        run(&mut driver, 7, Command::Attach(attempt)),
        Outcome::Refused(Refusal::Expired)
    );
}

#[test]
fn absent_attach_releases_pending_slot_after_reopen() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    engine.0.lock().unwrap().partial_attach = true;
    let request = spec(network, 11);
    assert_eq!(
        run(&mut driver, 2, Command::Attach(request.clone())),
        Outcome::Refused(Refusal::Held)
    );
    drop(driver);
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    assert_eq!(
        run(&mut driver, 2, Command::Attach(request.clone())),
        Outcome::Refused(Refusal::InvalidTarget)
    );
    assert!(driver.state.pending.is_empty());
    assert!(engine.0.lock().unwrap().partial_port.is_none());
    attach(&mut driver, 3, request);
}

#[test]
fn vanished_port_can_be_detached_from_a_held_inventory() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    let (handle, address) = attach(&mut driver, 2, spec(network, 11));
    run(&mut driver, 3, Command::Ready(handle, true));
    engine
        .0
        .lock()
        .unwrap()
        .vanished
        .insert(handle.attachment());
    let Outcome::Observed(inventory) = run(&mut driver, 4, Command::Observe(network)) else {
        panic!("missing inventory");
    };
    assert!(inventory[0].held);
    assert_eq!(detach(&mut driver, 5, handle), Outcome::Detached);
    assert!(
        driver
            .lookup(network, &"web".to_owned().try_into().unwrap(), now(1))
            .is_empty()
    );
    assert_eq!(attach(&mut driver, 6, spec(network, 12)).1, address);
}

#[test]
fn retry_preserves_an_applied_fence_with_a_lost_reply() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    let (handle, _) = attach(&mut driver, 2, spec(network, 11));
    run(&mut driver, 3, Command::Ready(handle, true));
    engine.0.lock().unwrap().lose_reply = true;
    let fence = Command::Fence(network, handle.assignment);
    assert_eq!(
        run(&mut driver, 4, fence.clone()),
        Outcome::Refused(Refusal::Held)
    );
    let another = spec(network, 12).assignment;
    assert_eq!(
        run(&mut driver, 5, Command::Fence(network, another)),
        Outcome::Fenced
    );
    assert_eq!(run(&mut driver, 4, fence), Outcome::Fenced);
    assert_eq!(
        engine.0.lock().unwrap().projects[&network].endpoints[0].state,
        EndpointState::Fenced
    );
}

#[test]
fn recover_retires_lost_inventory_with_a_newer_authority_floor() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    let next = Network {
        generation: n(2),
        ..a
    };
    run(&mut driver, 1, Command::Ensure(a));
    attach(&mut driver, 2, spec(a, 11));
    engine.0.lock().unwrap().projects.clear();
    let mut floors = AuthorityFloors::empty();
    floors.generations.insert(a.project, next.generation);
    assert_eq!(
        driver
            .execute(n(3), Command::Recover, None, &floors)
            .unwrap(),
        Outcome::Observed(vec![])
    );
    assert!(matches!(
        run(&mut driver, 4, Command::Ensure(next)),
        Outcome::Ensured(_)
    ));
}

#[test]
fn fence_survives_network_generation_change() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    run(&mut driver, 1, Command::Ensure(a));
    let attempt = spec(a, 11);
    run(&mut driver, 2, Command::Fence(a, attempt.assignment));
    assert_eq!(run(&mut driver, 3, Command::Remove(a)), Outcome::Removed);
    let next = Network {
        generation: n(2),
        ..a
    };
    assert!(matches!(
        run(&mut driver, 4, Command::Ensure(next)),
        Outcome::Ensured(_)
    ));
    assert_eq!(
        run(
            &mut driver,
            5,
            Command::Attach(AttachmentSpec {
                network: next,
                ..attempt
            })
        ),
        Outcome::Refused(Refusal::Expired)
    );
}

#[test]
fn replay_of_detached_attachment_returns_retired() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    let request = spec(a, 11);
    run(&mut driver, 1, Command::Ensure(a));
    let (handle, _) = attach(&mut driver, 2, request.clone());
    assert_eq!(detach(&mut driver, 3, handle), Outcome::Detached);
    drop(driver);
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    assert_eq!(
        run(&mut driver, 2, Command::Attach(request)),
        Outcome::Refused(Refusal::Retired)
    );
}

#[test]
fn removed_projects_do_not_exhaust_the_live_limit() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    for project in 1..=MAX_PROJECTS as u64 + 1 {
        let a = network(project.into());
        assert!(matches!(
            run(&mut driver, 2 * project - 1, Command::Ensure(a)),
            Outcome::Ensured(_)
        ));
        assert_eq!(
            run(&mut driver, 2 * project, Command::Remove(a)),
            Outcome::Removed
        );
    }
}

#[test]
fn fresh_boot_and_absence_retire_both_installed_and_pending_generations() {
    let dir = directory();
    let engine = Fake::default();
    let a = network(1);
    let b = network(2);
    let floors = AuthorityFloors::empty();
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(a));
    let request = spec(a, 11);
    attach(&mut driver, 2, request.clone());
    engine.0.lock().unwrap().fail_project = Some(b);
    assert_eq!(
        run(&mut driver, 3, Command::Ensure(b)),
        Outcome::Refused(Refusal::Held)
    );

    drop(driver);
    let reboot = Uuid::from_u128(193);
    engine.0.lock().unwrap().boot = Some(reboot);
    let mut driver = opened(&dir, &engine, &floors);
    assert!(driver.authority_held);
    assert_eq!(driver.state.boot, now(1).clock);
    assert!(driver.state.projects.contains_key(&a.project));
    assert!(matches!(
        driver.execute(n(4), Command::Ensure(network(3)), None, &floors),
        Err(Error::AuthorityFloor)
    ));

    engine.0.lock().unwrap().projects.clear();
    assert_eq!(
        run(&mut driver, 4, Command::Recover),
        Outcome::Observed(vec![])
    );
    assert_eq!(driver.state.boot, reboot);
    assert!(driver.state.pending.is_empty());
    assert_eq!(
        run(&mut driver, 2, Command::Attach(request)),
        Outcome::Refused(Refusal::Retired)
    );
    assert_eq!(
        run(&mut driver, 3, Command::Ensure(b)),
        Outcome::Refused(Refusal::Retired)
    );
    // Its absence is proven, so the confirmed reservation can be built again.
    engine.0.lock().unwrap().fail_project = None;
    assert!(matches!(
        run(&mut driver, 5, assigned(&spec(b, 12), None)),
        Outcome::Ensured(_)
    ));
}

fn assigned(spec: &AttachmentSpec, routed: Option<Subnet>) -> Command {
    Command::EnsureAssigned {
        network: spec.network,
        routed,
        assignment: spec.assignment,
        attachment: spec.attachment,
    }
}

fn lose_bridges_on_reboot(engine: &Fake) {
    let mut guest = engine.0.lock().unwrap();
    guest.boot = Some(Uuid::from_u128(193));
    guest.projects.clear();
}

#[test]
fn renewed_reservation_after_reboot_restores_only_the_empty_bridge() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let old = spec(net, 11);
    let next = spec(net, 12);
    let mut driver = opened(&dir, &engine, &floors);
    let before = run(&mut driver, 1, Command::Ensure(net));
    let (handle, _) = attach(&mut driver, 2, old.clone());
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(
        run(&mut driver, 3, Command::Recover),
        Outcome::Observed(vec![])
    );
    drop(driver);
    // A daemon restart between boot inventory and the first new permit
    // must not lose the distinction between absent and retired.
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(
        run(&mut driver, 4, Command::Ensure(net)),
        Outcome::Refused(Refusal::Stale)
    );
    assert_eq!(
        run(&mut driver, 5, assigned(&old, None)),
        Outcome::Refused(Refusal::Retired)
    );
    let mut fenced = floors.clone();
    fenced.fenced_assignments.insert(next.assignment);
    assert_eq!(
        run_with(&mut driver, 6, assigned(&next, None), &fenced),
        Outcome::Refused(Refusal::Retired)
    );
    assert!(engine.0.lock().unwrap().projects.is_empty());
    assert_eq!(
        run_with(&mut driver, 7, assigned(&next, None), &floors),
        before
    );
    assert!(engine.0.lock().unwrap().projects[&net].endpoints.is_empty());
    assert_eq!(
        run(&mut driver, 8, Command::Ready(handle, true)),
        Outcome::Refused(Refusal::Stale)
    );
    assert_eq!(
        run(&mut driver, 9, Command::Attach(old)),
        Outcome::Refused(Refusal::Retired)
    );
    attach(&mut driver, 10, next);
}

#[test]
fn reboot_recovery_requires_the_original_routed_slice_and_respects_cleanup() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let floors = AuthorityFloors::empty();
    let first = generation(1, 3);
    let other = generation(2, 4);
    let a = slice([10, 128, 0, 64]);
    let b = slice([10, 128, 0, 128]);
    let mut driver = opened(&dir, &engine, &floors);
    for (id, net, subnet) in [(1, first, a), (2, other, b)] {
        assert_eq!(
            run(&mut driver, id, Command::EnsureRouted(net, subnet)),
            Outcome::Ensured(subnet)
        );
    }
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    let next = spec(first, 17);
    assert_eq!(
        run(&mut driver, 3, assigned(&next, Some(b))),
        Outcome::Refused(Refusal::Stale)
    );
    assert!(driver.cleanup_slice(other, b, None, &floors).unwrap());
    drop(driver);
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(
        run(&mut driver, 4, assigned(&spec(other, 18), Some(b))),
        Outcome::Refused(Refusal::Stale)
    );
    assert_eq!(
        run(&mut driver, 5, assigned(&next, Some(a))),
        Outcome::Ensured(a)
    );
    assert_eq!(
        run(&mut driver, 6, Command::Remove(first)),
        Outcome::Removed
    );
    assert_eq!(
        run(&mut driver, 7, assigned(&next, Some(a))),
        Outcome::Refused(Refusal::Stale)
    );
}

#[test]
fn interrupted_cleanup_finishes_after_a_reboot_took_the_network() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let subnet = slice([10, 128, 0, 64]);
    let [first, second, next] = [11, 12, 13].map(|number| AttachmentSpec {
        deadline: Some(now(100)),
        ..spec(net, number)
    });
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, assigned(&first, Some(subnet)));
    let mut handles = Vec::new();
    for (id, spec, host) in [(2, &first, 66), (3, &second, 67)] {
        let address = Ipv4Addr::new(10, 128, 0, host);
        let command = Command::AttachRouted(spec.clone(), address);
        let Outcome::Attached(handle, _) = run(&mut driver, id, command) else {
            panic!("attachment {id} was not created")
        };
        handles.push(handle);
    }
    // The host loses power before either execution is fenced.
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(
        run(&mut driver, 4, Command::Fence(net, first.assignment)),
        Outcome::Fenced
    );
    assert_eq!(detach(&mut driver, 5, handles[0]), Outcome::Detached);
    // A new permit may rebuild the bridge before the other one is clean.
    assert_eq!(
        run(&mut driver, 6, assigned(&next, Some(subnet))),
        Outcome::Ensured(subnet)
    );
    assert_eq!(
        run(&mut driver, 7, Command::Fence(net, second.assignment)),
        Outcome::Fenced
    );
    assert_eq!(detach(&mut driver, 8, handles[1]), Outcome::Detached);
    // Neither the assignments nor the attachments can come back.
    for (id, old) in [(9, &first), (10, &second)] {
        assert_eq!(
            run(&mut driver, id, assigned(old, Some(subnet))),
            Outcome::Refused(Refusal::Retired)
        );
    }
}

#[test]
fn a_stale_fence_receipt_is_decided_again_after_an_upgrade() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let old = spec(net, 11);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    attach(&mut driver, 2, old.clone());
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    let fence = Command::Fence(net, old.assignment);
    run(&mut driver, 3, fence.clone());
    // Earlier releases saved this refusal and replayed it forever.
    driver.state.receipts.get_mut(&n(3)).unwrap().outcome = Outcome::Refused(Refusal::Stale);
    driver.state.fenced.clear();
    driver.save().unwrap();
    drop(driver);
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(run(&mut driver, 3, fence.clone()), Outcome::Fenced);
    assert_eq!(run(&mut driver, 3, fence), Outcome::Fenced);
    // A generation this host never had proves nothing.
    assert_eq!(
        run(
            &mut driver,
            4,
            Command::Fence(generation(1, 4), old.assignment)
        ),
        Outcome::Refused(Refusal::Stale)
    );
}

#[test]
fn a_detach_the_reboot_interrupted_is_acknowledged() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let old = spec(net, 11);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let (handle, _) = attach(&mut driver, 2, old.clone());
    assert_eq!(
        run(&mut driver, 3, Command::Fence(net, old.assignment)),
        Outcome::Fenced
    );
    engine.0.lock().unwrap().fail_project = Some(net);
    assert_eq!(
        detach(&mut driver, 4, handle),
        Outcome::Refused(Refusal::Held)
    );
    drop(driver);
    engine.0.lock().unwrap().fail_project = None;
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(detach(&mut driver, 4, handle), Outcome::Detached);
    // Earlier releases saved a refusal here and replayed it forever.
    for refusal in [Refusal::Retired, Refusal::Stale] {
        driver.state.receipts.get_mut(&n(4)).unwrap().outcome = Outcome::Refused(refusal);
        driver.save().unwrap();
        drop(driver);
        driver = opened(&dir, &engine, &floors);
        assert_eq!(detach(&mut driver, 4, handle), Outcome::Detached);
    }
}

#[test]
fn retired_evidence_covers_only_the_exact_handle() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let (handle, _) = attach(&mut driver, 2, spec(net, 11));
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    let mut other_generation = handle;
    other_generation.network = generation(1, 4);
    let mut other_project = handle;
    other_project.network = generation(2, 3);
    let mut other_token = handle;
    other_token.token = Uuid::from_u128(99);
    for (id, forged) in [(3, other_generation), (4, other_project), (5, other_token)] {
        assert_eq!(
            detach(&mut driver, id, forged),
            Outcome::Refused(Refusal::Stale)
        );
    }
    assert_eq!(detach(&mut driver, 6, handle), Outcome::Detached);
}

#[test]
fn a_stale_fence_never_reaches_a_network_installed_later() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let live = spec(net, 11);
    let fence = Command::Fence(net, live.assignment);
    let mut driver = opened(&dir, &engine, &floors);
    let stale = Outcome::Refused(Refusal::Stale);
    assert_eq!(run(&mut driver, 1, fence.clone()), stale);
    run(&mut driver, 2, Command::Ensure(net));
    assert_eq!(run(&mut driver, 1, fence.clone()), stale);
    attach(&mut driver, 3, live);
    assert_eq!(run(&mut driver, 1, fence), stale);
    assert!(driver.state.fenced.is_empty());
}

#[test]
fn a_lost_network_never_fences_an_assignment_that_is_live_elsewhere() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let (lost, other) = (generation(1, 3), generation(2, 3));
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(lost));
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 2, Command::Ensure(other));
    let live = spec(other, 11);
    attach(&mut driver, 3, live.clone());
    assert_eq!(
        run(&mut driver, 4, Command::Fence(lost, live.assignment)),
        Outcome::Refused(Refusal::Stale)
    );
    assert!(driver.state.fenced.is_empty());
    assert!(
        !driver
            .attachment_absent(lost, live.assignment, &floors)
            .unwrap()
    );
}

/// The sweep and a newer generation both end the permission to restore the
/// lost one. Neither takes away the proof that it is gone.
#[test]
fn cleanup_finishes_after_the_slice_was_swept_and_replaced() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let subnet = slice([10, 128, 0, 64]);
    let [first, second, never] = [11, 12, 13].map(|number| AttachmentSpec {
        deadline: Some(now(100)),
        ..spec(net, number)
    });
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, assigned(&first, Some(subnet)));
    for (id, spec, host) in [(2, &first, 66), (3, &second, 67)] {
        let command = Command::AttachRouted(spec.clone(), Ipv4Addr::new(10, 128, 0, host));
        assert!(matches!(
            run(&mut driver, id, command),
            Outcome::Attached(..)
        ));
    }
    // The port is there, so an owner that lost its handle may not skip it.
    assert!(
        !driver
            .attachment_absent(net, first.assignment, &floors)
            .unwrap()
    );
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    assert!(driver.cleanup_slice(net, subnet, None, &floors).unwrap());
    assert_eq!(
        run(&mut driver, 4, Command::Fence(net, first.assignment)),
        Outcome::Fenced
    );
    assert!(
        driver
            .attachment_absent(net, first.assignment, &floors)
            .unwrap()
    );
    assert_eq!(
        run(
            &mut driver,
            5,
            Command::EnsureRouted(generation(1, 4), subnet)
        ),
        Outcome::Ensured(subnet)
    );
    assert_eq!(
        run(&mut driver, 6, Command::Fence(net, second.assignment)),
        Outcome::Fenced
    );
    // Even an attach that never reached the journal is absent for good.
    assert_eq!(
        run(&mut driver, 7, Command::Fence(net, never.assignment)),
        Outcome::Fenced
    );
    for old in [&second, &never] {
        assert!(
            driver
                .attachment_absent(net, old.assignment, &floors)
                .unwrap()
        );
    }
    // A generation this host never had proves nothing.
    assert!(
        !driver
            .attachment_absent(generation(1, 5), first.assignment, &floors)
            .unwrap()
    );
}

/// The engine proves the loss itself, so cleanup does not wait for a reboot.
/// The same proof has always settled a fence that was already waiting.
#[test]
fn cleanup_settles_a_network_proven_gone_on_the_same_boot() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let old = spec(net, 11);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let (handle, _) = attach(&mut driver, 2, old.clone());
    let fence = Command::Fence(net, old.assignment);
    // Without the proof the loss stays unexplained.
    engine.0.lock().unwrap().unavailable = true;
    assert_eq!(
        run(&mut driver, 3, fence.clone()),
        Outcome::Refused(Refusal::Held)
    );
    assert!(
        !driver
            .attachment_absent(net, old.assignment, &floors)
            .unwrap()
    );
    drop(driver);
    engine.0.lock().unwrap().unavailable = false;
    engine.0.lock().unwrap().projects.clear();
    engine.0.lock().unwrap().removed.insert(net);
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(run(&mut driver, 3, fence.clone()), Outcome::Fenced);
    assert_eq!(run(&mut driver, 4, fence), Outcome::Fenced);
    assert_eq!(detach(&mut driver, 5, handle), Outcome::Detached);
    assert_eq!(
        run(&mut driver, 6, assigned(&old, None)),
        Outcome::Refused(Refusal::Retired)
    );
}

#[test]
fn a_restored_network_never_fences_an_assignment_that_is_live_elsewhere() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let (net, other) = (generation(1, 3), generation(2, 3));
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    assert!(matches!(
        run(&mut driver, 2, assigned(&spec(net, 12), None)),
        Outcome::Ensured(_)
    ));
    run(&mut driver, 3, Command::Ensure(other));
    let live = spec(other, 11);
    attach(&mut driver, 4, live.clone());
    assert_eq!(
        run(&mut driver, 5, Command::Fence(net, live.assignment)),
        Outcome::Refused(Refusal::Stale)
    );
    assert!(driver.state.fenced.is_empty());
}

#[test]
fn a_lost_handle_is_settled_after_the_network_was_restored() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let (old, next) = (spec(net, 11), spec(net, 12));
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    attach(&mut driver, 2, old.clone());
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 3, assigned(&next, None));
    assert_eq!(
        run(&mut driver, 4, Command::Fence(net, old.assignment)),
        Outcome::Fenced
    );
    assert!(
        driver
            .attachment_absent(net, old.assignment, &floors)
            .unwrap()
    );
    driver.journal.set_healthy(false);
    assert!(
        driver
            .attachment_absent(net, old.assignment, &floors)
            .is_err()
    );
    driver.journal.set_healthy(true);
    // An inventory saved without this network is read again too.
    run(&mut driver, 7, Command::Recover);
    driver.state.receipts.get_mut(&n(7)).unwrap().outcome = Outcome::Observed(Vec::new());
    let Outcome::Observed(inventory) = run(&mut driver, 7, Command::Recover) else {
        panic!("no inventory")
    };
    assert_eq!(inventory.len(), 1);
    // A held inventory is no answer, so the same request reads it again.
    attach(&mut driver, 5, next.clone());
    let read = |driver: &mut ProjectNetworks<Fake>| {
        let Outcome::Observed(inventory) = run(driver, 6, Command::Recover) else {
            panic!("no inventory")
        };
        inventory[0].held
    };
    engine.0.lock().unwrap().unavailable = true;
    assert!(read(&mut driver));
    engine.0.lock().unwrap().unavailable = false;
    assert!(!read(&mut driver));
    assert!(
        !driver
            .attachment_absent(net, next.assignment, &floors)
            .unwrap()
    );
}

#[test]
fn a_full_journal_never_replaces_a_recoverable_detach() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let (handle, _) = attach(&mut driver, 2, spec(net, 11));
    assert_eq!(detach(&mut driver, 4, handle), Outcome::Detached);
    driver.state.receipts.get_mut(&n(4)).unwrap().outcome = Outcome::Refused(Refusal::Retired);
    let filler = driver.state.receipts[&n(1)].clone();
    for id in 1000.. {
        if driver.state.receipts.len() >= MAX_RECEIPTS {
            break;
        }
        driver.state.receipts.insert(n(id), filler.clone());
    }
    assert_eq!(detach(&mut driver, 4, handle), Outcome::Detached);
    // A new request still needs a slot, but its refusal is not final.
    assert_eq!(
        detach(&mut driver, 5, handle),
        Outcome::Refused(Refusal::Capacity)
    );
    assert_eq!(detach(&mut driver, 5, handle), Outcome::Detached);
}

/// Deadlines are renewed every few seconds, so a reboot often lands on an
/// unfinished operation. It must not cost the host its network.
#[test]
fn a_network_is_restored_after_a_reboot_during_any_operation() {
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let subnet = slice([10, 128, 0, 64]);
    let [old, late, next] = [11, 12, 13].map(|number| AttachmentSpec {
        deadline: Some(now(10_000)),
        ..spec(net, number)
    });
    let attach = |spec: &AttachmentSpec, host| {
        Command::AttachRouted(spec.clone(), Ipv4Addr::new(10, 128, 0, host))
    };
    for interrupted in [
        "ensure", "attach", "renew", "ready", "fence", "detach", "held", "remove",
    ] {
        let dir = directory();
        let engine = Fake::default();
        engine.0.lock().unwrap().routed = true;
        let mut driver = opened(&dir, &engine, &floors);
        let fail = |on: bool| engine.0.lock().unwrap().unavailable = on;
        if interrupted == "ensure" {
            fail(true);
            run(&mut driver, 1, assigned(&old, Some(subnet)));
        } else {
            run(&mut driver, 1, assigned(&old, Some(subnet)));
            let Outcome::Attached(handle, _) = run(&mut driver, 2, attach(&old, 66)) else {
                panic!("not attached")
            };
            if interrupted == "remove" {
                assert_eq!(detach(&mut driver, 3, handle), Outcome::Detached);
            }
            fail(true);
            match interrupted {
                "attach" => drop(run(&mut driver, 4, attach(&late, 67))),
                "renew" => drop(
                    driver
                        .renew_deadline(handle, now(10_000), now(20_000), &floors)
                        .unwrap(),
                ),
                "ready" => drop(run(&mut driver, 4, Command::Ready(handle, true))),
                "fence" => drop(run(&mut driver, 4, Command::Fence(net, old.assignment))),
                "detach" => drop(detach(&mut driver, 4, handle)),
                "remove" => drop(run(&mut driver, 4, Command::Remove(net))),
                _ => {
                    driver.state.projects.values_mut().next().unwrap().held = true;
                    driver.save().unwrap();
                }
            }
        }
        drop(driver);
        fail(false);
        lose_bridges_on_reboot(&engine);
        let mut driver = opened(&dir, &engine, &floors);
        // Only a removal says that the network should be gone.
        let expected = if interrupted == "remove" {
            Outcome::Refused(Refusal::Stale)
        } else {
            Outcome::Ensured(subnet)
        };
        assert_eq!(
            run(&mut driver, 9, assigned(&next, Some(subnet))),
            expected,
            "{interrupted}"
        );
    }
}

/// The engine can still be starting when the host comes back.
#[test]
fn a_failed_check_at_startup_is_repeated_by_the_next_command() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let old = spec(net, 11);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let (handle, _) = attach(&mut driver, 2, old.clone());
    drop(driver);
    lose_bridges_on_reboot(&engine);
    engine.0.lock().unwrap().unavailable = true;
    let mut driver = opened(&dir, &engine, &floors);
    let next = assigned(&spec(net, 12), None);
    assert!(matches!(
        driver.execute(n(3), next.clone(), None, &floors),
        Err(Error::AuthorityFloor)
    ));
    engine.0.lock().unwrap().unavailable = false;
    assert_eq!(
        run(&mut driver, 4, Command::Fence(net, old.assignment)),
        Outcome::Fenced
    );
    assert_eq!(detach(&mut driver, 5, handle), Outcome::Detached);
    assert!(matches!(run(&mut driver, 3, next), Outcome::Ensured(_)));
}

/// Control keeps an ingress address across a reboot, so its host must be able
/// to build that slice again without any service.
#[test]
fn ingress_restores_its_slice_after_a_reboot() {
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let subnet = slice([10, 128, 0, 64]);
    let source = Ipv4Addr::new(10, 128, 0, 66);
    let [old, next] = [11, 12].map(|attachment| AttachmentSpec {
        attachment: Uuid::from_u128(attachment).try_into().unwrap(),
        deadline: Some(now(10_000)),
        ..spec(net, 11)
    });
    for interrupted in [true, false] {
        let dir = directory();
        let engine = Fake::default();
        engine.0.lock().unwrap().routed = true;
        let mut driver = opened(&dir, &engine, &floors);
        engine.0.lock().unwrap().unavailable = interrupted;
        let ensured = driver.ingress_operation(net, &assigned(&old, Some(subnet)), None, &floors);
        assert_eq!(ensured.is_err(), interrupted);
        if !interrupted {
            let attach = Command::AttachRouted(old.clone(), source);
            driver
                .ingress_operation(net, &attach, Some(&1), &floors)
                .unwrap();
        }
        drop(driver);
        engine.0.lock().unwrap().unavailable = false;
        lose_bridges_on_reboot(&engine);
        let mut driver = opened(&dir, &engine, &floors);
        // The attachment that the reboot took stays retired.
        if !interrupted {
            assert!(
                driver
                    .ingress_operation(net, &assigned(&old, Some(subnet)), None, &floors)
                    .is_err()
            );
        }
        assert_eq!(
            driver
                .ingress_operation(net, &assigned(&next, Some(subnet)), None, &floors)
                .unwrap(),
            Outcome::Ensured(subnet)
        );
        let attach = Command::AttachRouted(
            AttachmentSpec {
                deadline: Some(Deadline {
                    clock: Uuid::from_u128(193),
                    ..now(10_000)
                }),
                ..next.clone()
            },
            source,
        );
        let Outcome::Attached(handle, address) = driver
            .ingress_operation(net, &attach, Some(&2), &floors)
            .unwrap()
        else {
            panic!("not attached")
        };
        assert_eq!(
            (handle.assignment, handle.attachment, address),
            (next.assignment, next.attachment, source)
        );
    }
}

/// A host may serve only ingress, which never sends a command.
#[test]
fn ingress_repeats_a_failed_check_at_startup() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let subnet = slice([10, 128, 0, 64]);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::EnsureRouted(net, subnet));
    assert!(!driver.ingress_held(net.project, &floors).unwrap());
    drop(driver);
    lose_bridges_on_reboot(&engine);
    engine.0.lock().unwrap().unavailable = true;
    let mut driver = opened(&dir, &engine, &floors);
    assert!(driver.ingress_held(net.project, &floors).unwrap());
    engine.0.lock().unwrap().unavailable = false;
    assert!(!driver.ingress_held(net.project, &floors).unwrap());
    assert!(driver.state.projects[&net.project].removed);
    driver.journal.set_healthy(false);
    assert!(matches!(
        driver.ingress_held(net.project, &floors),
        Err(Error::Journal)
    ));
}

#[test]
fn an_empty_network_control_does_not_list_makes_room_for_the_next() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let floors = AuthorityFloors::empty();
    let mut driver = opened(&dir, &engine, &floors);
    let (left, next) = (generation(1, 9), generation(1, 1 << 40));
    let (old, new) = (slice([10, 128, 0, 64]), slice([10, 128, 0, 128]));
    run(&mut driver, 1, Command::EnsureRouted(left, old));
    // It stands in the way of a later network of its project.
    assert_eq!(
        run(&mut driver, 2, Command::EnsureRouted(next, new)),
        Outcome::Refused(Refusal::Stale)
    );
    assert_eq!(driver.empty_networks(), [(left, old)]);
    assert!(driver.cleanup_slice(left, old, None, &floors).unwrap());
    assert_eq!(driver.empty_networks(), []);
    assert_eq!(
        run(&mut driver, 3, Command::EnsureRouted(next, new)),
        Outcome::Ensured(new)
    );
}

#[test]
fn a_held_network_can_be_swept_once_a_reboot_took_it() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let subnet = slice([10, 128, 0, 64]);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::EnsureRouted(net, subnet));
    driver.state.projects.values_mut().next().unwrap().held = true;
    driver.save().unwrap();
    // While the bridge may exist, a held network is not touched.
    assert!(!driver.cleanup_slice(net, subnet, None, &floors).unwrap());
    drop(driver);
    lose_bridges_on_reboot(&engine);
    // The sweep alone repeats a check that failed at startup.
    engine.0.lock().unwrap().unavailable = true;
    let mut driver = opened(&dir, &engine, &floors);
    assert!(!driver.cleanup_slice(net, subnet, None, &floors).unwrap());
    engine.0.lock().unwrap().unavailable = false;
    assert!(driver.cleanup_slice(net, subnet, None, &floors).unwrap());
}

/// A host starts far more executions than the journal has receipt slots.
#[test]
fn forgetting_finished_operations_frees_the_journal() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let old = spec(net, 11);
    let (handle, _) = attach(&mut driver, 32 + 7, old.clone());
    let fence = Command::Fence(net, old.assignment);
    assert_eq!(run(&mut driver, 32 + 8, fence), Outcome::Fenced);
    assert_eq!(detach(&mut driver, 32 + 10, handle), Outcome::Detached);
    let filler = driver.state.receipts[&n(1)].clone();
    for permit in 2.. {
        if driver.state.receipts.len() == MAX_RECEIPTS {
            break;
        }
        driver
            .state
            .receipts
            .insert(n(permit * 32 + 7), filler.clone());
    }
    let next = Command::Attach(spec(net, 12));
    let full = Outcome::Refused(Refusal::Capacity);
    assert_eq!(run(&mut driver, 900 * 32 + 7, next.clone()), full);
    driver.forget(|id| id.get() / 32 == 1000);
    assert!(driver.state.receipts.is_empty());
    assert!(matches!(
        run(&mut driver, 1000 * 32 + 7, next),
        Outcome::Attached(..)
    ));
    // What was retired stays so without its receipts, also after a restart.
    drop(driver);
    let mut driver = opened(&dir, &engine, &floors);
    assert_eq!(driver.state.receipts.len(), 1);
    assert_eq!(
        run(&mut driver, 32 + 7, Command::Attach(old.clone())),
        Outcome::Refused(Refusal::Expired)
    );
    assert_eq!(
        run(&mut driver, 32 + 6, assigned(&old, None)),
        Outcome::Refused(Refusal::Retired)
    );
}

/// Cleanup repeats one operation ID, so a refusal for want of room must not
/// outlive the shortage.
#[test]
fn a_detach_refused_by_a_full_journal_works_once_there_is_room() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let live = spec(net, 11);
    let (handle, _) = attach(&mut driver, 32 + 7, live.clone());
    let filler = driver.state.receipts[&n(1)].clone();
    for permit in 2.. {
        if driver.state.receipts.len() == MAX_RECEIPTS {
            break;
        }
        driver
            .state
            .receipts
            .insert(n(permit * 32 + 7), filler.clone());
    }
    assert_eq!(
        run(&mut driver, 32 + 8, Command::Fence(net, live.assignment)),
        Outcome::Fenced
    );
    assert_eq!(
        detach(&mut driver, 32 + 10, handle),
        Outcome::Refused(Refusal::Capacity)
    );
    drop(driver);
    let mut driver = opened(&dir, &engine, &floors);
    driver.forget(|id| id.get() / 32 == 1);
    assert_eq!(detach(&mut driver, 32 + 10, handle), Outcome::Detached);
}

/// Another execution's unfinished operation holds the project, but not the
/// proof that this port is gone.
#[test]
fn a_held_detach_is_acknowledged_once_a_reboot_took_the_port() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let subnet = slice([10, 128, 0, 64]);
    let on = |on: bool| engine.0.lock().unwrap().unavailable = on;
    let [live, other] = [11, 12].map(|number| AttachmentSpec {
        deadline: Some(now(10_000)),
        ..spec(net, number)
    });
    let late = AttachmentSpec {
        deadline: Some(Deadline {
            clock: Uuid::from_u128(193),
            ..now(10_000)
        }),
        ..spec(net, 13)
    };
    let attach = |spec: &AttachmentSpec, host| {
        Command::AttachRouted(spec.clone(), Ipv4Addr::new(10, 128, 0, host))
    };
    let held = Outcome::Refused(Refusal::Held);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, assigned(&live, Some(subnet)));
    let Outcome::Attached(handle, _) = run(&mut driver, 2, attach(&live, 66)) else {
        panic!("not attached")
    };
    on(true);
    assert_eq!(run(&mut driver, 3, attach(&other, 67)), held);
    assert_eq!(detach(&mut driver, 4, handle), held);
    on(false);
    // While the port may exist, the saved refusal stands.
    assert_eq!(detach(&mut driver, 4, handle), held);
    drop(driver);
    lose_bridges_on_reboot(&engine);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 5, assigned(&late, Some(subnet)));
    on(true);
    assert_eq!(run(&mut driver, 6, attach(&late, 68)), held);
    assert_eq!(detach(&mut driver, 4, handle), Outcome::Detached);
}

#[test]
fn an_unfinished_operation_keeps_its_receipt() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let net = generation(1, 3);
    let live = spec(net, 11);
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 1, Command::Ensure(net));
    let (handle, _) = attach(&mut driver, 2, live.clone());
    engine.0.lock().unwrap().unavailable = true;
    let held = Outcome::Refused(Refusal::Held);
    assert_eq!(detach(&mut driver, 3, handle), held);
    assert_eq!(
        run(&mut driver, 4, Command::Fence(net, live.assignment)),
        held
    );
    driver.forget(|_| false);
    assert_eq!(
        driver.state.receipts.keys().copied().collect::<Vec<_>>(),
        [n(3), n(4)]
    );
    drop(driver);
    engine.0.lock().unwrap().unavailable = false;
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 5, Command::Recover);
    assert_eq!(detach(&mut driver, 3, handle), Outcome::Detached);
}

#[test]
fn same_boot_loss_and_newer_authority_never_restore_a_generation() {
    let floors = AuthorityFloors::empty();
    let net = generation(1, 5);
    for reboot in [false, true] {
        let dir = directory();
        let engine = Fake::default();
        let mut driver = opened(&dir, &engine, &floors);
        run(&mut driver, 1, Command::Ensure(net));
        drop(driver);
        let mut current = floors.clone();
        if reboot {
            lose_bridges_on_reboot(&engine);
            current.generations.insert(net.project, n(6));
        } else {
            engine.0.lock().unwrap().projects.clear();
        }
        let mut driver = opened(&dir, &engine, &current);
        assert_eq!(
            run(&mut driver, 2, assigned(&spec(net, 12), None)),
            Outcome::Refused(Refusal::Stale)
        );
        assert!(engine.0.lock().unwrap().projects.is_empty());
    }
}

#[test]
fn committed_floors_allow_pruning_without_resurrection() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = Network {
        generation: n(2),
        ..network(1)
    };
    let request = spec(a, 11);
    run(&mut driver, 1, Command::Ensure(a));
    let (handle, _) = attach(&mut driver, 2, request.clone());
    run(&mut driver, 3, Command::Fence(a, request.assignment));
    assert_eq!(detach(&mut driver, 4, handle), Outcome::Detached);
    run(&mut driver, 5, Command::Remove(a));
    assert!(driver.state.retired.contains(&request.attachment));
    assert!(driver.state.fenced.contains(&request.assignment));

    let mut floors = AuthorityFloors::empty();
    floors.retired_networks.insert(a);
    run_with(&mut driver, 6, Command::Recover, &floors);
    let older = Network {
        generation: n(1),
        ..a
    };
    assert_eq!(
        run(&mut driver, 7, Command::Ensure(older)),
        Outcome::Refused(Refusal::Stale)
    );
    let next = Network {
        generation: n(3),
        ..a
    };
    floors.generations.insert(a.project, next.generation);
    floors.retired_attachments.insert(request.attachment);
    floors.fenced_assignments.insert(request.assignment);
    run_with(&mut driver, 8, Command::Recover, &floors);
    drop(driver);
    let mut driver = opened(&dir, &engine, &floors);
    assert!(!driver.state.projects.contains_key(&a.project));
    assert!(driver.state.retired.is_empty());
    assert!(driver.state.fenced.is_empty());

    assert!(matches!(
        run(&mut driver, 9, Command::Ensure(next)),
        Outcome::Ensured(_)
    ));
    assert_eq!(
        run(
            &mut driver,
            10,
            Command::Attach(AttachmentSpec {
                network: next,
                ..request.clone()
            })
        ),
        Outcome::Refused(Refusal::Expired)
    );
    assert_eq!(
        run(
            &mut driver,
            11,
            Command::Attach(AttachmentSpec {
                network: next,
                assignment: spec(next, 12).assignment,
                ..request
            })
        ),
        Outcome::Refused(Refusal::Retired)
    );
}

#[test]
fn handle_with_wrong_token_is_stale() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    run(&mut driver, 1, Command::Ensure(a));
    let (handle, _) = attach(&mut driver, 2, spec(a, 11));
    let forged = AttachmentHandle {
        token: Uuid::nil(),
        ..handle
    };
    assert_eq!(
        run(&mut driver, 3, Command::Ready(forged, true)),
        Outcome::Refused(Refusal::Stale)
    );
    assert_eq!(
        detach(&mut driver, 4, forged),
        Outcome::Refused(Refusal::Stale)
    );
}

#[test]
fn retired_attachment_floor_holds_live_inventory() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    run(&mut driver, 1, Command::Ensure(a));
    let request = spec(a, 11);
    let (handle, _) = attach(&mut driver, 2, request.clone());
    run(&mut driver, 3, Command::Ready(handle, true));
    let mut floors = AuthorityFloors::empty();
    floors.retired_attachments.insert(request.attachment);
    assert!(matches!(
        driver.execute(n(4), Command::Observe(a), None, &floors),
        Err(Error::AuthorityFloor)
    ));
    assert!(driver.lookup(a, &request.service, now(1)).is_empty());
    let Outcome::Observed(held) = run_with(&mut driver, 4, Command::Recover, &floors) else {
        panic!("missing held inventory");
    };
    assert!(held[0].held);
}

#[test]
fn assignment_cannot_cross_project_networks() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    let b = network(2);
    run(&mut driver, 1, Command::Ensure(a));
    run(&mut driver, 2, Command::Ensure(b));
    let (active, _) = attach(&mut driver, 3, spec(a, 11));
    let request = AttachmentSpec {
        assignment: active.assignment,
        ..spec(b, 12)
    };
    assert_eq!(
        run(&mut driver, 4, Command::Attach(request)),
        Outcome::Refused(Refusal::Conflict)
    );
}

#[test]
fn held_project_rejects_attach_even_when_engine_is_back() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    run(&mut driver, 1, Command::Ensure(a));
    drop(driver);
    engine.0.lock().unwrap().unavailable = true;
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    engine.0.lock().unwrap().unavailable = false;
    assert_eq!(
        run(&mut driver, 2, Command::Attach(spec(a, 11))),
        Outcome::Refused(Refusal::Held)
    );
}

#[test]
fn ensure_requires_generation_newer_than_tombstone() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = Network {
        generation: n(2),
        ..network(1)
    };
    run(&mut driver, 1, Command::Ensure(a));
    run(&mut driver, 2, Command::Remove(a));
    assert_eq!(
        run(&mut driver, 3, Command::Ensure(a)),
        Outcome::Refused(Refusal::Stale)
    );
    assert_eq!(
        run(
            &mut driver,
            4,
            Command::Ensure(Network {
                generation: n(1),
                ..a
            })
        ),
        Outcome::Refused(Refusal::Stale)
    );
}

#[test]
fn recovery_can_retire_a_stale_undispatched_generation() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    engine.0.lock().unwrap().fail_project = Some(a);
    assert_eq!(
        run(&mut driver, 1, Command::Ensure(a)),
        Outcome::Refused(Refusal::Held)
    );
    let mut floors = AuthorityFloors::empty();
    floors.generations.insert(a.project, n(2));
    assert_eq!(
        run_with(&mut driver, 2, Command::Recover, &floors),
        Outcome::Observed(vec![])
    );
    assert_eq!(
        run(&mut driver, 1, Command::Ensure(a)),
        Outcome::Refused(Refusal::Retired)
    );
    assert_eq!(engine.0.lock().unwrap().calls, 0);
}

#[test]
fn queued_dns_reply_cannot_follow_a_reused_address() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    let (old, address) = attach(
        &mut driver,
        2,
        AttachmentSpec {
            egress: Egress::Outbound,
            ..spec(network, 11)
        },
    );
    assert!(driver.accepts_forwarded_reply(old, address, now(1)));
    assert_eq!(detach(&mut driver, 3, old), Outcome::Detached);
    let (replacement, reused) = attach(
        &mut driver,
        4,
        AttachmentSpec {
            egress: Egress::Outbound,
            ..spec(network, 12)
        },
    );
    assert_eq!(address, reused);
    assert!(!driver.accepts_forwarded_reply(old, address, now(1)));
    assert!(driver.accepts_forwarded_reply(replacement, reused, now(1)));
    run(
        &mut driver,
        5,
        Command::Fence(network, replacement.assignment),
    );
    assert!(!driver.accepts_forwarded_reply(replacement, reused, now(1)));
}

fn with_spare_addresses(dir: &tempfile::TempDir, engine: &Fake) -> ProjectNetworks<Fake> {
    ProjectNetworks::open(
        &dir.path().canonicalize().unwrap(),
        Range {
            project_prefix: 29,
            ..RANGE
        },
        &AuthorityFloors::empty(),
        engine.clone(),
    )
    .unwrap()
}

#[test]
fn ready_and_attach_complete_after_another_port_vanishes() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = with_spare_addresses(&dir, &engine);
    let net = network(1);
    let service = spec(net, 12);
    run(&mut driver, 1, Command::Ensure(net));
    let (client, departed_address) = attach(&mut driver, 2, spec(net, 11));
    let (server, server_address) = attach(&mut driver, 3, service.clone());
    engine
        .0
        .lock()
        .unwrap()
        .vanished
        .insert(client.attachment());

    assert_eq!(
        run(&mut driver, 4, Command::Ready(server, true)),
        Outcome::Updated
    );
    assert_eq!(
        driver.lookup(net, &service.service, now(1)),
        [server_address]
    );
    let (next, new_address) = attach(&mut driver, 5, spec(net, 13));
    assert_ne!(new_address, departed_address);
    assert_eq!(detach(&mut driver, 6, client), Outcome::Detached);
    assert_eq!(detach(&mut driver, 7, next), Outcome::Detached);
    assert_eq!(detach(&mut driver, 8, server), Outcome::Detached);
    assert_eq!(run(&mut driver, 9, Command::Remove(net)), Outcome::Removed);
}

#[test]
fn interrupted_attach_rolls_back_with_another_port_absent() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = with_spare_addresses(&dir, &engine);
    let net = network(1);
    run(&mut driver, 1, Command::Ensure(net));
    let (client, _) = attach(&mut driver, 2, spec(net, 11));
    engine.0.lock().unwrap().partial_attach = true;
    let attach_request = Command::Attach(spec(net, 12));
    assert_eq!(
        run(&mut driver, 3, attach_request.clone()),
        Outcome::Refused(Refusal::Held)
    );
    engine
        .0
        .lock()
        .unwrap()
        .vanished
        .insert(client.attachment());

    drop(driver);
    let mut driver = with_spare_addresses(&dir, &engine);
    assert_eq!(
        run(&mut driver, 3, attach_request),
        Outcome::Refused(Refusal::InvalidTarget)
    );
    assert!(engine.0.lock().unwrap().partial_port.is_none());
    assert_eq!(detach(&mut driver, 4, client), Outcome::Detached);
    assert_eq!(run(&mut driver, 5, Command::Remove(net)), Outcome::Removed);
}

#[test]
fn interrupted_attach_requires_the_new_port_for_positive_confirmation() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = with_spare_addresses(&dir, &engine);
    let net = network(1);
    run(&mut driver, 1, Command::Ensure(net));
    let request = spec(net, 11);
    engine.0.lock().unwrap().lose_reply = true;
    assert_eq!(
        run(&mut driver, 2, Command::Attach(request.clone())),
        Outcome::Refused(Refusal::Held)
    );
    engine.0.lock().unwrap().vanished.insert(request.attachment);

    drop(driver);
    let mut driver = with_spare_addresses(&dir, &engine);
    assert_eq!(
        run(&mut driver, 2, Command::Attach(request)),
        Outcome::Refused(Refusal::InvalidTarget)
    );
    assert_eq!(run(&mut driver, 3, Command::Remove(net)), Outcome::Removed);
}

#[test]
fn another_executions_fence_holds_renewal_only_until_its_local_fence() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let mut driver = with_spare_addresses(&dir, &engine);
    let id = network(1);
    run(&mut driver, 1, Command::Ensure(id));
    let mut fenced_spec = spec(id, 11);
    fenced_spec.deadline = Some(now(8_000));
    let mut running_spec = spec(id, 12);
    running_spec.deadline = Some(now(8_000));
    let (fenced_handle, _) = attach(&mut driver, 2, fenced_spec.clone());
    let (running, _) = attach(&mut driver, 3, running_spec);
    let mut fenced = floors.clone();
    fenced.fenced_assignments.insert(fenced_spec.assignment);
    // Control committed a fence for the first execution only. Until that
    // execution's cleanup applies it, the shared controller holds the other.
    for _ in 0..2 {
        assert_eq!(
            driver
                .renew_deadline(running, now(8_000), now(10_000), &fenced)
                .unwrap(),
            Outcome::Refused(Refusal::Held)
        );
    }
    assert_eq!(
        driver
            .execute(
                n(4),
                Command::Fence(id, fenced_spec.assignment),
                None,
                &fenced
            )
            .unwrap(),
        Outcome::Fenced
    );
    assert_eq!(
        driver
            .renew_deadline(running, now(8_000), now(10_000), &fenced)
            .unwrap(),
        Outcome::Updated
    );
    assert_eq!(
        driver
            .renew_deadline(fenced_handle, now(8_000), now(10_000), &fenced)
            .unwrap(),
        Outcome::Refused(Refusal::Expired)
    );
}

#[test]
fn renewal_requires_a_strictly_later_deadline() {
    let dir = directory();
    let engine = Fake::default();
    let floors = AuthorityFloors::empty();
    let mut driver = opened(&dir, &engine, &floors);
    let id = network(1);
    run(&mut driver, 1, Command::Ensure(id));
    let mut requested = spec(id, 12);
    requested.deadline = Some(now(8_000));
    let (handle, _) = attach(&mut driver, 2, requested);
    for earlier_or_same in [now(7_000), now(8_000)] {
        assert_eq!(
            driver
                .renew_deadline(handle, now(8_000), earlier_or_same, &floors)
                .unwrap(),
            Outcome::Refused(Refusal::Expired)
        );
    }
    assert_eq!(
        driver
            .renew_deadline(handle, now(8_000), now(8_001), &floors)
            .unwrap(),
        Outcome::Updated
    );
}

#[test]
fn renewal_requires_the_old_deadline_to_cover_the_dispatch_margin() {
    // The fake engine's clock reads one millisecond.
    for (installed, expected) in [
        (4_000, Outcome::Refused(Refusal::Expired)),
        (4_001, Outcome::Updated),
    ] {
        let dir = directory();
        let engine = Fake::default();
        let floors = AuthorityFloors::empty();
        let mut driver = opened(&dir, &engine, &floors);
        let id = network(1);
        run(&mut driver, 1, Command::Ensure(id));
        let mut requested = spec(id, 12);
        requested.deadline = Some(now(installed));
        let (handle, _) = attach(&mut driver, 2, requested);
        assert_eq!(
            driver
                .renew_deadline(handle, now(installed), now(10_000), &floors)
                .unwrap(),
            expected,
            "installed {installed}"
        );
    }
}

fn dns_query(labels: &[&str]) -> Vec<u8> {
    let mut bytes = vec![1, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in labels {
        bytes.push(label.len() as u8);
        bytes.extend(label.as_bytes());
    }
    bytes.push(0);
    bytes.extend([0, 1, 0, 1]);
    bytes
}

/// A renewal holds the controller for 1.5 s inside the engine, as a native
/// rule rewrite with its read-backs can. Lookups read the published view
/// instead and are answered at once, from the committed deadline the
/// renewal is replacing; the uncommitted one is never served.
#[test]
fn dns_answers_from_the_published_view_while_a_renewal_holds_the_controller() {
    use std::time::{Duration, Instant as Wall};
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let network = network(1);
    run(&mut driver, 1, Command::Ensure(network));
    let deadline = Some(now(8_000));
    let (server, server_address) = attach(
        &mut driver,
        2,
        AttachmentSpec {
            deadline,
            ..spec(network, 11)
        },
    );
    run(&mut driver, 3, Command::Ready(server, true));
    // A project /30 holds one member, which asks for its own service.
    let client_address = server_address;
    let snapshot = driver.dns();
    let query = dns_query(&["web", "cvl"]);
    let committed = |view: &DnsView, network, name: &ProjectName, now| {
        let answer = ProjectAnswer::Records(vec![server], Vec::new());
        match view.committed_answer(network, name, now, answer) {
            resolver::Lookup::Groups(groups) => Some(groups.local),
            resolver::Lookup::Unavailable => None,
            resolver::Lookup::Absent => panic!("a committed name is never absent"),
        }
    };
    let answer = |at: u64| match snapshot.view().serve(
        network,
        client_address,
        &query,
        now(at),
        false,
        committed,
    ) {
        DnsServe::Reply(reply, until) => {
            assert!(
                until.is_some(),
                "the querier's own deadline bounds the reply"
            );
            reply
        }
        _ => panic!("no reply at {at} ms"),
    };
    let addresses = |reply: Vec<u8>| -> Vec<u8> {
        if reply[6..8] == [0, 1] {
            reply[reply.len() - 4..].to_vec()
        } else {
            Vec::new()
        }
    };
    let name = ProjectName {
        label: "web".to_owned().try_into().unwrap(),
        project: None,
    };
    assert_eq!(
        snapshot.view().ready(network, &name.label, now(1)),
        [server_address]
    );
    assert_eq!(addresses(answer(1)), server_address.octets());

    let (started, stalled) = std::sync::mpsc::channel();
    engine.0.lock().unwrap().stall = Some((Duration::from_millis(1_500), started));
    let controller = Arc::new(Mutex::new(driver));
    let renewal = {
        let controller = controller.clone();
        std::thread::spawn(move || {
            let mut driver = controller.lock().unwrap();
            let floors = driver.floors.clone();
            driver
                .renew_deadline(server, now(8_000), now(10_000), &floors)
                .unwrap()
        })
    };
    stalled.recv().unwrap();
    let held = Wall::now();
    let mut lookups = 0;
    while held.elapsed() < Duration::from_millis(1_000) {
        assert!(
            controller.try_lock().is_err(),
            "the renewal holds the controller"
        );
        let asked = Wall::now();
        assert_eq!(addresses(answer(1)), server_address.octets());
        assert!(
            asked.elapsed() < Duration::from_millis(250),
            "lookup took {:?}",
            asked.elapsed()
        );
        // The renewed deadline is not committed yet: past the installed one
        // the service is unavailable, not answered.
        assert!(committed(&snapshot.view(), network, &name, now(8_500)).is_none());
        lookups += 1;
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(lookups >= 5, "{lookups} lookups during the renewal");
    assert_eq!(renewal.join().unwrap(), Outcome::Updated);
    assert_eq!(
        committed(&snapshot.view(), network, &name, now(8_500)),
        Some(vec![server_address])
    );

    // A floor the controller has not refreshed with yet still holds DNS.
    snapshot.fence(&BTreeSet::from([spec(network, 11).assignment]));
    assert!(matches!(
        snapshot.view().serve(
            network,
            client_address,
            &query,
            now(1),
            false,
            |_, _, _, _| None
        ),
        DnsServe::Drop
    ));
    snapshot.fence(&BTreeSet::new());
    assert_eq!(addresses(answer(1)), server_address.octets());
    // Adding to the fenced set keeps what it already holds.
    snapshot.fence(&BTreeSet::from([spec(network, 11).assignment]));
    snapshot.fence_more(&BTreeSet::from([spec(network, 99).assignment]));
    assert!(matches!(
        snapshot.view().serve(
            network,
            client_address,
            &query,
            now(1),
            false,
            |_, _, _, _| None
        ),
        DnsServe::Drop
    ));
    snapshot.fence(&BTreeSet::new());
    assert_eq!(addresses(answer(1)), server_address.octets());

    // Any other operation in flight holds the project's DNS as before.
    let mut driver = controller.lock().unwrap();
    engine.0.lock().unwrap().lose_reply = true;
    assert_eq!(
        run(&mut driver, 4, Command::Ready(server, false)),
        Outcome::Refused(Refusal::Held)
    );
    assert!(matches!(
        snapshot.view().serve(
            network,
            client_address,
            &query,
            now(1),
            false,
            |_, _, _, _| None
        ),
        DnsServe::Drop
    ));
}

/// A floor fencing one member holds operations until the member is fenced
/// locally, but takes only that member out of DNS: the other project
/// resolves throughout, and once the fence completes `lookup` and the view
/// still agree.
#[test]
fn completed_fence_republishes_the_view_for_other_projects() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let (a, b) = (network(1), network(2));
    run(&mut driver, 1, Command::Ensure(a));
    run(&mut driver, 2, Command::Ensure(b));
    let (first, _) = attach(&mut driver, 3, spec(a, 11));
    let (second, address) = attach(&mut driver, 4, spec(b, 21));
    run(&mut driver, 5, Command::Ready(first, true));
    run(&mut driver, 6, Command::Ready(second, true));
    let name: EndpointName = "web".to_owned().try_into().unwrap();
    assert_eq!(driver.dns().view().ready(b, &name, now(1)), [address]);

    let mut floors = driver.floors.clone();
    floors.fenced_assignments.insert(spec(a, 11).assignment);
    driver.refresh_floors(&floors).unwrap();
    assert!(driver.authority_held);
    assert!(driver.dns().view().ready(a, &name, now(1)).is_empty());
    assert!(driver.lookup(a, &name, now(1)).is_empty());
    assert_eq!(driver.dns().view().ready(b, &name, now(1)), [address]);
    assert_eq!(
        run_with(
            &mut driver,
            7,
            Command::Fence(a, spec(a, 11).assignment),
            &floors
        ),
        Outcome::Fenced
    );
    assert!(!driver.authority_held);
    assert!(driver.dns().view().ready(a, &name, now(1)).is_empty());
    assert!(driver.lookup(a, &name, now(1)).is_empty());
    assert_eq!(driver.lookup(b, &name, now(1)), [address]);
    assert_eq!(driver.dns().view().ready(b, &name, now(1)), [address]);
}

/// Each authority guard on the resolver view holds on its own: a held
/// project, a fence pending on a project's network, held authority and a
/// foreign boot clock each answer nothing, while an unaffected project
/// keeps answering.
#[test]
fn the_resolver_view_answers_nothing_without_authority() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let (a, b) = (network(1), network(2));
    run(&mut driver, 1, Command::Ensure(a));
    run(&mut driver, 2, Command::Ensure(b));
    let (first, first_address) = attach(&mut driver, 3, spec(a, 11));
    let (second, second_address) = attach(&mut driver, 4, spec(b, 21));
    run(&mut driver, 5, Command::Ready(first, true));
    run(&mut driver, 6, Command::Ready(second, true));
    let name: EndpointName = "web".to_owned().try_into().unwrap();
    let ready = |driver: &ProjectNetworks<Fake>, network, at: Deadline| {
        driver.dns().view().ready(network, &name, at)
    };
    assert_eq!(ready(&driver, a, now(1)), [first_address]);
    assert_eq!(ready(&driver, b, now(1)), [second_address]);

    // Another boot's clock.
    let foreign = Deadline {
        clock: Uuid::from_u128(193),
        ..now(1)
    };
    assert!(ready(&driver, a, foreign).is_empty());
    assert!(driver.lookup(a, &name, foreign).is_empty());

    // Held authority: a retired network generation holds every project.
    let mut floors = driver.floors.clone();
    floors.retired_networks.insert(a);
    driver.refresh_floors(&floors).unwrap();
    assert!(ready(&driver, a, now(1)).is_empty());
    assert!(ready(&driver, b, now(1)).is_empty());
    assert!(driver.lookup(b, &name, now(1)).is_empty());
    driver.refresh_floors(&AuthorityFloors::empty()).unwrap();
    assert_eq!(ready(&driver, b, now(1)), [second_address]);

    // An unhealthy journal holds every project.
    driver.journal.set_healthy(false);
    driver.publish();
    assert!(ready(&driver, b, now(1)).is_empty());
    assert!(driver.lookup(b, &name, now(1)).is_empty());
    driver.journal.set_healthy(true);
    driver.publish();
    assert_eq!(ready(&driver, b, now(1)), [second_address]);

    // A fence still pending on A's network holds A only.
    engine.0.lock().unwrap().unavailable = true;
    assert_eq!(
        run(&mut driver, 7, Command::Fence(a, spec(a, 11).assignment)),
        Outcome::Refused(Refusal::Held)
    );
    engine.0.lock().unwrap().unavailable = false;
    assert!(ready(&driver, a, now(1)).is_empty());
    assert_eq!(ready(&driver, b, now(1)), [second_address]);
    drop(driver);

    // A held project: B's port vanished, so reopening cannot audit it.
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    run(&mut driver, 1, Command::Ensure(a));
    run(&mut driver, 2, Command::Ensure(b));
    let (first, first_address) = attach(&mut driver, 3, spec(a, 11));
    let (second, _) = attach(&mut driver, 4, spec(b, 21));
    run(&mut driver, 5, Command::Ready(first, true));
    run(&mut driver, 6, Command::Ready(second, true));
    drop(driver);
    engine
        .0
        .lock()
        .unwrap()
        .vanished
        .insert(spec(b, 21).attachment);
    let driver = opened(&dir, &engine, &AuthorityFloors::empty());
    assert!(driver.state.projects[&b.project].held);
    assert!(ready(&driver, b, now(1)).is_empty());
    assert_eq!(ready(&driver, a, now(1)), [first_address]);
}

/// A member's own fence or pending operation takes only that member out of
/// project DNS, as an answer and as a querier; the other members of the
/// project keep resolving, and `lookup` agrees with the published view.
#[test]
fn member_fences_and_operations_silence_only_their_member() {
    let dir = directory();
    let engine = Fake::default();
    let range = Range {
        project_prefix: 28,
        ..RANGE
    };
    let mut driver = ProjectNetworks::open(
        &dir.path().canonicalize().unwrap(),
        range,
        &AuthorityFloors::empty(),
        engine.clone(),
    )
    .unwrap();
    let project = network(1);
    let (web, api): (EndpointName, EndpointName) = (
        "web".to_owned().try_into().unwrap(),
        "api".to_owned().try_into().unwrap(),
    );
    run(&mut driver, 1, Command::Ensure(project));
    let (b, b_address) = attach(
        &mut driver,
        2,
        AttachmentSpec {
            service: api.clone(),
            ..spec(project, 21)
        },
    );
    let (a, a_address) = attach(&mut driver, 3, spec(project, 11));
    run(&mut driver, 4, Command::Ready(b, true));
    run(&mut driver, 5, Command::Ready(a, true));
    let query = |name: &str| dns_query(&[name, "cvl"]);
    // What one name resolves to, from the published view and from lookup,
    // which must agree.
    let names = |driver: &ProjectNetworks<Fake>, name: &EndpointName| {
        let view = driver.dns().view().ready(project, name, now(1));
        assert_eq!(
            view,
            driver.lookup(project, name, now(1)),
            "view and lookup"
        );
        view
    };
    // Whether a querier at `source` gets a reply at all.
    let replies = |driver: &ProjectNetworks<Fake>, source: Ipv4Addr| {
        matches!(
            driver
                .dns()
                .view()
                .serve(project, source, &query("api"), now(1), false, local),
            DnsServe::Reply(..)
        )
    };
    let b_resolves = |driver: &ProjectNetworks<Fake>| {
        assert_eq!(names(driver, &api), [b_address]);
        assert!(replies(driver, b_address), "B is answered");
    };
    let a_silent = |driver: &ProjectNetworks<Fake>| {
        assert!(names(driver, &web).is_empty(), "A is never named");
        assert!(!replies(driver, a_address), "A is never answered");
    };
    b_resolves(&driver);
    assert_eq!(names(&driver, &web), [a_address]);
    assert!(replies(&driver, a_address));

    // A pending Ready of A.
    engine.0.lock().unwrap().lose_reply = true;
    assert_eq!(
        run(&mut driver, 6, Command::Ready(a, false)),
        Outcome::Refused(Refusal::Held)
    );
    assert!(matches!(
        driver.state.pending[&project.project].effect,
        Effect::Ready(..)
    ));
    b_resolves(&driver);
    a_silent(&driver);
    run(&mut driver, 7, Command::Recover);
    run(&mut driver, 8, Command::Ready(a, true));
    assert_eq!(names(&driver, &web), [a_address]);

    // A pending Attach of a new member C, which is never named either.
    engine.0.lock().unwrap().lose_reply = true;
    assert_eq!(
        run(&mut driver, 9, Command::Attach(spec(project, 13))),
        Outcome::Refused(Refusal::Held)
    );
    assert!(matches!(
        driver.state.pending[&project.project].effect,
        Effect::Attach(..)
    ));
    b_resolves(&driver);
    assert_eq!(names(&driver, &web), [a_address]);
    assert!(names(&driver, &"web-13".to_owned().try_into().unwrap()).is_empty());
    run(&mut driver, 10, Command::Recover);

    // A floor fencing A, before the controller fences it locally, and the
    // same assignment fenced in the resolver ahead of the controller.
    let mut floors = driver.floors.clone();
    floors
        .fenced_assignments
        .insert(spec(project, 11).assignment);
    driver.refresh_floors(&floors).unwrap();
    b_resolves(&driver);
    a_silent(&driver);
    driver.refresh_floors(&AuthorityFloors::empty()).unwrap();
    assert_eq!(names(&driver, &web), [a_address]);
    driver
        .dns()
        .fence_more(&BTreeSet::from([spec(project, 11).assignment]));
    b_resolves(&driver);
    assert!(driver.dns().view().ready(project, &web, now(1)).is_empty());
    assert!(!replies(&driver, a_address));
    driver.dns().fence(&BTreeSet::new());

    // A's cleanup: its fence pending, then complete, then its detach pending.
    engine.0.lock().unwrap().unavailable = true;
    assert_eq!(
        run(
            &mut driver,
            11,
            Command::Fence(project, spec(project, 11).assignment)
        ),
        Outcome::Refused(Refusal::Held)
    );
    assert!(!driver.state.fences.is_empty(), "the fence is pending");
    engine.0.lock().unwrap().unavailable = false;
    b_resolves(&driver);
    a_silent(&driver);
    run(&mut driver, 12, Command::Recover);
    assert!(driver.state.fences.is_empty(), "the fence completed");
    b_resolves(&driver);
    a_silent(&driver);
    engine.0.lock().unwrap().lose_reply = true;
    assert_eq!(detach(&mut driver, 13, a), Outcome::Refused(Refusal::Held));
    assert!(matches!(
        driver.state.pending[&project.project].effect,
        Effect::Detach(..)
    ));
    b_resolves(&driver);
    a_silent(&driver);
    run(&mut driver, 14, Command::Recover);
    assert!(driver.state.pending.is_empty());
    assert!(
        !driver.state.projects[&project.project]
            .endpoints
            .contains_key(&a.attachment)
    );
    b_resolves(&driver);
    a_silent(&driver);

    // Ensure and Remove stay project-level. Neither can be pending while a
    // member is live (Ensure needs an absent or removed project, Remove an
    // empty one), so build that state directly.
    let installed = driver.state.projects[&project.project].clone();
    for effect in [
        Effect::Ensure(project, installed.subnet),
        Effect::Remove(project, installed.subnet),
    ] {
        driver.state.pending.insert(
            project.project,
            Pending {
                id: None,
                effect,
                committed: installed.clone(),
                success: Outcome::Updated,
            },
        );
        driver.publish();
        assert!(
            names(&driver, &api).is_empty(),
            "a project-level operation holds B"
        );
        assert!(!replies(&driver, b_address));
    }
    driver.state.pending.clear();
    driver.publish();
    b_resolves(&driver);
    // A removed project keeps no members; a tombstone that did would still
    // answer nothing.
    driver
        .state
        .projects
        .get_mut(&project.project)
        .unwrap()
        .removed = true;
    driver.publish();
    assert!(names(&driver, &api).is_empty(), "a removed project holds B");
    assert!(!replies(&driver, b_address));
}

/// A view filtered by caller-fenced assignments is built once and reused
/// until the controller publishes or the fenced set changes, and each
/// rebuild reflects the change.
#[test]
fn the_filtered_view_is_cached_until_a_publish_or_fence_change() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let (a, b) = (network(1), network(2));
    run(&mut driver, 1, Command::Ensure(a));
    run(&mut driver, 2, Command::Ensure(b));
    let (first, _) = attach(&mut driver, 3, spec(a, 11));
    let (second, address) = attach(&mut driver, 4, spec(b, 21));
    run(&mut driver, 5, Command::Ready(first, true));
    run(&mut driver, 6, Command::Ready(second, true));
    let name: EndpointName = "web".to_owned().try_into().unwrap();
    let snapshot = driver.dns();
    snapshot.fence_more(&BTreeSet::from([spec(a, 11).assignment]));
    let filtered = snapshot.view();
    assert!(
        Arc::ptr_eq(&filtered, &snapshot.view()),
        "reused per lookup"
    );
    assert!(filtered.ready(a, &name, now(1)).is_empty());
    assert_eq!(filtered.ready(b, &name, now(1)), [address]);

    driver.publish();
    let republished = snapshot.view();
    assert!(
        !Arc::ptr_eq(&filtered, &republished),
        "a publish rebuilds it"
    );
    assert!(republished.ready(a, &name, now(1)).is_empty());

    snapshot.fence_more(&BTreeSet::from([spec(b, 21).assignment]));
    assert!(
        snapshot.view().ready(b, &name, now(1)).is_empty(),
        "a fence rebuilds it"
    );
    snapshot.unfence(&BTreeSet::from([
        spec(a, 11).assignment,
        spec(b, 21).assignment,
    ]));
    assert_eq!(snapshot.view().ready(b, &name, now(1)), [address]);
    assert!(snapshot.fenced().is_empty());
}

/// What one resolver poll does with a query.
#[derive(Debug, PartialEq)]
enum Answered {
    /// A reply: its response code and A records, in order.
    Reply(u8, Vec<Ipv4Addr>),
    /// Sent to the configured upstream for this querier's attachment.
    Forwarded(AttachmentHandle),
    /// No reply at all.
    Dropped,
}

/// The local resolver's addresses for a name.
fn local(
    view: &DnsView,
    network: Network,
    name: &ProjectName,
    now: Deadline,
) -> Option<Vec<Ipv4Addr>> {
    match view.local_answer(network, name, now) {
        crate::resolver::Lookup::Groups(groups) => Some(groups.local),
        _ => Some(Vec::new()),
    }
}

/// The whole project zone policy as a member sees it, on the resolver path
/// `poll_dns` uses: the querier's network, address and egress select the
/// answer, the name and type select its records. Project names answer from
/// that project only, in `cvl` and the one-release `cnv` alike. Every other
/// name inside either zone is NXDOMAIN and is never forwarded. Only a public
/// A or AAAA question from an outbound member reaches the upstream. A source
/// that is not a live member of that exact network generation gets nothing,
/// and after cleanup a new generation answers afresh with no stale name.
#[test]
fn project_dns_answers_by_querier_zone_and_name() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = ProjectNetworks::open(
        &dir.path().canonicalize().unwrap(),
        Range {
            project_prefix: 28,
            ..RANGE
        },
        &AuthorityFloors::empty(),
        engine.clone(),
    )
    .unwrap();
    const A: u16 = 1;
    const TXT: u16 = 16;
    const AAAA: u16 = 28;
    let member = |network, number, service: &str, egress| AttachmentSpec {
        service: service.to_owned().try_into().unwrap(),
        replica: format!("{service}-01").try_into().unwrap(),
        egress,
        ..spec(network, number)
    };
    let ask = |driver: &ProjectNetworks<Fake>,
               network: Network,
               source: Ipv4Addr,
               name: &str,
               kind: u16,
               upstream: bool| {
        let mut query = dns_query(&name.split('.').collect::<Vec<_>>());
        let end = query.len();
        query[end - 4..end - 2].copy_from_slice(&kind.to_be_bytes());
        match driver
            .dns()
            .view()
            .serve(network, source, &query, now(1), upstream, local)
        {
            DnsServe::Reply(reply, _) => {
                assert_eq!(reply[..2], query[..2], "{name}: reply id");
                // A response to a standard query that echoes RD; AA and RA stay clear.
                assert_eq!(reply[2] & 0xfe, 0x80, "{name}: response flags");
                assert_eq!(reply[3] & 0xf0, 0, "{name}: RA and Z clear");
                assert_eq!(reply[12..end], query[12..], "{name}: echoed question");
                let records = u16::from_be_bytes([reply[6], reply[7]]);
                let addresses: Vec<_> = reply[end..]
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(|record| {
                        assert_eq!(record[..12], [0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4]);
                        Ipv4Addr::from(<[u8; 4]>::try_from(&record[12..]).unwrap())
                    })
                    .collect();
                assert_eq!(usize::from(records), addresses.len(), "{name}");
                Answered::Reply(reply[3] & 15, addresses)
            }
            DnsServe::Forward(handle) => Answered::Forwarded(handle),
            DnsServe::Drop => Answered::Dropped,
        }
    };
    let (a, b) = (network(1), network(2));
    let Outcome::Ensured(a_subnet) = run(&mut driver, 1, Command::Ensure(a)) else {
        panic!("ensure a");
    };
    let Outcome::Ensured(b_subnet) = run(&mut driver, 2, Command::Ensure(b)) else {
        panic!("ensure b");
    };
    assert_ne!(a_subnet, b_subnet);
    let (client, client_address) =
        attach(&mut driver, 3, member(a, 11, "client", Egress::Outbound));
    let (worker, worker_address) = attach(&mut driver, 4, member(a, 12, "worker", Egress::None));
    let (web, web_address) = attach(&mut driver, 5, member(a, 13, "web", Egress::None));
    let (b_web, b_web_address) = attach(&mut driver, 6, member(b, 21, "web", Egress::None));
    let (billing, billing_address) = attach(&mut driver, 7, member(b, 22, "billing", Egress::None));
    for (index, handle) in [(8, web), (9, b_web), (10, billing)] {
        assert_eq!(
            run(&mut driver, index, Command::Ready(handle, true)),
            Outcome::Updated
        );
    }
    let reply = |code, addresses: &[Ipv4Addr]| Answered::Reply(code, addresses.to_vec());
    let nxdomain = reply(3, &[]);
    let refused = reply(5, &[]);

    // Each project's own records, in either zone spelling and any case.
    for name in ["web.cvl", "web.cnv", "WeB.CvL", "web.CNV"] {
        for (source, upstream) in [(client_address, true), (worker_address, false)] {
            assert_eq!(
                ask(&driver, a, source, name, A, upstream),
                reply(0, &[web_address]),
                "{name}"
            );
        }
        assert_eq!(
            ask(&driver, b, b_web_address, name, A, true),
            reply(0, &[b_web_address]),
            "{name}"
        );
    }
    assert_ne!(web_address, b_web_address);
    assert_eq!(
        ask(&driver, b, b_web_address, "billing.cvl", A, true),
        reply(0, &[billing_address])
    );
    // AAAA in the zone: the name exists and has no IPv6 record.
    assert_eq!(
        ask(&driver, a, client_address, "web.cvl", AAAA, true),
        reply(0, &[])
    );

    // Unknown internal names, including another project's service, the zone
    // apex and deeper names, are NXDOMAIN for an outbound member and are
    // never forwarded.
    for name in [
        "billing.cvl",
        "billing.cnv",
        "missing.cvl",
        "missing.cnv",
        "a.web.cvl",
        "a.web.cnv",
        "cvl",
        "cnv",
    ] {
        for kind in [A, AAAA, TXT] {
            assert_eq!(
                ask(&driver, a, client_address, name, kind, true),
                nxdomain,
                "{name} type {kind}"
            );
        }
    }

    // A public question goes upstream only for an outbound member with an
    // upstream configured. ANY is refused for everyone.
    for kind in [A, AAAA, TXT] {
        assert_eq!(
            ask(&driver, a, client_address, "example.com", kind, true),
            Answered::Forwarded(client)
        );
        assert_eq!(
            ask(&driver, a, client_address, "example.com", kind, false),
            refused
        );
        assert_eq!(
            ask(&driver, a, worker_address, "example.com", kind, true),
            refused
        );
        assert_eq!(
            ask(
                &driver,
                a,
                worker_address,
                "web.cvl.example.com",
                kind,
                true
            ),
            refused
        );
    }
    assert_eq!(
        ask(&driver, a, client_address, "example.com", 255, true),
        refused
    );

    // Sources that are not live members of this exact network generation.
    let unassigned = Ipv4Addr::from(u32::from(a_subnet.base) + 14);
    assert!(![client_address, worker_address, web_address].contains(&unassigned));
    for (network, source) in [
        (a, b_web_address),
        (b, client_address),
        (a, a_subnet.gateway()),
        (a, unassigned),
        (
            Network {
                generation: n(2),
                ..a
            },
            client_address,
        ),
    ] {
        for name in ["web.cvl", "example.com"] {
            assert_eq!(
                ask(&driver, network, source, name, A, true),
                Answered::Dropped,
                "{source} on {network:?} for {name}"
            );
        }
    }

    // A withdrawn replica leaves the zone; a detached member gets nothing.
    assert_eq!(
        run(&mut driver, 11, Command::Ready(web, false)),
        Outcome::Updated
    );
    assert_eq!(
        ask(&driver, a, client_address, "web.cvl", A, true),
        nxdomain
    );
    assert_eq!(detach(&mut driver, 12, client), Outcome::Detached);
    for name in ["web.cvl", "example.com"] {
        assert_eq!(
            ask(&driver, a, client_address, name, A, true),
            Answered::Dropped
        );
    }

    // Clean up the whole network twice over; each new generation answers
    // only its own members, and the old generation answers nobody.
    let mut index = 12;
    let mut old = a;
    let mut members = vec![worker, web];
    for (round, generation) in [(0, 2), (1, 3)] {
        for handle in members.drain(..) {
            index += 1;
            assert_eq!(detach(&mut driver, index, handle), Outcome::Detached);
        }
        index += 1;
        assert_eq!(
            run(&mut driver, index, Command::Remove(old)),
            Outcome::Removed
        );
        let next = Network {
            generation: n(generation),
            ..a
        };
        index += 1;
        assert!(matches!(
            run(&mut driver, index, Command::Ensure(next)),
            Outcome::Ensured(_)
        ));
        index += 1;
        let (client, client_address) = attach(
            &mut driver,
            index,
            member(next, 30 + round * 2, "client", Egress::Outbound),
        );
        index += 1;
        let (web, web_address) = attach(
            &mut driver,
            index,
            member(next, 31 + round * 2, "web", Egress::None),
        );
        index += 1;
        assert_eq!(
            run(&mut driver, index, Command::Ready(web, true)),
            Outcome::Updated
        );
        assert_eq!(
            ask(&driver, next, client_address, "web.cvl", A, true),
            reply(0, &[web_address])
        );
        assert_eq!(
            ask(&driver, next, client_address, "web.cnv", A, true),
            reply(0, &[web_address])
        );
        for name in ["worker.cvl", "billing.cvl", "missing.cvl"] {
            assert_eq!(
                ask(&driver, next, client_address, name, A, true),
                nxdomain,
                "{name}"
            );
        }
        assert_eq!(
            ask(&driver, next, client_address, "example.com", A, true),
            Answered::Forwarded(client)
        );
        assert_eq!(
            ask(&driver, old, client_address, "web.cvl", A, true),
            Answered::Dropped
        );
        // The other project kept answering throughout.
        assert_eq!(
            ask(&driver, b, b_web_address, "web.cvl", A, true),
            reply(0, &[b_web_address])
        );
        old = next;
        members = vec![client, web];
    }
}

/// The enrolled resolver's three outcomes, on the path
/// `poll_project_answers` composes, over UDP and over TCP. Records answer
/// with local replicas first, then only addresses on the same project's
/// remote slices. A name whose evidence is missing, expired or untrusted,
/// or whose records are no longer live and in scope, is SERVFAIL, including
/// a name current evidence does not list, such as another project's service.
/// Only a name the caller proves can never exist is NXDOMAIN, in both zones
/// and any case, and it takes no rotation turn. A source that is not a live
/// member of the network generation gets no reply whatever it asks. The
/// local resolver, `poll_dns`, still answers NXDOMAIN for any empty name.
#[test]
fn project_answers_keep_possible_names_unavailable_and_impossible_ones_absent() {
    use crate::resolver::{NAMES_PER_CLIENT, Rotation, resolve_tcp};
    use std::cell::RefCell;
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let other_project = network(2);
    let network = network(1);
    let subnet = Subnet {
        base: Ipv4Addr::new(10, 128, 0, 0),
        prefix: 26,
    };
    let other_subnet = Subnet {
        base: Ipv4Addr::new(10, 128, 16, 0),
        prefix: 26,
    };
    assert_eq!(
        run(&mut driver, 1, Command::EnsureRouted(network, subnet)),
        Outcome::Ensured(subnet)
    );
    assert_eq!(
        run(
            &mut driver,
            2,
            Command::EnsureRouted(other_project, other_subnet)
        ),
        Outcome::Ensured(other_subnet)
    );
    let member = |number, service: &str, replica: &str| AttachmentSpec {
        service: service.to_owned().try_into().unwrap(),
        replica: replica.to_owned().try_into().unwrap(),
        deadline: Some(now(8_000)),
        ..spec(network, number)
    };
    let client_address = Ipv4Addr::new(10, 128, 0, 2);
    let server_address = Ipv4Addr::new(10, 128, 0, 3);
    assert!(matches!(
        run(
            &mut driver,
            3,
            Command::AttachRouted(member(11, "svc-q", "svc-q-0"), client_address),
        ),
        Outcome::Attached(_, _)
    ));
    let Outcome::Attached(server, _) = run(
        &mut driver,
        4,
        Command::AttachRouted(member(12, "svc-a", "svc-a-0"), server_address),
    ) else {
        panic!("attach server");
    };
    assert_eq!(
        run(&mut driver, 5, Command::Ready(server, true)),
        Outcome::Updated
    );
    let remote = [
        Ipv4Addr::new(10, 128, 0, 66),
        Ipv4Addr::new(10, 128, 0, 130),
    ];
    let foreign = Ipv4Addr::new(10, 128, 16, 2);
    // What the enrolled host executor knows about each name.
    let service = |name: &str| EndpointName::try_from(name.to_owned()).unwrap();
    let published = |name: &ProjectName| match name.label.as_str() {
        // This project's label is `shop`. Another label is no project here.
        _ if name
            .project
            .as_ref()
            .is_some_and(|project| project.as_str() != "shop") =>
        {
            ProjectAnswer::Absent
        }
        // Readable names: the handle is attached as `svc-a`, never as `web`.
        "web" => ProjectAnswer::Alias(service("svc-a"), vec![server], vec![foreign, remote[0]]),
        "stolen" => ProjectAnswer::Alias(service("svc-b"), vec![server], vec![foreign]),
        "svc-a" => ProjectAnswer::Records(
            vec![server],
            vec![foreign, remote[0], server_address, remote[1]],
        ),
        "svc-a-0" => ProjectAnswer::Records(vec![server], Vec::new()),
        // Committed, but no listed attachment is live under this name.
        "svc-b" => ProjectAnswer::Records(vec![server], Vec::new()),
        // Current evidence that lists no row, as for a foreign ID.
        "svc-c" => ProjectAnswer::Records(Vec::new(), Vec::new()),
        "svc-outside" => ProjectAnswer::Records(Vec::new(), vec![foreign]),
        "svc-local" => ProjectAnswer::Records(Vec::new(), vec![server_address]),
        "svc-remote" => ProjectAnswer::Records(Vec::new(), vec![remote[0]]),
        "svc-lapsed" => ProjectAnswer::Unavailable,
        _ => ProjectAnswer::Absent,
    };
    let snapshot = driver.dns();
    let rotation = RefCell::new(Rotation::default());
    let lookup = |view: &DnsView, network, name: &ProjectName, now, local: bool| {
        if local {
            view.local_answer(network, name, now)
        } else {
            view.committed_answer(network, name, now, published(name))
        }
    };
    // The response code and A records, or `None` for no reply at all.
    let decode = |query: &[u8], reply: Vec<u8>| {
        assert_eq!(reply[12..query.len()], query[12..], "echoed question");
        let records: Vec<_> = reply[query.len()..]
            .as_chunks::<16>()
            .0
            .iter()
            .map(|record| Ipv4Addr::from(<[u8; 4]>::try_from(&record[12..]).unwrap()))
            .collect();
        assert_eq!(
            usize::from(u16::from_be_bytes([reply[6], reply[7]])),
            records.len()
        );
        (reply[3] & 15, records)
    };
    let ask = |source: Ipv4Addr, name: &str, tcp: bool, local: bool| {
        let query = dns_query(&name.split('.').collect::<Vec<_>>());
        let view = snapshot.view();
        let querier = view
            .endpoint(network, source, now(1))
            .map(|endpoint| endpoint.handle.attachment());
        let answer = |view: &DnsView, network, name: &ProjectName, now| {
            let querier = querier.expect("only a live member is looked up");
            let found = lookup(view, network, name, now, local);
            rotation
                .borrow_mut()
                .answer(querier, &name.label, &query, found)
        };
        if tcp {
            querier?;
            match resolve_tcp(&query, false, |name| answer(&view, network, name, now(1))) {
                DnsAction::Reply(reply) => Some(decode(&query, reply)),
                other => panic!("{name} over TCP: {other:?}"),
            }
        } else {
            match view.serve(network, source, &query, now(1), false, answer) {
                DnsServe::Reply(reply, _) => Some(decode(&query, reply)),
                DnsServe::Drop => None,
                DnsServe::Forward(_) => panic!("{name} was forwarded"),
            }
        }
    };
    let servfail = Some((2, Vec::new()));
    let nxdomain = Some((3, Vec::new()));
    for tcp in [false, true] {
        for zone in ["cvl", "cnv", "CVL", "Cnv"] {
            let name = |label: &str| format!("{label}.{zone}");
            assert_eq!(
                ask(client_address, &name("svc-a-0"), tcp, false),
                Some((0, vec![server_address])),
                "{zone}"
            );
            assert_eq!(
                ask(client_address, &name("svc-remote"), tcp, false),
                Some((0, vec![remote[0]])),
                "{zone}"
            );
            for label in [
                "svc-b",
                "SVC-B",
                "svc-c",
                "svc-outside",
                "svc-local",
                "svc-lapsed",
                "stolen",
            ] {
                assert_eq!(
                    ask(client_address, &name(label), tcp, false),
                    servfail,
                    "{label}.{zone} over TCP {tcp}"
                );
            }
            // A readable name answers with the service's own attachment and
            // its reachable remote replicas, with or without the project.
            for label in ["web", "web.shop", "WEB.Shop"] {
                assert_eq!(
                    ask(client_address, &name(label), tcp, false),
                    Some((0, vec![server_address, remote[0]])),
                    "{label}.{zone} over TCP {tcp}"
                );
            }
            // Impossible names, another project's label, and names that are
            // no endpoint name at all.
            for label in [
                "ghost",
                "canaveral-ingress",
                "svc-x-32",
                "1svc",
                "svc-",
                "web.other",
                "svc-a.other",
                "web.1shop",
                "web.shop.shop",
            ] {
                assert_eq!(
                    ask(client_address, &name(label), tcp, false),
                    nxdomain,
                    "{label}.{zone} over TCP {tcp}"
                );
            }
            // Locally the same empty names are NXDOMAIN, as before.
            assert_eq!(
                ask(client_address, &name("svc-a"), tcp, true),
                Some((0, vec![server_address]))
            );
            for label in ["svc-b", "svc-lapsed", "web", "svc-a.shop"] {
                assert_eq!(
                    ask(client_address, &name(label), tcp, true),
                    nxdomain,
                    "local {label}.{zone}"
                );
            }
        }
    }

    // Local replicas first, remote ones rotating. NXDOMAIN and SERVFAIL
    // take no turn, so a stream of impossible names cannot evict the turn
    // of a name that exists, over either transport.
    rotation.replace(Rotation::default());
    let mut rotated = remote.to_vec();
    for turn in 0..4 {
        let mut expected = vec![server_address];
        expected.extend(&rotated);
        assert_eq!(
            ask(client_address, "svc-a.cvl", turn % 2 == 1, false),
            Some((0, expected)),
            "turn {turn}"
        );
        rotated.rotate_left(1);
        for index in 0..=NAMES_PER_CLIENT {
            let impossible = format!("web-{index}.cvl");
            assert_eq!(
                ask(client_address, &impossible, index % 2 == 0, false),
                nxdomain
            );
            assert_eq!(
                ask(client_address, "svc-lapsed.cnv", index % 2 == 1, false),
                servfail
            );
        }
    }

    // Wrong sources get nothing, whatever the name and transport.
    let unassigned = Ipv4Addr::from(u32::from(subnet.base) + 9);
    assert!(![client_address, server_address].contains(&unassigned));
    for source in [unassigned, subnet.gateway(), remote[0]] {
        for name in ["svc-a.cvl", "svc-lapsed.cvl", "web.cvl", "web.shop.cnv"] {
            for tcp in [false, true] {
                assert_eq!(ask(source, name, tcp, false), None, "{source} {name}");
            }
        }
    }
    let other = Network {
        generation: n(2),
        ..network
    };
    for name in ["svc-a.cvl", "web.cvl"] {
        assert!(matches!(
            snapshot.view().serve(
                other,
                client_address,
                &dns_query(&name.split('.').collect::<Vec<_>>()),
                now(1),
                false,
                |_, _, _, _| unreachable!("another generation's member is never looked up"),
            ),
            DnsServe::Drop
        ));
    }
}

/// Switching a host between local and routed project networks is safe only
/// once it is drained: a journal holding networks of the other mode is
/// refused before recovery, naming them, in both directions.
#[test]
fn a_mode_change_is_refused_until_the_host_is_drained() {
    let reopen = |dir: &tempfile::TempDir, engine: &Fake| {
        ProjectNetworks::open(
            &dir.path().canonicalize().unwrap(),
            RANGE,
            &AuthorityFloors::empty(),
            engine.clone(),
        )
        .map(drop)
    };
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let local = network(1);
    run(&mut driver, 1, Command::Ensure(local));
    drop(driver);
    engine.0.lock().unwrap().routed = true;
    assert!(matches!(
        reopen(&dir, &engine),
        Err(Error::ModeChanged(networks)) if networks == [local]
    ));
    engine.0.lock().unwrap().routed = false;
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    assert_eq!(
        run(&mut driver, 2, Command::Remove(local)),
        Outcome::Removed
    );
    drop(driver);

    engine.0.lock().unwrap().routed = true;
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let routed = network(2);
    let slice = Subnet {
        base: Ipv4Addr::new(10, 128, 0, 64),
        prefix: 26,
    };
    assert_eq!(
        run(&mut driver, 3, Command::EnsureRouted(routed, slice)),
        Outcome::Ensured(slice)
    );
    drop(driver);
    engine.0.lock().unwrap().routed = false;
    assert!(matches!(
        reopen(&dir, &engine),
        Err(Error::ModeChanged(networks)) if networks == [routed]
    ));

    // An interrupted Ensure is only a pending operation, and its bridge may
    // already exist.
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let interrupted = network(3);
    engine.0.lock().unwrap().fail_project = Some(interrupted);
    assert_eq!(
        run(&mut driver, 1, Command::Ensure(interrupted)),
        Outcome::Refused(Refusal::Held)
    );
    assert!(!driver.state.projects.contains_key(&interrupted.project));
    drop(driver);
    engine.0.lock().unwrap().routed = true;
    assert!(matches!(
        reopen(&dir, &engine),
        Err(Error::ModeChanged(networks)) if networks == [interrupted]
    ));
}

fn generation(value: u128, generation: u64) -> Network {
    Network {
        generation: n(generation),
        ..network(value)
    }
}

fn slice(base: [u8; 4]) -> Subnet {
    Subnet {
        base: base.into(),
        prefix: 26,
    }
}

/// Both modes name a host network by its committed slice generation, and
/// control allocates a new slice, with a new generation, only after the host
/// cleans the old one. So a drained host can switch modes and take the same
/// project again in either direction, and the journal decides the cleanup.
#[test]
fn a_drained_host_switches_mode_and_takes_the_same_project_again() {
    let floors = AuthorityFloors::empty();
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &floors);
    let first = generation(1, 5);
    let Outcome::Ensured(local) = run(&mut driver, 1, Command::Ensure(first)) else {
        panic!("local ensure");
    };
    assert!(!local.routed());
    // Control retires slice 5; the journal maps it to the local network.
    let five = slice([10, 128, 0, 64]);
    assert!(
        driver
            .cleanup_slice(first, five, Some(Ipv4Addr::new(10, 128, 0, 70)), &floors)
            .unwrap()
    );
    assert!(
        engine.0.lock().unwrap().drained.is_empty(),
        "a routed address never backed a local network"
    );
    assert!(driver.cleanup_slice(first, five, None, &floors).unwrap());
    assert!(driver.state.projects[&first.project].removed);
    // The same generation can never come back.
    assert_eq!(
        run(&mut driver, 2, Command::Ensure(first)),
        Outcome::Refused(Refusal::Stale)
    );
    drop(driver);

    engine.0.lock().unwrap().routed = true;
    let mut driver = opened(&dir, &engine, &floors);
    let second = generation(1, 6);
    let six = slice([10, 128, 0, 128]);
    assert_eq!(
        run(&mut driver, 3, Command::EnsureRouted(second, six)),
        Outcome::Ensured(six)
    );
    // A slice that disagrees with the journal for the same generation is a
    // conflict, never cleaned.
    assert!(!driver.cleanup_slice(second, five, None, &floors).unwrap());
    assert!(driver.cleanup_slice(second, six, None, &floors).unwrap());
    drop(driver);

    engine.0.lock().unwrap().routed = false;
    let mut driver = opened(&dir, &engine, &floors);
    let third = generation(1, 7);
    assert!(
        matches!(run(&mut driver, 4, Command::Ensure(third)), Outcome::Ensured(subnet) if !subnet.routed())
    );
}

/// Local cleanup commits, the host crashes before control acknowledges the
/// release, and the operator switches to routed. The routed sweep finds the
/// removed local record of that generation and acknowledges it, though it
/// cannot observe the host namespace. A crash during the removal itself
/// leaves a pending local operation, which refuses the switch.
#[test]
fn a_local_removal_is_acknowledged_after_a_switch_to_routed() {
    let floors = AuthorityFloors::empty();
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &floors);
    let network = generation(1, 5);
    let retired = slice([10, 128, 0, 64]);
    assert!(matches!(
        run(&mut driver, 1, Command::Ensure(network)),
        Outcome::Ensured(_)
    ));

    engine.0.lock().unwrap().fail_project = Some(network);
    assert!(
        !driver
            .cleanup_slice(network, retired, None, &floors)
            .unwrap()
    );
    drop(driver);
    engine.0.lock().unwrap().routed = true;
    let reopen = || {
        ProjectNetworks::open(
            &dir.path().canonicalize().unwrap(),
            RANGE,
            &floors,
            engine.clone(),
        )
    };
    assert!(matches!(reopen(), Err(Error::ModeChanged(networks)) if networks == [network]));

    engine.0.lock().unwrap().routed = false;
    engine.0.lock().unwrap().fail_project = None;
    let mut driver = opened(&dir, &engine, &floors);
    run(&mut driver, 2, Command::Recover);
    assert!(
        driver
            .cleanup_slice(network, retired, None, &floors)
            .unwrap()
    );
    drop(driver);

    engine.0.lock().unwrap().routed = true;
    let mut driver = reopen().unwrap();
    assert!(
        driver
            .cleanup_slice(network, retired, None, &floors)
            .unwrap()
    );
    assert!(
        driver
            .cleanup_slice(
                network,
                retired,
                Some(Ipv4Addr::new(10, 128, 0, 70)),
                &floors
            )
            .unwrap()
    );
    // An older generation the journal has replaced is gone as well.
    let next = generation(1, 6);
    let six = slice([10, 128, 0, 128]);
    assert_eq!(
        run(&mut driver, 3, Command::EnsureRouted(next, six)),
        Outcome::Ensured(six)
    );
    assert!(
        driver
            .cleanup_slice(generation(1, 4), retired, None, &floors)
            .unwrap()
    );
}

#[test]
fn routed_attachments_are_reachable_without_a_ready_mark() {
    let dir = directory();
    let engine = Fake::default();
    engine.0.lock().unwrap().routed = true;
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    let slice = Subnet {
        base: Ipv4Addr::new(10, 128, 0, 0),
        prefix: 26,
    };
    run(&mut driver, 1, Command::EnsureRouted(a, slice));
    let mut attach_routed = |index: u64, number: u128, address: Ipv4Addr| {
        let mut spec = spec(a, number);
        spec.deadline = Some(now(8));
        let floors = AuthorityFloors::empty();
        let command = Command::AttachRouted(spec, address);
        let outcome = driver.execute(n(index), command, Some(&index), &floors);
        let Outcome::Attached(handle, _) = outcome.unwrap() else {
            panic!("attachment was not created")
        };
        handle
    };
    let address = Ipv4Addr::new(10, 128, 0, 3);
    let sibling_address = Ipv4Addr::new(10, 128, 0, 4);
    let handle = attach_routed(2, 11, address);
    let sibling = attach_routed(3, 12, sibling_address);

    let floors = AuthorityFloors::empty();
    let reachable = |driver: &mut ProjectNetworks<Fake>,
                     network: Network,
                     handle: AttachmentHandle,
                     floors: &AuthorityFloors| {
        driver
            .routed_attachment(network, handle, address, floors)
            .unwrap()
            .map(|endpoint| endpoint.state)
    };
    assert_eq!(
        reachable(&mut driver, a, handle, &floors),
        Some(EndpointState::Attached)
    );
    // Reachable is not ready: the resolver still has no member to name.
    let name = "web".to_owned().try_into().unwrap();
    assert!(driver.lookup(a, &name, now(2)).is_empty());

    let forged = AttachmentHandle {
        token: Uuid::new_v4(),
        ..handle
    };
    assert_eq!(reachable(&mut driver, a, forged, &floors), None);
    assert_eq!(reachable(&mut driver, a, sibling, &floors), None);
    assert_eq!(reachable(&mut driver, network(2), handle, &floors), None);
    let next_generation = Network {
        generation: n(2),
        ..a
    };
    assert_eq!(
        reachable(&mut driver, next_generation, handle, &floors),
        None
    );

    engine.0.lock().unwrap().tick = Some(8);
    assert_eq!(reachable(&mut driver, a, handle, &floors), None);
    engine.0.lock().unwrap().tick = None;

    let mut fenced = AuthorityFloors::empty();
    fenced.fenced_assignments.insert(handle.assignment);
    assert_eq!(reachable(&mut driver, a, handle, &fenced), None);
    assert!(reachable(&mut driver, a, handle, &floors).is_some());

    run(&mut driver, 4, Command::Fence(a, handle.assignment));
    assert_eq!(reachable(&mut driver, a, handle, &floors), None);
}

#[test]
fn local_bridge_attachments_are_not_routed_backends() {
    let dir = directory();
    let engine = Fake::default();
    let mut driver = opened(&dir, &engine, &AuthorityFloors::empty());
    let a = network(1);
    run(&mut driver, 1, Command::Ensure(a));
    let mut first = spec(a, 11);
    first.deadline = Some(now(8));
    let (handle, address) = attach(&mut driver, 2, first);
    assert_eq!(
        driver
            .routed_attachment(a, handle, address, &AuthorityFloors::empty())
            .unwrap(),
        None
    );
}
