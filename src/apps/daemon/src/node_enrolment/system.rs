//! How a machine reports its operating system to the control nodes, and
//! collects what an operator asked of it.
//!
//! The machine calls, like for everything else on the control port. Control
//! keeps the call open for a moment, and hands over a request when there is
//! one. A control node of an earlier version does not know the call and closes
//! the connection; the machine then tries again later.

use super::*;
use canaverald::node_system::{ask, Answer, AskFailure, Hub, System, ANSWER_BYTES};
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::collections::BTreeSet;

type Asked = canaverald::node_system::Request;

/// Between two calls to a control node that took the last one, at most.
const AGAIN: Duration = Duration::from_secs(2);
/// Between two attempts when nobody answered, or when this machine has no
/// system that Canaveral manages.
const IDLE: Duration = Duration::from_secs(30);
/// Stays well below the age at which a report is no longer current.
const STATUS_KEPT: Duration = Duration::from_secs(20);

pub(super) async fn serve(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    hub: &Hub,
    node: NodeActor,
    system: System,
) -> Result<(), Failure> {
    if !system.valid() {
        return Err(crypto_error());
    }
    hub.record(node, system, now());
    let job = match hub.collecting.try_acquire() {
        Ok(_place) => hub.collect(node).await,
        Err(_) => None,
    };
    let request = job.as_ref().map(|job| job.request);
    write_frame(stream, &Reply::SystemOfferV1 { request }, REPLY_LIMIT).await?;
    let Some(job) = job else {
        return Ok(());
    };
    let answer: Answer = read_frame(stream, ANSWER_BYTES).await?;
    if matches!(answer, Answer::Status(_)) {
        return Err(crypto_error());
    }
    let _ = job.answer.send(answer);
    Ok(())
}

/// The operating system of this machine. Every question starts a process there
/// so one status serves for a while.
pub(super) struct Machine<'a> {
    socket: &'a Path,
    status: tokio::sync::Mutex<Option<(tokio::time::Instant, Option<System>)>>,
}

impl<'a> Machine<'a> {
    fn new(socket: &'a Path) -> Self {
        Self {
            socket,
            status: Default::default(),
        }
    }

    async fn status(&self) -> Option<System> {
        let mut kept = self.status.lock().await;
        if let Some((at, system)) = &*kept {
            if at.elapsed() < STATUS_KEPT {
                return system.clone();
            }
        }
        let system = match ask(self.socket, Asked::Status {}).await {
            Ok(Answer::Status(system)) => Some(*system),
            _ => None,
        };
        *kept = Some((tokio::time::Instant::now(), system.clone()));
        system
    }

    /// What the machine said, or nothing when it may have done the request
    /// without saying so.
    async fn carry_out(&self, request: Asked) -> Option<Answer> {
        tracing::info!(?request, "passing a request to the operating system");
        let answer = ask(self.socket, request).await;
        // The next report shows what the request changed.
        *self.status.lock().await = None;
        match answer {
            Ok(Answer::Status(_)) | Err(AskFailure::Unanswered) => None,
            Ok(answer) => Some(answer),
            Err(AskFailure::Absent) => Some(Answer::Refused),
        }
    }
}

/// Reports to every control node for as long as the process runs. A control
/// node keeps its own system without a message, and calls the others when
/// there are any.
pub(crate) async fn run(
    state_dir: &Path,
    socket: &Path,
    own: Option<(&Hub, NodeActor)>,
    others: bool,
) {
    let machine = Machine::new(socket);
    let own = async {
        match own {
            Some((hub, node)) => serve_own(&machine, hub, node).await,
            None => std::future::pending().await,
        }
    };
    let others = async {
        if others {
            report(state_dir, &machine).await;
        }
        std::future::pending::<()>().await;
    };
    tokio::join!(own, others);
}

/// Calls each control node on its own, so that one that is down does not keep
/// this machine from the others.
async fn report(state_dir: &Path, machine: &Machine<'_>) {
    let mut called = BTreeSet::new();
    let mut calls = FuturesUnordered::new();
    let mut again = tokio::time::interval(AGAIN);
    again.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            Some(endpoint) = calls.next() => {
                called.remove(&endpoint);
            }
            _ = again.tick() => {
                let Some(system) = machine.status().await else {
                    continue;
                };
                let Ok(Some(state)) = member::MemberState::read(state_dir) else {
                    continue;
                };
                let state = Arc::new(state);
                for endpoint in state.endpoints() {
                    if !called.insert(*endpoint) {
                        continue;
                    }
                    let (state, system, endpoint) = (state.clone(), system.clone(), *endpoint);
                    calls.push(async move {
                        if !member::report_system(&state, endpoint, machine, &system).await {
                            tokio::time::sleep(IDLE).await;
                        }
                        endpoint
                    });
                }
            }
        }
    }
}

async fn serve_own(machine: &Machine<'_>, hub: &Hub, node: NodeActor) {
    loop {
        let Some(system) = machine.status().await else {
            tokio::time::sleep(IDLE).await;
            continue;
        };
        hub.record(node, system, now());
        if let Some(job) = hub.collect(node).await {
            if let Some(answer) = machine.carry_out(job.request).await {
                let _ = job.answer.send(answer);
            }
        }
    }
}

pub(super) async fn exchange(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    machine: &Machine<'_>,
    system: &System,
) -> Result<(), Failure> {
    let report = Request::SystemV1 {
        system: Box::new(system.clone()),
    };
    write_frame(stream, &report, REQUEST_LIMIT).await?;
    let Reply::SystemOfferV1 { request } = read_frame(stream, REPLY_LIMIT).await? else {
        return Err(crypto_error());
    };
    let Some(request) = request else {
        return Ok(());
    };
    if matches!(request, Asked::Status {}) {
        return Err(crypto_error());
    }
    let answer = machine.carry_out(request).await.ok_or_else(crypto_error)?;
    write_frame(stream, &answer, ANSWER_BYTES).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaverald::node_system::{Health, HealthState, Order, Outcome};

    const NODE: NodeActor = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 1,
    };

    fn system() -> System {
        System {
            name: "Canaveral OS".into(),
            version: "7".into(),
            boot_id: Uuid::from_u128(3),
            health: Health {
                state: HealthState::Healthy,
                message: None,
            },
            restarting: false,
            updates: None,
        }
    }

    fn restart() -> Asked {
        Asked::Restart(Order {
            boot_id: Uuid::from_u128(3),
            operation_id: Uuid::from_u128(4),
        })
    }

    /// A machine that answers `answer`, and closes without one for `None`.
    /// Returns every request that reached it.
    async fn machine(listener: tokio::net::UnixListener, answer: Option<Answer>) -> Asked {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        if let Some(answer) = answer {
            let answer = serde_json::to_vec(&answer).unwrap();
            stream.write_all(&answer).await.unwrap();
        }
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn a_request_reaches_the_machine_and_its_answer_the_caller() {
        for (answer, outcome) in [
            (Some(Answer::Accepted), Outcome::Answered(Answer::Accepted)),
            (Some(Answer::Changed), Outcome::Answered(Answer::Changed)),
            // It may have happened.
            (None, Outcome::Unanswered),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("control.sock");
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let hub = Hub::default();
            hub.record(NODE, system(), now());
            let (mut client, mut server) = tokio::io::duplex(64 * 1024);
            let serving = async {
                let Request::SystemV1 { system } =
                    read_frame(&mut server, REQUEST_LIMIT).await.unwrap()
                else {
                    panic!("expected a system report");
                };
                let _ = serve(&mut server, &hub, NODE, *system).await;
                drop(server);
            };
            let report = system();
            let calling = async {
                let _ = exchange(&mut client, &Machine::new(&socket), &report).await;
                drop(client);
            };
            let (heard, asked, (), ()) = tokio::join!(
                hub.ask(NODE, restart(), now()),
                machine(listener, answer),
                serving,
                calling
            );
            assert_eq!(heard, outcome);
            assert_eq!(asked, restart());
        }
    }

    #[tokio::test]
    async fn control_refuses_a_report_that_does_not_fit_the_contract() {
        let hub = Hub::default();
        let (_client, mut server) = tokio::io::duplex(1024);
        let mut long = system();
        long.name = "x".repeat(65);
        assert!(serve(&mut server, &hub, NODE, long).await.is_err());
        assert!(hub.read(NODE).is_none());
    }

    /// A machine that answers everything, and counts how often its status was
    /// asked.
    async fn answers(listener: tokio::net::UnixListener, asked: &std::cell::Cell<u32>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let answer = match serde_json::from_str(&line).unwrap() {
                Asked::Status {} => {
                    asked.set(asked.get() + 1);
                    Answer::Status(Box::new(system()))
                }
                _ => Answer::Accepted,
            };
            let answer = serde_json::to_vec(&answer).unwrap();
            stream.write_all(&answer).await.unwrap();
        }
    }

    #[tokio::test]
    async fn one_status_serves_until_a_request_changes_the_machine() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let asked = std::cell::Cell::new(0);
        let machine = Machine::new(&socket);
        let calls = async {
            for _ in 0..3 {
                assert_eq!(machine.status().await, Some(system()));
            }
            assert_eq!(asked.get(), 1);
            assert_eq!(machine.carry_out(restart()).await, Some(Answer::Accepted));
            assert_eq!(machine.status().await, Some(system()));
            assert_eq!(asked.get(), 2);
        };
        tokio::select! {
            () = calls => {}
            () = answers(listener, &asked) => unreachable!(),
        }
    }

    #[tokio::test]
    async fn a_control_node_serves_its_own_machine() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let hub = Hub::default();
        let asked = std::cell::Cell::new(0);
        let caller = async {
            while hub.read(NODE).is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            hub.ask(NODE, restart(), now()).await
        };
        let outcome = tokio::select! {
            outcome = caller => outcome,
            () = answers(listener, &asked) => unreachable!(),
            () = run(directory.path(), &socket, Some((&hub, NODE)), false) => unreachable!(),
        };
        assert_eq!(outcome, Outcome::Answered(Answer::Accepted));
    }
}
