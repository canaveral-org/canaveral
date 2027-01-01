//! The part of Canaveral OS that has the rights that the daemon lacks.
//!
//! systemd starts one process for each connection, with the connection as its
//! standard input, and ends it after a few seconds. The process takes one
//! request from the fixed list, reads files with fixed names, and starts
//! units with fixed names. Nothing that the caller sends reaches a path or the
//! name of a unit that it starts. The one text that reaches a command line is
//! the name of the service whose log is read, which can only be such a name.

use super::{
    Answer, GO_BACK, GoBack, HARDWARE, Health, HealthState, Hours, Install, LOG, NETWORK, Order,
    REQUEST_BYTES, RESTART, RESTART_SERVICE, RUNTIMES, Request, SERVICES, SHUT_DOWN, SOCKET,
    ServiceOrder, System, Track, UPDATE, UPDATE_SETTINGS, UpdateSettings, Updates,
    details::{LogRequest, Service},
    look,
    network::Network,
    plain, runtimes,
};
use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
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
const SHUT_DOWN_UNIT: &str = "canaveral-os-shut-down.timer";
/// The services that can be restarted, and what does that after a moment. The
/// rest needs a restart of the machine, or does its work only once.
const SERVICE_UNITS: &[(&str, &str)] = &[
    (
        "canaveral-core.service",
        "canaveral-os-restart-service@canaveral-core.timer",
    ),
    (
        "systemd-networkd.service",
        "canaveral-os-restart-service@systemd-networkd.timer",
    ),
    (
        "systemd-resolved.service",
        "canaveral-os-restart-service@systemd-resolved.timer",
    ),
    (
        "systemd-timesyncd.service",
        "canaveral-os-restart-service@systemd-timesyncd.timer",
    ),
];
/// Present in a version of the system that has those two.
const SHUT_DOWN_FILE: &str = "usr/lib/systemd/system/canaveral-os-shut-down.timer";
const SERVICE_FILE: &str = "usr/lib/systemd/system/canaveral-os-restart-service@.timer";
/// Looks for a new version and installs it, whatever the install rule says.
const UPDATE_UNIT: &str = "canaveral-os-update-now.service";
/// Looks for a new version, and installs it when the settings allow.
const LOOK_UNIT: &str = "canaveral-os-update.service";
/// Starts the previous version again, and skips the present one from then on.
const GO_BACK_UNIT: &str = "canaveral-os-go-back.service";
/// Fetches what is chosen, and restarts the machine when that changes something.
const RUNTIMES_UNIT: &str = "canaveral-os-runtimes.service";
/// Present in a version of the system that has those.
const RUNTIMES_FILE: &str = "usr/lib/canaveral-os/runtimes";
/// The accepted choices of this start, one operation on each line, so that a
/// repeated request does not bring back what somebody replaced since.
const RUNTIMES_ACCEPTED: &str = "run/canaveral-os/runtimes-accepted";
/// More than one late request can be about.
const RUNTIMES_REMEMBERED: usize = 100;
/// The chosen runtimes, one id on each line.
const RUNTIMES_CHOICE: &str = "var/lib/canaveral-os/runtimes.conf";
/// The executor holds it while work starts, until the work shows in its group.
const RUNTIMES_STARTS: &str = "var/lib/canaveral-os/runtimes.starts";
/// Says that somebody chose, also when it was the same again. The system takes it
/// away when each of its versions knows.
const RUNTIMES_AGAIN: &str = "var/lib/canaveral-os/runtimes.again";
/// What the system says about them, with the description of each one.
const RUNTIMES_REPORT: &str = "run/canaveral-os/runtimes.json";
const RUNTIMES_REPORT_BYTES: u64 = 128 * 1024;
/// Where the part of the system listens that changes the network.
const NETWORK_SOCKET: &str = "run/canaveral-os/network.sock";
/// What the updater and the health check of the system write.
const UPDATES: &str = "run/canaveral-os/update.json";
const HEALTH: &str = "run/canaveral-os/health.json";
/// The choices for updates, as lines of NAME=VALUE. The updater reads them. It
/// has lines of its own there, which stay.
const SETTINGS: &str = "var/lib/canaveral-os/update.conf";
/// Whoever changes the choices holds this lock. The updater removes one of them.
const SETTINGS_LOCK: &str = "run/canaveral-os/update-settings.lock";
/// Holds the operation that asked for a restart. It goes away with the
/// restart, because it is in memory.
const RESTARTS: &str = "run/canaveral-os/restart";
/// Whoever asks for a restart or a shutdown holds it until that is on its way.
const RESTART_LOCK: &str = "run/canaveral-os/restart.lock";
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
            // One that still fetches an earlier choice would not start again. To
            // stop it halfway does no harm.
            let verb = if unit == RUNTIMES_UNIT {
                "restart"
            } else {
                "start"
            };
            Command::new("/usr/bin/systemctl")
                .args([verb, "--no-block", unit])
                .env_clear()
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        },
        read: |program: &'static str, arguments: &[&str]| {
            let output = Command::new(Path::new("/usr/bin").join(program))
                .args(arguments)
                .env_clear()
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::inherit())
                .output()?;
            if !output.status.success() {
                return Err(io::Error::other(format!("{program} failed")));
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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

/// What the part of the system for the network answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Said {
    Network(Network),
    Accepted,
    Changed,
    Busy,
}

struct Boundary<'a, Start, Read> {
    root: &'a Path,
    start: Start,
    /// Runs a program that only looks, and returns what it says.
    read: Read,
}

impl<Start, Read> Boundary<'_, Start, Read>
where
    Start: Fn(&'static str) -> bool,
    Read: Fn(&'static str, &[&str]) -> io::Result<String>,
{
    fn answer(&self, request: Request) -> io::Result<Answer> {
        Ok(match request {
            Request::Status {} => Answer::Status(Box::new(self.status()?)),
            Request::Restart(order) => self.stop(order, RESTART_UNIT)?,
            Request::Update(order) => self.update(order)?,
            Request::UpdateSettings(settings) => self.update_settings(&settings)?,
            Request::GoBack(order) => self.go_back(&order)?,
            Request::ChooseRuntimes(choice) => self.choose_runtimes(&choice)?,
            Request::ShutDown(order) => self.stop(order, SHUT_DOWN_UNIT)?,
            Request::RestartService(order) => self.restart_service(&order)?,
            Request::Services {} => {
                // The pattern leaves out a service that is stopped.
                let mut names: Vec<_> = SERVICE_UNITS.iter().map(|(name, _)| *name).collect();
                names.push("*.service");
                Answer::Services(self.services(&names)?)
            }
            Request::Log(wanted) => self.log(&wanted)?,
            Request::Hardware {} => {
                // The rest matters most when the network service is the problem.
                let networks = (self.read)("networkctl", &["--json=short", "list"])
                    .and_then(|output| Ok(look::networks(&output)?))
                    .unwrap_or_else(|error| {
                        let _ = writeln!(
                            io::stderr(),
                            "canaverald: cannot read the network ports: {error}"
                        );
                        Vec::new()
                    });
                let space = nix::sys::statvfs::statvfs(&self.path("var"))?;
                let bytes = |blocks: u64| blocks * space.fragment_size();
                Answer::Hardware(Box::new(look::hardware(
                    self.root,
                    networks,
                    (bytes(space.blocks()), bytes(space.blocks_available())),
                )))
            }
            Request::Network {} => self.network(&json!({ "do": "look" }))?,
            Request::TryNetwork(new) => {
                if new.boot_id != self.boot_id()? {
                    Answer::Changed
                } else if self.restart_asked()?.is_some() {
                    Answer::Busy
                } else if new.settings.as_ref().is_some_and(|new| !new.valid()) {
                    return Err(io::ErrorKind::InvalidInput.into());
                } else {
                    let settings = &new.settings;
                    self.network(
                        &json!({ "do": "try", "id": new.operation_id, "settings": settings }),
                    )?
                }
            }
            Request::KeepNetwork(kept) => {
                self.network(&json!({ "do": "keep", "id": kept.change_id }))?
            }
        })
    }

    /// Hands a request to the part of the system that changes the network. It
    /// answers at once, and goes on after that.
    fn network(&self, request: &Value) -> io::Result<Answer> {
        let socket = self.path(NETWORK_SOCKET);
        if !socket.try_exists()? {
            return Ok(Answer::Unsupported);
        }
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        stream.write_all(format!("{request}\n").as_bytes())?;
        let mut line = Vec::new();
        BufReader::new((&stream).take(FILE_BYTES)).read_until(b'\n', &mut line)?;
        Ok(match serde_json::from_slice(&line)? {
            Said::Network(network) => Answer::Network(Box::new(network)),
            Said::Accepted => Answer::Accepted,
            Said::Changed => Answer::Changed,
            Said::Busy => Answer::Busy,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn text(&self, name: &str) -> io::Result<String> {
        self.text_up_to(name, FILE_BYTES)
    }

    fn text_up_to(&self, name: &str, bytes: u64) -> io::Result<String> {
        let mut text = String::new();
        fs::File::open(self.path(name))?
            .take(bytes)
            .read_to_string(&mut text)?;
        Ok(text)
    }

    fn text_if_there(&self, name: &str, bytes: u64) -> io::Result<Option<String>> {
        match self.text_up_to(name, bytes) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        }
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
                    night_hours: self.night_hours(),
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
                    night_hours: None,
                    state: "failed".into(),
                    message: Some("the report of the updater could not be read".into()),
                    checked_at: None,
                    previous_version: None,
                    pending_version: None,
                    on_trial: None,
                },
            }
        });
        let runtimes = self.has_runtimes().then(|| {
            self.runtimes().unwrap_or_else(|error| {
                let _ = writeln!(
                    io::stderr(),
                    "canaverald: cannot read the runtimes: {error}"
                );
                Vec::new()
            })
        });
        Ok(System {
            name: "Canaveral OS".into(),
            version: plain(version, 64),
            boot_id: self.boot_id()?,
            health,
            restarting: self.restart_asked()?.is_some(),
            actions: [RESTART, SERVICES, LOG, HARDWARE]
                .into_iter()
                .chain(self.path(SHUT_DOWN_FILE).exists().then_some(SHUT_DOWN))
                .chain(self.path(SERVICE_FILE).exists().then_some(RESTART_SERVICE))
                .chain(self.path(NETWORK_SOCKET).exists().then_some(NETWORK))
                .chain(
                    updates
                        .iter()
                        .flat_map(|_| [UPDATE, UPDATE_SETTINGS, GO_BACK]),
                )
                .chain(runtimes.iter().map(|_| RUNTIMES))
                .map(Into::into)
                .collect(),
            updates,
            runtimes,
        })
    }

    /// The operation whose restart is on its way.
    fn restart_asked(&self) -> io::Result<Option<String>> {
        let age = match fs::metadata(self.path(RESTARTS)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            found => found?.modified()?.elapsed().unwrap_or_default(),
        };
        if age > RESTART_WAIT {
            return Ok(None);
        }
        self.text(RESTARTS).map(Some)
    }

    /// Services by a fixed name or pattern.
    fn services(&self, which: &[&'static str]) -> io::Result<Vec<Service>> {
        const FIELDS: &str = "--property=Id,Description,LoadState,ActiveState,Result,ActiveEnterTimestamp,InvocationID";
        let arguments = [&["show", "--timestamp=unix", FIELDS][..], which].concat();
        let output = (self.read)("systemctl", &arguments)?;
        Ok(look::services(&output, |name| {
            self.path(SERVICE_FILE).exists()
                && SERVICE_UNITS.iter().any(|(service, _)| *service == name)
        }))
    }

    fn restart_service(&self, order: &ServiceOrder) -> io::Result<Answer> {
        let known = SERVICE_UNITS
            .iter()
            .find(|(service, _)| *service == order.service);
        let Some((service, unit)) = known.filter(|_| self.path(SERVICE_FILE).exists()) else {
            return Ok(Answer::Unsupported);
        };
        let Some(present) = self.services(&[*service])?.pop() else {
            return Ok(Answer::Unsupported);
        };
        if present.start_id != order.start_id {
            return Ok(Answer::Changed);
        }
        if self.restart_asked()?.is_some() {
            return Ok(Answer::Busy);
        }
        // Starting the timer while it runs does nothing.
        Ok(if (self.start)(unit) {
            Answer::Accepted
        } else {
            Answer::Refused
        })
    }

    fn log(&self, wanted: &LogRequest) -> io::Result<Answer> {
        if !wanted.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let lines = format!("--lines={}", wanted.lines);
        let unit = wanted.service.as_ref().map(|name| format!("--unit={name}"));
        let mut arguments = vec![
            "--boot",
            "--quiet",
            "--no-pager",
            "--output=json",
            "--output-fields=MESSAGE,PRIORITY,SYSLOG_IDENTIFIER,_SYSTEMD_UNIT",
            &lines,
        ];
        arguments.extend(unit.as_deref());
        Ok(Answer::Log(look::log(&(self.read)(
            "journalctl",
            &arguments,
        )?)))
    }

    /// Restarts the machine or shuts it down.
    fn stop(&self, order: Order, unit: &'static str) -> io::Result<Answer> {
        if order.boot_id != self.boot_id()? {
            return Ok(Answer::Changed);
        }
        let operation = order.operation_id.to_string();
        // The system asks for a restart by itself with this lock.
        let lock = fs::File::create(self.path(RESTART_LOCK))?;
        lock.lock()?;
        if let Some(asked) = self.restart_asked()? {
            return Ok(if asked == operation {
                Answer::Accepted
            } else {
                Answer::Busy
            });
        }
        // One that did not happen can still be there.
        fs::write(self.path(RESTARTS), &operation)?;
        if (self.start)(unit) {
            return Ok(Answer::Accepted);
        }
        fs::remove_file(self.path(RESTARTS))?;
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

    /// The hours that were chosen, when the machine installs at night.
    fn night_hours(&self) -> Option<Hours> {
        let settings = self.text(SETTINGS).ok()?;
        let line = settings
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix("night="))?;
        let (from, to) = line.split_once('-')?;
        let hours = Hours {
            from: from.parse().ok()?,
            to: to.parse().ok()?,
        };
        hours.valid().then_some(hours)
    }

    fn update_settings(&self, new: &UpdateSettings) -> io::Result<Answer> {
        if new.boot_id != self.boot_id()? {
            return Ok(Answer::Changed);
        }
        if !self.path(UPDATES).try_exists()? {
            return Ok(Answer::Unsupported);
        }
        if !new.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let lock = fs::File::create(self.path(SETTINGS_LOCK))?;
        lock.lock()?;
        let old = match self.text(SETTINGS) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            read => read?,
        };
        let mut text = String::new();
        for line in old.lines() {
            let name = line.split('=').next().unwrap_or_default();
            if !["track", "install", "night", "older"].contains(&name) {
                text.push_str(line);
                text.push('\n');
            }
        }
        // Only these words get into the file.
        text.push_str(match new.track {
            Track::None => "",
            Track::Dev => "track=dev\n",
            Track::Nightly => "track=nightly\n",
            Track::Stable => "track=stable\n",
        });
        text.push_str(match new.install {
            None => "",
            Some(Install::AtOnce) => "install=at-once\n",
            Some(Install::Night) => "install=night\n",
            Some(Install::Approval) => "install=approval\n",
        });
        if let Some(hours) = new.night_hours {
            text.push_str(&hours_line(hours));
        }
        if new.take_older {
            text.push_str("older=yes\n");
        }
        self.replace(SETTINGS, &text)?;
        // The machine follows them from now on. This only makes it look soon,
        // and the updater looks by itself later.
        (self.start)(LOOK_UNIT);
        Ok(Answer::Accepted)
    }

    /// A system that runs from memory has no runtimes.
    fn has_runtimes(&self) -> bool {
        self.path(RUNTIMES_FILE).exists()
            && !self
                .text("proc/cmdline")
                .unwrap_or_default()
                .split_whitespace()
                .any(|word| word.starts_with("canaveral.state="))
    }

    fn runtimes(&self) -> io::Result<Vec<runtimes::Runtime>> {
        let report = self.text_if_there(RUNTIMES_REPORT, RUNTIMES_REPORT_BYTES)?;
        let choice = self.text_if_there(RUNTIMES_CHOICE, FILE_BYTES)?;
        let memory = self.text("proc/meminfo").unwrap_or_default();
        let memory = memory
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))
            .and_then(|rest| rest.trim().strip_suffix(" kB")?.parse::<u64>().ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        let space = nix::sys::statvfs::statvfs(&self.path("var"))?;
        let has = runtimes::Has {
            // The kernel has this on a machine where it can run guests.
            virtualization: self.path("sys/class/misc/kvm").exists(),
            memory: memory / 1024,
            disk: space.blocks_available() * space.fragment_size() / (1 << 20),
            images: self
                .path("var/lib/canaveral-containers/cache.ext4")
                .exists(),
        };
        Ok(runtimes::read(
            report.as_deref().unwrap_or(r#"{"runtimes":[]}"#),
            choice.as_deref(),
            has,
        )?)
    }

    fn choose_runtimes(&self, new: &runtimes::Choice) -> io::Result<Answer> {
        if new.boot_id != self.boot_id()? {
            return Ok(Answer::Changed);
        }
        if !self.has_runtimes() {
            return Ok(Answer::Unsupported);
        }
        if !new.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let lock = fs::File::create(self.path(SETTINGS_LOCK))?;
        lock.lock()?;
        let accepted = self
            .text_if_there(RUNTIMES_ACCEPTED, FILE_BYTES)?
            .unwrap_or_default();
        let mut accepted: Vec<_> = accepted.lines().map(str::to_owned).collect();
        let operation = new.operation_id.to_string();
        if accepted.contains(&operation) {
            return Ok(Answer::Accepted);
        }
        if self.restart_asked()?.is_some() {
            return Ok(Answer::Busy);
        }
        let known = self.runtimes()?;
        let old = self.text_if_there(RUNTIMES_CHOICE, FILE_BYTES)?;
        // More than this reads would be lost.
        if old
            .as_ref()
            .is_some_and(|old| old.len() as u64 >= FILE_BYTES)
        {
            return Ok(Answer::Refused);
        }
        match runtimes::is_chosen(&new.replaces, old.as_deref(), &known) {
            Some(true) => {}
            Some(false) => return Ok(Answer::Changed),
            None => return Ok(Answer::Refused),
        }
        for id in &new.runtimes {
            let Some(runtime) = known.iter().find(|runtime| runtime.id == *id) else {
                return Ok(Answer::Unsuitable(format!(
                    "{id}: The version that runs on this machine does not offer it."
                )));
            };
            // One that stays can be what somebody repairs the machine for.
            if let Some(why) = runtime.unavailable.as_ref().filter(|_| !runtime.chosen) {
                let title = runtime.title.as_ref().unwrap_or(id);
                return Ok(Answer::Unsuitable(format!("{title}: {why}")));
            }
        }
        // Also one that stops only at the restart that somebody put off.
        let goes = |runtime: &&runtimes::Runtime| {
            !new.runtimes.contains(&runtime.id) && (runtime.chosen || runtime.state == "active")
        };
        // Held until the new choice is written, which the executor reads.
        let starts = fs::File::create(self.path(RUNTIMES_STARTS))?;
        if known.iter().any(|runtime| goes(&runtime)) {
            match starts.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => {
                    return Ok(Answer::InUse(
                        "Work starts on this machine right now. Drain the machine first.".into(),
                    ));
                }
                Err(fs::TryLockError::Error(error)) => return Err(error),
            }
        }
        for runtime in known.iter().filter(goes) {
            if let Some(what) = runtimes::populated(self.root, &runtime.id) {
                let title = runtime.title.as_ref().unwrap_or(&runtime.id);
                return Ok(Answer::InUse(format!(
                    "{title}: {what} still runs on this machine. Drain the machine first."
                )));
            }
        }
        // An empty file is what a power cut leaves. An empty line means none.
        let text = new.runtimes.join("\n") + "\n";
        // An accepted choice before this one can still need it.
        let noted = self.path(RUNTIMES_AGAIN).exists();
        // In this order, so that the note is never about the old choice.
        self.replace(RUNTIMES_CHOICE, &text)?;
        if self.replace(RUNTIMES_AGAIN, "").is_ok() && (self.start)(RUNTIMES_UNIT) {
            accepted.push(operation);
            let first = accepted.len().saturating_sub(RUNTIMES_REMEMBERED);
            self.replace(RUNTIMES_ACCEPTED, &(accepted[first..].join("\n") + "\n"))?;
            return Ok(Answer::Accepted);
        }
        if !noted {
            self.remove(RUNTIMES_AGAIN)?;
        }
        match old {
            Some(old) => self.replace(RUNTIMES_CHOICE, &old)?,
            None => self.remove(RUNTIMES_CHOICE)?,
        }
        Ok(Answer::Refused)
    }

    /// Takes a file away, if it is there, also from the disk.
    fn remove(&self, name: &str) -> io::Result<()> {
        let path = self.path(name);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => fs::File::open(path.parent().unwrap_or(self.root))?.sync_all(),
        }
    }

    /// Replaces a file in one step, so that a power cut leaves the old or the
    /// new one.
    fn replace(&self, name: &str, text: &str) -> io::Result<()> {
        let path = self.path(name);
        let new = path.with_extension(format!("{}.new", std::process::id()));
        let written = (|| {
            let mut file = fs::File::create(&new)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&new, &path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&new);
        }
        written?;
        fs::File::open(path.parent().unwrap_or(self.root))?.sync_all()
    }

    fn go_back(&self, order: &GoBack) -> io::Result<Answer> {
        if order.boot_id != self.boot_id()? {
            return Ok(Answer::Changed);
        }
        let Some(updates) = self.report::<Updates>(UPDATES) else {
            return Ok(Answer::Unsupported);
        };
        if self.restart_asked()?.is_some() {
            return Ok(Answer::Busy);
        }
        // It only compares the version. The updater finds the files itself.
        if updates?.previous_version.as_deref() != Some(order.version.as_str()) {
            return Ok(Answer::Changed);
        }
        Ok(if (self.start)(GO_BACK_UNIT) {
            Answer::Accepted
        } else {
            Answer::Refused
        })
    }
}

/// The line for hours, as the updater reads it.
fn hours_line(hours: Hours) -> String {
    format!("night={:02}-{:02}\n", hours.from, hours.to)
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

    fn nothing_read(program: &'static str, _: &[&str]) -> io::Result<String> {
        panic!("{program} is not needed for this")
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
        fs::create_dir_all(root.path().join("var/lib/canaveral-os")).unwrap();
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
            read: nothing_read,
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
        assert_eq!(first.actions, [RESTART, SERVICES, LOG, HARDWARE]);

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
        fs::write(root.path().join(SETTINGS), "night=03-05\nnight=22-04\n").unwrap();
        let second = status();
        assert!(second.valid());
        assert_eq!(
            second.actions[4..],
            [UPDATE, UPDATE_SETTINGS, GO_BACK].map(String::from)
        );
        assert_eq!(second.health.state, HealthState::Failed);
        let updates = second.updates.unwrap();
        assert_eq!(updates.pending_version.as_deref(), Some("13"));
        assert_eq!(updates.checked_at, Some(5));
        assert_eq!(updates.night_hours, Some(Hours { from: 22, to: 4 }));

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
            read: nothing_read,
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
            .open(root.path().join(RESTARTS))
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
            read: nothing_read,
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
    fn new_settings_replace_the_old_ones_and_nothing_else() {
        let root = machine();
        fs::write(root.path().join(UPDATES), r#"{"state":"idle"}"#).unwrap();
        let started = RefCell::new(Vec::new());
        let boundary = Boundary {
            root: root.path(),
            read: nothing_read,
            start: |unit| {
                started.borrow_mut().push(unit);
                false
            },
        };
        let file = root.path().join(SETTINGS);
        let set = |boot, track, install, night_hours, take_older| {
            let settings = UpdateSettings {
                boot_id: boot,
                operation_id: Uuid::from_u128(1),
                track,
                install,
                night_hours,
                take_older,
            };
            boundary.answer(Request::UpdateSettings(settings))
        };
        let hours = Some(Hours { from: 2, to: 5 });
        let night = Some(Install::Night);
        assert_eq!(
            set(BOOT, Track::Stable, night, hours, true).unwrap(),
            Answer::Accepted
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "track=stable\ninstall=night\nnight=02-05\nolder=yes\n"
        );
        assert_eq!(*started.borrow(), [LOOK_UNIT]);

        // What only the updater knows stays.
        fs::write(
            &file,
            "source=https://example.test\ntrack=dev\nrestart=no\n",
        )
        .unwrap();
        let other = Uuid::from_u128(2);
        assert_eq!(
            set(other, Track::None, None, None, false).unwrap(),
            Answer::Changed
        );
        assert!(set(BOOT, Track::Stable, None, hours, false).is_err());
        assert!(fs::read_to_string(&file).unwrap().contains("track=dev"));
        assert_eq!(
            set(BOOT, Track::None, None, None, false).unwrap(),
            Answer::Accepted
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "source=https://example.test\nrestart=no\n"
        );
        let left = fs::read_dir(file.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1);
    }

    #[test]
    fn a_choice_of_runtimes_replaces_the_last_one_when_the_machine_can_have_it() {
        let root = machine();
        let write = |name: &str, text: &str| {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let works = RefCell::new(true);
        let started = RefCell::new(Vec::new());
        let boundary = Boundary {
            root: root.path(),
            read: nothing_read,
            start: |unit| {
                started.borrow_mut().push(unit);
                *works.borrow()
            },
        };
        let chosen = || -> Vec<String> {
            let known = boundary.status().unwrap().runtimes.unwrap_or_default();
            let chosen = known.into_iter().filter(|runtime| runtime.chosen);
            chosen.map(|runtime| runtime.id).collect()
        };
        let operation = std::cell::Cell::new(0);
        let replace = |boot, replaces, ids: &[&str]| {
            operation.set(operation.get() + 1);
            boundary.answer(Request::ChooseRuntimes(runtimes::Choice {
                boot_id: boot,
                operation_id: Uuid::from_u128(operation.get()),
                replaces,
                runtimes: ids.iter().map(|&id| id.into()).collect(),
            }))
        };
        let choose = |boot, ids: &[&str]| replace(boot, chosen(), ids);
        let file = || fs::read_to_string(root.path().join(RUNTIMES_CHOICE)).ok();
        assert_eq!(choose(BOOT, &[]).unwrap(), Answer::Unsupported);
        assert_eq!(boundary.status().unwrap().runtimes, None);

        write(RUNTIMES_FILE, "");
        write(
            "proc/meminfo",
            "MemTotal:        4096000 kB\nMemFree: 1 kB\n",
        );
        // Nothing is known before the machine looked at what its release offers.
        assert_eq!(boundary.status().unwrap().runtimes, Some(Vec::new()));
        write(
            RUNTIMES_REPORT,
            r#"{"schema":1,"runtimes":[
                {"id":"containers","state":"available","description":{"title":"Containers","needs":{"memoryMiB":512}}},
                {"id":"vms","state":"available","description":{"title":"Virtual machines","needs":{"virtualization":true}}}]}"#,
        );
        let status = boundary.status().unwrap();
        assert!(status.valid());
        assert!(status.actions.iter().any(|action| action == RUNTIMES));
        assert!(choose(BOOT, &["a\nb"]).is_err());
        assert_eq!(choose(Uuid::from_u128(2), &[]).unwrap(), Answer::Changed);
        let Answer::Unsuitable(why) = choose(BOOT, &["gpu"]).unwrap() else {
            panic!("a machine takes what its release does not offer");
        };
        assert!(why.starts_with("gpu: "));
        let Answer::Unsuitable(why) = choose(BOOT, &["containers", "vms"]).unwrap() else {
            panic!("a machine without virtualization takes virtual machines");
        };
        assert!(why.starts_with("Virtual machines: It needs hardware virtualization."));
        *works.borrow_mut() = false;
        assert_eq!(choose(BOOT, &["containers"]).unwrap(), Answer::Refused);
        assert_eq!(file(), None);
        let again = root.path().join(RUNTIMES_AGAIN);
        assert!(!again.exists());
        *works.borrow_mut() = true;
        fs::create_dir_all(root.path().join("sys/class/misc/kvm")).unwrap();
        started.borrow_mut().clear();
        assert_eq!(
            choose(BOOT, &["containers", "vms"]).unwrap(),
            Answer::Accepted
        );
        assert_eq!(file().unwrap(), "containers\nvms\n");
        assert!(again.exists());
        *works.borrow_mut() = false;
        assert_eq!(choose(BOOT, &["containers"]).unwrap(), Answer::Refused);
        assert!(again.exists());
        *works.borrow_mut() = true;
        started.borrow_mut().pop();
        // A note that cannot be written takes the choice back too.
        fs::remove_file(&again).unwrap();
        fs::create_dir(&again).unwrap();
        assert_eq!(choose(BOOT, &["containers"]).unwrap(), Answer::Refused);
        assert_eq!(file().unwrap(), "containers\nvms\n");
        fs::remove_dir(&again).unwrap();
        assert_eq!(*started.borrow(), [RUNTIMES_UNIT]);
        let chosen = boundary.status().unwrap().runtimes.unwrap();
        assert!(chosen.iter().all(|runtime| runtime.chosen));

        // Somebody who saw another choice does not undo this one.
        for seen in [&[][..], &["containers"], &["containers", "gpu"]] {
            let seen = seen.iter().map(|&id| id.into()).collect();
            assert_eq!(
                replace(BOOT, seen, &["containers"]).unwrap(),
                Answer::Changed
            );
        }
        assert_eq!(file().unwrap(), "containers\nvms\n");
        let long = "containers\nvms\n".to_owned() + &"\n".repeat(FILE_BYTES as usize) + "late\n";
        write(RUNTIMES_CHOICE, &long);
        assert_eq!(choose(BOOT, &["containers"]).unwrap(), Answer::Refused);
        write(RUNTIMES_CHOICE, "containers\nvms\n");

        // One that is chosen can stay while somebody repairs the machine for it.
        let kvm = root.path().join("sys/class/misc/kvm");
        fs::remove_dir(&kvm).unwrap();
        let known = boundary.status().unwrap().runtimes.unwrap();
        assert!(known[1].chosen && known[1].unavailable.is_some());
        assert_eq!(
            choose(BOOT, &["containers", "vms"]).unwrap(),
            Answer::Accepted
        );
        fs::create_dir_all(&kvm).unwrap();

        // What still runs something stays, and the other one can go.
        let guests = "sys/fs/cgroup/canaveral.slice/canaveral-vm.slice/cgroup.events";
        write(guests, "populated 1\nfrozen 0\n");
        let Answer::InUse(why) = choose(BOOT, &["containers"]).unwrap() else {
            panic!("a virtual machine lost what it runs in");
        };
        assert!(why.contains("A virtual machine still runs"), "{why}");
        assert_eq!(choose(BOOT, &["vms"]).unwrap(), Answer::Accepted);
        write(guests, "populated 0\nfrozen 0\n");
        // Work that starts does not show there yet. A start does not stop a
        // choice that takes nothing out.
        let starts = fs::File::create(root.path().join(RUNTIMES_STARTS)).unwrap();
        starts.lock_shared().unwrap();
        let Answer::InUse(why) = choose(BOOT, &[]).unwrap() else {
            panic!("a start lost its runtime");
        };
        assert!(why.contains("Work starts"), "{why}");
        assert_eq!(choose(BOOT, &["vms"]).unwrap(), Answer::Accepted);
        drop(starts);
        assert_eq!(choose(BOOT, &[]).unwrap(), Answer::Accepted);
        // An empty file would keep what was chosen.
        assert_eq!(file().unwrap(), "\n");

        // A late repeat does not bring back what was replaced since.
        let before = operation.get();
        assert_eq!(choose(BOOT, &["containers"]).unwrap(), Answer::Accepted);
        assert_eq!(choose(BOOT, &[]).unwrap(), Answer::Accepted);
        started.borrow_mut().clear();
        operation.set(before);
        assert_eq!(choose(BOOT, &["containers"]).unwrap(), Answer::Accepted);
        assert_eq!(file().unwrap(), "\n");
        assert!(started.borrow().is_empty());
        operation.set(before + 2);

        fs::write(root.path().join(RESTARTS), "").unwrap();
        assert_eq!(choose(BOOT, &["vms"]).unwrap(), Answer::Busy);
        // The accepted one still says so while its own restart is near.
        operation.set(before);
        assert_eq!(choose(BOOT, &["containers"]).unwrap(), Answer::Accepted);
        write("proc/cmdline", "ro canaveral.state=disk\n");
        assert_eq!(boundary.status().unwrap().runtimes, None);
    }

    #[test]
    fn going_back_names_the_version_that_was_seen() {
        let root = machine();
        let started = RefCell::new(Vec::new());
        let boundary = Boundary {
            root: root.path(),
            read: nothing_read,
            start: |unit| {
                started.borrow_mut().push(unit);
                true
            },
        };
        let go_back = |boot, version: &str| {
            let order = GoBack {
                boot_id: boot,
                operation_id: Uuid::from_u128(1),
                version: version.into(),
            };
            boundary.answer(Request::GoBack(order)).unwrap()
        };
        assert_eq!(go_back(BOOT, "11"), Answer::Unsupported);
        fs::write(root.path().join(UPDATES), r#"{"state":"idle"}"#).unwrap();
        assert_eq!(go_back(BOOT, "11"), Answer::Changed);
        let report = r#"{"state":"idle","previousVersion":"11"}"#;
        fs::write(root.path().join(UPDATES), report).unwrap();
        assert_eq!(go_back(BOOT, "10"), Answer::Changed);
        assert_eq!(go_back(Uuid::from_u128(2), "11"), Answer::Changed);
        assert!(started.borrow().is_empty());
        assert_eq!(go_back(BOOT, "11"), Answer::Accepted);
        assert_eq!(*started.borrow(), [GO_BACK_UNIT]);
        fs::write(root.path().join(RESTARTS), "").unwrap();
        assert_eq!(go_back(BOOT, "11"), Answer::Busy);
    }

    #[test]
    fn a_system_without_an_updater_refuses_an_update() {
        let root = machine();
        let boundary = Boundary {
            root: root.path(),
            read: nothing_read,
            start: |_| panic!("nothing may start"),
        };
        assert_eq!(
            boundary.answer(Request::Update(order(BOOT, 1))).unwrap(),
            Answer::Unsupported
        );
    }

    #[test]
    fn the_list_has_a_stopped_service_that_can_be_started() {
        let root = machine();
        let file = root.path().join(SERVICE_FILE);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "").unwrap();
        let boundary = Boundary {
            root: root.path(),
            start: |_| false,
            // As systemd does: a pattern finds only what is in memory, and
            // something can be there twice.
            read: |_: &'static str, arguments: &[&str]| {
                let state = |name: &str, state: &str| {
                    format!("Id={name}\nLoadState=loaded\nActiveState={state}\n\n")
                };
                let mut output = String::new();
                for name in &arguments[3..] {
                    output += &match *name {
                        "*.service" => {
                            state("dbus.service", "active")
                                + &state("systemd-networkd.service", "active")
                        }
                        "systemd-networkd.service" => state(name, "active"),
                        name => state(name, "inactive"),
                    };
                }
                Ok(output)
            },
        };
        let Answer::Services(found) = boundary.answer(Request::Services {}).unwrap() else {
            panic!("no services");
        };
        let found: Vec<_> = found.iter().map(|s| (&*s.name, &*s.state)).collect();
        assert_eq!(
            found,
            [
                ("canaveral-core.service", "inactive"),
                ("systemd-networkd.service", "active"),
                ("systemd-resolved.service", "inactive"),
                ("systemd-timesyncd.service", "inactive"),
                ("dbus.service", "active"),
            ]
        );
    }

    #[test]
    fn a_service_from_the_list_restarts_once_for_the_start_that_was_seen() {
        let root = machine();
        let started = RefCell::new(Vec::new());
        let boundary = Boundary {
            root: root.path(),
            start: |unit| {
                started.borrow_mut().push(unit);
                true
            },
            read: |program: &'static str, arguments: &[&str]| {
                assert_eq!((program, arguments[0]), ("systemctl", "show"));
                let name = arguments.last().unwrap();
                Ok(format!(
                    "Id={name}\nLoadState=loaded\nActiveState=active\nInvocationID=aa\n"
                ))
            },
        };
        let restart = |service: &str, start: &str| {
            let order = ServiceOrder {
                operation_id: Uuid::from_u128(1),
                service: service.into(),
                start_id: Some(start.into()),
            };
            boundary.answer(Request::RestartService(order)).unwrap()
        };
        let core = "canaveral-core.service";
        assert_eq!(restart(core, "aa"), Answer::Unsupported);
        let file = root.path().join(SERVICE_FILE);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "").unwrap();
        assert_eq!(restart("ssh.service", "aa"), Answer::Unsupported);
        assert_eq!(restart(core, "bb"), Answer::Changed);
        assert!(started.borrow().is_empty());
        assert_eq!(restart(core, "aa"), Answer::Accepted);
        assert_eq!(
            *started.borrow(),
            ["canaveral-os-restart-service@canaveral-core.timer"]
        );
        fs::write(root.path().join(RESTARTS), "").unwrap();
        assert_eq!(restart(core, "aa"), Answer::Busy);
    }

    #[test]
    fn a_log_and_the_hardware_come_from_fixed_programs() {
        let root = machine();
        let ran = RefCell::new(Vec::new());
        let boundary = Boundary {
            root: root.path(),
            start: |_| panic!("looking starts nothing"),
            read: |program: &'static str, arguments: &[&str]| {
                ran.borrow_mut()
                    .push(format!("{program} {}", arguments.join(" ")));
                Ok("{}".into())
            },
        };
        let log = |service: Option<&str>| {
            boundary.answer(Request::Log(LogRequest {
                service: service.map(Into::into),
                lines: 7,
            }))
        };
        assert!(log(Some("--vacuum-size=1")).is_err());
        assert!(ran.borrow().is_empty());
        assert!(matches!(log(None).unwrap(), Answer::Log(_)));
        assert!(matches!(log(Some("a.service")).unwrap(), Answer::Log(_)));
        assert!(ran.borrow()[0].ends_with("--lines=7"));
        assert!(ran.borrow()[1].ends_with("--lines=7 --unit=a.service"));
        let Answer::Hardware(hardware) = boundary.answer(Request::Hardware {}).unwrap() else {
            panic!("other than the hardware was read");
        };
        assert!(hardware.valid() && hardware.space_bytes > 0);
        assert_eq!(ran.borrow()[2], "networkctl --json=short list");
        let without_networks = Boundary {
            root: root.path(),
            start: |_| panic!("looking starts nothing"),
            read: |_: &'static str, _: &[&str]| Err(io::ErrorKind::NotConnected.into()),
        };
        let Answer::Hardware(hardware) = without_networks.answer(Request::Hardware {}).unwrap()
        else {
            panic!("other than the hardware was read");
        };
        assert!(hardware.networks.is_empty() && hardware.space_bytes > 0);
    }

    #[test]
    fn network_settings_go_to_the_part_that_tries_them() {
        use super::super::network::{Keep, Settings, Try};
        use std::os::unix::net::UnixListener;
        let root = machine();
        let boundary = Boundary {
            root: root.path(),
            start: |_| panic!("nothing starts"),
            read: nothing_read,
        };
        let change = |boot_id, address: &str| {
            Request::TryNetwork(Try {
                boot_id,
                operation_id: Uuid::from_u128(9),
                settings: Some(Settings {
                    port: "52:54:00:12:34:56".into(),
                    address: Some(address.into()),
                    router: None,
                    name_servers: Vec::new(),
                }),
            })
        };
        let keep = Request::KeepNetwork(Keep {
            operation_id: Uuid::from_u128(10),
            change_id: Uuid::from_u128(9),
        });
        let right = "192.0.2.5/24";
        let answer = boundary.answer(change(BOOT, right)).unwrap();
        assert_eq!(answer, Answer::Unsupported);

        let listener = UnixListener::bind(root.path().join(NETWORK_SOCKET)).unwrap();
        // None of these reaches it.
        let other = boundary.answer(change(Uuid::from_u128(2), right)).unwrap();
        assert_eq!(other, Answer::Changed);
        assert!(boundary.answer(change(BOOT, "192.0.2.5")).is_err());
        let id = Uuid::from_u128(9);
        let network = json!({
            "settings": {"port": "52:54:00:12:34:56", "nameServers": []},
            "change": {"id": id, "state": "waiting"},
        });
        for (request, heard, said, expected) in [
            (
                Request::Network {},
                json!({"do": "look"}),
                json!({ "network": network }),
                Answer::Network(serde_json::from_value(network).unwrap()),
            ),
            (
                change(BOOT, right),
                json!({"do": "try", "id": id, "settings": {
                    "port": "52:54:00:12:34:56", "address": right,
                }}),
                json!("accepted"),
                Answer::Accepted,
            ),
            (
                keep,
                json!({"do": "keep", "id": id}),
                json!("changed"),
                Answer::Changed,
            ),
        ] {
            let answer = std::thread::scope(|scope| {
                scope.spawn(|| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut line = String::new();
                    BufReader::new(&stream).read_line(&mut line).unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), heard);
                    stream.write_all(format!("{said}\n").as_bytes()).unwrap();
                });
                boundary.answer(request).unwrap()
            });
            assert_eq!(answer, expected);
        }
        assert_eq!(boundary.status().unwrap().actions.last().unwrap(), NETWORK);
        fs::write(root.path().join(RESTARTS), "").unwrap();
        let answer = boundary.answer(change(BOOT, right)).unwrap();
        assert_eq!(answer, Answer::Busy);
    }

    #[test]
    fn a_machine_that_shuts_down_takes_no_restart() {
        let root = machine();
        let started = RefCell::new(Vec::new());
        let boundary = Boundary {
            root: root.path(),
            start: |unit| {
                started.borrow_mut().push(unit);
                true
            },
            read: nothing_read,
        };
        let shut_down = Request::ShutDown(order(BOOT, 1));
        assert_eq!(boundary.answer(shut_down).unwrap(), Answer::Accepted);
        let restart = Request::Restart(order(BOOT, 2));
        assert_eq!(boundary.answer(restart).unwrap(), Answer::Busy);
        assert_eq!(*started.borrow(), [SHUT_DOWN_UNIT]);
    }
}
