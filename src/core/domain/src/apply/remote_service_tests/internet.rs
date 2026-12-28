//! A service that asks for internet access is placed only on a host that has
//! a checked internet connection at that moment, and keeps its place after.

use super::stop::{drive, edit, report, runnable, work};
use super::*;

const READY: &[&str] = &[SERVICE_INTERNET_FEATURE, INTERNET_READY_FEATURE];
const NOT_READY: &[&str] = &[SERVICE_INTERNET_FEATURE];
const UNAVAILABLE: RemotePlacementStep = RemotePlacementStep::Blocked {
    reason: PlacementBlockReason::InternetAccessUnavailable,
};

/// Turns internet access on or off and pins the images of the new generation.
fn ask(tx: &mut MemoryTransaction, owner: Actor, object: Object, seq: u64, access: bool) {
    let before = permanent::row(tx, object).ok().unwrap().generation;
    let config = serde_json::json!({"internetAccess": access});
    let edited = resource_reply(edit(tx, owner, object, seq, config));
    assert_eq!(edited.generation, before + 1);
    let PermanentConfig::Service(service) = &edited.spec.workload else {
        panic!("not a service")
    };
    assert_eq!(service.internet_access, access);
    resource_reply(remote(
        tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            object,
            generation: edited.generation,
            images: Some(images()),
            failure: None,
        },
    ));
}

fn start_replica(tx: &mut MemoryTransaction, object: Object) -> PermanentWork {
    let started = work(tx, object, 0);
    report(tx, started, 1, RemoteResult::Accepted);
    report(tx, started, 2, RemoteResult::Started);
    started
}

#[test]
fn a_service_waits_for_a_ready_connection_and_then_starts_by_itself() {
    let (mut tx, object, owner) = status_fixture(&[HOST, SECOND], 1);
    ask(&mut tx, owner, object, 50, true);
    // Hosts from before the setting would start it without internet access.
    assert_eq!(
        steps(&tx, owner, object),
        [blocked(PlacementBlockReason::HostOutdated)]
    );
    // One that knows the setting has come further than one that does not.
    report_features(&mut tx, SECOND, NOT_READY);
    drive(&mut tx, object);
    assert_eq!(steps(&tx, owner, object), [UNAVAILABLE]);
    assert_eq!(
        blocked_condition(&shown(&tx, owner, object)),
        Some((
            "internet_access_unavailable".into(),
            Some("Replica 0".into())
        ))
    );
    // A ready connection alone says nothing about carrying the setting out.
    report_features(&mut tx, HOST, &[INTERNET_READY_FEATURE]);
    drive(&mut tx, object);
    assert_eq!(steps(&tx, owner, object), [UNAVAILABLE]);

    report_features(&mut tx, SECOND, READY);
    drive(&mut tx, object);
    assert_eq!(steps(&tx, owner, object), [placed(SECOND)]);
    assert_eq!(blocked_condition(&shown(&tx, owner, object)), None);
    let offered = dispatch(&tx, SECOND, None).0.unwrap();
    assert!(matches!(
        &offered.spec.workload,
        PermanentConfig::Service(service) if service.internet_access
    ));
}

#[test]
fn a_running_copy_stays_when_its_hosts_connection_goes() {
    let (mut tx, object, owner) = status_fixture(&[HOST, SECOND], 1);
    ask(&mut tx, owner, object, 50, true);
    report_features(&mut tx, HOST, READY);
    drive(&mut tx, object);
    let running = start_replica(&mut tx, object);
    assert_eq!(running.node(), HOST);
    // Another host with a connection does not take it over either.
    report_features(&mut tx, HOST, NOT_READY);
    report_features(&mut tx, SECOND, READY);
    drive(&mut tx, object);
    assert_eq!(work(&tx, object, 0), running);
    assert!(runnable(&tx, running));
    assert_eq!(dispatch(&tx, HOST, None).0.unwrap().work, running);
    assert_eq!(steps(&tx, owner, object), [placed(HOST)]);
}

#[test]
fn a_service_that_did_not_ask_needs_no_connection() {
    let (mut tx, object, owner) = status_fixture(&[HOST], 1);
    for features in [&[][..], NOT_READY] {
        report_features(&mut tx, HOST, features);
        assert_eq!(steps(&tx, owner, object), [PENDING]);
    }
    drive(&mut tx, object);
    let first = start_replica(&mut tx, object);
    // Asking and taking it back each replace the copy. Without the setting it
    // needs no connection again.
    ask(&mut tx, owner, object, 50, true);
    ask(&mut tx, owner, object, 51, false);
    report(&mut tx, first, 3, RemoteResult::Absent);
    drive(&mut tx, object);
    confirm_network_cleanup(&mut tx, object, HOST);
    attest(&mut tx, HOST);
    drive(&mut tx, object);
    assert_eq!(steps(&tx, owner, object), [placed(HOST)]);
    assert_eq!(work(&tx, object, 0).permit.generation, 3);
}

/// Of two hosts that refuse, the reason that can go away is shown.
#[test]
fn a_host_that_can_never_take_the_service_does_not_blame_the_connection() {
    let (mut tx, object, owner) = status_fixture(&[HOST, SECOND], 1);
    ask(&mut tx, owner, object, 50, true);
    for host in [HOST, SECOND] {
        report_features(&mut tx, host, NOT_READY);
    }
    let mut other = fixture_node(&tx, SECOND);
    other.inventory.architecture = "x86_64".into();
    put_node(&mut tx, other);
    assert_eq!(steps(&tx, owner, object), [UNAVAILABLE]);
    let mut draining = fixture_node(&tx, HOST);
    draining.cluster.placement.draining = true;
    put_node(&mut tx, draining);
    assert_eq!(
        steps(&tx, owner, object),
        [blocked(PlacementBlockReason::HostDraining)]
    );
}
