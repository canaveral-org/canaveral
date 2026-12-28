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
mod hub;

#[cfg(target_os = "linux")]
pub use boundary::serve as serve_boundary;
pub use hub::{Hub, Job, Outcome, CURRENT};

use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

/// Where Canaveral OS listens. Other systems do not have it.
pub const SOCKET: &str = "/run/canaveral-os/control.sock";
/// The longest request, and the longest answer.
pub const REQUEST_BYTES: usize = 4 * 1024;
pub const ANSWER_BYTES: usize = 16 * 1024;
/// Starting a unit does not wait for it, so an answer comes at once.
const ANSWER_WAIT: Duration = Duration::from_secs(2);

/// Everything that can be asked of a machine. There is no request that names
/// a program, file, service or option.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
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
    /// The machine restarted since.
    Changed,
    Unsupported,
    /// The machine is about to restart.
    Busy,
    Refused,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Updates>,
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
    /// Whether this fits the API contract. A person reads these texts in a
    /// terminal, so they hold no control characters.
    pub fn valid(&self) -> bool {
        let fits = |text: &str, most: usize| {
            text.chars().count() <= most && !text.contains(char::is_control)
        };
        let word = |text: &Option<String>| text.as_deref().is_none_or(|text| fits(text, 64));
        let sentence = |text: &Option<String>| text.as_deref().is_none_or(|text| fits(text, 512));
        fits(&self.name, 64)
            && fits(&self.version, 64)
            && sentence(&self.health.message)
            && self.updates.as_ref().is_none_or(|updates| {
                fits(&updates.state, 64)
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
    let connect = tokio::net::UnixStream::connect(socket);
    let mut stream = tokio::time::timeout(ANSWER_WAIT, connect)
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
        serde_json::from_slice(&answer).map_err(std::io::Error::other)
    };
    match tokio::time::timeout(ANSWER_WAIT, exchange).await {
        Ok(Ok(Answer::Status(system))) if !system.valid() => Err(AskFailure::Unanswered),
        Ok(Ok(answer)) => Ok(answer),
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
            updates: None,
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
        for refused in [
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
