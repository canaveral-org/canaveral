use super::*;
use std::cell::Cell;
use std::num::NonZeroU64;
use std::rc::Rc;

const START: u64 = 1_000;
const DEADLINE: u64 = 90_000_000_000;

/// A group with a number of processes that each look can take one from.
#[derive(Clone, Default)]
struct Fake {
    processes: Rc<Cell<usize>>,
    contained: Rc<Cell<usize>>,
    removed: Rc<Cell<bool>>,
}

impl Group for Fake {
    fn contain(&self) -> Containment {
        if self.removed.get() {
            return Containment::Gone;
        }
        self.contained.set(self.contained.get() + 1);
        match self.processes.get() {
            0 => Containment::Stopped,
            left => {
                self.processes.set(left - 1);
                Containment::Stopping
            }
        }
    }
}

fn registration(name: &str) -> Registration {
    let id = |value| Uuid::from_u128(value).try_into().unwrap();
    Registration {
        group: name.into(),
        inode: 7,
        deadline: DEADLINE,
        execution: Execution {
            organisation: id(1),
            workload: id(2),
            generation: NonZeroU64::MIN,
            slot: 0,
            node_incarnation: NonZeroU64::MIN,
            permit: id(3),
        },
        generation: Uuid::from_u128(4),
        service: Uuid::from_u128(5),
        launch: [6; 32],
    }
}

struct Keeper {
    registry: Registry<Fake>,
    now: u64,
}

impl Keeper {
    fn new() -> Self {
        Self {
            registry: Registry::new(START),
            now: START,
        }
    }

    fn call(&mut self, call: Call) -> Answer {
        self.registry
            .answer(call, Uuid::nil(), self.now, |_| Some(Fake::default()))
    }

    fn open(&mut self) -> u64 {
        match self.call(Call::Open) {
            Answer::Opened { session } => session,
            answer => panic!("{answer:?}"),
        }
    }

    fn register(&mut self, session: u64, registration: Registration) -> Answer {
        self.call(Call::Register {
            session,
            registration: Box::new(registration),
            note: String::new(),
        })
    }

    fn renew(&mut self, session: u64, group: &str, deadline: u64) -> Answer {
        self.call(Call::Renew {
            session,
            group: group.into(),
            deadline,
        })
    }

    fn adopt(&mut self, session: u64, group: &str) -> Answer {
        self.call(Call::Adopt {
            session,
            group: group.into(),
        })
    }

    fn end(&mut self, session: u64, group: &str) -> Answer {
        self.call(Call::End {
            session,
            group: group.into(),
        })
    }

    fn entries(&mut self) -> Vec<Entry> {
        match self.call(Call::List) {
            Answer::Listed { entries, .. } => entries,
            answer => panic!("{answer:?}"),
        }
    }

    /// Hold a replica in a group of its own.
    fn hold(&mut self, session: u64, name: &str, processes: usize) -> Fake {
        let group = Fake::default();
        group.processes.set(processes);
        let found = group.clone();
        let answer = self.registry.answer(
            Call::Register {
                session,
                registration: Box::new(registration(name)),
                note: String::new(),
            },
            Uuid::nil(),
            self.now,
            |_| Some(found),
        );
        assert!(matches!(answer, Answer::Held(_)), "{answer:?}");
        group
    }
}

fn deadline(answer: Answer) -> u64 {
    match answer {
        Answer::Held(entry) => entry.registration.deadline,
        answer => panic!("{answer:?}"),
    }
}

#[test]
fn a_replica_is_stopped_from_its_deadline_until_its_group_is_gone() {
    let mut keeper = Keeper::new();
    let session = keeper.open();
    let group = keeper.hold(session, "a", 2);
    let passed = Cell::new(0);
    let enforce = |keeper: &mut Keeper, now| {
        keeper
            .registry
            .enforce(now, |_| passed.set(passed.get() + 1))
    };

    assert_eq!(enforce(&mut keeper, DEADLINE - 1), Some(DEADLINE));
    assert_eq!(group.contained.get(), 0);
    let mut now = DEADLINE;
    for _ in 0..2 {
        assert_eq!(enforce(&mut keeper, now), Some(now + CHECK_STOPPING));
        now += CHECK_STOPPING;
    }
    // Empty, but the group remains and could still get a process.
    assert_eq!(enforce(&mut keeper, now), Some(now + CHECK_STOPPED));
    group.processes.set(1);
    now += CHECK_STOPPED;
    assert_eq!(enforce(&mut keeper, now), Some(now + CHECK_STOPPING));
    group.removed.set(true);
    assert_eq!(enforce(&mut keeper, now), None);
    assert_eq!(passed.get(), 1, "one report for one deadline");

    // Its executor ended and removed this one in time.
    keeper.hold(session, "b", 0).removed.set(true);
    assert_eq!(enforce(&mut keeper, DEADLINE), None);
    assert_eq!(passed.get(), 1);
}

#[test]
fn only_a_later_deadline_that_comes_in_time_counts() {
    let mut keeper = Keeper::new();
    let session = keeper.open();
    keeper.hold(session, "a", 1);
    keeper.now = DEADLINE - 1;
    let later = DEADLINE + 5;
    assert_eq!(deadline(keeper.renew(session, "a", later)), later);
    assert_eq!(deadline(keeper.renew(session, "a", later)), later);
    assert_eq!(
        keeper.renew(session, "a", later - 1),
        Answer::Refused(Refusal::EarlierDeadline)
    );
    keeper.now = later;
    assert_eq!(
        keeper.renew(session, "a", later + 100),
        Answer::Refused(Refusal::Expired)
    );
    // A clock that jumps back does not bring it back.
    keeper.now = START;
    assert_eq!(
        keeper.renew(session, "a", later + 100),
        Answer::Refused(Refusal::Expired)
    );
    assert_eq!(keeper.entries()[0].state, State::Stopping);
}

#[test]
fn the_earliest_deadline_decides_when_to_look_again() {
    let mut keeper = Keeper::new();
    let session = keeper.open();
    keeper.hold(session, "a", 1);
    keeper.hold(session, "b", 1);
    keeper.renew(session, "a", DEADLINE + 10);
    assert_eq!(keeper.registry.enforce(START, |_| ()), Some(DEADLINE));
    keeper.renew(session, "b", DEADLINE + 20);
    assert_eq!(keeper.registry.enforce(START, |_| ()), Some(DEADLINE + 10));
}

#[test]
fn an_ended_replica_is_stopped_at_once_and_never_renewed() {
    let mut keeper = Keeper::new();
    let session = keeper.open();
    let group = keeper.hold(session, "a", 1);
    keeper.hold(session, "b", 1);
    assert!(matches!(keeper.end(session, "a"), Answer::Held(_)));
    assert_eq!(
        keeper.renew(session, "a", DEADLINE + 1),
        Answer::Refused(Refusal::Expired)
    );
    let next = keeper
        .registry
        .enforce(START, |_| panic!("no deadline passed"));
    assert_eq!(next, Some(START + CHECK_STOPPING));
    assert_eq!(group.contained.get(), 1);
    let states: Vec<_> = keeper.entries().iter().map(|entry| entry.state).collect();
    assert_eq!(states, [State::Stopping, State::Running]);
}

#[test]
fn a_replica_has_one_holder_and_a_later_executor_takes_it_over() {
    let mut keeper = Keeper::new();
    let old = keeper.open();
    keeper.hold(old, "a", 1);
    let new = keeper.open();
    assert!(new > old);
    // Until it is taken over, the earlier executor still keeps it alive.
    assert_eq!(deadline(keeper.renew(old, "a", DEADLINE + 1)), DEADLINE + 1);
    let not_holder = Answer::Refused(Refusal::NotHolder);
    assert_eq!(keeper.renew(new, "a", DEADLINE + 2), not_holder);
    assert_eq!(
        keeper.register(old, registration("b")),
        Answer::Refused(Refusal::Superseded)
    );
    assert_eq!(keeper.adopt(old, "a"), Answer::Refused(Refusal::Superseded));
    assert_eq!(deadline(keeper.adopt(new, "a")), DEADLINE + 1);
    assert_eq!(deadline(keeper.adopt(new, "a")), DEADLINE + 1);
    assert_eq!(keeper.renew(old, "a", DEADLINE + 2), not_holder);
    assert_eq!(keeper.end(old, "a"), not_holder);
    for session in [old, new] {
        assert_eq!(
            keeper.renew(session, "b", DEADLINE + 2),
            Answer::Refused(Refusal::UnknownGroup)
        );
    }
    assert_eq!(deadline(keeper.renew(new, "a", DEADLINE + 2)), DEADLINE + 2);
}

#[test]
fn taking_over_does_not_bring_a_replica_back() {
    let mut keeper = Keeper::new();
    let old = keeper.open();
    keeper.hold(old, "a", 1);
    let new = keeper.open();
    keeper.now = DEADLINE;
    let Answer::Held(entry) = keeper.adopt(new, "a") else {
        panic!("not held");
    };
    assert_eq!((entry.session, entry.state), (new, State::Stopping));
    assert_eq!(
        keeper.renew(new, "a", DEADLINE + 1),
        Answer::Refused(Refusal::Expired)
    );
}

#[test]
fn a_session_of_an_earlier_keeper_is_unknown() {
    let mut earlier = Keeper::new();
    let session = earlier.open();
    let mut keeper = Keeper {
        registry: Registry::new(session + 10),
        now: session + 10,
    };
    let unknown = Answer::Refused(Refusal::UnknownSession);
    assert_eq!(keeper.register(session, registration("a")), unknown);
    let current = keeper.open();
    assert_eq!(keeper.register(session, registration("a")), unknown);
    assert_eq!(keeper.register(current + 1, registration("a")), unknown);
    assert_eq!(
        deadline(keeper.register(current, registration("a"))),
        DEADLINE
    );
}

#[test]
fn a_repeated_registration_changes_nothing_and_another_is_refused() {
    let mut keeper = Keeper::new();
    let session = keeper.open();
    let first = registration("a");
    let held = keeper.register(session, first.clone());
    assert_eq!(keeper.register(session, first.clone()), held);
    let other = Registration {
        generation: Uuid::from_u128(9),
        ..first.clone()
    };
    assert_eq!(
        keeper.register(session, other),
        Answer::Refused(Refusal::AlreadyRegistered)
    );
    keeper.now = DEADLINE;
    for name in ["a", "b"] {
        assert_eq!(
            keeper.register(session, registration(name)),
            Answer::Refused(Refusal::Expired)
        );
    }
    // The group has to exist, and to be empty.
    keeper.now = START;
    let missing = Call::Register {
        session,
        registration: Box::new(registration("c")),
        note: String::new(),
    };
    assert_eq!(
        keeper
            .registry
            .answer(missing, Uuid::nil(), START, |_| None),
        Answer::Refused(Refusal::GroupMismatch)
    );
}

#[test]
fn a_new_group_of_the_same_name_replaces_the_one_that_is_gone() {
    let mut keeper = Keeper::new();
    let session = keeper.open();
    let earlier = keeper.hold(session, "a", 1);
    let next = Registration {
        inode: 8,
        ..registration("a")
    };
    let register = Call::Register {
        session,
        registration: Box::new(next.clone()),
        note: String::new(),
    };
    // The earlier one stays until the new one is found.
    assert_eq!(
        keeper
            .registry
            .answer(register, Uuid::nil(), START, |_| None),
        Answer::Refused(Refusal::GroupMismatch)
    );
    assert_eq!(keeper.entries()[0].registration, registration("a"));

    assert_eq!(deadline(keeper.register(session, next.clone())), DEADLINE);
    let entries = keeper.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].registration, next);
    keeper.registry.enforce(DEADLINE, |_| {});
    assert_eq!(earlier.contained.get(), 0);
}

#[test]
fn a_note_is_kept_as_written_and_has_a_limit() {
    let mut keeper = Keeper::new();
    let session = keeper.open();
    keeper.hold(session, "a", 1);
    let mut note = |length| {
        keeper.call(Call::Note {
            session,
            group: "a".into(),
            note: "n".repeat(length),
        })
    };
    assert!(matches!(note(NOTE_LIMIT), Answer::Held(_)));
    assert_eq!(note(NOTE_LIMIT + 1), Answer::Refused(Refusal::NoteTooLong));
    assert_eq!(keeper.entries()[0].note.len(), NOTE_LIMIT);
}

#[test]
fn an_unknown_version_is_refused_before_its_call_is_read() {
    let encode = |version, call| serde_json::to_vec(&Request { version, call }).unwrap();
    assert!(matches!(
        decode(&encode(VERSION, Call::List)),
        Ok(Call::List)
    ));
    let unsupported = Answer::Unsupported {
        versions: vec![VERSION],
    };
    for later in [
        encode(VERSION + 1, Call::List),
        br#"{"version":2,"call":{"later":1},"more":true}"#.to_vec(),
    ] {
        assert_eq!(decode(&later).unwrap_err(), unsupported);
    }
    let malformed = Answer::Refused(Refusal::Malformed);
    for bad in [
        &b""[..],
        br#"{"call":"list"}"#,
        br#"{"version":1,"call":"list","more":true}"#,
        br#"{"version":1,"call":{"renew":{"session":1,"group":"a"}}}"#,
        br#"{"version":1,"call":{"renew":{"session":1,"group":"a","deadline":2,"more":3}}}"#,
    ] {
        assert_eq!(decode(bad).unwrap_err(), malformed);
    }
}

/// An executor and a keeper of two releases read each other's messages.
#[test]
fn the_first_version_stays_readable() {
    let register = Call::Register {
        session: 2,
        registration: Box::new(registration("a")),
        note: "n".into(),
    };
    let entry = Entry {
        registration: registration("a"),
        session: 2,
        note: "n".into(),
        state: State::Running,
    };
    let id = |value: u128| Uuid::from_u128(value).to_string();
    let registration = serde_json::json!({
        "group": "a", "inode": 7, "deadline": DEADLINE,
        "execution": {
            "organisation": id(1), "workload": id(2), "generation": 1, "slot": 0,
            "node_incarnation": 1, "permit": id(3),
        },
        "generation": id(4), "service": id(5), "launch": vec![6; 32],
    });
    assert_eq!(
        serde_json::to_value(Request {
            version: VERSION,
            call: register,
        })
        .unwrap(),
        serde_json::json!({"version": 1, "call": {"register": {
            "session": 2, "registration": registration, "note": "n",
        }}})
    );
    assert_eq!(
        serde_json::to_value(Answer::Held(Box::new(entry))).unwrap(),
        serde_json::json!({"held": {
            "registration": registration, "session": 2, "note": "n", "state": "running",
        }})
    );
    let group = || "a".to_owned();
    for (call, expected) in [
        (Call::Open, serde_json::json!("open")),
        (
            Call::Renew {
                session: 2,
                group: group(),
                deadline: 3,
            },
            serde_json::json!({"renew": {"session": 2, "group": "a", "deadline": 3}}),
        ),
        (
            Call::End {
                session: 2,
                group: group(),
            },
            serde_json::json!({"end": {"session": 2, "group": "a"}}),
        ),
        (
            Call::Adopt {
                session: 2,
                group: group(),
            },
            serde_json::json!({"adopt": {"session": 2, "group": "a"}}),
        ),
        (
            Call::Note {
                session: 2,
                group: group(),
                note: "n".into(),
            },
            serde_json::json!({"note": {"session": 2, "group": "a", "note": "n"}}),
        ),
        (Call::List, serde_json::json!("list")),
    ] {
        assert_eq!(serde_json::to_value(call).unwrap(), expected);
    }
    let answers = [
        (
            Answer::Opened { session: 2 },
            serde_json::json!({"opened": {"session": 2}}),
        ),
        (
            Answer::Listed {
                boot: Uuid::from_u128(6),
                entries: Vec::new(),
            },
            serde_json::json!({"listed": {"boot": id(6), "entries": []}}),
        ),
        (
            Answer::Unsupported { versions: vec![1] },
            serde_json::json!({"unsupported": {"versions": [1]}}),
        ),
    ];
    let refusals = [
        (Refusal::Malformed, "malformed"),
        (Refusal::UnknownSession, "unknown_session"),
        (Refusal::Superseded, "superseded"),
        (Refusal::NotHolder, "not_holder"),
        (Refusal::UnknownGroup, "unknown_group"),
        (Refusal::GroupMismatch, "group_mismatch"),
        (Refusal::AlreadyRegistered, "already_registered"),
        (Refusal::Expired, "expired"),
        (Refusal::EarlierDeadline, "earlier_deadline"),
        (Refusal::NoteTooLong, "note_too_long"),
    ]
    .map(|(refusal, name)| {
        (
            Answer::Refused(refusal),
            serde_json::json!({"refused": name}),
        )
    });
    for (answer, expected) in answers.into_iter().chain(refusals) {
        assert_eq!(serde_json::to_value(answer).unwrap(), expected);
    }
    for (state, name) in [(State::Stopping, "stopping"), (State::Stopped, "stopped")] {
        assert_eq!(serde_json::to_value(state).unwrap(), name);
    }
}
