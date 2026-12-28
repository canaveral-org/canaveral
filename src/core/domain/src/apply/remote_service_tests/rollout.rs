//! Changing the settings of a service with several copies, driven the way
//! the daemon drives it. `settle` checks after every step how many serve.

use super::moves::Cluster;
use super::*;
use serde_json::json;

const HOSTS: [NodeActor; 3] = [HOST, SECOND, THIRD];

fn edit(cluster: &mut Cluster, patch: serde_json::Value) -> Version {
    let applied = cluster.edit(patch);
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    let object = cluster.service();
    permanent::row(&cluster.tx, object).ok().unwrap().generation
}

fn rename(cluster: &mut Cluster, name: &str) -> Version {
    edit(cluster, json!({ "name": name }))
}

fn scale(cluster: &mut Cluster, replicas: u16) {
    edit(
        cluster,
        json!({"workload": {"config": {"replicas": replicas}}}),
    );
}

/// The generation and permit of the copy in each slot.
fn copies(cluster: &Cluster, replicas: u16) -> Vec<(Version, Version)> {
    (0..replicas)
        .map(|slot| {
            let view = cluster.view(cluster.service(), slot);
            (view.resource.generation, view.permit.expect("a copy").id)
        })
        .collect()
}

fn generations(cluster: &Cluster, replicas: u16) -> Vec<Version> {
    copies(cluster, replicas)
        .into_iter()
        .map(|(generation, _)| generation)
        .collect()
}

/// The reason and the message of a change that the service shows.
fn changing(cluster: &Cluster) -> Option<(String, String)> {
    shown(&cluster.tx, cluster.owner, cluster.service())
        .conditions
        .into_iter()
        .find(|condition| condition.kind == PermanentConditionType::Changing)
        .map(|condition| (condition.reason, condition.message.unwrap()))
}

/// The generation and state of every copy that the service shows, once it no
/// longer says that a copy is not ready.
fn shown_ready(cluster: &Cluster) -> Vec<(Version, ReplicaState)> {
    let value = shown(&cluster.tx, cluster.owner, cluster.service());
    assert!(
        !value.conditions.iter().any(|condition| matches!(
            condition.kind,
            PermanentConditionType::ReadinessPending | PermanentConditionType::NotReady
        )),
        "{:?}",
        value.conditions
    );
    let reports = value.observed.iter();
    reports.map(|copy| (copy.generation, copy.state)).collect()
}

#[test]
fn a_change_replaces_every_copy_while_as_many_keep_serving() {
    for replicas in [2, 3, 5] {
        let mut cluster = Cluster::new(&HOSTS, replicas);
        let service = cluster.service();
        let before = cluster.serving(service);
        let new = rename(&mut cluster, "renamed");
        assert_eq!(cluster.serving(service), before, "the edit stops nothing");
        cluster.settle(replicas);
        assert_eq!(generations(&cluster, replicas), vec![new; replicas.into()]);
        assert_eq!(cluster.serving(service).len(), usize::from(replicas));
        assert_eq!(cluster.moves(), ServiceMoves::default(), "no extra copy");
        assert_eq!(
            container::rollout::rollout(&cluster.tx, service).unwrap(),
            ServiceRollout::default(),
            "the earlier settings are gone"
        );
    }
}

#[test]
fn a_change_that_never_becomes_healthy_leaves_the_old_copies_and_can_be_undone() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    let before = copies(&cluster, 3);
    let name = permanent::row(&cluster.tx, service).ok().unwrap().spec.name;
    cluster.broken_from = before[0].0 + 1;
    let broken = rename(&mut cluster, "broken");
    cluster.settle(3);
    assert_eq!(copies(&cluster, 3), before, "no old copy stopped");
    let standins = cluster.moves().standins;
    assert_eq!(standins.len(), 1, "one new copy was tried");
    assert!(standins.values().all(|copy| copy.generation == broken));
    assert_eq!(
        changing(&cluster),
        Some((
            "waiting_for_new_copy".into(),
            "0 of 3 copies have the new settings. No other copy stops until the newest one is healthy."
                .into()
        ))
    );

    cluster.broken_from = Version::MAX;
    rename(&mut cluster, &name);
    cluster.settle(3);
    assert_eq!(
        copies(&cluster, 3),
        before,
        "the old copies never restarted"
    );
    assert_eq!(changing(&cluster), None);
    assert_eq!(cluster.moves(), ServiceMoves::default());
    let current = permanent::row(&cluster.tx, service).ok().unwrap();
    assert_eq!(
        shown_ready(&cluster),
        [(current.generation, ReplicaState::Ready); 3],
        "the copies count as copies with the current settings"
    );
}

#[test]
fn a_second_change_overtakes_one_that_is_stuck() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let first = copies(&cluster, 3)[0].0;
    cluster.broken_from = first + 1;
    rename(&mut cluster, "broken");
    cluster.settle(3);
    cluster.broken_from = Version::MAX;
    let fixed = rename(&mut cluster, "fixed");
    cluster.settle(3);
    assert_eq!(generations(&cluster, 3), [fixed; 3]);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

#[test]
fn a_service_with_one_copy_stops_it_first() {
    let mut cluster = Cluster::new(&HOSTS, 1);
    let new = rename(&mut cluster, "renamed");
    let service = cluster.service();
    assert!(cluster.serving(service).is_empty());
    cluster.settle(0);
    assert_eq!(generations(&cluster, 1), [new]);
    assert_eq!(cluster.serving(service).len(), 1);
}

#[test]
fn a_service_can_shrink_and_grow_during_a_change() {
    let mut cluster = Cluster::new(&HOSTS, 5);
    let service = cluster.service();
    let old = copies(&cluster, 5)[0].0;
    cluster.broken_from = old + 1;
    rename(&mut cluster, "broken");
    cluster.settle(5);
    scale(&mut cluster, 3);
    // The stored span still counts the two slots that have to stop.
    for slot in 0..5 {
        let view = cluster.view(service, slot);
        assert_eq!(view.retiring_replica, Some(4), "slot {slot}");
    }
    cluster.settle(3);
    assert_eq!(generations(&cluster, 3), [old; 3]);
    cluster.broken_from = Version::MAX;
    let fixed = rename(&mut cluster, "fixed");
    scale(&mut cluster, 4);
    cluster.settle(3);
    assert_eq!(generations(&cluster, 4), [fixed; 4]);
    assert_eq!(cluster.serving(service).len(), 4);
}

#[test]
fn a_stop_ends_a_change_and_the_next_start_uses_only_the_new_settings() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    let new = rename(&mut cluster, "renamed");
    cluster.control();
    let stopped = |value: bool| json!({"workload": {"config": {"stopped": value}}});
    edit(&mut cluster, stopped(true));
    assert!(cluster.serving(service).is_empty());
    cluster.settle(0);
    edit(&mut cluster, stopped(false));
    cluster.settle(0);
    assert_eq!(cluster.serving(service).len(), 3);
    assert!(generations(&cluster, 3).iter().all(|copy| *copy >= new));
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

fn kept(cluster: &Cluster) -> usize {
    container::rollout::rollout(&cluster.tx, cluster.service())
        .unwrap()
        .kept
        .len()
}

/// Edits the only container of the service.
fn edit_container(cluster: &mut Cluster, field: &str, value: serde_json::Value) {
    let object = cluster.service();
    let spec = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let mut containers =
        serde_json::to_value(&spec).unwrap()["workload"]["config"]["containers"].take();
    containers[0][field] = value;
    edit(
        cluster,
        json!({"workload": {"config": {"containers": containers}}}),
    );
}

#[test]
fn copies_that_ended_for_good_are_replaced_without_an_extra_copy() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    edit_container(&mut cluster, "restartPolicy", json!("never"));
    cluster.settle(0);
    assert!(cluster.end(0, 0) && cluster.end(1, 0));
    cluster.settle(0);
    let new = rename(&mut cluster, "renamed");
    assert_eq!(kept(&cluster), 0, "nothing runs, so nothing is kept");
    assert_eq!(cluster.next_move(cluster.service()), None);
    cluster.settle(0);
    assert_eq!(generations(&cluster, 2), [new; 2]);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

#[test]
fn other_ports_stop_every_copy_first() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let object = cluster.service();
    edit_container(
        &mut cluster,
        "ports",
        json!([{"name": "other", "port": 9090}]),
    );
    assert_eq!(kept(&cluster), 0, "no copy stays on the old port");
    cluster.settle(0);
    assert_eq!(cluster.serving(object).len(), 3);
}

/// The hosts are full, so the new copies take the places of the old ones.
#[test]
fn without_room_for_an_extra_copy_one_copy_at_a_time_is_missing() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    for host in HOSTS {
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    let new = rename(&mut cluster, "renamed");
    assert_eq!(cluster.next_move(service), None, "the images are not known");
    cluster.control();
    assert_eq!(
        cluster.next_move(service),
        Some(ServiceMove::Replace { replica: 0 })
    );
    cluster.settle(2);
    assert_eq!(generations(&cluster, 3), [new; 3]);
    assert_eq!(cluster.serving(service).len(), 3);

    cluster.broken_from = new + 1;
    let broken = rename(&mut cluster, "broken");
    cluster.settle(2);
    assert_eq!(
        generations(&cluster, 3),
        [broken, new, new],
        "the first new copy never works, so the others stay"
    );
}

/// Control has admitted no host again after its restart. That is no reason
/// to give up a copy that serves.
#[test]
fn a_host_that_control_has_not_admitted_again_is_not_a_full_one() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    rename(&mut cluster, "renamed");
    cluster.control();
    let next = |time| {
        let View::ServiceMove(next) = read_as(
            &cluster.tx,
            Actor::Node(CONTROL),
            QueryKind::ServiceMove {
                object: service,
                time,
            },
        )
        .unwrap() else {
            panic!("no move view")
        };
        next
    };
    assert_eq!(next(SAMPLE), Some(ServiceMove::StartNew { home: 0 }));
    let restarted = PlacementTime {
        boot: id(124),
        ..SAMPLE
    };
    assert_eq!(next(restarted), None);
}

/// Without a health check a copy looks ready as soon as it runs.
#[test]
fn a_new_copy_that_ends_soon_after_its_start_replaces_nothing() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let before = copies(&cluster, 2);
    rename(&mut cluster, "renamed");
    let mut ended = 0;
    for _ in 0..40 {
        cluster.tick(1);
        cluster.control();
        cluster.hosts();
        cluster.control();
        ended += usize::from(cluster.end(31, 1));
        assert_eq!(copies(&cluster, 2), before, "both old copies stay");
    }
    assert!(ended > 0, "the extra copy ran at least once");
}

#[test]
fn a_service_with_every_slot_in_use_changes_one_copy_at_a_time() {
    let replicas = crate::container::MAX_SERVICE_REPLICAS;
    let mut cluster = Cluster::new(&HOSTS, replicas);
    for host in HOSTS {
        cluster.resize(host, 250 * u64::from(replicas));
    }
    cluster.settle(0);
    let old = copies(&cluster, 1)[0].0;
    cluster.broken_from = old + 1;
    let new = rename(&mut cluster, "renamed");
    cluster.settle(replicas - 1);
    let now = generations(&cluster, replicas);
    assert_eq!(now.iter().filter(|copy| **copy == new).count(), 1);
}

/// Something else takes the room between the decision and the placement.
#[test]
fn an_extra_copy_that_lost_its_room_does_not_hold_up_the_change() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    let new = rename(&mut cluster, "renamed");
    cluster.control();
    let next = cluster.next_move(service).expect("a first step");
    assert_eq!(next, ServiceMove::StartNew { home: 0 });
    cluster.step(RemotePlacement::Move {
        object: service,
        next,
    });
    for host in HOSTS {
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    cluster.settle(2);
    assert_eq!(generations(&cluster, 3), [new; 3]);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

/// Edits the name the way an entry from before the steps was applied.
fn rename_before_steps(cluster: &mut Cluster, name: &str) {
    let object = cluster.service();
    let version = permanent::row(&cluster.tx, object).ok().unwrap().version;
    let mut edit = command(
        cluster.owner,
        90_001,
        Some(version),
        patch_spec(object, json!({ "name": name })),
    );
    edit.at = maintenance::clock(&cluster.tx).unwrap().at;
    let outcome = apply_under(&mut cluster.tx, Command::V2(edit), CommandRules::HostDrain).unwrap();
    assert!(
        matches!(outcome, Outcome::V1(Applied::Resource(_))),
        "{outcome:?}"
    );
}

/// The rule comes from the log entry, so every voter replays it the same way.
#[test]
fn an_edit_from_before_the_steps_still_stops_every_copy_first() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    rename_before_steps(&mut cluster, "renamed");
    assert_eq!(kept(&cluster), 0);
    assert!(cluster.serving(service).is_empty());
    cluster.settle(0);
    assert_eq!(cluster.serving(service).len(), 3);
}

/// Such an entry also dropped what an extra copy had reported.
#[test]
fn an_edit_from_before_the_steps_forgets_the_report_of_an_extra_copy() {
    let reported = |old: bool| {
        let mut cluster = Cluster::new(&HOSTS, 2);
        cluster.drain(HOST, true);
        let mut extra = None;
        for _ in 0..20 {
            cluster.control();
            cluster.hosts();
            let value = permanent::row(&cluster.tx, cluster.service()).ok().unwrap();
            if let Some(slot) = cluster.moves().standins.into_keys().next() {
                if value.observed.iter().any(|report| report.replica == slot) {
                    extra = Some(slot);
                    break;
                }
            }
        }
        let extra = extra.expect("a reported extra copy");
        if old {
            rename_before_steps(&mut cluster, "renamed");
        } else {
            rename(&mut cluster, "renamed");
        }
        permanent::row(&cluster.tx, cluster.service())
            .ok()
            .unwrap()
            .observed
            .iter()
            .any(|report| report.replica == extra)
    };
    assert!(!reported(true));
    assert!(reported(false));
}

/// The steps are only for services without failover protection.
#[test]
fn another_protection_ends_a_change_that_is_under_way() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let object = cluster.service();
    rename(&mut cluster, "renamed");
    assert_eq!(kept(&cluster), 3);
    let applied = cluster.command(
        Actor::Node(CONTROL),
        None,
        Mutation::SetPermanentProtection {
            object,
            protection: PermanentProtection::FailoverProtected,
        },
    );
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    assert_eq!(kept(&cluster), 0, "no copy stays on the earlier settings");
}

/// Who may reach a port changes nothing that runs, also during a change.
#[test]
fn opening_a_port_to_clients_replaces_no_copy() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let port = |clients| json!([{"name": "web", "port": 8080, "clients": clients}]);
    edit_container(&mut cluster, "ports", port(false));
    cluster.settle(0);
    let before = copies(&cluster, 3);
    edit_container(&mut cluster, "ports", port(true));
    assert_eq!((copies(&cluster, 3), kept(&cluster)), (before, 0));

    // Together with another change the copies still go one by one.
    let service = cluster.service();
    let spec = permanent::row(&cluster.tx, service).ok().unwrap().spec;
    let mut containers =
        serde_json::to_value(&spec).unwrap()["workload"]["config"]["containers"].take();
    containers[0]["ports"] = port(false);
    let patch = json!({"name": "renamed", "workload": {"config": {"containers": containers}}});
    let new = edit(&mut cluster, patch);
    assert_eq!(kept(&cluster), 3);
    cluster.settle(3);
    assert_eq!(generations(&cluster, 3), [new; 3]);
}

/// Going back is a change like any other: the copies that work stay.
#[test]
fn going_back_from_a_release_that_never_works_restarts_no_copy() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    let before = copies(&cluster, 3);
    let good = before[0].0;
    cluster.broken_from = good + 1;
    rename(&mut cluster, "broken");
    cluster.settle(3);
    assert_eq!(copies(&cluster, 3), before);
    cluster.broken_from = Version::MAX;
    let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
    let back = Mutation::RollBackService {
        object: service,
        generation: good,
        manager: PermanentManager::Direct,
    };
    let applied = cluster.command(cluster.owner, Some(version), back);
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    cluster.settle(3);
    assert_eq!(copies(&cluster, 3), before, "no copy restarted");
    assert_eq!(shown_ready(&cluster), [(good + 2, ReplicaState::Ready); 3]);
    assert_eq!(changing(&cluster), None);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}
