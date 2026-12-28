//! The part of Canaveral OS that has the rights that the daemon lacks.
//!
//! systemd starts one process for each connection, with the connection as its
//! standard input, and ends it after a few seconds. The process takes one
//! request from the fixed list, reads files with fixed names, and starts
//! units with fixed names. Nothing that the caller sends reaches a path, a
//! unit name or a command line.

use super::{Answer, Health, HealthState, Order, Request, System, Updates, REQUEST_BYTES, SOCKET};
use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
use serde::de::DeserializeOwned;
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::AsFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use uuid::Uuid;

/// Restarts the machine after a moment, so that the answer still arrives.
const RESTART_UNIT: &str = "canaveral-os-restart.timer";
/// Looks for a new version and installs it, whatever the install rule says.
const UPDATE_UNIT: &str = "canaveral-os-update-now.service";
/// What the updater and the health check of the system write.
const UPDATES: &str = "run/canaveral-os/update.json";
const HEALTH: &str = "run/canaveral-os/health.json";
/// Holds the operation that asked for a restart. It goes away with the
/// restart, because it is in memory.
const RESTART: &str = "run/canaveral-os/restart";
/// A restart that did not happen by then never will, so another may be asked.
const RESTART_WAIT: Duration = Duration::from_secs(300);
const FILE_BYTES: u64 = 16 * 1024;

/// Answers the one request on standard input.
pub fn serve() -> io::Result<()> {
    let mut stream = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    // The socket is open to one group. A process that got hold of it in
    // another way is refused here.
    let caller = getsockopt(&stream, PeerCredentials)?;
    if caller.uid() != 0 && caller.gid() != fs::metadata(SOCKET)?.gid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let request = read_request(&stream)?;
    let boundary = Boundary {
        root: Path::new("/"),
        start: |unit| {
            Command::new("/usr/bin/systemctl")
                .args(["start", "--no-block", unit])
                .env_clear()
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        },
    };
    let answer = boundary.answer(request)?;
    stream.write_all(&serde_json::to_vec(&answer)?)
}

fn read_request(stream: impl Read) -> io::Result<Request> {
    let mut line = Vec::new();
    BufReader::new(stream.take(REQUEST_BYTES as u64 + 1)).read_until(b'\n', &mut line)?;
    if line.len() > REQUEST_BYTES || line.pop() != Some(b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::from_slice(&line)?)
}

struct Boundary<'a, Start> {
    root: &'a Path,
    start: Start,
}

impl<Start: Fn(&'static str) -> bool> Boundary<'_, Start> {
    fn answer(&self, request: Request) -> io::Result<Answer> {
        Ok(match request {
            Request::Status {} => Answer::Status(Box::new(self.status()?)),
            Request::Restart(order) => self.restart(order)?,
            Request::Update(order) => self.update(order)?,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn text(&self, name: &str) -> io::Result<String> {
        let mut text = String::new();
        fs::File::open(self.path(name))?
            .take(FILE_BYTES)
            .read_to_string(&mut text)?;
        Ok(text)
    }

    /// A report of another part of the system. `None` when it does not exist.
    fn report<T: DeserializeOwned>(&self, name: &str) -> Option<io::Result<T>> {
        match self.text(name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            read => Some(read.and_then(|text| Ok(serde_json::from_str(&text)?))),
        }
    }

    fn boot_id(&self) -> io::Result<Uuid> {
        Uuid::parse_str(self.text("proc/sys/kernel/random/boot_id")?.trim())
            .map_err(io::Error::other)
    }

    fn status(&self) -> io::Result<System> {
        let release = self.text("usr/lib/os-release")?;
        let version = release
            .lines()
            .find_map(|line| line.strip_prefix("IMAGE_VERSION="))
            .map(|version| version.trim_matches('"'))
            .ok_or(io::ErrorKind::InvalidData)?;
        let health = match self.report::<Health>(HEALTH) {
            None => Health {
                state: HealthState::Checking,
                message: None,
            },
            Some(Ok(health)) => Health {
                message: health
                    .message
                    .filter(|text| !text.is_empty())
                    .map(|text| plain(&text, 512)),
                ..health
            },
            Some(Err(_)) => Health {
                state: HealthState::Failed,
                message: Some("the report of the health check could not be read".into()),
            },
        };
        let updates = self.report::<Updates>(UPDATES).map(|updates| {
            let word = |text: Option<String>| text.map(|text| plain(&text, 64));
            match updates {
                Ok(updates) => Updates {
                    track: word(updates.track),
                    install: word(updates.install),
                    state: plain(&updates.state, 64),
                    message: updates.message.map(|text| plain(&text, 512)),
                    checked_at: updates.checked_at.filter(|at| *at < 1 << 53),
                    previous_version: word(updates.previous_version),
                    pending_version: word(updates.pending_version),
                    on_trial: updates.on_trial,
                },
                Err(_) => Updates {
                    track: None,
                    install: None,
                    state: "failed".into(),
                    message: Some("the report of the updater could not be read".into()),
                    checked_at: None,
                    previous_version: None,
                    pending_version: None,
                    on_trial: None,
                },
            }
        });
        Ok(System {
            name: "Canaveral OS".into(),
            version: plain(version, 64),
            boot_id: self.boot_id()?,
            health,
            restarting: self.restart_asked()?.is_some(),
            updates,
        })
    }

    /// The operation whose restart is on its way.
    fn restart_asked(&self) -> io::Result<Option<String>> {
        let age = match fs::metadata(self.path(RESTART)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            found => found?.modified()?.elapsed().unwrap_or_default(),
        };
        if age > RESTART_WAIT {
            fs::remove_file(self.path(RESTART))?;
            return Ok(None);
        }
        self.text(RESTART).map(Some)
    }

    fn restart(&self, order: Order) -> io::Result<Answer> {
        if order.boot_id != self.boot_id()? {
            return Ok(Answer::Changed);
        }
        let operation = order.operation_id.to_string();
        if let Some(asked) = self.restart_asked()? {
            return Ok(if asked == operation {
                Answer::Accepted
            } else {
                Answer::Busy
            });
        }
        // Only one of two requests at the same time creates the file.
        match fs::File::create_new(self.path(RESTART)) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(Answer::Busy),
            file => file?.write_all(operation.as_bytes())?,
        }
        if (self.start)(RESTART_UNIT) {
            return Ok(Answer::Accepted);
        }
        fs::remove_file(self.path(RESTART))?;
        Ok(Answer::Refused)
    }

    fn update(&self, order: Order) -> io::Result<Answer> {
        if order.boot_id != self.boot_id()? {
            return Ok(Answer::Changed);
        }
        if !self.path(UPDATES).try_exists()? {
            return Ok(Answer::Unsupported);
        }
        if self.restart_asked()?.is_some() {
            return Ok(Answer::Busy);
        }
        // Starting it while it runs does nothing.
        Ok(if (self.start)(UPDATE_UNIT) {
            Answer::Accepted
        } else {
            Answer::Refused
        })
    }
}

/// A text of at most `most` characters that a terminal shows as it is.
fn plain(text: &str, most: usize) -> String {
    text.chars()
        .take(most)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const BOOT: Uuid = Uuid::from_u128(1);

    fn order(boot: Uuid, operation: u128) -> Order {
        Order {
            boot_id: boot,
            operation_id: Uuid::from_u128(operation),
        }
    }

    fn machine() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("proc/sys/kernel/random/boot_id", &format!("{BOOT}\n"));
        write("usr/lib/os-release", "ID=debian\nIMAGE_VERSION=\"12\"\n");
        fs::create_dir_all(root.path().join("run/canaveral-os")).unwrap();
        root
    }

    #[test]
    fn only_one_whole_line_from_the_list_is_a_request() {
        let read = |text: &[u8]| read_request(text);
        assert_eq!(
            read(b"{\"request\":\"status\"}\n").unwrap(),
            Request::Status {}
        );
        assert!(read(b"{\"request\":\"status\"}").is_err());
        assert!(read(b"\n").is_err());
        assert!(read(b"{\"request\":\"halt\"}\n").is_err());
        let mut long = vec![b' '; REQUEST_BYTES];
        long.extend(b"{\"request\":\"status\"}\n");
        assert!(read(&long).is_err());
    }

    #[test]
    fn a_status_holds_what_the_system_wrote_about_itself() {
        let root = machine();
        let boundary = Boundary {
            root: root.path(),
            start: |_| panic!("a status starts nothing"),
        };
        let status = || match boundary.answer(Request::Status {}).unwrap() {
            Answer::Status(status) => *status,
            other => panic!("{other:?}"),
        };
        let first = status();
        assert!(first.valid());
        assert_eq!((first.version.as_str(), first.boot_id), ("12", BOOT));
        assert_eq!(first.health.state, HealthState::Checking);
        assert_eq!((first.restarting, first.updates), (false, None));

        let long = "x".repeat(600);
        fs::write(
            root.path().join(HEALTH),
            format!(r#"{{"state":"failed","message":"\u001b[2J{long}"}}"#),
        )
        .unwrap();
        fs::write(
            root.path().join(UPDATES),
            r#"{"schema":1,"state":"waiting","track":"dev","pendingVersion":"13","checkedAt":5}"#,
        )
        .unwrap();
        let second = status();
        assert!(second.valid());
        assert_eq!(second.health.state, HealthState::Failed);
        let updates = second.updates.unwrap();
        assert_eq!(updates.pending_version.as_deref(), Some("13"));
        assert_eq!(updates.checked_at, Some(5));

        fs::write(root.path().join(HEALTH), "{").unwrap();
        fs::write(root.path().join(UPDATES), "{}").unwrap();
        let third = status();
        assert!(third.valid());
        assert_eq!(third.health.state, HealthState::Failed);
        assert_eq!(third.updates.unwrap().state, "failed");
    }

    #[test]
    fn a_restart_happens_once_and_only_for_this_start() {
        let root = machine();
        let started = RefCell::new(Vec::new());
        let boundary = Boundary {
            root: root.path(),
            start: |unit| {
                started.borrow_mut().push(unit);
                true
            },
        };
        let restart = |boot, operation| {
            boundary
                .answer(Request::Restart(order(boot, operation)))
                .unwrap()
        };
        assert_eq!(restart(Uuid::from_u128(2), 1), Answer::Changed);
        assert!(started.borrow().is_empty());
        assert_eq!(restart(BOOT, 1), Answer::Accepted);
        assert_eq!(restart(BOOT, 1), Answer::Accepted);
        assert_eq!(restart(BOOT, 2), Answer::Busy);
        assert_eq!(*started.borrow(), [RESTART_UNIT]);
        assert!(boundary.status().unwrap().restarting);
        fs::write(root.path().join(UPDATES), r#"{"state":"idle"}"#).unwrap();
        assert_eq!(
            boundary.answer(Request::Update(order(BOOT, 3))).unwrap(),
            Answer::Busy
        );

        // A restart that never came does not refuse the next one for ever.
        let file = fs::File::options()
            .write(true)
            .open(root.path().join(RESTART))
            .unwrap();
        file.set_modified(std::time::SystemTime::now() - RESTART_WAIT - Duration::from_secs(1))
            .unwrap();
        assert!(!boundary.status().unwrap().restarting);
        assert_eq!(restart(BOOT, 2), Answer::Accepted);
        assert_eq!(started.borrow().len(), 2);
    }

    #[test]
    fn a_unit_that_does_not_start_is_refused_and_can_be_asked_again() {
        let root = machine();
        fs::write(root.path().join(UPDATES), r#"{"state":"idle"}"#).unwrap();
        let works = RefCell::new(false);
        let boundary = Boundary {
            root: root.path(),
            start: |_| *works.borrow(),
        };
        let ask = |request| boundary.answer(request).unwrap();
        assert_eq!(ask(Request::Restart(order(BOOT, 1))), Answer::Refused);
        assert_eq!(ask(Request::Update(order(BOOT, 2))), Answer::Refused);
        *works.borrow_mut() = true;
        assert_eq!(ask(Request::Update(order(BOOT, 2))), Answer::Accepted);
        assert_eq!(ask(Request::Restart(order(BOOT, 1))), Answer::Accepted);
    }

    #[test]
    fn a_system_without_an_updater_refuses_an_update() {
        let root = machine();
        let boundary = Boundary {
            root: root.path(),
            start: |_| panic!("nothing may start"),
        };
        assert_eq!(
            boundary.answer(Request::Update(order(BOOT, 1))).unwrap(),
            Answer::Unsupported
        );
    }
}
