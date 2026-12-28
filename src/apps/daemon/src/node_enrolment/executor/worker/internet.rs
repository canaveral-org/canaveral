//! Keeps the node's internet link prepared on a routed host. The link exists
//! only beside a mesh worker that admits it, and its way out is checked again
//! after every routing or firewall change of the machine. It stays closed: no
//! workload can ask for the internet yet, and opening it changes how the
//! machine treats every connection. No outcome here affects the mesh, or a
//! workload that did not ask.

use super::*;
use mesh::InternetLink;
use network::{Internet, InternetChanges, InternetPath, InternetTools, Tool};

/// How soon a change in the mesh's report is seen. A change of the machine
/// ends the wait at once.
const WAIT: Duration = Duration::from_millis(500);
/// Between checks without a change: not everything announces itself, such as
/// rules of the older iptables.
const PERIOD: Duration = Duration::from_secs(600);
/// Between checks on a machine that keeps changing. The first change after a
/// quiet time is checked at once.
const GAP: Duration = Duration::from_secs(1);
/// After a failed check, whose own clean-up counts as a change as well. It
/// doubles with every failure in a row.
const RETRY: Duration = Duration::from_secs(2);
const LONGEST_RETRY: Duration = Duration::from_secs(64);
/// Between looks at a machine that keeps changing.
const PAUSE: Duration = Duration::from_millis(100);

trait Link {
    fn prepare(&mut self, nodes: &[Ipv4Addr]) -> Result<Internet, network::Error>;
    fn close(&mut self) -> Result<(), network::Error>;
    fn remove(&mut self) -> Result<(), network::Error>;
}

/// Docker and its iptables can come and go while the executor runs.
fn iptables() -> Result<Option<Tool>, network::Error> {
    Tool::installed("iptables")
}

impl Link for InternetPath {
    fn prepare(&mut self, nodes: &[Ipv4Addr]) -> Result<Internet, network::Error> {
        match iptables() {
            Ok(tool) => self.use_iptables(tool),
            Err(error) => {
                return Err(Link::close(self).map_or(network::Error::InternetNotClosed, |()| error));
            }
        }
        self.prepare(&network::PUBLIC_RESOLVERS, nodes)
    }

    fn close(&mut self) -> Result<(), network::Error> {
        self.use_iptables(iptables().ok().flatten());
        self.close()
    }

    fn remove(&mut self) -> Result<(), network::Error> {
        self.use_iptables(iptables().ok().flatten());
        self.remove()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Checked(Internet),
    /// Closed because the mesh has not named the other nodes yet.
    Shut,
    Removed,
    Failed,
}

struct Keeper<L> {
    link: L,
    /// The other nodes' addresses, which no workload may reach. Absent until
    /// the mesh has named them, and there is no new link before that.
    nodes: Option<BTreeSet<Ipv4Addr>>,
    state: Option<State>,
    /// Whether the mesh worker is one that closes the mesh over a link.
    refused: bool,
    /// Something changed that no check has seen.
    changed: bool,
    last: Option<std::time::Instant>,
    failures: u32,
    next: std::time::Instant,
}

impl<L: Link> Keeper<L> {
    fn new(link: L, now: std::time::Instant) -> Self {
        Self {
            link,
            nodes: None,
            state: None,
            refused: false,
            changed: false,
            last: None,
            failures: 0,
            next: now,
        }
    }

    fn step(&mut self, changed: bool, mesh: InternetLink, now: std::time::Instant) {
        self.changed |= changed && self.state != Some(State::Failed);
        let refused = mesh == InternetLink::Refused;
        let turned = refused && !self.refused;
        self.refused = refused;
        match mesh {
            InternetLink::Refused => {
                self.nodes = None;
                // The machine's changes do not matter without a link.
                self.changed = false;
                if turned {
                    // It does not wait for the checks that failed before.
                    self.failures = 0;
                }
                let waits = !turned && self.state == Some(State::Failed) && now < self.next;
                if self.state != Some(State::Removed) && !waits {
                    let removed = self.link.remove();
                    self.record(removed.map(|()| State::Removed), now);
                }
                return;
            }
            InternetLink::Admitted(Some(nodes)) => {
                if self.nodes.as_ref() != Some(&nodes) {
                    self.nodes = Some(nodes);
                    self.changed = true;
                }
            }
            // A mesh that says nothing for a while changes nothing. A link
            // that is there still follows the machine's changes.
            InternetLink::Admitted(None) | InternetLink::Unknown => {}
        }
        let Some(nodes) = &self.nodes else {
            self.changed = false;
            // Nobody can check a link from before a restart, so it closes.
            if self.state.is_none() || (self.state == Some(State::Failed) && now >= self.next) {
                let closed = self.link.close();
                self.record(closed.map(|()| State::Shut), now);
            }
            return;
        };
        let rested = self.last.is_none_or(|last| now >= last + GAP);
        if now < self.next && !(self.changed && rested) {
            return;
        }
        let nodes: Vec<_> = nodes.iter().copied().collect();
        let checked = self.link.prepare(&nodes);
        self.last = Some(now);
        self.record(checked.map(State::Checked), now);
    }

    fn record(&mut self, result: Result<State, network::Error>, now: std::time::Instant) {
        self.changed = false;
        let state = *result.as_ref().unwrap_or(&State::Failed);
        self.next = now
            + if state == State::Failed {
                let wait = RETRY * 2_u32.pow(self.failures.min(5));
                self.failures += 1;
                wait.min(LONGEST_RETRY)
            } else {
                self.failures = 0;
                PERIOD
            };
        if self.state.replace(state) == Some(state) {
            return;
        }
        match result {
            Ok(State::Checked(Internet::Ready | Internet::Open)) => tracing::info!(
                condition = "host_executor_internet_link_ready",
                "this machine has an isolated way to the internet for services that ask for it"
            ),
            Ok(State::Checked(Internet::Closed(cause))) => tracing::warn!(
                condition = "host_executor_internet_link_closed",
                ?cause,
                "this machine offers no isolated way to the internet"
            ),
            Ok(State::Shut) => tracing::debug!(
                condition = "host_executor_internet_link_waits",
                "the internet link waits for the mesh to name the other nodes"
            ),
            Ok(State::Removed | State::Failed) => tracing::info!(
                condition = "host_executor_internet_link_removed",
                "the running mesh worker does not know the internet link"
            ),
            Err(error @ network::Error::InternetNotClosed) => tracing::error!(
                condition = "host_executor_internet_link_not_closed",
                %error,
                "the internet link failed its check and could not be closed"
            ),
            Err(error) => tracing::warn!(
                condition = "host_executor_internet_link_failed",
                %error,
                "the internet link failed its check and is closed"
            ),
        }
    }
}

fn open_path(host: &Host, settings: &routed::Settings) -> Result<InternetPath, Failure> {
    let tools = InternetTools {
        ip: host.settings.ip.network()?,
        nft: host.settings.nft.network()?,
        nsenter: host.settings.nsenter.network()?,
        // It holds Docker's rules, and is looked up for every check.
        iptables: None,
    };
    InternetPath::new(
        tools,
        settings.namespace(host.daemon)?,
        host.queue.subject.node_id,
        &host.settings.network_root,
    )
    .map_err(engine_unavailable)
}

/// The keeper with the machine's changes, or none after a failure: the next
/// poll then starts anew.
type Held = Option<(Keeper<InternetPath>, InternetChanges)>;

/// The machine's changes go unseen from here on, so the link closes.
fn unwatched(link: &mut impl Link, error: std::io::Error) -> Failure {
    if let Err(error) = link.close() {
        tracing::error!(
            condition = "host_executor_internet_link_not_closed",
            %error,
            "the internet link cannot be watched and could not be closed"
        );
    }
    engine_unavailable(error)
}

fn poll(host: &Host, settings: &routed::Settings, held: &Mutex<Held>) -> Result<(), Failure> {
    let taken = held.lock().map_err(|_| crypto_error())?.take();
    let (mut keeper, changes) = match taken {
        Some(held) => held,
        None => {
            let mut path = open_path(host, settings)?;
            // Listening starts before the first check, so no change is missed.
            let changes = InternetChanges::listen().map_err(|error| unwatched(&mut path, error))?;
            (Keeper::new(path, std::time::Instant::now()), changes)
        }
    };
    let wait = if keeper.changed { Duration::ZERO } else { WAIT };
    let changed = changes
        .wait(wait)
        .map_err(|error| unwatched(&mut keeper.link, error))?;
    let mesh = mesh::internet_link(&settings.mesh_runtime, &host.state_dir, host.daemon_uid());
    keeper.step(changed, mesh, std::time::Instant::now());
    if keeper.changed {
        std::thread::sleep(PAUSE);
    }
    *held.lock().map_err(|_| crypto_error())? = Some((keeper, changes));
    Ok(())
}

/// Keep the link on a thread of its own, or nothing on a host without the
/// routed network.
pub(super) fn keep(host: &Host) -> Result<Option<threads::Polling>, Failure> {
    if host.settings.routed_network.is_none() {
        return Ok(None);
    }
    let (host, held) = (host.clone(), Mutex::new(None));
    let failed = std::sync::atomic::AtomicBool::new(false);
    threads::Polling::start(&threads::INTERNET_LINK, move || {
        let Some(settings) = &host.settings.routed_network else {
            return;
        };
        let result = poll(&host, settings, &held);
        let before = failed.swap(result.is_err(), std::sync::atomic::Ordering::Relaxed);
        if let Err(error) = result {
            if !before {
                tracing::warn!(
                    condition = "host_executor_internet_link_unavailable",
                    %error,
                    "the internet link cannot be checked on this machine"
                );
            }
            std::thread::sleep(RETRY);
        }
    })
    .map(Some)
    .map_err(engine_unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use network::InternetBlock;

    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        broken: bool,
    }

    impl Link for Fake {
        fn prepare(&mut self, nodes: &[Ipv4Addr]) -> Result<Internet, network::Error> {
            self.calls.push(format!("prepare {nodes:?}"));
            if self.broken {
                return Err(network::Error::Engine);
            }
            Ok(Internet::Closed(InternetBlock::NoRoute))
        }

        fn close(&mut self) -> Result<(), network::Error> {
            self.calls.push("close".into());
            if self.broken {
                return Err(network::Error::Engine);
            }
            Ok(())
        }

        fn remove(&mut self) -> Result<(), network::Error> {
            self.calls.push("remove".into());
            if self.broken {
                return Err(network::Error::Engine);
            }
            Ok(())
        }
    }

    fn nodes(last: u8) -> InternetLink {
        InternetLink::Admitted(Some([Ipv4Addr::new(192, 0, 2, last)].into()))
    }

    fn calls(keeper: &mut Keeper<Fake>) -> Vec<String> {
        std::mem::take(&mut keeper.link.calls)
    }

    #[test]
    fn the_link_waits_for_a_mesh_that_admits_it_and_goes_with_it() {
        let now = std::time::Instant::now();
        let mut keeper = Keeper::new(Fake::default(), now);
        for silent in [InternetLink::Unknown, InternetLink::Admitted(None)] {
            keeper.step(true, silent, now);
        }
        // Without an answer there is no link, and one from before a restart
        // carries nothing.
        assert_eq!(calls(&mut keeper), ["close"]);
        keeper.step(false, nodes(3), now);
        assert_eq!(calls(&mut keeper), ["prepare [192.0.2.3]"]);
        keeper.step(false, nodes(3), now);
        assert!(calls(&mut keeper).is_empty(), "nothing changed");
        let now = now + GAP;
        keeper.step(false, nodes(4), now);
        assert_eq!(calls(&mut keeper), ["prepare [192.0.2.4]"], "another node");
        // The mesh is silent while the machine changes.
        keeper.step(true, InternetLink::Unknown, now + GAP);
        keeper.step(true, InternetLink::Admitted(None), now + GAP * 2);
        assert_eq!(calls(&mut keeper), ["prepare [192.0.2.4]"; 2]);
        // An older worker closes the mesh over the link.
        keeper.step(false, InternetLink::Refused, now + PERIOD);
        keeper.step(true, InternetLink::Refused, now + PERIOD);
        keeper.step(true, InternetLink::Unknown, now + PERIOD);
        assert_eq!(calls(&mut keeper), ["remove"]);
        keeper.step(false, nodes(4), now + PERIOD);
        assert_eq!(calls(&mut keeper), ["prepare [192.0.2.4]"]);
    }

    #[test]
    fn a_link_an_older_worker_refuses_goes_at_once() {
        let now = std::time::Instant::now();
        // It can be left from before a restart, or be in use.
        for used in [false, true] {
            let mut keeper = Keeper::new(Fake::default(), now);
            if used {
                keeper.step(false, nodes(3), now);
                calls(&mut keeper);
            }
            keeper.step(false, InternetLink::Refused, now);
            assert_eq!(calls(&mut keeper), ["remove"], "used: {used}");
        }
    }

    #[test]
    fn a_check_repeats_and_a_failed_one_does_not_trigger_itself() {
        let now = std::time::Instant::now();
        let mut keeper = Keeper::new(Fake::default(), now);
        keeper.step(false, nodes(3), now);
        keeper.step(false, nodes(3), now + PERIOD - RETRY);
        assert_eq!(calls(&mut keeper).len(), 1);
        keeper.link.broken = true;
        keeper.step(false, nodes(3), now + PERIOD);
        assert_eq!(calls(&mut keeper).len(), 1, "without any change");
        assert_eq!(keeper.state, Some(State::Failed));
        // Its clean-up is a change of the machine too.
        keeper.step(true, nodes(3), now + PERIOD);
        assert!(calls(&mut keeper).is_empty());
        keeper.link.broken = false;
        keeper.step(false, nodes(3), now + PERIOD + RETRY);
        assert_eq!(calls(&mut keeper).len(), 1);
        assert_ne!(keeper.state, Some(State::Failed));
    }

    #[test]
    fn a_machine_that_keeps_changing_or_failing_is_not_checked_without_a_pause() {
        let mut now = std::time::Instant::now();
        let start = now;
        let mut keeper = Keeper::new(Fake::default(), now);
        while now < start + GAP * 10 {
            keeper.step(true, nodes(3), now);
            now += PAUSE;
        }
        assert_eq!(calls(&mut keeper).len(), 10);
        // The last change is not forgotten.
        keeper.step(false, InternetLink::Unknown, now);
        assert_eq!(calls(&mut keeper).len(), 1);
        assert!(!keeper.changed);
        keeper.link.broken = true;
        let start = now + PERIOD;
        now = start;
        while now < start + LONGEST_RETRY * 3 {
            keeper.step(true, nodes(3), now);
            now += PAUSE;
        }
        // After 0, 2, 6, 14, 30, 62 and 126 seconds, then every 64.
        assert_eq!(calls(&mut keeper).len(), 8);
        // An older mesh worker does not wait for the next check, and without
        // a link the machine's changes keep nobody busy.
        keeper.step(true, InternetLink::Refused, now);
        assert_eq!(calls(&mut keeper), ["remove"]);
        keeper.step(true, InternetLink::Refused, now + RETRY - PAUSE);
        assert!(calls(&mut keeper).is_empty());
        keeper.link.broken = false;
        keeper.step(true, InternetLink::Refused, now + RETRY);
        keeper.step(true, InternetLink::Refused, now + RETRY);
        assert_eq!(calls(&mut keeper), ["remove"]);
        keeper.step(true, InternetLink::Unknown, now + RETRY);
        assert!(!keeper.changed && calls(&mut keeper).is_empty());
        // A link that cannot be closed is tried again as well.
        let mut keeper = Keeper::new(Fake::default(), now);
        keeper.link.broken = true;
        keeper.step(false, InternetLink::Unknown, now);
        keeper.step(false, InternetLink::Unknown, now);
        keeper.step(false, InternetLink::Unknown, now + RETRY);
        assert_eq!(calls(&mut keeper), ["close"; 2]);
    }
}
