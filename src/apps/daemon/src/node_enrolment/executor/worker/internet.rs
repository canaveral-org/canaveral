//! Keeps the node's internet link on a routed host. The link exists only
//! beside a mesh worker that admits it, and its way out is checked again
//! after every routing or firewall change of the machine. No outcome here
//! affects the mesh, or a workload that did not ask for the internet.

use super::*;
use mesh::InternetLink;
use network::{Internet, InternetChanges, InternetPath, InternetTools};

/// How soon a change in the mesh's report is seen. A change of the machine
/// ends the wait at once.
const WAIT: Duration = Duration::from_millis(500);
/// Between checks without a change: not everything announces itself, such as
/// rules of the older iptables.
const PERIOD: Duration = Duration::from_secs(600);
/// After a failed check, whose own clean-up counts as a change as well.
const RETRY: Duration = Duration::from_secs(2);

trait Link {
    fn open(&mut self, nodes: &[Ipv4Addr]) -> Result<Internet, network::Error>;
    fn remove(&mut self) -> Result<(), network::Error>;
}

impl Link for InternetPath {
    fn open(&mut self, nodes: &[Ipv4Addr]) -> Result<Internet, network::Error> {
        self.open(&network::PUBLIC_RESOLVERS, nodes)
    }

    fn remove(&mut self) -> Result<(), network::Error> {
        self.remove()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Checked(Internet),
    Removed,
    Failed,
}

struct Keeper<L> {
    link: L,
    /// The other nodes' addresses, which no workload may reach. Absent until
    /// the mesh has named them, and there is no link before that.
    nodes: Option<BTreeSet<Ipv4Addr>>,
    state: Option<State>,
    next: std::time::Instant,
}

impl<L: Link> Keeper<L> {
    fn new(link: L, now: std::time::Instant) -> Self {
        Self {
            link,
            nodes: None,
            state: None,
            next: now,
        }
    }

    fn step(&mut self, changed: bool, mesh: InternetLink, now: std::time::Instant) {
        let mut due = now >= self.next || (changed && self.state != Some(State::Failed));
        match mesh {
            InternetLink::Refused => {
                self.nodes = None;
                if self.state == Some(State::Removed) || (self.state == Some(State::Failed) && !due)
                {
                    return;
                }
                let removed = self.link.remove();
                self.record(removed.map(|()| State::Removed), now);
                return;
            }
            InternetLink::Admitted(Some(nodes)) => {
                if self.nodes.as_ref() != Some(&nodes) {
                    self.nodes = Some(nodes);
                    due = true;
                }
            }
            // A mesh that says nothing for a while changes nothing. A link
            // that is there still follows the machine's changes.
            InternetLink::Admitted(None) | InternetLink::Unknown => {}
        }
        let Some(nodes) = self.nodes.as_ref().filter(|_| due) else {
            return;
        };
        let nodes: Vec<_> = nodes.iter().copied().collect();
        let checked = self.link.open(&nodes);
        self.record(checked.map(State::Checked), now);
    }

    fn record(&mut self, result: Result<State, network::Error>, now: std::time::Instant) {
        let state = *result.as_ref().unwrap_or(&State::Failed);
        self.next = now
            + if state == State::Failed {
                RETRY
            } else {
                PERIOD
            };
        if self.state.replace(state) == Some(state) {
            return;
        }
        match result {
            Ok(State::Checked(Internet::Open)) => tracing::info!(
                condition = "host_executor_internet_link_open",
                "the internet link is ready for services that ask for it"
            ),
            Ok(State::Checked(Internet::Closed(cause))) => tracing::warn!(
                condition = "host_executor_internet_link_closed",
                ?cause,
                "this machine offers no isolated way to the internet"
            ),
            Ok(_) => tracing::info!(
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
        // It holds Docker's rules.
        iptables: network::Tool::installed("iptables")
            .map_err(|_| local("host_executor_network_tool_unverified"))?,
    };
    InternetPath::new(
        tools,
        settings.namespace(host.daemon())?,
        host.queue.subject.node_id,
        &host.settings.network_root,
    )
    .map_err(engine_unavailable)
}

/// The keeper with the machine's changes, or none after a failure: the next
/// poll then starts anew.
type Held = Option<(Keeper<InternetPath>, InternetChanges)>;

/// Whether the link is open after this look at it.
fn poll(host: &Host, settings: &routed::Settings, held: &Mutex<Held>) -> Result<bool, Failure> {
    let taken = held.lock().map_err(|_| crypto_error())?.take();
    let (mut keeper, changes) = match taken {
        Some(held) => held,
        None => {
            // Listening starts first, so no change is missed.
            let changes = InternetChanges::listen().map_err(engine_unavailable)?;
            let path = open_path(host, settings)?;
            (Keeper::new(path, std::time::Instant::now()), changes)
        }
    };
    let changed = changes.wait(WAIT).map_err(engine_unavailable)?;
    let mesh = mesh::internet_link(&settings.mesh_runtime, &host.state_dir, host.daemon_uid());
    keeper.step(changed, mesh, std::time::Instant::now());
    let open = keeper.state == Some(State::Checked(Internet::Open));
    *held.lock().map_err(|_| crypto_error())? = Some((keeper, changes));
    Ok(open)
}

/// Tells the daemon whether this machine offers the internet, and repeats it
/// until the daemon can read it. The daemon only passes it on, so that no
/// service which asks is placed here for nothing. The executor itself goes
/// by the link.
struct Announcer<P> {
    publish: P,
    /// What the daemon can read. The executor starts with a closed link.
    told: Option<bool>,
}

impl<P: Fn(bool) -> Result<(), Failure>> Announcer<P> {
    fn new(publish: P) -> Self {
        Self {
            publish,
            told: Some(false),
        }
    }

    fn tell(&mut self, open: bool) {
        if self.told == Some(open) {
            return;
        }
        match (self.publish)(open) {
            Ok(()) => self.told = Some(open),
            Err(error) => {
                if self.told.take().is_some() {
                    tracing::warn!(
                        condition = "host_executor_features_unpublished",
                        %error,
                        "executor could not tell its daemon about the internet link"
                    );
                }
            }
        }
    }
}

/// Only a service that asks gets a way out. The control node signs its launch
/// over the whole spec, so nothing on this machine can ask in its place.
pub(super) fn egress(spec: &PermanentSpec) -> network::Egress {
    match &spec.workload {
        PermanentConfig::Service(service) if service.internet_access => network::Egress::Outbound,
        _ => network::Egress::None,
    }
}

impl Host {
    /// Refuse a launch that asks for the internet while the link is not
    /// open. The network refuses it too, but only after the images arrived.
    pub(super) fn internet_ready(&self, egress: network::Egress) -> Result<(), Failure> {
        let open = self.internet.load(std::sync::atomic::Ordering::Acquire);
        if egress == network::Egress::Outbound && !open {
            return Err(local("host_executor_internet_unavailable"));
        }
        Ok(())
    }

    fn publish_internet(&self, open: bool) -> Result<(), Failure> {
        match &self.served {
            Some(served) => served.publish_features(open).map_err(engine_unavailable),
            None => super::super::publish_features(&self.queue.root, open),
        }
    }
}

/// Keep the link on a thread of its own, or nothing on a host without the
/// routed network.
pub(super) fn keep(host: &Host) -> Result<Option<threads::Polling>, Failure> {
    if host.settings.routed_network.is_none() {
        return Ok(None);
    }
    let (host, held) = (host.clone(), Mutex::new(None));
    let failed = std::sync::atomic::AtomicBool::new(false);
    let announcer = {
        let host = host.clone();
        Mutex::new(Announcer::new(move |open| host.publish_internet(open)))
    };
    threads::Polling::start(&threads::INTERNET_LINK, move || {
        let Some(settings) = &host.settings.routed_network else {
            return;
        };
        let result = poll(&host, settings, &held);
        // A link nobody can check counts as closed.
        let open = matches!(result, Ok(true));
        host.internet
            .store(open, std::sync::atomic::Ordering::Release);
        if let Ok(mut announcer) = announcer.lock() {
            announcer.tell(open);
        }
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

    #[test]
    fn the_daemon_hears_each_change_until_it_can_read_it() {
        let (said, broken) = (std::cell::RefCell::new(vec![]), std::cell::Cell::new(false));
        let mut announcer = Announcer::new(|open| {
            said.borrow_mut().push(open);
            if broken.get() {
                return Err(crypto_error());
            }
            Ok(())
        });
        announcer.tell(false);
        assert!(said.borrow().is_empty());
        announcer.tell(true);
        announcer.tell(true);
        assert_eq!(said.take(), [true]);
        // The link closes, and the news must not get lost.
        broken.set(true);
        announcer.tell(false);
        announcer.tell(false);
        broken.set(false);
        announcer.tell(false);
        announcer.tell(false);
        assert_eq!(said.take(), [false; 3]);
    }

    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        broken: bool,
    }

    impl Link for Fake {
        fn open(&mut self, nodes: &[Ipv4Addr]) -> Result<Internet, network::Error> {
            self.calls.push(format!("open {nodes:?}"));
            if self.broken {
                return Err(network::Error::Engine);
            }
            Ok(Internet::Closed(InternetBlock::NoRoute))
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
        assert!(calls(&mut keeper).is_empty(), "no link without an answer");
        keeper.step(false, nodes(3), now);
        assert_eq!(calls(&mut keeper), ["open [192.0.2.3]"]);
        keeper.step(false, nodes(3), now);
        assert!(calls(&mut keeper).is_empty(), "nothing changed");
        keeper.step(false, nodes(4), now);
        assert_eq!(calls(&mut keeper), ["open [192.0.2.4]"], "another node");
        // The mesh is silent while the machine changes.
        keeper.step(true, InternetLink::Unknown, now);
        keeper.step(true, InternetLink::Admitted(None), now);
        assert_eq!(calls(&mut keeper), ["open [192.0.2.4]"; 2]);
        // An older worker closes the mesh over the link.
        keeper.step(false, InternetLink::Refused, now + PERIOD);
        keeper.step(true, InternetLink::Refused, now + PERIOD);
        keeper.step(true, InternetLink::Unknown, now + PERIOD);
        assert_eq!(calls(&mut keeper), ["remove"]);
        keeper.step(false, nodes(4), now + PERIOD);
        assert_eq!(calls(&mut keeper), ["open [192.0.2.4]"]);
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
}
