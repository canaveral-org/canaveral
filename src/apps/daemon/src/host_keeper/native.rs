//! The keeper as a process of its own, with real processes to end.
use super::{Action, HostKeeper};
use canaveral_container::keeper::{Answer, Call, Client, Entry, Failure, Refusal, Registration};
use rustix::process::{kill_process, Pid, Signal};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use uuid::Uuid;

const SOCKET: &str = "CNV_HOST_KEEPER_SOCKET";
const PARENT: &str = "CNV_HOST_KEEPER_PARENT";

pub(crate) struct Process(Child);

impl Process {
    /// Keep the process from doing anything, as on a host that is stuck.
    pub(crate) fn pause(&self) {
        kill_process(Pid::from_child(&self.0), Signal::STOP).unwrap();
    }

    pub(crate) fn resume(&self) {
        kill_process(Pid::from_child(&self.0), Signal::CONT).unwrap();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run the keeper from this test program, in a process that it can lose.
pub(crate) fn keeper(parent: &Path, socket: &Path) -> Process {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(socket.parent().unwrap())
        .unwrap();
    let case = "host_keeper::native::keeper_process";
    Process(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", case, "--ignored", "--nocapture"])
            .env(SOCKET, socket)
            .env(PARENT, parent)
            .spawn()
            .unwrap(),
    )
}

#[test]
#[ignore = "the keeper's own process in the native tests"]
fn keeper_process() {
    let Some(socket) = std::env::var_os(SOCKET) else {
        return;
    };
    HostKeeper {
        action: Action::Run,
        cgroup_parent: std::env::var_os(PARENT).unwrap().into(),
        socket: socket.into(),
    }
    .run()
    .unwrap();
}

/// A group for replicas that goes with this test.
struct Parent(PathBuf);

impl Parent {
    fn new() -> Self {
        let id = Uuid::new_v4().simple().to_string();
        let path = PathBuf::from(format!("/sys/fs/cgroup/canaveral-keeper-{}", &id[..12]));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn end(&self) {
        HostKeeper {
            action: Action::End,
            cgroup_parent: self.0.clone(),
            socket: PathBuf::new(),
        }
        .run()
        .unwrap();
    }
}

impl Drop for Parent {
    fn drop(&mut self) {
        let _ = std::fs::write(self.0.join("cgroup.kill"), "1");
        for _ in 0..100 {
            for group in std::fs::read_dir(&self.0).into_iter().flatten().flatten() {
                let _ = std::fs::remove_dir(group.path());
            }
            if std::fs::remove_dir(&self.0).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// One replica: its group and, once started, its only process.
struct Replica {
    path: PathBuf,
    process: Option<Process>,
}

impl Replica {
    fn new(parent: &Parent, number: u8) -> Self {
        let path = parent.0.join(format!("r-{number:064x}"));
        std::fs::create_dir(&path).unwrap();
        Self {
            path,
            process: None,
        }
    }

    fn start(&mut self) {
        let process = Process(Command::new("/bin/sleep").arg("600").spawn().unwrap());
        std::fs::write(self.path.join("cgroup.procs"), process.0.id().to_string()).unwrap();
        self.process = Some(process);
    }

    fn registration(&self, deadline: u64) -> Registration {
        let id = |value| Uuid::from_u128(value).try_into().unwrap();
        let one = std::num::NonZeroU64::MIN;
        Registration {
            group: self.path.file_name().unwrap().to_str().unwrap().to_owned(),
            inode: std::fs::metadata(&self.path).unwrap().ino(),
            deadline,
            execution: canaveral_container::Execution {
                organisation: id(1),
                workload: id(2),
                generation: one,
                slot: 0,
                node_incarnation: one,
                permit: id(3),
            },
            generation: Uuid::from_u128(4),
            service: Uuid::from_u128(5),
            launch: [6; 32],
        }
    }

    fn runs(&mut self) -> bool {
        self.process
            .as_mut()
            .unwrap()
            .0
            .try_wait()
            .unwrap()
            .is_none()
    }

    /// Wait for the kernel to end the process, and return the boot time.
    fn ended(&mut self) -> u64 {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.process.as_mut().unwrap().0.try_wait().unwrap() {
                assert_eq!(status.signal(), Some(9));
                return now();
            }
            assert!(Instant::now() < until, "the process still runs");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn now() -> u64 {
    let clock = canaveral_supervisor::BootClock::open().unwrap();
    clock.sample_non_decreasing().unwrap().1 .0
}

const SECOND: u64 = 1_000_000_000;

fn entries(client: &Client) -> Vec<Entry> {
    match client.call(Call::List).unwrap() {
        Answer::Listed { entries, .. } => entries,
        answer => panic!("{answer:?}"),
    }
}

#[test]
#[ignore = "requires root and a writable cgroup hierarchy"]
fn the_keeper_ends_a_replica_that_nobody_renews() {
    let (parent, directory) = (Parent::new(), tempfile::tempdir().unwrap());
    let socket = directory.path().join("keeper/keeper.sock");
    let _keeper = keeper(&parent.0, &socket);
    let client = Client::open(socket).unwrap();

    // One that already runs has escaped its deadline so far.
    let mut early = Replica::new(&parent, 1);
    early.start();
    assert_eq!(
        client.register(&early.registration(now() + 60 * SECOND)),
        Err(Failure::Refused(Refusal::GroupMismatch))
    );

    let mut renewed = Replica::new(&parent, 2);
    let mut left = Replica::new(&parent, 3);
    let first = now() + 2 * SECOND;
    for replica in [&mut renewed, &mut left] {
        client.register(&replica.registration(first)).unwrap();
        replica.start();
    }
    let later = first + 2 * SECOND;
    let name = renewed.registration(first).group;
    client.renew(&name, later).unwrap();
    // The executor is gone. The keeper needs nobody to call.
    drop(client);
    for (replica, deadline) in [(&mut left, first), (&mut renewed, later)] {
        let ended = replica.ended();
        assert!(ended >= deadline, "ended before its deadline");
        assert!(ended < deadline + SECOND, "ended {} late", ended - deadline);
    }
    assert!(early.runs());
}

#[test]
#[ignore = "requires root and a writable cgroup hierarchy"]
fn a_lost_keeper_ends_every_replica_and_its_successor_knows_none() {
    let (parent, directory) = (Parent::new(), tempfile::tempdir().unwrap());
    let socket = directory.path().join("keeper/keeper.sock");
    let first = keeper(&parent.0, &socket);
    let client = Client::open(socket.clone()).unwrap();
    let mut replica = Replica::new(&parent, 1);
    let registration = replica.registration(now() + 600 * SECOND);
    client.register(&registration).unwrap();
    replica.start();
    assert_eq!(entries(&client).len(), 1);

    drop(first);
    assert!(replica.runs());
    // What the service does once its process has ended.
    parent.end();
    replica.ended();

    let second = keeper(&parent.0, &socket);
    assert_eq!(
        client.renew(&registration.group, registration.deadline + SECOND),
        Err(Failure::Refused(Refusal::UnknownSession))
    );
    assert!(entries(&client).is_empty());
    // The same executor carries on with the keeper that came after.
    let mut next = Replica::new(&parent, 2);
    client
        .register(&next.registration(now() + 600 * SECOND))
        .unwrap();
    next.start();
    client.end(&next.registration(0).group);
    next.ended();
    std::fs::remove_dir(&next.path).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !entries(&client).is_empty() {
        assert!(
            Instant::now() < until,
            "the keeper holds a group that is gone"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // The stop step can come between an executor's own look at a new group and
    // its registration. A process that started there would hang.
    let frozen = Replica::new(&parent, 4);
    parent.end();
    assert_eq!(
        client.register(&frozen.registration(now() + 600 * SECOND)),
        Err(Failure::Refused(Refusal::GroupMismatch))
    );

    // A service that skipped its stop step leaves this to the next keeper.
    let mut orphan = Replica::new(&parent, 3);
    client
        .register(&orphan.registration(now() + 600 * SECOND))
        .unwrap();
    orphan.start();
    drop(second);
    assert!(orphan.runs());
    let _third = keeper(&parent.0, &socket);
    orphan.ended();
}
