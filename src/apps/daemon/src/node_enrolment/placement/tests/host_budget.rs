//! Everything a host sends to control under its placement limit, together:
//! the placement loop, the volume worker, the fence floor of each running
//! container and the requests of each start. The loop and the pace of the
//! volume worker are the real ones; control and the containers are played.
use super::*;
use canaverald::member_volumes::{EXTRA_PAUSE, Haste};
use std::sync::{Arc, Mutex};
use tokio::time::Instant;

/// `MemberWindow` for placement requests on control.
const LIMIT: usize = 32;
/// What control needs between a report and its next step.
const CONTROL_STEP: Duration = Duration::from_millis(300);
const REST: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq)]
enum Step {
    /// Control offers the permit to the host.
    Offered,
    Release,
    Place(Instant),
    Grant,
    Attach,
}

struct Slot {
    dispatch: RemoteDispatch,
    /// Its volume has to be released and attached again for each run.
    volume: bool,
    step: Step,
}

struct World {
    slots: Vec<Slot>,
    permits: u64,
    /// What the executor says of each permit.
    observed: BTreeMap<u64, RemoteResult>,
    ended: usize,
    sent: Vec<Instant>,
}

impl World {
    fn new(containers: u16, volumes: u16) -> Self {
        let slots: Vec<_> = (0..containers)
            .map(|replica| {
                let mut next = dispatch();
                next.work.replica = replica;
                next.work.permit.id = 8 + u64::from(replica);
                next.assignment_id = permanent_assignment(next.work.object, replica);
                next.progress = Some(RemoteProgress {
                    work: next.work,
                    sequence: 2,
                    result: RemoteResult::Started,
                });
                Slot {
                    dispatch: next,
                    volume: replica < volumes,
                    step: Step::Offered,
                }
            })
            .collect();
        Self {
            observed: slots
                .iter()
                .map(|slot| (slot.dispatch.work.permit.id, RemoteResult::Started))
                .collect(),
            permits: 100,
            slots,
            ended: 0,
            sent: Vec::new(),
        }
    }

    fn send(&mut self) {
        self.sent.push(Instant::now());
    }

    fn running(&self) -> usize {
        let started = |result: &&RemoteResult| **result == RemoteResult::Started;
        self.observed.values().filter(started).count()
    }

    fn end(&mut self, count: usize) {
        for slot in &mut self.slots[..count] {
            let exited = RemoteResult::Exited {
                container: 0,
                exit_status: 137,
            };
            self.observed.insert(slot.dispatch.work.permit.id, exited);
        }
        self.ended += count;
    }

    fn place(&mut self) {
        for slot in &mut self.slots {
            if matches!(slot.step, Step::Place(at) if at <= Instant::now()) {
                self.permits += 1;
                slot.dispatch.work.permit.id = self.permits;
                slot.dispatch.progress = None;
                slot.step = if slot.volume {
                    Step::Grant
                } else {
                    Step::Offered
                };
            }
        }
    }

    fn answer(&mut self, subject: SubjectId, request: Request) -> Reply {
        self.send();
        self.place();
        match request {
            Request::Poll { nonce, after } => {
                let from = after.map_or(0, |cursor| cursor.as_u128() as usize + 1);
                let offered = |slot: &Slot| slot.step == Step::Offered;
                let next = (from..self.slots.len()).find(|at| offered(&self.slots[*at]));
                let more = next.filter(|at| self.slots[at + 1..].iter().any(offered));
                Reply::Dispatch {
                    nonce,
                    controller: control(),
                    recipient: subject,
                    epoch: EPOCH,
                    revision: 10,
                    dispatch: next.map(|at| Box::new(self.slots[at].dispatch.clone())),
                    next_after: more.map(|at| Uuid::from_u128(at as u128)),
                }
            }
            Request::Report { nonce, progress } => {
                let slot = self
                    .slots
                    .iter_mut()
                    .find(|slot| slot.dispatch.work == progress.work)
                    .unwrap();
                slot.dispatch.progress = Some(progress);
                if matches!(progress.result, RemoteResult::Exited { .. }) {
                    slot.step = if slot.volume {
                        Step::Release
                    } else {
                        Step::Place(Instant::now() + CONTROL_STEP)
                    };
                }
                Reply::Reported {
                    nonce,
                    recipient: subject,
                    progress,
                }
            }
            _ => panic!("the placement loop sent an executor request"),
        }
    }

    /// One look of the volume worker, with its receipt.
    fn look(&mut self) -> (bool, bool) {
        self.send();
        self.place();
        let step = self
            .slots
            .iter_mut()
            .map(|slot| &mut slot.step)
            .find(|step| matches!(step, Step::Release | Step::Grant | Step::Attach));
        let Some(step) = step else {
            return (false, false);
        };
        let receipt = *step != Step::Grant;
        *step = match *step {
            Step::Release => Step::Place(Instant::now() + CONTROL_STEP),
            Step::Grant => Step::Attach,
            _ => Step::Offered,
        };
        if receipt {
            self.send();
        }
        (true, receipt)
    }
}

struct Containers(Arc<Mutex<World>>);

impl Containers {
    /// The requests of one container from its start on.
    fn run(world: Arc<Mutex<World>>, permit: Option<u64>, delay: Duration) {
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(permit) = permit {
                {
                    let mut world = world.lock().unwrap();
                    world.send();
                    world.send();
                    world.observed.insert(permit, RemoteResult::Accepted)
                };
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mut world = world.lock().unwrap();
                world.send();
                world.observed.insert(permit, RemoteResult::Started);
            }
            loop {
                tokio::time::sleep(Duration::from_secs(4)).await;
                world.lock().unwrap().send();
            }
        });
    }
}

impl Executor for Containers {
    fn acknowledge_terminal(&self, _: RemoteProgress) -> Result<(), Failure> {
        Ok(())
    }

    fn start<'a>(
        &'a self,
        dispatch: &'a RemoteDispatch,
    ) -> std::pin::Pin<Box<dyn Future<Output = RemoteResult> + Send + 'a>> {
        let permit = dispatch.work.permit.id;
        self.0
            .lock()
            .unwrap()
            .observed
            .insert(permit, RemoteResult::Unknown);
        Self::run(Arc::clone(&self.0), Some(permit), Duration::ZERO);
        Box::pin(ready(RemoteResult::Unknown))
    }

    fn observe<'a>(
        &'a self,
        dispatch: &'a RemoteDispatch,
    ) -> std::pin::Pin<Box<dyn Future<Output = RemoteResult> + Send + 'a>> {
        let observed = self.0.lock().unwrap().observed[&dispatch.work.permit.id];
        Box::pin(ready(observed))
    }
}

/// `MemberDisk::worker_step` and the loop around it.
async fn volumes(world: Arc<Mutex<World>>, hurried: bool) {
    let mut haste = Haste::default();
    let mut next = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = || Instant::now().into_std();
        let due = Instant::now() >= next;
        let (running, ended) = {
            let mut world = world.lock().unwrap();
            if !due && world.ended == 0 {
                continue;
            }
            (world.running(), std::mem::take(&mut world.ended))
        };
        let early = hurried && haste.containers(running, ended, now());
        if !early && !due {
            continue;
        }
        next = Instant::now() + Duration::from_secs(1);
        haste.begin(now());
        if haste.disk_turn(now()) {
            world.lock().unwrap().send();
            // The look for snapshot work.
            if !haste.active(now()) {
                world.lock().unwrap().send();
            }
            if !haste.spend(now()) {
                continue;
            }
        }
        loop {
            let (found, receipt) = world.lock().unwrap().look();
            if receipt {
                haste.spend(now());
                if hurried {
                    haste.arm(now());
                }
            }
            if !found && haste.active(now()) {
                tokio::time::sleep(EXTRA_PAUSE).await;
            }
            if !haste.spend(now()) {
                break;
            }
        }
    }
}

/// The most requests in five seconds, and how long until all containers run
/// again after `ended` of them ended.
async fn replace(
    (containers, ended, mounted): (u16, usize, u16),
    hurried: bool,
    offset: Duration,
) -> (usize, f32) {
    let directory = tempfile::tempdir().unwrap();
    let subject = subject();
    let world = Arc::new(Mutex::new(World::new(containers, mounted)));
    let executor = Containers(Arc::clone(&world));
    let mut member = Member::open(directory.path(), subject).unwrap();
    let (probe, mut probes) = mesh::probe_channel();
    tokio::spawn(async move {
        while let Some((_, reply)) = probes.recv().await {
            let _ = reply.send(Some(mesh::placement_test_grant(15_000)));
        }
    });
    for container in ended as u32..u32::from(containers) {
        Containers::run(
            Arc::clone(&world),
            None,
            Duration::from_millis(700) * container,
        );
    }
    let worker = tokio::spawn(volumes(Arc::clone(&world), hurried));
    let mut exchange =
        |request, _: mesh::Probe| ready(Ok(world.lock().unwrap().answer(subject, request)));
    let start = Instant::now();
    let mut end = Some(start + REST + offset);
    let mut all_run = None;
    while start.elapsed() < REST + Duration::from_secs(60) {
        if !hurried {
            member.allowance = 0;
            member.replacing = 0;
        }
        let passed = member.pass(&probe, Some(&executor), &mut exchange).await;
        let mut pause = member.next_pause(passed.is_ok());
        if !hurried && pause == REPLACING_PAUSE {
            pause = SCAN_PAUSE;
        }
        let wake = Instant::now() + pause;
        if let Some(at) = end.filter(|at| *at < wake) {
            tokio::time::sleep_until(at).await;
            world.lock().unwrap().end(ended);
            end = None;
        }
        while Instant::now() < wake {
            let step = Duration::from_millis(50).min(wake - Instant::now());
            tokio::time::sleep(step).await;
            let world = world.lock().unwrap();
            if end.is_none() && all_run.is_none() && world.permits == 100 + ended as u64 {
                all_run = (world.running() == usize::from(containers))
                    .then(|| (start.elapsed() - REST - offset).as_secs_f32());
            }
        }
    }
    worker.abort();
    let sent = &world.lock().unwrap().sent;
    let peak = (0..sent.len())
        .map(|first| {
            let within = |at: &&Instant| **at - sent[first] < MIN_HEARTBEAT;
            sent[first..].iter().take_while(within).count()
        })
        .max()
        .unwrap();
    (peak, all_run.expect("every container runs again"))
}

#[tokio::test(start_paused = true)]
async fn all_senders_of_a_busy_host_stay_within_its_limit_while_containers_are_replaced() {
    let mut worse = Vec::new();
    // Containers, how many of them end, and how many have a volume.
    for case in [
        (1, 1, 1),
        (2, 2, 1),
        (2, 2, 2),
        (3, 3, 3),
        (4, 1, 4),
        (4, 4, 1),
        (4, 4, 4),
        (8, 8, 8),
    ] {
        let mut most = [0, 0];
        let mut longest = [0.0_f32, 0.0];
        for offset in 0..12 {
            for hurried in [false, true] {
                let offset = Duration::from_millis(330) * offset;
                let (peak, took) = replace(case, hurried, offset).await;
                let side = usize::from(hurried);
                most[side] = most[side].max(peak);
                longest[side] = longest[side].max(took);
            }
        }
        println!(
            "{case:?} containers, ended, with a volume: requests {most:?}, seconds {longest:?}"
        );
        // A host that was over the limit before does not get further over it.
        // The end is looked for every 50 milliseconds.
        if most[1] > LIMIT.max(most[0]) || longest[1] > longest[0] + 0.1 {
            worse.push(case);
        }
    }
    assert!(worse.is_empty(), "worse than before: {worse:?}");
}
