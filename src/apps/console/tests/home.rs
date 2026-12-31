//! Home, with a fake API: what it says of everything that runs, and where it
//! leads.

mod common;

use std::time::Duration;

use canaveral_console::{
    home::text as words,
    model::{route::Route, text},
    shell::Shell,
};
use canaveral_sdk::testing::FakeResponse;
use common::{Fixture, LAB, PROJECT, click, machine_id, open, settle, spoken, visit};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, test::TestWindowExt as _,
};
use serde_json::json;

async fn at_home(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Home);
    settle(cx);
    assert_eq!(route(cx, &shell), Route::Projects);
    (window, shell)
}

fn route(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Route {
    cx.update(|cx| shell.read(cx).route())
}

/// A cluster of five machines, for Home and for the cards on it.
fn cluster() -> Fixture {
    let fixture = Fixture::signed_in();
    fixture.answer_empty_project_extras();
    for _ in 0..2 {
        fixture.answer_cluster_summary(5);
    }
    // Home reads them for itself, and so do the cards.
    for _ in 0..2 {
        let routes = FakeResponse::new(200, common::routes());
        fixture.api.reply("listRoutes", routes);
    }
    for (operation, body) in [
        ("getHostname", common::hostname()),
        ("getProjectCanvas", json!({ "places": [] })),
    ] {
        fixture.api.reply(operation, FakeResponse::new(200, body));
    }
    fixture
}

#[gpui_kit::test]
async fn home_names_what_needs_a_look_and_leads_there(cx: &mut TestAppContext) {
    let fixture = cluster();
    let (window, shell) = at_home(cx, &fixture).await;
    let tree = spoken(cx, window);
    // Up to five are named without opening anything.
    assert!(!tree.contains(words::MORE_CONCERNS), "{tree}");
    for expected in [
        "4 things need a look. 5 machines · 7 services",
        "2 addresses",
        // A machine, an address without its service, and an app without room.
        "Maple, Machine, Away for 2 hours",
        "app.example.com, Example Website, Its service no longer",
        "render, Example Website, 0 of 2 healthy. No machine has enough room left",
        "Open project Example Website",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains("Everything is healthy"), "{tree}");

    fixture.answer_machine(5, &machine_id(3));
    // The map around it reads for itself.
    fixture.answer_cluster(5);
    click(cx, window, format!("look-at-{}", machine_id(3)));
    let maple = Route::Node(machine_id(3).parse().unwrap());
    assert_eq!(route(cx, &shell), maple);
}

#[gpui_kit::test]
async fn the_machines_and_the_projects_open_from_home(cx: &mut TestAppContext) {
    let fixture = cluster();
    let (window, shell) = at_home(cx, &fixture).await;
    fixture
        .api
        .reply_by("getVm", |_| FakeResponse::new(200, common::builder()));
    fixture.answer_every_read(12);
    visit(cx, window, &shell, Route::ClusterSummary);
    let tree = spoken(cx, window);
    assert!(tree.contains("Maple, Machine, Away for 2 hours"), "{tree}");
    assert!(tree.contains("Open the cluster. Processor"), "{tree}");
    assert!(tree.contains("machines measured"), "{tree}");
    click(cx, window, "open-cluster");
    assert_eq!(route(cx, &shell), Route::Nodes);
    visit(cx, window, &shell, Route::Home);
    click(cx, window, format!("open-{PROJECT}"));
    let website = Route::ProjectCanvas(LAB.parse().unwrap(), PROJECT.parse().unwrap());
    assert_eq!(route(cx, &shell), website);
}

#[gpui_kit::test]
async fn someone_without_machines_sees_only_what_they_run(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_home();
    let (window, _) = at_home(cx, &fixture).await;
    let tree = spoken(cx, window);
    // They cannot see inside every project of their organisations.
    assert!(tree.contains(words::NOTHING_SEEN), "{tree}");
    assert!(tree.contains("Open project Example Docs"), "{tree}");
    let machines = format!(r#""label": "{}""#, words::MACHINES);
    assert!(!tree.contains(&machines), "{tree}");
}

/// The API tells them which machine has a copy, but not of any machine.
#[gpui_kit::test]
async fn someone_without_machines_hears_that_their_app_is_healthy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let service = common::spread(0, "web", &[2]);
    let list = json!({ "items": [service], "nextCursor": null, "watchCursor": null });
    let canvas = json!({ "places": [] });
    for _ in 0..8 {
        for (operation, body) in [
            ("listServices", &list),
            ("getService", &service),
            ("getProjectCanvas", &canvas),
        ] {
            let answer = FakeResponse::new(200, body.clone());
            fixture.api.reply(operation, answer);
        }
    }
    fixture.answer_home();
    let (window, _) = at_home(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(words::SEEN_HEALTHY), "{tree}");
    assert!(!tree.contains("unknown state"), "{tree}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let headline = window.find("project-health");
        assert!(
            headline.visible(),
            "the health summary is visible on arrival"
        );
        assert!(
            headline
                .label()
                .is_some_and(|label| label.starts_with(words::SEEN_HEALTHY))
        );
    })
    .unwrap();
}

/// What could not be read may be broken.
#[gpui_kit::test]
async fn home_never_calls_healthy_what_it_could_not_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_home();
    let gone = FakeResponse::problem(500, "internal");
    fixture.api.reply("listNodes", gone);
    fixture.answer_metrics(Vec::new());
    let (window, _) = at_home(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(text::TRY_AGAIN), "{tree}");
    for claim in ["is healthy", words::NOTHING] {
        assert!(!tree.contains(claim), "{tree}");
    }
}

/// It may be hours old, and Home says how everything does now.
#[gpui_kit::test]
async fn home_does_not_repeat_on_return_that_everything_was_healthy(cx: &mut TestAppContext) {
    returns_while_one_list_is_slow(cx, "listServices").await;
}

#[gpui_kit::test]
async fn home_does_not_call_healthy_on_return_what_an_old_list_of_machines_says(
    cx: &mut TestAppContext,
) {
    returns_while_one_list_is_slow(cx, "listNodes").await;
}

async fn returns_while_one_list_is_slow(cx: &mut TestAppContext, list: &str) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture
        .api
        .reply_by("getMe", |_| FakeResponse::new(200, common::operator()));
    fixture.api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, common::organisations())
    });
    fixture
        .api
        .reply_by("listNodes", |_| FakeResponse::new(200, common::machines(2)));
    let (window, shell) = at_home(cx, &fixture).await;
    let healthy = "is healthy";
    let tree = spoken(cx, window);
    assert!(tree.contains(healthy), "{tree}");

    visit(cx, window, &shell, Route::Connection);
    cx.executor().advance_clock(Duration::from_secs(3_600));
    settle(cx);
    let slow = fixture.api.reply_later(list);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Projects, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    for seconds in [0, 5, 10] {
        cx.executor().advance_clock(Duration::from_secs(seconds));
        for _ in 0..50 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(1));
        }
        let tree = spoken(cx, window);
        assert!(!tree.contains(healthy), "{tree}");
        assert!(tree.contains(text::map::WORK_LOADING), "{tree}");
    }
    let answer = match list {
        "listNodes" => common::machines(2),
        _ => json!({ "items": [], "nextCursor": null }),
    };
    slow.send(FakeResponse::new(200, answer));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains(healthy), "{tree}");
    assert!(!tree.contains(text::map::WORK_LOADING), "{tree}");
}

/// The cards say it too, but nobody hears a card that they are not at.
#[gpui_kit::test]
async fn home_says_aloud_which_projects_it_could_not_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    for _ in 0..8 {
        let gone = FakeResponse::problem(500, "internal");
        fixture.api.reply("listRoutes", gone);
    }
    fixture.answer_home();
    let (window, _) = at_home(cx, &fixture).await;
    let aloud = common::said_aloud(cx, window);
    let once = "Could not read what is in 2 projects";
    assert!(aloud.iter().any(|said| said == once), "{aloud:?}");
}
