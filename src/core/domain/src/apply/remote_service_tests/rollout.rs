//! Changing the settings of a service with several copies, driven the way
//! the daemon drives it. `settle` checks after every step how many serve.

use super::moves::{Cluster, Launch};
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
fn a_rolling_extra_copy_takes_the_last_executor_place() {
    let mut cluster = Cluster::pending(&[HOST], 7);
    cluster.resize(HOST, 1_000);
    cluster.settle(0);
    let service = cluster.service();
    assert_eq!(cluster.reserved(HOST), 7);
    rename(&mut cluster, "replacement");
    for _ in 0..20 {
        pass(
            &mut cluster,
            7,
            "the replacement takes the spare executor place",
        );
        if cluster.reserved(HOST) == 8 {
            break;
        }
    }
    assert_eq!(cluster.reserved(HOST), 8);

    let mut next = permanent::row(&cluster.tx, service).ok().unwrap().spec;
    next.name = "another-service".into();
    let PermanentConfig::Service(spec) = &mut next.workload else {
        unreachable!();
    };
    spec.replicas = 1;
    let another = Object {
        id: id(77_171),
        ..service
    };
    assert!(matches!(
        container::placement::release_room(&cluster.tx, another, None, &next, &[]).ok(),
        Some(container::placement::ReleaseRoom::ExecutorCapacity),
    ));

    cluster.settle(7);
    assert_eq!(cluster.reserved(HOST), 7);
    assert!(matches!(
        container::placement::release_room(&cluster.tx, another, None, &next, &[]).ok(),
        Some(container::placement::ReleaseRoom::Available),
    ));
}

#[test]
fn a_completed_change_keeps_copies_on_distinct_available_hosts() {
    for replicas in [2, 3] {
        exercises_spread_after_changes(replicas);
    }
}

fn assert_spread(cluster: &Cluster, service: Object, replicas: u16) {
    let serving = cluster.serving(service);
    assert_eq!(serving.len(), usize::from(replicas));
    let hosts = serving
        .iter()
        .map(|(_, host)| host)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        hosts.len(),
        usize::from(replicas),
        "copies per host: {serving:?}"
    );
}

fn exercises_spread_after_changes(replicas: u16) {
    let hosts = &HOSTS[..usize::from(replicas)];
    let mut cluster = Cluster::new(hosts, replicas);
    let service = cluster.service();
    assert_spread(&cluster, service, replicas);
    let first = rename(&mut cluster, "changed-name");
    cluster.settle(replicas);
    assert!(converged(&cluster, first, replicas));
    assert_spread(&cluster, service, replicas);

    rename(&mut cluster, "later-name");
    cluster.settle(replicas);
    let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
    let back = cluster.command(
        cluster.owner,
        Some(version),
        Mutation::RollBackService {
            object: service,
            generation: first,
            manager: PermanentManager::Direct,
        },
    );
    assert!(matches!(back, Applied::Resource(_)), "{back:?}");
    let restored = permanent::row(&cluster.tx, service)
        .ok()
        .unwrap()
        .generation;
    cluster.settle(replicas);
    assert!(converged(&cluster, restored, replicas));
    assert_spread(&cluster, service, replicas);

    if replicas == 2 {
        let mut cluster = Cluster::new(&HOSTS, replicas);
        let service = cluster.service();
        let leaving = cluster.serving(service)[0].1;
        cluster.drain(leaving, true);
        cluster.settle(replicas);
        assert_eq!(cluster.reserved(leaving), 0);
        assert_spread(&cluster, service, replicas);
    }
}

fn two_services_wait_for_attestation(return_after: Option<u8>) {
    let mut cluster = Cluster::pending(&HOSTS, 3);
    let web = cluster.service();
    let api = Object {
        id: id(87_001),
        ..web
    };
    let mut spec = permanent::row(&cluster.tx, web).ok().unwrap().spec;
    spec.name = "api".into();
    let PermanentConfig::Service(service) = &mut spec.workload else {
        panic!("expected a service");
    };
    service.replicas = 2;
    let applied = cluster.command(
        cluster.owner,
        None,
        Mutation::CreatePermanent {
            object: api,
            manager: PermanentManager::Direct,
            spec: Box::new(spec),
        },
    );
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    cluster.step(RemotePlacement::ResolveImages {
        failure: None,
        object: api,
        generation: 1,
        images: Some(images()),
    });
    for host in [SECOND, THIRD] {
        cluster.silent_hosts.insert(host);
        cluster
            .tx
            .put(
                RecordKey::MeshPlacementAdmission(host.node_id),
                Record::Pruned,
            )
            .unwrap();
    }
    cluster.control();
    for service in [web, api] {
        assert_eq!(cluster.view(service, 0).reservation.unwrap().node, HOST);
        assert!(cluster.view(service, 1).reservation.is_none());
        assert_eq!(
            steps(&cluster.tx, cluster.owner, service)[1],
            RemotePlacementStep::Blocked {
                reason: PlacementBlockReason::MeshAdmissionMissing
            },
        );
    }
    let before = maintenance::clock(&cluster.tx).unwrap().at;
    for round in 1..=4 {
        cluster.tick(4);
        if return_after.is_none() {
            // These workers keep reporting inventory but never attest for
            // placement. Fresh contact must not reset a home's deadline.
            for host in [SECOND, THIRD] {
                let mut node = fixture_node(&cluster.tx, host);
                node.cluster.updated_at = maintenance::clock(&cluster.tx).unwrap().at;
                put_node(&mut cluster.tx, node);
            }
        }
        if return_after == Some(round) {
            cluster.silent_hosts.clear();
        }
        cluster.hosts();
        cluster.control();
        if return_after.is_none() && round < 4 {
            assert!(
                cluster.view(web, 1).reservation.is_none(),
                "clock {}",
                before + 4 * u64::from(round)
            );
        }
    }
    cluster.settle(0);
    if return_after.is_some() {
        assert_spread(&cluster, web, 3);
        assert_spread(&cluster, api, 2);
    } else {
        for (service, replicas) in [(web, 3), (api, 2)] {
            assert!((0..replicas).all(|slot| {
                cluster
                    .view(service, slot)
                    .reservation
                    .is_some_and(|held| held.node == HOST)
            }));
        }
    }
}

#[test]
fn first_placements_wait_briefly_for_other_workers_to_attest() {
    two_services_wait_for_attestation(Some(2));
    two_services_wait_for_attestation(None);

    let mut cluster = Cluster::pending(&HOSTS, 3);
    for host in [SECOND, THIRD] {
        cluster.resize(host, 0);
        cluster
            .tx
            .put(
                RecordKey::MeshPlacementAdmission(host.node_id),
                Record::Pruned,
            )
            .unwrap();
    }
    cluster.control();
    assert_eq!(
        cluster.reserved(HOST),
        3,
        "an attestation cannot make room on the other hosts"
    );
}

fn wait_for_network_before_adoption(clean_up: bool) {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let service = cluster.service();
    cluster.resize(HOST, 64);
    cluster.resize(SECOND, 32);
    cluster.pending_cleanup_hosts.insert(SECOND);
    let changed = rename(&mut cluster, "updated-settings");
    let waiting = RemotePlacementStep::Blocked {
        reason: PlacementBlockReason::ProjectNetworkCleanupPending,
    };
    for _ in 0..90 {
        if steps(&cluster.tx, cluster.owner, service).contains(&waiting) {
            break;
        }
        pass(
            &mut cluster,
            2,
            "reach the home with pending network cleanup",
        );
    }
    assert!(steps(&cluster.tx, cluster.owner, service).contains(&waiting));
    assert!(!matches!(
        cluster.next_move(service),
        Some(ServiceMove::AdoptExtra { .. })
    ));
    if clean_up {
        cluster.pending_cleanup_hosts.clear();
        cluster.hosts();
        cluster.settle(2);
        assert!(converged(&cluster, changed, 2));
        assert_spread(&cluster, service, 2);
    } else {
        for _ in 0..4 {
            pass(&mut cluster, 2, "waiting for network cleanup");
        }
        assert!(
            cluster
                .moves()
                .standins
                .values()
                .any(|copy| copy.reason == MoveReason::Drain && !copy.retiring)
        );
        assert_eq!(cluster.reserved(SECOND), 0);
        assert!(
            cluster
                .serving(service)
                .iter()
                .all(|&(_, host)| host == HOST)
        );
    }
}

#[test]
fn adoption_waits_for_a_better_hosts_network_cleanup_until_the_deadline() {
    wait_for_network_before_adoption(true);
    wait_for_network_before_adoption(false);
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
fn a_broken_change_keeps_proven_settings_when_each_old_copy_exits() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    let original = cluster.view(service, 0).resource.generation;
    let broken = rename(&mut cluster, "broken");
    cluster.launches.insert(broken, Launch::Hang);
    cluster.settle(3);
    for replica in 0..3 {
        assert!(cluster.end(replica, 1));
        assert!(cluster.view(service, replica).restart_blocked);
        recover_proven_homes(&mut cluster, original, 3);
    }
}

#[test]
fn a_broken_change_keeps_proven_settings_when_each_old_host_is_removed() {
    let fourth = NodeActor {
        node_id: Uuid::from_u128(5),
        incarnation: 1,
    };
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD, fourth], 3);
    let service = cluster.service();
    let original = cluster.view(service, 0).resource.generation;
    let broken = rename(&mut cluster, "broken");
    cluster.launches.insert(broken, Launch::Hang);
    cluster.settle(3);
    for replica in 0..3 {
        let host = cluster.view(service, replica).permit.unwrap().node;
        cluster.remove(host);
        recover_proven_homes(&mut cluster, original, 3);
    }
}

fn recover_proven_homes(cluster: &mut Cluster, generation: Version, replicas: u16) {
    let service = cluster.service();
    for _ in 0..48 {
        cluster.control();
        for replica in 0..replicas {
            assert_eq!(
                cluster.view(service, replica).resource.generation,
                generation
            );
        }
        cluster.hosts();
        if cluster.serving(service).len() == usize::from(replicas) {
            return;
        }
        cluster.tick(4);
    }
    panic!(
        "the old copies did not recover: {:?}",
        cluster.serving(service)
    );
}

#[test]
fn a_failed_proven_extra_does_not_block_a_later_correction() {
    let fourth = NodeActor {
        node_id: Uuid::from_u128(5),
        incarnation: 1,
    };
    let hosts = [HOST, SECOND, THIRD, fourth];
    for tight in [false, true] {
        let mut cluster = Cluster::new(&hosts, 3);
        let service = cluster.service();
        if tight {
            for host in hosts {
                cluster.resize(host, 32);
            }
        }
        let second = rename(&mut cluster, "second");
        let extra = (0..15)
            .find_map(|_| {
                pass(&mut cluster, 3, "the second settings reach an extra");
                cluster
                    .serving(service)
                    .into_iter()
                    .find(|(slot, _)| *slot >= 3)
                    .map(|(slot, _)| slot)
            })
            .expect("an extra starts");
        for _ in 0..15 {
            if cluster.view(service, 0).resource.generation == second {
                break;
            }
            pass(
                &mut cluster,
                3,
                "the proven extra takes over for the first home",
            );
        }
        assert_eq!(cluster.view(service, extra).resource.generation, second);
        assert_eq!(cluster.view(service, 0).resource.generation, second);
        assert!(
            !container::rollout::rollout(&cluster.tx, service)
                .unwrap()
                .unproven
        );
        cluster.launches.insert(second, Launch::Crash);
        let fixed = rename(&mut cluster, "fixed");
        for _ in 0..140 {
            if converged(&cluster, fixed, 3) {
                break;
            }
            pass(
                &mut cluster,
                2,
                "the correction follows repeated failures in earlier settings",
            );
        }
        assert!(
            converged(&cluster, fixed, 3),
            "tight={tight}: {:?}",
            cluster.moves()
        );
    }
}

#[test]
fn repeatedly_failing_proven_homes_can_try_a_correction_in_their_room() {
    for all in [false, true] {
        let mut cluster = Cluster::new(&HOSTS, 3);
        let service = cluster.service();
        for host in HOSTS {
            cluster.resize(host, 32);
        }
        let earlier = cluster.view(service, 0).resource.generation;
        if all {
            cluster.launches.insert(earlier, Launch::Crash);
        }
        assert!(cluster.end(0, 1));
        let fixed = rename(&mut cluster, "fixed");
        for _ in 0..180 {
            if !all && cluster.view(service, 0).resource.generation == earlier {
                cluster.end(0, 1);
            }
            pass(
                &mut cluster,
                if all { 0 } else { 2 },
                "replace only a persistently failing home",
            );
            let recovered = cluster.serving(service).len() == 3
                && cluster.view(service, 0).resource.generation == fixed;
            if recovered && (!all || converged(&cluster, fixed, 3)) {
                break;
            }
        }
        let expected = if all {
            [fixed; 3]
        } else {
            [fixed, earlier, earlier]
        };
        let actual = [0, 1, 2].map(|slot| cluster.view(service, slot).resource.generation);
        assert_eq!(actual, expected, "all={all}");
        assert_eq!(cluster.serving(service).len(), 3);
    }
}

#[test]
fn a_failed_in_place_correction_restores_its_proven_settings() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    let before = copies(&cluster, 3);
    let earlier = before[0].0;
    let broken = rename(&mut cluster, "cannot-start");
    cluster.launches.insert(broken, Launch::Hang);
    for _ in 0..50 {
        cluster.end(0, 1);
        pass(
            &mut cluster,
            2,
            "repeat a confirmed failure until the home tries the edit",
        );
        if cluster.view(service, 0).resource.generation == broken {
            break;
        }
    }
    assert_eq!(cluster.view(service, 0).resource.generation, broken);
    for _ in 0..100 {
        pass(&mut cluster, 2, "restore the failed home's settings");
        if cluster.serving(service).len() == 3 {
            break;
        }
    }
    assert_eq!(generations(&cluster, 3), [earlier; 3]);
    assert_eq!(cluster.serving(service).len(), 3);
    assert_eq!(&copies(&cluster, 3)[1..], &before[1..]);
}

#[test]
fn a_home_waiting_beside_an_older_cover_reports_the_need_for_room() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let (_, home_host) = cluster.serving(service)[0];
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    let second = rename(&mut cluster, "second");
    let (extra, _) = serving_extra(&mut cluster);
    for _ in 0..15 {
        if cluster.view(service, 0).resource.generation == second {
            break;
        }
        pass(&mut cluster, 2, "the proven cover takes over");
    }
    assert_eq!(cluster.view(service, 0).resource.generation, second);
    cluster.resize(home_host, 0);
    let fixed = rename(&mut cluster, "fixed");
    cluster.settle(2);
    assert_eq!(cluster.view(service, 0).resource.generation, fixed);
    assert!(cluster.view(service, 0).reservation.is_none());
    assert_eq!(cluster.view(service, extra).resource.generation, second);
    assert_eq!(changing(&cluster).unwrap().0, "waiting_for_room");
    cluster.resize(home_host, 32);
    cluster.settle(2);
    assert!(converged(&cluster, fixed, 2));
}

#[test]
fn a_proven_extra_keeps_its_permit_as_a_home_without_room() {
    let fourth = NodeActor {
        node_id: Uuid::from_u128(5),
        incarnation: 1,
    };
    let hosts = [HOST, SECOND, THIRD, fourth];
    for remove in [false, true] {
        let mut cluster = Cluster::new(&hosts, 3);
        let service = cluster.service();
        let earlier = cluster.view(service, 0).resource.generation;
        for host in hosts {
            cluster.resize(host, 32);
        }
        let new = rename(&mut cluster, "new-settings");
        let (extra, home_host) = (0..40)
            .find_map(|_| {
                pass(
                    &mut cluster,
                    3,
                    "the new extra and two homes prove their settings",
                );
                let rollout = container::rollout::rollout(&cluster.tx, service).unwrap();
                if rollout.unproven {
                    return None;
                }
                let ready = cluster.serving(service);
                let new_copies = ready
                    .iter()
                    .filter(|(slot, _)| cluster.view(service, *slot).resource.generation == new)
                    .count();
                if new_copies != 3 {
                    return None;
                }
                let old_host = ready
                    .iter()
                    .find(|(slot, _)| {
                        *slot < 3 && cluster.view(service, *slot).resource.generation == earlier
                    })?
                    .1;
                let (extra, _) = cluster
                    .moves()
                    .standins
                    .into_iter()
                    .find(|(_, copy)| copy.reason == MoveReason::Change)?;
                Some((extra, old_host))
            })
            .expect("three new copies serve while the last old one is still up");
        let permit = cluster.view(service, extra).permit.unwrap();
        assert_ne!(permit.node, home_host);
        if remove {
            cluster.remove(home_host);
        } else {
            cluster.drain(home_host, true);
        }
        for _ in 0..100 {
            if converged(&cluster, new, 3) && cluster.reserved(home_host) == 0 {
                break;
            }
            pass(
                &mut cluster,
                3,
                "keep all three copies while the missing home is covered",
            );
        }
        assert!(
            converged(&cluster, new, 3),
            "remove={remove}: {:?}",
            cluster.moves()
        );
        assert_eq!(cluster.reserved(home_host), 0);
        assert_eq!(cluster.moves().standins[&extra].reason, MoveReason::Drain);
        assert_eq!(cluster.view(service, extra).permit, Some(permit));
        assert_eq!(changing(&cluster), None);
    }
}

#[test]
fn a_moved_extra_proves_itself_before_its_source_stops() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let earlier = rename(&mut cluster, "healthy-extra");
    let (source, host) = serving_extra(&mut cluster);
    cluster.broken_from = earlier + 1;
    rename(&mut cluster, "broken");
    cluster.settle(2);
    cluster.drain(host, true);

    let target = (0..20)
        .find_map(|_| {
            pass(&mut cluster, 2, "start a replacement on a different host");
            cluster
                .moves()
                .standins
                .into_iter()
                .find(|(slot, copy)| {
                    copy.replaces == Some(source)
                        && cluster
                            .serving(service)
                            .iter()
                            .any(|(running, _)| running == slot)
                })
                .map(|(slot, _)| slot)
        })
        .expect("the replacement starts");

    assert_eq!(cluster.view(service, target).resource.generation, earlier);
    assert_eq!(
        cluster.next_move(service),
        Some(ServiceMove::Settle { slot: target })
    );
    assert!(cluster.serving(service).contains(&(source, host)));
    cluster.settle(2);
    assert_eq!(cluster.reserved(host), 0);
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

fn check_service_health(cluster: &mut Cluster, replicas: u16) {
    let spec = permanent::row(&cluster.tx, cluster.service())
        .ok()
        .unwrap()
        .spec;
    let mut containers =
        serde_json::to_value(&spec).unwrap()["workload"]["config"]["containers"].take();
    containers[0]["ports"] = json!([{"name": "http", "port": 8080}]);
    containers[0]["healthCheck"] = json!({
        "port": "http",
        "intervalSeconds": 1,
        "timeoutSeconds": 1,
        "successThreshold": 1,
        "failureThreshold": 1,
    });
    edit(
        cluster,
        json!({"workload": {"config": {"containers": containers}}}),
    );
    let service = cluster.service();
    for _ in 0..50 {
        if cluster.serving(service).len() == usize::from(replicas)
            && !container::rollout::rollout(&cluster.tx, service)
                .unwrap()
                .unproven
        {
            return;
        }
        pass(cluster, 0, "the health-checked settings prove themselves");
    }
    panic!("the health-checked settings were not proved");
}

fn finish_change(cluster: &mut Cluster, version: Version, replicas: u16) {
    for _ in 0..340 {
        if converged(cluster, version, replicas) {
            return;
        }
        cluster.tick(4);
        cluster.control();
        cluster.hosts();
    }
    panic!(
        "settings {version} did not reach all {replicas} homes: {:?}, {:?}",
        cluster.serving(cluster.service()),
        cluster.moves(),
    );
}

#[test]
fn long_failure_cycles_allow_a_correction_at_capacity() {
    for (download, running) in [(0, 12), (0, 24), (0, 32), (0, 60), (40, 0)] {
        for replicas in [2, 3] {
            let hosts = &HOSTS[..usize::from(replicas)];
            let mut cluster = Cluster::new(hosts, replicas);
            let old = cluster.view(cluster.service(), 0).resource.generation;
            for &host in hosts {
                cluster.resize(host, 32);
            }
            cluster
                .launches
                .insert(old, Launch::CrashAfter { download, running });
            for _ in 0..200 {
                pass(&mut cluster, 0, "the proven settings keep failing");
            }
            let fixed = rename(&mut cluster, "correction");
            finish_change(&mut cluster, fixed, replicas);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum TrialHostLoss {
    None,
    Silent,
    Removed,
    RemoveAnother,
    RemoveBeforeEdit,
    RemoveAfterSilence,
    ReturnAfterSilence,
}

fn correction_after_trial_host_loss(replicas: u16, loss: TrialHostLoss, download: u64) {
    let hosts = &HOSTS[..usize::from(replicas)];
    let mut cluster = Cluster::new(hosts, replicas);
    let service = cluster.service();
    let old = cluster.view(service, 0).resource.generation;
    for &host in hosts {
        cluster.resize(host, 32);
    }
    cluster.launches.insert(old, Launch::Crash);
    for _ in 0..40 {
        pass(&mut cluster, 0, "the proven settings keep crashing");
    }
    if matches!(loss, TrialHostLoss::RemoveBeforeEdit) {
        cluster.remove(hosts[0]);
    }
    let fixed = rename(&mut cluster, "correction");
    cluster.launches.insert(fixed, Launch::Slow(download));
    let label = format!("{replicas} replicas, {loss:?}, {download}s download");
    let mut trial = None;
    for _ in 0..96 {
        cluster.tick(4);
        cluster.control();
        let state = container::rollout::rollout(&cluster.tx, service).unwrap();
        trial = state.home_trial.and_then(|trial| {
            cluster
                .view(service, trial.replica)
                .permit
                .filter(|permit| permit.generation == fixed)
                .map(|permit| (trial.replica, permit))
        });
        if trial.is_some() {
            break;
        }
        cluster.hosts();
    }
    let (trial_slot, permit) = trial.unwrap_or_else(|| panic!("{label}: no offered trial"));
    let lost = permit.node;
    let silent = matches!(
        loss,
        TrialHostLoss::Silent
            | TrialHostLoss::RemoveAfterSilence
            | TrialHostLoss::ReturnAfterSilence
    );
    if silent {
        cluster.silent_hosts.insert(lost);
    }
    match loss {
        TrialHostLoss::Removed => cluster.remove(lost),
        TrialHostLoss::RemoveAnother => {
            cluster.remove(*hosts.iter().find(|host| **host != lost).unwrap());
        }
        _ => {}
    }
    let ready = |cluster: &Cluster| {
        cluster
            .serving(service)
            .into_iter()
            .filter(|&(slot, _)| cluster.view(service, slot).resource.generation == fixed)
            .count()
    };
    let intact = matches!(
        loss,
        TrialHostLoss::None | TrialHostLoss::ReturnAfterSilence
    );
    let expected = usize::from(replicas) - usize::from(!intact);
    for elapsed in 0..500 {
        pass(&mut cluster, 0, &label);
        if silent && elapsed == 130 {
            let view = cluster.view(service, trial_slot);
            assert_eq!(view.permit, Some(permit), "{label}: silent permit changed");
            assert_eq!(view.reservation.unwrap().node, lost, "{label}");
            assert_eq!(ready(&cluster), usize::from(replicas) - 1, "{label}");
            match loss {
                TrialHostLoss::RemoveAfterSilence => cluster.remove(lost),
                TrialHostLoss::ReturnAfterSilence => {
                    cluster.silent_hosts.remove(&lost);
                }
                _ => {}
            }
        }
        if (!silent || elapsed > 130) && ready(&cluster) == expected {
            break;
        }
    }
    let state = container::rollout::rollout(&cluster.tx, service).unwrap();
    assert_eq!(
        ready(&cluster),
        expected,
        "{label}: trial {:?}, failed {}",
        state.home_trial,
        state.in_place_failed
    );
}

#[test]
fn a_correction_reaches_the_other_homes_after_losing_the_trial_host() {
    for (replicas, loss, download) in [
        (3, TrialHostLoss::Silent, 20),
        (3, TrialHostLoss::Removed, 20),
        (3, TrialHostLoss::RemoveAnother, 20),
        (3, TrialHostLoss::RemoveBeforeEdit, 20),
        (3, TrialHostLoss::None, 20),
        (2, TrialHostLoss::Removed, 20),
        (2, TrialHostLoss::Silent, 0),
        (3, TrialHostLoss::RemoveAfterSilence, 20),
        (3, TrialHostLoss::ReturnAfterSilence, 20),
    ] {
        correction_after_trial_host_loss(replicas, loss, download);
    }
}

fn broken_trial_in_a_full_cluster() -> (Cluster, Version, ReportPermit) {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    let good = rename(&mut cluster, "version-to-keep");
    cluster.settle(3);
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    cluster.failing_slots.insert(0, good);
    for _ in 0..40 {
        pass(&mut cluster, 2, "one proven home keeps crashing");
    }
    let broken = rename(&mut cluster, "does-not-start");
    cluster.launches.insert(broken, Launch::Hang);
    for _ in 0..96 {
        cluster.tick(4);
        cluster.control();
        let state = container::rollout::rollout(&cluster.tx, service).unwrap();
        if state.home_trial.is_some_and(|trial| trial.replica == 0) {
            if let Some(permit) = cluster
                .view(service, 0)
                .permit
                .filter(|p| p.generation == broken)
            {
                cluster.hosts();
                return (cluster, good, permit);
            }
        }
        cluster.hosts();
    }
    panic!("the failing home did not try the new settings");
}

#[test]
fn a_good_edit_or_undo_recovers_a_broken_change_after_trial_host_removal() {
    for undo in [false, true] {
        let (mut cluster, good, trial) = broken_trial_in_a_full_cluster();
        let service = cluster.service();
        cluster.remove(trial.node);
        for _ in 0..40 {
            pass(&mut cluster, 2, "the failed trial lost its host");
        }
        assert_eq!(cluster.serving(service).len(), 2);

        // Restore only the lost slot's capacity. The broken home uses it,
        // so the edit or undo has to recover at exact capacity.
        let survivor = HOSTS.into_iter().find(|&host| host != trial.node).unwrap();
        cluster.resize(survivor, 64);
        for _ in 0..40 {
            if cluster.view(service, 0).permit.is_some() {
                break;
            }
            pass(&mut cluster, 2, "the failed home reclaims one slot");
        }
        assert_eq!(
            cluster.view(service, 0).permit.unwrap().generation,
            trial.generation
        );
        assert_eq!(
            HOSTS
                .into_iter()
                .map(|host| cluster.reserved(host))
                .sum::<usize>(),
            3
        );
        assert_eq!(cluster.serving(service).len(), 2);

        let expected = if undo {
            let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
            let applied = cluster.command(
                cluster.owner,
                Some(version),
                Mutation::RollBackService {
                    object: service,
                    generation: good,
                    manager: PermanentManager::Direct,
                },
            );
            assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
            "version-to-keep"
        } else {
            rename(&mut cluster, "corrected-settings");
            "corrected-settings"
        };
        for _ in 0..160 {
            if cluster.serving(service).len() == 3 {
                break;
            }
            pass(&mut cluster, 2, "recover the third home at exact capacity");
        }
        assert_eq!(cluster.serving(service).len(), 3, "undo={undo}");
        assert_eq!(cluster.view(service, 0).resource.spec.name, expected);
    }
}

#[test]
fn restoring_a_trial_home_waits_for_its_network_cleanup() {
    let (mut cluster, _, trial) = broken_trial_in_a_full_cluster();
    let service = cluster.service();
    cluster.pending_cleanup_hosts.insert(trial.node);
    let waiting = (0..100).any(|_| {
        pass(&mut cluster, 2, "the failed trial returns its room");
        let state = container::rollout::rollout(&cluster.tx, service).unwrap();
        state
            .home_trial
            .is_some_and(|trial| trial.phase == HomeTrialPhase::Restoring)
            && cluster.view(service, 0).reservation.is_none()
    });
    assert!(waiting, "the earlier settings never began restoring");
    for _ in 0..20 {
        pass(
            &mut cluster,
            2,
            "the trial host is still cleaning up its project network",
        );
        let state = container::rollout::rollout(&cluster.tx, service).unwrap();
        assert!(state.in_place_failed);
        assert!(
            state
                .home_trial
                .is_some_and(|trial| trial.phase == HomeTrialPhase::Restoring)
        );
        assert!(cluster.view(service, 0).reservation.is_none());
    }
    cluster.pending_cleanup_hosts.clear();
    for _ in 0..20 {
        pass(
            &mut cluster,
            2,
            "the trial host cleaned up its project network",
        );
        if cluster.view(service, 0).permit.is_some() {
            break;
        }
    }
    assert_eq!(cluster.view(service, 0).permit.unwrap().node, trial.node);
}

#[test]
fn continuously_failing_probes_allow_a_correction_at_capacity() {
    for replicas in [2, 3] {
        let hosts = &HOSTS[..usize::from(replicas)];
        let mut cluster = Cluster::new(hosts, replicas);
        check_service_health(&mut cluster, replicas);
        for &host in hosts {
            cluster.resize(host, 32 * cluster.reserved(host) as u64);
        }
        let old = cluster.view(cluster.service(), 0).resource.generation;
        cluster.launches.insert(old, Launch::Unhealthy);
        for _ in 0..18 {
            pass(&mut cluster, 0, "the probes keep failing");
        }
        let fixed = rename(&mut cluster, "correction");
        finish_change(&mut cluster, fixed, replicas);
    }
}

#[test]
fn continuously_failing_probes_release_a_proven_change_extra() {
    let fourth = NodeActor {
        node_id: Uuid::from_u128(5),
        incarnation: 1,
    };
    for undo in [false, true] {
        let mut cluster = Cluster::new(&[HOST, SECOND, THIRD, fourth], 3);
        check_service_health(&mut cluster, 3);
        let service = cluster.service();
        let earlier = permanent::row(&cluster.tx, service).ok().unwrap().spec.name;
        let before = copies(&cluster, 3);
        let changed = rename(&mut cluster, "later-failing");
        for _ in 0..20 {
            if !container::rollout::rollout(&cluster.tx, service)
                .unwrap()
                .unproven
            {
                break;
            }
            pass(&mut cluster, 3, "the change extra proves its settings");
        }
        assert!(
            !container::rollout::rollout(&cluster.tx, service)
                .unwrap()
                .unproven
        );
        assert_eq!(copies(&cluster, 3), before);
        cluster.launches.insert(changed, Launch::Unhealthy);
        cluster.tick(4);
        cluster.hosts();
        for _ in 0..18 {
            pass(
                &mut cluster,
                0,
                "the change extra and its settings keep failing",
            );
        }
        if undo {
            rename(&mut cluster, &earlier);
            for _ in 0..40 {
                pass(
                    &mut cluster,
                    3,
                    "the earlier copies return without restarting",
                );
                if changing(&cluster).is_none() && cluster.moves().standins.is_empty() {
                    break;
                }
            }
            assert_eq!(changing(&cluster), None);
            assert_eq!(copies(&cluster, 3), before);
            assert!(cluster.moves().standins.is_empty());
        } else {
            let fixed = rename(&mut cluster, "correction");
            finish_change(&mut cluster, fixed, 3);
        }
    }
}

#[test]
fn alternating_probe_results_do_not_establish_a_sustained_failure() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    check_service_health(&mut cluster, 3);
    for host in HOSTS {
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    let before = copies(&cluster, 3);
    cluster.launches.insert(before[0].0, Launch::Flap);
    rename(&mut cluster, "another-edit");
    for _ in 0..30 {
        pass(
            &mut cluster,
            0,
            "short failures alternate with passing probes",
        );
        assert_eq!(copies(&cluster, 3), before);
    }
    cluster.launches.remove(&before[0].0);
    cluster.settle(3);
    assert_eq!(copies(&cluster, 3), before);
}

#[test]
fn brief_failure_and_missing_reports_leave_the_earlier_settings_recoverable() {
    enum Outage {
        Exits { copies: u16, count: u16 },
        Silence { hosts: usize, passes: u16 },
    }

    let fourth = NodeActor {
        node_id: Uuid::from_u128(5),
        incarnation: 1,
    };
    for spare in [false, true] {
        let all_hosts = [HOST, SECOND, THIRD, fourth];
        let hosts = &all_hosts[..3 + usize::from(spare)];
        for (case, outage) in [
            Outage::Exits {
                copies: 1,
                count: 3,
            },
            Outage::Exits {
                copies: 1,
                count: 6,
            },
            Outage::Exits {
                copies: 3,
                count: 3,
            },
            Outage::Exits {
                copies: 3,
                count: 8,
            },
            Outage::Silence {
                hosts: 1,
                passes: 10,
            },
            Outage::Silence {
                hosts: 1,
                passes: 60,
            },
            Outage::Silence {
                hosts: 2,
                passes: 30,
            },
        ]
        .into_iter()
        .enumerate()
        {
            for age in [2, 20, 70] {
                let mut cluster = Cluster::new(hosts, 3);
                let service = cluster.service();
                for &host in hosts {
                    cluster.resize(host, if spare { 96 } else { 32 });
                }
                let old = cluster.view(service, 0).resource.generation;
                let next = rename(&mut cluster, "unhealthy-edit");
                cluster.launches.insert(next, Launch::Hang);
                for _ in 0..age {
                    pass(&mut cluster, 3, "the running copies stay during the edit");
                }
                match outage {
                    Outage::Exits { copies, count } => {
                        let mut remaining = vec![count; usize::from(copies)];
                        for _ in 0..90 {
                            for (slot, left) in (0..copies).zip(&mut remaining) {
                                if *left > 0
                                    && cluster.view(service, slot).resource.generation == old
                                    && cluster.end(slot, 1)
                                {
                                    *left -= 1;
                                }
                            }
                            pass(&mut cluster, 0, "earlier copies exit and restart");
                        }
                    }
                    Outage::Silence { hosts, passes } => {
                        cluster.silent_hosts = cluster
                            .serving(service)
                            .into_iter()
                            .map(|(_, host)| host)
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .take(hosts)
                            .collect();
                        for _ in 0..passes {
                            pass(&mut cluster, 0, "some hosts have stopped reporting");
                        }
                        cluster.silent_hosts.clear();
                    }
                }
                for _ in 0..250 {
                    pass(&mut cluster, 0, "the earlier copies recover");
                    if cluster.serving(service).len() == 3 && generations(&cluster, 3) == [old; 3] {
                        break;
                    }
                }
                assert_eq!(
                    cluster.serving(service).len(),
                    3,
                    "spare={spare}, case={case}, age={age}"
                );
                assert_eq!(generations(&cluster, 3), [old; 3]);
            }
        }
    }
}

#[test]
fn a_failing_drain_cover_can_give_its_room_to_the_correction() {
    for replicas in [2, 3] {
        let fourth = NodeActor {
            node_id: Uuid::from_u128(5),
            incarnation: 1,
        };
        let hosts = &[HOST, SECOND, THIRD, fourth][..usize::from(replicas) + 1];
        let mut cluster = Cluster::new(hosts, replicas);
        let service = cluster.service();
        for &host in hosts {
            cluster.resize(host, 32);
        }
        let draining = cluster.serving(service)[0].1;
        cluster.drain(draining, true);
        cluster.settle(replicas);
        assert_eq!(cluster.reserved(draining), 0);
        let (&cover, &cover_settings) = cluster.moves().standins.first_key_value().unwrap();
        cluster
            .failing_slots
            .insert(cover, cover_settings.generation);
        for _ in 0..80 {
            pass(
                &mut cluster,
                usize::from(replicas - 1),
                "only the drain cover keeps failing",
            );
        }
        let fixed = rename(&mut cluster, "correction");
        for _ in 0..340 {
            if waits_for_rollout_room(&cluster, replicas) {
                break;
            }
            pass(
                &mut cluster,
                usize::from(replicas - 1),
                "the failing cover frees its room",
            );
        }
        assert!(
            waits_for_rollout_room(&cluster, replicas),
            "{:?}",
            changing(&cluster)
        );
        assert_eq!(
            cluster
                .view(service, cover_settings.home)
                .resource
                .generation,
            fixed
        );
        assert!(cluster.moves().standins.is_empty());
        let host = hosts
            .iter()
            .copied()
            .find(|host| *host != draining)
            .unwrap();
        cluster.resize(host, 64);
        finish_change(&mut cluster, fixed, replicas);
    }
}

#[test]
fn restarting_or_scaling_settings_can_require_new_proof() {
    for arrange in [
        "restart",
        "edit then start",
        "edit and start",
        "edit then scale",
        "edit and scale",
    ] {
        let scaling = arrange.ends_with("scale");
        let mut cluster = Cluster::new(&HOSTS[..2], if scaling { 1 } else { 2 });
        for host in [HOST, SECOND] {
            cluster.resize(host, 32);
        }
        let start = json!({"workload": {"config": {"stopped": false}}});
        let expand = json!({"workload": {"config": {"replicas": 2}}});
        if !scaling {
            edit(
                &mut cluster,
                json!({"workload": {"config": {"stopped": true}}}),
            );
            cluster.settle(0);
        }
        let generation = match arrange {
            "restart" => edit(&mut cluster, start),
            "edit then start" => {
                rename(&mut cluster, "failing-settings");
                edit(&mut cluster, start)
            }
            "edit and start" => edit(
                &mut cluster,
                json!({
                    "name": "failing-settings", "workload": {"config": {"stopped": false}},
                }),
            ),
            "edit then scale" => {
                rename(&mut cluster, "failing-settings");
                edit(&mut cluster, expand)
            }
            _ => edit(
                &mut cluster,
                json!({
                    "name": "failing-settings", "workload": {"config": {"replicas": 2}},
                }),
            ),
        };
        assert!(
            container::rollout::rollout(&cluster.tx, cluster.service())
                .unwrap()
                .unproven,
            "{arrange}"
        );
        cluster.launches.insert(
            generation,
            Launch::CrashAfter {
                download: 0,
                running: 8,
            },
        );
        for _ in 0..20 {
            pass(&mut cluster, 0, arrange);
        }
        let fixed = rename(&mut cluster, "correction");
        finish_change(&mut cluster, fixed, 2);
    }
}

#[test]
fn a_service_created_stopped_requires_proof_when_started() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let object = Object {
        id: id(405),
        ..cluster.service()
    };
    let mut spec = permanent::row(&cluster.tx, cluster.service())
        .ok()
        .unwrap()
        .spec;
    spec.name = "starts-later".into();
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!();
    };
    service.stopped = true;
    let created = cluster.command(
        cluster.owner,
        None,
        Mutation::CreatePermanent {
            object,
            manager: PermanentManager::Direct,
            spec: Box::new(spec),
        },
    );
    let Applied::Resource(Resource::Permanent(created)) = created else {
        panic!("the stopped service was not created");
    };
    assert!(
        container::rollout::rollout(&cluster.tx, object)
            .unwrap()
            .unproven
    );
    let started = cluster.command(
        cluster.owner,
        Some(created.version),
        Mutation::EditPermanent {
            object,
            manager: PermanentManager::Direct,
            patch: json!({"workload": {"config": {"stopped": false}}}),
        },
    );
    assert!(matches!(started, Applied::Resource(_)), "{started:?}");
    assert!(
        container::rollout::rollout(&cluster.tx, object)
            .unwrap()
            .unproven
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

#[test]
fn without_room_for_an_extra_copy_the_change_waits() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    for host in HOSTS {
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    let before = copies(&cluster, 3);
    let new = rename(&mut cluster, "renamed");
    for _ in 0..12 {
        pass(&mut cluster, 3, "the full cluster keeps its proven copies");
    }
    assert_eq!(copies(&cluster, 3), before);
    assert_eq!(changing(&cluster).unwrap().0, "waiting_for_room");
    let budget = 32 * (cluster.reserved(HOST) as u64 + 1);
    cluster.resize(HOST, budget);
    cluster.settle(3);
    assert_eq!(generations(&cluster, 3), [new; 3]);
    assert_eq!(cluster.serving(cluster.service()).len(), 3);

    cluster.broken_from = new + 1;
    rename(&mut cluster, "broken");
    cluster.settle(3);
    assert_eq!(generations(&cluster, 3), [new; 3]);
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
fn a_service_with_every_slot_in_use_waits_for_a_free_slot() {
    let replicas = crate::container::MAX_SERVICE_REPLICAS;
    let mut cluster = Cluster::new(&MAX_REPLICA_HOSTS, replicas);
    for host in MAX_REPLICA_HOSTS {
        cluster.resize(host, 250 * u64::from(replicas));
    }
    cluster.settle(0);
    let old = copies(&cluster, 1)[0].0;
    cluster.broken_from = old + 1;
    rename(&mut cluster, "renamed");
    cluster.settle(replicas);
    assert_eq!(
        generations(&cluster, replicas),
        vec![old; usize::from(replicas)]
    );
    assert_eq!(changing(&cluster).unwrap().0, "waiting_for_room");
    scale(&mut cluster, replicas - 1);
    cluster.settle(replicas - 1);
    assert_eq!(cluster.moves().standins.len(), 1);
    assert_eq!(
        generations(&cluster, replicas - 1),
        vec![old; usize::from(replicas - 1)]
    );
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
    let old = generations(&cluster, 3);
    cluster.settle(3);
    assert_eq!(generations(&cluster, 3), old);
    assert_eq!(changing(&cluster).unwrap().0, "waiting_for_room");
    assert_eq!(cluster.moves(), ServiceMoves::default());
    let budget = 32 * (cluster.reserved(HOST) as u64 + 1);
    cluster.resize(HOST, budget);
    cluster.settle(3);
    assert_eq!(generations(&cluster, 3), [new; 3]);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

/// Edits the name the way an entry from before the steps was applied.
fn rename_before_steps(cluster: &mut Cluster, name: &str) {
    rename_under(cluster, name, CommandRules::FenceRemovedEphemerals);
}

fn rename_under(cluster: &mut Cluster, name: &str, rules: CommandRules) {
    let object = cluster.service();
    let version = permanent::row(&cluster.tx, object).ok().unwrap().version;
    let mut edit = command(
        cluster.owner,
        90_001,
        Some(version),
        patch_spec(object, json!({ "name": name })),
    );
    edit.at = maintenance::clock(&cluster.tx).unwrap().at;
    let outcome = apply_under(&mut cluster.tx, Command::V2(edit), rules).unwrap();
    assert!(
        matches!(outcome, Outcome::V1(Applied::Resource(_))),
        "{outcome:?}"
    );
}

#[test]
fn service_edits_keep_their_rollout_rule_when_pause_settings_are_available() {
    for (rules, keeps_old) in [
        (CommandRules::PausedSettings, false),
        (CommandRules::ServiceSteps, true),
        (CommandRules::CURRENT, true),
    ] {
        let mut cluster = Cluster::new(&HOSTS, 2);
        let service = cluster.service();
        let before = copies(&cluster, 2);
        rename_under(&mut cluster, "renamed", rules);
        if keeps_old {
            assert_eq!(copies(&cluster, 2), before);
        } else {
            assert_eq!(kept(&cluster), 0);
            assert!(cluster.serving(service).is_empty());
        }
    }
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
    edit_container(
        &mut cluster,
        "ports",
        json!([{"name": "web", "port": 8080}]),
    );
    cluster.settle(0);
    let project = service.collection.project().unwrap();
    assert_eq!(
        cluster.command(
            cluster.owner,
            None,
            Mutation::ShowApp {
                project,
                service_id: service.id,
                tile: AppTile {
                    name: "Web".into(),
                    icon: AppIcon::Camera,
                    description: "Fixture service".into(),
                    opens: AppTarget::Port { port: "web".into() },
                },
            }
        ),
        Applied::Empty
    );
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
    let history = apps::get(&OwnerView::reader(&cluster.tx), project, service.id)
        .unwrap()
        .unwrap()
        .history;
    assert_eq!(
        history.worked,
        good + 2,
        "kept copies work as soon as the rollback commits"
    );
    cluster.settle(3);
    assert_eq!(copies(&cluster, 3), before, "no copy restarted");
    assert_eq!(shown_ready(&cluster), [(good + 2, ReplicaState::Ready); 3]);
    assert_eq!(changing(&cluster), None);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

/// One pass of control and the hosts, and at least `least` copies serve after
/// each half of it.
fn pass(cluster: &mut Cluster, least: usize, when: &str) {
    let service = cluster.service();
    cluster.tick(4);
    for half in [Cluster::control as fn(&mut Cluster), Cluster::hosts] {
        half(cluster);
        permanent::check_invariants(&cluster.tx).unwrap();
        let serving = cluster.serving(service);
        assert!(
            serving.len() >= least,
            "{when}: {serving:?}; {:?}",
            cluster.moves()
        );
        let slots: std::collections::BTreeSet<_> = serving.iter().map(|(slot, _)| slot).collect();
        assert_eq!(slots.len(), serving.len(), "{when}: {serving:?}");
    }
}

/// The new copies of the second change never work. The extra copy of the
/// first one keeps serving as long as a slot does not.
#[test]
fn a_change_at_any_moment_of_another_costs_no_copy() {
    for replicas in [2, 3] {
        for passes in 0..24 {
            for works in [true, false] {
                let when = format!("{replicas} copies, edit after {passes} passes, {works}");
                let mut cluster = Cluster::new(&HOSTS, replicas);
                rename(&mut cluster, "second");
                for _ in 0..passes {
                    pass(&mut cluster, replicas.into(), &when);
                }
                let third = rename(&mut cluster, "third");
                if !works {
                    cluster.broken_from = third;
                }
                for _ in 0..40 {
                    pass(&mut cluster, replicas.into(), &when);
                }
                cluster.broken_from = Version::MAX;
                let last = if works {
                    third
                } else {
                    rename(&mut cluster, "fourth")
                };
                cluster.settle(replicas);
                let all = vec![last; replicas.into()];
                assert_eq!(generations(&cluster, replicas), all, "{when}");
                assert_eq!(cluster.moves(), ServiceMoves::default(), "{when}");
                let rollout = container::rollout::rollout(&cluster.tx, cluster.service());
                assert_eq!(rollout.unwrap(), ServiceRollout::default(), "{when}");
            }
        }
    }
}

/// A change that never becomes healthy holds no host back, whichever one
/// drains and whenever it does. The change goes on once it is corrected.
#[test]
fn a_host_empties_while_a_change_is_stuck() {
    for drained in HOSTS {
        for passes in 0..8 {
            let when = format!("{drained:?} after {passes} passes");
            let mut cluster = Cluster::new(&HOSTS, 2);
            let old = generations(&cluster, 1)[0];
            cluster.broken_from = old + 1;
            rename(&mut cluster, "broken");
            for _ in 0..passes {
                pass(&mut cluster, 2, &when);
            }
            cluster.drain(drained, true);
            cluster.settle(2);
            assert_eq!(cluster.reserved(drained), 0, "{when}");
            assert_eq!(generations(&cluster, 2), [old; 2], "{when}");
            cluster.broken_from = Version::MAX;
            let fixed = rename(&mut cluster, "fixed");
            cluster.settle(2);
            assert_eq!(generations(&cluster, 2), [fixed; 2], "{when}");
            assert_eq!(cluster.reserved(drained), 0, "{when}");
            assert_eq!(cluster.moves(), ServiceMoves::default(), "{when}");
        }
    }
}

/// There is room for one extra copy. The one that never works makes place for
/// the copy that has to leave its host, and is tried again afterwards.
#[test]
fn with_room_for_one_extra_copy_the_drain_goes_before_a_stuck_change() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let serving = cluster.serving(service);
    let old = generations(&cluster, 1)[0];
    for (_, host) in &serving {
        cluster.resize(*host, 32);
    }
    let free = HOSTS
        .into_iter()
        .find(|host| serving.iter().all(|(_, used)| used != host))
        .unwrap();
    cluster.resize(free, 32);
    cluster.broken_from = old + 1;
    let broken = rename(&mut cluster, "broken");
    cluster.settle(2);
    assert_eq!(cluster.reserved(free), 1, "the new copy has the room");
    let from = serving[0].1;
    cluster.drain(from, true);
    cluster.settle(2);
    assert_eq!(cluster.reserved(from), 0);
    let covers = |reason| {
        let standins = cluster.moves().standins;
        standins
            .values()
            .filter(|copy| copy.reason == reason)
            .count()
    };
    assert_eq!(covers(MoveReason::Drain), 1, "it took the room");
    assert_eq!(covers(MoveReason::Change), 0);
    // The host comes back, and with it the room.
    cluster.drain(from, false);
    cluster.settle(2);
    assert_eq!(generations(&cluster, 2), [old; 2]);
    let standins: Vec<_> = cluster.moves().standins.into_values().collect();
    assert!(
        matches!(standins[..], [StandIn { generation, reason: MoveReason::Change, .. }] if generation == broken),
        "{standins:?}"
    );
}

#[test]
fn a_needed_drain_copy_keeps_its_room_until_the_rollout_can_start() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let serving = cluster.serving(service);
    for host in HOSTS {
        cluster.resize(host, 32);
    }

    let (home, draining) = serving[0];
    cluster.drain(draining, true);
    cluster.settle(2);
    assert_eq!(cluster.reserved(draining), 0);
    assert!(cluster.view(service, home).reservation.is_none());
    assert!(matches!(
        cluster.moves().standins.into_values().collect::<Vec<_>>().as_slice(),
        [StandIn { home: covered, reason: MoveReason::Drain, .. }] if *covered == home
    ));

    let before = cluster.serving(service);
    let new = rename(&mut cluster, "new-settings");
    cluster.settle(2);
    assert_eq!(cluster.serving(service), before);
    assert_eq!(cluster.reserved(draining), 0);
    assert_eq!(changing(&cluster).unwrap().0, "waiting_for_room");

    let spare = before[0].1;
    cluster.resize(spare, 64);
    cluster.settle(2);
    assert_eq!(generations(&cluster, 2), [new; 2]);
    assert_eq!(cluster.serving(service).len(), 2);
    assert_eq!(cluster.reserved(draining), 0);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

#[test]
fn rolling_back_with_needed_covers_finishes_without_extra_room() {
    let (mut cluster, spare) = both_homes_draining();
    let service = cluster.service();
    let before = cluster.serving(service);
    let permits: Vec<_> = before
        .iter()
        .map(|(slot, _)| cluster.view(service, *slot).permit.unwrap())
        .collect();
    rename(&mut cluster, "pending");
    cluster.settle(2);
    let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
    let command = Mutation::RollBackService {
        object: service,
        generation: permits[0].generation,
        manager: PermanentManager::Direct,
    };
    let applied = cluster.command(cluster.owner, Some(version), command);
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    assert_eq!(changing(&cluster), None);
    cluster.settle(2);
    assert_eq!(cluster.serving(service), before);
    for ((slot, _), permit) in before.into_iter().zip(permits) {
        assert_eq!(cluster.view(service, slot).permit, Some(permit));
    }
    assert_eq!(cluster.reserved(spare), 2);
}

#[test]
fn reducing_or_deleting_a_service_frees_waiting_drain_covers() {
    for delete in [false, true] {
        let (mut cluster, spare) = both_homes_draining();
        let service = cluster.service();
        rename(&mut cluster, "pending");
        cluster.settle(2);
        assert_eq!(cluster.reserved(spare), 2);
        if delete {
            let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
            let applied = cluster.command(
                cluster.owner,
                Some(version),
                Mutation::DeletePermanent { object: service },
            );
            assert!(
                matches!(applied, Applied::Resource(_) | Applied::Empty),
                "{applied:?}"
            );
        } else {
            scale(&mut cluster, 1);
        }
        cluster.settle(u16::from(!delete));
        let expected = usize::from(!delete);
        assert_eq!(cluster.reserved(spare), expected);
        assert!(
            cluster
                .moves()
                .standins
                .values()
                .all(|copy| copy.home < expected as u16)
        );
    }
}

#[test]
fn a_good_change_at_any_pass_of_a_drain_finishes_in_tight_room() {
    for edit_first in [false, true] {
        for passes in 0..=12 {
            let when = format!("edit first: {edit_first}, {passes} passes before the second event");
            let mut cluster = Cluster::new(&HOSTS, 2);
            let service = cluster.service();
            let draining = cluster.serving(service)[0].1;
            for host in HOSTS {
                cluster.resize(host, 32);
            }
            let mut revision = 0;
            if edit_first {
                revision = rename(&mut cluster, "edited");
            } else {
                cluster.drain(draining, true);
            }
            for _ in 0..passes {
                pass(&mut cluster, 1, &when);
            }
            if edit_first {
                cluster.drain(draining, true);
            } else {
                revision = rename(&mut cluster, "edited");
            }
            for _ in 0..45 {
                pass(&mut cluster, 2, &when);
            }
            assert_eq!(cluster.reserved(draining), 0, "{when}");
            let spare = HOSTS.into_iter().find(|host| *host != draining).unwrap();
            cluster.resize(spare, 64);
            cluster.settle(2);
            let actual: Vec<_> = cluster
                .serving(service)
                .into_iter()
                .map(|(slot, _)| cluster.view(service, slot).resource.generation)
                .collect();
            assert_eq!(actual, [revision; 2], "{when}: {:?}", cluster.moves());
            assert_eq!(changing(&cluster), None, "{when}");
        }
    }
}

#[test]
fn a_broken_change_cannot_withdraw_the_last_healthy_covers() {
    let (mut cluster, spare) = both_homes_draining();
    let service = cluster.service();
    assert_eq!(cluster.moves().standins.len(), 2);
    assert_eq!(cluster.reserved(spare), 2);
    cluster.broken_from = rename(&mut cluster, "broken");
    for _ in 0..75 {
        pass(&mut cluster, 2, "both covers serve from the last host");
    }
    assert_eq!(cluster.serving(service).len(), 2);
}

fn both_homes_draining() -> (Cluster, NodeActor) {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let homes = cluster.serving(service);
    let spare = HOSTS
        .into_iter()
        .find(|host| homes.iter().all(|(_, home)| home != host))
        .unwrap();
    cluster.resize(spare, 64);
    for (_, host) in homes {
        cluster.resize(host, 32);
        cluster.drain(host, true);
    }
    cluster.settle(2);
    (cluster, spare)
}

#[test]
fn both_proven_drain_covers_stay_until_their_host_has_room() {
    let (mut cluster, spare) = both_homes_draining();
    let service = cluster.service();
    let new = rename(&mut cluster, "new-settings");
    let before = cluster.serving(service);
    cluster.settle(2);
    assert_eq!(cluster.serving(service), before);
    assert_eq!(changing(&cluster).unwrap().0, "waiting_for_room");
    cluster.resize(spare, 96);
    let replaced = (0..35).find_map(|_| {
        cluster.tick(4);
        let next = cluster.next_move(service);
        if let Some(ServiceMove::Retire { slot }) = next {
            if before.iter().any(|&(cover, _)| cover == slot) {
                cluster.control();
                assert_eq!(protected_copies(&cluster, None).len(), 2);
                return Some(slot);
            }
        }
        cluster.control();
        cluster.hosts();
        assert_eq!(protected_copies(&cluster, None).len(), 2);
        None
    });
    assert!(
        replaced.is_some(),
        "a proven replacement frees a redundant cover"
    );
    cluster.settle(2);
    assert_eq!(cluster.serving(service), [(0, spare), (1, spare)]);
    assert_eq!(generations(&cluster, 2), [new; 2]);
    assert_eq!(changing(&cluster), None);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

#[test]
fn draining_a_healthy_extra_copy_allows_its_starting_home_copy_to_finish() {
    for passes in 4..=12 {
        let when = format!("drain the extra copy after {passes} passes");
        let mut cluster = Cluster::new(&HOSTS, 2);
        let service = cluster.service();
        let homes = cluster.serving(service);
        let spare = HOSTS
            .into_iter()
            .find(|host| homes.iter().all(|(_, home)| home != host))
            .unwrap();
        for host in HOSTS {
            cluster.resize(host, 32);
        }
        let new = rename(&mut cluster, "new-settings");
        for _ in 0..passes {
            pass(&mut cluster, 2, &when);
        }
        cluster.drain(spare, true);
        for _ in 0..56 {
            pass(&mut cluster, 1, &when);
        }
        assert_eq!(cluster.reserved(spare), 0, "{when}");
        assert_eq!(generations(&cluster, 2), [new; 2], "{when}");
        assert_eq!(changing(&cluster), None, "{when}");
    }
}

#[test]
fn a_slow_start_keeps_the_room_it_needs_to_complete_a_change() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    let draining = cluster.serving(service)[0].1;
    let new = rename(&mut cluster, "slow-start");
    cluster.launch_delay = Some((new, 48));
    for _ in 0..4 {
        pass(&mut cluster, 2, "the new copy is preparing");
    }
    cluster.drain(draining, true);
    for _ in 0..72 {
        pass(&mut cluster, 1, "start takes 48 committed seconds");
    }
    assert_eq!(cluster.reserved(draining), 0);
    assert!(
        cluster
            .serving(service)
            .into_iter()
            .any(|(slot, _)| { cluster.view(service, slot).resource.generation == new })
    );
    let spare = HOSTS.into_iter().find(|host| *host != draining).unwrap();
    cluster.resize(spare, 64);
    cluster.settle(2);
    assert_eq!(generations(&cluster, 2), [new; 2]);
    assert_eq!(changing(&cluster), None);
}

fn serving_extra(cluster: &mut Cluster) -> (u16, NodeActor) {
    let service = cluster.service();
    (0..20)
        .find_map(|_| {
            pass(cluster, 2, "start a healthy extra copy");
            cluster
                .serving(service)
                .into_iter()
                .find(|(slot, _)| *slot >= 2)
        })
        .expect("an extra copy serves")
}

#[test]
fn a_change_extra_cannot_stand_in_for_an_unproven_neighbour() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let new = rename(&mut cluster, "new-settings");
    let (extra, _) = serving_extra(&mut cluster);
    assert_eq!(
        cluster.next_move(service),
        Some(ServiceMove::Settle { slot: extra })
    );
    cluster.control();
    for _ in 0..3 {
        cluster.tick(4);
    }
    assert_eq!(
        cluster.next_move(service),
        Some(ServiceMove::Settle { slot: extra })
    );
    cluster.control();
    let mut rollout = container::rollout::rollout(&cluster.tx, service).unwrap();
    rollout.settling.remove(&1);
    cluster
        .tx
        .put(
            RecordKey::ServiceRollout(service),
            Record::ServiceRollout(rollout),
        )
        .unwrap();
    assert_eq!(
        cluster.next_move(service),
        Some(ServiceMove::Settle { slot: 1 })
    );
    cluster.settle(2);
    assert_eq!(generations(&cluster, 2), [new; 2]);
}

#[test]
fn a_broken_home_gives_room_to_the_drain_that_covers_the_other_home() {
    for crash in [false, true] {
        let mut cluster = Cluster::new(&HOSTS, 2);
        let service = cluster.service();
        let draining = cluster.serving(service)[1].1;
        for host in HOSTS {
            cluster.resize(host, 32);
        }
        let good = rename(&mut cluster, "healthy-extra");
        serving_extra(&mut cluster);
        let broken = rename(&mut cluster, "broken-home");
        if crash {
            cluster.crashing = Some(broken);
        } else {
            cluster.broken_from = broken;
        }
        for _ in 0..18 {
            pass(&mut cluster, 2, "try the broken home");
        }
        assert_eq!(cluster.view(service, 0).resource.generation, broken);
        assert!(cluster.view(service, 0).reservation.is_some());
        cluster.drain(draining, true);
        for _ in 0..150 {
            if cluster.reserved(draining) == 0 {
                break;
            }
            pass(&mut cluster, 2, "drain beside a broken home");
        }
        assert_eq!(cluster.reserved(draining), 0, "crash: {crash}");
        assert!(
            cluster
                .serving(service)
                .iter()
                .any(|(slot, _)| { cluster.view(service, *slot).resource.generation == good })
        );
    }
}

#[test]
fn an_unhealthy_home_kept_by_rollback_gives_room_to_a_drain() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let draining = cluster.serving(service)[1].1;
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    let earlier = rename(&mut cluster, "healthy-extra");
    let (extra, extra_host) = serving_extra(&mut cluster);
    let broken = rename(&mut cluster, "broken-home");
    cluster.broken_from = broken;
    for _ in 0..18 {
        pass(&mut cluster, 2, "try the broken home");
    }
    assert_eq!(cluster.view(service, 0).resource.generation, broken);
    assert!(cluster.view(service, 0).permit.is_some());

    rename(&mut cluster, "overtaken");
    let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
    let rolled_back = cluster.command(
        cluster.owner,
        Some(version),
        Mutation::RollBackService {
            object: service,
            generation: broken,
            manager: PermanentManager::Direct,
        },
    );
    assert!(
        matches!(rolled_back, Applied::Resource(_)),
        "{rolled_back:?}"
    );
    let value = permanent::row(&cluster.tx, service).ok().unwrap();
    let state = container::rollout::rollout(&cluster.tx, service).unwrap();
    assert_eq!(state.kept.get(&0), Some(&broken));
    assert!(value.generation > broken);
    assert!(!container::rollout::outdated(&cluster.tx, service, &value, &state, 0).unwrap());
    assert!(cluster.serving(service).contains(&(extra, extra_host)));
    assert_eq!(cluster.view(service, extra).resource.generation, earlier);

    cluster.drain(draining, true);
    let mut yielded = false;
    for _ in 0..150 {
        if cluster.reserved(draining) == 0 {
            break;
        }
        cluster.tick(4);
        yielded |= matches!(
            cluster.next_move(service),
            Some(ServiceMove::MakeRoom { slot: 0, .. })
        );
        cluster.control();
        assert!(cluster.serving(service).len() >= 2);
        cluster.hosts();
        assert!(cluster.serving(service).len() >= 2);
    }
    assert!(
        yielded,
        "the unhealthy home did not yield to the drain cover"
    );
    assert_eq!(cluster.reserved(draining), 0);
}

#[test]
fn backoff_does_not_make_an_ample_cluster_take_room_from_a_healthy_cover() {
    let hosts = [
        HOST,
        SECOND,
        THIRD,
        NodeActor {
            node_id: Uuid::from_u128(5),
            incarnation: 1,
        },
    ];
    let mut cluster = Cluster::new(&hosts, 2);
    let service = cluster.service();
    rename(&mut cluster, "healthy-extra");
    let (extra, extra_host) = serving_extra(&mut cluster);
    let broken = rename(&mut cluster, "crashing");
    cluster.crashing = Some(broken);
    let crashed = (0..20)
        .find_map(|_| {
            pass(&mut cluster, 2, "wait for the broken home to enter backoff");
            let slot = cluster.view(service, 0);
            (slot.resource.generation == broken && slot.restart_blocked)
                .then(|| slot.reservation.unwrap().node)
        })
        .expect("a home enters backoff");
    assert_ne!(extra_host, crashed);
    cluster.remove(crashed);
    for _ in 0..32 {
        pass(
            &mut cluster,
            2,
            "a removed host leaves spare room elsewhere",
        );
        assert!(cluster.serving(service).contains(&(extra, extra_host)));
    }
}

#[test]
fn a_slow_change_keeps_proven_covers_until_the_new_copy_is_ready() {
    for delay in [80, 160, 200] {
        let (mut cluster, spare) = both_homes_draining();
        let service = cluster.service();
        let new = rename(&mut cluster, "slow-homes");
        cluster.launch_delay = Some((new, delay));
        cluster.resize(spare, 96);
        for _ in 0..190 {
            if cluster.serving(service) == [(0, spare), (1, spare)] && changing(&cluster).is_none()
            {
                break;
            }
            pass(
                &mut cluster,
                2,
                "both downloads finish before their hard deadline",
            );
        }
        assert_eq!(
            cluster.serving(service),
            [(0, spare), (1, spare)],
            "delay {delay}"
        );
        assert_eq!(generations(&cluster, 2), [new; 2]);
    }
}

#[test]
fn editing_while_the_extra_copy_is_briefly_up_keeps_the_old_permits() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let first = rename(&mut cluster, "briefly-up");
    let before = copies(&cluster, 2);
    let (extra, _) = serving_extra(&mut cluster);
    assert_eq!(copies(&cluster, 2), before);
    cluster.crashing = Some(first);
    cluster.broken_from = rename(&mut cluster, "also-broken");
    assert_eq!(
        cluster.next_move(cluster.service()),
        Some(ServiceMove::Settle { slot: extra })
    );
    cluster.tick(4);
    cluster.control();
    assert_eq!(
        copies(&cluster, 2),
        before,
        "the transient report proves nothing"
    );
    cluster.hosts();
    assert!(
        !cluster
            .serving(cluster.service())
            .iter()
            .any(|(slot, _)| *slot == extra)
    );
    cluster.settle(2);
    assert_eq!(copies(&cluster, 2), before);
}

#[test]
fn a_retiring_cover_returns_its_room_before_a_starting_slot_yields() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    let new = rename(&mut cluster, "new-settings");
    let (extra, draining) = (0..12)
        .find_map(|_| {
            pass(&mut cluster, 2, "start the new extra copy");
            cluster
                .serving(service)
                .into_iter()
                .find(|(slot, _)| *slot >= 2)
        })
        .expect("an extra copy");
    cluster.launch_delay = Some((new, 320));
    cluster.drain(draining, true);
    let due = (0..75)
        .find_map(|_| {
            cluster.tick(4);
            let next = cluster.next_move(service);
            if matches!(next, Some(ServiceMove::Rehome { slot, yield_replica: Some(_) }) if slot == extra) {
                return next;
            }
            cluster.control();
            cluster.hosts();
            None
        })
        .expect("the drain would borrow a starting slot's reservation");
    let mut moves = cluster.moves();
    let finished = extra - 1;
    // A previous Retire can be committed before its final Release.
    moves.standins.insert(
        finished,
        StandIn {
            home: 1,
            generation: new,
            reason: MoveReason::Drain,
            retiring: true,
            replaces: None,
            yielded: None,
        },
    );
    cluster
        .tx
        .put(
            RecordKey::ServiceMoves(service),
            Record::ServiceMoves(moves),
        )
        .unwrap();
    permanent::check_invariants(&cluster.tx).unwrap();
    assert_eq!(
        cluster.next_move(service),
        None,
        "wait for the retiring cover"
    );
    pass(&mut cluster, 2, "finish retiring the cover");
    assert!(!cluster.moves().standins.contains_key(&finished));
    assert_eq!(cluster.next_move(service), Some(due));
}

#[test]
fn a_draining_extra_can_borrow_room_after_the_last_old_home_stops() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    let new = rename(&mut cluster, "all-new-homes");
    let (extra, draining) = serving_extra(&mut cluster);
    for _ in 0..12 {
        if cluster.serving(service).iter().any(|(slot, _)| *slot == 0)
            && cluster.view(service, 0).resource.generation == new
        {
            break;
        }
        pass(&mut cluster, 2, "start home zero before delaying home one");
    }
    cluster.launch_delay = Some((new, 320));
    for _ in 0..16 {
        if cluster.view(service, 1).resource.generation == new
            && cluster.view(service, 1).reservation.is_some()
        {
            break;
        }
        pass(&mut cluster, 2, "replace the last old home");
    }
    assert_eq!(cluster.view(service, 1).resource.generation, new);
    assert!(cluster.view(service, 1).reservation.is_some());
    cluster.drain(draining, true);
    let due = (0..70).find_map(|_| {
        cluster.tick(4);
        let next = cluster.next_move(service);
        if matches!(next, Some(ServiceMove::Rehome { slot, yield_replica: Some(1) }) if slot == extra) {
            return next;
        }
        cluster.control();
        cluster.hosts();
        None
    });
    assert!(
        due.is_some(),
        "no old primary remains, but the drain still needs room"
    );
}

#[test]
fn a_retiring_cover_cannot_keep_a_home_from_claiming_free_room() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    scale(&mut cluster, 3);
    let generation = cluster.view(service, 2).resource.generation;
    let mut moves = cluster.moves();
    moves.standins.insert(
        31,
        StandIn {
            home: 2,
            generation,
            reason: MoveReason::Drain,
            replaces: None,
            yielded: Some(YieldedCopy {
                replica: 2,
                generation,
            }),
            retiring: true,
        },
    );
    cluster
        .tx
        .put(
            RecordKey::ServiceMoves(service),
            Record::ServiceMoves(moves),
        )
        .unwrap();
    assert!(matches!(
        placement(&cluster.tx, service, 2),
        View::ServicePlacement {
            decision: PlacementDecision::Place { .. },
            ..
        }
    ));
}

#[test]
fn rollout_moves_keep_the_rule_that_was_logged() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let object = cluster.service();
    rename(&mut cluster, "edited");
    cluster.control();
    let next = cluster.next_move(object).expect("a new copy is due");
    assert!(matches!(next, ServiceMove::StartNew { .. }));
    let command = Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation: Mutation::RemotePlacement {
            controller: CONTROL,
            time: SAMPLE,
            action: Box::new(RemotePlacement::Move { object, next }),
            secret_files: true,
            service_steps: false,
        },
    });
    // Older entries have no flag at all. A leader's command envelope has
    // never selected the rollout rule on its own.
    let json = serde_json::to_string(&command).unwrap();
    assert!(!json.contains("serviceSteps"));
    let replayed = apply_under(
        &mut cluster.tx,
        serde_json::from_str(&json).unwrap(),
        CommandRules::OwnersBuild,
    )
    .unwrap();
    assert_eq!(
        replayed,
        Outcome::V1(Applied::Rejected(ErrorCode::PermanentReportStale))
    );
    cluster.step(RemotePlacement::Move { object, next });
    assert_eq!(cluster.moves().standins.len(), 1);
}

#[test]
fn mixed_rollout_events_recover_with_tight_and_spare_room() {
    mixed_rollout_seeds(0..24);
}

#[test]
fn shuffled_rollout_events_recover() {
    for seed in (0..17).chain(18..24) {
        shuffled_rollout(seed);
    }
}

#[test]
fn a_briefly_running_home_does_not_retire_its_old_drain_cover() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    for host in HOSTS {
        cluster.resize(host, 32);
    }
    let (home, draining) = cluster.serving(service)[0];
    cluster.drain(draining, true);
    cluster.settle(2);
    let cover = *cluster.moves().standins.keys().next().unwrap();
    assert!(cluster.view(service, home).reservation.is_none());

    let changed = rename(&mut cluster, "crashes-on-start");
    cluster.launches.insert(changed, Launch::Crash);
    // The home already took the new settings while the old cover stayed.
    let mut rollout = container::rollout::rollout(&cluster.tx, service).unwrap();
    assert!(rollout.kept.remove(&home).is_some());
    cluster
        .tx
        .put(
            RecordKey::ServiceRollout(service),
            Record::ServiceRollout(rollout),
        )
        .unwrap();
    cluster.settle(2);
    assert!(cluster.moves().standins.contains_key(&cover));
    cluster.drain(draining, false);
    for _ in 0..15 {
        pass(&mut cluster, 2, "the older drain cover keeps serving");
        if cluster
            .serving(service)
            .iter()
            .any(|(slot, _)| *slot == home)
        {
            break;
        }
    }
    assert_eq!(
        cluster.next_move(service),
        Some(ServiceMove::Settle { slot: home })
    );
    cluster.control();
    assert_ne!(
        cluster.next_move(service),
        Some(ServiceMove::Retire { slot: cover })
    );
    cluster.hosts();
    assert!(cluster.moves().standins.contains_key(&cover));
    shuffled_rollout(17);
}

#[test]
fn an_overtaken_crash_loop_gives_room_back_before_a_healthy_drain_cover() {
    // When the second edit overtakes the old extra, its reservation takes
    // the room that could start the new home without retiring the cover.
    shuffled_rollout(46);
}

#[test]
fn a_crashing_copy_cannot_count_as_a_healthy_neighbour_during_a_trial() {
    // At exact capacity, an overtaken scale-up copy crash-loops while the
    // controller tries to give a healthy drain cover's room to its home.
    shuffled_rollout(68);
}

#[test]
fn stale_preparation_can_end_while_an_added_replica_waits_for_room() {
    // A hung home holds one of the reservations needed after a scale-up.
    // The correction can replace that home while its older cover serves.
    shuffled_rollout(78);
}

#[test]
fn a_covered_home_can_replace_its_hung_settings_after_the_host_returns() {
    // At exact capacity, the drain cover already serves and the home still
    // holds a reservation. The correction can reuse that room.
    shuffled_rollout(315);
}

#[test]
fn an_in_place_replacement_waits_for_the_other_copies_to_stay_healthy() {
    shuffled_rollout(352);
}

#[test]
fn superseded_drain_copies_release_room_for_corrected_settings() {
    for seed in [386, 774] {
        shuffled_rollout(seed);
    }
}

#[test]
fn an_extra_copy_only_covers_one_home_during_replacement() {
    for seed in [768, 1794, 2321, 3133, 4123] {
        shuffled_rollout(seed);
    }
}

#[test]
fn a_healthy_cover_stays_while_another_home_tries_the_current_settings() {
    for seed in [1730, 3358, 3860, 4492, 4719, 4982] {
        shuffled_rollout(seed);
    }
}

#[test]
fn a_removed_hosts_ready_report_does_not_replace_a_live_cover() {
    shuffled_rollout(2012);
}

#[test]
fn redundant_proven_covers_give_room_to_superseding_settings() {
    for seed in [
        65, 96, 146, 153, 184, 246, 274, 320, 321, 419, 445, 461, 496, 497, 510, 512, 558, 563,
        583, 687, 732, 782, 813, 1011, 1026, 1161, 1190, 1238, 1254, 1268, 1305, 1325, 1395, 1622,
    ] {
        shuffled_rollout(seed);
    }
}

#[test]
fn a_needed_running_extra_stays_while_it_proves_its_settings() {
    for seed in [1712, 1864, 2157, 2548, 3057, 3115, 3572, 4085, 4540, 4562] {
        shuffled_rollout(seed);
    }
}

#[test]
fn giving_back_a_drain_covers_room_cannot_use_the_change_extra_twice() {
    shuffled_rollout(9598);
}

#[test]
fn a_newly_serving_home_keeps_its_room_when_a_later_edit_arrives() {
    // The added replica starts while all three eligible machines are full.
    // The next edit arrives before that replica has served long enough to
    // prove its settings. It still counts toward the three serving homes.
    shuffled_rollout(4235);
}

#[test]
fn an_edit_keeps_the_old_permit_and_gives_an_unoffered_home_current_settings() {
    let mut cluster = Cluster::new(&HOSTS, 1);
    let service = cluster.service();
    let before = copies(&cluster, 1);
    scale(&mut cluster, 2);

    rename(&mut cluster, "first-edit");
    let current = rename(&mut cluster, "next-edit");

    assert_eq!(copies(&cluster, 1), before);
    let added = cluster.view(service, 1);
    assert!(added.permit.is_none());
    assert_eq!(added.resource.generation, current);
}

#[test]
fn a_home_trial_keeps_its_room_and_settings_through_restoration() {
    use crate::remote_service::{HomeTrial, HomeTrialPhase};

    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let earlier = generations(&cluster, 1)[0];
    rename(&mut cluster, "trial-settings");
    scale(&mut cluster, 4);
    let mut rollout = container::rollout::rollout(&cluster.tx, service).unwrap();
    assert!(rollout.settings.contains_key(&earlier));
    for phase in [HomeTrialPhase::Starting, HomeTrialPhase::Restoring] {
        rollout.home_trial = Some(HomeTrial {
            replica: 3,
            earlier,
            startup: None,
            phase,
        });
        if phase == HomeTrialPhase::Restoring {
            rollout.kept.insert(3, earlier);
        }
        cluster
            .tx
            .put(
                RecordKey::ServiceRollout(service),
                Record::ServiceRollout(rollout.clone()),
            )
            .unwrap();
        assert!(matches!(
            placement(&cluster.tx, service, 2),
            View::ServicePlacement {
                decision: PlacementDecision::Blocked {
                    reason: ErrorCode::PermanentBusy,
                    ..
                },
                ..
            }
        ));
        assert!(matches!(
            placement(&cluster.tx, service, 3),
            View::ServicePlacement {
                decision: PlacementDecision::Place { .. },
                ..
            }
        ));
    }
    shuffled_rollout(4224);
}

#[test]
#[ignore = "extended local rollout matrix"]
fn shuffled_rollout_events_recover_across_five_thousand_seeds() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let start = std::env::var("CANAVERAL_ROLLOUT_SEED_START")
        .map(|value| value.parse::<u32>().expect("a numeric rollout seed"))
        .unwrap_or_default();
    let count = std::env::var("CANAVERAL_ROLLOUT_SEED_COUNT")
        .map(|value| value.parse::<u32>().expect("a numeric seed count"))
        .unwrap_or(5_000);
    let workers = std::env::var("CANAVERAL_ROLLOUT_SEED_WORKERS")
        .map(|value| value.parse::<usize>().expect("a numeric worker count"))
        .unwrap_or(3);
    assert!(count > 0);
    assert!((1..=3).contains(&workers));
    let start = u64::from(start);
    let end = start + u64::from(count);
    eprintln!("Running rollout seeds {start}..{end}");
    let failed = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for worker in 0..workers {
            let failed = &failed;
            scope.spawn(move || {
                for seed in (start + worker as u64..end).step_by(workers) {
                    if std::panic::catch_unwind(|| shuffled_rollout_with_failures(seed, true))
                        .is_err()
                    {
                        eprintln!("rollout seed {seed} failed");
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    assert_eq!(
        failed.into_inner(),
        0,
        "failures across rollout seeds {start}..{end}"
    );
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Edit(Launch),
    Drain,
    Return,
    Lose,
    Scale,
    Stop,
    Start,
    FailCover,
}

#[derive(Clone, Copy, Debug)]
enum OldCopyFailure {
    Exit,
    RemoveHost,
}

/// Control preserves the serving count, and a bad edit keeps the proven
/// settings through a restart or host loss. Repeated failures allow a
/// correction. With room the rollout and drain finish. At exact capacity
/// the rollout reports the wait and makes progress once the host has room.
fn shuffled_rollout(seed: u64) {
    shuffled_rollout_with_failures(seed, false);
}

fn shuffled_rollout_with_failures(seed: u64, extended: bool) {
    const FOUR: NodeActor = NodeActor {
        node_id: Uuid::from_u128(5),
        incarnation: 1,
    };
    const FIVE: NodeActor = NodeActor {
        node_id: Uuid::from_u128(6),
        incarnation: 1,
    };
    let mut random = Rng(800_009 + seed);
    if extended && seed.is_multiple_of(47) {
        let mut trial = Rng(seed);
        let loss = [
            TrialHostLoss::Silent,
            TrialHostLoss::RemoveAfterSilence,
            TrialHostLoss::ReturnAfterSilence,
        ][trial.next(3) as usize];
        correction_after_trial_host_loss(2 + trial.next(2) as u16, loss, trial.next(41));
    }
    if extended && seed.is_multiple_of(53) {
        let mut placement = Rng(seed);
        exercises_spread_after_changes(2 + placement.next(2) as u16);
        two_services_wait_for_attestation(Some(1 + placement.next(3) as u8));
        wait_for_network_before_adoption(placement.next(2) == 0);
    }
    let tight = random.next(2) == 0;
    let mut events = vec![
        Event::Edit(Launch::Slow(4 * random.next(51))),
        Event::Edit(if random.next(2) == 0 {
            Launch::Hang
        } else {
            Launch::Crash
        }),
        Event::Drain,
        Event::Drain,
        Event::Return,
        Event::Lose,
        Event::Scale,
    ];
    for index in (1..events.len()).rev() {
        let other = random.next((index + 1) as u64) as usize;
        events.swap(index, other);
    }
    if extended && seed.is_multiple_of(5) {
        let stop = random.next(events.len() as u64) as usize;
        events.insert(stop, Event::Stop);
        let start = stop + 1 + random.next((events.len() - stop) as u64) as usize;
        events.insert(start, Event::Start);
    }
    if extended && seed % 5 == 1 {
        if let Some(after_drain) = events
            .iter()
            .rposition(|event| matches!(event, Event::Drain))
        {
            events.insert(after_drain + 1, Event::FailCover);
        }
    }
    let checked = extended && seed.is_multiple_of(3);
    let case = format!("seed {seed}, tight={tight}, checked={checked}, events={events:?}");
    let mut hosts = vec![HOST, SECOND, THIRD, FOUR, FIVE];
    let mut cluster = Cluster::new(&hosts, 2);
    if checked {
        check_service_health(&mut cluster, 2);
    }
    if tight {
        for &host in &hosts {
            cluster.resize(host, 32);
        }
    }
    let service = cluster.service();
    let mut desired = 2;
    let mut draining = None;
    let mut floor = 2_usize;
    for (event, action) in events.into_iter().enumerate() {
        match action {
            Event::Edit(launch) => {
                let version = rename(&mut cluster, &format!("edit-{event}"));
                cluster.launches.insert(version, launch);
            }
            Event::Drain => {
                if let Some(host) = draining.take() {
                    cluster.drain(host, false);
                }
                let host = pick_host(&cluster, &hosts, &mut random);
                cluster.drain(host, true);
                draining = Some(host);
            }
            Event::Return => {
                if let Some(host) = draining.take() {
                    cluster.drain(host, false);
                }
            }
            Event::Lose => {
                let lost = pick_host(&cluster, &hosts, &mut random);
                let survivors = serving_permits_except(&cluster, lost);
                let before = protected_copies(&cluster, None).len();
                let after = protected_copies(&cluster, Some(lost)).len();
                floor = floor.saturating_sub(before - after);
                cluster.remove(lost);
                let still_serving = serving_permits_except(&cluster, lost);
                assert!(
                    survivors
                        .iter()
                        .all(|permit| still_serving.contains(permit)),
                    "{case}, losing {lost:?} interrupted a surviving copy at position {event}"
                );
                hosts.retain(|host| *host != lost);
                if draining == Some(lost) {
                    draining = None;
                }
            }
            Event::Scale => {
                desired = 3;
                scale(&mut cluster, desired);
            }
            Event::Stop | Event::Start => {
                let stopped = matches!(action, Event::Stop);
                edit(
                    &mut cluster,
                    json!({"workload": {"config": {"stopped": stopped}}}),
                );
                if stopped {
                    floor = 0;
                }
            }
            Event::FailCover => {
                let failing = cluster.moves().standins.into_iter().find(|(_, copy)| {
                    copy.reason == MoveReason::Drain
                        && !copy.retiring
                        && cluster.view(service, copy.home).reservation.is_none()
                });
                if let Some((slot, copy)) = failing.filter(|(slot, _)| cluster.end(*slot, 1)) {
                    cluster.failing_slots.insert(slot, copy.generation);
                    floor = floor.min(protected_copies(&cluster, None).len());
                }
            }
        }
        let allowed = usize::from(desired);
        let when = format!("{case}, after {action:?} at position {event}");
        for _ in 0..1 + random.next(10) {
            floor = floor.min(allowed);
            sample_pass(&mut cluster, floor, &when);
            floor = floor.max(protected_copies(&cluster, None).len().min(allowed));
        }
    }

    // Test the correction at the available capacity before establishing the
    // working generation for the separate, final edit.
    let confirmed = rename(&mut cluster, "before-last-edit");
    let drained = |cluster: &Cluster, host: Option<NodeActor>| {
        host.is_none_or(|host| cluster.reserved(host) == 0)
    };
    let count = usize::from(desired);
    let exact = tight && hosts.len() - usize::from(draining.is_some()) == count;
    let least = floor.min(count);
    let recovering = format!("{case}, recovering");
    for pass in 0..160 {
        if drained(&cluster, draining)
            && (converged(&cluster, confirmed, desired)
                || (exact
                    && pass >= 24
                    && waits_for_rollout_room(&cluster, desired)
                    && cluster.next_move(service).is_none()))
        {
            break;
        }
        sample_pass(&mut cluster, least, &recovering);
    }
    let restored_room = exact && !converged(&cluster, confirmed, desired);
    if restored_room {
        assert!(
            waits_for_rollout_room(&cluster, desired),
            "{case}: expected a capacity wait"
        );
        assert!(
            drained(&cluster, draining),
            "{case}: host still has a reservation"
        );
        let host = hosts
            .iter()
            .copied()
            .find(|host| Some(*host) != draining)
            .unwrap();
        cluster.resize(host, 64);
        for _ in 0..160 {
            if converged(&cluster, confirmed, desired) {
                break;
            }
            sample_pass(&mut cluster, count, &recovering);
        }
    }
    assert!(
        converged(&cluster, confirmed, desired),
        "{case}: recovery: {:?}",
        cluster.moves()
    );
    assert!(
        drained(&cluster, draining),
        "{case}: host still has a reservation"
    );

    let persistently_failing = seed.is_multiple_of(5)
        && cluster
            .serving(service)
            .iter()
            .all(|(slot, _)| *slot < desired);
    let broken = random.next(2) == 0 && !persistently_failing;
    let freeze_room = tight && !broken && (persistently_failing || seed.is_multiple_of(2));
    let full_ending = freeze_room || (!broken && exact && !restored_room);
    if freeze_room {
        for &host in &hosts {
            let capacity = 32 * cluster.reserved(host) as u64;
            cluster.resize(host, capacity);
        }
    }
    // Leave room for a bad update to start even if a host drains later.
    if broken && desired == 3 && tight {
        scale(&mut cluster, 2);
        desired = 2;
        for _ in 0..10 {
            sample_pass(&mut cluster, 2, &case);
        }
    }
    let last = rename(&mut cluster, "last-edit");
    let mut recover_earlier = persistently_failing && seed.is_multiple_of(2);
    if persistently_failing {
        let failure = if extended {
            match seed % 4 {
                0 => Launch::CrashAfter {
                    download: 40,
                    running: 8,
                },
                1 => Launch::CrashAfter {
                    download: 0,
                    running: 60,
                },
                2 if checked => Launch::Unhealthy,
                3 if checked => {
                    recover_earlier = true;
                    Launch::Flap
                }
                _ => Launch::Crash,
            }
        } else {
            Launch::Crash
        };
        cluster.launches.insert(confirmed, failure);
    }
    let launch = if broken {
        if checked && seed.is_multiple_of(2) {
            Launch::Unhealthy
        } else if random.next(2) == 0 {
            Launch::Hang
        } else {
            Launch::Crash
        }
    } else {
        Launch::Slow(4 * random.next(51))
    };
    cluster.launches.insert(last, launch);
    let late_drain = (broken && random.next(2) == 0).then(|| random.next(13));
    let count = usize::from(desired);
    let mut least = if persistently_failing { 0 } else { count };
    // A long download can run on the extra copy and then on each home.
    let passes = if broken { 70 } else { 260 };
    let finishing = format!("{case}, finishing with {launch:?}");
    let failure = if tight || seed.is_multiple_of(2) {
        OldCopyFailure::Exit
    } else {
        OldCopyFailure::RemoveHost
    };
    let failure_at = 14 + seed % 13;
    for pass in 0..passes {
        if recover_earlier && pass == 30 {
            cluster.launches.remove(&confirmed);
        }
        if late_drain == Some(pass) {
            if let Some(host) = draining.take() {
                cluster.drain(host, false);
            }
            let serving = cluster.serving(service);
            let host = serving[random.next(serving.len() as u64) as usize].1;
            cluster.drain(host, true);
            draining = Some(host);
        }
        if broken && pass == failure_at {
            let candidates: Vec<_> = cluster
                .serving(service)
                .into_iter()
                .filter(|(slot, host)| *slot < desired && Some(*host) != draining)
                .collect();
            if let Some(&(slot, host)) = candidates.get(seed as usize % candidates.len().max(1)) {
                match failure {
                    OldCopyFailure::Exit => assert!(cluster.end(slot, 1)),
                    OldCopyFailure::RemoveHost => cluster.remove(host),
                }
                least = protected_copies(&cluster, None).len();
            }
        }
        if !broken && converged(&cluster, last, desired) && drained(&cluster, draining) {
            break;
        }
        if full_ending
            && (!persistently_failing || (recover_earlier && pass > 30))
            && pass >= 24
            && waits_for_rollout_room(&cluster, desired)
            && cluster.next_move(service).is_none()
        {
            break;
        }
        sample_pass(&mut cluster, least, &finishing);
        least = least.max(protected_copies(&cluster, None).len().min(count));
        if broken {
            for replica in 0..desired {
                assert_eq!(
                    cluster.view(service, replica).resource.generation,
                    confirmed,
                    "{finishing}, pass {pass}, {failure:?}, replica {replica}"
                );
            }
        }
    }
    assert!(
        drained(&cluster, draining),
        "{case}: drain held by final edit {launch:?}"
    );
    if broken {
        let earlier = cluster
            .serving(service)
            .into_iter()
            .filter(|(slot, _)| cluster.view(service, *slot).resource.generation == confirmed)
            .count();
        assert!(
            earlier >= usize::from(desired),
            "{case}: failed edit left {earlier} earlier copies; {:?}",
            cluster.moves()
        );
    } else {
        assert!(
            converged(&cluster, last, desired)
                || (full_ending
                    && (!persistently_failing || recover_earlier)
                    && waits_for_rollout_room(&cluster, desired)),
            "{case}: final edit stuck: {:?}",
            cluster.moves()
        );
    }
    permanent::check_invariants(&cluster.tx).unwrap();
}

fn waits_for_rollout_room(cluster: &Cluster, desired: u16) -> bool {
    protected_copies(cluster, None).len() == usize::from(desired)
        && changing(cluster).is_some_and(|(reason, _)| reason == "waiting_for_room")
}

fn pick_host(cluster: &Cluster, candidates: &[NodeActor], random: &mut Rng) -> NodeActor {
    let serving = cluster.serving(cluster.service());
    if !serving.is_empty() && random.next(2) == 0 {
        serving[random.next(serving.len() as u64) as usize].1
    } else {
        candidates[random.next(candidates.len() as u64) as usize]
    }
}

fn sample_pass(cluster: &mut Cluster, least: usize, when: &str) {
    cluster.tick(4);
    for half in [Cluster::control as fn(&mut Cluster), Cluster::hosts] {
        half(cluster);
        let serving = protected_copies(cluster, None);
        assert!(
            serving.len() >= least,
            "{when}, needed {least}: {serving:?}; {:?}",
            cluster.moves()
        );
    }
}

fn serving_permits_except(cluster: &Cluster, except: NodeActor) -> Vec<(u16, Version)> {
    let service = cluster.service();
    cluster
        .serving(service)
        .into_iter()
        .filter(|&(_, host)| host != except)
        .map(|(slot, _)| (slot, cluster.view(service, slot).permit.unwrap().id))
        .collect()
}

/// A drain cover and its home protect one copy. A change extra can protect
/// one missing home. Only long-lived processes can raise the availability floor.
fn protected_copies(cluster: &Cluster, without: Option<NodeActor>) -> Vec<(u16, NodeActor)> {
    let object = cluster.service();
    let service = permanent::row(&cluster.tx, object).ok().unwrap();
    let desired = service.spec.replica_count();
    let moves = cluster.moves();
    let mut serving = std::collections::BTreeMap::new();
    let mut extra = None;
    for (slot, host) in cluster.serving(object) {
        let settings = permanent::slot_resource(&cluster.tx, object, &service, slot).unwrap();
        if without == Some(host)
            || cluster.failing_slots.get(&slot) == Some(&settings.generation)
            || matches!(
                cluster.launches.get(&settings.generation),
                Some(Launch::Crash | Launch::CrashAfter { .. } | Launch::Unhealthy | Launch::Flap)
            )
        {
            continue;
        }
        match moves.standins.get(&slot) {
            Some(copy) if copy.reason == MoveReason::Change => extra = Some(host),
            Some(copy) => {
                serving.entry(copy.home).or_insert(host);
            }
            None if slot < desired => {
                serving.insert(slot, host);
            }
            None => {}
        }
    }
    if let Some(host) = extra {
        if let Some(slot) = (0..desired).find(|slot| !serving.contains_key(slot)) {
            serving.insert(slot, host);
        }
    }
    serving.into_iter().collect()
}

fn converged(cluster: &Cluster, generation: Version, desired: u16) -> bool {
    let service = cluster.service();
    let serving = cluster.serving(service);
    serving.len() == usize::from(desired)
        && serving
            .iter()
            .all(|(slot, _)| cluster.view(service, *slot).resource.generation == generation)
        && cluster
            .moves()
            .standins
            .values()
            .all(|copy| copy.reason != MoveReason::Change)
        && protected_copies(cluster, None).len() == usize::from(desired)
        && container::rollout::rollout(&cluster.tx, service)
            .unwrap()
            .settings
            .is_empty()
}

fn mixed_rollout_seeds(seeds: std::ops::Range<u64>) {
    const FOUR: NodeActor = NodeActor {
        node_id: Uuid::from_u128(5),
        incarnation: 1,
    };
    let hosts = [HOST, SECOND, THIRD, FOUR];
    for tight in [false, true] {
        for seed in seeds.clone() {
            let when = format!("tight: {tight}, seed: {seed}");
            let mut rng = Rng(123 + seed * 31);
            let mut cluster = Cluster::new(&hosts, 2);
            if tight {
                for host in hosts {
                    cluster.resize(host, 32);
                }
            }
            let object = cluster.service();
            let original = permanent::row(&cluster.tx, object).ok().unwrap().spec.name;
            let serving = cluster.serving(object);
            let draining = serving[(seed % 2) as usize].1;
            let lost = hosts
                .into_iter()
                .find(|host| *host != draining && *host != serving[0].1 && *host != serving[1].1)
                .unwrap();
            let least: usize = if tight { 1 } else { 2 };
            if seed % 2 == 0 {
                cluster.drain(draining, true);
                for _ in 0..rng.next(6) {
                    pass(&mut cluster, least, &when);
                }
            }
            let edited = rename(&mut cluster, "first-edit");
            if seed % 3 != 0 {
                cluster.broken_from = edited;
            } else if seed % 5 == 0 {
                cluster.launch_delay = Some((edited, 8 + rng.next(11) * 4));
            }
            for _ in 0..rng.next(9) {
                pass(&mut cluster, least, &when);
            }
            if seed % 2 != 0 {
                cluster.drain(draining, true);
            }
            for _ in 0..rng.next(8) {
                pass(&mut cluster, least, &when);
            }
            let failure = cluster
                .serving(object)
                .into_iter()
                .find(|(slot, host)| *slot < 2 && *host != lost);
            let ended = failure.is_some_and(|(slot, _)| cluster.end(slot, 1));
            let lost_count = cluster
                .serving(object)
                .iter()
                .filter(|(_, host)| *host == lost)
                .count();
            cluster.remove(lost);
            cluster.drain(draining, false);
            let reduced = least.saturating_sub(usize::from(ended) + lost_count);
            pass(&mut cluster, reduced, &when);
            cluster.broken_from = Version::MAX;
            cluster.launch_delay = None;
            rename(&mut cluster, &original);
            for _ in 0..28 {
                pass(&mut cluster, reduced, &when);
            }
            assert_eq!(cluster.serving(object).len(), 2, "{when}");
            scale(&mut cluster, 3);
            for _ in 0..24 {
                pass(&mut cluster, least, &when);
            }
            assert_eq!(cluster.serving(object).len(), 3, "{when}");
            scale(&mut cluster, 2);
            cluster.drain(draining, true);
            let repaired = (0..20)
                .find_map(|_| match cluster.edit(json!({"name": "last-edit"})) {
                    Applied::Resource(_) => {
                        Some(permanent::row(&cluster.tx, object).ok().unwrap().generation)
                    }
                    Applied::Rejected(ErrorCode::PermanentBusy) => {
                        pass(&mut cluster, 1, &when);
                        None
                    }
                    failure => panic!("{when}: {failure:?}"),
                })
                .expect("scale-down cleared");
            if seed % 4 == 0 {
                cluster.launch_delay = Some((repaired, 8 + rng.next(11) * 4));
            }
            if tight {
                for _ in 0..24 {
                    pass(&mut cluster, 2, &when);
                }
                assert_eq!(cluster.reserved(draining), 0, "{when}");
                let spare = hosts
                    .into_iter()
                    .find(|host| *host != draining && *host != lost)
                    .unwrap();
                cluster.resize(spare, 64);
            }
            for _ in 0..100 {
                if changing(&cluster).is_none()
                    && cluster.reserved(draining) == 0
                    && cluster.serving(object).len() == 2
                {
                    break;
                }
                pass(&mut cluster, 1, &when);
            }
            assert_eq!(cluster.reserved(draining), 0, "{when}");
            assert_eq!(cluster.reserved(lost), 0, "{when}");
            let actual: Vec<_> = cluster
                .serving(object)
                .into_iter()
                .map(|(slot, _)| cluster.view(object, slot).resource.generation)
                .collect();
            assert_eq!(actual, [repaired; 2], "{when}: {:?}", cluster.moves());
            assert_eq!(changing(&cluster), None, "{when}");
            let rollout = container::rollout::rollout(&cluster.tx, object).unwrap();
            assert!(
                rollout.settings.is_empty(),
                "{when}: {:?}",
                rollout.settings.keys()
            );
            if tight && seed % 5 == 0 {
                // Fill the eligible hosts. A healthy copy cannot move
                // until another host has room or the service scales down.
                for host in hosts {
                    let capacity = 32 * cluster.reserved(host) as u64;
                    cluster.resize(host, capacity);
                }
                let also_draining = cluster.serving(object)[0].1;
                let held = cluster.reserved(also_draining);
                cluster.drain(also_draining, true);
                for _ in 0..5 {
                    pass(&mut cluster, 2, &when);
                }
                assert_eq!(cluster.reserved(also_draining), held, "{when}");
                assert_eq!(cluster.next_move(object), None, "{when}");
            }
        }
    }
}

#[test]
fn a_healthy_extra_copy_moves_while_a_later_change_is_stuck() {
    for tight in [false, true] {
        let mut cluster = Cluster::new(&HOSTS, 2);
        let service = cluster.service();
        if tight {
            for host in HOSTS {
                cluster.resize(host, 32);
            }
        }
        let covering_generation = rename(&mut cluster, "healthy-extra");
        let (extra, draining) = (0..12)
            .find_map(|_| {
                pass(&mut cluster, 2, "starting the extra copy");
                cluster
                    .serving(service)
                    .into_iter()
                    .find(|(slot, _)| *slot >= 2)
            })
            .expect("the extra copy became healthy");
        assert_eq!(
            cluster.view(service, extra).resource.generation,
            covering_generation
        );
        assert_eq!(cluster.reserved(draining), 1);

        cluster.broken_from = covering_generation + 1;
        rename(&mut cluster, "broken-settings");
        cluster.settle(2);
        assert!(cluster.serving(service).contains(&(extra, draining)));
        cluster.drain(draining, true);
        cluster.settle(2);

        assert_eq!(cluster.reserved(draining), 0);
        assert!(cluster.serving(service).into_iter().any(|(slot, host)| {
            host != draining
                && cluster.view(service, slot).resource.generation == covering_generation
        }));
        assert!(changing(&cluster).is_some());
    }
}

#[test]
fn a_change_retries_its_extra_copy_after_forced_host_removal() {
    let mut cluster = Cluster::new(&HOSTS, 2);
    let service = cluster.service();
    let before = copies(&cluster, 2);
    cluster.broken_from = before[0].0 + 1;
    let desired = rename(&mut cluster, "new-settings");
    cluster.settle(2);
    let (slot, copy) = cluster.moves().standins.into_iter().next().unwrap();
    assert_eq!(copy.reason, MoveReason::Change);
    let extra = cluster.view(service, slot).permit.unwrap();
    assert_eq!(extra.generation, desired);
    assert_eq!(cluster.reserved(extra.node), 1);
    assert_eq!(copies(&cluster, 2), before);

    cluster.remove(extra.node);
    cluster.broken_from = Version::MAX;
    for _ in 0..50 {
        pass(&mut cluster, 2, "after the extra copy lost its host");
    }
    assert_eq!(cluster.reserved(extra.node), 0);
    assert_eq!(generations(&cluster, 2), [desired; 2]);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

#[test]
fn surviving_copies_keep_their_permits_during_host_loss_with_a_broken_change() {
    let mut cluster = Cluster::new(&HOSTS, 3);
    let service = cluster.service();
    let lost = cluster.serving(service)[0].1;
    let survivors = serving_permits_except(&cluster, lost);
    assert_eq!(survivors.len(), 2);
    cluster.broken_from = copies(&cluster, 3)[0].0 + 1;
    rename(&mut cluster, "broken-settings");
    cluster.settle(3);

    cluster.silent_hosts.insert(lost);
    for pass in 0..50 {
        // Outlast the lost copy's readiness before removing its host.
        if pass == 40 {
            assert!(
                cluster
                    .serving(service)
                    .iter()
                    .all(|&(_, host)| host != lost)
            );
            cluster.remove(lost);
        }
        cluster.tick(4);
        for half in [Cluster::control as fn(&mut Cluster), Cluster::hosts] {
            half(&mut cluster);
            let serving = serving_permits_except(&cluster, lost);
            assert!(
                survivors.iter().all(|permit| serving.contains(permit)),
                "pass {pass}: serving {serving:?}, needed {survivors:?}"
            );
        }
    }
    assert_eq!(cluster.reserved(lost), 0);
    assert!(changing(&cluster).is_some());
}

/// The app never worked and its host drains. Somebody then corrects it.
#[test]
fn a_correction_reaches_an_app_that_drains_and_never_worked() {
    for passes in 0..12 {
        let mut cluster = Cluster::new(&HOSTS, 2);
        let service = cluster.service();
        cluster.broken_until = Version::MAX;
        let stopped = |value: bool| json!({"workload": {"config": {"stopped": value}}});
        edit(&mut cluster, stopped(true));
        cluster.settle(0);
        edit(&mut cluster, stopped(false));
        cluster.settle(0);
        assert!(cluster.serving(service).is_empty());
        cluster.drain(HOST, true);
        for _ in 0..passes {
            pass(&mut cluster, 0, "broken");
        }
        let fixed = rename(&mut cluster, "fixed");
        cluster.broken_until = fixed;
        cluster.settle(0);
        assert_eq!(generations(&cluster, 2), [fixed; 2], "after {passes}");
        assert_eq!(cluster.serving(service).len(), 2, "after {passes}");
        assert_eq!(cluster.reserved(HOST), 0, "after {passes}");
        assert_eq!(cluster.moves(), ServiceMoves::default());
    }
}

/// The project is at its limit, so a change may start no extra copy. A drain
/// still may, and the settings change waits for room after the drain.
#[test]
fn a_change_at_the_project_limit_still_empties_a_host() {
    for passes in 0..8 {
        let mut cluster = Cluster::new(&HOSTS, 2);
        let service = cluster.service();
        let project = service.collection.project().unwrap();
        let mut policy = EphemeralPolicy::default();
        policy.held.count = 2;
        let limit = Mutation::SetEphemeralCeiling {
            organisation_id: project.organisation_id,
            policy,
        };
        let applied = cluster.command(Actor::Session(verifier(1)), None, limit);
        assert!(
            matches!(applied, Applied::EphemeralPolicyChanged { .. }),
            "{applied:?}"
        );
        let from = cluster.serving(service)[0].1;
        let new = rename(&mut cluster, "renamed");
        for _ in 0..passes {
            pass(&mut cluster, 1, "before the drain");
        }
        cluster.drain(from, true);
        cluster.settle(2);
        assert_eq!(cluster.reserved(from), 0, "after {passes}");
        assert_eq!(cluster.serving(service).len(), 2);
        assert_eq!(changing(&cluster).unwrap().0, "waiting_for_room");
        let applied = cluster.command(
            Actor::Session(verifier(1)),
            None,
            Mutation::SetEphemeralCeiling {
                organisation_id: project.organisation_id,
                policy: EphemeralPolicy::default(),
            },
        );
        assert!(
            matches!(applied, Applied::EphemeralPolicyChanged { .. }),
            "{applied:?}"
        );
        cluster.settle(2);
        assert_eq!(generations(&cluster, 2), [new; 2], "after {passes}");
        assert_eq!(cluster.moves(), ServiceMoves::default());
    }
}

fn service_with_secret() -> (Cluster, Object) {
    let mut cluster = Cluster::new(&HOSTS, 2);
    for host in HOSTS {
        report_features(&mut cluster.tx, host, &SERVICE_FEATURES);
    }
    let project = cluster.service().collection.project().unwrap();
    let secret = secret_object(project, id(800));
    let key_id = SecretsKeyId([9; 32]);
    let register = Mutation::RegisterSecretsKey { key_id };
    assert_eq!(
        cluster.command(Actor::Internal, None, register),
        Applied::Empty
    );
    let owner = cluster.owner;
    let create = Mutation::CreateSecret {
        object: secret,
        name: "token".into(),
        sealed: secret_tests::sealed(key_id, 1),
    };
    let created = cluster.command(owner, None, create);
    assert!(matches!(created, Applied::Resource(_)), "{created:?}");
    edit_container(&mut cluster, "secrets", json!([{ "id": secret.id }]));
    cluster.settle(2);
    (cluster, secret)
}

/// The old copies need the secret to start again, for as long as they stay.
#[test]
fn a_secret_of_a_copy_that_still_runs_is_not_deleted() {
    let (mut cluster, secret) = service_with_secret();
    let owner = cluster.owner;
    let with = generations(&cluster, 2);
    assert_eq!(with, [2; 2], "both copies run with the secret");
    cluster.broken_from = with[0] + 1;
    edit_container(&mut cluster, "secrets", json!([]));
    cluster.settle(2);
    assert_eq!(generations(&cluster, 2), with, "the old copies stay");
    let delete = Mutation::DeleteSecret { object: secret };
    assert_eq!(
        cluster.command(owner, Some(1), delete.clone()),
        Applied::Rejected(ErrorCode::SecretInUse)
    );
    cluster.broken_from = Version::MAX;
    rename(&mut cluster, "fixed");
    cluster.settle(2);
    assert_eq!(cluster.command(owner, Some(1), delete), Applied::Empty);
}

#[test]
fn scaling_down_the_last_copy_using_earlier_settings_releases_its_secret() {
    let (mut cluster, secret) = service_with_secret();
    let service = cluster.service();
    let old = generations(&cluster, 2)[0];
    edit_container(&mut cluster, "secrets", json!([]));
    for _ in 0..24 {
        pass(
            &mut cluster,
            2,
            "one copy adopts the settings without the secret",
        );
        if cluster.serving(service).iter().any(|(slot, _)| *slot == 0)
            && cluster.view(service, 0).resource.generation > old
        {
            break;
        }
    }
    assert!(cluster.view(service, 0).resource.generation > old);
    assert_eq!(cluster.view(service, 1).resource.generation, old);
    scale(&mut cluster, 1);
    assert!(
        container::rollout::rollout(&cluster.tx, service)
            .unwrap()
            .settings
            .is_empty(),
        "the scale-down relinquishes the earlier settings at commit"
    );
    cluster.settle(1);
    assert!(
        container::rollout::rollout(&cluster.tx, service)
            .unwrap()
            .settings
            .is_empty()
    );
    assert_eq!(
        cluster.command(
            cluster.owner,
            Some(1),
            Mutation::DeleteSecret { object: secret }
        ),
        Applied::Empty
    );
}
