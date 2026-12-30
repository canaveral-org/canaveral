//! Who may reach a service port from their own device, and which copies the
//! control API may choose from.

use super::*;

impl Published {
    fn target(&self, actor: Actor, port: &str) -> Result<ClientTarget, ErrorCode> {
        read_as(
            &self.tx,
            actor,
            QueryKind::ClientTarget {
                object: self.service,
                port: port.into(),
            },
        )
        .map(|view| {
            let View::ClientTarget(target) = view else {
                panic!("expected a client target");
            };
            target
        })
    }

    fn send(&mut self, actor: Actor, version: Option<Version>, mutation: Mutation) -> Applied {
        let seq = self.next();
        at_committed_clock(&mut self.tx, command(actor, seq, version, mutation))
    }

    fn row(&self) -> PermanentResource {
        permanent::row(&self.tx, self.service).ok().unwrap()
    }

    /// Edits the service so that its port says `clients`.
    fn set_clients(&mut self, clients: Option<bool>) -> Applied {
        let row = self.row();
        let PermanentConfig::Service(mut spec) = row.spec.workload else {
            panic!("service fixture")
        };
        spec.containers[0].ports[0].clients = clients;
        self.send(
            self.owner,
            Some(row.version),
            Mutation::EditPermanent {
                object: self.service,
                patch: serde_json::json!({"workload": {"config": {"containers": spec.containers}}}),
                manager: PermanentManager::Direct,
            },
        )
    }

    /// A signed-in person with `role` in the service's project.
    fn person(&mut self, mark: u8, role: ProjectRole) -> (Actor, Uuid) {
        let project = self.service.collection.project().unwrap();
        let (actor, account) = put_person(&mut self.tx, mark, false);
        let (_, owner) = (self.owner, id(120));
        put_tenant(
            &mut self.tx,
            project,
            &[
                (owner, OrganisationRole::Owner, ProjectRole::Admin),
                (account, OrganisationRole::Member, role),
            ],
        );
        (actor, account)
    }

    fn key(&mut self, mark: u8, actions: Vec<KeyAction>) -> (Actor, Object) {
        let project = self.service.collection.project().unwrap();
        let key_id = id(20_000 + u128::from(mark));
        let verifier = verifier(mark);
        let created = self.send(
            self.owner,
            None,
            Mutation::CreateProjectKey {
                project,
                key_id,
                name: "laptop".into(),
                actions,
                verifier,
            },
        );
        assert!(
            matches!(created, Applied::Resource(Resource::ProjectKey(_))),
            "{created:?}"
        );
        (
            Actor::ProjectKey(verifier),
            obj(Collection::ProjectKeys { project }, key_id),
        )
    }
}

/// `published`, shown to the members and with its port open to clients.
fn open() -> Published {
    let mut base = published();
    base.show_app(base.route);
    let applied = base.set_clients(Some(true));
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    base
}

#[test]
fn a_port_is_closed_to_clients_until_it_says_otherwise() {
    let mut base = published();
    let owner = base.owner;
    let closed = Err(ErrorCode::ClientPortClosed);
    assert_eq!(base.target(owner, "http"), closed);
    base.set_clients(Some(true));
    assert_eq!(
        base.target(owner, "http"),
        Ok(ClientTarget {
            principal: ClientPrincipal::Account(id(120)),
            door: ClientDoor::Port(SERVICE_PORT),
            copies: base.works.to_vec(),
        })
    );
    // A port the service does not have is no different from a closed one.
    assert_eq!(base.target(owner, "https"), closed);
    base.set_clients(Some(false));
    assert_eq!(base.target(owner, "http"), closed);
}

#[test]
fn opening_a_port_keeps_the_running_copies() {
    let mut base = published();
    let before = base.row();
    base.set_clients(Some(true));
    let after = base.row();
    assert_eq!(after.generation, before.generation);
    assert_eq!(after.version, before.version + 1);
    assert_eq!(
        base.target(base.owner, "http").unwrap().copies,
        base.works.to_vec()
    );
    // The host sees the launch it already has.
    assert_eq!(
        crate::container_launch_digest(&after.spec, &images()),
        crate::container_launch_digest(&before.spec, &images())
    );
}

#[test]
fn only_people_and_keys_that_may_use_the_project_reach_the_port() {
    let mut base = open();
    let (member, member_account) = base.person(41, ProjectRole::Member);
    let allowed = base.target(member, "http").unwrap();
    assert_eq!(allowed.principal, ClientPrincipal::Account(member_account));
    assert_eq!(allowed.copies, base.works.to_vec());

    // The role that members had before may do what a member may.
    let (viewer, _) = base.person(42, ProjectRole::Viewer);
    assert_eq!(base.target(viewer, "http").unwrap().copies, base.works);

    let (outsider, _) = put_person(&mut base.tx, 43, false);
    assert_eq!(base.target(outsider, "http"), Err(ErrorCode::NotFound));

    let (key, object) = base.key(44, vec![KeyAction::ClientConnect]);
    assert_eq!(
        base.target(key, "http").unwrap().principal,
        ClientPrincipal::ProjectKey(object.id)
    );
    let (other, _) = base.key(
        45,
        vec![
            KeyAction::ProjectRead,
            KeyAction::EphemeralUse,
            KeyAction::PermanentWrite,
        ],
    );
    assert_eq!(base.target(other, "http"), Err(ErrorCode::NotFound));
    // A node carries the stream but may not start one.
    assert!(base.target(Actor::Node(HOST), "http").is_err());
}

/// A member learns nothing about a service that the project does not show them,
/// also not from which refusal they get.
#[test]
fn a_member_reaches_only_a_service_that_is_shown_to_them() {
    let mut base = published();
    let (member, _) = base.person(41, ProjectRole::Member);
    let (key, _) = base.key(44, vec![KeyAction::ClientConnect]);
    let hidden = Err(ErrorCode::NotFound);
    assert_eq!(base.target(member, "http"), hidden);
    base.set_clients(Some(true));
    assert_eq!(base.target(member, "http"), hidden);
    assert_eq!(base.target(member, "https"), hidden);
    // An admin and a key that an admin made do not need the tile.
    assert!(base.target(base.owner, "http").is_ok());
    assert!(base.target(key, "http").is_ok());

    base.show_app(base.route);
    assert_eq!(base.target(member, "http").unwrap().copies, base.works);

    let closed = Err(ErrorCode::ClientPortClosed);
    assert_eq!(base.target(member, "https"), closed);
    base.set_clients(Some(false));
    assert_eq!(base.target(member, "http"), closed);
    assert_eq!(base.target(base.owner, "http"), closed);
    base.set_clients(Some(true));
    assert_eq!(base.target(member, "http").unwrap().copies, base.works);

    // A connection asks again at every change, so hiding the app ends it.
    let hide = Mutation::HideApp {
        project: base.service.collection.project().unwrap(),
        service_id: base.service.id,
    };
    assert_eq!(base.send(base.owner, None, hide), Applied::Empty);
    assert_eq!(base.target(member, "http"), hidden);
}

#[test]
fn access_ends_with_the_membership_the_key_or_the_service() {
    let mut base = open();
    let project = base.service.collection.project().unwrap();
    let (member, account) = base.person(41, ProjectRole::Member);
    let (key, object) = base.key(44, vec![KeyAction::ClientConnect]);
    assert!(base.target(member, "http").is_ok());
    assert!(base.target(key, "http").is_ok());

    let owner = base.owner;
    let grant = obj(Collection::ProjectMembers { project }, account);
    let removed = base.send(owner, Some(1), Mutation::Delete { object: grant });
    assert!(!matches!(removed, Applied::Rejected(_)), "{removed:?}");
    assert_eq!(base.target(member, "http"), Err(ErrorCode::NotFound));

    base.send(owner, Some(1), Mutation::Delete { object });
    assert_eq!(base.target(key, "http"), Err(ErrorCode::Unauthenticated));

    assert!(base.target(owner, "http").is_ok());
    let version = base.row().version;
    let service = base.service;
    base.send(
        owner,
        Some(version),
        Mutation::DeletePermanent { object: service },
    );
    assert_eq!(base.target(owner, "http"), Err(ErrorCode::NotFound));
}

#[test]
fn only_healthy_copies_on_usable_hosts_are_offered() {
    let base = open();
    let owner = base.owner;
    let copies = |published: &Published| published.target(owner, "http").unwrap().copies;
    let [first, second] = base.works;

    let mut unhealthy = base.fork();
    report(&mut unhealthy.tx, first, 4, probe(false, 2));
    assert_eq!(copies(&unhealthy), [second]);

    let mut fenced = base.fork();
    fenced.fence(SECOND);
    assert_eq!(copies(&fenced), [first]);

    // Readiness that nobody renews lapses. The port stays open with nothing
    // behind it.
    let mut stale = base.fork();
    let until = deadline(&stale);
    let left = until - stale.now();
    stale.tick(left);
    assert_eq!(copies(&stale), []);
}

#[test]
fn a_stopped_service_offers_no_copy() {
    let mut base = published();
    let owner = base.owner;
    let service = base.service;
    let version = base.row().version;
    let stopped = base.send(
        owner,
        Some(version),
        Mutation::EditPermanent {
            object: service,
            patch: serde_json::json!({"workload": {"config": {"stopped": true}}}),
            manager: PermanentManager::Direct,
        },
    );
    assert!(matches!(stopped, Applied::Resource(_)), "{stopped:?}");
    // Opening the port meanwhile does not start it.
    let before = base.row();
    let opened = base.set_clients(Some(true));
    assert!(matches!(opened, Applied::Resource(_)), "{opened:?}");
    let after = base.row();
    assert_eq!(after.generation, before.generation);
    assert_eq!(after.conditions, before.conditions);
    assert_eq!(base.target(owner, "http").unwrap().copies, []);
}
