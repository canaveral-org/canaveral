//! A service keeps the settings that an edit replaced and can go back to them.

use super::stop::{drive, edit, report, runnable, running, start, stop, work};
use super::*;
use crate::{MAX_SERVICE_VERSIONS, ServiceChange, ServiceChangeActor, ServiceVersions};

fn versions(tx: &MemoryTransaction, actor: Actor, object: Object) -> ServiceVersions {
    match read_as(tx, actor, QueryKind::ServiceVersions(object)).unwrap() {
        View::ServiceVersions(versions) => *versions,
        other => panic!("expected versions, got {other:?}"),
    }
}

fn generations(tx: &MemoryTransaction, actor: Actor, object: Object) -> Vec<Version> {
    let versions = versions(tx, actor, object).versions;
    versions.iter().map(|version| version.generation).collect()
}

fn go_back(
    tx: &mut MemoryTransaction,
    actor: Actor,
    object: Object,
    seq: u64,
    generation: Version,
) -> Applied {
    let version = permanent::row(tx, object).ok().unwrap().version;
    let mutation = Mutation::RollBackService {
        object,
        generation,
        manager: PermanentManager::Direct,
    };
    at_committed_clock(tx, command(actor, seq, Some(version), mutation))
}

fn rename(tx: &mut MemoryTransaction, owner: Actor, object: Object, seq: u64, name: &str) {
    let version = permanent::row(tx, object).ok().unwrap().version;
    let patch = patch_spec(object, serde_json::json!({ "name": name }));
    resource_reply(at_committed_clock(
        tx,
        command(owner, seq, Some(version), patch),
    ));
}

fn other_images() -> ServiceImages {
    let mut images = images();
    for image in images.values_mut() {
        image.manifest.digest = format!("sha256:{}", "b2".repeat(32));
        image.root = image.manifest.clone();
    }
    images
}

fn resolve(tx: &mut MemoryTransaction, object: Object, images: ServiceImages) {
    let generation = permanent::row(tx, object).ok().unwrap().generation;
    resource_reply(remote(
        tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            failure: None,
            object,
            generation,
            images: Some(images),
        },
    ));
}

fn pinned(tx: &MemoryTransaction, object: Object) -> Option<ServiceImages> {
    let generation = permanent::row(tx, object).ok().unwrap().generation;
    storage::pinned_images(tx, object, generation).unwrap()
}

#[test]
fn a_bad_release_goes_back_to_the_settings_and_images_that_worked() {
    let (mut tx, object, owner, works) = running();
    let good = permanent::row(&tx, object).ok().unwrap().spec;
    let PermanentConfig::Service(mut broken) = good.workload.clone() else {
        unreachable!()
    };
    broken.containers[0].args = Some(vec!["--broken".into()]);
    let patch = serde_json::to_value(broken).unwrap();
    resource_reply(edit(&mut tx, owner, object, 50, patch));
    resolve(&mut tx, object, other_images());
    assert_eq!(pinned(&tx, object), Some(other_images()));

    let kept = versions(&tx, owner, object);
    assert_eq!(kept.generation, 2);
    assert!(!kept.change.was_ready);
    let [version] = kept.versions.as_slice() else {
        panic!("one version: {kept:?}");
    };
    assert_eq!((version.generation, &version.spec), (1, &good));
    assert!(version.change.was_ready);
    assert!(version.missing_volumes.is_empty());
    assert!(matches!(
        version.change.changed_by,
        Some(ServiceChangeActor::Person { .. })
    ));

    let back = resource_reply(go_back(&mut tx, owner, object, 60, 1));
    assert_eq!((back.generation, &back.spec), (3, &good));
    assert_eq!(pinned(&tx, object), Some(images()));
    assert_eq!(generations(&tx, owner, object), [2, 1]);
    drive(&mut tx, object);
    assert_eq!([0, 1, 2].map(|replica| work(&tx, object, replica)), works);
    assert!(works.iter().all(|&work| runnable(&tx, work)));
    assert!(versions(&tx, owner, object).change.was_ready);

    // The registry is never asked again: `drive` fails if control wants to.
    stop(&mut tx, owner, object, 61);
    drive(&mut tx, object);
    for ended in works {
        report(&mut tx, ended, 3, RemoteResult::Absent);
    }
    drive(&mut tx, object);
    start(&mut tx, owner, object, 62);
    drive(&mut tx, object);
    // They ended together, so the hosts first remove the project's network.
    for host in [HOST, SECOND] {
        confirm_network_cleanup(&mut tx, object, host);
    }
    drive(&mut tx, object);
    for replica in 0..3 {
        let work = work(&tx, object, replica);
        assert_eq!(work.permit.generation, 3, "a stop makes no version");
        report(&mut tx, work, 1, RemoteResult::Accepted);
        report(&mut tx, work, 2, RemoteResult::Started);
    }
    assert!(versions(&tx, owner, object).change.was_ready);
}

#[test]
fn a_project_key_does_not_learn_who_changed_a_service() {
    let (mut tx, object, owner) = status_fixture(&[HOST], 1);
    let mut keys = [
        (60, vec![KeyAction::ProjectRead]),
        (61, vec![KeyAction::ProjectRead, KeyAction::PermanentWrite]),
    ]
    .map(|(mark, actions)| {
        let verifier = verifier(mark);
        let create = Mutation::CreateProjectKey {
            project: object.collection.project().unwrap(),
            key_id: id(u128::from(mark)),
            name: "Test key".into(),
            actions,
            verifier,
        };
        let created = at_committed_clock(&mut tx, command(owner, mark.into(), None, create));
        assert!(matches!(
            created,
            Applied::Resource(Resource::ProjectKey(_))
        ));
        Actor::ProjectKey(verifier)
    })
    .into_iter();
    let (reader, writer) = (keys.next().unwrap(), keys.next().unwrap());
    rename(&mut tx, owner, object, 62, "by-a-person");
    rename(&mut tx, writer, object, 63, "by-a-key");
    rename(&mut tx, owner, object, 64, "by-a-person-again");

    let who = |actor| {
        let kept = versions(&tx, actor, object);
        let earlier = kept.versions.into_iter().map(|version| version.change);
        std::iter::once(kept.change)
            .chain(earlier)
            .map(|change| change.changed_by)
            .collect::<Vec<_>>()
    };
    let by_key = Some(ServiceChangeActor::ProjectKey { key_id: id(61) });
    let all = who(owner);
    assert_eq!(all.len(), 4);
    assert_eq!(all[1], by_key);
    assert!(
        [0, 2, 3]
            .iter()
            .all(|&index| matches!(all[index], Some(ServiceChangeActor::Person { .. })))
    );
    for key in [reader, writer] {
        assert_eq!(who(key), [None, by_key.clone(), None, None]);
    }
    // Everything else is the same for both.
    assert_eq!(
        generations(&tx, reader, object),
        generations(&tx, owner, object)
    );
}

#[test]
fn copies_and_a_stop_are_no_part_of_a_version() {
    let (mut tx, object, owner, _) = running();
    let scale = serde_json::json!({"replicas": 4});
    resource_reply(edit(&mut tx, owner, object, 50, scale));
    stop(&mut tx, owner, object, 51);
    start(&mut tx, owner, object, 52);
    stop(&mut tx, owner, object, 53);
    assert!(versions(&tx, owner, object).versions.is_empty());
    // It was ready before the first of these, and nothing replaced it since.
    assert!(versions(&tx, owner, object).change.was_ready);

    rename(&mut tx, owner, object, 54, "later");
    let kept = versions(&tx, owner, object);
    assert!(kept.versions[0].change.was_ready);
    let target = kept.versions[0].generation;
    let back = resource_reply(go_back(&mut tx, owner, object, 55, target));
    assert_eq!(back.spec.name, "fixture");
    let PermanentConfig::Service(service) = &back.spec.workload else {
        unreachable!()
    };
    assert_eq!((service.replicas, service.stopped), (4, true));
}

/// Someone may have closed a port since. Going back does not open it again.
#[test]
fn going_back_leaves_ports_as_open_to_clients_as_they_are() {
    let (mut tx, object, owner, _) = running();
    let clients = |tx: &mut MemoryTransaction, seq, open: bool| {
        let spec = permanent::row(tx, object).ok().unwrap().spec;
        let PermanentConfig::Service(mut service) = spec.workload else {
            unreachable!()
        };
        service.containers[0].ports = vec![ServicePort {
            name: "web".into(),
            port: 8080,
            clients: Some(open),
        }];
        let patch = serde_json::to_value(service).unwrap();
        resource_reply(edit(tx, owner, object, seq, patch));
    };
    let open = |tx: &MemoryTransaction| {
        let spec = permanent::row(tx, object).ok().unwrap().spec;
        let PermanentConfig::Service(service) = spec.workload else {
            unreachable!()
        };
        service.containers[0].ports[0].open_to_clients()
    };
    clients(&mut tx, 50, true);
    rename(&mut tx, owner, object, 51, "later");
    clients(&mut tx, 52, false);
    assert_eq!(generations(&tx, owner, object), [2, 1]);
    resource_reply(go_back(&mut tx, owner, object, 53, 2));
    assert!(!open(&tx));
    clients(&mut tx, 54, true);
    resource_reply(go_back(&mut tx, owner, object, 55, 3));
    assert!(open(&tx));
}

#[test]
fn a_version_that_cannot_come_back_changes_nothing() {
    let ServiceWithVolume {
        mut tx,
        owner,
        service,
        volume,
        ..
    } = service_with_volume();
    let mut without = permanent::row(&tx, service).ok().unwrap().spec;
    let PermanentConfig::Service(config) = &mut without.workload else {
        unreachable!()
    };
    config.containers[0].volumes.clear();
    let patch = serde_json::to_value(config).unwrap();
    resource_reply(edit(&mut tx, owner, service, 50, patch));
    assert!(
        versions(&tx, owner, service).versions[0]
            .missing_volumes
            .is_empty()
    );
    let mut present = tx.clone();
    resource_reply(go_back(&mut present, owner, service, 51, 1));

    let row = match read_as(&tx, owner, QueryKind::Get(Subject::Object(volume))).unwrap() {
        View::Resource(Resource::Volume(row)) => row,
        other => panic!("no volume: {other:?}"),
    };
    let delete = Mutation::DeleteVolume { object: volume };
    let deleted = at_committed_clock(&mut tx, command(owner, 52, Some(row.version), delete));
    assert!(!matches!(deleted, Applied::Rejected(_)), "{deleted:?}");
    let kept = versions(&tx, owner, service);
    assert_eq!(kept.versions[0].missing_volumes, [volume.id]);
    let before = permanent::row(&tx, service).ok().unwrap();
    for (seq, generation, code) in [
        (53, 1, ErrorCode::ServiceVersionVolumeMissing),
        (54, 2, ErrorCode::ServiceVersionNotKept),
        (55, 9, ErrorCode::ServiceVersionNotKept),
    ] {
        let refused = go_back(&mut tx, owner, service, seq, generation);
        assert_eq!(refused, Applied::Rejected(code));
    }
    assert_eq!(permanent::row(&tx, service).ok().unwrap(), before);
    assert_eq!(versions(&tx, owner, service), kept);
}

#[test]
fn only_the_last_versions_are_kept_and_a_deletion_forgets_them() {
    let (mut tx, object, owner) = status_fixture(&[HOST], 1);
    let edits = MAX_SERVICE_VERSIONS as u64 + 3;
    for edit in 0..edits {
        rename(&mut tx, owner, object, 50 + edit, &format!("name-{edit}"));
    }
    let expected: Vec<_> = (4..=edits).rev().collect();
    assert_eq!(expected.len(), MAX_SERVICE_VERSIONS);
    assert_eq!(generations(&tx, owner, object), expected);

    let version = permanent::row(&tx, object).ok().unwrap().version;
    let delete = Mutation::DeletePermanent { object };
    resource_reply(at_committed_clock(
        &mut tx,
        command(owner, 90, Some(version), delete),
    ));
    drive(&mut tx, object);
    assert!(permanent::row(&tx, object).is_err());
    assert_eq!(tx.get(&RecordKey::ServiceHistory(object)).unwrap(), None);
}

#[test]
fn an_entry_from_before_versions_keeps_none() {
    let (mut tx, object, owner) = status_fixture(&[HOST], 1);
    let edit = |tx: &MemoryTransaction, seq, name: &str| {
        let version = permanent::row(tx, object).ok().unwrap().version;
        let patch = patch_spec(object, serde_json::json!({ "name": name }));
        Command::V2(command(owner, seq, Some(version), patch))
    };
    tx.put(RecordKey::ServiceHistory(object), Record::Pruned)
        .unwrap();
    let entry = edit(&tx, 50, "earlier");
    apply_under(&mut tx, entry, CommandRules::RouteRedirects).unwrap();
    assert_eq!(permanent::row(&tx, object).ok().unwrap().generation, 2);
    assert!(generations(&tx, owner, object).is_empty());

    // The first edit under the new rule keeps the settings it replaces, but
    // nobody knows who made those.
    let entry = edit(&tx, 51, "later");
    apply_under(&mut tx, entry, CommandRules::ServiceHistory).unwrap();
    let kept = versions(&tx, owner, object);
    assert!(kept.change.changed_by.is_some());
    assert_eq!(kept.versions[0].spec.name, "earlier");
    assert_eq!(kept.versions[0].change, ServiceChange::default());
}
