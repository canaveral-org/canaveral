use std::thread;

use super::*;

#[gpui_kit::test]
async fn watching_a_busy_canvas_costs_less_than_five_second_polling(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let machines: Vec<_> = (1..=20).map(|number| id(0x1a, number)).collect();
    let mut shop = Shop::default();
    for service in 0..100 {
        shop.service("service", 1);
        shop.services[service]["spec"]["name"] = json!(format!("service-{service}"));
        shop.runs_on(service, &machines[service % machines.len()]);
    }
    let api = &fixture.api;
    let details: std::collections::BTreeMap<_, _> = shop
        .services
        .iter()
        .map(|service| (service["id"].as_str().unwrap().to_owned(), service.clone()))
        .collect();
    api.reply_by("getService", move |request| {
        let service = request.path.rsplit('/').next().unwrap();
        FakeResponse::new(200, details[service].clone())
    });
    let page = json!({ "items": shop.services, "nextCursor": null, "watchCursor": "c1" });
    api.reply_by("listServices", move |_| {
        FakeResponse::new(200, page.clone())
    });
    for operation in [
        "listRoutes",
        "listVms",
        "listVolumes",
        "listDatabases",
        "listSecrets",
    ] {
        api.reply_by(operation, |_| {
            FakeResponse::new(200, json!({ "items": [] }))
        });
    }
    api.reply_by("getMe", |_| FakeResponse::new(200, common::me()));
    api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, common::organisations())
    });
    api.reply_by("listProjects", |_| {
        FakeResponse::new(200, common::projects())
    });
    api.reply_by("getProject", |_| FakeResponse::new(200, project()));
    api.reply_by("listProjectMembers", |_| admin());
    api.reply_by("getProjectCanvas", |_| {
        FakeResponse::new(200, json!({ "places": [] }))
    });
    let (window, _, _) = on_canvas(cx, &fixture, &shop, admin()).await;
    spoken(cx, window);
    let before = api.requests().len();
    stream.send(json!({ "version": 1, "type": "checkpoint", "cursor": "before" }));
    for second in 1..=40 {
        for (index, service) in shop.services.iter().enumerate() {
            let version = second * 100 + index;
            stream.send(json!({
                "version": 1, "type": "upsert", "cursor": version.to_string(),
                "subject": {
                    "kind": "service", "id": service["id"],
                    "organisationId": LAB, "projectId": PROJECT,
                },
                "resourceVersion": version, "resource": { "version": version },
            }));
        }
        thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        settle(cx);
    }
    let requests = api.requests();
    let during = &requests[before..];
    let watched = during
        .iter()
        .filter(|request| request.operation == "getService")
        .count();
    let polling = shop.services.len() * (40 / 5);
    eprintln!(
        "40 seconds, 20 machines, 100 services: {watched} detail requests with the watch, {polling} at five seconds; {} total requests after opening",
        during.len()
    );
    assert!(watched > 0 && during.len() < polling);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.operation == "watchResources")
            .count(),
        1
    );
}
