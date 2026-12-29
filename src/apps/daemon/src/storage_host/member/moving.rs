//! This node's halves of volume moves.
//!
//! Control lists the halves that may run now. The target connects to the
//! source over the cluster network and shows a secret whose digest control
//! passed on, so a source answers only the target of that move. A half that
//! ends without a result runs again while control still lists it.
//!
//! Nothing here decides which copy is the volume. A half only reads a copy,
//! or fills one that never had a writer while it holds that copy's lock.
use super::super::local::{content, LocalVolumeDriver, MoveFault};
use super::{Reply, Request};
use canaveral_domain::{
    ErrorCode, Fingerprint, NodeActor, VolumeMoveFailure, VolumeMoveJob, VolumeMovePass,
    VolumeMoveProof, VolumeMoveReport, VolumeMoveSide,
};
use canaveral_volume::{Copied, CopySource, CopyTarget, Error, Pass, Refusal};
use ring::digest::{digest, SHA256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// More halves than one node could usefully run at once.
const MAX_JOBS: usize = 64;
/// A peer that is silent for this long is gone. The other half may first
/// flush what its disk still holds.
const SILENCE: Duration = Duration::from_secs(120);
/// A caller that does not show its whole secret by then is not a target.
const GREETING: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
/// How long a target waits before it repeats a half that control accepted
/// but still lists: the source's word may still be under way.
const REPEAT: Duration = Duration::from_secs(30);

/// How the two nodes reach each other: a private, encrypted network that
/// also proves which node an address belongs to.
pub trait MoveNetwork: Send + Sync {
    fn listen(&self) -> io::Result<TcpListener>;
    fn connect(&self, peer: NodeActor) -> io::Result<TcpStream>;
    /// Where `peer` calls from. Nobody else can use that address.
    fn address(&self, peer: NodeActor) -> IpAddr;
}

/// The halves this node runs now, by the volume they open.
pub struct Moves {
    network: Arc<dyn MoveNetwork>,
    halves: BTreeMap<Uuid, Half>,
    /// Halves nobody wants any more, each with its volume. One that flushes a
    /// disk cannot stop at once, and only its own volume has to wait for it.
    ending: Vec<(Uuid, Half)>,
    /// The secret of each move this node is the target of. A restart makes
    /// a new one.
    secrets: BTreeMap<Uuid, [u8; 32]>,
    door: Option<Door>,
}

struct Half {
    id: Uuid,
    side: VolumeMoveSide,
    pass: VolumeMovePass,
    access: Option<Fingerprint>,
    stop: Arc<Stop>,
    work: Option<JoinHandle<Ended>>,
    ended: Option<VolumeMoveReport>,
    accepted: Option<Instant>,
}

enum Ended {
    Report(VolumeMoveReport),
    /// Nothing is known to be wrong. Run it again.
    Again,
}

/// Ends a half that waits for its peer or its disk.
#[derive(Default)]
struct Stop {
    now: AtomicBool,
    stream: Mutex<Option<TcpStream>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Stop {
    fn set(&self) {
        self.now.store(true, Ordering::Relaxed);
        self.close();
    }

    fn close(&self) {
        if let Some(stream) = &*lock(&self.stream) {
            // An error means that the stream has ended already.
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn is_set(&self) -> bool {
        self.now.load(Ordering::Relaxed)
    }

    /// Hold a stream so that `set` ends it, also if that came first.
    fn hold(&self, stream: &TcpStream) -> io::Result<()> {
        *lock(&self.stream) = Some(stream.try_clone()?);
        if self.is_set() {
            self.close();
        }
        Ok(())
    }
}

impl Half {
    fn runs(&self) -> bool {
        self.work.as_ref().is_some_and(|work| !work.is_finished())
    }
}

impl Drop for Half {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(work) = self.work.take() {
            let _ = work.join();
        }
    }
}

impl Moves {
    pub fn new(network: Arc<dyn MoveNetwork>) -> Self {
        Self {
            network,
            halves: BTreeMap::new(),
            ending: Vec::new(),
            secrets: BTreeMap::new(),
            door: None,
        }
    }

    /// End what runs on a volume before the engine handles that volume. A
    /// half that cannot stop at once makes this false until it has ended.
    pub(super) fn release(&mut self, volume: Uuid) -> bool {
        self.end(volume);
        !self.ends(|ending, _| ending == volume)
    }

    /// The same for a volume that gets or loses its writer. Only a target
    /// locks its copy. A source reads on while services come and go.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn unlocked(&mut self, volume: Uuid) -> bool {
        let target = |half: &Half| half.side == VolumeMoveSide::Target;
        if self.halves.get(&volume).is_some_and(target) {
            self.end(volume);
        }
        !self.ends(|ending, half| ending == volume && target(half))
    }

    /// Forget the halves that have ended, and look for one that has not.
    fn ends(&mut self, wanted: impl Fn(Uuid, &Half) -> bool) -> bool {
        self.ending.retain(|(_, half)| half.runs());
        self.ending
            .iter()
            .any(|(volume, half)| wanted(*volume, half))
    }

    /// End what runs on a volume without waiting for it.
    fn end(&mut self, volume: Uuid) {
        if let Some(half) = self.halves.remove(&volume) {
            half.stop.set();
            if half.runs() {
                self.ending.push((volume, half));
            }
        }
    }

    /// End everything before the engine checks every volume.
    pub(super) fn release_all(&mut self) {
        self.halves.clear();
        self.ending.clear();
        self.door = None;
    }

    /// Bring this node's halves in line with what control lists now.
    pub(super) async fn step(
        &mut self,
        driver: &LocalVolumeDriver,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let mut listed = BTreeSet::new();
        let mut moves = BTreeSet::new();
        let mut after = None;
        for _ in 0..MAX_JOBS {
            let Reply::Move { next_after, job } = exchange(Request::Move { after }).await? else {
                return Err(ErrorCode::VolumeNotReady);
            };
            if next_after.is_some() && next_after <= after || next_after.is_none() && job.is_some()
            {
                return Err(ErrorCode::VolumeNotReady);
            }
            if let Some(job) = job {
                listed.insert(job.floor.volume_id);
                moves.insert(job.id);
                if let Some(report) = self.visit(driver, &job) {
                    let request = Request::MoveReport {
                        after,
                        id: job.id,
                        report,
                    };
                    match exchange(request).await {
                        Ok(Reply::Reported) => self.accepted(&job, report),
                        Ok(_) => return Err(ErrorCode::VolumeNotReady),
                        // The move went on without this half. The next list
                        // says what is wanted now.
                        Err(ErrorCode::VolumeReportStale | ErrorCode::NotFound) => {
                            self.end(job.floor.volume_id);
                        }
                        Err(code) => return Err(code),
                    }
                }
            }
            after = next_after;
            if after.is_none() {
                // Only a complete list says that a half is no longer wanted.
                let unwanted = |volume: &&Uuid| !listed.contains(*volume);
                for volume in Vec::from_iter(self.halves.keys().filter(unwanted).copied()) {
                    self.end(volume);
                }
                self.secrets.retain(|id, _| moves.contains(id));
                if !self
                    .halves
                    .values()
                    .any(|half| half.side == VolumeMoveSide::Source)
                {
                    self.door = None;
                }
                break;
            }
        }
        Ok(())
    }

    fn accepted(&mut self, job: &VolumeMoveJob, report: VolumeMoveReport) {
        if matches!(report, VolumeMoveReport::Access { .. }) {
            return;
        }
        match self.halves.get_mut(&job.floor.volume_id) {
            Some(half) if half.side == VolumeMoveSide::Target => {
                half.accepted = Some(Instant::now());
            }
            // The target may still need this half again.
            _ => self.end(job.floor.volume_id),
        }
    }

    /// Start, keep or finish the half of `job`. Returns what to tell control.
    fn visit(
        &mut self,
        driver: &LocalVolumeDriver,
        job: &VolumeMoveJob,
    ) -> Option<VolumeMoveReport> {
        let volume = job.floor.volume_id;
        let mut access = job.access;
        if job.side == VolumeMoveSide::Target {
            let secret = match self.secrets.entry(job.id) {
                std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let mut secret = [0; 32];
                    getrandom::fill(&mut secret).ok()?;
                    *entry.insert(secret)
                }
            };
            let digest = fingerprint(&secret);
            if access != Some(digest) {
                return Some(VolumeMoveReport::Access { digest });
            }
            access = Some(digest);
        }
        if let Some(half) = self.halves.get_mut(&volume) {
            let same = half.id == job.id
                && half.side == job.side
                && half.pass == job.pass
                && half.access == access;
            if same {
                if half.work.as_ref().is_some_and(|work| work.is_finished()) {
                    let ended = half.work.take().map(JoinHandle::join);
                    if let Some(Ok(Ended::Report(report))) = ended {
                        half.ended = Some(report);
                    }
                }
                if half.work.is_some() {
                    return None;
                }
                match (half.ended, half.accepted) {
                    (Some(report), None) => return Some(report),
                    (Some(_), Some(at)) if at.elapsed() < REPEAT => return None,
                    _ => {}
                }
            }
            self.end(volume);
        }
        if self.ends(|ending, _| ending == volume) {
            return None;
        }
        let stop = Arc::new(Stop::default());
        let started = match job.side {
            VolumeMoveSide::Source => self.source(driver, job, access?, &stop),
            VolumeMoveSide::Target => self.target(driver, job, &stop),
        };
        let (work, ended) = match started {
            Ok(work) => (Some(work), None),
            Err(Ended::Report(report)) => (None, Some(report)),
            Err(Ended::Again) => return None,
        };
        self.halves.insert(
            volume,
            Half {
                id: job.id,
                side: job.side,
                pass: job.pass,
                access,
                stop,
                work,
                ended,
                accepted: None,
            },
        );
        ended
    }

    fn source(
        &mut self,
        driver: &LocalVolumeDriver,
        job: &VolumeMoveJob,
        access: Fingerprint,
        stop: &Arc<Stop>,
    ) -> Result<JoinHandle<Ended>, Ended> {
        let failed = |error| ended(VolumeMoveSide::Source, error);
        let copy = driver
            .read_copy(job.floor, job.engine_consumer, engine_pass(job.pass))
            .map_err(failed)?;
        if self.door.as_ref().is_none_or(Door::is_closed) {
            self.door = Some(Door::open(self.network.as_ref()).map_err(|error| {
                tracing::debug!(%error, "volume move port is unavailable");
                Ended::Again
            })?);
        }
        let port = self.door.as_ref().ok_or(Ended::Again)?.port.clone();
        let address = self.network.address(job.peer);
        let (stop, pass) = (stop.clone(), job.pass);
        let (id, epoch) = (job.floor.copy_id, job.floor.epoch);
        spawn("volume-move-source", move || {
            // A final pass reads from the disk. What it still has to store
            // can take long, so do that before a target waits for it.
            if pass == VolumeMovePass::Final {
                if let Err(error) = copy.disk().sync_all() {
                    return ended(VolumeMoveSide::Source, error.into());
                }
            }
            let caller = Caller::expect(port, address, access);
            let Some(stream) = caller.and_then(|caller| caller.wait(&stop)) else {
                return Ended::Again;
            };
            match serve(&copy, id, stream, &stop) {
                Ok(copied) if pass == VolumeMovePass::Final => {
                    Ended::Report(VolumeMoveReport::Sent {
                        proof: VolumeMoveProof {
                            epoch,
                            digest: copied.digest.into(),
                        },
                    })
                }
                Ok(_) => Ended::Again,
                Err(error) => ended(VolumeMoveSide::Source, error),
            }
        })
    }

    fn target(
        &self,
        driver: &LocalVolumeDriver,
        job: &VolumeMoveJob,
        stop: &Arc<Stop>,
    ) -> Result<JoinHandle<Ended>, Ended> {
        let failed = |error| ended(VolumeMoveSide::Target, error);
        let secret = *self.secrets.get(&job.id).ok_or(Ended::Again)?;
        let copy = driver
            .fill_copy(job.floor, job.engine_consumer, engine_pass(job.pass))
            .map_err(failed)?;
        let (network, stop) = (self.network.clone(), stop.clone());
        let (peer, pass) = (job.peer, job.pass);
        spawn("volume-move-target", move || {
            let started = Instant::now();
            match fetch(copy, network.as_ref(), peer, &secret, pass, &stop) {
                Ok(copied) => Ended::Report(match pass {
                    VolumeMovePass::First => VolumeMoveReport::FirstCopied {
                        sent_bytes: copied.sent,
                        seconds: started.elapsed().as_secs() + 1,
                    },
                    VolumeMovePass::Final => VolumeMoveReport::Received {
                        digest: copied.digest.into(),
                    },
                }),
                Err(error) => ended(VolumeMoveSide::Target, error),
            }
        })
    }
}

fn fingerprint(secret: &[u8; 32]) -> Fingerprint {
    let mut bytes = [0; 32];
    bytes.copy_from_slice(digest(&SHA256, secret).as_ref());
    bytes.into()
}

fn engine_pass(pass: VolumeMovePass) -> Pass {
    match pass {
        VolumeMovePass::First => Pass::Live,
        VolumeMovePass::Final => Pass::Final,
    }
}

fn spawn(
    name: &str,
    work: impl FnOnce() -> Ended + Send + 'static,
) -> Result<JoinHandle<Ended>, Ended> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(work)
        .map_err(|_| Ended::Again)
}

fn prepared(stream: TcpStream, stop: &Stop) -> io::Result<TcpStream> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(SILENCE))?;
    stream.set_write_timeout(Some(SILENCE))?;
    stop.hold(&stream)?;
    Ok(stream)
}

fn serve(copy: &CopySource, id: Uuid, stream: TcpStream, stop: &Stop) -> Result<Copied, MoveFault> {
    let stream = prepared(stream, stop)?;
    let origin = content::origin(copy.disk(), id)?;
    Ok(copy.serve(&stream, &stream, origin, &stop.now)?)
}

fn fetch(
    copy: CopyTarget,
    network: &dyn MoveNetwork,
    peer: NodeActor,
    secret: &[u8; 32],
    pass: VolumeMovePass,
    stop: &Stop,
) -> Result<Copied, MoveFault> {
    // An interrupted copy can have left much to store. Do that before the
    // source waits for this half.
    copy.disk().sync_all()?;
    let stream = prepared(network.connect(peer)?, stop)?;
    (&stream).write_all(secret)?;
    let (copy, copied) = copy.fetch(&stream, &stream, &stop.now, || stop.close())?;
    if pass == VolumeMovePass::Final {
        // Only now does the copy hold a filesystem that was closed.
        content::adopt(copy.disk(), copied.origin)?;
    }
    Ok(copied)
}

/// Only what this node's own disk or copy did wrong counts against the move.
/// A lost connection, a restart of the peer or a busy copy does not.
fn ended(side: VolumeMoveSide, fault: MoveFault) -> Ended {
    let own = match side {
        VolumeMoveSide::Source => VolumeMoveFailure::SourceFailed,
        VolumeMoveSide::Target => VolumeMoveFailure::TargetFailed,
    };
    let failure = match &fault {
        // A service that starts or stops now settles in a moment.
        MoveFault::Refused(Refusal::Busy | Refusal::NotDetached | Refusal::Stale)
        | MoveFault::Engine(Error::Busy) => None,
        MoveFault::Refused(_) => Some(own),
        MoveFault::Engine(Error::Io(error)) => match error.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) if side == VolumeMoveSide::Target => {
                Some(VolumeMoveFailure::TargetFull)
            }
            Some(libc::EIO | libc::EROFS | libc::ENOSPC | libc::EDQUOT) => Some(own),
            _ if error.kind() == ErrorKind::InvalidData => Some(match side {
                VolumeMoveSide::Source => own,
                VolumeMoveSide::Target => VolumeMoveFailure::ChecksumMismatch,
            }),
            _ => None,
        },
        MoveFault::Engine(_) => Some(own),
    };
    match (&fault, failure) {
        (MoveFault::Refused(refusal), _) => {
            tracing::debug!(?side, ?refusal, ?failure, "volume move did not start");
        }
        (MoveFault::Engine(error), _) => {
            tracing::debug!(?side, %error, ?failure, "volume move was interrupted");
        }
    }
    failure.map_or(Ended::Again, |failure| {
        Ended::Report(VolumeMoveReport::Failed { failure })
    })
}

/// The targets that may call now: each one's secret, address and half. None
/// once the port has closed, which also ends the halves that wait for a call.
type Port = Arc<Mutex<Option<BTreeMap<Fingerprint, (IpAddr, SyncSender<TcpStream>)>>>>;

/// The one port on which targets call. Open only while a source half runs.
struct Door {
    port: Port,
    stop: Arc<AtomicBool>,
    work: Option<JoinHandle<()>>,
}

struct Caller {
    access: Fingerprint,
    stream: Receiver<TcpStream>,
    port: Port,
}

impl Door {
    fn open(network: &dyn MoveNetwork) -> io::Result<Self> {
        let listener = network.listen()?;
        listener.set_nonblocking(true)?;
        let port = Port::new(Mutex::new(Some(BTreeMap::new())));
        let stop = Arc::new(AtomicBool::new(false));
        let (known, stopped) = (port.clone(), stop.clone());
        let work = std::thread::Builder::new()
            .name("volume-move-port".into())
            .spawn(move || receive(|| listener.accept(), &known, &stopped))?;
        Ok(Self {
            port,
            stop,
            work: Some(work),
        })
    }

    fn is_closed(&self) -> bool {
        lock(&self.port).is_none()
    }
}

/// Hear callers until the port is to close or can no longer be used, and leave
/// it closed. The network may have been replaced; the next half opens another.
fn receive(
    accept: impl Fn() -> io::Result<(TcpStream, SocketAddr)>,
    port: &Port,
    stopped: &AtomicBool,
) {
    while !stopped.load(Ordering::Relaxed) {
        match accept() {
            Ok((stream, caller)) => {
                // A stream that shows no known secret is closed.
                let _ = greet(port, caller.ip(), stream, stopped, GREETING);
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                std::thread::sleep(POLL);
            }
            Err(_) => break,
        }
    }
    *lock(port) = None;
}

impl Drop for Door {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(work) = self.work.take() {
            let _ = work.join();
        }
    }
}

/// One caller at a time. Only the address of an expected target is heard, and
/// it must show its whole secret `within` this time.
fn greet(
    port: &Port,
    address: IpAddr,
    mut stream: TcpStream,
    stopped: &AtomicBool,
    within: Duration,
) -> io::Result<()> {
    let expected = |known: &BTreeMap<_, (IpAddr, _)>| known.values().any(|(ip, _)| *ip == address);
    if !lock(port).as_ref().is_some_and(expected) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    // An accepted stream can inherit the port's mode.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(POLL))?;
    let deadline = Instant::now() + within;
    let (mut secret, mut length) = ([0; 32], 0);
    while length < secret.len() {
        if stopped.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        match stream.read(&mut secret[length..]) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(read) => length += read,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    match lock(port)
        .as_ref()
        .and_then(|known| known.get(&fingerprint(&secret)))
    {
        Some((known, caller)) if *known == address => {
            let _ = caller.try_send(stream);
            Ok(())
        }
        _ => Err(ErrorKind::PermissionDenied.into()),
    }
}

impl Caller {
    /// None when the port has closed.
    fn expect(port: Port, address: IpAddr, access: Fingerprint) -> Option<Self> {
        let (sender, stream) = sync_channel(1);
        lock(&port).as_mut()?.insert(access, (address, sender));
        Some(Self {
            access,
            stream,
            port,
        })
    }

    fn wait(&self, stop: &Stop) -> Option<TcpStream> {
        while !stop.is_set() {
            match self.stream.recv_timeout(POLL) {
                Ok(stream) => return Some(stream),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
    }
}

impl Drop for Caller {
    fn drop(&mut self) {
        if let Some(known) = lock(&self.port).as_mut() {
            known.remove(&self.access);
        }
    }
}

#[cfg(test)]
mod tests;
