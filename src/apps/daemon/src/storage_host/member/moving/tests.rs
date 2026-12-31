use super::*;
use crate::storage_host::{VolumeCall, VolumeDriver, VolumeEffect};
use canaveral_domain::{VolumeEngineFloor, VolumeEvent};
use canaveral_volume::{
    Confinement, ConsumerId, CopyId, Exposure, Floors, Identity, Limits, LocalVolumes,
    Request as EngineRequest, VolumeId, snapshot,
};
use std::fs::{File, OpenOptions};
use std::num::NonZeroU64;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::PathBuf;

const SIZE: u64 = 12 << 20;
const LIMITS: Limits = Limits {
    max_volumes: 4,
    max_receipts: 64,
    max_logical_bytes: SIZE,
};

/// Both nodes on this machine. The port is where the source last listened.
#[derive(Default)]
struct Loopback(Mutex<Option<std::net::SocketAddr>>);

const TARGET: [u8; 4] = [127, 0, 0, 1];
/// A node that is not part of the move.
const STRANGER: Uuid = Uuid::from_u128(8);

impl MoveNetwork for Loopback {
    fn listen(&self) -> io::Result<TcpListener> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        *lock(&self.0) = Some(listener.local_addr()?);
        Ok(listener)
    }

    fn connect(&self, _: NodeActor) -> io::Result<TcpStream> {
        let address = (*lock(&self.0)).ok_or(ErrorKind::ConnectionRefused)?;
        TcpStream::connect(address)
    }

    fn address(&self, peer: NodeActor) -> IpAddr {
        if peer.node_id == STRANGER {
            [192, 0, 2, 8].into()
        } else {
            TARGET.into()
        }
    }
}

struct Machine {
    _directory: tempfile::TempDir,
    root: PathBuf,
    driver: LocalVolumeDriver,
    moves: Moves,
    floor: VolumeEngineFloor,
}

impl Machine {
    fn new(network: &Arc<Loopback>, volume: u128) -> Self {
        #[cfg(target_os = "linux")]
        let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        #[cfg(not(target_os = "linux"))]
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut driver = LocalVolumeDriver::new(root.clone(), LIMITS);
        driver.open(&[]).unwrap();
        let mut floor = VolumeEngineFloor {
            volume_id: Uuid::from_u128(volume),
            copy_id: Uuid::from_u128(volume + 100),
            generation: 1,
            epoch: 1,
            deleted: false,
            attach_authorized: false,
            answered_epoch: None,
        };
        let provision = VolumeEffect::Provision { size_bytes: SIZE };
        assert!(matches!(
            driver.call(call(floor, 1, provision), floor).unwrap(),
            VolumeEvent::Provisioned { .. }
        ));
        floor.answered_epoch = Some(1);
        Self {
            _directory: directory,
            root,
            driver,
            moves: Moves::new(network.clone()),
            floor,
        }
    }

    fn disk(&self) -> File {
        let name = format!("volume-{}-{}-1", self.floor.volume_id, self.floor.copy_id);
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.root.join(name))
            .unwrap()
    }

    fn content(&self) -> Vec<u8> {
        let mut content = vec![0; SIZE as usize];
        self.disk().read_exact_at(&mut content, 0).unwrap();
        content
    }

    /// The half first stores what its disk still holds, then it listens.
    fn listens(&self) {
        let door = self.moves.door.as_ref().unwrap();
        for _ in 0..500 {
            if lock(&door.port)
                .as_ref()
                .is_some_and(|known| !known.is_empty())
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the source does not listen");
    }

    fn restart(&mut self, network: &Arc<Loopback>) {
        self.moves = Moves::new(network.clone());
    }
}

fn call(floor: VolumeEngineFloor, operation_id: u64, effect: VolumeEffect) -> VolumeCall {
    VolumeCall {
        operation_id,
        volume: floor.volume_id,
        copy: floor.copy_id,
        generation: floor.generation,
        epoch: floor.epoch,
        consumer: floor.copy_id,
        effect,
    }
}

/// What control has committed, and what it lists because of that.
struct Control {
    id: Uuid,
    peer: Uuid,
    pass: VolumeMovePass,
    listed: bool,
    access: Option<Fingerprint>,
    reports: Vec<(VolumeMoveSide, VolumeMoveReport)>,
}

impl Control {
    fn new(pass: VolumeMovePass) -> Self {
        Self {
            id: Uuid::from_u128(500),
            peer: Uuid::from_u128(9),
            pass,
            listed: true,
            access: None,
            reports: Vec::new(),
        }
    }

    async fn turn(&mut self, side: VolumeMoveSide, machine: &mut Machine) -> Result<(), ErrorCode> {
        let floor = machine.floor;
        let Machine { driver, moves, .. } = machine;
        moves
            .step(driver, async |request| match request {
                Request::Move { after: Some(_) } => Ok(Reply::Move {
                    next_after: None,
                    job: None,
                }),
                Request::Move { after: None } => {
                    let listed =
                        self.listed && (side == VolumeMoveSide::Target || self.access.is_some());
                    Ok(Reply::Move {
                        next_after: listed.then_some(self.id),
                        job: listed.then(|| {
                            Box::new(VolumeMoveJob {
                                id: self.id,
                                side,
                                pass: self.pass,
                                peer: NodeActor {
                                    node_id: self.peer,
                                    incarnation: 1,
                                },
                                floor,
                                engine_consumer: floor.copy_id,
                                access: self.access,
                            })
                        }),
                    })
                }
                Request::MoveReport { id, report, .. } => {
                    assert_eq!(id, self.id);
                    if let VolumeMoveReport::Access { digest } = report {
                        self.access = Some(digest);
                    }
                    self.reports.push((side, report));
                    Ok(Reply::Reported)
                }
                other => panic!("unexpected request {other:?}"),
            })
            .await
    }

    /// Turn both nodes until `done`, as their loops would.
    async fn until(
        &mut self,
        source: &mut Machine,
        target: &mut Machine,
        done: impl Fn(&Self) -> bool,
    ) {
        for _ in 0..600 {
            self.turn(VolumeMoveSide::Target, target).await.unwrap();
            self.turn(VolumeMoveSide::Source, source).await.unwrap();
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the move did not get there: {:?}", self.reports);
    }

    fn sent(&self) -> Option<Fingerprint> {
        self.reports.iter().find_map(|(_, report)| match report {
            VolumeMoveReport::Sent { proof } => Some(proof.digest),
            _ => None,
        })
    }

    fn received(&self) -> Option<Fingerprint> {
        self.reports.iter().find_map(|(_, report)| match report {
            VolumeMoveReport::Received { digest } => Some(*digest),
            _ => None,
        })
    }

    fn first_copied(&self) -> Option<u64> {
        self.reports.iter().find_map(|(_, report)| match report {
            VolumeMoveReport::FirstCopied { sent_bytes, .. } => Some(*sent_bytes),
            _ => None,
        })
    }
}

fn pair() -> (Arc<Loopback>, Machine, Machine) {
    let network = Arc::new(Loopback::default());
    let source = Machine::new(&network, 1);
    let target = Machine::new(&network, 2);
    source.disk().write_all_at(&[7; 5 << 20], 1 << 20).unwrap();
    content::formatting(&source.disk()).unwrap();
    content::formatted(&source.disk()).unwrap();
    (network, source, target)
}

#[tokio::test]
async fn a_volume_reaches_the_other_node_and_both_name_the_same_content() {
    let (_, mut source, mut target) = pair();
    let mut control = Control::new(VolumeMovePass::First);
    control
        .until(&mut source, &mut target, |control| {
            control.first_copied().is_some()
        })
        .await;
    assert!(control.first_copied() >= Some(5 << 20));
    assert!(matches!(
        control.reports[0],
        (VolumeMoveSide::Target, VolumeMoveReport::Access { .. })
    ));
    // A copy made while the service ran is no volume, and nothing says so.
    assert_eq!((control.sent(), control.received()), (None, None));
    assert_eq!(
        content::origin(&target.disk(), target.floor.copy_id).unwrap(),
        None
    );

    source.disk().write_all_at(b"last words", 9 << 20).unwrap();
    control.pass = VolumeMovePass::Final;
    control
        .until(&mut source, &mut target, |control| {
            control.sent().is_some() && control.received().is_some()
        })
        .await;
    assert_eq!(control.sent(), control.received());
    assert_eq!(source.content(), target.content());
    // The filesystem keeps the ID it was made with.
    assert_eq!(
        content::origin(&target.disk(), target.floor.copy_id).unwrap(),
        Some(source.floor.copy_id)
    );
}

/// The restored volume has the filesystem of the one the snapshot was taken
/// of. It keeps that ID through a move, and so do its later snapshots.
#[tokio::test]
async fn a_restored_volume_keeps_the_id_of_its_filesystem_when_it_moves() {
    let (_, mut source, mut target) = pair();
    let first = source.floor.copy_id;
    let content = source.content();
    let number = |value| NonZeroU64::new(value).unwrap();
    let request = |operation, floor: VolumeEngineFloor, epoch| EngineRequest {
        operation: number(operation),
        identity: Identity {
            volume: VolumeId::try_from(floor.volume_id).unwrap(),
            copy: CopyId::try_from(floor.copy_id).unwrap(),
            generation: number(floor.generation),
            epoch: number(epoch),
            consumer: ConsumerId::try_from(floor.copy_id).unwrap(),
        },
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    let none = &Floors::unplaced();
    let engine = LocalVolumes::open(&source.root, LIMITS, none).unwrap();
    // Only a volume that was used can have a snapshot.
    let exposure = Exposure::Descriptor(Confinement::OtherUser);
    let used = request(2, source.floor, 2);
    let mut holder = engine.attach(used, exposure, none).unwrap();
    engine
        .detach(
            request(3, source.floor, 2),
            holder.attachment.as_mut(),
            None,
            none,
        )
        .unwrap();
    let snapshots = snapshot::Snapshots::open(&source.root, LIMITS).unwrap();
    let id = snapshot::SnapshotId::try_from(Uuid::from_u128(700)).unwrap();
    let taken = engine.snapshot_source(used.identity, none).unwrap();
    let pause = Duration::from_secs(60);
    snapshots.create(id, &taken, 1, None, pause, &stop).unwrap();

    source.floor.volume_id = Uuid::from_u128(3);
    source.floor.copy_id = Uuid::from_u128(103);
    let restored = request(4, source.floor, 1);
    engine.provision(restored, SIZE, none).unwrap();
    let room = engine.restore_target(restored.identity, none).unwrap();
    snapshots.restore(id, &room, &stop).unwrap();
    drop(room);
    assert_eq!(source.content(), content);

    let mut control = Control::new(VolumeMovePass::Final);
    control
        .until(&mut source, &mut target, |control| {
            control.sent().is_some() && control.received().is_some()
        })
        .await;
    assert_eq!(target.content(), content);
    assert_eq!(
        content::filesystem(&target.disk(), target.floor.copy_id).unwrap(),
        content::Filesystem::Ready(first)
    );
    assert_eq!(
        snapshot::origin(&target.disk()).unwrap().map(Uuid::from),
        Some(first)
    );
}

#[tokio::test]
async fn either_node_can_restart_at_any_turn() {
    for restarted in [VolumeMoveSide::Source, VolumeMoveSide::Target] {
        let (network, mut source, mut target) = pair();
        let mut control = Control::new(VolumeMovePass::Final);
        for turns in 0..6 {
            for _ in 0..turns {
                control
                    .turn(VolumeMoveSide::Target, &mut target)
                    .await
                    .unwrap();
                control
                    .turn(VolumeMoveSide::Source, &mut source)
                    .await
                    .unwrap();
            }
            match restarted {
                VolumeMoveSide::Source => source.restart(&network),
                VolumeMoveSide::Target => target.restart(&network),
            }
        }
        control.reports.clear();
        // A finished half answers again after a while. Do not wait for that.
        source.restart(&network);
        target.restart(&network);
        control
            .until(&mut source, &mut target, |control| {
                control.sent().is_some() && control.received().is_some()
            })
            .await;
        assert_eq!(control.sent(), control.received());
        assert_eq!(source.content(), target.content());
        assert!(
            !control
                .reports
                .iter()
                .any(|(_, report)| matches!(report, VolumeMoveReport::Failed { .. }))
        );
    }
}

#[tokio::test]
async fn a_caller_without_the_secret_learns_nothing() {
    let (network, mut source, _) = pair();
    let mut control = Control::new(VolumeMovePass::Final);
    control.access = Some(fingerprint(&[1; 32]));
    control
        .turn(VolumeMoveSide::Source, &mut source)
        .await
        .unwrap();
    source.listens();
    let read = |secret: [u8; 32]| {
        let mut stream = network
            .connect(NodeActor {
                node_id: Uuid::nil(),
                incarnation: 1,
            })
            .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(&secret).unwrap();
        let mut header = [0; 8];
        stream.read_exact(&mut header).map(|()| header)
    };
    assert!(read([2; 32]).is_err());
    assert_eq!(&read([1; 32]).unwrap(), b"CNVCOPY1");
    // The port closes with the last half that needs it.
    control.listed = false;
    control
        .turn(VolumeMoveSide::Source, &mut source)
        .await
        .unwrap();
    assert!(source.moves.halves.is_empty() && source.moves.door.is_none());
}

/// The secret alone is not enough: the caller must be the move's target.
#[tokio::test]
async fn only_the_address_of_the_target_is_heard() {
    let (network, mut source, _) = pair();
    let mut control = Control::new(VolumeMovePass::Final);
    control.access = Some(fingerprint(&[1; 32]));
    control.peer = STRANGER;
    control
        .turn(VolumeMoveSide::Source, &mut source)
        .await
        .unwrap();
    source.listens();
    let peer = NodeActor {
        node_id: Uuid::nil(),
        incarnation: 1,
    };
    let mut stream = network.connect(peer).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    // The port may close before the secret is written.
    let _ = stream.write_all(&[1; 32]);
    let mut header = [0; 8];
    assert!(stream.read_exact(&mut header).is_err());
}

#[test]
fn a_slow_caller_holds_the_port_only_for_a_moment() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut slow = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (stream, address) = listener.accept().unwrap();
    let port = Port::new(Mutex::new(Some(BTreeMap::new())));
    let access = fingerprint(&[1; 32]);
    let expected = Caller::expect(port.clone(), address.ip(), access).unwrap();
    let dribble = std::thread::spawn(move || {
        for _ in 0..32 {
            if slow.write_all(&[1]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let run = AtomicBool::new(false);
    let within = Duration::from_millis(500);
    let started = Instant::now();
    let error = greet(&port, address.ip(), stream, &run, within).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(expected.stream.try_recv().is_err());
    dribble.join().unwrap();

    // A port that closes does not wait for its caller at all.
    let _silent = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (stream, address) = listener.accept().unwrap();
    run.store(true, Ordering::Relaxed);
    let started = Instant::now();
    let long = Duration::from_secs(60);
    assert!(greet(&port, address.ip(), stream, &run, long).is_err());
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// A port that failed ends the half that waits for a call, and a later turn
/// opens another one. Without that the half would wait for good.
#[tokio::test]
async fn a_source_does_not_wait_on_a_port_that_closed() {
    let (network, mut source, mut target) = pair();
    let mut control = Control::new(VolumeMovePass::Final);
    control.access = Some(fingerprint(&[1; 32]));
    control
        .turn(VolumeMoveSide::Source, &mut source)
        .await
        .unwrap();
    source.listens();
    let first = *lock(&network.0);
    let door = source.moves.door.as_ref().unwrap();
    let run = AtomicBool::new(false);
    receive(|| Err(ErrorKind::OutOfMemory.into()), &door.port, &run);
    assert!(door.is_closed());
    control
        .until(&mut source, &mut target, |control| {
            control.sent().is_some() && control.received().is_some()
        })
        .await;
    assert_ne!(*lock(&network.0), first);
}

/// A half that holds its copy until `done` is dropped, as one does that is
/// still storing data.
fn stuck(side: VolumeMoveSide, copy: Option<CopyTarget>) -> (SyncSender<()>, Half) {
    let (done, busy) = sync_channel::<()>(1);
    let work = std::thread::spawn(move || {
        let _ = busy.recv();
        drop(copy);
        Ended::Again
    });
    let half = Half {
        id: Uuid::from_u128(1),
        side,
        pass: VolumeMovePass::Final,
        access: None,
        stop: Arc::default(),
        work: Some(work),
        ended: None,
        accepted: None,
    };
    (done, half)
}

fn soon(mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("it did not happen");
}

/// Only its own volume waits for a half that cannot stop at once.
#[tokio::test]
async fn a_half_that_cannot_stop_yet_holds_up_only_its_own_volume() {
    let (_, mut source, _) = pair();
    let volume = source.floor.volume_id;
    let (done, half) = stuck(VolumeMoveSide::Source, None);
    source.moves.halves.insert(volume, half);
    // Services may come and go while a source is read.
    assert!(source.moves.unlocked(volume));
    assert_eq!(source.moves.halves.len(), 1);
    let mut control = Control::new(VolumeMovePass::Final);
    control.access = Some(fingerprint(&[1; 32]));
    // Control wants another half on that volume. The turn does not wait.
    control
        .turn(VolumeMoveSide::Source, &mut source)
        .await
        .unwrap();
    assert!(source.moves.halves.is_empty());
    assert!(source.moves.release(Uuid::from_u128(77)));
    assert!(!source.moves.release(volume));
    drop(done);
    soon(|| source.moves.release(volume));
}

/// The engine keeps a refused attach for good, so the volume's service would
/// never start. It is only asked once the copy is no longer locked.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_moved_volume_gets_its_writer_only_after_the_last_half_ended() {
    use crate::storage_host::member::{MemberDisk, WriterJob};
    use canaveral_volume::Outcome;
    let (_, _, mut target) = pair();
    let floor = target.floor;
    let copy = target
        .driver
        .fill_copy(floor, floor.copy_id, Pass::Final)
        .unwrap();
    let (done, half) = stuck(VolumeMoveSide::Target, Some(copy));
    target.moves.halves.insert(floor.volume_id, half);
    let none = &Floors::unplaced();
    let engine = LocalVolumes::open(&target.root, LIMITS, none).unwrap();
    let number = |value| NonZeroU64::new(value).unwrap();
    let attach = EngineRequest {
        operation: number(2),
        identity: Identity {
            volume: VolumeId::try_from(floor.volume_id).unwrap(),
            copy: CopyId::try_from(floor.copy_id).unwrap(),
            generation: number(1),
            epoch: number(2),
            consumer: ConsumerId::try_from(floor.copy_id).unwrap(),
        },
    };
    let mut disk = MemberDisk::new(target.root.clone()).with_moves(Some(target.moves));
    disk.driver = target.driver;
    disk.recovery = None;
    let project = canaveral_domain::ProjectScope {
        organisation_id: Uuid::from_u128(20),
        project_id: Uuid::from_u128(21),
    };
    let job = WriterJob {
        object: canaveral_domain::volume_object(project, floor.volume_id),
        copy: canaveral_domain::VolumeCopy {
            id: floor.copy_id,
            node: NodeActor {
                node_id: Uuid::from_u128(9),
                incarnation: 1,
            },
            reserved_bytes: SIZE,
            engine_id: None,
            engine_generation: 1,
            engine_consumer: floor.copy_id,
            provision_started: true,
            provisioned: true,
            ownership_uncertain: false,
            refusal: None,
            stale: false,
            answered_epoch: Some(1),
            observed_bytes: None,
            observed_sequence: 0,
            epoch: 2,
            attachment: None,
            dispatch: None,
            no_room: false,
        },
        floor,
    };
    let mut answer = async || {
        let mut answer = None;
        disk.writer_after = None;
        let apply = |_: &_, _: &_| {
            let sealed = Exposure::Descriptor(Confinement::OtherUser);
            answer = Some(engine.attach(attach, sealed, none).unwrap());
            Err(ErrorCode::VolumeNotReady)
        };
        let exchange = async |_| {
            Ok(Reply::Writer {
                next_after: Some(floor.volume_id),
                job: Some(Box::new(job)),
            })
        };
        let _ = disk.writer_turn(apply, exchange).await;
        answer.map(|reply| reply.outcome)
    };
    for _ in 0..3 {
        assert!(answer().await.is_none());
    }
    drop(done);
    for _ in 0..500 {
        if let Some(outcome) = answer().await {
            assert!(matches!(outcome, Outcome::Attached(_)), "{outcome:?}");
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the volume never got its writer");
}

#[tokio::test]
async fn the_engine_gets_a_copy_back_from_a_half_that_waits() {
    let (_, mut source, mut target) = pair();
    let mut control = Control::new(VolumeMovePass::First);
    // Nothing listens yet, so give the target a source that never answers.
    control.access = Some(fingerprint(&[1; 32]));
    control
        .turn(VolumeMoveSide::Source, &mut source)
        .await
        .unwrap();
    for _ in 0..2 {
        control
            .turn(VolumeMoveSide::Target, &mut target)
            .await
            .unwrap();
    }
    soon(|| target.moves.release(target.floor.volume_id));
    let event = target
        .driver
        .call(call(target.floor, 2, VolumeEffect::Delete), target.floor)
        .unwrap();
    assert_eq!(event, VolumeEvent::Deleted);
}

#[tokio::test]
async fn an_unfinished_filesystem_is_not_copied() {
    let (_, mut source, mut target) = pair();
    let disk = source.disk();
    rustix::fs::fremovexattr(&disk, "user.canaveral.service-filesystem").unwrap();
    content::formatting(&disk).unwrap();
    let mut control = Control::new(VolumeMovePass::Final);
    let failed = (
        VolumeMoveSide::Source,
        VolumeMoveReport::Failed {
            failure: VolumeMoveFailure::SourceFailed,
        },
    );
    control
        .until(&mut source, &mut target, |control| {
            control.reports.contains(&failed)
        })
        .await;
    assert_eq!((control.sent(), control.received()), (None, None));
}

#[test]
fn only_a_nodes_own_disk_counts_against_the_move() {
    use VolumeMoveSide::*;
    let failure = |side, fault| match ended(side, fault) {
        Ended::Report(VolumeMoveReport::Failed { failure }) => Some(failure),
        Ended::Report(report) => panic!("unexpected {report:?}"),
        Ended::Again => None,
    };
    let os = |code| MoveFault::from(io::Error::from_raw_os_error(code));
    let kind = |kind: ErrorKind| MoveFault::from(io::Error::from(kind));
    for lost in [
        ErrorKind::ConnectionReset,
        ErrorKind::BrokenPipe,
        ErrorKind::UnexpectedEof,
        ErrorKind::WouldBlock,
        ErrorKind::TimedOut,
        // The source has not heard of this pass yet.
        ErrorKind::Unsupported,
    ] {
        assert_eq!(failure(Source, kind(lost)), None);
        assert_eq!(failure(Target, kind(lost)), None);
    }
    for passing in [Refusal::Busy, Refusal::NotDetached, Refusal::Stale] {
        assert_eq!(failure(Source, MoveFault::Refused(passing)), None);
    }
    assert_eq!(
        failure(Target, os(libc::ENOSPC)),
        Some(VolumeMoveFailure::TargetFull)
    );
    assert_eq!(
        failure(Target, os(libc::EIO)),
        Some(VolumeMoveFailure::TargetFailed)
    );
    assert_eq!(
        failure(Source, os(libc::EIO)),
        Some(VolumeMoveFailure::SourceFailed)
    );
    assert_eq!(
        failure(Target, kind(ErrorKind::InvalidData)),
        Some(VolumeMoveFailure::ChecksumMismatch)
    );
    assert_eq!(
        failure(Source, MoveFault::Refused(Refusal::Missing)),
        Some(VolumeMoveFailure::SourceFailed)
    );
}
