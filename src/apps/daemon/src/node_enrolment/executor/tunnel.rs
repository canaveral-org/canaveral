//! The privileged executor holds the connector only for an unexpired local
//! boot-clock grant. Its private token file never belongs to the API process.

use super::*;
use canaverald::tunnel::{
    connector::{self, Connector, Status},
    ConnectorToken,
};
use tokio::{sync::watch, task::JoinHandle, time::Instant};

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::node_enrolment) enum Update {
    Stop,
    Run {
        intent: Uuid,
        boot: Uuid,
        deadline_nanos: u64,
        token: super::super::ingress::TunnelToken,
    },
}

pub(super) struct Local {
    port: Port,
    _task: JoinHandle<()>,
}

#[derive(Clone)]
pub(super) struct Port {
    updates: watch::Sender<Option<Update>>,
    status: watch::Receiver<Status>,
}

impl Port {
    pub(super) fn call(&self, update: Option<Update>) -> Option<bool> {
        if let Some(update) = update {
            self.updates.send(Some(update)).ok()?;
        }
        (!self.updates.is_closed()).then(|| *self.status.borrow() == Status::Ready)
    }
}

impl Local {
    pub(super) async fn open(uid: u32) -> Option<Self> {
        let clock = BootClock::open()?;
        tokio::task::spawn_blocking(move || connector::prepare_local(uid))
            .await
            .ok()?
            .ok()?;
        let connector = Connector::open().await.ok()?;
        let status = connector.status();
        let (updates, receiver) = watch::channel(None);
        let task = tokio::spawn(run(connector, clock, receiver));
        Some(Self {
            port: Port { updates, status },
            _task: task,
        })
    }

    pub(super) fn port(&self) -> Port {
        self.port.clone()
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        self.port.updates.send_replace(Some(Update::Stop));
        // Release the last sender. The helper also stops when the socket task
        // is cancelled and doesn't leave the short grant behind indefinitely.
    }
}

async fn run(
    mut connector: Connector,
    clock: BootClock,
    mut updates: watch::Receiver<Option<Update>>,
) {
    let mut lease = None;
    let mut running = None;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            result = updates.changed() => {
                if result.is_err() { break; }
                let update = updates.borrow_and_update();
                lease = match &*update {
                    Some(Update::Run { intent, boot, deadline_nanos, token }) => {
                        let valid = valid(&clock, *boot, *deadline_nanos);
                        valid.then(|| (*intent, *boot, *deadline_nanos, token.0.clone()))
                    }
                    _ => None,
                };
            }
            _ = tick.tick() => {}
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        if lease
            .as_ref()
            .is_some_and(|(_, boot, until, _)| !valid(&clock, *boot, *until))
        {
            lease = None;
        }
        match &lease {
            Some((intent, _, _, token)) if running != Some(*intent) => {
                let Ok(token) = ConnectorToken::new(token.clone()) else {
                    lease = None;
                    continue;
                };
                if connector.start(token, deadline).await.is_ok() {
                    running = Some(*intent);
                }
            }
            None if running.is_some() => {
                if connector.stop(deadline).await.is_ok() {
                    running = None;
                }
            }
            _ => {}
        }
    }
    let _ = connector
        .stop(Instant::now() + Duration::from_secs(3))
        .await;
}

fn valid(clock: &BootClock, boot: Uuid, deadline_nanos: u64) -> bool {
    clock.sample_non_decreasing().is_some_and(|(actual, now)| {
        actual == boot
            && deadline_nanos.checked_sub(now.0).is_some_and(|left| {
                left != 0 && left <= canaveral_domain::INGRESS_GRANT_SECONDS * 1_000_000_000
            })
    })
}
