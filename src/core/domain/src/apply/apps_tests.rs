//! What a member is told about an app as its service comes up, changes, stops
//! and goes away.

use super::*;
use crate::apps::{APP_REPORT_SECONDS, APP_START_SECONDS};

struct Shown {
    tx: MemoryTransaction,
    admin: Actor,
    member: Actor,
    member_id: Uuid,
    work: PermanentWork,
    project: ProjectScope,
    sequence: u64,
}

impl Shown {
    /// A project with one admin, one member and one service that runs.
    fn new() -> Self {
        let (mut tx, admin, work) = observed_service(None);
        // Only an enrolled host serves people.
        let mut host = fixture_node(&tx, HOST);
        host.cluster.identity.enrolment_public_key = Some("fixture".into());
        put_node(&mut tx, host);
        let project = work.object.collection.project().unwrap();
        let (member, member_id) = put_person(&mut tx, 21, false);
        put_tenant(
            &mut tx,
            project,
            &[
                (id(120), OrganisationRole::Owner, ProjectRole::Admin),
                (member_id, OrganisationRole::Member, ProjectRole::Member),
            ],
        );
        Self {
            tx,
            admin,
            member,
            member_id,
            work,
            project,
            sequence: 10_000,
        }
    }

    fn now(&self) -> Timestamp {
        maintenance::clock(&self.tx).unwrap().at
    }

    fn wait(&mut self, seconds: u64) {
        let at = self.now() + seconds;
        maintenance::advance(&mut self.tx, at).unwrap();
    }

    /// Sends a command without moving the clock.
    fn send(&mut self, actor: Actor, version: Option<Version>, mutation: Mutation) -> Applied {
        self.sequence += 1;
        let command = command(actor, self.sequence, version, mutation);
        let Outcome::V1(applied) = apply(&mut self.tx, Command::V2(command)).unwrap();
        applied
    }

    fn show_as(&mut self, actor: Actor, service_id: Uuid) -> Applied {
        let project = self.project;
        let tile = tile("tls");
        self.send(
            actor,
            None,
            Mutation::ShowApp {
                project,
                service_id,
                tile,
            },
        )
    }

    fn show(&mut self) {
        let service_id = self.work.object.id;
        assert_eq!(self.show_as(self.admin, service_id), Applied::Empty);
    }

    fn observe(&mut self, sequence: Version, ready: bool) {
        let work = self.work;
        let update = running_observation(sequence, ready);
        let applied =
            report_without_receipt(&mut self.tx, Mutation::UpdatePermanentRun { work, update });
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    }

    /// Stops the replica and gives the service a new version.
    fn change(&mut self) {
        let object = self.work.object;
        let sequence = self.sequence + 1;
        self.sequence += 2;
        fence_and_unassign(&mut self.tx, self.work, sequence);
        let PermanentConfig::Service(service) = stored(&self.tx, object).spec.workload else {
            unreachable!()
        };
        let mut containers = service.containers;
        containers[0].resources.cpu_millicores += 1;
        self.edit(serde_json::json!({"containers": containers}));
    }

    fn edit(&mut self, config: serde_json::Value) {
        let object = self.work.object;
        let edit = Mutation::EditPermanent {
            object,
            patch: serde_json::json!({"workload": {"config": config}}),
            manager: PermanentManager::Direct,
        };
        let before = stored(&self.tx, object);
        resource_reply(self.send(self.admin, Some(before.version), edit));
    }

    fn list(&self, actor: Actor) -> ShownApps {
        let project = self.project;
        let View::ShownApps(apps) =
            read_as(&self.tx, actor, QueryKind::ShownApps { project }).unwrap()
        else {
            panic!("no apps")
        };
        apps
    }

    fn state(&self) -> (AppState, Option<Timestamp>) {
        let apps = self.list(self.member);
        assert_eq!(apps.items.len(), 1);
        (apps.items[0].state, apps.items[0].since)
    }

    fn records(&self) -> usize {
        self.tx
            .rows()
            .values()
            .filter(|row| matches!(row, Record::ShownApp(_)))
            .count()
    }
}

fn tile(port: &str) -> AppTile {
    AppTile {
        name: "Photos".into(),
        icon: AppIcon::Camera,
        description: "Look at our pictures".into(),
        opens: AppTarget::Port { port: port.into() },
    }
}

#[test]
fn a_shown_app_lists_its_port_only_while_it_accepts_clients() {
    let mut f = Shown::new();
    f.show();
    let PermanentConfig::Service(mut spec) = stored(&f.tx, f.work.object).spec.workload else {
        unreachable!()
    };
    let (container, port) = spec
        .containers
        .iter()
        .enumerate()
        .find_map(|(container, spec)| {
            spec.ports
                .iter()
                .position(|port| port.name == "tls")
                .map(|port| (container, port))
        })
        .unwrap();
    for (clients, listed) in [(Some(true), Some("tls")), (Some(false), None), (None, None)] {
        spec.containers[container].ports[port].clients = clients;
        f.edit(serde_json::json!({"containers": spec.containers}));
        for actor in [f.member, f.admin] {
            let apps = f.list(actor);
            assert_eq!(apps.items[0].port.as_deref(), listed);
            assert_eq!(apps.items[0].opens.is_some(), actor == f.admin);
        }
    }
}

#[test]
fn an_app_works_until_its_service_stops_and_says_since_when() {
    let mut f = Shown::new();
    f.show();
    assert_eq!(f.state(), (AppState::Works, None));

    f.wait(5);
    f.observe(2, true);
    let heard = f.now();
    f.wait(3);
    f.observe(3, false);
    assert_eq!(f.state(), (AppState::Broken, Some(heard)));
    // It keeps saying since when, also when the service is still down later.
    f.wait(5_000);
    f.observe(4, false);
    assert_eq!(f.state(), (AppState::Broken, Some(heard)));

    f.observe(5, true);
    assert_eq!(f.state(), (AppState::Works, None));
}

/// A host that loses power reports nothing, so no command tells when the app
/// stopped. The last time it was heard does.
#[test]
fn an_app_on_a_silent_host_stopped_when_the_host_was_last_heard() {
    let mut f = Shown::new();
    f.show();
    f.wait(5);
    f.observe(2, true);
    let heard = f.now();
    f.wait(24);
    assert_eq!(f.state(), (AppState::Works, None));
    f.wait(1);
    assert_eq!(f.state(), (AppState::Broken, Some(heard)));
    f.wait(10_000);
    assert_eq!(f.state(), (AppState::Broken, Some(heard)));
}

#[test]
fn a_new_version_is_an_update_for_a_while_and_then_broken() {
    let mut f = Shown::new();
    f.show();
    f.wait(5);
    f.change();
    let changed = f.now();
    assert_eq!(f.state(), (AppState::Updating, None));
    f.wait(APP_START_SECONDS - 1);
    assert_eq!(f.state(), (AppState::Updating, None));
    f.wait(1);
    assert_eq!(f.state(), (AppState::Broken, Some(changed)));
}

/// The people who use it have been without it since before the new version.
#[test]
fn a_new_version_that_does_not_help_keeps_saying_since_when() {
    let mut f = Shown::new();
    f.show();
    f.wait(5);
    f.observe(2, true);
    let heard = f.now();
    f.observe(3, false);
    f.wait(5_000);
    f.change();
    assert_eq!(f.state(), (AppState::Updating, None));
    f.wait(APP_START_SECONDS);
    assert_eq!(f.state(), (AppState::Broken, Some(heard)));
}

/// Nobody should wait for an app that an admin turned off.
#[test]
fn an_app_that_an_admin_stopped_is_broken_until_it_starts_again() {
    let mut f = Shown::new();
    f.show();
    f.wait(5);
    f.edit(serde_json::json!({"stopped": true}));
    let stopped = f.now();
    assert_eq!(f.state(), (AppState::Broken, Some(stopped)));
    // Its replica still counts as ready while it winds down.
    f.wait(2);
    assert_eq!(f.state(), (AppState::Broken, Some(stopped)));

    let sequence = f.sequence + 1;
    f.sequence += 2;
    fence_and_unassign(&mut f.tx, f.work, sequence);
    f.wait(5_000);
    f.edit(serde_json::json!({"stopped": false}));
    assert_eq!(f.state(), (AppState::Starting, None));
}

#[test]
fn an_app_that_never_worked_starts_for_a_while_and_is_then_broken() {
    let mut f = Shown::new();
    f.observe(2, false);
    f.show();
    let shown = f.now();
    assert_eq!(f.state(), (AppState::Starting, None));
    f.wait(APP_START_SECONDS);
    assert_eq!(f.state(), (AppState::Broken, Some(shown)));
}

#[test]
fn hiding_an_app_or_deleting_its_service_leaves_nothing() {
    let mut f = Shown::new();
    let (project, service_id) = (f.project, f.work.object.id);
    f.show();
    assert_eq!(f.records(), 1);
    let hide = Mutation::HideApp {
        project,
        service_id,
    };
    assert_eq!(f.send(f.admin, None, hide.clone()), Applied::Empty);
    assert!(f.list(f.member).items.is_empty());
    assert_eq!(f.records(), 0);
    assert_eq!(
        f.send(f.admin, None, hide),
        Applied::Rejected(ErrorCode::NotFound)
    );

    f.show();
    let version = stored(&f.tx, f.work.object).version;
    let object = f.work.object;
    resource_reply(f.send(f.admin, Some(version), Mutation::DeletePermanent { object }));
    assert!(f.list(f.member).items.is_empty());
    assert_eq!(f.records(), 0);
    // A service on its way out is not shown again.
    assert_eq!(
        f.show_as(f.admin, service_id),
        Applied::Rejected(ErrorCode::NotFound)
    );
}

#[test]
fn a_report_stands_for_an_hour_and_names_who_sent_it_to_admins_only() {
    let mut f = Shown::new();
    let (project, service_id) = (f.project, f.work.object.id);
    f.show();
    let report = Mutation::ReportApp {
        project,
        service_id,
    };
    let first = f.now();
    assert_eq!(f.send(f.member, None, report.clone()), Applied::Empty);
    f.wait(APP_REPORT_SECONDS - 1);
    assert_eq!(f.send(f.member, None, report.clone()), Applied::Empty);
    let seen = f.list(f.admin).items.remove(0);
    assert_eq!(seen.reported_at, Some(first));
    assert_eq!(seen.reported_by.as_deref(), Some("Fixture account"));
    let seen = f.list(f.member).items.remove(0);
    assert_eq!((seen.reported_at, seen.reported_by), (Some(first), None));
    assert_eq!(seen.opens, None);

    f.wait(1);
    let again = f.now();
    assert_eq!(f.send(f.member, None, report), Applied::Empty);
    assert_eq!(f.list(f.admin).items[0].reported_at, Some(again));
    // A new version does not answer the report. An admin does.
    f.change();
    assert_eq!(f.list(f.admin).items[0].reported_at, Some(again));
    let clear = Mutation::ClearAppReport {
        project,
        service_id,
    };
    assert_eq!(
        f.send(f.member, None, clear.clone()),
        Applied::Rejected(ErrorCode::Forbidden)
    );
    assert_eq!(f.send(f.admin, None, clear), Applied::Empty);
    assert_eq!(f.list(f.admin).items[0].reported_at, None);
}

#[test]
fn a_favourite_is_ones_own_and_goes_with_the_person() {
    let mut f = Shown::new();
    let (project, service_id) = (f.project, f.work.object.id);
    f.show();
    let favourite = |favourite| Mutation::SetAppFavourite {
        project,
        service_id,
        favourite,
    };
    assert_eq!(f.send(f.member, None, favourite(true)), Applied::Empty);
    assert!(f.list(f.member).items[0].favourite);
    assert!(!f.list(f.admin).items[0].favourite);

    // Showing the app again changes the tile and nobody's favourites.
    f.show();
    assert!(f.list(f.member).items[0].favourite);

    let member_id = f.member_id;
    let removed = f.send(
        f.admin,
        Some(1),
        Mutation::Delete {
            object: obj(Collection::ProjectMembers { project }, member_id),
        },
    );
    assert!(!matches!(removed, Applied::Rejected(_)), "{removed:?}");
    assert_eq!(
        read_as(&f.tx, f.member, QueryKind::ShownApps { project }),
        Err(ErrorCode::NotFound)
    );
    assert_eq!(f.send(f.admin, None, favourite(true)), Applied::Empty);
    let app = apps::get(&OwnerView::reader(&f.tx), project, service_id)
        .unwrap()
        .unwrap();
    assert_eq!(app.favourites, BTreeSet::from([id(120)]));
}

#[test]
fn a_project_shows_no_more_than_fifty_apps() {
    let mut f = Shown::new();
    let service = stored(&f.tx, f.work.object);
    let extra = |number: usize| object(f.project, PermanentKind::Service, 5_000 + number as u128);
    let extras: Vec<_> = (0..MAX_SHOWN_APPS).map(extra).collect();
    for (number, object) in extras.iter().enumerate() {
        let mut spec = Box::new(service.spec.clone());
        spec.name = format!("extra-{number}");
        let create = Mutation::CreatePermanent {
            object: *object,
            manager: PermanentManager::Direct,
            spec,
        };
        resource_reply(f.send(f.admin, None, create));
        assert_eq!(f.show_as(f.admin, object.id), Applied::Empty);
    }
    let service_id = f.work.object.id;
    assert_eq!(
        f.show_as(f.admin, service_id),
        Applied::Rejected(ErrorCode::AppLimit)
    );
    // One that is already shown can still be changed.
    assert_eq!(f.show_as(f.admin, extras[0].id), Applied::Empty);
    assert_eq!(f.list(f.member).items.len(), MAX_SHOWN_APPS);
}

#[test]
fn a_snapshot_takes_only_a_well_formed_tile_under_its_own_key() {
    let mut f = Shown::new();
    f.show();
    let key = |id| {
        let collection = Collection::ShownApps { project: f.project };
        RecordKey::Subject(Subject::Object(obj(collection, id)))
    };
    let service_id = f.work.object.id;
    let row = f.tx.get(&key(service_id)).unwrap().unwrap();
    let check =
        |key: &RecordKey, row: &Record| crate::persistence::check_snapshot_row(key, row, id(1));
    assert_eq!(check(&key(service_id), &row), Ok(()));
    assert!(check(&key(Uuid::nil()), &row).is_err());
    assert!(check(&RecordKey::Subject(Subject::Installation), &row).is_err());
    let service =
        f.tx.get(&RecordKey::Subject(Subject::Object(f.work.object)))
            .unwrap()
            .unwrap();
    assert!(check(&key(service_id), &service).is_err());
    let Record::ShownApp(mut app) = row else {
        panic!("no tile")
    };
    app.tile.name = " ".into();
    assert!(check(&key(service_id), &Record::ShownApp(app)).is_err());
}
