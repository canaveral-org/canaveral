//! Updates Canaveral on every machine, one after the other.
//!
//! The command installs nothing. It empties a machine, names it, waits until
//! the new version runs there and gives the machine its work back. It keeps
//! nothing between runs either: each step follows from what the cluster says
//! now, so it can be stopped at any time and run again.

use super::{
    render::{self, Cell, Listing, Tone},
    Api, Failure,
};
use crate::local;
use canaveral_sdk::{
    types::{
        LeavingHow, MaintenanceBlockReason, NodeMaintenance, NodeMaintenanceReport, NotBackReason,
        RunningProgram, WorkRef,
    },
    Body,
};
use clap::Args;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::PathBuf, time::Duration};
use uuid::Uuid;

const POLL: Duration = Duration::from_secs(5);
const SILENT: &str = "The cluster does not answer. Waiting for it.";

/// Update Canaveral on every machine, one at a time. The command empties a
/// machine, tells you to install the new version there, waits until the
/// machine is back and healthy, and goes on with the next one. It waits, and
/// says why, while a machine cannot safely go down. Stop it with Ctrl-C and
/// run it again to go on.
#[derive(Args)]
pub(super) struct Upgrade {
    /// The new version. Without it, the version of this command.
    #[arg(long, conflicts_with = "program")]
    to: Option<String>,
    /// The new canaverald file, instead of a version. Repeat it for each kind
    /// of processor.
    #[arg(long)]
    program: Vec<PathBuf>,
    /// The number after `schema=` that the new
    /// `canaverald --state-format-version` prints. A cluster with several
    /// control machines needs it.
    #[arg(long)]
    state_format: Option<u64>,
    /// Go on although some apps are not ready now. Apps that stop being ready
    /// later still make the command wait.
    #[arg(long)]
    allow_unready_apps: bool,
    /// Only say what would happen.
    #[arg(long)]
    plan: bool,
}

/// What the machines should run in the end.
enum Target {
    Version(String),
    Builds(Vec<String>),
}

impl Target {
    fn is(&self, program: &RunningProgram) -> bool {
        match self {
            Self::Version(version) => program.version == *version,
            Self::Builds(builds) => program
                .build
                .as_ref()
                .is_some_and(|build| builds.contains(build)),
        }
    }

    fn runs_on(&self, node: &NodeMaintenance) -> bool {
        node.software
            .daemon
            .as_ref()
            .is_some_and(|program| self.is(program))
            && node
                .software
                .executor
                .as_ref()
                .is_none_or(|program| self.is(program))
    }

    fn name(&self) -> String {
        match self {
            Self::Version(version) => format!("version {version}"),
            Self::Builds(_) => "the new version".into(),
        }
    }
}

/// The next thing to do. Every index is a place in the report.
#[derive(Debug, Eq, PartialEq)]
enum Step {
    /// Wait. Someone else has to solve this, or it passes.
    Pause(Vec<String>),
    Drain(usize),
    /// Wait until the machine is empty.
    Empty(usize, Vec<String>),
    /// Wait until the new version runs on the machine.
    Install(usize),
    /// Wait until the machine is back.
    Return(usize, Vec<String>),
    Undrain(usize),
    Done,
}

/// What this run knows beside the report.
#[derive(Default)]
struct Run {
    /// The machine that this run empties or found being emptied.
    current: Option<Uuid>,
    /// When the program on it had started before the installation.
    before: Option<u64>,
    /// Apps that may stay as they are. An app of another organisation has no
    /// name here, so two of them can look the same and are both listed.
    allowed: Vec<WorkRef>,
    /// Machines where a separate program ran the containers.
    executors: BTreeSet<Uuid>,
}

/// Takes one `work` out of `list`.
fn take(list: &mut Vec<WorkRef>, work: &WorkRef) -> bool {
    let place = list.iter().position(|other| other == work);
    place.map(|place| list.remove(place)).is_some()
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", render::safe(name))
}

fn copy(work: &WorkRef) -> String {
    let name = match &work.name {
        Some(name) => quoted(name),
        None => format!("work of organisation {}", work.organisation_id),
    };
    match work.replica {
        0 => name,
        replica => format!("{name} (copy {})", replica + 1),
    }
}

fn name_of(report: &NodeMaintenanceReport, id: Option<Uuid>) -> Option<String> {
    let node = report.items.iter().find(|node| Some(node.node_id) == id)?;
    Some(quoted(&node.name))
}

fn away(node: &NodeMaintenance) -> Vec<String> {
    node.not_back
        .iter()
        .map(|reason| {
            let what = match reason {
                NotBackReason::Fenced => "is shut out, because the cluster took it for lost",
                NotBackReason::NoContact => {
                    "does not report or keep up with the others, or its clock is wrong"
                }
                NotBackReason::Unhealthy => "reports a fault, such as a full disk",
                NotBackReason::JustStarted => "has only just started",
                NotBackReason::Unknown(_) => "is not back",
            };
            format!("{} {what}", quoted(&node.name))
        })
        .collect()
}

impl Run {
    fn notice_executors(&mut self, report: &NodeMaintenanceReport) {
        let with = report
            .items
            .iter()
            .filter(|node| node.software.executor.is_some());
        self.executors.extend(with.map(|node| node.node_id));
    }

    /// Lets every app that is not ready in `report` stay that way.
    fn allow_unready(&mut self, report: &NodeMaintenanceReport) {
        for node in &report.items {
            // Every machine names most of the same apps again.
            let mut known = self.allowed.clone();
            let blocked = node
                .blockers
                .iter()
                .filter(|blocker| blocker.reason == MaintenanceBlockReason::AppNotReady)
                .filter_map(|blocker| blocker.work.as_ref());
            for work in blocked.chain(&node.starting) {
                if !take(&mut known, work) {
                    self.allowed.push(work.clone());
                }
            }
        }
    }

    /// Why `node` is not back, in words.
    fn away(&self, node: &NodeMaintenance) -> Vec<String> {
        let mut found = away(node);
        if node.software.executor.is_none() && self.executors.contains(&node.node_id) {
            found.push(format!(
                "the program that runs the containers on {} does not report",
                quoted(&node.name)
            ));
        }
        found
    }

    /// A machine that takes work again is no longer this run's: whoever
    /// drains it later decides when it takes work again.
    fn forget_undrained(&mut self, report: &NodeMaintenanceReport) {
        let current = report
            .items
            .iter()
            .find(|node| Some(node.node_id) == self.current);
        if current.is_some_and(|node| node.host && !node.draining) {
            self.current = None;
            self.before = None;
        }
    }

    /// What stops `node` from going down, in words.
    fn blockers(&self, report: &NodeMaintenanceReport, node: &NodeMaintenance) -> Vec<String> {
        let mut found = Vec::new();
        let mut allowed = self.allowed.clone();
        for work in &node.starting {
            take(&mut allowed, work);
        }
        for blocker in &node.blockers {
            let other = name_of(report, blocker.node_id);
            let work = blocker.work.as_ref();
            let named = || work.map_or_else(|| "an app".into(), copy);
            found.push(match &blocker.reason {
                MaintenanceBlockReason::OtherNodeDown => {
                    let other = report
                        .items
                        .iter()
                        .find(|other| Some(other.node_id) == blocker.node_id);
                    found.extend(other.map(away).unwrap_or_default());
                    continue;
                }
                MaintenanceBlockReason::OtherNodeDraining => format!(
                    "{} is being emptied",
                    other.as_deref().unwrap_or("another machine")
                ),
                MaintenanceBlockReason::ControlMajority => {
                    "too few control machines would be left to decide anything".into()
                }
                MaintenanceBlockReason::AppNotReady => {
                    if work.is_some_and(|work| take(&mut allowed, work)) {
                        continue;
                    }
                    match other {
                        Some(other) => format!("{} is not ready on {other}", named()),
                        None => format!("{} has no machine to run on", named()),
                    }
                }
                MaintenanceBlockReason::NoRoom => {
                    format!("no other machine has room for {}", named())
                }
                MaintenanceBlockReason::Unknown(reason) => {
                    format!("the cluster says {}", render::safe(reason))
                }
            });
        }
        found
    }

    fn next(&self, report: &NodeMaintenanceReport, target: &Target) -> Step {
        let nodes = &report.items;
        let draining: Vec<_> = (0..nodes.len()).filter(|&i| nodes[i].draining).collect();
        if let [first, second, ..] = draining[..] {
            return Step::Pause(vec![format!(
                "{} and {} are both being emptied. Let one take work again",
                quoted(&nodes[first].name),
                quoted(&nodes[second].name)
            )]);
        }
        if let [index] = draining[..] {
            let node = &nodes[index];
            if target.runs_on(node) {
                if self.current != Some(node.node_id) {
                    return Step::Pause(vec![format!(
                        "{} already runs the new version and is still being emptied. If you are \
                         done with it, run: cvl node undrain {} --version VERSION",
                        quoted(&node.name),
                        node.node_id
                    )]);
                }
                let away = self.away(node);
                return if away.is_empty() {
                    Step::Undrain(index)
                } else {
                    Step::Return(index, away)
                };
            }
            // Someone may have emptied it for another reason. Installing here
            // first would break the order.
            if let Some(first) = nodes[..index].iter().find(|node| !target.runs_on(node)) {
                return Step::Pause(vec![format!(
                    "{} is being emptied, but {} comes first. Let {} take work again: cvl node \
                     undrain {} --version VERSION",
                    quoted(&node.name),
                    quoted(&first.name),
                    quoted(&node.name),
                    node.node_id
                )]);
            }
            let blockers = self.blockers(report, node);
            if !node.leaving.is_empty() {
                let mut waits = blockers;
                waits.extend(node.leaving.iter().map(|leaving| {
                    let what = match &leaving.how {
                        LeavingHow::Moves => "still has to move",
                        LeavingHow::WaitsWithData => "stops after the others",
                        LeavingHow::Stops => "is stopping",
                        LeavingHow::Ends => "ends by itself",
                        LeavingHow::Unknown(_) => "still runs",
                    };
                    format!("{} {what}", copy(&leaving.work))
                }));
                return Step::Empty(index, waits);
            }
            return if blockers.is_empty() {
                Step::Install(index)
            } else {
                Step::Pause(blockers)
            };
        }
        let Some(index) = (0..nodes.len()).find(|&index| !target.runs_on(&nodes[index])) else {
            let mut waits: Vec<_> = nodes.iter().flat_map(|node| self.away(node)).collect();
            let mut allowed = self.allowed.clone();
            for node in nodes {
                for work in &node.starting {
                    if !take(&mut allowed, work) {
                        waits.push(format!(
                            "{} is not ready on {}",
                            copy(work),
                            quoted(&node.name)
                        ));
                    }
                }
            }
            return if waits.is_empty() {
                Step::Done
            } else {
                Step::Pause(waits)
            };
        };
        let node = &nodes[index];
        // A machine that runs no work has nothing to empty, and is away for a
        // moment while its new version is installed.
        let mut waits = if node.host { away(node) } else { Vec::new() };
        for other in nodes.iter().filter(|other| other.node_id != node.node_id) {
            // The report has what `away` says of them as a blocker.
            waits.extend(self.away(other).into_iter().skip(away(other).len()));
        }
        waits.extend(self.blockers(report, node));
        if waits.is_empty() && !node.host {
            Step::Install(index)
        } else if waits.is_empty() {
            Step::Drain(index)
        } else {
            Step::Pause(waits)
        }
    }
}

/// Several control machines copy the stored state to each other, which works
/// only while all of them store it the same way. So a version that stores it
/// differently is refused before anything stops.
fn check_state_format(
    report: &NodeMaintenanceReport,
    target: &Target,
    state_format: Option<u64>,
) -> Result<(), Failure> {
    let control: Vec<_> = report.items.iter().filter(|node| node.control).collect();
    if control.len() < 2 || control.iter().all(|node| target.runs_on(node)) {
        return Ok(());
    }
    let Some(wanted) = state_format else {
        return Err(local(
            "this cluster has several control machines, so give --state-format: the number after schema= that the new canaverald --state-format-version prints",
        ));
    };
    for node in control {
        match node.software.daemon.as_ref().and_then(|p| p.state_format) {
            Some(format) if format == wanted => {}
            Some(_) => {
                return Err(local(
                    "the new version stores the cluster's state differently. Control machines with the old and the new version cannot work together, so these machines cannot be updated one at a time",
                ))
            }
            None => {
                return Err(local(
                    "a control machine does not say how it stores the cluster's state, because its version is too old. Update the control machines by hand this time",
                ))
            }
        }
    }
    Ok(())
}

/// What the update does to the work on `node`, for the plan.
fn effects(node: &NodeMaintenance) -> Vec<String> {
    let mut lines = Vec::new();
    for leaving in &node.leaving {
        let work = copy(&leaving.work);
        match &leaving.how {
            LeavingHow::Moves if leaving.only_copy => lines.push(format!(
                "{work} has one copy. A second one starts elsewhere first"
            )),
            LeavingHow::WaitsWithData => lines.push(format!(
                "{work} is away while this machine is, because its data is here"
            )),
            LeavingHow::Stops => lines.push(format!("{work} stops")),
            LeavingHow::Ends => lines.push(format!("the update waits until {work} ends")),
            _ => {}
        }
    }
    if node.pauses_control {
        lines.push("the cluster answers nothing while this machine is away. Apps go on".into());
    }
    lines
}

fn plan(report: &NodeMaintenanceReport, target: &Target) -> Vec<String> {
    let mut lines =
        vec!["Order, control machines first because they can work with older ones:".to_owned()];
    for node in &report.items {
        let version = node
            .software
            .daemon
            .as_ref()
            .map_or("an older version".into(), |program| {
                render::safe(&program.version)
            });
        let state = if target.runs_on(node) {
            "already done".to_owned()
        } else {
            format!("runs {version}")
        };
        lines.push(format!("  {} {state}", quoted(&node.name)));
        if !target.runs_on(node) {
            lines.extend(effects(node).into_iter().map(|line| format!("    {line}.")));
        }
    }
    lines
}

impl Upgrade {
    fn target(&self) -> Result<Target, Failure> {
        if self.program.is_empty() {
            let version = self.to.as_deref().unwrap_or(env!("CARGO_PKG_VERSION"));
            return Ok(Target::Version(version.trim_start_matches('v').to_owned()));
        }
        let mut builds = Vec::new();
        for path in &self.program {
            let mut digest = Sha256::new();
            std::fs::File::open(path)
                .and_then(|mut file| std::io::copy(&mut file, &mut digest))
                .map_err(|_| local("could not read the new canaverald file"))?;
            builds.push(
                digest.finalize()[..8]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            );
        }
        Ok(Target::Builds(builds))
    }

    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        self.follow(api, POLL, &mut |line| eprintln!("{line}"))
            .await
    }

    async fn follow(
        self,
        api: &Api,
        poll: Duration,
        say: &mut dyn FnMut(&str),
    ) -> Result<Value, Failure> {
        let target = self.target()?;
        let mut report = read(api).await?;
        check_state_format(&report, &target, self.state_format)?;
        for line in plan(&report, &target) {
            say(&line);
        }
        let mut run = Run::default();
        run.notice_executors(&report);
        if self.allow_unready_apps {
            run.allow_unready(&report);
        }
        if self.plan {
            if let Step::Pause(waits) = run.next(&report, &target) {
                say(&format!("It would wait now: {}.", waits.join("; ")));
            }
            return Ok(done(&report));
        }
        let mut last = String::new();
        let mut silent = false;
        loop {
            let step = run.next(&report, &target);
            let line = match &step {
                Step::Done => {
                    say(&format!("Every machine runs {}.", target.name()));
                    return Ok(done(&report));
                }
                Step::Pause(waits) => format!("Paused: {}.", waits.join("; ")),
                Step::Drain(index) => {
                    let node = &report.items[*index];
                    run.current = Some(node.node_id);
                    run.before = None;
                    if set_draining(api, node.node_id, true).await? {
                        format!("Emptying {}.", quoted(&node.name))
                    } else {
                        SILENT.into()
                    }
                }
                Step::Empty(index, waits) => {
                    let node = &report.items[*index];
                    run.current = Some(node.node_id);
                    format!("Emptying {}: {}.", quoted(&node.name), waits.join("; "))
                }
                Step::Install(index) => {
                    let node = &report.items[*index];
                    // The start time to compare with belongs to one machine.
                    if run.current.replace(node.node_id) != Some(node.node_id) {
                        run.before = None;
                    }
                    let started = node.software.daemon.as_ref().map(|p| p.started_at);
                    let before = *run.before.get_or_insert(started.unwrap_or_default());
                    let settled = node.not_back.is_empty();
                    if settled && started.is_some_and(|started| started != before) {
                        return Err(rolled_back());
                    }
                    format!(
                        "{} can go down. Install {} on it now, for example with: sudo ./canaverald install",
                        quoted(&node.name),
                        target.name()
                    )
                }
                Step::Return(_, waits) => format!("Waiting: {}.", waits.join("; ")),
                Step::Undrain(index) => {
                    let node = &report.items[*index];
                    if set_draining(api, node.node_id, false).await? {
                        format!("{} is back and takes work again.", quoted(&node.name))
                    } else {
                        SILENT.into()
                    }
                }
            };
            if line != last {
                say(&line);
                last = line;
            }
            loop {
                tokio::time::sleep(poll).await;
                match read(api).await {
                    Ok(value) => {
                        report = value;
                        silent = false;
                        run.notice_executors(&report);
                        run.forget_undrained(&report);
                        break;
                    }
                    Err(failure) if passes(&failure) => {
                        if !std::mem::replace(&mut silent, true) {
                            say(SILENT);
                        }
                    }
                    Err(failure) => return Err(failure),
                }
            }
        }
    }
}

fn rolled_back() -> Failure {
    local(
        "the machine started again without the new version. If its installer failed, it put the old version back, and the other machines keep theirs. Look at what the installer printed. Then run this command again, or give the machine its work back with cvl node undrain",
    )
}

/// Whether the cluster can answer again without anyone doing something: a
/// control machine restarts in the middle of this.
fn passes(failure: &Failure) -> bool {
    match failure {
        Failure::Network => true,
        Failure::Api(refusal) => refusal.status >= 500 || matches!(refusal.status, 408 | 429),
        _ => false,
    }
}

async fn read(api: &Api) -> Result<NodeMaintenanceReport, Failure> {
    let value = api.send(api.client.get_node_maintenance()).await?;
    serde_json::from_value(value).map_err(|_| Failure::Network)
}

/// Every report of a node gives it a new version, so a change that lost to
/// one is tried again. It returns `false` when the cluster does not answer
/// now: the next look at it leads here again.
async fn set_draining(api: &Api, node_id: Uuid, draining: bool) -> Result<bool, Failure> {
    let node = match api.send(api.client.get_node(node_id)).await {
        Ok(node) => node,
        Err(failure) if passes(&failure) => return Ok(false),
        Err(failure) => return Err(failure),
    };
    let mut version = node["version"].as_u64().ok_or(Failure::Network)?;
    let mut tries = 0;
    loop {
        let body = Body::raw(json!({"draining": draining}));
        match api
            .send(api.client.set_node_placement(node_id, version, body))
            .await
        {
            Ok(_) => return Ok(true),
            Err(Failure::CurrentVersion { version: now, .. }) if tries < 5 => version = now,
            // The next look at the cluster shows whether it happened.
            Err(Failure::Uncertain { .. }) => return Ok(false),
            Err(failure) if passes(&failure) => return Ok(false),
            Err(failure) => return Err(failure),
        }
        tries += 1;
    }
}

fn done(report: &NodeMaintenanceReport) -> Value {
    json!({"items": report.items.iter().map(|node| json!(node)).collect::<Vec<_>>()})
}

pub(super) static MACHINES: Listing = Listing {
    columns: &[
        ("NAME", |node| Cell::of(&node["name"])),
        ("ROLE", |node| {
            Cell::new(if node["control"] == true {
                "control"
            } else {
                "worker"
            })
        }),
        ("VERSION", |node| Cell::new(versions(node))),
        ("STATE", |node| match reasons(&node["notBack"]) {
            Some(away) => Cell::toned(away, Tone::Bad),
            None if node["draining"] == true => Cell::toned("draining", Tone::Waiting),
            None => Cell::toned("back", Tone::Good),
        }),
        ("CAN GO DOWN", |node| {
            let blocked = node["blockers"].as_array().into_iter().flatten();
            let blocked: BTreeSet<_> = blocked
                .map(|blocker| render::words(&blocker["reason"]))
                .collect();
            if !blocked.is_empty() {
                let blocked: Vec<_> = blocked.into_iter().collect();
                return Cell::toned(format!("no: {}", blocked.join(", ")), Tone::Bad);
            }
            match node["leaving"].as_array().map_or(0, Vec::len) {
                0 => Cell::toned("yes", Tone::Good),
                1 => Cell::toned("after 1 piece of work left", Tone::Waiting),
                left => Cell::toned(format!("after {left} pieces of work left"), Tone::Waiting),
            }
        }),
        ("ID", |node| Cell::of(&node["nodeId"])),
    ],
    empty: "No nodes.",
};

/// The version of the machine, or both when its two programs differ.
fn versions(node: &Value) -> String {
    let of = |role: &str| node["software"][role]["version"].as_str();
    match (of("daemon"), of("executor")) {
        (Some(daemon), Some(executor)) if daemon != executor => {
            format!("{daemon}, containers {executor}")
        }
        (Some(daemon), _) => daemon.to_owned(),
        (None, _) => "older".to_owned(),
    }
}

fn reasons(values: &Value) -> Option<String> {
    let words: Vec<_> = values.as_array()?.iter().map(render::words).collect();
    (!words.is_empty()).then(|| words.join(", "))
}

#[cfg(test)]
mod tests {
    use super::super::fake_api;
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    const OLD: &str = "1.0.0";
    const NEW: &str = "1.1.0";

    fn id(node: u8) -> Uuid {
        Uuid::from_u128(node.into())
    }

    /// A healthy worker with the old version and nothing on it. Node 1 has
    /// the control role.
    fn node(number: u8) -> Value {
        json!({
            "nodeId": id(number), "name": format!("node-{number}"), "control": number == 1,
            "host": true, "draining": false, "notBack": [], "starting": [], "blockers": [],
            "leaving": [], "pausesControl": number == 1,
            "software": {
                "daemon": {"version": OLD, "startedAt": 10, "stateFormat": 70},
                "executor": {"version": OLD, "startedAt": 11},
            },
        })
    }

    fn updated(number: u8) -> Value {
        let mut value = node(number);
        for (role, started) in [("daemon", 100), ("executor", 101)] {
            value["software"][role]["version"] = json!(NEW);
            value["software"][role]["startedAt"] = json!(started);
        }
        value
    }

    fn with(mut node: Value, fields: Value) -> Value {
        for (name, value) in fields.as_object().unwrap() {
            node[name] = value.clone();
        }
        node
    }

    fn work(name: &str) -> Value {
        json!({
            "kind": "app", "organisationId": id(90), "projectId": id(91), "id": id(92),
            "name": name, "replica": 0, "level": {"id": 3, "name": "Normal"},
            "resources": {
                "cpuMillicores": 1, "memoryBytes": 1, "diskBytes": 0, "gpuMemoryBytes": 0,
            },
        })
    }

    fn draining(number: u8) -> Value {
        with(node(number), json!({"draining": true}))
    }

    fn upgrade(arguments: &[&str]) -> Upgrade {
        use clap::Parser;
        #[derive(Parser)]
        struct Grammar {
            #[command(flatten)]
            upgrade: Upgrade,
        }
        let arguments = ["upgrade", "--to", NEW].iter().chain(arguments);
        Grammar::try_parse_from(arguments).unwrap().upgrade
    }

    struct Told {
        result: Result<Value, Failure>,
        lines: Vec<String>,
        /// The node and the value of each drain and undrain.
        changes: Vec<(String, bool)>,
    }

    /// Runs the command against these reports, one for each look. The API
    /// accepts every drain and undrain.
    async fn follow(arguments: &[&str], reports: Vec<Vec<Value>>, changes: usize) -> Told {
        follow_on(FakeApi::new(), arguments, reports, changes).await
    }

    async fn follow_on(
        fake: FakeApi,
        arguments: &[&str],
        reports: Vec<Vec<Value>>,
        changes: usize,
    ) -> Told {
        for report in reports {
            let reply = match &report[..] {
                [] => FakeResponse::problem(503, "unavailable"),
                nodes => FakeResponse::new(200, json!({"items": nodes})),
            };
            fake.reply("getNodeMaintenance", reply);
        }
        for _ in 0..changes {
            fake.reply("getNode", FakeResponse::new(200, json!({"version": 5})));
            fake.reply("setNodePlacement", FakeResponse::new(200, json!({})));
        }
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let mut lines = Vec::new();
        let result = upgrade(arguments)
            .follow(&api, Duration::ZERO, &mut |line| {
                lines.push(line.to_owned())
            })
            .await;
        let changes = fake
            .requests()
            .into_iter()
            .filter(|request| request.operation == "setNodePlacement")
            .map(|request| (request.path, request.body["draining"] == true))
            .collect();
        Told {
            result,
            lines,
            changes,
        }
    }

    fn placement(number: u8) -> String {
        format!("/nodes/{}/placement", id(number))
    }

    fn position(told: &Told, part: &str) -> usize {
        told.lines
            .iter()
            .position(|line| line.contains(part))
            .unwrap_or_else(|| panic!("nothing says {part:?}: {:#?}", told.lines))
    }

    #[tokio::test]
    async fn machines_are_updated_one_after_the_other_from_control_to_worker() {
        let away = with(
            draining(1),
            json!({"notBack": ["no_contact"], "leaving": []}),
        );
        let settling = with(
            updated(1),
            json!({"draining": true, "notBack": ["just_started"]}),
        );
        let told = follow(
            &[],
            vec![
                vec![node(1), node(2)],
                vec![
                    with(
                        draining(1),
                        json!({"leaving": [
                            {"work": work("shop"), "how": "moves", "onlyCopy": true},
                        ]}),
                    ),
                    node(2),
                ],
                vec![draining(1), node(2)],
                vec![draining(1), node(2)],
                // The only control machine restarts, so nothing answers.
                vec![],
                vec![],
                vec![away, node(2)],
                vec![settling, node(2)],
                vec![with(updated(1), json!({"draining": true})), node(2)],
                vec![updated(1), node(2)],
                vec![updated(1), draining(2)],
                vec![updated(1), with(updated(2), json!({"draining": true}))],
                vec![updated(1), updated(2)],
            ],
            4,
        )
        .await;
        told.result.as_ref().unwrap();
        assert_eq!(
            told.changes,
            [
                (placement(1), true),
                (placement(1), false),
                (placement(2), true),
                (placement(2), false)
            ]
        );
        let order = [
            "\"shop\" still has to move",
            "\"node-1\" can go down. Install version 1.1.0 on it now",
            "The cluster does not answer",
            "\"node-1\" has only just started",
            "\"node-1\" is back and takes work again",
            "\"node-2\" can go down",
            "\"node-2\" is back",
            "Every machine runs version 1.1.0",
        ]
        .map(|part| position(&told, part));
        assert!(order.is_sorted(), "{:#?}", told.lines);
        // The same line is not repeated while nothing changes.
        let asked = told
            .lines
            .iter()
            .filter(|line| line.contains("can go down"));
        assert_eq!(asked.count(), 2);
    }

    #[tokio::test]
    async fn it_waits_with_the_reason_and_goes_on_when_that_is_solved() {
        let blocked = with(
            node(2),
            json!({"blockers": [
                {"reason": "other_node_down", "nodeId": id(3)},
                {"reason": "app_not_ready", "nodeId": id(3), "work": work("shop")},
                {"reason": "no_room", "work": work("mail")},
                {"reason": "control_majority"},
            ]}),
        );
        let down = with(updated(3), json!({"notBack": ["no_contact"]}));
        let told = follow(
            &[],
            vec![
                vec![updated(1), blocked, down],
                vec![updated(1), node(2), updated(3)],
                vec![updated(1), draining(2), updated(3)],
                vec![
                    updated(1),
                    with(updated(2), json!({"draining": true})),
                    updated(3),
                ],
                vec![updated(1), updated(2), updated(3)],
            ],
            2,
        )
        .await;
        told.result.as_ref().unwrap();
        let paused = &told.lines[position(&told, "Paused")];
        for reason in [
            "\"node-3\" does not report or keep up with the others, or its clock is wrong",
            "\"shop\" is not ready on \"node-3\"",
            "no other machine has room for \"mail\"",
            "too few control machines",
        ] {
            assert!(paused.contains(reason), "{paused}");
        }
        assert!(position(&told, "Paused") < position(&told, "Emptying \"node-2\""));
        assert_eq!(told.changes, [(placement(2), true), (placement(2), false)]);
    }

    #[tokio::test]
    async fn a_failed_installation_stops_the_update_and_leaves_the_others_alone() {
        let mut restarted = draining(1);
        restarted["software"]["daemon"]["startedAt"] = json!(50);
        let told = follow(
            &[],
            vec![
                vec![node(1), node(2)],
                vec![draining(1), node(2)],
                vec![restarted, node(2)],
            ],
            1,
        )
        .await;
        let failure = told.result.unwrap_err();
        assert_eq!(failure.exit_code(), 2);
        assert!(failure.to_string().contains("without the new version"));
        assert_eq!(told.changes, [(placement(1), true)]);
    }

    #[tokio::test]
    async fn control_machines_that_store_the_state_differently_are_never_mixed() {
        let second = |fields: Value| with(node(2), fields);
        let refused = |arguments: &'static [&str], nodes: Vec<Value>| async move {
            let told = follow(arguments, vec![nodes], 0).await;
            assert_eq!(told.changes, []);
            told.result.unwrap_err().to_string()
        };
        let control = json!({"control": true});
        let both = || vec![node(1), second(control.clone())];
        assert!(refused(&[], both()).await.contains("--state-format"));
        assert!(refused(&["--state-format", "71"], both())
            .await
            .contains("cannot work together"));
        let silent = second(json!({"control": true, "software": {}}));
        assert!(refused(&["--state-format", "70"], vec![node(1), silent])
            .await
            .contains("too old"));
        // With the same format, and with one control machine, it plans.
        for (arguments, nodes) in [
            (&["--state-format", "70", "--plan"][..], both()),
            (&["--plan"][..], vec![node(1), node(2)]),
        ] {
            let told = follow(arguments, vec![nodes], 0).await;
            told.result.as_ref().unwrap();
            assert_eq!(told.changes, []);
            position(
                &told,
                "the cluster answers nothing while this machine is away",
            );
        }
    }

    #[tokio::test]
    async fn the_plan_names_apps_that_feel_it() {
        let busy = with(
            node(1),
            json!({"leaving": [
                {"work": work("shop"), "how": "moves", "onlyCopy": true},
                {"work": work("twin"), "how": "moves", "onlyCopy": false},
                {"work": work("books"), "how": "waits_with_data", "onlyCopy": true},
            ]}),
        );
        let told = follow(&["--plan"], vec![vec![busy, updated(2)]], 0).await;
        told.result.as_ref().unwrap();
        position(&told, "\"shop\" has one copy");
        position(&told, "\"books\" is away while this machine is");
        position(&told, "\"node-2\" already done");
        assert!(!told.lines.iter().any(|line| line.contains("twin")));
    }

    fn step(run: &Run, nodes: Vec<Value>) -> Step {
        let report = serde_json::from_value(json!({"items": nodes})).unwrap();
        run.next(&report, &Target::Version(NEW.into()))
    }

    #[test]
    fn a_machine_that_someone_else_drained_stays_empty() {
        let kept = with(updated(2), json!({"draining": true}));
        let nodes = vec![updated(1), kept];
        let Step::Pause(waits) = step(&Run::default(), nodes.clone()) else {
            panic!("it goes on");
        };
        assert!(waits[0].contains("cvl node undrain"));
        let mut run = Run {
            current: Some(id(2)),
            ..Run::default()
        };
        assert_eq!(step(&run, nodes), Step::Undrain(1));
        let report = json!({"items": [updated(1), updated(2)]});
        run.forget_undrained(&serde_json::from_value(report).unwrap());
        assert_eq!(run.current, None);
    }

    #[test]
    fn a_machine_that_someone_else_drained_does_not_jump_the_queue() {
        let run = Run::default();
        let Step::Pause(waits) = step(&run, vec![node(1), draining(2)]) else {
            panic!("the worker would go first");
        };
        assert!(waits[0].contains("\"node-2\" is being emptied, but \"node-1\" comes first"));
        // It is taken over when it is its turn.
        assert_eq!(step(&run, vec![updated(1), draining(2)]), Step::Install(1));
    }

    #[test]
    fn a_machine_whose_container_program_went_silent_is_not_done() {
        let mut silent = updated(2);
        silent["software"]["executor"] = Value::Null;
        let nodes = vec![updated(1), silent.clone(), updated(3)];
        // Some machines never had one.
        let mut run = Run::default();
        assert_eq!(step(&run, nodes.clone()), Step::Done);
        run.current = Some(id(2));
        run.executors.insert(id(2));
        let says = |step: Step| match step {
            Step::Pause(waits) | Step::Return(_, waits) => waits.join("; "),
            step => panic!("it goes on: {step:?}"),
        };
        let reason = "the program that runs the containers on \"node-2\" does not report";
        assert_eq!(says(step(&run, nodes)), reason);
        let drained = with(silent.clone(), json!({"draining": true}));
        assert_eq!(says(step(&run, vec![updated(1), drained])), reason);
        // The next machine waits for it too.
        assert_eq!(says(step(&run, vec![updated(1), silent, node(3)])), reason);
    }

    #[test]
    fn only_as_many_hidden_apps_as_before_may_stay_unready() {
        let hidden = json!({
            "kind": "app", "organisationId": id(90), "replica": 0,
            "level": {"id": 3, "name": "Normal"},
            "resources": work("shop")["resources"],
        });
        let blocked = |number: u8, count: usize| {
            let blocker = json!({"reason": "app_not_ready", "nodeId": id(3), "work": hidden});
            with(node(number), json!({"blockers": vec![blocker; count]}))
        };
        let on_it =
            |count: usize| with(updated(3), json!({"starting": vec![hidden.clone(); count]}));
        let report = |count: usize| vec![blocked(1, count), blocked(2, count), on_it(count)];
        let mut run = Run::default();
        let before = json!({"items": report(1)});
        run.allow_unready(&serde_json::from_value(before).unwrap());
        assert_eq!(run.allowed.len(), 1, "each machine names the same app");
        assert_eq!(step(&run, report(1)), Step::Drain(0));
        assert!(matches!(step(&run, report(2)), Step::Pause(_)));
        let done = |count| vec![updated(1), updated(2), on_it(count)];
        assert_eq!(step(&run, done(1)), Step::Done);
        assert!(matches!(step(&run, done(2)), Step::Pause(_)));
    }

    #[tokio::test]
    async fn a_moment_without_an_answer_does_not_end_the_update() {
        let fake = FakeApi::new();
        fake.reply("getNode", FakeResponse::problem(503, "unavailable"));
        let back = || with(updated(1), json!({"draining": true}));
        let told = follow_on(
            fake,
            &[],
            vec![
                vec![node(1)],
                vec![node(1)],
                vec![draining(1)],
                vec![back()],
                vec![updated(1)],
            ],
            2,
        )
        .await;
        told.result.as_ref().unwrap();
        assert_eq!(told.changes, [(placement(1), true), (placement(1), false)]);
        assert!(position(&told, SILENT) < position(&told, "Emptying"));
    }

    #[test]
    fn a_control_machine_without_work_is_not_drained() {
        let alone = |node: Value| with(node, json!({"host": false}));
        let run = Run::default();
        assert_eq!(step(&run, vec![alone(node(1))]), Step::Install(0));
        let away = with(alone(node(1)), json!({"notBack": ["no_contact"]}));
        assert_eq!(step(&run, vec![away]), Step::Install(0));
        assert_eq!(step(&run, vec![alone(updated(1)), node(2)]), Step::Drain(1));
    }

    #[test]
    fn a_machine_is_done_only_when_both_its_programs_are_new() {
        let mut half = updated(1);
        half["software"]["executor"]["version"] = json!(OLD);
        assert_eq!(step(&Run::default(), vec![half]), Step::Drain(0));
        assert_eq!(step(&Run::default(), vec![updated(1)]), Step::Done);
        // An app that was not ready before may stay so.
        let ill = with(updated(1), json!({"starting": [work("shop")]}));
        assert!(matches!(
            step(&Run::default(), vec![ill.clone()]),
            Step::Pause(_)
        ));
        let run = Run {
            allowed: vec![serde_json::from_value(work("shop")).unwrap()],
            ..Run::default()
        };
        assert_eq!(step(&run, vec![ill]), Step::Done);
    }

    #[test]
    fn a_program_file_is_compared_by_its_contents() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("canaverald");
        std::fs::write(&file, b"abc").unwrap();
        let mut upgrade = upgrade(&[]);
        upgrade.to = None;
        upgrade.program = vec![file];
        let target = upgrade.target().unwrap();
        let mut program: RunningProgram =
            serde_json::from_value(json!({"version": NEW, "startedAt": 1})).unwrap();
        assert!(!target.is(&program));
        program.build = Some("ba7816bf8f01cfea".into());
        assert!(target.is(&program));
    }
}
