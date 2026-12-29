//! Priority levels decide which borrowed environment gets room first.

use super::*;
use crate::apply::mutation::levels as store;
use canaveral_domain_cluster::{
    GivesWay, LevelEdit, LevelId, LevelKind, PriorityLevels, PriorityLevelsEdit, Replaced,
    CRITICAL, HIGH, KEEP_ROOM_AFTER_SECONDS, LOW, NORMAL,
};

const START: Timestamp = 10;

fn at_level(level: LevelId, cost: u64) -> EphemeralSpec {
    EphemeralSpec {
        priority: 0,
        level: Some(level),
        queue_deadline: 50_000,
        ..spec(cost)
    }
}

fn numbered(priority: u8, cost: u64) -> EphemeralSpec {
    EphemeralSpec {
        priority,
        queue_deadline: 50_000,
        ..spec(cost)
    }
}

fn wait(
    tx: &mut MemoryTransaction,
    actor: Actor,
    number: u64,
    at: Timestamp,
    wanted: EphemeralSpec,
) {
    let submitted = submit(PROJECT, id(number.into()), wanted);
    state(
        send(tx, actor, number, at, submitted),
        EphemeralState::Waiting,
    );
}

/// Submits the way a version without levels logged it.
fn wait_by_number(tx: &mut MemoryTransaction, actor: Actor, number: u64, priority: u8) {
    let submitted = submit(PROJECT, id(number.into()), numbered(priority, 100));
    let mut entry = command(actor, number, None, submitted);
    entry.at = START;
    let Outcome::V1(outcome) =
        apply_under(tx, Command::V2(entry), CommandRules::OwnersBuild).unwrap();
    state(outcome, EphemeralState::Waiting);
}

fn drain(tx: &mut MemoryTransaction, owner: Actor, count: u64) -> Vec<Uuid> {
    let order = (0..count)
        .map(|turn| admit_and_clear(tx, owner, 1_000 + turn * 3).request_id)
        .collect();
    assert!(choose(tx, 20).is_none());
    order
}

/// Lets the clock tick from `at` on until the sweep went round the queue.
fn sweep_from(tx: &mut MemoryTransaction, at: Timestamp) -> Timestamp {
    let clock = Maintenance {
        at: at - 1,
        ..maintenance::clock(tx).unwrap()
    };
    tx.put(RecordKey::Maintenance, Record::Maintenance(clock))
        .unwrap();
    let last = at + 4;
    for now in at - 1..last {
        tick(tx, now, 1, now);
    }
    last
}

fn ids<const N: usize>(numbers: [u128; N]) -> Vec<Uuid> {
    numbers.map(id).into()
}

fn edit_of(levels: &PriorityLevels) -> PriorityLevelsEdit {
    PriorityLevelsEdit {
        levels: levels
            .levels
            .iter()
            .map(|level| LevelEdit {
                id: Some(level.id),
                name: level.name.clone(),
                gives_way: level.gives_way,
            })
            .collect(),
        defaults: levels.defaults.clone(),
        project_maximum: levels.project_maximum,
        replace: Vec::new(),
    }
}

fn set_levels(
    tx: &mut MemoryTransaction,
    actor: Actor,
    op: u64,
    version: Option<Version>,
    edit: PriorityLevelsEdit,
) -> Applied {
    run(
        tx,
        command(
            actor,
            op,
            version,
            Mutation::SetPriorityLevels {
                edit: Box::new(edit),
            },
        ),
    )
}

#[test]
fn the_highest_level_goes_first_and_on_one_level_the_longest_waiting() {
    let (mut tx, _, owner, _) = world();
    // A sandbox that names no level waits on Normal.
    for (number, level) in [
        (1, LOW),
        (2, NORMAL),
        (3, 0),
        (4, HIGH),
        (5, LOW),
        (6, HIGH),
    ] {
        wait(&mut tx, owner, number, START, at_level(level, 100));
    }
    assert_eq!(drain(&mut tx, owner, 6), ids([4, 6, 2, 3, 1, 5]));
    environment::check_invariants(&tx).unwrap();
}

#[test]
fn work_on_a_level_does_not_wait_for_ever_behind_smaller_work_on_it() {
    let (mut tx, _, owner, _) = world();
    // Two small ones run. The large one needs the whole machine.
    for number in [1, 2] {
        wait(&mut tx, owner, number, START, at_level(LOW, 100));
        admit_one(&mut tx, 100 + number, START);
    }
    wait(&mut tx, owner, 3, START + 1, at_level(LOW, 800));
    // At first a smaller one that fits may go first.
    wait(&mut tx, owner, 4, START + 2, at_level(LOW, 100));
    assert_eq!(choose(&tx, START + 2).unwrap().request_id, id(4));
    // From now on the machine is kept free for the one that waited longest,
    // though the small one still fits.
    let late = sweep_from(&mut tx, START + 1 + KEEP_ROOM_AFTER_SECONDS);
    assert_eq!(choose(&tx, late), None);
    // Work on a higher level may still use the machine.
    wait(&mut tx, owner, 5, late, at_level(NORMAL, 100));
    assert_eq!(choose(&tx, late).unwrap().request_id, id(5));
}

#[test]
fn no_machine_is_kept_free_for_work_that_apps_leave_no_room_for() {
    let (mut tx, _, owner, _) = world();
    let mut host = fixture_node(&tx, HOST);
    host.inventory.logical_cpus = 1;
    put_node(&mut tx, host);
    // Next to what runs for good, 700 is the most that can ever be free.
    let app = Mutation::Assign {
        node: HOST,
        expected_revision: ledger_revision(&tx),
        workload_id: id(700),
        request: PlacementRequest {
            resources: cpu(200),
            ..placement_request()
        },
        slot: None,
    };
    assert!(matches!(
        send(&mut tx, CONTROL_ACTOR, 1, START, app),
        Applied::Resource(Resource::Node(_))
    ));
    wait(&mut tx, owner, 2, START, at_level(LOW, 800));
    wait(&mut tx, owner, 3, START, at_level(LOW, 100));
    let late = sweep_from(&mut tx, START + KEEP_ROOM_AFTER_SECONDS);
    // The machine never empties enough, so the small one need not wait.
    assert_eq!(choose(&tx, late).unwrap().request_id, id(3));
}

#[test]
fn a_backlog_that_may_not_run_does_not_hide_work_that_waited_too_long() {
    let (mut tx, _, owner, account) = world();
    let crowd = project(98, 1);
    put_tenant(
        &mut tx,
        crowd,
        &[(account, OrganisationRole::Owner, ProjectRole::Admin)],
    );
    for number in 100..180 {
        let submitted = submit(crowd, id(number.into()), at_level(LOW, 100));
        state(
            send(&mut tx, owner, number, START, submitted),
            EphemeralState::Waiting,
        );
    }
    // Nothing of the crowd fits its organisation's limit any more.
    let mut policy = EphemeralPolicy::default();
    policy.held.resources = cpu(50);
    let scope = EphemeralScope::for_project(crowd)[0];
    let limit = Mutation::SetEphemeralPolicy { scope, policy };
    assert_eq!(
        send(&mut tx, owner, 1, START, limit),
        Applied::EphemeralPolicyChanged {
            waiting: 0,
            held: 0
        }
    );
    wait(&mut tx, owner, 2, START, at_level(LOW, 100));
    admit_one(&mut tx, 3, START);
    wait(&mut tx, owner, 4, START, at_level(LOW, 800));
    wait(&mut tx, owner, 5, START, at_level(LOW, 100));
    assert_eq!(choose(&tx, START).unwrap().request_id, id(5));
    let late = sweep_from(&mut tx, START + KEEP_ROOM_AFTER_SECONDS);
    // The machine is kept free for the large one, whatever is ahead of it.
    assert_eq!(choose(&tx, late), None);
}

#[test]
fn requests_with_a_number_keep_waiting_as_levels() {
    let (mut tx, _, owner, _) = world();
    for (number, priority) in [(1, 0), (2, 3), (3, 7), (4, 1), (5, 5)] {
        wait_by_number(&mut tx, owner, number, priority);
    }
    // An earlier version counted no classes.
    assert_eq!(environment::queue(&tx).unwrap().counted().0, None);
    wait(&mut tx, owner, 6, START, at_level(NORMAL, 100));
    wait(&mut tx, owner, 7, START, numbered(6, 100));
    let (from, counted) = environment::queue(&tx).unwrap().counted();
    assert_eq!((from, counted.values().sum::<u64>()), (Some(5), 2));
    // One that is cancelled was not counted, and the rest stays right.
    let cancel = Mutation::CancelEphemeral {
        project: PROJECT,
        request_id: id(2),
        generation: LIVE,
    };
    state(
        send(&mut tx, owner, 50, START, cancel),
        EphemeralState::Cancelled,
    );
    environment::check_invariants(&tx).unwrap();
    // 6 and 7 are High, 2 to 5 Normal, 0 and 1 Low.
    assert_eq!(drain(&mut tx, owner, 6), ids([3, 7, 5, 6, 1, 4]));
    assert_eq!(environment::queue(&tx).unwrap().counted().1.len(), 0);
    environment::check_invariants(&tx).unwrap();
}

#[test]
fn an_admission_follows_the_order_it_was_logged_under() {
    let (mut tx, _, owner, _) = world();
    // By number the 5 goes first. Both are Normal, so by level the older.
    wait_by_number(&mut tx, owner, 1, 3);
    wait_by_number(&mut tx, owner, 2, 5);
    let by_level = choose(&tx, START).unwrap();
    assert_eq!(by_level.request_id, id(1));
    let by_number = environment::choose(&tx, START, environment::Order::Numbers)
        .ok()
        .flatten()
        .unwrap();
    assert_eq!(by_number.request_id, id(2));
    let mut admit = |op, expected, rules| {
        let mut entry = command(
            CONTROL_ACTOR,
            op,
            None,
            Mutation::AdmitEphemeral {
                expected,
                lease_id: id(900 + u128::from(op)),
            },
        );
        entry.at = START;
        let Outcome::V1(outcome) = apply_under(&mut tx, Command::V2(entry), rules).unwrap();
        outcome
    };
    let changed = Applied::Rejected(ErrorCode::EphemeralAdmissionChanged);
    assert_eq!(admit(10, by_number, CommandRules::LevelOrder), changed);
    assert_eq!(admit(11, by_level, CommandRules::OwnersBuild), changed);
    state(
        admit(12, by_number, CommandRules::OwnersBuild),
        EphemeralState::Admitted,
    );
}

#[test]
fn a_project_chooses_levels_up_to_its_maximum() {
    let (mut tx, operator, owner, _) = world();
    let refused = Applied::Rejected(ErrorCode::PriorityLevelNotAllowed);
    let ask = |tx: &mut MemoryTransaction, number: u64, level| {
        let submitted = submit(PROJECT, id(number.into()), at_level(level, 100));
        send(tx, owner, number, START, submitted)
    };
    assert_eq!(ask(&mut tx, 1, CRITICAL), refused);
    assert_eq!(
        ask(&mut tx, 2, 99),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    state(ask(&mut tx, 3, NORMAL), EphemeralState::Waiting);
    state(ask(&mut tx, 4, HIGH), EphemeralState::Waiting);
    let maximum = |maximum| Mutation::SetProjectPriorityMaximum {
        project: PROJECT,
        maximum,
    };
    assert_eq!(
        send(&mut tx, owner, 5, START, maximum(Some(CRITICAL))),
        Applied::Rejected(ErrorCode::NotFound)
    );
    let unknown = Mutation::SetProjectPriorityMaximum {
        project: project(98, 1),
        maximum: Some(NORMAL),
    };
    assert_eq!(
        send(&mut tx, operator, 10, START, unknown),
        Applied::Rejected(ErrorCode::NotFound)
    );
    // A lower maximum also holds for what waits already.
    assert_eq!(
        send(&mut tx, operator, 6, START, maximum(Some(NORMAL))),
        Applied::Empty
    );
    assert_eq!(ask(&mut tx, 7, HIGH), refused);
    assert_eq!(choose(&tx, START).unwrap().request_id, id(3));
    assert_eq!(
        send(&mut tx, operator, 8, START, maximum(Some(CRITICAL))),
        Applied::Empty
    );
    state(ask(&mut tx, 9, CRITICAL), EphemeralState::Waiting);
    assert_eq!(drain(&mut tx, owner, 3), ids([9, 4, 3]));
}

#[test]
fn an_operator_changes_the_levels_and_nothing_that_waits_is_lost() {
    let (mut tx, operator, owner, _) = world();
    for (number, level) in [(1, LOW), (2, NORMAL), (3, HIGH), (4, 0)] {
        wait(&mut tx, owner, number, START, at_level(level, 100));
    }
    let shipped = store::levels(&tx).unwrap();
    // Low moves to the top, and High takes over from Normal.
    let mut wanted = edit_of(&shipped);
    let low = wanted.levels.pop().unwrap();
    wanted.levels.pop();
    wanted.levels.insert(0, low);
    wanted.replace.push(Replaced {
        id: NORMAL,
        by: HIGH,
    });
    for level in wanted.defaults.values_mut() {
        if *level == NORMAL {
            *level = HIGH;
        }
    }
    for (op, actor, version, code) in [
        (20, owner, Some(1), ErrorCode::NotFound),
        (21, operator, None, ErrorCode::PreconditionRequired),
        (22, operator, Some(2), ErrorCode::VersionConflict),
    ] {
        assert_eq!(
            set_levels(&mut tx, actor, op, version, wanted.clone()),
            Applied::Rejected(code)
        );
    }
    let Applied::Resource(Resource::PriorityLevels(changed)) =
        set_levels(&mut tx, operator, 23, Some(1), wanted)
    else {
        panic!("levels were not changed");
    };
    assert_eq!(changed.version, 2);
    assert_eq!(changed.defaults[&LevelKind::Sandbox], HIGH);
    assert_eq!(changed.levels[0].gives_way, GivesWay::Unload);
    // The project may choose up to High, so Low counts as High for it now.
    assert_eq!(drain(&mut tx, owner, 4), ids([1, 2, 3, 4]));
    environment::check_invariants(&tx).unwrap();
}

/// A sandbox with this image, on this level, with the room of this many.
fn offered(level: LevelId, image: &str, count: u64) -> EphemeralSpec {
    EphemeralSpec {
        resources: amounts(SANDBOX.map(|amount| amount * count)),
        priority: 0,
        queue_deadline: 50_000,
        level: Some(level),
        ..sandbox(image)
    }
}

/// What the scheduler admits next when the host offers these images.
fn next_of(tx: &MemoryTransaction, at: Timestamp, images: &[&str]) -> Option<Uuid> {
    let two = EphemeralOffer {
        largest: amounts(SANDBOX.map(|amount| amount * 2)),
        ..offer(HOST, images)
    };
    let query = Query {
        actor: CONTROL_ACTOR,
        at,
        kind: QueryKind::PlanOfferedEphemeral(vec![two]),
    };
    let View::EphemeralAdmission(next) = read_view(tx, query).unwrap().unwrap().value else {
        panic!("not an admission");
    };
    next.map(|next| next.request_id)
}

/// The scheduler plans from what the nodes offer. Levels count there too, and
/// a request that no node offers holds nothing up, whatever its level.
#[test]
fn offered_work_goes_by_level() {
    let (mut tx, owner) = sandbox_world(1);
    wait(&mut tx, owner, 1, START, offered(LOW, "low:1", 1));
    wait(&mut tx, owner, 2, START, offered(HIGH, "high:1", 1));
    wait(&mut tx, owner, 3, START, offered(LOW, "both:1", 1));
    wait(&mut tx, owner, 4, START, offered(HIGH, "both:1", 1));
    assert_eq!(next_of(&tx, START, &["low:1", "high:1"]), Some(id(2)));
    assert_eq!(next_of(&tx, START, &["low:1", "both:1"]), Some(id(4)));
    assert_eq!(next_of(&tx, START, &["low:1"]), Some(id(1)));
    assert_eq!(next_of(&tx, START, &["other:1"]), None);
}

/// A machine is kept free for a request that waited too long, but only when
/// that machine offers to run it.
#[test]
fn a_machine_is_kept_free_only_for_work_it_offers() {
    let (mut tx, owner) = sandbox_world(2);
    wait(&mut tx, owner, 1, START, offered(LOW, "small:1", 1));
    admit_one(&mut tx, 100, START);
    wait(&mut tx, owner, 2, START, offered(LOW, "large:1", 2));
    wait(&mut tx, owner, 3, START + 1, offered(LOW, "small:1", 1));
    let both = ["small:1", "large:1"];
    assert_eq!(next_of(&tx, START + 1, &both), Some(id(3)));
    let late = sweep_from(&mut tx, START + 1 + KEEP_ROOM_AFTER_SECONDS);
    assert_eq!(next_of(&tx, late, &both), None);
    assert_eq!(next_of(&tx, late, &["small:1"]), Some(id(3)));
}

/// The nodes' offers are not in the log, so the sweep cannot know that no
/// machine runs a request. It must not cost another tenant its turn.
#[test]
fn work_that_no_machine_offers_does_not_take_the_place_of_other_work() {
    let (mut tx, owner) = sandbox_world(2);
    let (stranger, account) = put_person(&mut tx, 21, false);
    let elsewhere = project(98, 1);
    let admin = [(account, OrganisationRole::Owner, ProjectRole::Admin)];
    put_tenant(&mut tx, elsewhere, &admin);
    wait(&mut tx, owner, 1, START, offered(LOW, "small:1", 1));
    admit_one(&mut tx, 100, START);
    // This one is ahead of all others, and on a higher level.
    let nowhere = submit(elsewhere, id(2), offered(NORMAL, "nowhere:1", 2));
    state(
        send(&mut tx, stranger, 2, START, nowhere),
        EphemeralState::Waiting,
    );
    wait(&mut tx, owner, 3, START, offered(LOW, "large:1", 2));
    wait(&mut tx, owner, 4, START, offered(LOW, "small:1", 1));
    let both = ["small:1", "large:1"];
    assert_eq!(next_of(&tx, START, &both), Some(id(4)));
    let late = sweep_from(&mut tx, START + KEEP_ROOM_AFTER_SECONDS);
    // The machine is kept free for the large one now.
    assert_eq!(next_of(&tx, late, &both), None);
}

#[test]
fn one_organisation_does_not_fill_the_places_for_work_that_waited_too_long() {
    let (mut tx, _, owner, _) = world();
    let (stranger, account) = put_person(&mut tx, 21, false);
    let admin = [(account, OrganisationRole::Owner, ProjectRole::Admin)];
    // Ten projects of one organisation, each with two requests.
    for child in 0..10 {
        let project = project(98, child + 1);
        put_tenant(&mut tx, project, &admin);
        for number in [child * 2 + 10, child * 2 + 11] {
            let submitted = submit(project, id(number), at_level(NORMAL, 100));
            state(
                send(&mut tx, stranger, number as u64, START, submitted),
                EphemeralState::Waiting,
            );
        }
    }
    let Applied::Resource(Resource::Ephemeral(last)) = send(
        &mut tx,
        owner,
        50,
        START,
        submit(PROJECT, id(50), at_level(LOW, 100)),
    ) else {
        panic!("the request was not queued");
    };
    let late = sweep_from(&mut tx, START + KEEP_ROOM_AFTER_SECONDS);
    let queue = environment::queue(&tx).unwrap();
    let kept = queue.kept_for();
    assert_eq!(kept.len(), 8);
    assert!(kept.contains(&last.sequence), "{kept:?}");
    let projects: BTreeSet<_> = kept
        .iter()
        .map(|sequence| {
            let key = obj(Collection::EphemeralWaiting, id((*sequence).into()));
            match tx.get(&RecordKey::Subject(Subject::Object(key))).unwrap() {
                Some(Record::Resource(Resource::Ephemeral(value))) => value.project,
                other => panic!("{other:?}"),
            }
        })
        .collect();
    assert_eq!(projects.len(), kept.len());
    // The first in line is still the one on the highest level.
    assert_eq!(choose(&tx, late).unwrap().request_id, id(10));
}
