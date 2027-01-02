//! The keeper's process, and the executor's way to reach it.
use super::{cgroup, stop_watchdog::now};
use crate::Error;
use crate::keeper::{
    Answer, Call, Containment, Entry, Group, Refusal, Registration, Registry, Request, VERSION,
    decode,
};
use rustix::fs::Dir;
use rustix::time::{
    Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create,
    timerfd_settime,
};
use std::fs::{File, Permissions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Everything a host runs, each with a full note, fits many times.
const ANSWER_LIMIT: u64 = 16 << 20;
const REQUEST_LIMIT: u64 = 64 << 10;
const RECHECK: Duration = Duration::from_millis(25);
/// Calls come from the executor alone, so a silent one is a broken one.
const SERVE_BOUND: Duration = Duration::from_secs(1);
/// How long `end_all` waits for the kernel. A process that waits for a paused
/// volume only goes when the volume resumes.
const END_BOUND: Duration = Duration::from_secs(20);
/// Below the eight seconds a supervisor gives one operation on a replica.
const CALL_BOUND: Duration = Duration::from_secs(4);
/// A renewal that gets no answer is followed by the next one.
const RENEW_BOUND: Duration = Duration::from_secs(1);
/// For a call that only repeats what the executor has done by itself.
const REPEAT_BOUND: Duration = Duration::from_millis(500);

/// The group of one replica under `parent`.
struct Replica {
    parent: Arc<PathBuf>,
    name: String,
    inode: u64,
}

/// A group that is not there is no error.
fn present<T>(opened: Result<Option<T>, Error>) -> Result<Option<T>, Error> {
    match opened {
        Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
        opened => opened,
    }
}

fn open(parent: &Path, name: &str) -> Result<Option<File>, Error> {
    present(cgroup::open_parent(parent).and_then(|(_, parent, _)| cgroup::open(&parent, name)))
}

fn contain(group: &File) -> Containment {
    if matches!(cgroup::frozen_and_empty(group), Ok(true)) {
        return Containment::Stopped;
    }
    // A failure shows at the next look, which finds the group not empty.
    let _ = cgroup::request_containment(group);
    Containment::Stopping
}

impl Group for Replica {
    fn contain(&self) -> Containment {
        match open(&self.parent, &self.name) {
            Ok(Some(group)) => match group.metadata() {
                Ok(found) if found.ino() == self.inode => contain(&group),
                Ok(_) => Containment::Gone,
                Err(_) => Containment::Stopping,
            },
            Ok(None) => Containment::Gone,
            Err(_) => Containment::Stopping,
        }
    }
}

/// End every replica under `parent`, whoever started it. The keeper's unit
/// runs this whenever the keeper has stopped, because nothing holds their
/// deadlines then.
pub fn end_all(parent: &Path) -> Result<(), Error> {
    let until = Instant::now() + END_BOUND;
    loop {
        match stop_replicas(parent) {
            Ok(true) => return Ok(()),
            // Not a group for replicas, which no later look changes.
            Err(Error::PrivateDirectory) => return Err(Error::PrivateDirectory),
            Err(error) if Instant::now() >= until => return Err(error),
            Ok(false) if Instant::now() >= until => return Err(Error::EngineUnavailable),
            _ => std::thread::sleep(RECHECK),
        }
    }
}

/// Whether every replica had stopped already.
fn stop_replicas(path: &Path) -> Result<bool, Error> {
    let Some(parent) = present(cgroup::open_parent(path).map(|(_, parent, _)| Some(parent)))?
    else {
        return Ok(true);
    };
    let mut stopped = true;
    let mut failed = None;
    for entry in Dir::read_from(&parent)? {
        // One unreadable replica must not keep the others running.
        let replica =
            entry
                .map_err(Error::from)
                .and_then(|entry| match entry.file_name().to_str() {
                    Ok(name) if cgroup::names_replica(name) => cgroup::open(&parent, name),
                    _ => Ok(None),
                });
        match replica {
            Ok(Some(group)) => stopped &= matches!(contain(&group), Containment::Stopped),
            Ok(None) => {}
            Err(error) => failed = Some(error),
        }
    }
    failed.map_or(Ok(stopped), Err)
}

struct Shared {
    parent: Arc<PathBuf>,
    boot: Uuid,
    /// Wakes the thread that ends replicas. It counts while a host sleeps.
    timer: OwnedFd,
    registry: Mutex<Registry<Replica>>,
}

/// Without this thread no deadline holds, so the process ends with it and
/// the unit ends every replica.
struct EndsProcess;

impl Drop for EndsProcess {
    fn drop(&mut self) {
        std::process::abort();
    }
}

impl Shared {
    fn registry(&self) -> MutexGuard<'_, Registry<Replica>> {
        self.registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Set the timer while the registry is locked, so no later deadline can
    /// replace an earlier one.
    fn wake_at(&self, at: u64) -> Result<(), Error> {
        // Zero would switch the timer off.
        let at = at.max(1);
        let value = Timespec {
            tv_sec: i64::try_from(at / 1_000_000_000).unwrap_or(i64::MAX),
            tv_nsec: (at % 1_000_000_000) as _,
        };
        let once = Itimerspec {
            it_interval: Timespec::default(),
            it_value: value,
        };
        timerfd_settime(&self.timer, TimerfdTimerFlags::ABSTIME, &once)?;
        Ok(())
    }

    fn enforce(&self, passed: impl Fn(&Entry)) -> Result<(), Error> {
        loop {
            {
                let mut registry = self.registry();
                if let Some(next) = registry.enforce(now().unwrap_or(u64::MAX), &passed) {
                    self.wake_at(next)?;
                }
            }
            let mut expirations = [0; 8];
            match rustix::io::read(&self.timer, &mut expirations) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn answer(&self, connection: UnixStream) -> Result<(), Error> {
        connection.set_read_timeout(Some(SERVE_BOUND))?;
        connection.set_write_timeout(Some(SERVE_BOUND))?;
        let mut line = Vec::new();
        BufReader::new((&connection).take(REQUEST_LIMIT)).read_until(b'\n', &mut line)?;
        let answer = match decode(&line) {
            Err(answer) => answer,
            Ok(call) => {
                let mut registry = self.registry();
                let answer =
                    registry.answer(call, self.boot, now().unwrap_or(u64::MAX), |registration| {
                        self.find(registration)
                    });
                self.wake_at(1)?;
                answer
            }
        };
        send(&connection, &answer)
    }

    /// The group of a replica that has not started and still can: an end
    /// leaves its group frozen.
    fn find(&self, registration: &Registration) -> Option<Replica> {
        let name = &registration.group;
        let group = cgroup::names_replica(name)
            .then(|| open(&self.parent, name).ok().flatten())
            .flatten()?;
        let ready = group.metadata().ok()?.ino() == registration.inode
            && cgroup::empty(&group).ok()?
            && cgroup::read(&group, "cgroup.freeze").ok()?.trim() == "0";
        ready.then(|| Replica {
            parent: Arc::clone(&self.parent),
            name: name.clone(),
            inode: registration.inode,
        })
    }
}

fn send(mut connection: &UnixStream, message: &impl serde::Serialize) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec(message).map_err(std::io::Error::from)?;
    bytes.push(b'\n');
    connection.write_all(&bytes)?;
    Ok(())
}

/// Hold the deadlines of the replicas under `parent`, for the executor that
/// calls on `socket`. `passed` hears of each replica that reached its own.
pub fn run(
    parent: PathBuf,
    socket: &Path,
    passed: impl Fn(&Entry) + Send + 'static,
) -> Result<std::convert::Infallible, Error> {
    let own = rustix::process::geteuid().as_raw();
    let directory = socket.parent().ok_or(Error::PrivateDirectory)?;
    let attributes = std::fs::symlink_metadata(directory)?;
    if !socket.is_absolute()
        || !attributes.is_dir()
        || attributes.uid() != own
        || attributes.mode() & 0o077 != 0
    {
        return Err(Error::PrivateDirectory);
    }
    // A second keeper would take the socket from the first.
    let only = File::create(directory.join("keeper.lock"))?;
    only.try_lock().map_err(|_| Error::NoEffect)?;
    // Nothing is registered yet, so nothing may run. The unit has ended the
    // replicas of an earlier keeper, unless that failed.
    loop {
        match end_all(&parent) {
            Ok(()) => break,
            Err(Error::PrivateDirectory) => return Err(Error::PrivateDirectory),
            // One that waits for a paused volume. The executor resumes it.
            Err(_) => {}
        }
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let shared = Arc::new(Shared {
        parent: Arc::new(parent),
        boot: boot.trim().parse().map_err(|_| Error::EngineUnavailable)?,
        timer: timerfd_create(TimerfdClockId::Boottime, TimerfdFlags::CLOEXEC)?,
        registry: Mutex::new(Registry::new(now().ok_or(Error::EngineUnavailable)?)),
    });
    let enforcing = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("container-keeper".into())
        .spawn(move || {
            let _ends = EndsProcess;
            enforcing.enforce(passed)
        })?;
    match std::fs::symlink_metadata(socket) {
        Ok(old) if old.file_type().is_socket() => std::fs::remove_file(socket)?,
        Ok(_) => return Err(Error::PrivateDirectory),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, Permissions::from_mode(0o600))?;
    loop {
        // One call at a time, so each sees every earlier one.
        let answered = listener
            .accept()
            .map_err(Error::from)
            .and_then(|(connection, _)| shared.answer(connection));
        if answered.is_err() {
            std::thread::sleep(RECHECK);
        }
    }
}

/// Why the keeper did not do what the executor asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Failure {
    Unreachable,
    Refused(Refusal),
    /// The keeper is of a release that this one cannot speak with.
    Unsupported(Vec<u32>),
}

/// Whether the keeper at `socket` answers. This opens no session, because that
/// would take the replicas from the executor that runs.
pub fn check(socket: PathBuf) -> Result<(), Failure> {
    let asks = Client {
        socket,
        session: Mutex::new(0),
    };
    asks.list().map(|_| ())
}

#[test]
fn a_check_asks_the_keeper_without_a_session() {
    let folder = tempfile::tempdir().unwrap();
    let socket = folder.path().join("keeper.sock");
    assert_eq!(check(socket.clone()), Err(Failure::Unreachable));
    let listener = UnixListener::bind(&socket).unwrap();
    let keeper = std::thread::spawn(move || {
        let (connection, _) = listener.accept().unwrap();
        let mut line = Vec::new();
        BufReader::new(&connection)
            .read_until(b'\n', &mut line)
            .unwrap();
        let listed = Answer::Listed {
            boot: uuid::Uuid::nil(),
            entries: Vec::new(),
        };
        send(&connection, &listed).unwrap();
        // One that still listens and answers nothing.
        (listener, decode(&line).unwrap())
    });
    assert_eq!(check(socket.clone()), Ok(()));
    let (_silent, asked) = keeper.join().unwrap();
    assert!(matches!(asked, Call::List));
    assert_eq!(check(socket), Err(Failure::Unreachable));
}

/// One executor process, as the keeper knows it.
pub struct Client {
    socket: PathBuf,
    session: Mutex<u64>,
}

impl Client {
    pub fn open(socket: PathBuf) -> Result<Self, Failure> {
        let client = Self {
            socket,
            session: Mutex::new(0),
        };
        *client.session() = client.introduce()?;
        Ok(client)
    }

    /// Have the keeper end this replica at its deadline. It must not start
    /// before this has succeeded.
    pub fn register(&self, registration: &Registration) -> Result<(), Failure> {
        let register = |session| {
            self.call(Call::Register {
                session,
                registration: Box::new(registration.clone()),
                note: String::new(),
            })
        };
        let session = *self.session();
        let mut answer = register(session);
        if answer == Err(Failure::Refused(Refusal::UnknownSession)) {
            // The keeper restarted, and ended everything this executor had.
            answer = register(self.introduce_after(session)?);
        }
        answer.map(|_| ())
    }

    /// Move the deadline of a replica. The one before still holds when the
    /// keeper is unreachable.
    pub fn renew(&self, group: &str, deadline: u64) -> Result<(), Failure> {
        let session = *self.session();
        let renew = Call::Renew {
            session,
            group: group.to_owned(),
            deadline,
        };
        self.call_within(&renew, RENEW_BOUND).map(|_| ())
    }

    /// What the keeper holds, and the boot its deadlines belong to.
    pub fn list(&self) -> Result<(uuid::Uuid, Vec<Entry>), Failure> {
        match self.call(Call::List)? {
            Answer::Listed { boot, entries } => Ok((boot, entries)),
            _ => Err(Failure::Unreachable),
        }
    }

    /// Take over what an earlier executor registered. The answer has the
    /// deadline the keeper still holds.
    pub fn adopt(&self, group: &str) -> Result<Entry, Failure> {
        let session = *self.session();
        match self.call(Call::Adopt {
            session,
            group: group.to_owned(),
        })? {
            Answer::Held(entry) => Ok(*entry),
            _ => Err(Failure::Unreachable),
        }
    }

    /// Have the keeper finish an end that the executor has begun, should this
    /// process stop before it is done.
    pub fn end(&self, group: &str) {
        let session = *self.session();
        let _ = self.exchange(
            Call::End {
                session,
                group: group.to_owned(),
            },
            REPEAT_BOUND,
        );
    }

    /// Any call, repeated while the keeper does not answer. Each one can be
    /// repeated without harm.
    pub fn call(&self, call: Call) -> Result<Answer, Failure> {
        self.call_within(&call, CALL_BOUND)
    }

    fn call_within(&self, call: &Call, bound: Duration) -> Result<Answer, Failure> {
        let until = Instant::now() + bound;
        loop {
            match self.exchange(call.clone(), SERVE_BOUND) {
                Ok(Answer::Refused(refusal)) => return Err(Failure::Refused(refusal)),
                Ok(Answer::Unsupported { versions }) => {
                    return Err(Failure::Unsupported(versions));
                }
                Ok(answer) => return Ok(answer),
                Err(_) if Instant::now() < until => std::thread::sleep(RECHECK),
                Err(_) => return Err(Failure::Unreachable),
            }
        }
    }

    fn introduce(&self) -> Result<u64, Failure> {
        match self.call(Call::Open)? {
            Answer::Opened { session } => Ok(session),
            _ => Err(Failure::Unreachable),
        }
    }

    /// The session that follows `lost`. Several replicas can find out at once.
    fn introduce_after(&self, lost: u64) -> Result<u64, Failure> {
        let mut session = self.session();
        if *session == lost {
            *session = self.introduce()?;
        }
        Ok(*session)
    }

    fn session(&self) -> MutexGuard<'_, u64> {
        self.session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn exchange(&self, call: Call, bound: Duration) -> Result<Answer, Error> {
        let connection = UnixStream::connect(&self.socket)?;
        connection.set_read_timeout(Some(bound))?;
        connection.set_write_timeout(Some(bound))?;
        send(
            &connection,
            &Request {
                version: VERSION,
                call,
            },
        )?;
        let mut line = Vec::new();
        BufReader::new((&connection).take(ANSWER_LIMIT)).read_until(b'\n', &mut line)?;
        Ok(serde_json::from_slice(&line).map_err(std::io::Error::from)?)
    }
}
