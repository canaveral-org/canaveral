//! The operating system of a machine: what it reports, and the few things an
//! operator can ask it to do.
//!
//! The daemon runs without rights, so it cannot change the machine. Canaveral
//! OS offers a socket that takes one request from a fixed list and answers it
//! (see `boundary`). The daemon of the machine carries its answers to the
//! control nodes and collects requests there, because nothing connects to a
//! machine. All of this lives in memory only.

#[cfg(target_os = "linux")]
mod boundary;
pub mod direct;
mod hub;

#[cfg(target_os = "linux")]
pub use boundary::serve as serve_boundary;
pub use hub::{CURRENT, Hub, Job, Outcome};

pub mod details;
#[cfg(any(target_os = "linux", test))]
mod look;
pub mod network;
pub mod runtimes;

use details::LogRequest;
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

/// Where Canaveral OS listens. Other systems do not have it.
pub const SOCKET: &str = "/run/canaveral-os/control.sock";
/// The longest request, and the longest answer.
pub const REQUEST_BYTES: usize = 4 * 1024;
pub const ANSWER_BYTES: usize = 256 * 1024;
/// Starting a unit does not wait for it, and looking takes a moment.
const ANSWER_WAIT: Duration = Duration::from_secs(3);
/// The longest call of a machine: it waits for a request, and then for its
/// system. The connection has to stay open for longer than this.
pub const LONGEST_CALL: Duration = hub::COLLECT_WAIT.saturating_add(ANSWER_WAIT);

/// Everything that can be asked of a machine. There is no request that names
/// a program, file or option. A service is only compared with those that the
/// machine lists.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "request",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Request {
    Status {},
    Restart(Order),
    Update(Order),
    UpdateSettings(UpdateSettings),
    GoBack(GoBack),
    ChooseRuntimes(runtimes::Choice),
    ShutDown(Order),
    RestartService(ServiceOrder),
    Services {},
    Log(LogRequest),
    Hardware {},
    Network {},
    TryNetwork(network::Try),
    KeepNetwork(network::Keep),
}

impl Request {
    /// Whether this only looks at the machine.
    pub fn looks(&self) -> bool {
        matches!(
            self,
            Self::Status {}
                | Self::Services {}
                | Self::Log(_)
                | Self::Hardware {}
                | Self::Network {}
        )
    }

    /// What a machine calls this in its report. `None` for what every machine
    /// with this socket knows.
    pub fn action(&self) -> Option<&'static str> {
        match self {
            Self::Status {} | Self::Restart(_) | Self::Update(_) => None,
            Self::UpdateSettings(_) => Some(UPDATE_SETTINGS),
            Self::GoBack(_) => Some(GO_BACK),
            Self::ChooseRuntimes(_) => Some(RUNTIMES),
            Self::ShutDown(_) => Some(SHUT_DOWN),
            Self::RestartService(_) => Some(RESTART_SERVICE),
            Self::Services {} => Some(SERVICES),
            Self::Log(_) => Some(LOG),
            Self::Hardware {} => Some(HARDWARE),
            Self::Network {} | Self::TryNetwork(_) | Self::KeepNetwork(_) => Some(NETWORK),
        }
    }
}

pub const RESTART: &str = "restart";
pub const UPDATE: &str = "update";
pub const UPDATE_SETTINGS: &str = "update-settings";
pub const GO_BACK: &str = "go-back";
pub const RUNTIMES: &str = "runtimes";
pub const SHUT_DOWN: &str = "shut-down";
pub const RESTART_SERVICE: &str = "restart-service";
pub const SERVICES: &str = "services";
pub const LOG: &str = "log";
pub const HARDWARE: &str = "hardware";
pub const NETWORK: &str = "network";

/// Where new versions come from and when they are installed. This replaces all
/// of the earlier choices.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateSettings {
    pub boot_id: Uuid,
    pub operation_id: Uuid,
    pub track: Track,
    /// Without one, the track says when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<Install>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night_hours: Option<Hours>,
    /// Takes the newest version of the track once, also when it is older.
    #[serde(default)]
    pub take_older: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Track {
    None,
    Dev,
    Nightly,
    Stable,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Install {
    AtOnce,
    Night,
    Approval,
}

/// Full hours in UTC. They can cross midnight.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hours {
    pub from: u8,
    pub to: u8,
}

impl Hours {
    pub fn valid(self) -> bool {
        self.from < 24 && self.to < 24 && self.from != self.to
    }
}

impl UpdateSettings {
    pub fn valid(&self) -> bool {
        self.night_hours
            .is_none_or(|hours| hours.valid() && self.install == Some(Install::Night))
            && !(self.track == Track::None && (self.install.is_some() || self.take_older))
    }
}

/// Starts the previous version again. It names that version, so that a machine
/// which was updated since does nothing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoBack {
    pub boot_id: Uuid,
    pub operation_id: Uuid,
    pub version: String,
}

impl GoBack {
    pub fn valid(&self) -> bool {
        !self.version.is_empty() && fits(&self.version, 64)
    }
}

/// Restarts one service. It names the start that was seen, so that a late or
/// repeated request does nothing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceOrder {
    pub operation_id: Uuid,
    pub service: String,
    /// Absent for a service that never started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_id: Option<String>,
}

impl ServiceOrder {
    pub fn valid(&self) -> bool {
        details::service_name(&self.service)
            && self.start_id.as_deref().is_none_or(|id| fits(id, 64))
    }
}

/// A text of at most `most` characters that a terminal shows as it is.
#[cfg(any(target_os = "linux", test))]
fn plain(text: &str, most: usize) -> String {
    text.chars()
        .take(most)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A person reads these texts in a terminal, so they hold no control
/// characters.
fn fits(text: &str, most: usize) -> bool {
    text.chars().count() <= most && !text.contains(char::is_control)
}

/// Which start of the machine an order is for, and the operation that it
/// belongs to. A late or repeated order can then do nothing twice.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Order {
    pub boot_id: Uuid,
    pub operation_id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "answer", content = "with", rename_all = "snake_case")]
pub enum Answer {
    Status(Box<System>),
    Accepted,
    /// What the request names is not there any more.
    Changed,
    Unsupported,
    /// The machine is about to restart, or still tries other settings.
    Busy,
    Refused,
    /// This machine cannot have what was chosen, with the reason.
    Unsuitable(String),
    /// What was no longer chosen still runs something.
    InUse(String),
    Services(Vec<details::Service>),
    Log(details::Log),
    Hardware(Box<details::Hardware>),
    Network(Box<network::Network>),
}

impl Answer {
    /// Whether this answers the request, and fits the API contract.
    pub fn valid(&self, request: &Request) -> bool {
        match (self, request) {
            (Self::Status(system), Request::Status {}) => system.valid(),
            (Self::Services(services), Request::Services {}) => details::services_valid(services),
            (Self::Log(log), Request::Log(_)) => log.valid(),
            (Self::Hardware(hardware), Request::Hardware {}) => hardware.valid(),
            (Self::Network(network), Request::Network {}) => network.valid(),
            (Self::Unsuitable(why) | Self::InUse(why), Request::ChooseRuntimes(_)) => {
                fits(why, 1024)
            }
            (Self::Unsupported | Self::Refused, _) => true,
            (Self::Accepted | Self::Changed | Self::Busy, request) => !request.looks(),
            _ => false,
        }
    }
}

/// What a machine reports. A newer one can report more, which is ignored.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct System {
    pub name: String,
    pub version: String,
    pub boot_id: Uuid,
    pub health: Health,
    pub restarting: bool,
    /// What this machine can be asked to do.
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Updates>,
    /// Absent when this version of the system has none to choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtimes: Option<Vec<runtimes::Runtime>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    pub state: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Checking,
    Healthy,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Updates {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night_hours: Option<Hours>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_trial: Option<bool>,
}

impl System {
    /// Whether this fits the API contract.
    pub fn valid(&self) -> bool {
        let word = |text: &Option<String>| text.as_deref().is_none_or(|text| fits(text, 64));
        let sentence = |text: &Option<String>| text.as_deref().is_none_or(|text| fits(text, 512));
        fits(&self.name, 64)
            && fits(&self.version, 64)
            && self.actions.len() <= 32
            && self.actions.iter().all(|action| fits(action, 64))
            && sentence(&self.health.message)
            && self.runtimes.as_ref().is_none_or(|runtimes| {
                runtimes.len() <= runtimes::MOST && runtimes.iter().all(runtimes::Runtime::valid)
            })
            && self.updates.as_ref().is_none_or(|updates| {
                fits(&updates.state, 64)
                    && updates.night_hours.is_none_or(Hours::valid)
                    && [
                        &updates.track,
                        &updates.install,
                        &updates.previous_version,
                        &updates.pending_version,
                    ]
                    .into_iter()
                    .all(word)
                    && sentence(&updates.message)
                    && updates.checked_at.is_none_or(|at| at < 1 << 53)
            })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AskFailure {
    /// This machine has no such socket, or it took nothing.
    Absent,
    /// The request was sent and no usable answer came back.
    Unanswered,
}

/// Asks the operating system of this machine.
pub async fn ask(socket: &Path, request: Request) -> Result<Answer, AskFailure> {
    let end = tokio::time::Instant::now() + ANSWER_WAIT;
    let connect = tokio::net::UnixStream::connect(socket);
    let mut stream = tokio::time::timeout_at(end, connect)
        .await
        .map_err(|_| AskFailure::Absent)?
        .map_err(|_| AskFailure::Absent)?;
    let exchange = async {
        let mut line = serde_json::to_vec(&request).map_err(std::io::Error::other)?;
        line.push(b'\n');
        stream.write_all(&line).await?;
        let mut answer = Vec::new();
        (&mut stream)
            .take(ANSWER_BYTES as u64 + 1)
            .read_to_end(&mut answer)
            .await?;
        if answer.len() > ANSWER_BYTES {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        serde_json::from_slice::<Answer>(&answer).map_err(std::io::Error::other)
    };
    match tokio::time::timeout_at(end, exchange).await {
        Ok(Ok(answer)) if answer.valid(&request) => Ok(answer),
        _ => Err(AskFailure::Unanswered),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn system(boot: u128) -> System {
        System {
            name: "Canaveral OS".into(),
            version: "7".into(),
            boot_id: Uuid::from_u128(boot),
            health: Health {
                state: HealthState::Healthy,
                message: None,
            },
            restarting: false,
            actions: vec![RESTART.into()],
            updates: None,
            runtimes: None,
        }
    }

    #[test]
    fn a_request_has_only_the_listed_words_and_fields() {
        let id = "00000000-0000-0000-0000-000000000001";
        let order = format!(r#""bootId":"{id}","operationId":"{id}""#);
        let read = |text: &str| serde_json::from_str::<Request>(text);
        assert_eq!(read(r#"{"request":"status"}"#).unwrap(), Request::Status {});
        assert!(read(&format!(r#"{{"request":"restart",{order}}}"#)).is_ok());
        assert!(read(&format!(r#"{{"request":"update",{order}}}"#)).is_ok());
        let settings = |rest: &str| {
            let text = format!(r#"{{"request":"update_settings",{order},{rest}}}"#);
            read(&text).is_ok_and(|request| match request {
                Request::UpdateSettings(settings) => settings.valid(),
                _ => false,
            })
        };
        assert!(settings(r#""track":"none""#));
        assert!(settings(r#""track":"stable","takeOlder":true"#));
        assert!(settings(
            r#""track":"dev","install":"night","nightHours":{"from":22,"to":4}"#
        ));
        for refused in [
            r#""track":"stable\nsource=http://example.test""#,
            r#""track":"stable","source":"http://example.test""#,
            r#""track":"stable","install":"now""#,
            r#""track":"stable","install":"night","nightHours":{"from":2,"to":24}"#,
            r#""track":"stable","install":"night","nightHours":{"from":2,"to":2}"#,
            r#""track":"stable","install":"approval","nightHours":{"from":2,"to":5}"#,
            r#""track":"none","install":"at-once""#,
            r#""install":"at-once""#,
        ] {
            assert!(!settings(refused), "{refused}");
        }
        for refused in [
            format!(r#"{{"request":"go_back",{order}}}"#),
            r#"{"request":"status","of":"x"}"#.to_owned(),
            r#"{"request":"restart"}"#.to_owned(),
            r#"{"request":"run","command":"id"}"#.to_owned(),
            format!(r#"{{"request":"restart",{order},"unit":"sshd.service"}}"#),
            format!(r#"{{"request":"update",{order},"from":"http://example.test"}}"#),
        ] {
            assert!(read(&refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_report_that_does_not_fit_the_contract_is_not_valid() {
        assert!(system(1).valid());
        let mut long = system(1);
        long.version = "7".repeat(65);
        assert!(!long.valid());
        let mut escape = system(1);
        escape.health.message = Some("\u{1b}[2Jgone".into());
        assert!(!escape.valid());
        let mut updates = system(1);
        updates.updates =
            Some(serde_json::from_str(r#"{"state":"idle","track":"dev","later":true}"#).unwrap());
        assert!(updates.valid());
        let mut hours = updates.clone();
        hours.updates.as_mut().unwrap().night_hours = Some(Hours { from: 24, to: 1 });
        assert!(!hours.valid());
        updates.updates.as_mut().unwrap().checked_at = Some(1 << 53);
        assert!(!updates.valid());
    }

    #[tokio::test]
    async fn asking_tells_no_socket_from_no_answer() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("control.sock");
        assert_eq!(
            ask(&path, Request::Status {}).await,
            Err(AskFailure::Absent)
        );

        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let answers = [
            serde_json::to_vec(&Answer::Status(Box::new(system(1)))).unwrap(),
            b"{}".to_vec(),
            vec![b' '; ANSWER_BYTES + 1],
        ];
        let machine = async {
            for answer in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut line = [0; 64];
                let read = stream.read(&mut line).await.unwrap();
                assert_eq!(&line[..read], b"{\"request\":\"status\"}\n");
                let _ = stream.write_all(&answer).await;
            }
        };
        let daemon = async {
            assert_eq!(
                ask(&path, Request::Status {}).await,
                Ok(Answer::Status(Box::new(system(1))))
            );
            for _ in 0..2 {
                assert_eq!(
                    ask(&path, Request::Status {}).await,
                    Err(AskFailure::Unanswered)
                );
            }
        };
        tokio::join!(machine, daemon);
    }
}
