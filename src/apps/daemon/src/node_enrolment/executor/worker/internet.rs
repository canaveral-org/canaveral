//! Keeps the node's internet link prepared on a routed host. The link exists
//! only beside a mesh worker that admits it, and its way out is checked again
//! after every routing or firewall change of the machine. It is open only
//! while a workload that asks is here, because opening it changes how the
//! machine treats every connection. No outcome here affects the mesh, or a
//! workload that did not ask.

use super::super::public_dns::ResolverSettings;
use super::*;
use mesh::InternetLink;
use network::{Internet, InternetChanges, InternetPath, InternetTools, Tool};
use std::sync::Condvar;

/// How soon a change in the mesh's report is seen. A change of the machine
/// ends the wait at once.
const WAIT: Duration = Duration::from_millis(500);
/// Check the cluster setting separately from the kernel routing state.
const SETTINGS_PERIOD: Duration = Duration::from_secs(10);
const SETTINGS_RETRY: Duration = Duration::from_secs(1);
const SETTINGS_BOUND: Duration = Duration::from_secs(2);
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
/// How long a launch waits for the link it asked for. Opening takes well
/// under a second.
pub(super) const OPENING: Duration = Duration::from_secs(10);

trait Link {
    fn check(
        &mut self,
        resolvers: &[Ipv4Addr],
        nodes: &[Ipv4Addr],
        asked: bool,
    ) -> Result<Internet, network::Error>;
    fn close(&mut self) -> Result<(), network::Error>;
    fn remove(&mut self) -> Result<(), network::Error>;
}

/// Docker and its iptables can come and go while the executor runs.
fn iptables() -> Result<Option<Tool>, network::Error> {
    Tool::installed("iptables")
}

impl Link for InternetPath {
    fn check(
        &mut self,
        resolvers: &[Ipv4Addr],
        nodes: &[Ipv4Addr],
        asked: bool,
    ) -> Result<Internet, network::Error> {
        match iptables() {
            Ok(tool) => self.use_iptables(tool),
            Err(error) => {
                return Err(Link::close(self).map_or(network::Error::InternetNotClosed, |()| error));
            }
        }
        if asked {
            self.open(resolvers, nodes)
        } else {
            self.prepare(resolvers, nodes)
        }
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
    /// Closed until the mesh names the other nodes and control names the resolvers.
    Shut,
    Removed,
    Failed,
}

struct Keeper<L> {
    link: L,
    /// The other nodes' addresses, which no workload may reach. Absent until
    /// the mesh has named them, and there is no new link before that.
    nodes: Option<BTreeSet<Ipv4Addr>>,
    resolvers: Vec<Ipv4Addr>,
    state: Option<State>,
    /// Whether a workload here asks for the internet.
    asked: bool,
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
            resolvers: Vec::new(),
            state: None,
            asked: false,
            refused: false,
            changed: false,
            last: None,
            failures: 0,
            next: now,
        }
    }

    /// The first workload that asks does not wait for the next check, and a
    /// link nobody needs any more closes at once.
    fn ask(&mut self, asked: bool, now: std::time::Instant) {
        if self.asked != asked {
            self.asked = asked;
            self.next = now;
        }
    }

    fn set_resolvers(&mut self, resolvers: Vec<Ipv4Addr>, now: std::time::Instant) -> bool {
        if self.resolvers == resolvers {
            return false;
        }
        self.resolvers = resolvers;
        self.next = now;
        true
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
        let Some(nodes) = self.nodes.as_ref().filter(|_| !self.resolvers.is_empty()) else {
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
        let checked = self.link.check(&self.resolvers, &nodes, self.asked);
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
            Ok(State::Checked(Internet::Open)) => tracing::info!(
                condition = "host_executor_internet_link_open",
                "the internet link is open for a service that asks for it"
            ),
            Ok(State::Checked(Internet::Ready)) => tracing::info!(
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
                "the internet link is closed while waiting for configuration"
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
        settings.namespace(host.daemon())?,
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

fn read_resolvers(host: &Host) -> Result<Vec<Ipv4Addr>, Failure> {
    let request = placement::Request::PublicDnsResolvers {
        nonce: Uuid::new_v4(),
    };
    let placement::Reply::PublicDnsResolvers { resolvers, .. } =
        threads::bounded(&host.io, SETTINGS_BOUND, host.control_request(request))?
    else {
        return Err(crypto_error());
    };
    Ok(resolvers)
}

struct ResolverRefresh {
    settings: ResolverSettings,
    next: std::time::Instant,
    failed: bool,
}

impl ResolverRefresh {
    fn open(host: &Host) -> Self {
        let (root, subject) = (&host.queue.root, host.queue.subject);
        let (settings, failed) = match ResolverSettings::open(root, subject) {
            Ok(settings) => (settings, false),
            Err(error) => {
                warn_resolvers(&error);
                (ResolverSettings::empty(root, subject), true)
            }
        };
        Self {
            settings,
            next: std::time::Instant::now(),
            failed,
        }
    }

    fn poll(&mut self, host: &Host, now: std::time::Instant) {
        if now < self.next {
            return;
        }
        let result = self.settings.refresh(read_resolvers(host));
        let failed = result.is_err();
        if failed != self.failed {
            match result {
                Err(error) => warn_resolvers(&error),
                Ok(_) => tracing::info!(
                    condition = "host_executor_public_dns_restored",
                    "control supplies public DNS resolvers again"
                ),
            }
        }
        self.failed = failed;
        self.next = now
            + if self.settings.resolvers().is_empty() {
                SETTINGS_RETRY
            } else {
                SETTINGS_PERIOD
            };
    }
}

fn warn_resolvers(error: &Failure) {
    tracing::warn!(
        condition = "host_executor_public_dns_unavailable",
        %error,
        "public DNS resolver settings could not be refreshed"
    );
}

/// What the link offers after this look at it, if it was checked.
fn poll(
    host: &Host,
    settings: &routed::Settings,
    held: &Mutex<Held>,
    refresh: &Mutex<ResolverRefresh>,
) -> Result<Option<Internet>, Failure> {
    let taken = held.lock().map_err(|_| crypto_error())?.take();
    let starting = taken.is_none();
    let (mut keeper, changes) = match taken {
        Some(held) => held,
        None => {
            let mut path = open_path(host, settings)?;
            // Listening starts before the first check, so no change is missed.
            let changes = InternetChanges::listen().map_err(|error| unwatched(&mut path, error))?;
            (Keeper::new(path, std::time::Instant::now()), changes)
        }
    };
    let now = std::time::Instant::now();
    let mut refresh = refresh.lock().map_err(|_| crypto_error())?;
    // Recheck a retained link with the saved resolvers before waiting on a
    // network read. The next poll starts refreshing them from control.
    if !starting || refresh.settings.resolvers().is_empty() {
        refresh.poll(host, now);
    }
    let resolvers_changed = keeper.set_resolvers(refresh.settings.resolvers().to_vec(), now);
    drop(refresh);
    let asked = host.internet.asked();
    let wait = if resolvers_changed || keeper.changed || keeper.asked != asked {
        Duration::ZERO
    } else {
        WAIT
    };
    let changed = changes
        .wait(wait)
        .map_err(|error| unwatched(&mut keeper.link, error))?;
    let mesh = mesh::internet_link(&settings.mesh_runtime, &host.state_dir, host.daemon_uid());
    let now = std::time::Instant::now();
    keeper.ask(asked, now);
    keeper.step(changed, mesh, now);
    if resolvers_changed {
        host.dns
            .use_public_resolvers(&keeper.resolvers)
            .map_err(engine_unavailable)?;
    }
    let offered = match keeper.state {
        Some(State::Checked(offered)) => Some(offered),
        _ => None,
    };
    if keeper.changed {
        std::thread::sleep(PAUSE);
    }
    *held.lock().map_err(|_| crypto_error())? = Some((keeper, changes));
    Ok(offered)
}

/// The link as the rest of the executor sees it.
#[derive(Default)]
pub(super) struct Access(Mutex<Shared>, Condvar);

#[derive(Default)]
struct Shared {
    /// The copies here that ask for the internet, from before their launch
    /// until they ended.
    asking: usize,
    offered: Option<Internet>,
}

impl Access {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        // Both fields are whole at any time.
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the link has to be open. Once nobody asks it closes, so the
    /// next copy that asks waits until it is open again.
    fn asked(&self) -> bool {
        let mut shared = self.shared();
        if shared.asking == 0 && shared.offered == Some(Internet::Open) {
            shared.offered = Some(Internet::Ready);
        }
        shared.asking > 0
    }

    fn offer(&self, offered: Option<Internet>) {
        self.shared().offered = offered;
        self.1.notify_all();
    }

    /// Ask for the link for one copy, or refuse at once where the last check
    /// found no way out.
    pub(super) fn ask(self: &Arc<Self>) -> Result<Asking, Failure> {
        let mut shared = self.shared();
        if !matches!(shared.offered, Some(Internet::Ready | Internet::Open)) {
            return Err(local(UNAVAILABLE));
        }
        shared.asking += 1;
        Ok(Asking(Arc::clone(self)))
    }

    /// Ask for a copy that runs since before this executor started. It goes
    /// on whether or not there is a link, and gets the link back once a check
    /// allows it.
    pub(super) fn still_asks(self: &Arc<Self>) -> Asking {
        self.shared().asking += 1;
        Asking(Arc::clone(self))
    }
}

const UNAVAILABLE: &str = "host_executor_internet_unavailable";

/// Keeps the link open for one copy.
pub(super) struct Asking(Arc<Access>);

impl Asking {
    /// Returns once the link is open. The network refuses the copy without
    /// one, and this names the reason.
    pub(super) fn opened(&self, limit: Duration) -> Result<(), Failure> {
        let waits = |shared: &mut Shared| shared.offered == Some(Internet::Ready);
        let (shared, _) = self
            .0
             .1
            .wait_timeout_while(self.0.shared(), limit, waits)
            .map_err(engine_unavailable)?;
        match shared.offered {
            Some(Internet::Open) => Ok(()),
            _ => Err(local(UNAVAILABLE)),
        }
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.0.shared().asking -= 1;
    }
}

/// Tells the daemon whether this machine can offer the internet, and repeats
/// it until the daemon can read it. It only keeps the control node from
/// placing a service here for nothing: the executor itself goes by the link.
struct Announcer<P> {
    publish: P,
    /// What the daemon can read. The executor starts without a checked link.
    told: Option<bool>,
}

impl<P: Fn(bool) -> Result<(), Failure>> Announcer<P> {
    fn new(publish: P) -> Self {
        Self {
            publish,
            told: Some(false),
        }
    }

    fn tell(&mut self, ready: bool) {
        if self.told == Some(ready) {
            return;
        }
        match (self.publish)(ready) {
            Ok(()) => self.told = Some(ready),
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

/// Only a service that asks gets a way out. The control node authorizes each
/// launch over the whole spec, so nothing on this machine can ask for it.
pub(super) fn egress(spec: &PermanentSpec) -> network::Egress {
    match &spec.workload {
        PermanentConfig::Service(service) if service.internet_access => network::Egress::Outbound,
        _ => network::Egress::None,
    }
}

/// Keep the link on a thread of its own, or nothing on a host without the
/// routed network.
pub(super) fn keep(host: &Host) -> Result<Option<threads::Polling>, Failure> {
    if host.settings.routed_network.is_none() {
        return Ok(None);
    }
    let refresh = ResolverRefresh::open(host);
    host.dns
        .use_public_resolvers(refresh.settings.resolvers())
        .map_err(engine_unavailable)?;
    let refresh = Mutex::new(refresh);
    let (host, held) = (host.clone(), Mutex::new(None));
    let failed = std::sync::atomic::AtomicBool::new(false);
    let announcer = {
        let host = host.clone();
        Mutex::new(Announcer::new(move |ready| {
            host.offers.publish(Some(ready))
        }))
    };
    threads::Polling::start(&threads::INTERNET_LINK, move || {
        let Some(settings) = &host.settings.routed_network else {
            return;
        };
        let result = poll(&host, settings, &held, &refresh);
        // A link nobody can check is no offer.
        let offered = result.as_ref().ok().copied().flatten();
        host.internet.offer(offered);
        if let Ok(mut announcer) = announcer.lock() {
            announcer.tell(matches!(offered, Some(Internet::Ready | Internet::Open)));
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
    fn the_link_opens_for_the_first_that_asks_and_closes_after_the_last() {
        let now = std::time::Instant::now();
        let mut keeper = test_keeper(now);
        keeper.step(false, nodes(3), now);
        for (asked, call) in [(true, "open [192.0.2.3]"), (false, "prepare [192.0.2.3]")] {
            calls(&mut keeper);
            for _ in 0..2 {
                keeper.ask(asked, now);
                keeper.step(false, InternetLink::Unknown, now);
            }
            assert_eq!(calls(&mut keeper), [call]);
        }
    }

    #[test]
    fn a_copy_that_asks_starts_only_beside_an_open_link() {
        let access = Arc::new(Access::default());
        let short = Duration::from_millis(1);
        for offered in [None, Some(Internet::Closed(InternetBlock::NoRoute))] {
            access.offer(offered);
            assert!(access.ask().is_err(), "{offered:?}");
        }
        assert!(!access.asked(), "a refused copy asks for nothing");
        access.offer(Some(Internet::Ready));
        let (first, second) = (access.ask().unwrap(), access.ask().unwrap());
        assert!(access.asked());
        assert!(
            first.opened(short).is_err(),
            "the link did not open in time"
        );
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| second.opened(OPENING));
            access.offer(Some(Internet::Open));
            waiting.join().unwrap().unwrap();
        });
        // It closed while the images were on their way.
        access.offer(None);
        assert!(first.opened(OPENING).is_err());
        drop(first);
        assert!(access.asked());
        access.offer(Some(Internet::Open));
        drop(second);
        assert!(!access.asked());
        // The link is closing now, although the last check left it open.
        assert!(access.ask().unwrap().opened(short).is_err());
    }

    #[test]
    fn a_copy_from_before_a_restart_gets_its_link_back() {
        let access = Arc::new(Access::default());
        let running = access.still_asks();
        assert!(access.asked(), "before any check");
        access.offer(Some(Internet::Closed(InternetBlock::NoRoute)));
        assert!(access.asked(), "it still runs");
        drop(running);
        assert!(!access.asked());
    }

    #[test]
    fn only_a_service_with_the_setting_gets_a_way_out() {
        let (_, dispatch) = crate::node_enrolment::executor::tests::fixture();
        let mut spec = dispatch.spec;
        assert_eq!(egress(&spec), network::Egress::None);
        let PermanentConfig::Service(service) = &mut spec.workload else {
            panic!("a service");
        };
        service.internet_access = true;
        assert_eq!(egress(&spec), network::Egress::Outbound);
    }

    #[test]
    fn the_daemon_hears_each_change_until_it_can_read_it() {
        let (said, broken) = (std::cell::RefCell::new(vec![]), std::cell::Cell::new(false));
        let mut announcer = Announcer::new(|ready| {
            said.borrow_mut().push(ready);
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
        used_resolvers: Vec<Ipv4Addr>,
    }

    impl Link for Fake {
        fn check(
            &mut self,
            resolvers: &[Ipv4Addr],
            nodes: &[Ipv4Addr],
            asked: bool,
        ) -> Result<Internet, network::Error> {
            self.used_resolvers = resolvers.to_vec();
            let check = if asked { "open" } else { "prepare" };
            self.calls.push(format!("{check} {nodes:?}"));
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

    fn test_keeper(now: std::time::Instant) -> Keeper<Fake> {
        let mut keeper = Keeper::new(Fake::default(), now);
        use canaveral_domain::settings::{public_dns_resolvers, SettingChoices};

        keeper.set_resolvers(public_dns_resolvers(&SettingChoices::default()), now);
        keeper
    }

    #[test]
    fn a_new_public_dns_setting_rechecks_the_existing_link() {
        let now = std::time::Instant::now();
        let dir = tempfile::tempdir().unwrap();
        let subject = super::super::super::tests::fixture().0;
        let mut saved = ResolverSettings::open(dir.path(), subject).unwrap();
        assert!(saved.refresh(Err(Failure::Network)).is_err());
        let mut without_resolvers = Keeper::new(Fake::default(), now);
        assert!(!without_resolvers.set_resolvers(saved.resolvers().to_vec(), now));
        without_resolvers.step(false, nodes(3), now);
        assert_eq!(calls(&mut without_resolvers), ["close"]);

        let first = vec![Ipv4Addr::new(8, 8, 8, 8)];
        assert!(saved.refresh(Ok(first.clone())).unwrap());
        let mut saved = ResolverSettings::open(dir.path(), subject).unwrap();
        assert!(saved.refresh(Err(Failure::Network)).is_err());

        let mut keeper = Keeper::new(Fake::default(), now);
        assert!(keeper.set_resolvers(saved.resolvers().to_vec(), now));
        keeper.step(false, nodes(3), now);
        assert_eq!(keeper.link.used_resolvers, first);
        assert_eq!(calls(&mut keeper), ["prepare [192.0.2.3]"]);
        keeper.ask(true, now);
        keeper.step(false, nodes(3), now);
        calls(&mut keeper);
        let second = vec![Ipv4Addr::new(9, 9, 9, 9), Ipv4Addr::new(1, 0, 0, 1)];
        assert!(keeper.set_resolvers(second.clone(), now));
        keeper.step(false, nodes(3), now);
        assert_eq!(keeper.link.used_resolvers, second);
        assert_eq!(calls(&mut keeper), ["open [192.0.2.3]"]);
        assert!(!keeper.set_resolvers(second, now));
        keeper.step(false, nodes(3), now);
        assert!(calls(&mut keeper).is_empty());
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
        let mut keeper = test_keeper(now);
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
            let mut keeper = test_keeper(now);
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
        let mut keeper = test_keeper(now);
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
        let mut keeper = test_keeper(now);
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
        let mut keeper = test_keeper(now);
        keeper.link.broken = true;
        keeper.step(false, InternetLink::Unknown, now);
        keeper.step(false, InternetLink::Unknown, now);
        keeper.step(false, InternetLink::Unknown, now + RETRY);
        assert_eq!(calls(&mut keeper), ["close"; 2]);
    }
}
