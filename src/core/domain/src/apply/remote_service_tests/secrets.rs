//! Who receives the secrets of a service, for which start and in which
//! revision, and what stays on record about it.

use super::*;
use crate::persistence::check_snapshot_row;

const KEY: SecretsKeyId = SecretsKeyId([9; 32]);

fn sealed(fill: u8) -> SealedSecret {
    let length = SealedSecret::HEADER_BYTES + SECRET_PADDING_BYTES + SealedSecret::TAG_BYTES;
    let mut bytes = vec![fill; length];
    bytes[0] = SealedSecret::FORMAT;
    bytes[1..=SealedSecret::KEY_ID_BYTES].copy_from_slice(&KEY.0);
    SealedSecret::new(bytes).unwrap()
}

/// A service whose first container names both secrets and whose second names
/// one, offered to the host and accepted by it.
struct Start {
    tx: MemoryTransaction,
    owner: Actor,
    service: Object,
    secrets: [Object; 2],
    work: PermanentWork,
    seq: u64,
}

impl Start {
    /// Everything that comes before a host is chosen.
    fn unplaced() -> (MemoryTransaction, Actor, Object, [Object; 2]) {
        let (mut tx, service, owner, mut desired) = fixture_with_hosts(&[HOST, SECOND], 1, None);
        let project = service.collection.project().unwrap();
        let mut register = command(owner, 0, None, Mutation::RegisterSecretsKey { key_id: KEY });
        (register.actor, register.operation) = (Actor::Internal, None);
        assert_eq!(run(&mut tx, register), Applied::Empty);
        let secrets = [id(1_501), id(1_502)].map(|id| secret_object(project, id));
        for (seq, (object, name)) in (30..).zip(secrets.into_iter().zip(["one", "two"])) {
            let create = Mutation::CreateSecret {
                object,
                name: name.into(),
                sealed: sealed(1),
            };
            assert!(matches!(
                run(&mut tx, command(owner, seq, None, create)),
                Applied::Resource(Resource::Secret(_))
            ));
        }
        let PermanentConfig::Service(spec) = &mut desired.workload else {
            panic!("not a service");
        };
        let refer = |object: Object| SecretRef { id: object.id }.into();
        spec.containers[0].secrets = secrets.map(refer).into();
        spec.containers[1].secrets = vec![refer(secrets[1])];
        let edit = Mutation::EditPermanent {
            object: service,
            manager: PermanentManager::Direct,
            patch: serde_json::to_value(&desired).unwrap(),
        };
        let version = permanent::row(&tx, service).ok().unwrap().version;
        resource_reply(run(&mut tx, command(owner, 40, Some(version), edit)));
        let resolve = RemotePlacement::ResolveImages {
            object: service,
            generation: 2,
            images: Some(images()),
            failure: None,
        };
        resource_reply(remote(&mut tx, CONTROL, resolve));
        for host in [HOST, SECOND] {
            attest(&mut tx, host);
        }
        (tx, owner, service, secrets)
    }

    fn new() -> Self {
        let (mut tx, owner, service, secrets) = Self::unplaced();
        report_features(&mut tx, HOST, &SERVICE_FEATURES);
        assert_eq!(reserve_replica(&mut tx, service, 0), HOST);
        let offer = RemotePlacement::Offer {
            object: service,
            replica: 0,
            generation: 2,
            node: HOST,
        };
        let Applied::PermanentPermit(permit) = remote(&mut tx, CONTROL, offer) else {
            panic!("no permit");
        };
        let work = PermanentWork {
            object: service,
            replica: 0,
            permit,
        };
        Self {
            tx,
            owner,
            service,
            secrets,
            work,
            seq: 50,
        }
    }

    fn report(&mut self, sequence: Version, result: RemoteResult) {
        let progress = RemoteProgress {
            work: self.work,
            sequence,
            result,
        };
        let report = RemotePlacement::Report {
            progress,
            enrolment_key: HOST_KEY.into(),
        };
        let applied = remote(&mut self.tx, CONTROL, report);
        assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
    }

    fn deliver(&mut self, work: PermanentWork, enrolment_key: &str) -> Applied {
        let deliver = RemotePlacement::DeliverSecrets {
            work,
            enrolment_key: enrolment_key.into(),
        };
        remote(&mut self.tx, CONTROL, deliver)
    }

    fn read(&self, actor: Actor, container: u16) -> Result<ServiceSecrets, ErrorCode> {
        let query = QueryKind::ServiceSecrets {
            work: self.work,
            container,
            enrolment_key: HOST_KEY.into(),
        };
        read_as(&self.tx, actor, query).map(|view| match view {
            View::ServiceSecrets(delivery) => *delivery,
            view => panic!("expected secrets, got {view:?}"),
        })
    }

    fn send(&mut self, version: Option<Version>, mutation: Mutation) -> Applied {
        self.seq += 1;
        run(
            &mut self.tx,
            command(self.owner, self.seq, version, mutation),
        )
    }

    fn replace(&mut self, object: Object, revision: Version, fill: u8) {
        let replace = Mutation::ReplaceSecret {
            object,
            revision,
            sealed: sealed(fill),
        };
        assert!(matches!(
            self.send(Some(revision - 1), replace),
            Applied::Resource(Resource::Secret(_))
        ));
    }

    fn received(&self, object: Object) -> Option<Record> {
        self.tx.get(&RecordKey::SecretDeliveries(object)).unwrap()
    }
}

fn received(by_incarnation: BTreeMap<u64, Version>) -> Record {
    Record::SecretDeliveries([(HOST.node_id, by_incarnation)].into())
}

fn on_record(revision: Version) -> Option<Record> {
    Some(received([(HOST.incarnation, revision)].into()))
}

const REFUSED: ErrorCode = ErrorCode::PermanentReportAuthority;

#[test]
fn a_start_gets_the_current_values_after_they_are_on_record() {
    let mut start = Start::new();
    let host = Actor::Node(HOST);
    let [one, two] = start.secrets;
    let work = start.work;
    // Offered is not accepted.
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Rejected(REFUSED));
    start.report(1, RemoteResult::Accepted);
    assert_eq!(start.read(host, 0), Err(ErrorCode::PermanentReportStale));

    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    let first = start.read(host, 0).unwrap();
    // Its executor queues the start and cannot say more yet.
    start.report(2, RemoteResult::Unknown);
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    assert_eq!(start.read(host, 0).unwrap(), first);
    let second = start.read(host, 1).unwrap();
    assert_eq!(first.revisions, [(one.id, 1), (two.id, 1)].into());
    assert_eq!(second.revisions, first.revisions);
    let names = |delivery: &ServiceSecrets| -> Vec<_> {
        delivery
            .values
            .iter()
            .map(|value| value.name.clone())
            .collect()
    };
    assert_eq!(names(&first), ["one", "two"]);
    // A container never learns what only another one names.
    assert_eq!(names(&second), ["two"]);
    assert_eq!(start.read(host, 2), Err(ErrorCode::InvalidRequest));

    // Replaced between two containers: nothing more until the whole start is
    // on record with the new revision.
    start.replace(two, 2, 7);
    for container in [0, 1] {
        assert_eq!(
            start.read(host, container),
            Err(ErrorCode::PermanentReportStale)
        );
    }
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    assert_eq!(
        (start.received(one), start.received(two)),
        (on_record(1), on_record(2))
    );
    let again = start.read(host, 1).unwrap();
    assert_eq!(again.revisions, [(one.id, 1), (two.id, 2)].into());
    assert_eq!(again.values[0].sealed, sealed(7));

    // Asking again writes nothing.
    let bounds = start.tx.change_bounds().unwrap().1;
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    assert_eq!(start.tx.change_bounds().unwrap().1, bounds);
}

#[test]
fn only_the_host_of_a_start_that_has_not_run_gets_its_secrets() {
    let mut start = Start::new();
    let work = start.work;
    start.report(1, RemoteResult::Accepted);
    assert_eq!(
        start.deliver(work, "another key"),
        Applied::Rejected(REFUSED)
    );
    let mut stolen = work;
    stolen.permit.node = SECOND;
    assert_eq!(start.deliver(stolen, HOST_KEY), Applied::Rejected(REFUSED));
    stolen = work;
    stolen.permit.id += 1;
    assert_eq!(start.deliver(stolen, HOST_KEY), Applied::Rejected(REFUSED));
    assert!(
        start
            .secrets
            .iter()
            .all(|&secret| start.received(secret).is_none())
    );

    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    for actor in [Actor::Node(SECOND), Actor::Internal, start.owner] {
        assert_eq!(start.read(actor, 0), Err(REFUSED), "{actor:?}");
    }
    assert!(start.read(Actor::Node(HOST), 0).is_ok());

    start.report(2, RemoteResult::Unknown);
    assert!(start.read(Actor::Node(HOST), 0).is_ok());

    // A host that loses sight of a start that ran gets nothing more for it.
    for (sequence, result) in [(3, RemoteResult::Started), (4, RemoteResult::Unknown)] {
        start.report(sequence, result);
        assert_eq!(start.deliver(work, HOST_KEY), Applied::Rejected(REFUSED));
        assert_eq!(start.read(Actor::Node(HOST), 0), Err(REFUSED));
    }
}

/// A drain that begins during a start does not take its secrets away, or the
/// copy would fail while its host still keeps it. Once control told the copy
/// to leave, it gets nothing more.
#[test]
fn a_draining_host_gets_the_secrets_of_a_start_until_the_copy_must_leave() {
    let mut start = Start::new();
    let work = start.work;
    start.report(1, RemoteResult::Accepted);
    report_features(&mut start.tx, SECOND, &SERVICE_FEATURES);
    let mut node = fixture_node(&start.tx, HOST);
    node.cluster.placement.draining = true;
    put_node(&mut start.tx, node);
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    assert!(start.read(Actor::Node(HOST), 0).is_ok());

    // The step that tells a copy to leave, without the extra copy before it.
    let held = WithdrawnSlot {
        node: HOST,
        revision: work.permit.reservation_revision.unwrap(),
    };
    let moves = ServiceMoves {
        withdrawn: [(0, held)].into(),
        ..ServiceMoves::default()
    };
    let key = RecordKey::ServiceMoves(start.service);
    start.tx.put(key, Record::ServiceMoves(moves)).unwrap();
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Rejected(REFUSED));
    assert_eq!(start.read(Actor::Node(HOST), 0), Err(REFUSED));
}

#[test]
fn what_a_host_received_outlives_the_service_until_the_secret_goes() {
    let mut start = Start::new();
    let work = start.work;
    let [one, two] = start.secrets;
    start.report(1, RemoteResult::Accepted);
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    start.report(2, RemoteResult::Started);

    let version = permanent::row(&start.tx, start.service)
        .ok()
        .unwrap()
        .version;
    let delete = Mutation::DeletePermanent {
        object: start.service,
    };
    start.send(Some(version), delete);
    start.report(3, RemoteResult::Absent);
    stop::drive(&mut start.tx, start.service);
    assert!(permanent::row(&start.tx, start.service).is_err());
    assert_eq!(
        (start.received(one), start.received(two)),
        (on_record(1), on_record(1))
    );

    let delete = Mutation::DeleteSecret { object: one };
    assert_eq!(start.send(Some(1), delete), Applied::Empty);
    assert_eq!(
        (start.received(one), start.received(two)),
        (None, on_record(1))
    );
}

/// Reading a secret names the machines that took its current value with them,
/// to whoever may read it, until somebody stores a new one.
#[test]
fn a_secret_says_which_lost_machine_has_its_current_value() {
    fn left_on(start: &Start, object: Object) -> Vec<Uuid> {
        let get = QueryKind::Get(Subject::Object(object));
        let Ok(View::Resource(Resource::Secret(shown))) = read_as(&start.tx, start.owner, get)
        else {
            panic!("no secret");
        };
        let list = QueryKind::List {
            collection: object.collection,
            after: None,
            limit: 10,
        };
        let Ok(View::Page(page)) = read_as(&start.tx, start.owner, list) else {
            panic!("no page");
        };
        assert!(page.items.contains(&Resource::Secret(shown.clone())));
        shown.left_on
    }
    fn change(start: &mut Start, change: impl FnOnce(&mut Node)) {
        let object = obj(Collection::Nodes, HOST.node_id);
        let mut node = fixture_node(&start.tx, HOST);
        change(&mut node);
        start
            .tx
            .put(
                RecordKey::Subject(Subject::Object(object)),
                Record::Resource(Resource::Node(node)),
            )
            .unwrap();
    }

    let mut start = Start::new();
    let work = start.work;
    let [one, two] = start.secrets;
    start.report(1, RemoteResult::Accepted);
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    // A machine in use is no reason to replace anything.
    assert!(left_on(&start, one).is_empty());

    change(&mut start, |node| node.cluster.placement.fenced = true);
    assert_eq!(left_on(&start, one), [HOST.node_id]);
    change(&mut start, |node| node.cluster.placement.fenced = false);
    assert!(left_on(&start, one).is_empty());

    change(&mut start, |node| node.cluster.state = NodeState::Removed);
    assert_eq!(left_on(&start, one), [HOST.node_id]);
    // Another machine under the same ID does not bring the first one back.
    change(&mut start, |node| {
        node.cluster.state = NodeState::Active;
        node.cluster.incarnation += 1;
    });
    assert_eq!(left_on(&start, one), [HOST.node_id]);
    start.replace(one, 2, 7);
    assert!(left_on(&start, one).is_empty());
    assert_eq!(left_on(&start, two), [HOST.node_id]);

    // It is worked out for the reader and never part of the record.
    let key = RecordKey::Subject(Subject::Object(two));
    let Some(Record::Resource(Resource::Secret(mut stored))) = start.tx.get(&key).unwrap() else {
        panic!("no record");
    };
    assert!(stored.left_on.is_empty());
    stored.left_on.push(HOST.node_id);
    let row = Record::Resource(Resource::Secret(stored));
    assert!(check_snapshot_row(&key, &row, Uuid::nil()).is_err());
}

/// A snapshot takes the record along, and only a sound one.
#[test]
fn a_snapshot_keeps_what_a_host_received() {
    let mut start = Start::new();
    let work = start.work;
    let [object, _] = start.secrets;
    start.report(1, RemoteResult::Accepted);
    assert_eq!(start.deliver(work, HOST_KEY), Applied::Empty);
    let key = RecordKey::SecretDeliveries(object);
    let check = |record: &Record| check_snapshot_row(&key, record, Uuid::nil());
    assert!(check(&start.received(object).unwrap()).is_ok());
    for record in [
        Record::SecretDeliveries([].into()),
        Record::SecretDeliveries([(Uuid::nil(), [(1, 1)].into())].into()),
        received([].into()),
        received([(0, 1)].into()),
        received([(1, 0)].into()),
    ] {
        assert!(check(&record).is_err());
    }
}

/// The machine that was removed still has the value, whoever joins under its
/// ID afterwards.
#[test]
fn a_machine_that_joins_again_does_not_hide_what_the_old_one_received() {
    let mut start = Start::new();
    let [one, two] = start.secrets;
    start.report(1, RemoteResult::Accepted);
    for secret in [one, two] {
        let earlier = Record::SecretDeliveries([(HOST.node_id, [(9, 1)].into())].into());
        let key = RecordKey::SecretDeliveries(secret);
        start.tx.put(key, earlier).unwrap();
    }
    start.replace(two, 2, 7);
    assert_eq!(
        start.read(Actor::Node(HOST), 0),
        Err(ErrorCode::PermanentReportStale)
    );
    assert_eq!(start.deliver(start.work, HOST_KEY), Applied::Empty);
    // The first value is still in use, so both count. The second was replaced.
    assert_eq!(
        (start.received(one), start.received(two)),
        (
            Some(received([(HOST.incarnation, 1), (9, 1)].into())),
            on_record(2)
        )
    );
}

/// Apply a command of control the way the log does: always under the same
/// rules, so only the command itself says that hosts deliver secrets.
fn logged(tx: &mut MemoryTransaction, action: &RemotePlacement, secret_files: bool) -> Applied {
    let entry = Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation: Mutation::RemotePlacement {
            controller: CONTROL,
            time: SAMPLE,
            action: Box::new(action.clone()),
            secret_files,
            service_steps: false,
        },
    });
    let Outcome::V1(applied) = apply_under(tx, entry, CommandRules::OwnersBuild).unwrap();
    applied
}

/// The reservation control asks for in this state, and the offer after it.
fn asked_by_control(tx: &MemoryTransaction, service: Object) -> (NodeActor, [RemotePlacement; 2]) {
    let View::ServicePlacement {
        decision:
            PlacementDecision::Place {
                node,
                expected_revision,
                ..
            },
        ..
    } = placement(tx, service, 0)
    else {
        panic!("no placement");
    };
    let reserve = RemotePlacement::Reserve {
        object: service,
        replica: 0,
        generation: 2,
        node,
        ledger_revision: expected_revision,
    };
    let offer = RemotePlacement::Offer {
        object: service,
        replica: 0,
        generation: 2,
        node,
    };
    (node, [reserve, offer])
}

/// Apply asks the same of a host as control did when it chose one. Otherwise
/// it prefers a host that cannot deliver, and refuses the right one for ever.
#[test]
fn a_service_with_secrets_is_placed_beside_a_host_that_cannot_deliver_them() {
    let (mut tx, _, service, _) = Start::unplaced();
    report_features(&mut tx, SECOND, &SERVICE_FEATURES);
    let (node, [reserve, offer]) = asked_by_control(&tx, service);
    assert_eq!(node, SECOND);
    assert_eq!(
        logged(&mut tx.clone(), &reserve, false),
        Applied::Rejected(ErrorCode::NoEligibleNode)
    );
    let reserved = logged(&mut tx, &reserve, true);
    assert!(!matches!(reserved, Applied::Rejected(_)), "{reserved:?}");
    assert!(matches!(
        logged(&mut tx, &offer, true),
        Applied::PermanentPermit(_)
    ));
}

/// Before hosts delivered secrets, control placed such a service on any host.
/// A control node that replays that entry later has to give the same answer.
#[test]
fn an_entry_logged_before_secrets_were_delivered_keeps_its_placement() {
    let (mut tx, _, service, _) = Start::unplaced();
    let mut able = tx.clone();
    report_features(&mut able, HOST, &SERVICE_FEATURES);
    let (node, [reserve, offer]) = asked_by_control(&able, service);
    assert_eq!(node, HOST);
    assert_eq!(
        logged(&mut tx.clone(), &reserve, true),
        Applied::Rejected(ErrorCode::NoEligibleNode)
    );
    let reserved = logged(&mut tx, &reserve, false);
    assert!(!matches!(reserved, Applied::Rejected(_)), "{reserved:?}");
    assert_eq!(
        logged(&mut tx.clone(), &offer, true),
        Applied::Rejected(REFUSED)
    );
    assert!(matches!(
        logged(&mut tx, &offer, false),
        Applied::PermanentPermit(_)
    ));
}
