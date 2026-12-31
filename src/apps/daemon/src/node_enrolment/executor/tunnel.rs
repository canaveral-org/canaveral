//! The privileged executor holds the connector only for an unexpired local
//! boot-clock grant. Its private token file never belongs to the API process.

use super::*;
use canaverald::tunnel::{
    ConnectorToken,
    connector::{self, Connector, Status},
};
use tokio::{sync::watch, task::JoinHandle, time::Instant};

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(30);
const ACTION_BUDGET: Duration = Duration::from_secs(3);

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::node_enrolment) enum Update {
    Stop,
    Run {
        intent: Uuid,
        #[serde(default)]
        token_revision: Version,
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
    pub(super) async fn open(uid: u32) -> Self {
        retry_open(move || Self::open_once(uid)).await
    }

    async fn open_once(uid: u32) -> std::io::Result<Self> {
        let clock = BootClock::open()
            .ok_or_else(|| std::io::Error::other("Could not open the local boot clock."))?;
        tokio::task::spawn_blocking(move || connector::prepare_local(uid))
            .await
            .map_err(|_| std::io::Error::other("Tunnel connector preparation task ended."))?
            .map_err(|error| {
                std::io::Error::other(format!("Could not prepare the pinned connector: {error}"))
            })?;
        let connector = Connector::open().await.map_err(|error| {
            std::io::Error::other(format!("Could not open the tunnel connector: {error}"))
        })?;
        let status = connector.status();
        let (updates, receiver) = watch::channel(None);
        let task = tokio::spawn(run(connector, clock, receiver));
        Ok(Self {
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

async fn retry_open<T, F>(mut open: impl FnMut() -> F + Send) -> T
where
    F: Future<Output = std::io::Result<T>> + Send,
{
    let mut retry = Retry::new();
    let mut last_error = None;
    loop {
        match open().await {
            Ok(opened) => return opened,
            Err(error) => {
                let error = error.to_string();
                if last_error.as_ref() != Some(&error) {
                    tracing::warn!(condition = "tunnel_connector_startup_pending", %error,
                        "Tunnel connector initialization will retry");
                    last_error = Some(error);
                }
                retry.defer();
                tokio::time::sleep_until(retry.at).await;
            }
        }
    }
}

struct Retry {
    at: Instant,
    delay: Duration,
}

impl Retry {
    fn new() -> Self {
        Self {
            at: Instant::now(),
            delay: FIRST_RETRY,
        }
    }

    fn defer(&mut self) {
        self.at = Instant::now() + self.delay;
        self.delay = (self.delay * 2).min(MAX_RETRY);
    }
}

trait ConnectorProcess {
    fn supervision_status(&self) -> Status;

    fn start(
        &mut self,
        token: ConnectorToken,
        deadline: Instant,
    ) -> impl std::future::Future<Output = std::io::Result<()>> + Send;

    fn stop(
        &mut self,
        deadline: Instant,
    ) -> impl std::future::Future<Output = std::io::Result<()>> + Send;
}

impl ConnectorProcess for Connector {
    fn supervision_status(&self) -> Status {
        Connector::supervision_status(self)
    }

    async fn start(&mut self, token: ConnectorToken, deadline: Instant) -> std::io::Result<()> {
        Connector::start(self, token, deadline).await
    }

    async fn stop(&mut self, deadline: Instant) -> std::io::Result<()> {
        Connector::stop(self, deadline).await
    }
}

async fn run(
    mut connector: impl ConnectorProcess,
    clock: BootClock,
    mut updates: watch::Receiver<Option<Update>>,
) {
    let mut lease = None;
    let mut running = None;
    let mut stopping = false;
    let mut retry = Retry::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        let had_grant = lease.is_some();
        tokio::select! {
            result = updates.changed() => {
                if result.is_err() { break; }
                let update = updates.borrow_and_update();
                lease = match &*update {
                    Some(Update::Run { intent, token_revision, boot, deadline_nanos, token }) => {
                        let valid = time_left(&clock, *boot, *deadline_nanos).is_some();
                        valid.then(|| ((*intent, *token_revision), *boot, *deadline_nanos, token.0.clone()))
                    }
                    _ => None,
                };
            }
            _ = tick.tick() => {}
        }
        if lease
            .as_ref()
            .is_some_and(|(_, boot, until, _)| time_left(&clock, *boot, *until).is_none())
        {
            lease = None;
        }
        if had_grant && lease.is_none() {
            // Withdrawal and expiration bypass the restart delay.
            retry = Retry::new();
        }
        if !stopping && running.is_some() && lease.as_ref().map(|grant| grant.0) == running {
            match connector.supervision_status() {
                Status::Stopped | Status::CleanupPending => {
                    stopping = true;
                    retry.defer();
                }
                Status::Ready => {
                    retry = Retry::new();
                    continue;
                }
                _ => continue,
            }
        }
        if Instant::now() < retry.at {
            continue;
        }
        if running.is_some() {
            stopping = true;
            if let Err(error) = connector.stop(Instant::now() + ACTION_BUDGET).await {
                tracing::warn!(condition = "tunnel_connector_cleanup_pending", %error,
                    "Tunnel connector cleanup will retry");
                retry.defer();
                continue;
            }
            stopping = false;
            running = None;
        }

        let Some((credential, boot, until, token)) = &lease else {
            retry = Retry::new();
            continue;
        };
        // Cleanup can outlive a grant or run while a replacement arrives.
        if updates.has_changed().unwrap_or(true) {
            continue;
        }
        let Some(left) = time_left(&clock, *boot, *until) else {
            continue;
        };
        let Ok(token) = ConnectorToken::new(token.clone()) else {
            lease = None;
            continue;
        };
        match connector
            .start(token, Instant::now() + left.min(ACTION_BUDGET))
            .await
        {
            Ok(()) => running = Some(*credential),
            Err(error) => {
                tracing::warn!(condition = "tunnel_connector_launch_pending", %error,
                    "Tunnel connector launch will retry");
                retry.defer();
            }
        }
    }
    let _ = connector.stop(Instant::now() + ACTION_BUDGET).await;
}

fn time_left(clock: &BootClock, boot: Uuid, deadline_nanos: u64) -> Option<Duration> {
    let (actual, now) = clock.sample_non_decreasing()?;
    let left = deadline_nanos.checked_sub(now.0)?;
    (actual == boot && left != 0 && left <= canaveral_domain::INGRESS_GRANT_SECONDS * 1_000_000_000)
        .then(|| Duration::from_nanos(left))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;
    use tracing::instrument::WithSubscriber as _;

    #[tokio::test(start_paused = true)]
    async fn connector_initialization_retries_until_the_executor_can_open_it() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let file = log.path().to_owned();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&file)
                    .unwrap()
            })
            .finish();
        let mut attempts = Vec::new();
        let reasons = [
            "missing connector",
            "missing connector",
            "cleanup busy",
            "cleanup busy",
            "missing connector",
        ];
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            retry_open(|| {
                let reason = reasons.get(attempts.len());
                attempts.push(Instant::now());
                std::future::ready(
                    reason.map_or(Ok(42), |reason| Err(std::io::Error::other(*reason))),
                )
            })
            .with_subscriber(subscriber),
        )
        .await
        .unwrap();
        assert_eq!(result, 42);
        assert_eq!(attempts.len(), reasons.len() + 1);
        assert_eq!(attempts[1] - attempts[0], FIRST_RETRY);
        assert_eq!(attempts[2] - attempts[1], FIRST_RETRY * 2);
        let recorded = std::fs::read_to_string(log.path()).unwrap();
        let recorded: Vec<_> = recorded
            .lines()
            .filter(|line| line.contains("tunnel_connector_startup_pending"))
            .filter_map(|line| reasons.iter().copied().find(|reason| line.contains(reason)))
            .collect();
        assert_eq!(
            recorded,
            ["missing connector", "cleanup busy", "missing connector"]
        );
    }

    struct StandIn(mpsc::UnboundedSender<bool>);

    impl ConnectorProcess for StandIn {
        fn supervision_status(&self) -> Status {
            Status::Ready
        }

        async fn start(&mut self, token: ConnectorToken, _: Instant) -> std::io::Result<()> {
            self.0
                .send(token.as_secret_bytes() == b"fixture-new")
                .unwrap();
            Ok(())
        }

        async fn stop(&mut self, _: Instant) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_connector_restarts_for_a_new_token_on_the_same_tunnel() {
        let clock = BootClock::open().unwrap();
        let (boot, now) = clock.sample_non_decreasing().unwrap();
        let (updates, receiver) = watch::channel(None);
        let (starts, mut started) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(StandIn(starts), clock, receiver));
        let change = |token_revision, token: &str| Update::Run {
            intent: Uuid::from_u128(1),
            token_revision,
            boot,
            deadline_nanos: now.0 + 10_000_000_000,
            token: super::super::super::ingress::TunnelToken(zeroize::Zeroizing::new(token.into())),
        };
        updates.send_replace(Some(change(1, "fixture-old")));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), started.recv())
                .await
                .unwrap(),
            Some(false)
        );
        updates.send_replace(Some(change(1, "fixture-old")));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(started.try_recv().is_err());
        updates.send_replace(Some(change(2, "fixture-new")));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), started.recv())
                .await
                .unwrap(),
            Some(true)
        );
        drop(updates);
        task.await.unwrap();
    }

    #[derive(Debug, PartialEq)]
    enum Action {
        Start,
        CleanupFailed,
        Stopped,
    }

    struct Recovering {
        status: watch::Receiver<Status>,
        actions: mpsc::UnboundedSender<(Action, Instant)>,
        active: bool,
        fail_cleanup: bool,
        withdraw_on_cleanup: Option<watch::Sender<Option<Update>>>,
    }

    impl ConnectorProcess for Recovering {
        fn supervision_status(&self) -> Status {
            *self.status.borrow()
        }

        async fn start(&mut self, _: ConnectorToken, _: Instant) -> std::io::Result<()> {
            assert!(!self.active, "started before cleanup succeeded");
            self.active = true;
            self.actions.send((Action::Start, Instant::now())).unwrap();
            Ok(())
        }

        async fn stop(&mut self, _: Instant) -> std::io::Result<()> {
            if self.fail_cleanup {
                self.fail_cleanup = false;
                self.actions
                    .send((Action::CleanupFailed, Instant::now()))
                    .unwrap();
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            if self.active {
                self.active = false;
                if let Some(updates) = self.withdraw_on_cleanup.take() {
                    updates.send_replace(Some(Update::Stop));
                }
                self.actions
                    .send((Action::Stopped, Instant::now()))
                    .unwrap();
            }
            Ok(())
        }
    }

    struct RecoveryFixture {
        boot: Uuid,
        now_nanos: u64,
        updates: watch::Sender<Option<Update>>,
        status: watch::Sender<Status>,
        events: mpsc::UnboundedReceiver<(Action, Instant)>,
        task: JoinHandle<()>,
    }

    impl RecoveryFixture {
        fn start(fail_cleanup: bool, withdraw_during_cleanup: bool) -> Self {
            let clock = BootClock::open().unwrap();
            let (boot, now) = clock.sample_non_decreasing().unwrap();
            let (updates, receiver) = watch::channel(None);
            let (status, observed) = watch::channel(Status::Ready);
            let (actions, events) = mpsc::unbounded_channel();
            let worker = Recovering {
                status: observed,
                actions,
                active: false,
                fail_cleanup,
                withdraw_on_cleanup: withdraw_during_cleanup.then(|| updates.clone()),
            };
            let task = tokio::spawn(run(worker, clock, receiver));
            Self {
                boot,
                now_nanos: now.0,
                updates,
                status,
                events,
                task,
            }
        }

        fn grant(&self, token_revision: Version, seconds: u64) {
            self.updates.send_replace(Some(Update::Run {
                intent: Uuid::from_u128(1),
                token_revision,
                boot: self.boot,
                deadline_nanos: self.now_nanos + seconds * 1_000_000_000,
                token: super::super::super::ingress::TunnelToken(zeroize::Zeroizing::new(
                    "fixture-token".into(),
                )),
            }));
        }

        async fn next(&mut self) -> (Action, Instant) {
            tokio::time::timeout(Duration::from_secs(3), self.events.recv())
                .await
                .unwrap()
                .unwrap()
        }

        async fn close(mut self) {
            drop(self.updates);
            self.task.await.unwrap();
            assert!(self.events.try_recv().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn renewed_connector_restarts_only_after_pending_cleanup_succeeds() {
        let mut fixture = RecoveryFixture::start(true, false);
        fixture.grant(1, 5);
        assert_eq!(fixture.next().await.0, Action::Start);

        let failed_at = Instant::now();
        fixture.status.send_replace(Status::CleanupPending);
        fixture.grant(1, 10);
        let (action, first_attempt) = fixture.next().await;
        assert_eq!(action, Action::CleanupFailed);
        assert!(first_attempt - failed_at >= FIRST_RETRY);
        let (action, clean) = fixture.next().await;
        assert_eq!(action, Action::Stopped);
        assert!(clean - first_attempt >= FIRST_RETRY * 2);
        fixture.status.send_replace(Status::Ready);
        assert_eq!(fixture.next().await.0, Action::Start);

        fixture.grant(1, 0);
        assert_eq!(fixture.next().await.0, Action::Stopped);
        fixture.close().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_withdrawal_received_during_cleanup_prevents_the_queued_restart() {
        let mut fixture = RecoveryFixture::start(false, true);
        fixture.grant(1, 10);
        assert_eq!(fixture.next().await.0, Action::Start);

        fixture.grant(2, 10);
        assert_eq!(fixture.next().await.0, Action::Stopped);
        assert!(
            tokio::time::timeout(FIRST_RETRY, fixture.events.recv())
                .await
                .is_err()
        );
        fixture.close().await;
    }

    #[tokio::test(start_paused = true)]
    async fn withdrawing_a_grant_bypasses_the_cleanup_retry_delay() {
        let mut fixture = RecoveryFixture::start(true, false);
        fixture.grant(1, 10);
        assert_eq!(fixture.next().await.0, Action::Start);
        fixture.status.send_replace(Status::CleanupPending);
        assert_eq!(fixture.next().await.0, Action::CleanupFailed);

        let withdrawn = Instant::now();
        fixture.updates.send_replace(Some(Update::Stop));
        let (action, stopped) = tokio::time::timeout(FIRST_RETRY, fixture.events.recv())
            .await
            .expect("withdrawal waited for the scheduled cleanup retry")
            .unwrap();
        assert_eq!(action, Action::Stopped);
        assert_eq!(stopped, withdrawn);
        fixture.close().await;
    }
}
