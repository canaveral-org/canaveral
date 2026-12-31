use super::*;
use canaveral_domain::{Collection, HostPlatform, Node, Object, PermanentKind, ProjectScope};
use serde_json::{Value, json};
use uuid::Uuid;

const NOW: u64 = 1_798_400_000;

fn actor(id: u128) -> NodeActor {
    NodeActor {
        node_id: Uuid::from_u128(id),
        incarnation: 1,
    }
}

fn slot(replica: u16) -> Slot {
    Slot {
        object: Object {
            id: Uuid::from_u128(9),
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                resource_kind: PermanentKind::Service,
            },
        },
        generation: 1,
        reservation_revision: 1,
        replica,
    }
}

fn sample(at: u64, cpu: u64) -> Sample {
    Sample {
        at,
        cpu_millicores: Some(cpu),
        ..Sample::default()
    }
}

fn node(id: u128) -> Node {
    let mut node: Node = serde_json::from_value(json!({
        "id": Uuid::from_u128(id), "name": "node", "createdAt": NOW - 9000, "version": 1,
        "inventory": {
            "platform": "linux", "architecture": "aarch64", "logicalCpus": 4,
            "memoryBytes": 4096, "reportedAt": NOW - 10,
            "disk": {"totalBytes": 8192, "availableBytes": 1}
        }
    }))
    .unwrap();
    node.cluster.incarnation = 1;
    node
}

/// A hub that has run long enough to know which machines send nothing.
fn settled() -> Hub {
    Hub {
        started: Instant::now() - Duration::from_secs(3 * IDLE + 1),
        ..Hub::default()
    }
}

fn machine(hub: &Hub, node: &Node, query: &str) -> Value {
    let options = options(Some(query)).ok().unwrap();
    serde_json::to_value(describe_machine(hub, node, options, NOW)).unwrap()
}

fn send(hub: &Hub, node: NodeActor, machine: Vec<Sample>) {
    let batch = Batch {
        machine,
        ..Batch::default()
    };
    hub.record(node, batch, NOW);
}

#[test]
fn rates_need_two_close_readings_of_a_total_that_grew() {
    let start = Instant::now();
    let reading = |cpu, received| Reading {
        cpu_micros: Some(cpu),
        memory_bytes: Some(77),
        received_bytes: Some(received),
        ..Reading::default()
    };
    let mut meter = Meter::default();
    let mut round = |seconds, reading| {
        meter
            .measure(vec![((), reading)], start + Duration::from_secs(seconds), 0)
            .remove(0)
            .1
    };
    let first = round(0, reading(1_000_000, 500));
    assert_eq!((first.cpu_millicores, first.receive_rate), (None, None));
    assert_eq!(first.memory_bytes, Some(77));
    // Five seconds of processor time in ten seconds is half a core.
    let second = round(10, reading(6_000_000, 1500));
    assert_eq!(second.cpu_millicores, Some(500));
    assert_eq!(second.receive_rate, Some(100));
    assert_eq!(second.send_rate, None);
    // A total that started again, and a long pause, are gaps and not zeros.
    let restarted = round(20, reading(6_000_000, 10));
    assert_eq!(
        (restarted.cpu_millicores, restarted.receive_rate),
        (Some(0), None)
    );
    assert_eq!(round(80, reading(9_000_000, 20)).cpu_millicores, None);
}

#[test]
fn the_hub_keeps_one_bounded_hour_of_every_machine() {
    let hub = Hub::default();
    let hours: Vec<_> = (0..2 * RING as u64)
        .map(|index| sample(NOW - 2 * WINDOW + (index + 1) * EVERY, index))
        .collect();
    send(&hub, actor(1), hours);
    assert!(hub.machine(actor(1)).0.len() <= RING);
    assert_eq!(hub.wanted(actor(1), Part::Machine, NOW, NOW).0, NOW);
    // The same measurement again, and one from a clock far ahead.
    send(
        &hub,
        actor(1),
        vec![sample(NOW, 9), sample(NOW + SKEW + 1, 9)],
    );
    let ring = hub.machine(actor(1));
    assert_eq!(ring.0.back(), Some(&sample(NOW, 2 * RING as u64 - 1)));

    // A machine whose clock was set back starts again from there.
    let back = NOW - 100;
    assert_eq!(hub.wanted(actor(1), Part::Machine, back, back).0, back);

    let batch = |from: u16| Batch {
        copies: (from..from + MAX_COPIES as u16)
            .map(|copy| (slot(copy), vec![sample(NOW - 1000 + u64::from(copy), 1)]))
            .collect(),
        ..Batch::default()
    };
    for from in 0..4 {
        hub.record(actor(1), batch(from * MAX_COPIES as u16), NOW);
    }
    assert!(hub.copy(actor(1), slot(0)).0.0.is_empty());
    assert_eq!(hub.copy(actor(1), slot(127)).0.0.len(), 1);
    let kept = hub.nodes.lock().unwrap()[&actor(1)].rings.copies.len();
    assert_eq!(kept, KEPT_COPIES);

    // A new enrolment does not inherit the numbers of the previous one.
    let again = NodeActor {
        incarnation: 2,
        ..actor(1)
    };
    assert!(hub.machine(again).0.is_empty());
    assert!(!hub.nodes.lock().unwrap().contains_key(&actor(1)));

    // A machine that sent nothing for an hour is forgotten.
    let own = Local::default();
    own.record(Some(sample(NOW + 2 * WINDOW, 1)), vec![], NOW + 2 * WINDOW);
    hub.record_local(actor(7), &own, NOW + 2 * WINDOW);
    let known: Vec<_> = hub.nodes.lock().unwrap().keys().copied().collect();
    assert_eq!(known, [actor(7)]);
}

#[test]
fn a_chart_shows_what_was_not_measured_as_a_gap() {
    let hub = Hub::default();
    let unknown = Sample {
        at: NOW - 20,
        ..Sample::default()
    };
    send(
        &hub,
        actor(1),
        vec![
            sample(NOW - WINDOW, 1),
            sample(NOW - 60, 10),
            sample(NOW - 50, 20),
            unknown,
            sample(NOW, 0),
        ],
    );
    let fine = machine(&hub, &node(1), "step=10");
    assert_eq!(fine["state"], "current");
    assert_eq!(fine["latest"], json!({"at": NOW, "cpuMillicores": 0}));
    assert_eq!(fine["points"]["start"], NOW - 60);
    assert_eq!(
        fine["points"]["cpuMillicores"],
        json!([10, 20, null, null, null, null, 0])
    );
    assert_eq!(
        fine["points"]["memoryBytes"],
        json!([null, null, null, null, null, null, null])
    );
    let fresh = machine(&hub, &node(1), &format!("step=10&since={NOW}"));
    assert_eq!(fresh["points"]["cpuMillicores"], json!([0]));

    // One point per minute averages what was measured in that minute.
    let coarse = machine(&hub, &node(1), "step=60");
    let minute = NOW / 60;
    let expected: Vec<_> = ((NOW - 60) / 60..=minute)
        .map(|step| {
            let of_step: Vec<_> = [(NOW - 60, 10), (NOW - 50, 20), (NOW, 0)]
                .into_iter()
                .filter(|(at, _)| at / 60 == step)
                .map(|(_, cpu)| cpu)
                .collect();
            (!of_step.is_empty()).then(|| of_step.iter().sum::<u64>() / of_step.len() as u64)
        })
        .collect();
    assert_eq!(coarse["points"]["cpuMillicores"], json!(expected));
    assert_eq!(coarse["points"]["start"], (NOW - 60) / 60 * 60);

    assert!(machine(&hub, &node(1), "").get("points").is_none());
    for refused in ["step=5", "step=30", "since=5", "step=x"] {
        assert!(options(Some(refused)).is_err(), "{refused}");
    }
}

#[test]
fn a_machine_without_numbers_says_why() {
    let reason = |hub: &Hub, node: &Node| {
        let body = machine(hub, node, "step=60");
        assert!(body.get("points").is_none());
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|text| text.ends_with('.'))
        );
        (
            body["state"].as_str().unwrap().to_owned(),
            body["reason"].as_str().unwrap().to_owned(),
        )
    };
    let none = |reason: &str| ("none".to_owned(), reason.to_owned());
    // In contact and silent: the previous version.
    assert_eq!(reason(&settled(), &node(1)), none("not_measured"));
    // Right after either side started, silence means nothing yet.
    assert_eq!(reason(&Hub::default(), &node(1)), none("starting"));
    let mut fresh = node(1);
    fresh.created_at = NOW - 20;
    assert_eq!(reason(&settled(), &fresh), none("starting"));
    let mut lost = node(1);
    lost.inventory.reported_at = NOW - 60;
    assert_eq!(reason(&settled(), &lost), none("unreachable"));
    let mut mac = node(1);
    mac.inventory.platform = HostPlatform::Macos;
    assert_eq!(reason(&settled(), &mac), none("unsupported_platform"));

    let hub = settled();
    send(&hub, actor(1), vec![sample(NOW - 300, 5)]);
    let old = |node: &Node| {
        let body = machine(&hub, node, "");
        assert_eq!(body["latest"]["at"], NOW - 300);
        (body["state"].clone(), body["reason"].clone())
    };
    assert_eq!(old(&lost), (json!("outdated"), json!("unreachable")));
    assert_eq!(old(&node(1)), (json!("outdated"), json!("not_received")));

    // A clock that is far off: it sends nothing, and the reason names it.
    for clock in [NOW + SKEW + 1, NOW - SKEW - 1] {
        assert_eq!(hub.wanted(actor(1), Part::Machine, clock, NOW).0, clock);
        assert_eq!(old(&node(1)), (json!("outdated"), json!("wrong_clock")));
    }
    hub.wanted(actor(2), Part::Machine, NOW - SKEW - 1, NOW);
    hub.record_local(actor(3), &Local::default(), NOW);
    assert_eq!(reason(&hub, &node(2)), none("wrong_clock"));
    hub.wanted(actor(1), Part::Machine, NOW + SKEW, NOW);
    assert_eq!(old(&node(1)), (json!("outdated"), json!("not_received")));
}

#[test]
fn a_copy_that_does_not_run_says_so() {
    let (hub, own) = (settled(), Local::default());
    let shown = |now: u64, used: Option<Sample>| {
        let empty = Sample {
            at: now,
            ..Sample::default()
        };
        own.record(None, vec![(slot(0), used.unwrap_or(empty))], now);
        let machine = Batch {
            machine: vec![sample(now, 1)],
            ..Batch::default()
        };
        hub.record(actor(1), machine, now);
        let (after, _) = hub.wanted(actor(1), Part::Copies, now, now);
        hub.record(actor(1), own.after(Part::Copies, after), now);
        let mut holder = node(1);
        holder.inventory.reported_at = now;
        let place = Some((&holder, slot(0)));
        let options = options(None).ok().unwrap();
        let copy = describe_copy(&hub, 0, Some(holder.id), place, options, now);
        serde_json::to_value(copy).unwrap()
    };
    // It is registered before its image is there, and has no group yet.
    let waiting = shown(NOW, None);
    assert_eq!(
        (&waiting["state"], &waiting["reason"]),
        (&json!("none"), &json!("starting"))
    );
    assert!(waiting.get("latest").is_none());
    let runs = shown(NOW + 10, Some(sample(NOW + 10, 7)));
    assert_eq!(runs["state"], "current");
    // After it ended, its last numbers stay and are not called current.
    let ended = shown(NOW + 90, None);
    assert_eq!(
        (&ended["state"], &ended["reason"]),
        (&json!("outdated"), &json!("not_running"))
    );
    assert_eq!(ended["latest"]["at"], NOW + 10);
}

#[test]
fn a_copy_shows_only_the_numbers_of_the_machine_that_holds_it() {
    let hub = settled();
    let batch = |cpu| Batch {
        copies: vec![(slot(0), vec![sample(NOW, cpu)])],
        ..Batch::default()
    };
    hub.record(actor(1), batch(11), NOW);
    hub.record(actor(2), batch(22), NOW);
    let holder = node(1);
    let copy = |replica, place: Option<(&Node, Slot)>| {
        let id = place.map(|(node, _)| node.id);
        let options = options(None).ok().unwrap();
        serde_json::to_value(describe_copy(&hub, replica, id, place, options, NOW)).unwrap()
    };
    let shown = copy(0, Some((&holder, slot(0))));
    assert_eq!(shown["latest"]["cpuMillicores"], 11);
    assert_eq!(shown["nodeId"], json!(holder.id));
    // An earlier reservation of the same copy is another slot.
    let next = Slot {
        reservation_revision: 2,
        ..slot(0)
    };
    assert_eq!(copy(0, Some((&holder, next)))["reason"], "not_measured");
    send(&hub, actor(1), vec![sample(NOW, 1)]);
    assert_eq!(copy(0, Some((&holder, next)))["reason"], "starting");
    let waiting = copy(1, None);
    assert_eq!(waiting["reason"], "not_placed");
    assert!(waiting.get("nodeId").is_none());
}
