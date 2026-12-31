//! The cluster as a map: each machine with how full it is and what runs on
//! it, and the work that waits for a machine. It holds only what the API
//! reports, and leaves out what it does not.

use std::collections::{BTreeMap, HashMap};

use canaveral_sdk::types::{
    HostRoleV1, HostnameStatus, Id, MetricsReason, MetricsState, Node, NodeInventoryPlatform,
    NodeMetrics, NodeState, NodeUsage, PermanentConditionType, PermanentReplicaState,
    PermanentResourceAmounts, PermanentState, PlacementBlockReason, RemotePlacementStep,
    RouteResource, ServiceResource, VmResource, VolumeCondition, VolumePlacement, VolumeResource,
    VolumeState,
};

use super::{
    look::Tone,
    route::Route,
    services::{self, CopyState},
    text::services::copy_tone,
};

/// A node reports every 15 seconds. The installation counts one as gone after
/// three reports, and so does the map.
const AWAY_AFTER: u64 = 45;

/// What runs in the projects that the account can see.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    /// With the placement of each copy, as one service is read.
    pub services: Vec<ServiceResource>,
    pub vms: Vec<VmResource>,
    pub volumes: Vec<VolumeResource>,
    /// The addresses, and the claims of those with a hostname. The map has no
    /// place for them, so only Home reads them.
    pub routes: Vec<RouteResource>,
    pub hostnames: Vec<HostnameStatus>,
    /// The name of each project that these are in.
    pub projects: HashMap<Id, String>,
    /// How many projects the account cannot see inside.
    pub hidden: u64,
}

/// What a machine is drawn as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A small board computer.
    Board,
    SmallPc,
    Server,
    Mac,
    /// What it reports fits none of the others.
    Plain,
}

/// Part of a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    pub part: u64,
    pub whole: u64,
}

impl Share {
    pub fn new(part: u64, whole: u64) -> Option<Self> {
        (whole > 0).then_some(Self { part, whole })
    }

    /// Between 0 and 1. A little is never written as nothing.
    pub fn fraction(self) -> f32 {
        let least = if self.part > 0 { 0.01 } else { 0. };
        (self.part as f64 / self.whole as f64).clamp(least, 1.) as f32
    }

    pub fn percent(self) -> u64 {
        let percent = (self.part as f64 / self.whole as f64 * 100.).round() as u64;
        percent.max(u64::from(self.part > 0))
    }
}

/// How full a machine is in one way. What is not known is left out, which is
/// not the same as nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gauge {
    /// As it was measured. For a machine that is gone these are its last
    /// numbers, and for any other they are of now.
    pub used: Option<Share>,
    pub reserved: Option<Share>,
}

/// Why nobody knows what a machine uses now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmeasured {
    pub reason: Option<MetricsReason>,
    /// The words of the installation.
    pub message: Option<String>,
}

/// How a machine is, the most important thing first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Removed,
    Joining,
    /// It has not reported for this many seconds.
    Away(u64),
    Unwell,
    /// It is kept out of the cluster.
    Fenced,
    /// It takes no new work.
    Draining,
    /// More is reserved than its budgets hold.
    Overcommitted,
    /// It only runs the cluster, and such a machine sends no reports. So its
    /// silence says nothing about it.
    Unheard,
    /// It is there, and never said that it is well.
    Unreported,
    /// It only runs the cluster, and it is there. More than that it never says.
    Control,
    Working,
}

impl Condition {
    pub fn tone(self) -> Tone {
        match self {
            Self::Removed | Self::Unheard | Self::Unreported => Tone::Idle,
            Self::Joining | Self::Draining => Tone::Busy,
            Self::Overcommitted => Tone::Warning,
            Self::Away(_) | Self::Unwell | Self::Fenced => Tone::Danger,
            Self::Control | Self::Working => Tone::Active,
        }
    }

    /// Whether what the machine reported last may no longer hold.
    pub fn is_gone(self) -> bool {
        matches!(self, Self::Away(_) | Self::Removed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    App,
    Vm,
    Volume,
}

/// What one copy of an app reserves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// In thousandths of a CPU.
    pub processor: u64,
    pub memory: u64,
}

/// An app, a virtual machine or a volume, on one machine or on none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tile {
    /// The app that it belongs to. A virtual machine is one by itself, and so
    /// is a volume that no app uses.
    pub app: Id,
    pub kind: Kind,
    /// The name of the app, or none for a volume that no app uses.
    pub name: Option<String>,
    /// Which of the colours it has. See [`colours`].
    pub colour: usize,
    /// How many copies of the app are here.
    pub copies: usize,
    /// The size of a volume.
    pub bytes: Option<u64>,
    /// What each copy of an app reserves.
    pub room: Option<Room>,
    /// Whether it has a volume. It then stays on the machine that has its
    /// data.
    pub keeps_data: bool,
    /// Whether it is being removed.
    pub removing: bool,
    /// The worst of its copies.
    pub tone: Tone,
    /// The name of its project, because two can have an app of the same name.
    pub project: Option<String>,
    /// Its own screen, for what has one.
    pub opens: Option<Route>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    pub id: Id,
    pub name: String,
    pub shape: Shape,
    /// Whether it is one of those that run the cluster.
    pub control: bool,
    pub cpus: u64,
    pub memory_bytes: u64,
    /// When it was last heard from.
    pub reported_at: u64,
    pub condition: Condition,
    /// Whether its budget for permanent work holds anything, so that new apps
    /// can come here.
    pub takes_apps: bool,
    /// Whether it only runs the cluster. There is then nothing to say about
    /// how full it is.
    pub only_control: bool,
    pub processor: Gauge,
    pub memory: Gauge,
    /// Why there is no measurement of now, where the installation says so.
    pub unmeasured: Option<Unmeasured>,
    /// What is in use on its disk, where it reports that.
    pub disk: Option<Share>,
    pub tiles: Vec<Tile>,
    /// Whether more can run here than the tiles say.
    pub unseen: bool,
    /// Whether a virtual machine can be here that has no tile.
    pub vms: bool,
    /// Whether such a one can have a disk, which stays here too.
    pub vm_disks: bool,
    /// Whether it can have public addresses.
    pub public: bool,
    /// Whether it is certain that nothing runs here. Without tiles that is so
    /// only when nothing is reserved either, and nothing is out of sight.
    pub empty: bool,
}

/// What becomes of what runs on a machine when it is emptied.
#[derive(Debug, PartialEq)]
pub struct Leaving<'a> {
    /// Another machine takes over before they stop here.
    pub moves: Vec<&'a Tile>,
    /// These are not well now, so nothing keeps them up while they move.
    pub unwell: Vec<&'a Tile>,
    /// These stop until the machine is used again, because their data is here.
    pub stops: Vec<&'a Tile>,
    /// These virtual machines stop, and start again on another machine.
    pub restarts: Vec<&'a Tile>,
}

impl Machine {
    pub fn leaving(&self) -> Leaving<'_> {
        let runs = self.tiles.iter().filter(|tile| tile.kind != Kind::Volume);
        let (stops, goes): (Vec<_>, Vec<_>) = runs.partition(|tile| tile.keeps_data);
        let (restarts, moves): (Vec<_>, Vec<_>) =
            goes.into_iter().partition(|tile| tile.kind == Kind::Vm);
        let (moves, unwell) = moves
            .into_iter()
            .partition(|tile| tile.tone == Tone::Active);
        Leaving {
            moves,
            unwell,
            stops,
            restarts,
        }
    }
}

/// Why work is on no machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Blocked(PlacementBlockReason),
    /// A machine is being chosen.
    Choosing,
}

impl Reason {
    fn tone(&self) -> Tone {
        match self {
            Self::Blocked(reason) => copy_tone(&CopyState::Blocked(reason.clone())),
            Self::Choosing => copy_tone(&CopyState::Waiting),
        }
    }
}

/// Copies of one app, or a virtual machine, that no machine has yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub tile: Tile,
    pub reason: Reason,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClusterMap {
    pub machines: Vec<Machine>,
    pub waiting: Vec<Waiting>,
    /// What runs without the API saying on which machine.
    pub elsewhere: Vec<Tile>,
}

impl ClusterMap {
    /// On how many machines the app is, with its name.
    pub fn spread(&self, app: Id) -> Option<(&Tile, usize)> {
        let of = |tile: &&Tile| tile.app == app && tile.kind != Kind::Volume;
        let machines = self.machines.iter();
        let here = machines.filter_map(|machine| machine.tiles.iter().find(of));
        let machines = here.clone().count();
        let nowhere = self.waiting.iter().map(|waiting| &waiting.tile);
        let tile = here.chain(nowhere).chain(&self.elsewhere).find(of)?;
        Some((tile, machines))
    }

    /// One tile for each app on the machines, by name.
    pub fn apps(&self) -> Vec<&Tile> {
        let tiles = self.machines.iter().flat_map(|machine| &machine.tiles);
        let mut apps: Vec<&Tile> = Vec::new();
        for tile in tiles.filter(|tile| tile.kind != Kind::Volume || tile.name.is_none()) {
            if !apps.iter().any(|known| known.app == tile.app) {
                apps.push(tile);
            }
        }
        apps.sort_by_key(|tile| &tile.name);
        apps
    }
}

/// The most tiles that a card shows. The rest is a number.
const TILES: usize = 6;
/// The same for the small squares of a `dense` map.
const SQUARES: usize = 12;

/// Which `tiles` a card shows, and how many more there are. On a `dense` map
/// the app that is `lit` up is one of them if it is there at all.
pub fn shown(tiles: &[Tile], dense: bool, lit: Option<Id>) -> (Vec<&Tile>, usize) {
    let most = if dense { SQUARES } else { TILES };
    // One more in place of a number that would say "+1".
    if tiles.len() <= most + 1 {
        return (tiles.iter().collect(), 0);
    }
    let (first, rest) = tiles.split_at(most);
    let mut shown: Vec<_> = first.iter().collect();
    // A tile with a name can take another line, which moves the cards below
    // it away from the pointer. Squares are all in one line.
    if dense && hides(tiles, &shown, lit) {
        // In the last place, so that the others stay where they are.
        let hidden = rest.iter().find(|tile| Some(tile.app) == lit);
        if let (Some(hidden), Some(last)) = (hidden, shown.last_mut()) {
            *last = hidden;
        }
    }
    (shown, rest.len())
}

/// Whether `lit` is one of the `tiles`, and none of those that are `shown`.
pub fn hides(tiles: &[Tile], shown: &[&Tile], lit: Option<Id>) -> bool {
    let is = |tile: &Tile| Some(tile.app) == lit;
    tiles.iter().any(is) && !shown.iter().any(|tile| is(tile))
}

/// How many colours the apps share.
pub const COLOURS: usize = 7;

/// A colour for each app. An app keeps its colour while others come and go,
/// unless two would share one that is still free.
fn colours(mut apps: Vec<Id>) -> HashMap<Id, usize> {
    apps.sort_unstable();
    apps.dedup();
    let mut taken = [0_usize; COLOURS];
    apps.into_iter()
        .map(|app| {
            let own = app
                .to_string()
                .bytes()
                .fold(0_usize, |sum, byte| (sum * 31 + usize::from(byte)) % 9973)
                % COLOURS;
            let least = *taken.iter().min().expect("there are colours");
            let colour = (0..COLOURS)
                .map(|step| (own + step) % COLOURS)
                .find(|colour| taken[*colour] == least)
                .expect("one is taken least");
            taken[colour] += 1;
            (app, colour)
        })
        .collect()
}

fn shape(node: &Node) -> Shape {
    const GIB: u64 = 1 << 30;
    let inventory = &node.inventory;
    let (cpus, memory) = (inventory.logical_cpus, inventory.memory_bytes);
    match (&inventory.platform, inventory.architecture.as_str()) {
        (NodeInventoryPlatform::Macos, _) => Shape::Mac,
        _ if cpus >= 32 || memory > 80 * GIB => Shape::Server,
        (NodeInventoryPlatform::Linux, "aarch64") if cpus <= 8 && memory <= 16 * GIB => {
            Shape::Board
        }
        (NodeInventoryPlatform::Linux, "x86_64") => Shape::SmallPc,
        _ => Shape::Plain,
    }
}

fn condition(node: &Node, now: u64) -> Condition {
    let cluster = &node.cluster;
    let silent = now.saturating_sub(node.inventory.reported_at);
    let unwell = node
        .inventory
        .health
        .as_ref()
        .is_some_and(|health| !health.healthy);
    match cluster.state {
        NodeState::Removed => Condition::Removed,
        NodeState::Joining => Condition::Joining,
        _ if silent > AWAY_AFTER => Condition::Away(silent),
        _ if cluster.placement.fenced => Condition::Fenced,
        _ if unwell => Condition::Unwell,
        _ if cluster.placement.draining => Condition::Draining,
        _ if cluster.over_committed => Condition::Overcommitted,
        _ => Condition::Working,
    }
}

fn machine(
    node: &Node,
    usage: Option<&NodeUsage>,
    metrics: Option<&NodeMetrics>,
    now: u64,
    answered: bool,
) -> Machine {
    let inventory = &node.inventory;
    let budget = &node.cluster.budgets.permanent;
    let takes_apps = budget.cpu_millicores > 0 && budget.memory_bytes > 0;
    let reserved = |pick: fn(&canaveral_sdk::types::ResourceAmounts) -> u64| {
        usage.map(|usage| {
            pick(&usage.permanent.reserved).saturating_add(pick(&usage.ephemeral.reserved))
        })
    };
    let processor = reserved(|amounts| amounts.cpu_millicores)
        .and_then(|part| Share::new(part, inventory.logical_cpus.saturating_mul(1000)));
    let memory = reserved(|amounts| amounts.memory_bytes)
        .and_then(|part| Share::new(part, inventory.memory_bytes));
    let beyond = |share: Option<Share>| share.is_some_and(|share| share.part > share.whole);
    let reserves = |share: Option<Share>| share.is_some_and(|share| share.part > 0);
    // Its roles do not tell: the first machine has a role for work from the
    // start. A machine that does work reports its disk and its health.
    let reports = inventory.disk.is_some() || inventory.health.is_some();
    let roles = &node.cluster.roles;
    let only_control = roles.control
        && (roles.host.is_empty() || (!takes_apps && !reports))
        && !reserves(processor)
        && !reserves(memory);
    let current = metrics.is_some_and(|metrics| metrics.state == MetricsState::Current);
    let said = match condition(node, now) {
        // Anything at all is more than a budget of nothing. That says that no
        // budget was set, and not that the machine is too full.
        Condition::Overcommitted if !takes_apps && !beyond(processor) && !beyond(memory) => {
            Condition::Working
        }
        condition => condition,
    };
    // It never renews its record, so a new one says nothing about it either.
    let control = if answered || current {
        Condition::Control
    } else {
        Condition::Unheard
    };
    let condition = match said {
        // What the cluster has on record about it holds without its reports.
        Condition::Away(_) if only_control => match condition(node, inventory.reported_at) {
            known @ (Condition::Fenced | Condition::Unwell | Condition::Draining) => known,
            _ => control,
        },
        Condition::Working if only_control => control,
        // Nothing says that it is well, however new its record is. One that has
        // room set aside for apps can still lack the role that reports it.
        Condition::Working if inventory.health.is_none() => Condition::Unreported,
        condition => condition,
    };
    let unmeasured = metrics.filter(|_| !current).map(|metrics| Unmeasured {
        reason: metrics.reason.clone(),
        message: metrics.message.clone(),
    });
    // Old numbers are of no use, except where there will be no newer ones.
    let metrics = metrics.filter(|_| current || condition.is_gone());
    let latest = metrics.and_then(|metrics| Some((metrics.latest.as_ref()?, &metrics.capacity)));
    Machine {
        id: node.id,
        name: node.name.clone(),
        shape: shape(node),
        control: node.cluster.roles.control,
        cpus: inventory.logical_cpus,
        memory_bytes: inventory.memory_bytes,
        reported_at: inventory.reported_at,
        condition,
        takes_apps,
        only_control,
        processor: Gauge {
            used: latest.and_then(|(latest, capacity)| {
                Share::new(latest.cpu_millicores?, capacity.cpu_millicores)
            }),
            reserved: processor,
        },
        memory: Gauge {
            used: latest.and_then(|(latest, capacity)| {
                Share::new(latest.memory_bytes?, capacity.memory_bytes)
            }),
            reserved: memory,
        },
        unmeasured,
        disk: inventory.disk.as_ref().and_then(|disk| {
            let used = disk.total_bytes.saturating_sub(disk.available_bytes);
            Share::new(used, disk.total_bytes)
        }),
        tiles: Vec::new(),
        unseen: true,
        vms: roles.host.contains(&HostRoleV1::Vm),
        vm_disks: true,
        public: roles.host.contains(&HostRoleV1::Ingress),
        empty: false,
    }
}

/// What its machine said last about `vm`.
fn last_state(vm: &VmResource) -> Option<&PermanentReplicaState> {
    let newest = vm
        .observed
        .iter()
        .max_by_key(|report| (report.generation, report.permit_id, report.sequence));
    newest.map(|report| &report.state)
}

/// Whether its machine said something about `vm` as it has to be now.
fn is_current(vm: &VmResource) -> bool {
    let mut reports = vm.observed.iter();
    reports.any(|report| report.generation == vm.generation)
}

/// Whether `vm` has to be off.
fn is_off(vm: &VmResource) -> bool {
    vm.spec.workload.config.stopped == Some(true)
}

fn vm_tone(vm: &VmResource) -> Tone {
    // Its machine is out of reach, so its last report may no longer hold.
    let uncertain = vm
        .conditions
        .iter()
        .any(|condition| condition.r#type == PermanentConditionType::HostUncertain);
    match last_state(vm) {
        _ if vm.state == PermanentState::Deleting || is_off(vm) => Tone::Busy,
        Some(PermanentReplicaState::Stopped) => Tone::Danger,
        _ if uncertain => Tone::Warning,
        // The version before an edit says nothing about this one.
        Some(PermanentReplicaState::Ready) if !is_current(vm) => Tone::Busy,
        Some(PermanentReplicaState::Ready) => Tone::Active,
        Some(PermanentReplicaState::Starting | PermanentReplicaState::NotReady) => Tone::Busy,
        Some(PermanentReplicaState::Uncertain) => Tone::Warning,
        _ => Tone::Idle,
    }
}

fn volume_tone(volume: &VolumeResource) -> Tone {
    use VolumeCondition::*;
    let broken = |condition: &VolumeCondition| {
        matches!(
            condition,
            DetachUnconfirmed | Unavailable | EngineRefused | StaleCopy
        )
    };
    let busy = |condition: &VolumeCondition| !matches!(condition, ManagementDrift | NearlyFull);
    if volume.conditions.iter().any(broken) {
        Tone::Danger
    } else if volume.conditions.contains(&NodeFull) {
        Tone::Warning
    } else if volume.conditions.iter().any(busy) || volume.state == VolumeState::Deleting {
        Tone::Busy
    } else if volume.conditions.contains(&NearlyFull) {
        Tone::Warning
    } else if volume.observed.is_some() {
        Tone::Active
    } else {
        Tone::Idle
    }
}

/// The newest report of all machines, or the clock of this computer where
/// that is earlier. A clock that is ahead, here or on one machine, then makes
/// no machine look away.
fn now(nodes: &[Node], clock: u64) -> u64 {
    let newest = nodes.iter().map(|node| node.inventory.reported_at).max();
    newest.map_or(clock, |newest| newest.min(clock))
}

/// The machine that these answers came from, when only one runs the cluster.
/// It is here, even if it takes no apps and so sends no reports about itself.
fn answered(nodes: &[Node]) -> Option<Id> {
    let mut control = nodes
        .iter()
        .filter(|node| node.cluster.roles.control && node.cluster.state != NodeState::Removed);
    let only = control.next()?;
    control.next().is_none().then_some(only.id)
}

/// A name to sort by, with its numbers as numbers: "rack 2" before "rack 10".
fn natural(name: &str) -> Vec<(String, u64)> {
    let mut parts = vec![(String::new(), 0_u64)];
    let mut in_number = false;
    for letter in name.to_lowercase().chars() {
        if let Some(digit) = letter.to_digit(10) {
            let number = &mut parts.last_mut().expect("there is a part").1;
            *number = number.saturating_mul(10).saturating_add(digit.into());
            in_number = true;
        } else {
            if in_number {
                parts.push((String::new(), 0));
                in_number = false;
            }
            parts.last_mut().expect("there is a part").0.push(letter);
        }
    }
    parts
}

/// The map of `nodes`. `usage` holds what is reserved on those that are read,
/// `metrics` what those that are measured use, `work` is what runs once that is, and `clock` is the time here.
pub fn map(
    nodes: &[Node],
    usage: &HashMap<Id, NodeUsage>,
    metrics: &HashMap<Id, NodeMetrics>,
    work: Option<&Work>,
    clock: u64,
) -> ClusterMap {
    let now = now(nodes, clock);
    let answered = answered(nodes);
    let mut machines: Vec<_> = nodes
        .iter()
        .map(|node| {
            let answered = answered == Some(node.id);
            let now = if answered {
                node.inventory.reported_at
            } else {
                now
            };
            let (usage, metrics) = (usage.get(&node.id), metrics.get(&node.id));
            machine(node, usage, metrics, now, answered)
        })
        .collect();
    machines.sort_by_cached_key(|machine| {
        let removed = machine.condition == Condition::Removed;
        (
            removed,
            !machine.control,
            natural(&machine.name),
            machine.id,
        )
    });
    let mut map = ClusterMap {
        machines,
        ..ClusterMap::default()
    };
    if let Some(work) = work {
        place(&mut map, work, true);
    }
    map
}

/// The same for someone who may not see the machines. All that runs is
/// elsewhere then, and is as well as it says itself.
pub fn without_machines(work: &Work) -> ClusterMap {
    let mut map = ClusterMap::default();
    place(&mut map, work, false);
    map
}

/// Puts what runs where it is. `listed` is whether the machines are known, so
/// that one that is not among them is gone.
fn place(map: &mut ClusterMap, work: &Work, listed: bool) {
    // The app that uses each volume, and where that app runs.
    let mut users: HashMap<Id, &ServiceResource> = HashMap::new();
    for service in &work.services {
        for container in &service.spec.workload.config.containers {
            for volume in &container.volumes {
                users.entry(volume.id).or_insert(service);
            }
        }
    }
    let vm_users: HashMap<Id, &VmResource> = work
        .vms
        .iter()
        .flat_map(|vm| {
            let volumes = &vm.spec.workload.config.volumes;
            volumes.iter().map(move |volume| (volume.id, vm))
        })
        .collect();
    let owner = |volume: &VolumeResource| {
        let service = users
            .get(&volume.id)
            .map(|user| (user.id, user.spec.name.clone()));
        service.or_else(|| {
            let vm = vm_users.get(&volume.id)?;
            Some((vm.id, vm.spec.name.clone()))
        })
    };
    let apps = work.services.iter().map(|service| service.id);
    let apps = apps.chain(work.vms.iter().map(|vm| vm.id)).chain(
        work.volumes
            .iter()
            .filter(|volume| owner(volume).is_none())
            .map(|volume| volume.id),
    );
    let colours = colours(apps.collect());
    let project = |id: Id| work.projects.get(&id).cloned();

    let mut placed: HashMap<Id, Vec<Tile>> = HashMap::new();
    let mut homes: HashMap<Id, Vec<Id>> = HashMap::new();
    for service in &work.services {
        let containers = &service.spec.workload.config.containers;
        let sum = |pick: fn(&PermanentResourceAmounts) -> u64| {
            let each = containers
                .iter()
                .map(|container| pick(&container.resources));
            each.fold(0, u64::saturating_add)
        };
        let room = Room {
            processor: sum(|amounts| amounts.cpu_millicores),
            memory: sum(|amounts| amounts.memory_bytes),
        };
        let tile = |copies: usize, tone| Tile {
            app: service.id,
            kind: Kind::App,
            name: Some(service.spec.name.clone()),
            colour: colours[&service.id],
            copies,
            bytes: None,
            room: Some(room),
            keeps_data: containers
                .iter()
                .any(|container| !container.volumes.is_empty()),
            removing: service.state == PermanentState::Deleting,
            tone,
            project: project(service.project.project_id),
            opens: Some(Route::Service(
                service.project.organisation_id,
                service.project.project_id,
                service.id,
            )),
        };
        let mut here: BTreeMap<Id, (usize, Tone)> = BTreeMap::new();
        let mut unknown = (0, Tone::Active);
        let mut waiting: Vec<(Reason, usize, Tone)> = Vec::new();
        for copy in services::copies(service) {
            let tone = copy_tone(&copy.state);
            let reason = match (&copy.state, copy.node) {
                (_, Some(node)) => {
                    let entry = here.entry(node).or_insert((0, Tone::Active));
                    *entry = (entry.0 + 1, entry.1.max(tone));
                    continue;
                }
                (CopyState::Blocked(reason), None) => Reason::Blocked(reason.clone()),
                (CopyState::Waiting, None) => Reason::Choosing,
                _ => {
                    unknown = (unknown.0 + 1, unknown.1.max(tone));
                    continue;
                }
            };
            match waiting.iter_mut().find(|(known, ..)| *known == reason) {
                Some((_, count, worst)) => {
                    *count += 1;
                    *worst = (*worst).max(tone);
                }
                None => waiting.push((reason, 1, tone)),
            }
        }
        homes.insert(service.id, here.keys().copied().collect());
        for (node, (copies, tone)) in here {
            placed.entry(node).or_default().push(tile(copies, tone));
        }
        if unknown.0 > 0 {
            map.elsewhere.push(tile(unknown.0, unknown.1));
        }
        map.waiting
            .extend(waiting.into_iter().map(|(reason, copies, tone)| Waiting {
                tile: tile(copies, tone),
                reason,
            }));
    }
    for vm in &work.vms {
        let step = vm.replica_steps.as_ref().and_then(|steps| steps.first());
        let step = step.map(|step| &step.remote_placement);
        let node = match step {
            Some(RemotePlacementStep::Placed(placed)) => Some(placed.node_id),
            _ => None,
        };
        // One that is off runs nowhere, like an app without copies.
        let ended = matches!(last_state(vm), None | Some(PermanentReplicaState::Stopped));
        if is_off(vm) && ended {
            continue;
        }
        homes.insert(vm.id, node.into_iter().collect());
        let mut tile = Tile {
            app: vm.id,
            kind: Kind::Vm,
            name: Some(vm.spec.name.clone()),
            colour: colours[&vm.id],
            copies: 1,
            bytes: None,
            room: None,
            keeps_data: !vm.spec.workload.config.volumes.is_empty(),
            removing: vm.state == PermanentState::Deleting,
            tone: vm_tone(vm),
            project: project(vm.project.project_id),
            opens: Some(Route::Vm(
                vm.project.organisation_id,
                vm.project.project_id,
                vm.id,
            )),
        };
        let blocked = vm
            .conditions
            .iter()
            .find(|condition| condition.r#type == PermanentConditionType::PlacementBlocked);
        let reason = match (blocked, step) {
            (Some(condition), _) => Some(Reason::Blocked(condition.reason.as_str().into())),
            (None, Some(RemotePlacementStep::Pending(_))) if vm.observed.is_empty() => {
                Some(Reason::Choosing)
            }
            _ => None,
        };
        match (node, reason) {
            (Some(node), _) => placed.entry(node).or_default().push(tile),
            (None, Some(reason)) => {
                // Its last report is from the machine that it had before.
                tile.tone = reason.tone();
                map.waiting.push(Waiting { tile, reason });
            }
            // An earlier version does not say which machine has it.
            (None, None) => map.elsewhere.push(tile),
        }
    }
    for volume in &work.volumes {
        let user = owner(volume);
        let app = user.as_ref().map_or(volume.id, |(app, _)| *app);
        let tile = Tile {
            app,
            kind: Kind::Volume,
            name: user.map(|(_, name)| name),
            colour: colours[&app],
            copies: 1,
            bytes: Some(volume.spec.size_bytes),
            room: None,
            keeps_data: true,
            removing: volume.state == VolumeState::Deleting,
            tone: volume_tone(volume),
            project: project(volume.project.project_id),
            opens: None,
        };
        let attached = volume
            .observed
            .as_ref()
            .is_some_and(|observed| observed.attached);
        let home = match &volume.spec.placement {
            VolumePlacement::Local(local) => Some(local.node_id),
            // A volume in use is on the machine of what has it.
            VolumePlacement::Scheduled(_) if attached => match homes.get(&app).map(Vec::as_slice) {
                Some([home]) => Some(*home),
                _ => None,
            },
            _ => None,
        };
        match home {
            Some(home) => placed.entry(home).or_default().push(tile),
            None => map.elsewhere.push(tile),
        }
    }

    for machine in &mut map.machines {
        machine.tiles = placed.remove(&machine.id).unwrap_or_default();
        machine
            .tiles
            .sort_by(|a, b| (&a.name, a.app, a.kind).cmp(&(&b.name, b.app, b.kind)));
        let runs = machine.tiles.iter().any(|tile| tile.kind != Kind::Volume);
        machine.only_control &= !runs;
        if runs && matches!(machine.condition, Condition::Control | Condition::Unheard) {
            // It does more than that, so it should have said how it is.
            machine.condition = Condition::Unreported;
        }
        if work.hidden > 0 || runs {
            // Work that reserves nothing still uses the machine, so nothing
            // reserved does not say that it is empty.
            for gauge in [&mut machine.processor, &mut machine.memory] {
                gauge.reserved = gauge.reserved.filter(|share| share.part > 0);
            }
        }
        if machine.condition.is_gone() {
            // Nobody knows how it is there now.
            for tile in &mut machine.tiles {
                tile.tone = Tone::Idle;
            }
        }
    }
    // On a machine that is not on the map.
    let mut lost: Vec<_> = placed.into_values().flatten().collect();
    lost.sort_by(|a, b| (&a.name, a.app, a.kind).cmp(&(&b.name, b.app, b.kind)));
    if listed {
        // It is gone, so nobody knows how they are.
        for tile in &mut lost {
            tile.tone = Tone::Idle;
        }
    }
    // Any of these may be on the machine that is away.
    let away = |machine: &Machine| matches!(machine.condition, Condition::Away(_));
    if map.machines.iter().any(away) {
        for tile in &mut map.elsewhere {
            if tile.tone == Tone::Active {
                tile.tone = Tone::Idle;
            }
        }
    }
    // Such an app, for example in the middle of an update, can be on any.
    let unplaced = map.elsewhere.iter().any(|tile| tile.kind == Kind::App);
    let vms = map.elsewhere.iter().filter(|tile| tile.kind == Kind::Vm);
    let disks: Vec<_> = vms.map(|tile| tile.keeps_data).collect();
    map.elsewhere.extend(lost);
    let all_seen = work.hidden == 0 && map.elsewhere.is_empty();
    let nothing = |gauge: Gauge| gauge.reserved.is_some_and(|share| share.part == 0);
    for machine in &mut map.machines {
        machine.unseen = work.hidden > 0 || unplaced;
        machine.vms &= work.hidden > 0 || !disks.is_empty();
        machine.vm_disks = work.hidden > 0 || disks.contains(&true);
        machine.empty = all_seen
            && machine.tiles.is_empty()
            && nothing(machine.processor)
            && nothing(machine.memory);
    }
}

/// How the cards are laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub columns: usize,
    /// The width of a card.
    pub card: f32,
    /// Many machines have small cards, so that more of them fit.
    pub dense: bool,
    /// Whether what waits is beside the machines, and not below them.
    pub beside: bool,
}

pub const GAP: f32 = 10.;
/// The width of the column beside the machines.
pub const BESIDE: f32 = 232.;
/// More machines than this have small cards.
const ROOMY: usize = 12;

/// The layout of `machines` cards in `width` points. `beside` says whether
/// there is anything to put beside them.
pub fn layout(width: f32, machines: usize, beside: bool) -> Layout {
    let beside = beside && width >= 860.;
    let room = if beside {
        width - BESIDE - GAP * 2.
    } else {
        width
    }
    .max(1.);
    // Beside an open panel there may be no room for a large card either.
    let dense = machines > ROOMY || room < 296.;
    let (least, most) = if dense { (184., 260.) } else { (296., 420.) };
    // Large text makes a card and a gap a part of a pixel wide, and the window
    // rounds each of them. Without some room for that the last card of a row
    // would go to the next one.
    const SPARE: f32 = 1.;
    let columns = (((room + GAP) / (least + GAP + SPARE)).floor() as usize).max(1);
    let spare = if columns > 1 { SPARE } else { 0. };
    let card = ((room - GAP * (columns - 1) as f32) / columns as f32 - spare).min(most);
    Layout {
        columns,
        card: card.floor(),
        dense,
        beside,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn a_card_with_too_little_room_still_says_that_the_lit_app_is_there() {
        let tile = |index: usize| Tile {
            app: format!("2c000000-0000-4000-8000-{index:012}")
                .parse()
                .unwrap(),
            kind: Kind::App,
            name: Some(format!("app {index}")),
            colour: 0,
            copies: 1,
            bytes: None,
            room: None,
            keeps_data: false,
            removing: false,
            tone: Tone::Active,
            project: None,
            opens: None,
        };
        let tiles: Vec<_> = (0..16).map(tile).collect();
        let shows = |count: usize, dense, lit: Option<usize>| {
            let tiles = &tiles[..count];
            let lit = lit.map(|index| tiles[index].app);
            let (shown, more) = shown(tiles, dense, lit);
            let hides = hides(tiles, &shown, lit);
            let place = |shown: &Tile| tiles.iter().position(|tile| tile == shown).unwrap();
            let places: Vec<_> = shown.into_iter().map(place).collect();
            (places, more, hides)
        };
        let first = |count| (0..count).collect::<Vec<_>>();
        assert_eq!(shows(16, true, None), (first(12), 4, false));
        // It is in sight already.
        assert_eq!(shows(16, true, Some(1)), (first(12), 4, false));
        // The other squares stay where they are.
        let mut with = first(11);
        with.push(14);
        assert_eq!(shows(16, true, Some(14)), (with, 4, false));
        // Tiles with names all stay, whatever is lit up, and the number says
        // that it is there.
        assert_eq!(shows(9, false, None), (first(6), 3, false));
        assert_eq!(shows(9, false, Some(1)), (first(6), 3, false));
        assert_eq!(shows(9, false, Some(8)), (first(6), 3, true));
        // Never "+1", which takes as much room as the tile.
        assert_eq!(shows(13, true, Some(12)), (first(13), 0, false));
        assert_eq!(shows(7, false, Some(6)), (first(7), 0, false));
    }

    pub(crate) const ONE: &str = "4d000000-0000-4000-8000-000000000001";
    pub(crate) const TWO: &str = "4d000000-0000-4000-8000-000000000002";
    const API: &str = "2c000000-0000-4000-8000-000000000001";

    fn amounts(cpu: u64, memory: u64) -> Value {
        json!({ "cpuMillicores": cpu, "memoryBytes": memory, "diskBytes": 0, "gpuMemoryBytes": 0 })
    }

    pub(crate) fn node(id: &str, name: &str, reported_at: u64) -> Node {
        serde_json::from_value(json!({
            "id": id, "name": name, "createdAt": 1, "version": 1,
            "inventory": {
                "architecture": "aarch64", "platform": "linux", "logicalCpus": 4,
                "memoryBytes": 8_u64 << 30, "reportedAt": reported_at,
                "disk": { "availableBytes": 25, "totalBytes": 100 },
                "health": { "healthy": true, "reportedAt": reported_at },
            },
            "cluster": {
                "budgets": { "permanent": amounts(2000, 4 << 30), "ephemeral": amounts(0, 0),
                             "headroom": amounts(0, 0) },
                "controlCa": null,
                "identity": { "certificateFingerprint": null, "endpoints": [],
                              "meshPublicKey": "key", "revision": 1 },
                "incarnation": 1, "joinedAt": 1, "ledgerRevision": 1, "overCommitted": false,
                "placement": { "draining": false, "fenced": false }, "reservationLimit": 1024,
                "roles": { "control": id == TWO, "host": ["container"] },
                "state": "active", "tenancy": { "kind": "shared" }, "updatedAt": 1,
            },
        }))
        .unwrap()
    }

    fn usage() -> NodeUsage {
        let bucket = |cpu, memory| {
            json!({ "configured": amounts(2000, 4 << 30), "reserved": amounts(cpu, memory),
                    "free": amounts(0, 0) })
        };
        serde_json::from_value(json!({
            "permanent": bucket(1000, 2 << 30), "ephemeral": bucket(500, 1 << 30),
            "headroom": amounts(0, 0), "ledgerRevision": 1,
        }))
        .unwrap()
    }

    /// The service api, with a step for each copy and what is seen of it.
    pub(crate) fn api(
        steps: Vec<Value>,
        seen: Vec<(u64, &str, u64)>,
        volumes: Value,
    ) -> ServiceResource {
        let steps: Vec<_> = steps
            .into_iter()
            .enumerate()
            .map(|(replica, step)| json!({ "replica": replica, "remotePlacement": step }))
            .collect();
        let seen: Vec<_> = seen
            .into_iter()
            .map(|(replica, state, exits)| {
                json!({ "replica": replica, "state": state, "exits": exits, "restarts": 0,
                        "generation": 1, "permitId": 1, "sequence": 1, "stopEvidence": null })
            })
            .collect();
        serde_json::from_value(json!({
            "id": API, "version": 1, "generation": 1, "state": "desired", "drift": null,
            "managedBy": { "kind": "direct" }, "conditions": [], "observed": seen,
            "project": { "organisationId": ONE, "projectId": ONE },
            "spec": { "name": "api", "schemaVersion": 1, "workload": { "kind": "service",
                "config": { "architecture": "aarch64", "replicas": steps.len(), "containers": [ {
                    "name": "web", "image": { "id": ONE }, "ports": [], "healthCheck": null,
                    "resources": amounts(1, 1), "restartPolicy": "always", "secrets": [],
                    "volumes": volumes,
                } ] } } },
            "replicaSteps": steps,
        }))
        .unwrap()
    }

    pub(crate) fn volume(id: &str, placement: Value) -> VolumeResource {
        serde_json::from_value(json!({
            "id": id, "version": 1, "generation": 1, "state": "desired", "conditions": [],
            "project": { "organisationId": ONE, "projectId": ONE },
            "observed": { "attached": true, "copyId": ONE },
            "managedBy": { "kind": "direct" }, "drift": null, "usage": null,
            "spec": { "name": "data", "sizeBytes": 1 << 30, "placement": placement },
        }))
        .unwrap()
    }

    pub(crate) fn on(node: &str) -> Value {
        json!({ "state": "placed", "nodeId": node })
    }

    pub(crate) fn draw(nodes: &[Node], work: Option<&Work>, clock: u64) -> ClusterMap {
        map(nodes, &HashMap::new(), &HashMap::new(), work, clock)
    }

    #[test]
    fn a_machine_is_away_once_the_others_report_without_it() {
        let nodes = [node(ONE, "One", 1_000), node(TWO, "Two", 1_100)];
        let conditions = |clock| {
            let map = draw(&nodes, None, clock);
            // The one that runs the cluster comes first.
            assert_eq!(map.machines[0].name, "Two");
            [map.machines[0].condition, map.machines[1].condition]
        };
        assert_eq!(
            conditions(1_100),
            [Condition::Working, Condition::Away(100)]
        );
        // A clock here that is ahead makes no machine look away.
        assert_eq!(
            conditions(9_000),
            [Condition::Working, Condition::Away(100)]
        );
        // And neither does one there.
        assert_eq!(conditions(1_005), [Condition::Working; 2]);
    }

    #[test]
    fn the_only_machine_that_runs_the_cluster_is_never_away() {
        let mut nodes = [node(ONE, "One", 1_100), node(TWO, "Two", 1_000)];
        let conditions = |nodes: &[Node]| {
            let map = draw(nodes, None, 1_100);
            [map.machines[0].condition, map.machines[1].condition]
        };
        assert_eq!(conditions(&nodes), [Condition::Working; 2]);
        // With a second one, either of them may have answered.
        nodes[0].cluster.roles.control = true;
        assert_eq!(
            conditions(&nodes),
            [Condition::Working, Condition::Away(100)]
        );
    }

    #[test]
    fn a_machine_that_only_runs_the_cluster_is_not_measured() {
        use crate::model::text::map::{NO_ATTENTION, summary};
        let mut nodes = [node(ONE, "One", 1_100), node(TWO, "Two", 1_000)];
        assert!(!draw(&nodes, None, 1_100).machines[0].only_control);
        // As the first machine is: a role for work, and nothing to do it with.
        let two = &mut nodes[1];
        two.cluster.budgets.permanent = serde_json::from_value(amounts(0, 0)).unwrap();
        two.inventory.disk = None;
        two.inventory.health = None;
        let machine = draw(&nodes, None, 1_100).machines.remove(0);
        assert_eq!(machine.name, "Two");
        assert!(machine.only_control);
        // It is there, and never says more than that.
        assert_eq!(machine.condition, Condition::Control);
        let healthy = (Tone::Active, "Every machine is healthy".to_owned());
        assert_eq!(summary(&draw(&nodes, None, 1_100), false), healthy);
        // It sends no reports, so among several nobody knows how it is.
        nodes[0].cluster.roles.control = true;
        let map = draw(&nodes, None, 1_100);
        let two = map.machines.iter().find(|machine| machine.name == "Two");
        assert_eq!(two.unwrap().condition, Condition::Unheard);
        // Its card says that. It is no news, and not healthy either.
        let calm = (Tone::Active, NO_ATTENTION.to_owned());
        assert_eq!(summary(&map, false), calm);
        // An app that runs there says that it is measured after all.
        let work = Work {
            services: vec![api(vec![on(TWO)], Vec::new(), json!([]))],
            ..Work::default()
        };
        let map = draw(&nodes, Some(&work), 1_100);
        assert!(map.machines.iter().all(|machine| !machine.only_control));
        let two = map.machines.iter().find(|machine| machine.name == "Two");
        assert_eq!(two.unwrap().condition, Condition::Unreported);
    }

    #[test]
    fn machines_are_in_the_order_people_count_in() {
        let mut names = ["Rack 10", "Rack 2b", "rack 2", "Birch"];
        names.sort_by_key(|name| natural(name));
        assert_eq!(names, ["Birch", "rack 2", "Rack 2b", "Rack 10"]);
    }

    #[test]
    fn a_ring_is_what_is_reserved_of_all_there_is() {
        let nodes = [node(ONE, "One", 1), node(TWO, "Two", 1)];
        let usage = HashMap::from([(ONE.parse().unwrap(), usage())]);
        let map = map(&nodes, &usage, &HashMap::new(), None, 1);
        let [two, one] = &map.machines[..] else {
            panic!("{map:?}");
        };
        // 1.5 of 4 processors and 3 of 8 GiB, not of the budgets.
        assert_eq!(one.processor.reserved.unwrap().percent(), 38);
        assert_eq!(one.memory.reserved.unwrap().percent(), 38);
        assert_eq!(one.disk.unwrap().percent(), 75);
        // Nothing is made up for a machine whose use is not known.
        assert_eq!((two.processor, two.memory), Default::default());
    }

    #[test]
    fn a_machine_without_a_budget_is_not_too_full() {
        let mut without = serde_json::to_value(node(ONE, "One", 1)).unwrap();
        without["cluster"]["budgets"]["permanent"] = amounts(0, 0);
        without["cluster"]["overCommitted"] = json!(true);
        let without: Node = serde_json::from_value(without).unwrap();
        let mut usage = usage();
        let drawn = |node: &Node, usage: &NodeUsage, work: Option<&Work>| {
            let usage = HashMap::from([(node.id, usage.clone())]);
            map(std::slice::from_ref(node), &usage, &HashMap::new(), work, 1)
                .machines
                .remove(0)
        };
        let machine = drawn(&without, &usage, None);
        assert_eq!(machine.condition, Condition::Working);
        assert!(!machine.takes_apps);
        assert_eq!(machine.processor.reserved.unwrap().percent(), 38);

        // An app that reserves nothing does not make it look empty.
        usage.permanent.reserved = serde_json::from_value(amounts(0, 1)).unwrap();
        usage.ephemeral.reserved = serde_json::from_value(amounts(0, 0)).unwrap();
        let work = Work {
            services: vec![api(vec![on(ONE)], Vec::new(), json!([]))],
            ..Work::default()
        };
        let machine = drawn(&without, &usage, Some(&work));
        assert_eq!(machine.processor.reserved, None);
        assert_eq!(machine.memory.reserved.unwrap().percent(), 1);
        let machine = drawn(&without, &usage, Some(&Work::default()));
        assert_eq!(machine.processor.reserved.unwrap().percent(), 0);

        // More than the machine has is too much with any budget, and so is
        // more than a budget that was set.
        usage.permanent.reserved = serde_json::from_value(amounts(9_000, 1)).unwrap();
        let machine = drawn(&without, &usage, None);
        assert_eq!(machine.condition, Condition::Overcommitted);
        let mut set = node(ONE, "One", 1);
        set.cluster.over_committed = true;
        let machine = drawn(&set, &self::usage(), None);
        assert_eq!(machine.condition, Condition::Overcommitted);
    }

    #[test]
    fn a_ring_fills_with_what_is_in_use_now() {
        let nodes = [node(ONE, "One", 1_100), node(TWO, "Two", 1_000)];
        let drawn = |state: &str, latest: Value| {
            let answer = |id: &str| {
                serde_json::from_value::<NodeMetrics>(json!({
                    "nodeId": id, "now": 1_100, "state": state, "latest": latest,
                    "reason": (state != "current").then_some("not_received"),
                    "message": (state != "current").then_some("It has stopped."),
                    "capacity": { "cpuMillicores": 4000, "memoryBytes": 8 << 20 },
                }))
                .unwrap()
            };
            let metrics = [ONE, TWO].map(|id| (id.parse().unwrap(), answer(id)));
            let mut nodes = nodes.clone();
            nodes[0].cluster.roles.control = true;
            let map = map(&nodes, &HashMap::new(), &metrics.into(), None, 1_100);
            let named = |name| map.machines.iter().find(|of| of.name == name).cloned();
            (named("One").unwrap(), named("Two").unwrap())
        };
        let percent = |gauge: Gauge| gauge.used.map(Share::percent);
        let latest = json!({ "at": 1_100, "cpuMillicores": 1000 });
        let (one, two) = drawn("current", latest.clone());
        assert_eq!(percent(one.processor), Some(25));
        // The memory was not measured, which is not nothing.
        assert_eq!(percent(one.memory), None);
        assert_eq!(one.unmeasured, None);
        assert_eq!(percent(two.processor), Some(25));

        // Old numbers say nothing about a machine that is there. One that is
        // away has no others.
        let (one, two) = drawn("outdated", latest);
        assert_eq!(one.condition, Condition::Working);
        assert_eq!(percent(one.processor), None);
        let why = one.unmeasured.unwrap();
        assert_eq!(why.reason, Some(MetricsReason::NotReceived));
        assert_eq!(why.message.as_deref(), Some("It has stopped."));
        assert_eq!(two.condition, Condition::Away(100));
        assert_eq!(percent(two.processor), Some(25));
        assert_eq!(percent(drawn("none", Value::Null).0.processor), None);
    }

    #[test]
    fn a_machine_for_apps_that_never_said_how_it_is_is_not_called_healthy() {
        let mut nodes = [node(ONE, "One", 1_100)];
        let says = |nodes: &[Node]| draw(nodes, None, 1_100).machines.remove(0);
        assert_eq!(says(&nodes).condition, Condition::Working);
        nodes[0].inventory.health = None;
        assert!(!says(&nodes).only_control);
        assert_eq!(says(&nodes).condition, Condition::Unreported);
        // What the cluster decided about it comes first.
        nodes[0].cluster.placement.draining = true;
        assert_eq!(says(&nodes).condition, Condition::Draining);
    }

    #[test]
    fn a_machine_that_only_runs_the_cluster_is_there_while_it_sends_what_it_uses() {
        let mut nodes = [node(ONE, "One", 1_100), node(TWO, "Two", 1_000)];
        nodes[0].cluster.roles.control = true;
        let two = &mut nodes[1];
        two.cluster.budgets.permanent = serde_json::from_value(amounts(0, 0)).unwrap();
        two.inventory.disk = None;
        two.inventory.health = None;
        let condition = |nodes: &[Node], state: &str| {
            let metrics = serde_json::from_value(json!({
                "nodeId": TWO, "now": 1_100, "state": state,
                "capacity": { "cpuMillicores": 4000, "memoryBytes": 1 },
            }));
            let metrics = HashMap::from([(TWO.parse().unwrap(), metrics.unwrap())]);
            let map = map(nodes, &HashMap::new(), &metrics, None, 1_100);
            let two = map.machines.into_iter().find(|of| of.name == "Two");
            two.unwrap().condition
        };
        assert_eq!(condition(&nodes, "current"), Condition::Control);
        assert_eq!(condition(&nodes, "outdated"), Condition::Unheard);
        // A record that is the newest says no more, because it is never renewed.
        nodes[1].inventory.reported_at = 1_100;
        assert_eq!(condition(&nodes, "current"), Condition::Control);
        assert_eq!(condition(&nodes, "outdated"), Condition::Unheard);
        // What is on record about it is said, however old it is.
        nodes[1].inventory.reported_at = 1_000;
        nodes[1].cluster.placement.fenced = true;
        assert_eq!(condition(&nodes, "current"), Condition::Fenced);
        assert_eq!(condition(&nodes, "outdated"), Condition::Fenced);
        nodes[1].cluster.placement.fenced = false;
        nodes[1].cluster.placement.draining = true;
        assert_eq!(condition(&nodes, "current"), Condition::Draining);
        assert_eq!(condition(&nodes, "outdated"), Condition::Draining);
        nodes[1].cluster.placement.draining = false;
        nodes[1].cluster.roles.host.clear();
        let unwell = json!({ "healthy": false, "reportedAt": 1_000 });
        nodes[1].inventory.health = serde_json::from_value(unwell).unwrap();
        assert_eq!(condition(&nodes, "current"), Condition::Unwell);
    }

    #[test]
    fn copies_are_on_their_machines_and_the_rest_waits() {
        let nodes = [node(ONE, "One", 1), node(TWO, "Two", 1)];
        let blocked = json!({ "state": "blocked", "reason": "insufficient_budget" });
        let work = Work {
            services: vec![api(
                vec![on(ONE), on(ONE), on(TWO), blocked.clone(), blocked],
                vec![(0, "ready", 0), (1, "not_ready", 2), (2, "ready", 0)],
                json!([]),
            )],
            ..Work::default()
        };
        let map = draw(&nodes, Some(&work), 1);
        let tiles = |machine: usize| {
            let tiles = &map.machines[machine].tiles;
            tiles
                .iter()
                .map(|tile| (tile.copies, tile.tone))
                .collect::<Vec<_>>()
        };
        assert_eq!(tiles(0), [(1, Tone::Active)]);
        // The tile of two copies shows the worse one.
        assert_eq!(tiles(1), [(2, Tone::Danger)]);
        assert_eq!(
            map.machines[0].tiles[0].colour,
            map.machines[1].tiles[0].colour
        );
        let [waiting] = &map.waiting[..] else {
            panic!("{:?}", map.waiting);
        };
        assert_eq!(waiting.tile.copies, 2);
        assert_eq!(
            waiting.reason,
            Reason::Blocked(PlacementBlockReason::InsufficientBudget)
        );
    }

    #[test]
    fn the_headline_tile_and_waiting_row_use_the_same_cause() {
        use crate::model::text::{map as words, permanent};
        let nodes = [node(ONE, "One", 1)];
        let choosing = (
            Reason::Choosing,
            json!({ "state": "pending" }),
            Tone::Busy,
            "choosing a machine".to_owned(),
        );
        let blocked = PlacementBlockReason::KNOWN.iter().cloned().map(|reason| {
            let expected = match reason {
                PlacementBlockReason::ImagesUnresolved => Tone::Busy,
                _ => Tone::Warning,
            };
            let cause = permanent::block_reason(&reason);
            let step = json!({ "state": "blocked", "reason": reason.as_str() });
            (Reason::Blocked(reason), step, expected, cause)
        });
        for (reason, step, expected, cause) in std::iter::once(choosing).chain(blocked) {
            let work = Work {
                services: vec![api(vec![step], vec![], json!([]))],
                ..Work::default()
            };
            let map = draw(&nodes, Some(&work), 1);
            let [waiting] = &map.waiting[..] else {
                panic!("{reason:?}: {:?}", map.waiting)
            };
            assert_eq!(waiting.reason, reason);
            assert_eq!(waiting.tile.tone, expected, "{reason:?}");
            assert_eq!(
                words::summary(&map, true),
                (expected, format!("api: {cause}"))
            );
            assert_eq!(
                words::waiting_name(waiting).to_lowercase(),
                format!("api. {cause}.").to_lowercase()
            );
        }
    }

    #[test]
    fn nothing_on_a_machine_that_is_away_looks_healthy() {
        let nodes = [node(ONE, "One", 1), node(TWO, "Two", 1_000)];
        let work = Work {
            services: vec![api(vec![on(ONE)], vec![(0, "ready", 0)], json!([]))],
            ..Work::default()
        };
        let map = draw(&nodes, Some(&work), 1_000);
        assert_eq!(map.machines[1].tiles[0].tone, Tone::Idle);
    }

    fn vm(conditions: Value) -> VmResource {
        serde_json::from_value(json!({
            "id": API, "version": 1, "generation": 1, "state": "desired", "drift": null,
            "managedBy": { "kind": "direct" }, "conditions": conditions,
            "observed": [ { "replica": 0, "state": "ready", "restarts": 0, "exits": 0,
                            "generation": 1, "permitId": 1, "sequence": 1, "stopEvidence": null } ],
            "project": { "organisationId": ONE, "projectId": ONE },
            "spec": { "name": "builder", "schemaVersion": 1, "workload": { "kind": "vm", "config": {
                "architecture": "aarch64", "boot": { "platform": "linux", "image": { "id": ONE } },
                "resources": amounts(1, 1), "secrets": [], "volumes": [],
            } } },
        }))
        .unwrap()
    }

    #[test]
    fn a_virtual_machine_is_healthy_only_while_every_machine_is_there() {
        let nodes = [node(ONE, "One", 1), node(TWO, "Two", 1)];
        let tone = |nodes: &[Node], conditions| {
            let work = Work {
                vms: vec![vm(conditions)],
                ..Work::default()
            };
            draw(nodes, Some(&work), 1_000).elsewhere[0].tone
        };
        assert_eq!(tone(&nodes, json!([])), Tone::Active);
        let uncertain = json!([{ "type": "host_uncertain", "reason": "host_unreachable" }]);
        assert_eq!(tone(&nodes, uncertain), Tone::Warning);
        // It may be on the one that is away.
        let nodes = [node(ONE, "One", 1), node(TWO, "Two", 1_000)];
        assert_eq!(tone(&nodes, json!([])), Tone::Idle);
    }

    #[test]
    fn a_virtual_machine_is_drawn_on_its_machine() {
        let nodes = [node(ONE, "One", 1), node(TWO, "Two", 1)];
        let with = |step: Value, change: fn(&mut Value)| {
            let mut value = serde_json::to_value(vm(json!([]))).unwrap();
            value["replicaSteps"] = json!([{ "replica": 0, "remotePlacement": step }]);
            change(&mut value);
            Work {
                vms: vec![serde_json::from_value(value).unwrap()],
                ..Work::default()
            }
        };
        let on_two = json!({ "state": "placed", "nodeId": TWO });
        let map = draw(&nodes, Some(&with(on_two.clone(), |_| {})), 1);
        assert!(map.elsewhere.is_empty() && map.waiting.is_empty());
        // "Two" runs the cluster, so it comes first.
        assert!(map.machines[1].tiles.is_empty());
        let [tile] = &map.machines[0].tiles[..] else {
            panic!("{:?}", map.machines[0].tiles);
        };
        assert_eq!((tile.kind, tile.tone), (Kind::Vm, Tone::Active));
        // Without a disk it can start on another machine, and with one not.
        let leaving = map.machines[0].leaving();
        assert_eq!((leaving.restarts.len(), leaving.stops.len()), (1, 0));
        let disk = |vm: &mut Value| {
            vm["spec"]["workload"]["config"]["volumes"] = json!([{ "id": TWO }]);
        };
        let map = draw(&nodes, Some(&with(on_two, disk)), 1);
        let leaving = map.machines[0].leaving();
        assert_eq!((leaving.restarts.len(), leaving.stops.len()), (0, 1));

        // A new one has no machine yet, and one that is off needs none.
        let pending = json!({ "state": "pending" });
        let new = |vm: &mut Value| vm["observed"] = json!([]);
        let map = draw(&nodes, Some(&with(pending.clone(), new)), 1);
        assert_eq!(map.waiting[0].reason, Reason::Choosing);
        // After an edit it can still be where it was, and is not itself yet.
        let edited = |vm: &mut Value| vm["generation"] = json!(2);
        let map = draw(&nodes, Some(&with(pending.clone(), edited)), 1);
        assert_eq!((map.waiting.len(), map.elsewhere[0].tone), (0, Tone::Busy));
        // It lost its machine, which said last that it was well.
        let lost = |vm: &mut Value| {
            vm["conditions"] = json!([
                { "type": "placement_blocked", "reason": "insufficient_budget" }
            ]);
        };
        let map = draw(&nodes, Some(&with(pending.clone(), lost)), 1);
        assert_eq!(map.waiting[0].tile.tone, Tone::Warning);
        let off = |vm: &mut Value| {
            vm["spec"]["workload"]["config"]["stopped"] = json!(true);
            vm.as_object_mut().unwrap().remove("replicaSteps");
        };
        let mut work = with(pending, off);
        // It still has to stop.
        assert_eq!(draw(&nodes, Some(&work), 1).elsewhere[0].tone, Tone::Busy);
        work.vms[0].observed.clear();
        let map = draw(&nodes, Some(&work), 1);
        assert_eq!((map.waiting.len(), map.elsewhere.len()), (0, 0));
    }

    #[test]
    fn a_machine_is_empty_only_when_nothing_can_be_there_unseen() {
        let nodes = [node(ONE, "One", 1)];
        let empty = |reserved: Option<u64>, work: &Work| {
            let usage = reserved.map(|reserved| {
                let mut usage = usage();
                usage.permanent.reserved = serde_json::from_value(amounts(0, 0)).unwrap();
                usage.ephemeral.reserved = serde_json::from_value(amounts(reserved, 0)).unwrap();
                (nodes[0].id, usage)
            });
            map(
                &nodes,
                &usage.into_iter().collect(),
                &HashMap::new(),
                Some(work),
                1,
            )
            .machines[0]
                .empty
        };
        let nothing = Work::default();
        assert!(empty(Some(0), &nothing));
        // A job reserves something without a tile of its own.
        assert!(!empty(Some(1), &nothing));
        assert!(!empty(None, &nothing));
        let hidden = Work {
            hidden: 1,
            ..Work::default()
        };
        assert!(!empty(Some(0), &hidden));
        let elsewhere = Work {
            vms: vec![vm(json!([]))],
            ..Work::default()
        };
        assert!(!empty(Some(0), &elsewhere));

        // What can be there is said before the machine is emptied.
        let mut nodes = nodes;
        nodes[0].cluster.roles.host.push(HostRoleV1::Vm);
        let can = |work: Option<&Work>| {
            let machine = &draw(&nodes, work, 1).machines[0];
            (machine.unseen, machine.vms, machine.vm_disks)
        };
        assert_eq!(can(None), (true, true, true));
        assert_eq!(can(Some(&hidden)), (true, true, true));
        assert_eq!(can(Some(&elsewhere)), (false, true, false));
        assert_eq!(can(Some(&nothing)), (false, false, false));
        // One of them has its disk on a machine that the API does not name.
        let mut disk = elsewhere;
        let mut vm = serde_json::to_value(vm(json!([]))).unwrap();
        vm["spec"]["workload"]["config"]["volumes"] = json!([{ "id": TWO }]);
        disk.vms.push(serde_json::from_value(vm).unwrap());
        assert_eq!(can(Some(&disk)), (false, true, true));
        // In the middle of an update an app is on no machine by name.
        let updating = |seen| Work {
            services: vec![api(vec![json!({ "state": "pending" })], seen, json!([]))],
            ..Work::default()
        };
        let running = updating(vec![(0, "ready", 0)]);
        assert_eq!(can(Some(&running)), (true, false, false));
        // This one runs nowhere yet.
        assert_eq!(can(Some(&updating(Vec::new()))), (false, false, false));
    }

    #[test]
    fn everything_is_healthy_only_when_each_thing_is() {
        use crate::model::text::map::summary;
        let mut nodes = [node(ONE, "One", 1), node(TWO, "Two", 1)];
        let says = |nodes: &[Node], state: &str, volumes: Vec<VolumeResource>| {
            let seen = if state.is_empty() {
                Vec::new()
            } else {
                vec![(0, state, 0)]
            };
            let work = Work {
                services: vec![api(vec![on(ONE)], seen, json!([]))],
                volumes,
                ..Work::default()
            };
            summary(&draw(nodes, Some(&work), 1), true)
        };
        let healthy = (Tone::Active, "Everything is healthy".to_owned());
        assert_eq!(says(&nodes, "ready", Vec::new()), healthy);
        let (tone, text) = says(&nodes, "starting", Vec::new());
        assert_eq!((tone, text.as_str()), (Tone::Busy, "1 app is changing"));
        let (tone, text) = says(&nodes, "", Vec::new());
        assert_ne!(tone, Tone::Active, "{text}");
        let mut unseen = volume(TWO, json!({ "kind": "local", "nodeId": ONE }));
        unseen.observed = None;
        let (tone, text) = says(&nodes, "ready", vec![unseen]);
        assert_eq!(
            (tone, text.as_str()),
            (Tone::Idle, "1 volume has an unknown state")
        );
        nodes[0].cluster.state = NodeState::Joining;
        let (tone, text) = says(&nodes, "ready", Vec::new());
        assert_eq!((tone, text.as_str()), (Tone::Busy, "1 machine is joining"));
        nodes[0].cluster.state = NodeState::Active;
        nodes[0].cluster.placement.draining = true;
        let (tone, text) = says(&nodes, "ready", Vec::new());
        assert_eq!(
            (tone, text.as_str()),
            (Tone::Busy, "1 machine takes no new work")
        );
    }

    #[test]
    fn a_volume_is_on_a_machine_only_where_that_is_known() {
        let nodes = [node(ONE, "One", 1), node(TWO, "Two", 1)];
        let (used, free) = (
            "7a000000-0000-4000-8000-000000000001",
            "7a000000-0000-4000-8000-000000000002",
        );
        let uses = json!([{ "id": used, "destination": "/data" }]);
        let mut work = Work {
            services: vec![api(vec![on(ONE)], vec![(0, "ready", 0)], uses.clone())],
            volumes: vec![
                volume(used, json!({ "kind": "scheduled" })),
                volume(free, json!({ "kind": "scheduled" })),
            ],
            ..Work::default()
        };
        let map = draw(&nodes, Some(&work), 1);
        let kinds: Vec<_> = map.machines[1].tiles.iter().map(|tile| tile.kind).collect();
        assert_eq!(kinds, [Kind::App, Kind::Volume]);
        assert_eq!(map.machines[1].tiles[1].name.as_deref(), Some("api"));
        assert_eq!(map.elsewhere.len(), 1);
        // Copies on two machines leave open which of them has it.
        work.services = vec![api(vec![on(ONE), on(TWO)], vec![], uses)];
        assert_eq!(draw(&nodes, Some(&work), 1).elsewhere.len(), 2);
    }

    #[test]
    fn apps_have_colours_of_their_own_while_there_are_enough() {
        let id = |index: usize| {
            format!("2c000000-0000-4000-8000-{index:012}")
                .parse()
                .unwrap()
        };
        let few = colours((0..COLOURS).map(id).collect());
        let mut used: Vec<_> = few.values().collect();
        used.sort_unstable();
        used.dedup();
        assert_eq!(used.len(), COLOURS);
        let many = colours((0..COLOURS * 3).map(id).collect());
        for colour in 0..COLOURS {
            assert_eq!(many.values().filter(|used| **used == colour).count(), 3);
        }
    }

    #[test]
    fn the_cards_fit_every_window() {
        for width in 184..2_300 {
            let width = width as f32;
            for machines in [1, 5, 12, 13, 40, 100] {
                for waiting in [false, true] {
                    let Layout {
                        columns,
                        card,
                        dense,
                        beside,
                    } = layout(width, machines, waiting);
                    let cards = card * columns as f32 + GAP * (columns - 1) as f32;
                    let aside = if beside { BESIDE + GAP * 2. } else { 0. };
                    assert!(
                        cards + aside <= width,
                        "{width}, {machines}: {columns} of {card}"
                    );
                    let spare = width - cards - aside;
                    assert!(columns == 1 || spare >= columns as f32, "{width}: {spare}");
                    assert!(card >= if dense { 184. } else { 296. }, "{width}: {card}");
                    assert!(waiting || !beside);
                }
            }
        }
    }
}
