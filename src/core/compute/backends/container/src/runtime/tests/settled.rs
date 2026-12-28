use super::*;

fn permit(number: u64) -> Id {
    Id::try_from(Uuid::from_u128(number.into())).unwrap()
}

fn execution(slot: u16, number: u64) -> Execution {
    Execution {
        slot,
        permit: permit(number),
        ..req(1).execution
    }
}

/// One step of one start. Control gives every start its own permit, and the
/// host numbers a start's steps after its permit.
fn step(slot: u16, number: u64, step: u64) -> Request {
    Request {
        execution: execution(slot, number),
        ..req(number * 32 + step)
    }
}

/// Runs one container from create to destroy, as each start of a crash loop
/// ends.
fn finish(driver: &mut Runtime, slot: u16, number: u64) {
    for (effect, at) in EFFECTS.into_iter().zip(1..) {
        assert_eq!(
            run(driver, effect, step(slot, number, at)).unwrap(),
            Outcome::Applied(effect),
            "permit {number}"
        );
    }
}

fn host() -> HostIdentity {
    HostIdentity {
        installation: Uuid::from_u128(71),
        node: Uuid::from_u128(72),
        incarnation: 1,
    }
}

fn bound() -> (tempfile::TempDir, Fake, Runtime) {
    let (dir, fake, mut driver) = fixture();
    driver.bind_host(host()).unwrap();
    // Every checkpoint keeps its steps, only the flushes are left out.
    driver.journal.unflushed = true;
    (dir, fake, driver)
}

fn reopen_bound(dir: &tempfile::TempDir, fake: &Fake) -> Runtime {
    let mut driver = reopen(dir, fake);
    driver.bind_host(host()).unwrap();
    driver
}

/// Applies control's answer on a host that works on nothing else.
fn forget(driver: &mut Runtime, through: u64, open: &[Execution]) -> usize {
    driver
        .forget_settled(permit(through), &open.iter().copied().collect(), |_| false)
        .unwrap()
}

/// How many effects reached the engine.
fn effects(fake: &Fake) -> usize {
    fake.0.lock().unwrap().networks.len()
}

fn holds(driver: &Runtime, execution: Execution) -> bool {
    driver.recorded().contains(&execution)
}

const SEALED: Outcome = Outcome::Refused(Refusal::OperationSealed);

/// Every command for this execution, repeated or late, is refused and
/// reaches no engine.
fn refuses_everything(driver: &mut Runtime, fake: &Fake, slot: u16, number: u64) {
    let before = effects(fake);
    for effect in EFFECTS {
        for at in 1..32 {
            assert_eq!(
                run(driver, effect, step(slot, number, at)).unwrap(),
                SEALED,
                "{effect:?} at step {at} of permit {number}"
            );
        }
    }
    assert_eq!(effects(fake), before);
    assert!(!holds(driver, execution(slot, number)));
}

#[test]
fn a_host_full_of_finished_containers_starts_new_ones() {
    for (replicas, receipts) in [(4, 1000), (1000, 16)] {
        let (_dir, _fake, mut driver) = bound();
        driver.capacity = Capacity { replicas, receipts };
        for number in 1..=4 {
            finish(&mut driver, 0, number);
        }
        // Without control's word the host stays full.
        assert_eq!(
            run(&mut driver, Effect::Create, step(0, 5, 1)).unwrap(),
            Outcome::Refused(Refusal::Capacity)
        );
        assert_eq!(driver.finished(), 5);
        assert_eq!(forget(&mut driver, 5, &[]), 0);
        finish(&mut driver, 0, 6);
    }
}

/// The journal of a host that ran out before it could forget: both limits
/// reached, with one service still up that has to be able to stop.
#[test]
fn a_journal_full_to_both_limits_recovers_by_itself() {
    let (dir, fake, mut driver) = bound();
    assert_eq!(driver.capacity.replicas, 1024);
    assert_eq!(driver.capacity.receipts, 4096);
    for (effect, at) in EFFECTS.into_iter().zip(1..=2) {
        run(&mut driver, effect, step(1, 1, at)).unwrap();
    }
    finish(&mut driver, 0, 2);
    let mut state = serde_json::to_value(&driver.state).unwrap();
    let finished = state["replicas"][1].clone();
    let receipts = state["receipts"].as_object().unwrap().clone();
    for number in 3..=1024_u64 {
        let id = serde_json::to_value(permit(number)).unwrap();
        let mut entry = finished.clone();
        entry["execution"]["permit"] = id.clone();
        state["replicas"].as_array_mut().unwrap().push(entry);
        for at in 1..=4 {
            let mut receipt = receipts[&(2 * 32 + at).to_string()].clone();
            receipt["execution"]["permit"] = id.clone();
            state["receipts"][(number * 32 + at).to_string()] = receipt;
        }
    }
    driver.state = serde_json::from_value(state).unwrap();
    // Two creates found no room, which took the last two receipts.
    for number in [1025, 1026] {
        assert_eq!(
            run(&mut driver, Effect::Create, step(0, number, 1)).unwrap(),
            Outcome::Refused(Refusal::Capacity)
        );
    }
    assert_eq!(driver.state.replicas.len(), 1024);
    assert_eq!(driver.state.receipts.len(), 4096);
    let stop = |driver: &mut Runtime| run(driver, Effect::Stop, step(1, 1, 3)).unwrap();
    assert_eq!(stop(&mut driver), Outcome::Applied(Effect::Stop));
    assert_eq!(driver.state.receipts.len(), 4097);
    drop(driver);

    let mut driver = reopen_bound(&dir, &fake);
    assert_eq!(driver.finished(), 1025);
    assert_eq!(forget(&mut driver, 1026, &[execution(1, 1)]), 0);
    assert_eq!(driver.state.replicas.len(), 1);
    assert_eq!(driver.state.receipts.len(), 3);
    assert_eq!(stop(&mut driver), Outcome::Applied(Effect::Stop));
    assert_eq!(
        run(&mut driver, Effect::Destroy, step(1, 1, 4)).unwrap(),
        Outcome::Applied(Effect::Destroy)
    );
    finish(&mut driver, 0, 1027);
}

#[test]
fn a_command_for_a_forgotten_execution_is_refused_and_starts_nothing() {
    let (dir, fake, mut driver) = bound();
    finish(&mut driver, 0, 2);
    finish(&mut driver, 0, 3);
    assert_eq!(forget(&mut driver, 3, &[]), 0);
    for _ in 0..2 {
        refuses_everything(&mut driver, &fake, 0, 2);
        refuses_everything(&mut driver, &fake, 0, 3);
        // Permit 1 never reached this host, and control has closed it too.
        refuses_everything(&mut driver, &fake, 0, 1);
        drop(driver);
        driver = reopen_bound(&dir, &fake);
    }
    // The next permit is above the floor and starts as ever.
    finish(&mut driver, 0, 4);
}

#[test]
fn a_cut_at_any_step_leaves_both_the_records_and_the_floor_or_neither() {
    let mut outcomes = BTreeSet::new();
    for cut in 0.. {
        let (dir, fake, mut driver) = bound();
        finish(&mut driver, 0, 1);
        finish(&mut driver, 0, 2);
        driver.journal.cut = Some(cut);
        let result = driver.forget_settled(permit(2), &BTreeSet::new(), |_| false);
        let done = result.is_ok();
        // A cut runtime answers nothing more before it opens again.
        if !done {
            assert!(run(&mut driver, Effect::Create, step(0, 1, 1)).is_err());
        }
        drop(driver);

        let mut driver = reopen_bound(&dir, &fake);
        let before = effects(&fake);
        let forgotten = !holds(&driver, execution(0, 1));
        assert_eq!(forgotten, driver.settled(execution(0, 1)), "cut {cut}");
        for number in [1, 2] {
            assert_eq!(holds(&driver, execution(0, number)), !forgotten);
            // Refused by the floor, or answered from the record as before.
            assert_eq!(
                run(&mut driver, Effect::Create, step(0, number, 1)).unwrap(),
                if forgotten {
                    SEALED
                } else {
                    Outcome::Applied(Effect::Create)
                }
            );
            // A create under a new number starts no second copy either.
            assert!(matches!(
                run(&mut driver, Effect::Create, step(0, number, 9)).unwrap(),
                Outcome::Refused(_)
            ));
        }
        assert_eq!(effects(&fake), before);
        outcomes.insert(forgotten);
        assert_eq!(forget(&mut driver, 2, &[]), 0);
        refuses_everything(&mut driver, &fake, 0, 1);
        if done {
            break;
        }
    }
    assert_eq!(outcomes, [false, true].into());
}

#[test]
fn an_open_live_or_busy_execution_keeps_its_records() {
    let (dir, fake, mut driver) = bound();
    // Up since long before every other start: permit 1.
    for (effect, at) in EFFECTS.into_iter().zip(1..=2) {
        run(&mut driver, effect, step(1, 1, at)).unwrap();
    }
    for number in [3, 4, 5, 6] {
        finish(&mut driver, number as u16, number);
    }
    // Control still lists 1, 2 and 3; 4 is still queued here.
    let open = [execution(1, 1), execution(2, 2), execution(3, 3)];
    let remaining = driver
        .forget_settled(permit(9), &open.into(), |id| id == permit(4))
        .unwrap();
    assert_eq!(remaining, 2);
    for _ in 0..2 {
        for number in [3, 4] {
            assert_eq!(
                run(&mut driver, Effect::Destroy, step(number as u16, number, 4)).unwrap(),
                Outcome::Applied(Effect::Destroy)
            );
        }
        refuses_everything(&mut driver, &fake, 5, 5);
        refuses_everything(&mut driver, &fake, 6, 6);
        drop(driver);
        driver = reopen_bound(&dir, &fake);
    }
    // A committed start that is delivered late still runs, once.
    finish(&mut driver, 2, 2);
    // The live one is not finished, even when control has let go of it.
    assert_eq!(forget(&mut driver, 9, &[]), 0);
    for (effect, at) in [(Effect::Stop, 3), (Effect::Destroy, 4)] {
        assert_eq!(
            run(&mut driver, effect, step(1, 1, at)).unwrap(),
            Outcome::Applied(effect)
        );
    }
    assert_eq!(forget(&mut driver, 9, &[]), 0);
    for number in 1..=4 {
        refuses_everything(&mut driver, &fake, number as u16, number);
    }
    assert!(driver.state.replicas.is_empty() && driver.state.receipts.is_empty());
}

#[test]
fn an_answer_that_lags_never_reopens_a_settled_execution() {
    let (_dir, fake, mut driver) = bound();
    finish(&mut driver, 0, 1);
    finish(&mut driver, 0, 2);
    assert_eq!(forget(&mut driver, 2, &[]), 0);
    finish(&mut driver, 3, 3);
    // An older answer that still lists permit 1.
    assert_eq!(forget(&mut driver, 1, &[execution(0, 1)]), 1);
    assert_eq!(forget(&mut driver, 3, &[execution(0, 1)]), 0);
    refuses_everything(&mut driver, &fake, 0, 1);
}

#[test]
fn a_finished_replacement_still_refuses_an_older_open_start_of_its_slot() {
    let (_dir, fake, mut driver) = bound();
    let mut newer = step(0, 5, 1);
    newer.execution.generation = NonZeroU64::new(2).unwrap();
    for (effect, at) in EFFECTS.into_iter().zip(1..) {
        newer.operation = step(0, 5, at).operation;
        run(&mut driver, effect, newer).unwrap();
    }
    finish(&mut driver, 1, 6);
    // Permit 4 of the first generation is committed but not yet delivered.
    assert_eq!(forget(&mut driver, 6, &[execution(0, 4)]), 1);
    let before = effects(&fake);
    assert_eq!(
        run(&mut driver, Effect::Create, step(0, 4, 1)).unwrap(),
        Outcome::Refused(Refusal::StaleExecution)
    );
    assert_eq!(effects(&fake), before);
    assert_eq!(forget(&mut driver, 6, &[]), 0);
    assert!(driver.state.replicas.is_empty());
}

#[test]
fn only_records_of_services_are_forgotten() {
    let (dir, fake, mut driver) = bound();
    for number in 1..=4 {
        finish(&mut driver, number as u16, number);
    }
    // A later release ran other work here: a kind this one never heard of,
    // named in the entry of one execution and in a receipt of another.
    driver.state.replicas[0].kind = Some("database".into());
    let receipt = step(2, 2, 1).operation;
    driver.state.receipts.get_mut(&receipt).unwrap().kind = Some("job".into());
    assert_eq!(driver.finished(), 2);
    assert_eq!(forget(&mut driver, 4, &[]), 0);
    drop(driver);
    let mut driver = reopen_bound(&dir, &fake);
    let before = effects(&fake);
    for number in [1, 2] {
        for (effect, at) in EFFECTS.into_iter().zip(1..) {
            assert_eq!(
                run(&mut driver, effect, step(number as u16, number, at)).unwrap(),
                Outcome::Applied(effect)
            );
        }
    }
    assert_eq!(effects(&fake), before);
    let text = journal_text(&dir);
    assert!(text.contains(r#""kind":"database""#) && text.contains(r#""kind":"job""#));
    refuses_everything(&mut driver, &fake, 3, 3);
}

#[test]
fn a_host_with_another_identity_starts_without_a_floor() {
    for other in [
        HostIdentity {
            installation: Uuid::from_u128(81),
            ..host()
        },
        HostIdentity {
            node: Uuid::from_u128(82),
            ..host()
        },
        HostIdentity {
            incarnation: 2,
            ..host()
        },
    ] {
        let (dir, fake, mut driver) = fixture();
        // No floor before the host is named.
        assert!(matches!(
            driver.forget_settled(permit(9), &BTreeSet::new(), |_| false),
            Err(Error::AuthorityFloor)
        ));
        driver.bind_host(host()).unwrap();
        finish(&mut driver, 0, 9);
        assert_eq!(forget(&mut driver, 9, &[]), 0);
        drop(driver);

        // The same identity keeps it.
        let mut driver = reopen_bound(&dir, &fake);
        refuses_everything(&mut driver, &fake, 0, 1);
        drop(driver);

        // Numbering starts over for the other one, and stays free of the
        // old floor when that host opens the journal again.
        for number in [1, 2] {
            let mut driver = reopen(&dir, &fake);
            driver.bind_host(other).unwrap();
            assert!(driver.state.settled.is_none());
            finish(&mut driver, 0, number);
        }
    }
}

/// What a host of the release before this one reads and writes back.
#[derive(Deserialize, Serialize)]
struct Before {
    organisation: Id,
    namespace_owner: Option<Execution>,
    replicas: Vec<serde_json::Value>,
    receipts: BTreeMap<OperationId, serde_json::Value>,
    floor: Option<OperationId>,
    cache_prunes: BTreeMap<OperationId, ImageDigest>,
    sequence: u64,
}

#[test]
fn an_older_host_opens_the_journal_and_a_newer_one_goes_on_from_there() {
    let (dir, fake, mut driver) = bound();
    finish(&mut driver, 0, 1);
    // Until the first removal the journal is what the older host wrote.
    let text = journal_text(&dir);
    let before: Before = serde_json::from_str(&text).unwrap();
    let whole: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(serde_json::to_value(&before).unwrap(), whole);
    let mut records = before.replicas.iter().chain(before.receipts.values());
    assert!(records.all(|record| record.get("kind").is_none()));

    finish(&mut driver, 0, 2);
    assert_eq!(forget(&mut driver, 2, &[]), 0);
    drop(driver);
    assert!(journal_text(&dir).contains(r#""settled":{"#));
    let mut journal = Journal::open(&dir.path().canonicalize().unwrap()).unwrap();
    let before: Before = journal
        .load(serde_json::Value::Null, Ok)
        .and_then(|state| serde_json::from_value(state).map_err(|_| Error::Journal))
        .unwrap();
    journal.store(&before).unwrap();
    drop(journal);

    let mut driver = reopen_bound(&dir, &fake);
    assert!(driver.state.settled.is_none());
    finish(&mut driver, 0, 3);
    assert_eq!(forget(&mut driver, 3, &[]), 0);
    for number in 1..=3 {
        refuses_everything(&mut driver, &fake, 0, number);
    }
}

#[test]
fn a_crash_loop_of_thousands_of_restarts_keeps_the_journal_small() {
    let (dir, _fake, mut driver) = bound();
    for (effect, at) in EFFECTS.into_iter().zip(1..=2) {
        run(&mut driver, effect, step(1, 1, at)).unwrap();
    }
    let size = || {
        std::fs::metadata(dir.path().join(crate::journal::NAME))
            .unwrap()
            .len()
    };
    let mut largest = 0;
    for number in 2..=3000 {
        finish(&mut driver, 0, number);
        driver.journal.trace.clear();
        largest = largest.max(size());
        if number % 16 == 0 {
            // The latest start is still open when control answers.
            let open = [execution(1, 1), execution(0, number)];
            assert_eq!(forget(&mut driver, number, &open), 1);
        }
    }
    assert!(driver.state.replicas.len() <= 18);
    assert!(driver.state.receipts.len() <= 18 * 4);
    assert!(largest < 64 * 1024, "the journal grew to {largest} bytes");
}
