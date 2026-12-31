//! What the maintenance report says while machines are emptied and restart.

use super::*;
use canaveral_domain_cluster::{
    Leaving, MaintenanceBlockReason, NodeMaintenance, NodeSoftware, NotBackReason, RunningProgram,
};

impl Cluster {
    /// Every node says at `at` that it runs, and `restarted` that it started
    /// at that moment.
    fn hear(&mut self, at: Timestamp, restarted: Option<NodeActor>) {
        for node in self.hosts.clone().into_iter().chain([CONTROL]) {
            let mut value = fixture_node(&self.tx, node);
            value.inventory.reported_at = at;
            if restarted == Some(node) || value.inventory.features.is_empty() {
                let program = RunningProgram {
                    version: "1.2.3".into(),
                    build: None,
                    state_format: Some(7),
                    started_at: if restarted == Some(node) { at } else { 0 },
                    state_read_at: None,
                };
                value
                    .inventory
                    .features
                    .retain(|name| !name.starts_with("daemon_"));
                value
                    .inventory
                    .features
                    .extend(program.feature_names(NodeSoftware::DAEMON));
            }
            put_node(&mut self.tx, value);
        }
    }

    fn maintenance(&self, at: Timestamp) -> Vec<NodeMaintenance> {
        let view = read_view(
            &self.tx,
            Query {
                actor: Actor::Session(verifier(1)),
                at,
                kind: QueryKind::NodeMaintenance,
            },
        )
        .unwrap()
        .unwrap()
        .value;
        let View::NodeMaintenance(report) = view else {
            panic!("not a maintenance report")
        };
        report.items
    }

    pub(super) fn of(&self, at: Timestamp, node: NodeActor) -> NodeMaintenance {
        self.maintenance(at)
            .into_iter()
            .find(|entry| entry.node_id == node.node_id)
            .unwrap()
    }
}

fn reasons(entry: &NodeMaintenance) -> Vec<(MaintenanceBlockReason, Option<Uuid>)> {
    entry
        .blockers
        .iter()
        .map(|blocker| (blocker.reason, blocker.node_id))
        .collect()
}

const NOW: Timestamp = 1_000_000;

#[test]
fn the_report_follows_a_machine_from_the_drain_until_it_is_back() {
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
    let service = cluster.service();
    let [(0, from)] = cluster.serving(service)[..] else {
        panic!("one copy serves");
    };
    cluster.hear(NOW, None);
    let report = cluster.maintenance(NOW);
    assert!(report[0].control, "control nodes come first");
    assert_eq!(report.len(), 4);
    for entry in &report {
        assert_eq!(
            (&entry.not_back[..], &entry.blockers[..]),
            (&[][..], &[][..])
        );
        let program = entry.software.daemon.as_ref().unwrap();
        assert_eq!(
            (program.version.as_str(), program.state_format),
            ("1.2.3", Some(7))
        );
    }
    // The app's only copy is named before anything stops.
    let before = cluster.of(NOW, from);
    assert_eq!(before.leaving.len(), 1);
    let copy = &before.leaving[0];
    assert_eq!((copy.how, copy.only_copy), (Leaving::Moves, true));
    assert_eq!(
        copy.work.id, None,
        "an operator without a role in the project"
    );

    cluster.drain(from, true);
    let draining = cluster.of(NOW, from);
    assert!(draining.draining && draining.leaving.len() == 1);
    assert_eq!(reasons(&draining), []);
    let other = [HOST, SECOND, THIRD]
        .into_iter()
        .find(|host| *host != from)
        .unwrap();
    assert_eq!(
        reasons(&cluster.of(NOW, other)),
        [(
            MaintenanceBlockReason::OtherNodeDraining,
            Some(from.node_id)
        )]
    );
    cluster.settle(1);
    assert_eq!(cluster.of(NOW, from).leaving, [], "it can go down now");

    // It stops, and its silence is noticed. That does not concern itself.
    let later = NOW + 60;
    cluster.hear(later, None);
    let mut silent = fixture_node(&cluster.tx, from);
    silent.inventory.reported_at = NOW;
    put_node(&mut cluster.tx, silent);
    let away = cluster.of(later, from);
    assert_eq!(away.not_back, [NotBackReason::NoContact]);
    assert_eq!(reasons(&away), []);
    assert!(
        reasons(&cluster.of(later, other))
            .contains(&(MaintenanceBlockReason::OtherNodeDown, Some(from.node_id)))
    );

    // Right after the start, older reports can still make it look ready.
    let started = later + 30;
    cluster.hear(started, Some(from));
    assert_eq!(
        cluster.of(started + 19, from).not_back,
        [NotBackReason::JustStarted]
    );
    assert_eq!(cluster.of(started + 20, from).not_back, []);
    cluster.drain(from, false);
    cluster.settle(1);
    assert_eq!(reasons(&cluster.of(started + 20, other)), []);
}

#[test]
fn the_report_names_an_app_without_room_and_one_that_is_not_ready() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    cluster.hear(NOW, None);
    let service = cluster.service();
    let on = |cluster: &Cluster| {
        let mut nodes: Vec<_> = cluster
            .serving(service)
            .into_iter()
            .map(|(_, node)| node)
            .collect();
        nodes.dedup();
        nodes
    };
    assert_eq!(on(&cluster).len(), 2, "one copy on each host");
    assert_eq!(reasons(&cluster.of(NOW, HOST)), []);
    // Each copy takes 32, and the other host is full with its own.
    cluster.resize(SECOND, 40);
    let full = cluster.of(NOW, HOST);
    assert_eq!(reasons(&full), [(MaintenanceBlockReason::NoRoom, None)]);
    assert!(full.blockers[0].work.is_some());
    assert!(!full.leaving[0].only_copy);
    cluster.resize(SECOND, 250);
    assert_eq!(reasons(&cluster.of(NOW, HOST)), []);

    // The copy on the other host stops answering.
    let clock = maintenance::clock(&cluster.tx).unwrap().at;
    crate::testing::advance_fixture_clock(&mut cluster.tx, clock + 60).unwrap();
    let waiting = cluster.of(NOW, HOST);
    assert_eq!(
        reasons(&waiting),
        [
            (MaintenanceBlockReason::AppNotReady, Some(SECOND.node_id)),
            // A host whose place in the network is not confirmed takes nothing.
            (MaintenanceBlockReason::NoRoom, None),
        ]
    );
    assert_eq!(waiting.starting.len(), 1, "its own copy went silent too");
    cluster.settle(0);
    assert_eq!(reasons(&cluster.of(NOW, HOST)), []);
}

#[test]
fn the_report_keeps_a_majority_of_three_control_nodes() {
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
    cluster.hear(NOW, None);
    assert!(
        cluster.of(NOW, CONTROL).pauses_control,
        "it is the only one"
    );
    for node in [HOST, SECOND] {
        let mut value = fixture_node(&cluster.tx, node);
        value.cluster.roles.control = true;
        put_node(&mut cluster.tx, value);
    }
    let healthy = cluster.of(NOW, HOST);
    assert!(!healthy.pauses_control);
    assert_eq!(reasons(&healthy), []);
    let mut ill = fixture_node(&cluster.tx, SECOND);
    ill.inventory.health = Some(NodeHealth {
        healthy: false,
        reported_at: NOW,
    });
    put_node(&mut cluster.tx, ill);
    assert_eq!(
        reasons(&cluster.of(NOW, HOST)),
        [
            (MaintenanceBlockReason::OtherNodeDown, Some(SECOND.node_id)),
            (MaintenanceBlockReason::ControlMajority, None),
        ]
    );
    // The one that is ill may go down: the two others are a majority.
    assert_eq!(reasons(&cluster.of(NOW, SECOND)), []);
    // A worker never counts.
    assert_eq!(
        reasons(&cluster.of(NOW, THIRD)),
        [(MaintenanceBlockReason::OtherNodeDown, Some(SECOND.node_id))]
    );
}

#[test]
fn an_extra_copy_that_serves_lets_the_emptied_machine_go_down() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    cluster.hear(NOW, None);
    let service = cluster.service();
    let from = cluster.serving(service)[0].1;
    let other = if from == HOST { SECOND } else { HOST };
    // The other machine has room for one copy: the extra one, not a new
    // place for the app's own.
    cluster.resize(other, 32);
    cluster.drain(from, true);
    cluster.settle(1);
    let emptied = cluster.of(NOW, from);
    assert_eq!((reasons(&emptied), &emptied.leaving[..]), (vec![], &[][..]));
    // The machine with the extra copy is the one that has to stay.
    let missing = (MaintenanceBlockReason::AppNotReady, None);
    assert!(reasons(&cluster.of(NOW, other)).contains(&missing));
    // Once the extra copy is silent, the app is missing everywhere.
    let clock = maintenance::clock(&cluster.tx).unwrap().at;
    crate::testing::advance_fixture_clock(&mut cluster.tx, clock + 60).unwrap();
    assert!(reasons(&cluster.of(NOW, from)).contains(&missing));
}

#[test]
fn an_old_contact_from_before_a_change_of_roles_says_nothing() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    cluster.hear(NOW, None);
    let (key, record) = crate::cluster_records::protected::stage_host_contact(HostContact {
        node: SECOND,
        revision: 1,
        last_report_at: Some(NOW - 600),
    })
    .into_write();
    cluster.tx.put(key, record).unwrap();
    // A worker's own clock can be wrong, so its contact decides.
    assert_eq!(cluster.of(NOW, SECOND).not_back, [NotBackReason::NoContact]);
    let worker = fixture_node(&cluster.tx, SECOND);
    for (control, host) in [(true, false), (true, true), (false, false)] {
        let mut value = worker.clone();
        value.cluster.roles.control = control;
        if !host {
            value.cluster.roles.host.clear();
        }
        put_node(&mut cluster.tx, value);
        assert_eq!(cluster.of(NOW, SECOND).not_back, [], "{control} {host}");
        assert_eq!(
            cluster.of(NOW + 46, SECOND).not_back,
            [NotBackReason::NoContact]
        );
    }
}

/// The report of a control machine that also runs containers can go through
/// another control machine, so on its own it does not prove that this one
/// keeps up.
#[test]
fn a_control_machine_is_back_once_its_own_state_keeps_up() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    for host in [true, false] {
        for (read, back) in [
            (None, true),
            (Some(NOW), true),
            (Some(NOW - 46), false),
            (Some(0), false),
        ] {
            cluster.hear(NOW, None);
            let mut value = fixture_node(&cluster.tx, SECOND);
            value.cluster.roles.control = true;
            if !host {
                value.cluster.roles.host.clear();
            }
            value
                .inventory
                .features
                .retain(|name| !name.starts_with("daemon_read_"));
            value
                .inventory
                .features
                .extend(read.map(|at: Timestamp| format!("daemon_read_{at}")));
            put_node(&mut cluster.tx, value);
            let missing = if back {
                vec![]
            } else {
                vec![NotBackReason::NoContact]
            };
            assert_eq!(cluster.of(NOW, SECOND).not_back, missing, "{host} {read:?}");
        }
    }
}

#[test]
fn only_an_operator_reads_the_report() {
    let cluster = Cluster::new(&[HOST], 1);
    for actor in [cluster.owner, Actor::Node(HOST)] {
        assert!(read_as(&cluster.tx, actor, QueryKind::NodeMaintenance).is_err());
    }
}
