//! Seeded interaction with the real canvas and a separate server state.

use super::*;

struct Rng(u64);
impl Rng {
    fn of(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
    fn yes(&mut self, percent: u64) -> bool {
        self.of(100) < percent
    }
}

const WRITES: [&str; 7] = [
    "editService",
    "bindDatabase",
    "editRoute",
    "deleteService",
    "deleteDatabase",
    "deleteVolume",
    "deleteRoute",
];

fn change_version(resource: &mut Value) {
    resource["version"] = json!(resource["version"].as_u64().unwrap() + 1);
}

fn changes(action: u64) -> fn(&mut Shop) {
    match action {
        0 => |shop| set_binding(shop, "web"),
        1 => |shop| set_binding(shop, "front"),
        2 => |shop| set_variables(shop, "web", &[("API_HOST", "api.cvl")]),
        3 => |shop| set_variables(shop, "api", &[("WEB", "web.cvl"), ("N", "1")]),
        4 => |shop| {
            let removed = shop
                .services
                .iter()
                .find(|one| one["spec"]["name"] == "front")
                .map(|one| one["id"].clone());
            if let Some(removed) = removed {
                shop.services.retain(|one| one["id"] != removed);
                for database in &mut shop.databases {
                    if database["serviceId"] == removed {
                        database["serviceId"] = Value::Null;
                        change_version(database);
                    }
                }
            }
        },
        5 => |shop| {
            if let Some(volume) = shop.volumes.first_mut() {
                volume["spec"]["name"] = json!("their-data");
                change_version(volume);
            }
        },
        _ => |shop| {
            let Some(volume) = shop.volumes.first_mut() else {
                return;
            };
            let Some(service) = shop
                .services
                .iter_mut()
                .find(|one| one["spec"]["name"] == "web")
            else {
                return;
            };
            service["spec"]["workload"]["config"]["containers"][0]["volumes"] =
                json!([{ "id": volume["id"], "destination": "/data" }]);
            change_version(service);
            volume["observed"]["attached"] = json!(true);
            change_version(volume);
        },
    }
}

fn set_binding(shop: &mut Shop, name: &str) {
    let service = shop.services.iter().find(|one| one["spec"]["name"] == name);
    if let Some((database, service)) = shop.databases.first_mut().zip(service) {
        database["serviceId"] = service["id"].clone();
        change_version(database);
    }
}

fn set_variables(shop: &mut Shop, name: &str, values: &[(&str, &str)]) {
    if let Some(service) = shop
        .services
        .iter_mut()
        .find(|one| one["spec"]["name"] == name)
    {
        service["spec"]["workload"]["config"]["containers"][0]["environment"] = json!(
            values
                .iter()
                .map(|(name, value)| json!({ "name": name, "value": value }))
                .collect::<Vec<_>>()
        );
        change_version(service);
    }
}

fn mounts(service: &Value, volume: &Value) -> bool {
    service["spec"]["workload"]["config"]["containers"][0]["volumes"]
        .as_array()
        .is_some_and(|items| items.iter().any(|mount| mount["id"] == *volume))
}
fn report_machine(shop: &mut Shop) {
    shop.services.retain(|s| s["state"] != "deleting");
    shop.volumes.retain(|s| s["state"] != "deleting");
    shop.databases.retain(|one| !super::deploy::is_leaving(one));
    let services = shop.services.clone();
    for v in &mut shop.volumes {
        if v["observed"]["attached"] == true
            && !services.iter().any(|s| mounts(s, &v["id"]))
            && v["spec"]["name"] != "orders-data"
        {
            v["observed"]["attached"] = json!(false);
            change_version(v);
        }
    }
}

fn has(cx: &mut TestAppContext, w: AnyWindowHandle, name: &str) -> bool {
    common::walk::Tree::read(cx, w)
        .nodes
        .iter()
        .any(|n| n.name == name && n.is_enabled())
}
fn poke(cx: &mut TestAppContext, w: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(w, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
}
fn calm(cx: &mut TestAppContext, held: bool) {
    if held {
        for _ in 0..60 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(1));
        }
    } else {
        settle(cx);
    }
}
fn session(f: &Fixture) {
    for _ in 0..4 {
        f.answer_me();
        f.answer_projects();
        f.answer_organisations();
    }
}

#[gpui_kit::test]
async fn seeded_deploys_drive_the_canvas_and_leave_a_reason(cx: &mut TestAppContext) {
    const DEFAULT_SEEDS: [u64; 6] = [1, 4, 12, 23, 37, 48];
    let count =
        std::env::var("CANAVERAL_CONSOLE_DEPLOY_SEEDS").map_or(DEFAULT_SEEDS.len(), |value| {
            value
                .parse::<usize>()
                .expect("CANAVERAL_CONSOLE_DEPLOY_SEEDS is a seed count")
        });
    let extra = (1..).filter(|seed| !DEFAULT_SEEDS.contains(seed));
    for seed in DEFAULT_SEEDS.into_iter().chain(extra).take(count) {
        scenario(cx, seed).await;
    }
}

async fn scenario(cx: &mut TestAppContext, seed: u64) {
    let steps = 12;
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..5 {
        r.of(2);
    }
    let f = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    if r.yes(80) {
        shop.routes.clear();
    }
    shop.service("api", 1);
    shop.service("front", 1);
    let (a, b, c) = (r.yes(60), r.yes(50), r.yes(50));
    let set = |s: &mut Value, l: &[(&str, &str)]| {
        s["spec"]["workload"]["config"]["containers"][0]["environment"] = json!(
            l.iter()
                .map(|(n, v)| json!({ "name": n, "value": v }))
                .collect::<Vec<_>>()
        );
    };
    set(
        &mut shop.services[0],
        if a {
            &[("API_HOST", "api.cvl"), ("REGION", "west")]
        } else {
            &[("REGION", "west")]
        },
    );
    set(
        &mut shop.services[1],
        if b { &[("WEB", "web.cvl")] } else { &[] },
    );
    set(
        &mut shop.services[2],
        if c { &[("WEB", "web.cvl")] } else { &[] },
    );
    let slow = r.yes(50);
    let h = serve(&f, &shop);
    // The panel of a selected service asks for its history at its own pace.
    f.api.reply_by("listServiceVersions", |_| {
        FakeResponse::new(
            200,
            json!({ "generation": 3, "wasReady": false, "versions": [] }),
        )
    });
    h.lock().unwrap().slow = slow;
    let mut story = vec![format!(
        "seed {seed}: web->api {a}, api->web {b}, front->web {c}, routes {}, slow {slow}",
        shop.routes.len()
    )];
    let (w, shell, mut s) = on_canvas(cx, &f, &shop, admin()).await;
    cx.update(|cx| {
        canaveral_console::api::Session::global(cx)
            .update(cx, |session, _| session.follow_places());
    });
    let vol = Thing::Volume(parsed(shop.volumes[0]["id"].as_str().unwrap()));
    let route = shop
        .routes
        .first()
        .map(|x| Thing::Route(parsed(x["id"].as_str().unwrap())));
    let mut faults: Vec<String> = vec![];
    let mut armed = false;
    let mut hold: Option<(&'static str, canaveral_sdk::testing::FakeReply, usize)> = None;
    let mut deletes: Vec<String> = vec![];
    let mut n = 0;
    let mut taken: Vec<String> = vec![];
    macro_rules! stage {
        ($kind:expr) => {{
            let kind: u64 = $kind;
            let names = ["web", "api", "front", "orders", "volume", "route"];
            let open = |cx: &mut TestAppContext, t: Thing| -> bool {
                cx.update(|cx| s.update(cx, |s, cx| s.select(t, cx)));
                settle(cx);
                cx.update(|cx| {
                    s.read(cx)
                        .view()
                        .is_some_and(|v| v.read(cx).selection().next().is_some())
                })
            };
            let thing = match kind {
                0..=2 => Some(service_in(&shop, kind as usize)),
                3 => Some(Thing::Database(parsed(common::ORDERS))),
                4 => Some(vol),
                5 => route,
                6 => Some(Thing::Database(parsed(common::ORDERS))),
                7 => Some(vol),
                _ => Some(service_in(&shop, 0)),
            };
            if let Some(t) = thing {
                if open(cx, t) {
                    focus(cx, w, &s);
                    match kind {
                        0..=5 => {
                            cx.update(|cx| {
                                let v = s.read(cx).view().unwrap().clone();
                                v.update(cx, |v, cx| {
                                    if let Some(id) = v.selection().next() {
                                        cx.emit(CanvasEvent::Remove(id));
                                    }
                                })
                            });
                            settle(cx);
                            if common::dialog_open(cx, w) {
                                let name = {
                                    let g = h.lock().unwrap();
                                    match kind {
                                        4 => g.shop.volumes.first().map(|v| {
                                            v["spec"]["name"].as_str().unwrap().to_owned()
                                        }),
                                        5 => Some("shop.example.com".into()),
                                        k => Some(names[k as usize].to_owned()),
                                    }
                                }
                                .unwrap_or_default();
                                let mut ok = false;
                                for _ in 0..5 {
                                    if common::focused(cx, w) == "Type the name to confirm" {
                                        cx.update_window(w, |_, window, cx| {
                                            window.input(&name, cx)
                                        })
                                        .unwrap();
                                        ok = true;
                                        break;
                                    }
                                    press(cx, w, &["tab"]);
                                }
                                if ok || kind == 5 {
                                    poke(cx, w, "submit");
                                    settle(cx);
                                    story.push(format!("stage remove {}", names[kind as usize]));
                                }
                                if common::dialog_open(cx, w) {
                                    press(cx, w, &["escape"]);
                                }
                            }
                        }
                        6 => {
                            let id: Id = parsed(common::ORDERS);
                            let there = has(cx, w, "Disconnect orders");
                            if there {
                                poke(cx, w, format!("disconnect-{id}"));
                                settle(cx);
                                if common::dialog_open(cx, w) {
                                    poke(cx, w, "submit");
                                    settle(cx);
                                    story.push("stage disconnect orders".into());
                                    if common::dialog_open(cx, w) {
                                        press(cx, w, &["escape"]);
                                    }
                                }
                            }
                        }
                        7 => {
                            press(cx, w, &["l", "delete"]);
                            story.push("stage detach volume".into());
                        }
                        _ => {
                            press(cx, w, &["l", "backspace"]);
                            story.push("stage unlink a line of web".into());
                        }
                    }
                }
            }
        }};
    }
    let first = 4 + r.of(5);
    for _ in 0..first {
        let k = r.of(9);
        stage!(k);
    }
    // Something else each time: what the person, someone else, the server and the machine do.
    let round = |what: &str,
                 armed: bool,
                 faults: &mut Vec<String>,
                 n: &mut usize,
                 deletes: &mut Vec<String>,
                 taken: &mut Vec<String>,
                 story: &mut Vec<String>| {
        let all = writes(&f);
        for q in &all[*n..] {
            let id = q
                .path
                .split(['/', '?'])
                .rev()
                .find(|p| p.len() == 36)
                .unwrap()
                .to_owned();
            let key = format!("{} {id}", q.operation);
            story.push(format!("   > {} v{:?}", key, q.expected_version));
            if !armed {
                faults.push(format!("SENT WITHOUT DEPLOY {key} at {what}"));
            }
            if q.operation.starts_with("delete") {
                if taken.contains(&key) {
                    faults.push(format!("SENT AFTER TAKE BACK {key}"));
                }
                deletes.push(format!("{key} {:?}", q.expected_version));
            }
        }
        *n = all.len();
    };
    for step in 0..steps {
        let held = hold.is_some();
        let k = if step == 0 {
            0
        } else {
            r.of(18).saturating_sub(2)
        };
        let what = match k {
            0..=3 => {
                let said = common::said_aloud(cx, w).join(" ");
                if !held
                    && !said.contains("Waiting ")
                    && !said.contains("being applied")
                    && !common::dialog_open(cx, w)
                    && (has(cx, w, "Deploy") || has(cx, w, "Deploy again"))
                {
                    if r.yes(30) {
                        let op = WRITES[r.of(7) as usize];
                        h.lock().unwrap().fail.push((op, 409, "permanent_busy"));
                        story.push(format!("next {op} is refused"));
                    }
                    if r.yes(30) {
                        let o = r.of(7);
                        h.lock()
                            .unwrap()
                            .after
                            .push((WRITES[r.of(WRITES.len() as u64) as usize], changes(o)));
                        story.push(format!("someone else waits with {o}"));
                    }
                    let late = r.yes(25);
                    if late {
                        let op = [
                            "editService",
                            "bindDatabase",
                            "deleteService",
                            "deleteVolume",
                        ][r.of(4) as usize];
                        hold = Some((
                            op,
                            f.api.reply_later(op),
                            writes(&f).iter().filter(|q| q.operation == op).count(),
                        ));
                        story.push(format!("next {op} is late"));
                    } else if r.yes(15) {
                        let op = ["editService", "bindDatabase", "deleteService"][r.of(3) as usize];
                        f.api.disconnect(op);
                        story.push(format!("next {op} is lost, not applied"));
                    }
                    poke(cx, w, "canvas-deploy");
                    armed = true;
                    taken.clear();
                    "Deploy"
                } else {
                    "-"
                }
            }
            4 => {
                if (has(cx, w, "Deploy") || has(cx, w, "Deploy again"))
                    && !common::dialog_open(cx, w)
                {
                    poke(cx, w, "review");
                    calm(cx, held);
                    if common::dialog_open(cx, w) {
                        poke(cx, w, "take-back");
                        calm(cx, held);
                        if common::dialog_open(cx, w) {
                            press_quick(cx, w, "escape");
                        }
                        for t in ["web", "api", "front"].iter().enumerate() {
                            taken.push(format!(
                                "deleteService {}",
                                shop.services[t.0]["id"].as_str().unwrap()
                            ));
                        }
                        taken.push(format!("deleteDatabase {}", common::ORDERS));
                        taken.push(format!(
                            "deleteVolume {}",
                            shop.volumes[0]["id"].as_str().unwrap()
                        ));
                        armed = false;
                    }
                    "Take back all"
                } else {
                    "-"
                }
            }
            5 | 6 => {
                let o = r.of(7);
                changes(o)(&mut h.lock().unwrap().shop);
                "someone else"
            }
            7 | 8 => {
                report_machine(&mut h.lock().unwrap().shop);
                "the machine reports"
            }
            9 => {
                session(&f);
                for sec in 0..31 {
                    cx.executor().advance_clock(Duration::from_secs(1));
                    if hold.is_none() {
                        settle(cx);
                    } else {
                        for _ in 0..8 {
                            cx.run_until_parked();
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                    round(
                        &format!("second {sec} of 31"),
                        armed,
                        &mut faults,
                        &mut n,
                        &mut deletes,
                        &mut taken,
                        &mut story,
                    );
                }
                "31 seconds"
            }
            10 | 11 => {
                session(&f);
                cx.executor().advance_clock(Duration::from_secs(3));
                "3 seconds"
            }
            12 if !held => {
                let k = r.of(9);
                if common::dialog_open(cx, w) {
                    press(cx, w, &["escape"]);
                }
                let e = story.len();
                stage!(k);
                if story.len() > e {
                    taken.clear();
                }
                "stage"
            }
            13 if !held && step > 2 && r.yes(50) => {
                session(&f);
                if common::dialog_open(cx, w) {
                    press(cx, w, &["escape"]);
                }
                visit(
                    cx,
                    w,
                    &shell,
                    Route::ProjectCanvas(parsed(LAB), parsed(&id(0x9b, 2))),
                );
                session(&f);
                visit(cx, w, &shell, canvas_route());
                settle(cx);
                s = cx.update(|cx| {
                    shell
                        .read(cx)
                        .screens()
                        .project_canvas(parsed(LAB), parsed(PROJECT))
                        .unwrap()
                        .clone()
                });
                armed = false;
                "leave and return"
            }
            _ => "read",
        };
        if what == "-" {
            continue;
        }
        story.push(format!("{step}: {what}"));
        calm(cx, hold.is_some());
        if hold.is_none() && k > 4 {
            read_project(cx, &s);
        }
        round(
            what,
            armed,
            &mut faults,
            &mut n,
            &mut deletes,
            &mut taken,
            &mut story,
        );
        if let Some((op, reply, before)) = hold.take() {
            let asked: Vec<_> = writes(&f)
                .into_iter()
                .filter(|q| q.operation == op)
                .collect();
            if asked.len() > before && r.yes(50) {
                let answer = respond(&mut h.lock().unwrap(), op, &asked[before]);
                reply.send(answer);
                story.push(format!("the late {op} is answered"));
                calm(cx, false);
                round(
                    "late answer",
                    armed,
                    &mut faults,
                    &mut n,
                    &mut deletes,
                    &mut taken,
                    &mut story,
                );
            } else {
                hold = Some((op, reply, before));
            }
        }
    }
    // The world stops changing.
    if let Some((op, reply, before)) = hold.take() {
        let asked: Vec<_> = writes(&f)
            .into_iter()
            .filter(|q| q.operation == op)
            .collect();
        if asked.len() > before {
            let answer = respond(&mut h.lock().unwrap(), op, &asked[before]);
            reply.send(answer);
            story.push(format!("the late {op} is answered at the end"));
        } else {
            reply.send(FakeResponse::problem(409, "permanent_busy"));
        }
        settle(cx);
    }
    {
        let mut g = h.lock().unwrap();
        g.fail.clear();
        g.after.clear();
        report_machine(&mut g.shop);
    }
    let quiet = |cx: &mut TestAppContext, s: &Entity<ProjectCanvas>| {
        for _ in 0..4 {
            report_machine(&mut h.lock().unwrap().shop);
            session(&f);
            cx.executor().advance_clock(Duration::from_secs(3));
            settle(cx);
            read_project(cx, s);
        }
        session(&f);
        cx.executor().advance_clock(Duration::from_secs(31));
        settle(cx);
        read_project(cx, s);
    };
    quiet(cx, &s);
    round(
        "quiet",
        armed,
        &mut faults,
        &mut n,
        &mut deletes,
        &mut taken,
        &mut story,
    );
    if common::dialog_open(cx, w) {
        press(cx, w, &["escape"]);
    }
    for press_no in 1..4 {
        if has(cx, w, "Deploy") || has(cx, w, "Deploy again") {
            poke(cx, w, "canvas-deploy");
            settle(cx);
            story.push(format!("end: Deploy {press_no}"));
            quiet(cx, &s);
            round(
                "end",
                true,
                &mut faults,
                &mut n,
                &mut deletes,
                &mut taken,
                &mut story,
            );
        }
    }
    let said = common::said_aloud(cx, w).join(" / ");
    let all = spoken(cx, w);
    if said.contains("Still being removed") {
        let live = cx.update(|cx| {
            let state = s.read(cx).things().read(cx).state();
            match state {
                canaveral_console::model::live::LiveState::Loaded(things) => format!(
                    "read {:?}",
                    things
                        .services
                        .iter()
                        .map(|one| &one.spec.name)
                        .collect::<Vec<_>>(),
                ),
                canaveral_console::model::live::LiveState::Failed(why) => {
                    format!("read failed: {} {}", why.what, why.then)
                }
                _ => "no current read".into(),
            }
        });
        let world = h.lock().unwrap();
        faults.push(format!(
            "A REMOVAL IS STILL WAITING ({live}): live services {:?}, volumes {:?}, databases {:?}",
            world
                .shop
                .services
                .iter()
                .map(|one| (&one["spec"]["name"], &one["state"]))
                .collect::<Vec<_>>(),
            world
                .shop
                .volumes
                .iter()
                .map(|one| (&one["spec"]["name"], &one["state"]))
                .collect::<Vec<_>>(),
            world
                .shop
                .databases
                .iter()
                .map(|one| (&one["spec"]["name"], &one["state"]))
                .collect::<Vec<_>>()
        ));
    }
    for t in ["being applied", "Waiting to confirm", "Waiting until"] {
        if said.contains(t) {
            faults.push(format!("STILL SAYS {t}: {said}"));
        } else if all.contains(t) {
            faults.push(format!("A BLOCK STILL SAYS {t}"));
        }
    }
    let left = has(cx, w, "Deploy") || has(cx, w, "Deploy again");
    if left {
        poke(cx, w, "review");
        settle(cx);
        let rows = common::walk::Tree::read(cx, w)
            .nodes
            .into_iter()
            .filter(|node| !node.name.is_empty())
            .map(|node| node.name)
            .skip_while(|name| name != "Review changes")
            .collect::<Vec<_>>()
            .join(" | ");
        story.push(format!("left: {said}\n      review: {rows}"));
        if !rows.contains("Keep m")
            && !["not", "stay", "still", "hold", "here any more", "kept"]
                .iter()
                .any(|t| said.contains(t))
        {
            faults.push(format!("LEFT WITHOUT A REASON {said}"));
        }
        poke(cx, w, "take-back");
        settle(cx);
        read_project(cx, &s);
        let said = common::said_aloud(cx, w).join(" / ");
        if has(cx, w, "Deploy") || has(cx, w, "Deploy again") {
            faults.push(format!("TAKE BACK ALL LEAVES {said}"));
        }
    }
    let mut seen = deletes;
    seen.sort();
    let count = seen.len();
    seen.dedup();
    if seen.len() < count {
        story.push("note: a deletion was asked again with the same version".into());
    }
    assert!(
        faults.is_empty(),
        "{}\n{}",
        story.join("\n"),
        faults.join("\n")
    );
}
fn press_quick(cx: &mut TestAppContext, w: AnyWindowHandle, key: &str) {
    cx.update_window(w, |_, window, cx| {
        window.render_frame(cx);
        window.press(key, cx);
    })
    .unwrap();
    calm(cx, true);
}
