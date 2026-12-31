//! The Projects screens and who has access to a project, against a fake API
//! with made-up data.

mod common;

use std::time::Duration;

use canaveral_console::{
    model::{errors, live::LiveState, route::Route, text, text::projects as words},
    screens::{change_dialog::Stage, project::ProjectScreen},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id};
use common::{
    ADA, Fixture, GRACE_IN_PROJECT, LAB, LIN, PROJECT, click, dialog_open, open, operations, press,
    retype, settle, shop::Shop, spoken, visit,
};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
use serde_json::{Value, json};

const WORKS: &str = "7e000000-0000-4000-8000-000000000002";
const ADA_IN_PROJECT: &str = "8c000000-0000-4000-8000-000000000001";

/// Ada Example, signed in, on the Projects screen, which shows Example Lab.
async fn on_projects(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    fixture.answer_empty_projects();
    visit(cx, window, &shell, Route::Projects);
    (window, shell)
}

fn website() -> Route {
    Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap())
}

/// Ada Example on the screen of Example Website.
async fn on_website(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_projects(cx, fixture).await;
    fixture.answer_project();
    visit(cx, window, &shell, website());
    (window, shell)
}

fn route(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Route {
    cx.update(|cx| shell.read(cx).route())
}

fn project_screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ProjectScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project(LAB.parse().unwrap(), PROJECT.parse().unwrap())
            .expect("the project is on screen")
            .clone()
    })
}

fn stage(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Stage {
    let screen = project_screen(cx, shell);
    cx.update(|cx| {
        let dialog = screen.read(cx).dialog().expect("a dialog is open");
        dialog.read(cx).stage().clone()
    })
}

fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rfind(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation}"))
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|sent| *sent == operation)
        .count()
}

fn project_reads(fixture: &Fixture, organisation: &str) -> usize {
    let path = format!("/organisations/{organisation}/projects");
    fixture
        .api
        .requests()
        .iter()
        .filter(|request| request.operation == "listProjects" && request.path == path)
        .count()
}

fn member(id: &str, organisation_member: &str, name: &str, role: &str, version: u64) -> Value {
    json!({
        "id": id, "createdAt": 1_765_843_200, "version": version, "displayName": name,
        "organisationMemberId": organisation_member, "role": role,
        "project": { "organisationId": LAB, "projectId": PROJECT },
    })
}

#[gpui_kit::test]
async fn an_organisation_is_chosen_and_its_projects_are_listed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_projects(cx, &fixture).await;
    // The first organisation is chosen at first.
    assert_eq!(project_reads(&fixture, LAB), 1);
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Organisation, Example Lab""#,
        "Open project Example Website, Nothing in it yet",
        "Open project Example Docs, Nothing in it yet",
        // Ada Example owns Example Lab, so she may create a project in it.
        words::NEW,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    // Another organisation lists its own projects; this one has none.
    fixture.api.reply(
        "listProjects",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    common::choose(cx, window, "organisation-choice", "Example Works");
    settle(cx);
    assert_eq!(project_reads(&fixture, WORKS), 1);
    let projects = cx.update(|cx| {
        let screen = shell.read(cx).screens().projects().unwrap().read(cx);
        let choice = screen.choice().read(cx);
        choice.projects().unwrap().read(cx).state().clone()
    });
    assert_eq!(projects, LiveState::Empty);
    let tree = spoken(cx, window);
    assert!(tree.contains(words::EMPTY), "{tree}");
    // Ada Example is only a member of Example Works.
    assert!(!tree.contains(words::NEW), "{tree}");
}

fn page(items: &[Value]) -> FakeResponse {
    let page = json!({ "items": items, "nextCursor": null, "watchCursor": "c1" });
    FakeResponse::new(200, page)
}

#[gpui_kit::test]
async fn databases_and_secrets_make_a_project_preview_nonempty(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    fixture.answer_empty_projects();
    fixture.api.reply_by("listDatabases", |request| {
        if request.path.contains(PROJECT) {
            FakeResponse::new(200, common::databases())
        } else {
            page(&[])
        }
    });
    fixture.api.reply_by("listSecrets", |request| {
        if request.path.contains(PROJECT) {
            FakeResponse::new(200, common::secrets(1))
        } else {
            page(&[])
        }
    });
    fixture.api.reply(
        "getProjectCanvas",
        FakeResponse::new(200, json!({ "places": [] })),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    visit(cx, window, &shell, Route::Projects);
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Open project Example Website, No services, 2 databases, 2 secrets"),
        "{tree}"
    );
    assert!(
        tree.contains("Open project Example Docs, Nothing in it yet"),
        "{tree}"
    );
    assert_eq!(count(&fixture, "getProjectCanvas"), 1);
}

#[gpui_kit::test]
async fn a_card_says_what_is_in_its_project(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    let mut shop = Shop::new(12);
    shop.vm("builder", "ready", None);
    let routes = shop.routes;
    let services = shop.services;
    fixture.api.reply_by("listRoutes", move |request| {
        if request.path.split('/').any(|part| part == PROJECT) {
            page(&routes)
        } else {
            // Ada Example may use the other project, but not look into it.
            FakeResponse::problem(403, "forbidden")
        }
    });
    fixture.api.reply_by("listServices", move |request| {
        if request.path.split('/').any(|part| part == PROJECT) {
            page(&services)
        } else {
            FakeResponse::problem(403, "forbidden")
        }
    });
    fixture.api.reply("listVms", page(&shop.vms));
    fixture.api.reply("listVolumes", page(&shop.volumes));
    fixture.api.reply("listDatabases", page(&[]));
    let places = FakeResponse::new(200, json!({ "places": [] }));
    fixture.api.reply("getProjectCanvas", places);
    fixture
        .api
        .reply_by("getHostname", |_| FakeResponse::problem(404, "not_found"));
    visit(cx, window, &shell, Route::Projects);
    settle(cx);
    let tree = spoken(cx, window);
    let shop = "Open project Example Website, mailer: Keeps stopping, and 1 more, 6 of 7 healthy, 7 services, 1 virtual machine, 2 volumes, 3 addresses";
    let docs = format!("Open project Example Docs, {}", words::NOT_ADMIN);
    for expected in [shop, &docs] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert_eq!(count(&fixture, "listVolumes"), 1);
    // The small picture follows how people arranged it, also a large one.
    assert_eq!(count(&fixture, "getProjectCanvas"), 1);
}

#[gpui_kit::test]
async fn four_project_cards_keep_both_the_count_and_the_problem_in_view(cx: &mut TestAppContext) {
    use gpui_kit::{VisualTestContext, px, size, test::TestWindowExt as _};

    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let mut projects = common::projects();
    let items = projects["items"].as_array_mut().unwrap();
    for (number, name) in [(3, "Example Shop"), (4, "Example Tools")] {
        let mut project = common::project();
        project["id"] = json!(format!("9b000000-0000-4000-8000-{number:012}"));
        project["name"] = json!(name);
        items.push(project);
    }
    fixture
        .api
        .reply("listProjects", FakeResponse::new(200, projects));
    let shop = Shop::new(12);
    fixture.api.reply_by("listServices", move |request| {
        if request.path.contains(PROJECT) {
            page(&shop.services)
        } else {
            page(&[])
        }
    });
    for operation in [
        "listRoutes",
        "listVms",
        "listVolumes",
        "listDatabases",
        "listSecrets",
    ] {
        fixture.api.reply_by(operation, |_| page(&[]));
    }
    fixture.api.reply_by("getProjectCanvas", |_| {
        FakeResponse::new(200, json!({ "places": [] }))
    });
    visit(cx, window, &shell, Route::Projects);
    for width in [1280., 1000.] {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(900.)));
        settle(cx);
        let tree = spoken(cx, window);
        for project in [
            "Example Website",
            "Example Docs",
            "Example Shop",
            "Example Tools",
        ] {
            assert!(tree.contains(&format!("Open project {project}")), "{tree}");
        }
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let caption = window.find(format!("standing-{PROJECT}"));
            let wording = caption.label().expect("the caption has its wording");
            assert!(
                wording.split_once(", ").is_some_and(|(count, cause)| {
                    count.ends_with(" of 7 healthy") && cause.starts_with("mailer keeps stopping")
                }),
                "{width}: {wording}"
            );
            let cause = window
                .within(format!("standing-{PROJECT}"))
                .find("caption-cause");
            assert!(
                cause.visible() && cause.bounds().size.width >= px(80.),
                "{width}: {:?}",
                cause.bounds()
            );
            let card = window.within(format!("open-{PROJECT}"));
            let picture = card.find("project-picture-frame").bounds();
            let title = card.find("project-card-title").bounds();
            assert_eq!(title.left() - picture.left(), px(8.));
            assert_eq!(caption.bounds().left(), title.left());
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn a_card_says_that_its_project_could_not_be_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    fixture.answer_no_choice();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    fixture.api.reply_by("listRoutes", |request| {
        if request.path.split('/').any(|part| part == PROJECT) {
            FakeResponse::problem(500, "internal")
        } else {
            page(&[])
        }
    });
    for list in ["listServices", "listVms", "listVolumes", "listDatabases"] {
        fixture.api.reply(list, page(&[]));
    }
    visit(cx, window, &shell, Route::Projects);
    settle(cx);
    let tree = spoken(cx, window);
    let unread = format!("Open project Example Website, {}", words::NOT_READ);
    // The other one is read all the same.
    for expected in [&unread, "Open project Example Docs, Nothing in it yet"] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    let aloud = common::said_aloud(cx, window);
    let once = "Could not read what is in 1 project";
    assert!(aloud.iter().any(|said| said == once), "{aloud:?}");
    // The project itself opens all the same.
    for list in ["listRoutes", "listServices", "listVms", "listVolumes"] {
        fixture.api.reply(list, page(&[]));
    }
    fixture.answer_project();
    fixture.answer_empty_projects();
    fixture.api.reply_by("listRoutes", |_| page(&[]));
    fixture.answer_secrets();
    fixture.api.reply("listDatabases", page(&[]));
    click(cx, window, format!("open-{PROJECT}"));
    let canvas = Route::ProjectCanvas(LAB.parse().unwrap(), PROJECT.parse().unwrap());
    assert_eq!(route(cx, &shell), canvas);
}

/// The picture would not be of the canvas that opens. A cluster from before
/// places keeps none, so there it is right without.
#[gpui_kit::test]
async fn a_card_without_the_places_of_its_blocks_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    let shop = Shop::new(1);
    // The two cards can ask in any order.
    fixture.api.reply_by("getProjectCanvas", |request| {
        if request.path.contains(PROJECT) {
            FakeResponse::problem(500, "internal")
        } else {
            FakeResponse::problem(404, "not_found")
        }
    });
    for _ in 0..2 {
        fixture.api.reply("listRoutes", page(&shop.routes));
        fixture.api.reply("listServices", page(&shop.services));
        fixture.api.reply("listVms", page(&shop.vms));
        fixture.api.reply("listVolumes", page(&shop.volumes));
        fixture.api.reply("listDatabases", page(&[]));
    }
    visit(cx, window, &shell, Route::Projects);
    settle(cx);
    let tree = spoken(cx, window);
    let unread = format!("Open project Example Website, {}", words::NOT_READ);
    let docs = "Open project Example Docs, Service healthy, 1 service";
    for expected in [unread.as_str(), docs] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

/// A card must not go on saying that all is well once nobody can tell.
#[gpui_kit::test]
async fn a_card_says_when_what_it_shows_is_old(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let web = Shop::new(1).services[0].clone();
    let look = |fixture: &Fixture, website: FakeResponse| {
        fixture.api.reply_by("listRoutes", move |request| {
            if request.path.contains(PROJECT) {
                website.clone()
            } else {
                page(&[])
            }
        });
    };
    fixture.api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, common::organisations())
    });
    fixture.api.reply_by("listServices", move |request| {
        if request.path.contains(PROJECT) {
            page(std::slice::from_ref(&web))
        } else {
            page(&[])
        }
    });
    fixture.api.reply_by("getProjectCanvas", |_| {
        FakeResponse::new(200, json!({ "places": [] }))
    });
    let reread = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            for project in [PROJECT, "9b000000-0000-4000-8000-000000000002"] {
                canaveral_console::api::project_picture(
                    LAB.parse().unwrap(),
                    project.parse().unwrap(),
                    cx,
                )
                .update(cx, |live, cx| live.reload(cx));
            }
        });
        settle(cx);
        spoken(cx, window)
    };
    let healthy = "Open project Example Website, Service healthy, 1 service";
    let old = format!("Open project Example Website, {}, 1 service", words::OLD);
    let docs = "Open project Example Docs, Nothing in it yet";

    fixture.answer_projects();
    look(&fixture, page(&[]));
    visit(cx, window, &shell, Route::Projects);
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains(healthy), "{tree}");

    // One that fails says so, and does not keep the other from being read.
    look(&fixture, FakeResponse::problem(500, "internal"));
    let tree = reread(cx);
    assert!(tree.contains(&old) && tree.contains(docs), "{tree}");
    look(&fixture, page(&[]));
    let tree = reread(cx);
    assert!(tree.contains(healthy), "{tree}");

    // Nothing answers, so all of them are old.
    for _ in 0..2 {
        fixture.api.disconnect("listRoutes");
    }
    let tree = reread(cx);
    let docs = format!("Open project Example Docs, {}", words::OLD);
    assert!(tree.contains(&old) && tree.contains(&docs), "{tree}");
}

/// Every project can have a picture. Only the current page is read.
#[gpui_kit::test]
async fn only_the_first_projects_are_looked_into(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let projects: Vec<_> = (1..=14)
        .map(|number| {
            let mut project = common::project();
            project["id"] = json!(format!("9b000000-0000-4000-8000-{number:012}"));
            project["name"] = json!(format!("Example {number}"));
            project
        })
        .collect();
    fixture.api.reply("listProjects", page(&projects));
    for _ in 0..7 {
        fixture.answer_empty_projects();
    }
    visit(cx, window, &shell, Route::Projects);
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("Open project Example 12, Nothing in it yet"));
    assert!(!tree.contains("Open project Example 13"), "{tree}");
    assert_eq!(count(&fixture, "listDatabases"), 12);
    cx.update_window(window, |_, window, cx| {
        for _ in 0..80 {
            window.render_frame(cx);
            let previous = window.find("previous-projects");
            if previous.focused() == Some(true) {
                assert_eq!(previous.disabled(), Some(true));
                assert_eq!(
                    previous.label(),
                    Some("Previous projects. This is the first page.")
                );
                assert_eq!(
                    previous.bounds().top(),
                    window.find("next-projects").bounds().top()
                );
                assert!(window.find("blocked-reason").visible());
                window.press("enter", cx);
                return;
            }
            window.press("tab", cx);
        }
        panic!("the blocked previous-page button must keep its place in the Tab order");
    })
    .unwrap();
    common::scroll_to_end(cx, window);
    cx.update_window(window, |_, window, cx| {
        window.press("tab", cx);
        window.render_frame(cx);
        let previous = window.find("previous-projects");
        assert_ne!(previous.focused(), Some(true));
        assert!(previous.visible());
        assert!(previous.bounds().bottom() <= window.viewport_size().height);
        window.simulate_mouse_move(previous.bounds().center(), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_secs(2));
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let reason = window.find("blocked-hover-reason");
        assert!(reason.visible());
        assert_eq!(reason.label(), Some("This is the first page."));
    })
    .unwrap();
    assert_eq!(count(&fixture, "listDatabases"), 12);
    fixture.answer_empty_projects();
    common::click_far(cx, window, "next-projects");
    let next = spoken(cx, window);
    assert!(
        next.contains("Open project Example 13, Nothing in it yet"),
        "{next}"
    );
    assert_eq!(count(&fixture, "listDatabases"), 14);
}

fn forty_projects_of_twenty_services() -> Fixture {
    use std::collections::HashMap;
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply_by("getMe", |_| FakeResponse::new(200, common::operator()));
    let mut organisation = common::organisations()["items"][0].clone();
    organisation["projectCount"] = json!(40);
    fixture.api.reply_by("listOrganisations", move |_| {
        page(std::slice::from_ref(&organisation))
    });
    let mut projects = Vec::new();
    let mut listed = HashMap::new();
    let mut details = HashMap::new();
    for number in 1..=40 {
        let project_id = format!("9b000000-0000-4000-8000-{number:012}");
        let mut project = common::project();
        project["id"] = json!(project_id);
        project["name"] = json!(format!("Project {number}"));
        project["project"]["projectId"] = json!(project_id);
        projects.push(project);
        let mut services = Vec::new();
        for item in 1..=20 {
            let id = format!("2c000000-0000-4000-8000-{:012}", number * 100 + item);
            let name = format!("service-{item}");
            let mut service = common::healthy_service();
            service["id"] = json!(id);
            service["spec"]["name"] = json!(name);
            service["project"]["projectId"] = json!(project_id);
            details.insert(id, service.clone());
            service.as_object_mut().unwrap().remove("replicaSteps");
            services.push(service);
        }
        listed.insert(project_id, services);
    }
    fixture
        .api
        .reply_by("listProjects", move |_| page(&projects));
    fixture.api.reply_by("listServices", move |request| {
        let (_, path) = request.path.split_once("/projects/").unwrap();
        let project = path.split('/').next().unwrap();
        page(&listed[project])
    });
    fixture.api.reply_by("getService", move |request| {
        let service = request.path.rsplit('/').next().unwrap();
        FakeResponse::new(200, details[service].clone())
    });
    for operation in [
        "listRoutes",
        "listVolumes",
        "listVms",
        "listDatabases",
        "listSecrets",
    ] {
        fixture.api.reply_by(operation, |_| page(&[]));
    }
    fixture.api.reply_by("listNodeMetrics", |_| {
        FakeResponse::new(200, json!({ "nodes": [] }))
    });
    fixture
        .api
        .reply_by("listNodes", |_| FakeResponse::new(200, common::nodes()));
    fixture.api.reply_by("getProjectCanvas", |_| {
        FakeResponse::new(200, json!({ "places": [] }))
    });
    fixture
        .api
        .reply_by("listShownApps", |_| FakeResponse::problem(403, "forbidden"));
    fixture
}

fn watch_projects(fixture: &Fixture, with_stream: bool) -> Vec<canaveral_sdk::testing::FakeStream> {
    if !with_stream {
        fixture.api.reply_by("watchResources", |_| {
            FakeResponse::problem(404, "not_found")
        });
        return Vec::new();
    }
    (0..12)
        .map(|id| {
            let stream = fixture.api.accept("watchResources");
            stream.send(
                json!({ "version": 1, "type": "checkpoint", "cursor": format!("start-{id}") }),
            );
            stream
        })
        .collect()
}

fn quiet_minute(cx: &mut TestAppContext) {
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_secs(15));
        settle(cx);
    }
}

fn measured_requests(fixture: &Fixture) -> Vec<(String, String)> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation != "getMe" && request.operation != "watchResources")
        .map(|request| (request.operation, request.path))
        .collect()
}

async fn request_counts_for_overviews(cx: &mut TestAppContext, with_stream: bool) {
    use std::collections::{BTreeMap, BTreeSet};

    use gpui_kit::test::TestWindowExt as _;

    let fixture = forty_projects_of_twenty_services();
    let _streams = watch_projects(&fixture, with_stream);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let before = measured_requests(&fixture).len();
    visit(cx, window, &shell, Route::Projects);
    if with_stream {
        // Let the initial checkpoints arrive before measuring navigation away
        // from Projects.
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_millis(250));
            settle(cx);
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
    }
    settle(cx);
    let projects = measured_requests(&fixture).len();
    visit(cx, window, &shell, Route::ClusterSummary);
    settle(cx);
    let opened = measured_requests(&fixture);
    let mut scopes = BTreeMap::new();
    for (operation, path) in &opened[before..] {
        if path.contains("/projects/") {
            *scopes.entry((operation, path)).or_insert(0_u32) += 1;
        }
    }
    visit(cx, window, &shell, Route::Projects);
    let going_back = measured_requests(&fixture).len() - opened.len();
    quiet_minute(cx);
    let quiet_projects = measured_requests(&fixture).len() - opened.len() - going_back;

    visit(cx, window, &shell, Route::ClusterSummary);
    settle(cx);
    let at_cluster = measured_requests(&fixture).len();
    quiet_minute(cx);
    let quiet_cluster = measured_requests(&fixture).len() - at_cluster;

    let repeated = scopes.values().filter(|&&requests| requests > 1).count();
    let projects_first = projects - before;
    let cluster_first = opened.len() - projects;
    let rounds = if with_stream { 1 } else { 2 };
    eprintln!(
        "stream={with_stream}, Projects={projects_first}, Cluster={cluster_first}, Back={going_back}, quiet Projects={quiet_projects}, quiet Cluster={quiet_cluster}, repeated lists={repeated}"
    );
    let mut transition = BTreeMap::new();
    for (operation, _) in &opened[projects..] {
        *transition.entry(operation).or_insert(0_u32) += 1;
    }
    eprintln!("Cluster opening operations: {transition:?}");
    let quiet = measured_requests(&fixture);
    let mut by_operation = BTreeMap::new();
    for (operation, _) in &quiet[at_cluster..] {
        *by_operation.entry(operation).or_insert(0_u32) += 1;
    }
    eprintln!("Cluster quiet operations: {by_operation:?}");
    // Both summaries read four lists per project. Projects also reads two
    // extra lists and the arrangement for each of the twelve previews on its
    // current page.
    assert!(projects_first <= 40 * 4 + 12 * 3 + 8);
    assert!(cluster_first <= 4);
    assert_eq!(
        repeated, 0,
        "Projects and Cluster share the same project list reads"
    );
    assert_eq!(going_back, 0);
    assert!(quiet_projects <= rounds * (40 * 4 + 12 * 3 + 8));
    assert!(quiet_cluster <= rounds * (40 * 4 + 8));
    assert!(
        opened[before..]
            .iter()
            .all(|(operation, _)| { !matches!(operation.as_str(), "getService" | "getVm") })
    );
    if with_stream {
        let paths: BTreeSet<_> = quiet[at_cluster..].iter().collect();
        assert_eq!(
            paths.len(),
            quiet_cluster,
            "one read per path in a quiet minute"
        );
    }
}

#[gpui_kit::test]
async fn request_counts_for_forty_projects_of_twenty_services(cx: &mut TestAppContext) {
    request_counts_for_overviews(cx, false).await;
}

#[gpui_kit::test]
async fn request_counts_for_forty_projects_of_twenty_services_with_a_stream(
    cx: &mut TestAppContext,
) {
    request_counts_for_overviews(cx, true).await;
}

async fn request_counts_for_find(cx: &mut TestAppContext, with_stream: bool) {
    use std::collections::BTreeSet;

    let fixture = forty_projects_of_twenty_services();
    let _streams = watch_projects(&fixture, with_stream);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Connection);
    let before = measured_requests(&fixture).len();
    press(cx, window, &["secondary-k"]);
    let opened = measured_requests(&fixture);
    quiet_minute(cx);
    let quiet = measured_requests(&fixture);
    let reads = opened.len() - before;
    let quiet_reads = quiet.len() - opened.len();
    eprintln!("Find stream={with_stream}, opening={reads}, quiet minute={quiet_reads}");
    if with_stream {
        let distinct: BTreeSet<_> = opened[before..].iter().collect();
        assert_eq!(reads, distinct.len(), "no list is read twice to open Find");
        let distinct: BTreeSet<_> = quiet[opened.len()..].iter().collect();
        assert_eq!(
            quiet_reads,
            distinct.len(),
            "one read per list in a quiet minute"
        );
    } else {
        assert!(reads <= 205);
        assert_eq!(quiet_reads, 0);
    }
}

#[gpui_kit::test]
async fn find_request_budget_without_a_stream(cx: &mut TestAppContext) {
    request_counts_for_find(cx, false).await;
}

#[gpui_kit::test]
async fn find_request_budget_with_a_stream(cx: &mut TestAppContext) {
    request_counts_for_find(cx, true).await;
}

/// Requests in a minute in which every project reports a service each second.
async fn requests_while_all_report(route: Route, cx: &mut TestAppContext) -> usize {
    use gpui_kit::test::TestWindowExt as _;

    let fixture = forty_projects_of_twenty_services();
    fixture
        .api
        .reply_by("getProject", |_| FakeResponse::new(200, common::project()));
    fixture.api.reply_by("listProjectMembers", |_| {
        FakeResponse::new(200, common::project_members())
    });
    let streams = watch_projects(&fixture, true);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, route);
    let step = |cx: &mut TestAppContext| {
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        settle(cx);
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    for _ in 0..20 {
        step(cx);
    }
    let before = measured_requests(&fixture).len();
    for second in 1..=60 {
        let followed = fixture.api.requests();
        let followed = followed
            .iter()
            .filter(|request| request.operation == "watchResources");
        for (index, stream) in streams.iter().take(followed.count()).enumerate() {
            for number in 1..=40 {
                let version = second * 100 + number;
                stream.send(json!({
                    "version": 1, "type": "upsert", "cursor": format!("{index}-{version}"),
                    "subject": {
                        "kind": "service",
                        "id": format!("2c000000-0000-4000-8000-{:012}", number * 100 + 1),
                        "projectId": format!("9b000000-0000-4000-8000-{number:012}"),
                        "organisationId": LAB,
                    },
                    "resourceVersion": version, "resource": {},
                }));
            }
        }
        step(cx);
    }
    let requests = measured_requests(&fixture);
    let mut lists = std::collections::BTreeMap::new();
    for (operation, path) in &requests[before..] {
        *lists.entry((operation, path)).or_insert(0_usize) += 1;
    }
    let mut operations = std::collections::BTreeMap::new();
    for ((operation, _), times) in &lists {
        *operations.entry(operation).or_insert(0) += times;
    }
    let most = lists.values().max().copied().unwrap_or_default();
    let count = requests.len() - before;
    eprintln!(
        "{route:?} while all report: {count} requests, one list at most {most} times, {operations:?}"
    );
    if matches!(route, Route::Home | Route::Projects | Route::ClusterSummary) {
        // A safety round of its own can come between those of the reports.
        assert!(most <= 60 / 8 + 2, "{lists:?}");
    }
    assert!(count > 0);
    count
}

#[gpui_kit::test]
async fn home_reads_each_list_once_in_eight_seconds_of_reports(cx: &mut TestAppContext) {
    assert!(requests_while_all_report(Route::Home, cx).await < 650);
}

#[gpui_kit::test]
async fn cluster_reads_each_list_once_in_eight_seconds_of_reports(cx: &mut TestAppContext) {
    assert!(requests_while_all_report(Route::ClusterSummary, cx).await < 650);
}

#[gpui_kit::test]
async fn services_reads_only_its_own_list_while_all_report(cx: &mut TestAppContext) {
    assert!(requests_while_all_report(Route::Services, cx).await <= 40);
}

#[gpui_kit::test]
async fn a_canvas_reads_only_its_own_service_while_all_report(cx: &mut TestAppContext) {
    let project = "9b000000-0000-4000-8000-000000000001";
    let canvas = Route::ProjectCanvas(LAB.parse().unwrap(), project.parse().unwrap());
    assert!(requests_while_all_report(canvas, cx).await <= 60);
}

#[gpui_kit::test]
async fn projects_hears_of_a_service_on_another_page(cx: &mut TestAppContext) {
    overview_hears_of_a_service(Route::Projects, cx).await;
}

#[gpui_kit::test]
async fn cluster_hears_of_a_service_in_an_unopened_project(cx: &mut TestAppContext) {
    overview_hears_of_a_service(Route::ClusterSummary, cx).await;
}

async fn overview_hears_of_a_service(overview: Route, cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    let fixture = forty_projects_of_twenty_services();
    if overview == Route::Projects {
        fixture
            .api
            .reply_by("getMe", |_| FakeResponse::new(200, common::me()));
    }
    let streams = watch_projects(&fixture, true);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, overview);
    assert!(!spoken(cx, window).contains("Open project Project 40"));
    let id = "9b000000-0000-4000-8000-000000000040";
    let service_id = "2c000000-0000-4000-8000-000000004001";
    let before = || {
        fixture
            .api
            .requests()
            .iter()
            .filter(|request| request.operation == "listServices" && request.path.contains(id))
            .count()
    };
    assert!(before() > 0, "{overview:?} counted that project");
    let stream_index = fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation == "watchResources")
        .enumerate()
        .filter_map(|(index, request)| {
            request
                .query
                .contains(&("organisationId".into(), LAB.into()))
                .then_some(index)
        })
        .last()
        .expect("the overview follows the organisation");
    let mut project = common::project();
    project["id"] = json!(id);
    project["name"] = json!("Project 40");
    project["project"]["projectId"] = json!(id);
    fixture.api.reply_by("getProject", move |_| {
        FakeResponse::new(200, project.clone())
    });
    fixture.api.reply_by("listSecrets", |_| page(&[]));
    fixture.api.reply_by("listProjectMembers", |_| {
        FakeResponse::new(200, common::project_members())
    });
    let mut created = common::healthy_service();
    created["id"] = json!(service_id);
    created["version"] = json!(15);
    created["spec"]["name"] = json!("new-in-project-forty");
    created["project"]["projectId"] = json!(id);
    let detail = created.clone();
    created.as_object_mut().unwrap().remove("replicaSteps");
    // The first report after a quiet time is read at once.
    for _ in 0..8 {
        cx.executor().advance_clock(Duration::from_secs(1));
        settle(cx);
    }
    let last = before();
    let delayed = fixture.api.reply_later("listServices");
    streams[stream_index].send(json!({
        "version": 1, "type": "upsert", "cursor": "project-forty",
        "subject": { "kind": "service", "id": service_id, "projectId": id, "organisationId": LAB },
        "resourceVersion": 15, "resource": {},
    }));
    for _ in 0..50 {
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        if before() > last {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert_eq!(
        before(),
        last + 1,
        "{overview:?} refreshed the reported project"
    );
    cx.executor().advance_clock(Duration::from_millis(500));
    delayed.send(page(&[created]));
    settle(cx);
    fixture
        .api
        .reply("getService", FakeResponse::new(200, detail));
    let canvas = Route::ProjectCanvas(LAB.parse().unwrap(), id.parse().unwrap());
    visit(cx, window, &shell, canvas);
    let tree = spoken(cx, window);
    assert!(
        tree.contains("new-in-project-forty"),
        "on {:?}, last project list was at {} with requests {:?}: {tree}",
        route(cx, &shell),
        before(),
        operations(&fixture)
            .into_iter()
            .rev()
            .take(17)
            .collect::<Vec<_>>(),
    );
}

#[gpui_kit::test]
async fn services_refreshes_a_list_inherited_from_projects_after_five_seconds(
    cx: &mut TestAppContext,
) {
    let fixture = forty_projects_of_twenty_services();
    let _streams = watch_projects(&fixture, false);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Projects);
    cx.executor().advance_clock(Duration::from_secs(6));
    settle(cx);
    let before = measured_requests(&fixture).len();
    visit(cx, window, &shell, Route::Services);
    assert!(
        measured_requests(&fixture)[before..]
            .iter()
            .any(|(operation, _)| operation == "listServices")
    );
}

#[gpui_kit::test]
async fn an_unavailable_project_picture_keeps_the_previous_read_time_and_retries(
    cx: &mut TestAppContext,
) {
    use canaveral_console::api::project_picture;

    let fixture = forty_projects_of_twenty_services();
    let _streams = watch_projects(&fixture, false);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Projects);
    let project = "9b000000-0000-4000-8000-000000000001".parse().unwrap();
    let picture = cx.update(|cx| project_picture(LAB.parse().unwrap(), project, cx));
    settle(cx);
    let before = cx.update(|cx| picture.read(cx).last_read().unwrap().at);

    fixture
        .api
        .reply("listRoutes", FakeResponse::problem(503, "unavailable"));
    cx.update(|cx| picture.update(cx, |live, cx| live.reload(cx)));
    settle(cx);
    cx.update(|cx| {
        let last = picture.read(cx).last_read().unwrap();
        assert_eq!(last.at, before);
        assert!(last.failed.is_some());
    });
    cx.executor().advance_clock(Duration::from_secs(15));
    settle(cx);
    cx.update(|cx| {
        let last = picture.read(cx).last_read().unwrap();
        assert!(last.at > before);
        assert!(last.failed.is_none());
    });
}

#[gpui_kit::test]
async fn without_organisations_there_is_nothing_to_choose(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Projects);
    let tree = spoken(cx, window);
    for paragraph in text::permanent::NO_ORGANISATION {
        assert!(tree.contains(paragraph), "{tree}");
    }
    assert_eq!(count(&fixture, "listProjects"), 0);
}

#[gpui_kit::test]
async fn an_owner_creates_a_project(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_projects(cx, &fixture).await;
    click(cx, window, "new-project");
    assert!(spoken(cx, window).contains("first admin of the new project"));
    let dialog = cx.update(|cx| {
        let screen = shell.read(cx).screens().projects().unwrap().read(cx);
        screen.dialog().expect("the dialog is open")
    });
    let name = cx.update(|cx| dialog.read(cx).fields()[0].clone());
    retype(cx, window, &name, "Example Shop");
    let mut created = common::project();
    created["name"] = json!("Example Shop");
    fixture
        .api
        .reply("createProject", FakeResponse::new(201, created));
    fixture.answer_projects();
    fixture.answer_empty_projects();
    click(cx, window, "submit");
    let create = request(&fixture, "createProject");
    assert_eq!(create.body["name"], "Example Shop");
    // The first admin's access gets an ID of its own.
    let first_admin: Id = create.body["firstOwnerId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(first_admin.to_string(), ADA);
    assert!(create.path.contains(LAB));
    assert!(!dialog_open(cx, window));
    assert_eq!(project_reads(&fixture, LAB), 2);
}

#[gpui_kit::test]
async fn a_project_opens_and_back_and_forward_work(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    assert_eq!(route(cx, &shell), website());
    common::click_within(cx, window, "project-technical", "toggle");
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Project settings""#,
        "People, 2",
        "Keys, 1",
        "Example Website",
        PROJECT,
        "Ada Example, Admin",
        "Grace Example, Member",
        words::ROLE_HISTORY_EMPTY,
        "Deploy, Created 15 December 2025, Read the project, Change permanent workloads",
        words::GRANT,
        words::NEW_KEY,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    fixture.answer_empty_projects();
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_back(window, cx));
    })
    .unwrap();
    settle(cx);
    assert_eq!(route(cx, &shell), Route::Projects);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_forward(window, cx));
    })
    .unwrap();
    settle(cx);
    assert_eq!(route(cx, &shell), website());
    // Both screens reuse their recent answers.
    assert_eq!(count(&fixture, "listRoutes"), 2);
    assert_eq!(count(&fixture, "getProject"), 1);
    assert_eq!(project_reads(&fixture, LAB), 1);
}

#[gpui_kit::test]
async fn a_project_renamed_meanwhile_is_read_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    click(cx, window, "rename-project");
    let screen = project_screen(cx, &shell);
    let name = cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[0].clone());
    assert_eq!(common::value(cx, &name), "Example Website");
    retype(cx, window, &name, "Example Site");
    fixture.api.reply(
        "editProject",
        FakeResponse::problem(412, "version_conflict"),
    );
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, common::project()));
    fixture.answer_projects();
    fixture.answer_empty_projects();
    click(cx, window, "submit");
    let edit = request(&fixture, "editProject");
    assert_eq!(edit.body, json!({ "name": "Example Site" }));
    assert_eq!(edit.expected_version, Some(3));
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHANGED_MEANWHILE))
    );
    assert_eq!(count(&fixture, "getProject"), 2);
}

#[gpui_kit::test]
async fn enter_twice_on_delete_deletes_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    click(cx, window, "settings-section-4");
    click(cx, window, "delete-project");
    assert!(dialog_open(cx, window));
    // The first Enter opened the dialog. The second one is on Cancel.
    press(cx, window, &["enter"]);
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "deleteProject"), 0);

    // The dangerous button also refuses deletion until the name is typed.
    click(cx, window, "settings-section-4");
    click(cx, window, "delete-project");
    press(cx, window, &["shift-tab", "enter"]);
    assert_eq!(count(&fixture, "deleteProject"), 0);
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::REMOVAL_NAME_DIFFERS))
    );
    let screen = project_screen(cx, &shell);
    let name = cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[0].clone());
    common::type_into(cx, window, &name, "Example Website");
    fixture.api.reply(
        "deleteProject",
        FakeResponse::problem(409, "parent_not_empty"),
    );
    press(cx, window, &["enter"]);
    assert_eq!(count(&fixture, "deleteProject"), 1);
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::PROJECT_NOT_EMPTY))
    );
}

#[gpui_kit::test]
async fn a_project_that_is_not_empty_is_not_deleted(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    assert_eq!(common::screen_title(cx, window), "Settings");
    // The screen carries the project's name, and so does the dialog.
    let named = |tree: &str| tree.matches(r#": "Example Website""#).count();
    let before = named(&spoken(cx, window));
    click(cx, window, "settings-section-4");
    click(cx, window, "delete-project");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::DELETE_INTRO));
    assert!(tree.contains(words::DELETE_LOST));
    assert_eq!(named(&tree), before + 1, "{tree}");
    let screen = project_screen(cx, &shell);
    let name = cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[0].clone());
    common::type_into(cx, window, &name, "Example Website");
    fixture.api.reply(
        "deleteProject",
        FakeResponse::problem(409, "parent_not_empty"),
    );
    click(cx, window, "submit");
    assert_eq!(request(&fixture, "deleteProject").expected_version, Some(3));
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::PROJECT_NOT_EMPTY))
    );
    assert!(spoken(cx, window).contains(errors::PROJECT_NOT_EMPTY.what.as_ref()));
    assert_eq!(route(cx, &shell), website());

    // Once it is empty, the deletion goes through and the Console goes back
    // to the projects.
    fixture
        .api
        .reply("deleteProject", FakeResponse::new(204, Value::Null));
    fixture
        .api
        .reply("getProject", FakeResponse::problem(404, "not_found"));
    fixture.answer_projects();
    fixture.answer_empty_projects();
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert_eq!(route(cx, &shell), Route::Projects);
    assert_eq!(project_reads(&fixture, LAB), 2);
}

#[gpui_kit::test]
async fn access_is_granted_to_a_candidate(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    click(cx, window, "settings-section-1");
    click(cx, window, "grant-access");
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Lin Example""#,
        r#""label": "Admin""#,
        r#""label": "Member""#,
        words::ROLE_INTRO,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // Nothing is said about a role before one is chosen.
    assert!(!tree.contains(words::ADMIN_ALLOWS), "{tree}");
    assert!(!tree.contains(words::MEMBER_ALLOWS), "{tree}");
    assert!(!tree.contains(r#""label": "Viewer""#), "{tree}");
    // A member and a role are both needed.
    click(cx, window, format!("candidate-{LIN}"));
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHOICE_MISSING))
    );
    click(cx, window, "project-role-member");
    assert!(spoken(cx, window).contains(words::MEMBER_ALLOWS));
    assert_eq!(count(&fixture, "createProjectMember"), 0);
    fixture.api.reply(
        "createProjectMember",
        FakeResponse::new(
            201,
            member(
                "8c000000-0000-4000-8000-000000000003",
                LIN,
                "Lin Example",
                "member",
                1,
            ),
        ),
    );
    let mut members = common::project_members();
    members["items"].as_array_mut().unwrap().push(member(
        "8c000000-0000-4000-8000-000000000003",
        LIN,
        "Lin Example",
        "member",
        1,
    ));
    fixture
        .api
        .reply("listProjectMembers", FakeResponse::new(200, members));
    fixture.api.reply(
        "listGrantCandidates",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    fixture.answer_role_history();
    click(cx, window, "submit");
    let grant = request(&fixture, "createProjectMember");
    assert_eq!(
        grant.body,
        json!({ "organisationMemberId": LIN, "role": "member" })
    );
    assert!(grant.operation_id.is_some());
    assert_eq!(count(&fixture, "listProjectRoleChanges"), 2);
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("Lin Example, Member"), "{tree}");
    // Nobody is left to grant access to.
    assert!(tree.contains(words::CANDIDATES_EMPTY), "{tree}");
    let candidates = request(&fixture, "listGrantCandidates");
    assert!(
        candidates
            .query
            .contains(&("organisationId".to_owned(), LAB.to_owned()))
    );
}

#[gpui_kit::test]
async fn a_role_is_changed_and_access_removed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, _) = on_website(cx, &fixture).await;
    click(cx, window, "settings-section-1");
    common::row_action(
        cx,
        window,
        &format!("grant-{GRACE_IN_PROJECT}"),
        &format!("grant-role-{GRACE_IN_PROJECT}"),
    );
    let tree = spoken(cx, window);
    assert!(tree.contains(words::ROLE_INTRO), "{tree}");
    assert!(tree.contains(r#""label": "Admin""#), "{tree}");
    assert!(!tree.contains(r#""label": "Viewer""#), "{tree}");
    assert!(tree.contains(words::MEMBER_ALLOWS), "{tree}");
    // The dialog says what the role allows before it is confirmed.
    click(cx, window, "project-role-admin");
    let tree = spoken(cx, window);
    assert!(tree.contains(r#""Grace Example""#), "{tree}");
    assert!(tree.contains(words::ADMIN_ALLOWS), "{tree}");
    assert!(!tree.contains(words::MEMBER_ALLOWS), "{tree}");
    assert_eq!(count(&fixture, "editProjectMember"), 0);
    let updated = member(GRACE_IN_PROJECT, common::GRACE, "Grace Example", "admin", 5);
    fixture
        .api
        .reply("editProjectMember", FakeResponse::new(200, updated.clone()));
    let answer_access = |members| {
        fixture
            .api
            .reply("listProjectMembers", FakeResponse::new(200, members));
        fixture.api.reply(
            "listGrantCandidates",
            FakeResponse::new(200, common::grant_candidates()),
        );
        fixture.answer_role_history();
    };
    let mut members = common::project_members();
    members["items"][1] = updated;
    answer_access(members.clone());
    click(cx, window, "submit");
    let edit = request(&fixture, "editProjectMember");
    assert_eq!(edit.body, json!({ "role": "admin" }));
    assert_eq!(edit.expected_version, Some(4));
    assert!(!dialog_open(cx, window));

    click(cx, window, "settings-section-1");
    common::row_action(
        cx,
        window,
        &format!("grant-{GRACE_IN_PROJECT}"),
        &format!("grant-remove-{GRACE_IN_PROJECT}"),
    );
    assert!(spoken(cx, window).contains(words::REMOVE_INTRO));
    fixture
        .api
        .reply("deleteProjectMember", FakeResponse::new(204, Value::Null));
    members["items"].as_array_mut().unwrap().pop();
    answer_access(members);
    click(cx, window, "submit");
    let delete = request(&fixture, "deleteProjectMember");
    assert!(delete.path.ends_with(GRACE_IN_PROJECT));
    assert_eq!(delete.expected_version, Some(5));
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "listProjectMembers"), 3);
}

#[gpui_kit::test]
async fn unknown_roles_require_an_explicit_choice(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let unknown = "8c000000-0000-4000-8000-000000000003";
    let mut members = common::project_members();
    members["items"].as_array_mut().unwrap().push(member(
        unknown,
        LIN,
        "Lin Example",
        "auditor",
        1,
    ));
    fixture
        .api
        .reply("listProjectMembers", FakeResponse::new(200, members));
    let (window, shell) = on_website(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains("Lin Example, Unknown role"), "{tree}");

    click(cx, window, "settings-section-1");
    common::row_action(
        cx,
        window,
        &format!("grant-{unknown}"),
        &format!("grant-role-{unknown}"),
    );
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHOICE_MISSING))
    );
    click(cx, window, "cancel");
    assert_eq!(count(&fixture, "editProjectMember"), 0);
}

#[gpui_kit::test]
async fn last_admin_refusals_name_the_project_role(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, shell) = on_website(cx, &fixture).await;
    click(cx, window, "settings-section-1");
    for (action, operation) in [
        ("role", "editProjectMember"),
        ("remove", "deleteProjectMember"),
    ] {
        common::row_action(
            cx,
            window,
            &format!("grant-{ADA_IN_PROJECT}"),
            &format!("grant-{action}-{ADA_IN_PROJECT}"),
        );
        if action == "role" {
            click(cx, window, "project-role-member");
        }
        fixture
            .api
            .reply(operation, FakeResponse::problem(409, "last_admin"));
        click(cx, window, "submit");
        assert_eq!(
            stage(cx, &shell),
            Stage::Editing(Some(errors::LAST_PROJECT_ADMIN))
        );
        let tree = spoken(cx, window);
        assert!(tree.contains("last admin"), "{tree}");
        assert!(tree.contains("Make someone else an admin first."), "{tree}");
        click(cx, window, "cancel");
    }
}

#[gpui_kit::test]
async fn the_organisation_is_chosen_from_the_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let (window, _) = on_projects(cx, &fixture).await;
    // The choice is one Tab stop, which names the organisation chosen.
    let chosen = "Organisation, Example Lab";
    let tree = common::walk::Tree::read(cx, window);
    let choice = tree
        .nodes
        .iter()
        .find(|node| node.name == chosen)
        .expect("the current organisation is announced");
    assert!(common::walk::go_to(cx, window, choice));
    fixture.api.reply(
        "listProjects",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    common::press(cx, window, &["enter"]);
    common::press(cx, window, &["down", "down", "enter"]);
    assert_eq!(common::focused(cx, window), "Organisation, Example Works");
    assert_eq!(project_reads(&fixture, WORKS), 1);
}

#[gpui_kit::test]
async fn role_history_lists_changes_across_pages(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let mut newest = json!({
        "id": "8c000000-0000-4000-8000-000000000022",
        "project": {"organisationId": LAB, "projectId": PROJECT},
        "organisationMemberId": common::GRACE,
        "displayName": "Grace Example",
        "changedBy": {"organisationMemberId": common::ADA_IN_LAB, "displayName": "Ada Example"},
        "from": "member", "to": "admin", "changedAt": 1_765_756_800,
    });
    let mut oldest = newest.clone();
    oldest["id"] = json!("8c000000-0000-4000-8000-000000000021");
    oldest["from"] = Value::Null;
    oldest["to"] = json!("member");
    oldest["displayName"] = Value::Null;
    let mut removed = newest.clone();
    removed["id"] = json!("8c000000-0000-4000-8000-000000000023");
    removed["from"] = json!("admin");
    removed["to"] = Value::Null;
    removed["displayName"] = json!("Lin Example");
    newest["changedAt"] = json!(1_765_756_860);
    for page in [
        json!({"items": [newest, removed], "nextCursor": "older", "watchCursor": null}),
        json!({"items": [oldest], "nextCursor": null, "watchCursor": null}),
    ] {
        fixture
            .api
            .reply("listProjectRoleChanges", FakeResponse::new(200, page));
    }
    let (window, _) = on_website(cx, &fixture).await;
    let tree = spoken(cx, window);
    for expected in [
        words::ROLE_HISTORY.to_string(),
        "Ada Example changed Grace Example from Member to Admin, 15 December 2025, 00:01 UTC"
            .into(),
        "Ada Example changed Lin Example from Admin to No access".into(),
        format!(
            "Ada Example changed {} from No access to Member",
            common::GRACE
        ),
    ] {
        assert!(tree.contains(&expected), "lacks {expected}: {tree}");
    }
    assert_eq!(count(&fixture, "listProjectRoleChanges"), 2);
    let next = request(&fixture, "listProjectRoleChanges");
    assert_eq!(
        next.path,
        format!("/organisations/{LAB}/projects/{PROJECT}/role-changes")
    );
    assert_eq!(next.query, vec![("cursor".into(), "older".into())]);
}

#[gpui_kit::test]
async fn role_history_is_hidden_when_project_members_cannot_be_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::problem(403, "forbidden"),
    );
    let (window, _) = on_website(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(!tree.contains(words::ROLE_HISTORY), "{tree}");
    assert_eq!(count(&fixture, "listProjectRoleChanges"), 0);
}

#[gpui_kit::test]
async fn role_history_reports_its_own_error_when_members_can_be_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    fixture.api.reply(
        "listProjectRoleChanges",
        FakeResponse::problem(403, "forbidden"),
    );
    let (window, _) = on_website(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(words::ROLE_HISTORY), "{tree}");
    assert!(tree.contains("Try again"), "{tree}");
    assert!(tree.contains("Grace Example, Member"), "{tree}");
}

#[gpui_kit::test]
async fn only_organisations_of_ones_own_are_offered(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    // The operator can choose only the organisation they belong to.
    let mut operator = common::operator();
    operator["memberships"]
        .as_array_mut()
        .unwrap()
        .retain(|membership| membership["organisationId"] == WORKS);
    fixture.api.reply("getMe", FakeResponse::new(200, operator));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    fixture.api.reply_by("listProjects", |request| {
        if request.path.contains(WORKS) {
            page(&[])
        } else {
            FakeResponse::problem(403, "forbidden")
        }
    });
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Projects);
    assert_eq!(project_reads(&fixture, WORKS), 1);
    let tree = spoken(cx, window);
    assert!(tree.contains("Organisation, Example Works"), "{tree}");
    // The other one is in the menu, with why it cannot be chosen.
    let refused = format!("Example Lab. {}", text::permanent::NOT_A_MEMBER);
    let before = count(&fixture, "listProjects");
    common::choose(cx, window, "organisation-choice", &refused);
    assert_eq!(count(&fixture, "listProjects"), before);
    assert!(spoken(cx, window).contains("Organisation, Example Works"));
}

#[gpui_kit::test]
async fn the_other_screens_follow_the_project_that_was_opened(cx: &mut TestAppContext) {
    const DOCS: &str = "9b000000-0000-4000-8000-000000000002";
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    fixture.answer_no_choice();
    let (window, shell) = on_projects(cx, &fixture).await;
    fixture.answer_project();
    let empty = json!({ "items": [], "nextCursor": null, "watchCursor": "v" });
    // A project opens on its canvas, which reads all that is in it.
    for operation in [
        "listRoutes",
        "listServices",
        "listVms",
        "listVolumes",
        "listDatabases",
    ] {
        fixture
            .api
            .reply(operation, FakeResponse::new(200, empty.clone()));
    }
    let places = FakeResponse::new(200, json!({ "places": [] }));
    fixture.api.reply("getProjectCanvas", places);
    fixture.answer_secrets();
    click(cx, window, format!("open-{DOCS}"));
    for (route, operation) in [
        (Route::VirtualMachines, "listVms"),
        (Route::Routes, "listRoutes"),
    ] {
        fixture
            .api
            .reply(operation, FakeResponse::new(200, empty.clone()));
        fixture
            .api
            .reply("listHostnameClaims", FakeResponse::new(200, empty.clone()));
        fixture
            .api
            .reply("listServices", FakeResponse::new(200, empty.clone()));
        visit(cx, window, &shell, route);
        // The screen can reuse the canvas read even if another card answers later.
        assert!(
            fixture
                .api
                .requests()
                .iter()
                .any(|request| request.operation == operation && request.path.contains(DOCS))
        );
        assert!(spoken(cx, window).contains("Project, Example Docs"));
    }
    // One choice, so the projects are not read again for each screen.
    assert_eq!(project_reads(&fixture, LAB), 1);

    // Another choice lasts only until the project is opened again. Both
    // screens follow it each time.
    for _ in 0..2 {
        for operation in [
            "listVms",
            "listRoutes",
            "listHostnameClaims",
            "listServices",
        ] {
            fixture
                .api
                .reply(operation, FakeResponse::new(200, empty.clone()));
        }
    }
    visit(cx, window, &shell, Route::VirtualMachines);
    common::choose(cx, window, "project-choice", "Example Website");
    assert!(spoken(cx, window).contains("Project, Example Website"));
    // The cards reuse their answers while the canvas checks access again.
    visit(cx, window, &shell, Route::Projects);
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::new(200, common::project_members()),
    );
    fixture.answer_no_choice();
    click(cx, window, format!("open-{DOCS}"));
    visit(cx, window, &shell, Route::VirtualMachines);
    assert!(spoken(cx, window).contains("Project, Example Docs"));
}

#[gpui_kit::test]
async fn someone_with_access_is_not_offered_it_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    // The installation offers Grace Example too, who has access.
    let mut candidates = common::grant_candidates();
    let mut grace = candidates["items"][0].clone();
    grace["membershipId"] = json!(common::GRACE);
    grace["displayName"] = json!("Grace Example");
    candidates["items"].as_array_mut().unwrap().push(grace);
    fixture
        .api
        .reply("listGrantCandidates", FakeResponse::new(200, candidates));
    let (window, _) = on_website(cx, &fixture).await;
    let named = |tree: &str| tree.matches(r#""label": "Grace Example""#).count();
    let before = named(&spoken(cx, window));
    click(cx, window, "settings-section-1");
    click(cx, window, "grant-access");
    let tree = spoken(cx, window);
    assert!(tree.contains(r#""label": "Lin Example""#), "{tree}");
    assert_eq!(named(&tree), before, "{tree}");
}

#[gpui_kit::test]
async fn with_access_for_everyone_nobody_is_offered(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.answer_me();
    let mut candidates = common::grant_candidates();
    let grace = &mut candidates["items"][0];
    grace["membershipId"] = json!(common::GRACE);
    grace["displayName"] = json!("Grace Example");
    fixture
        .api
        .reply("listGrantCandidates", FakeResponse::new(200, candidates));
    let (window, _) = on_website(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(words::CANDIDATES_EMPTY), "{tree}");
    assert!(!tree.contains(words::GRANT), "{tree}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let access = window.find("access").bounds();
        let note = window.find("grant-candidates-notice").bounds();
        assert_eq!(note.left(), access.left());
        assert!(note.top() > access.top());
    })
    .unwrap();
}

#[cfg(feature = "daemon-integration")]
#[path = "projects/installed.rs"]
mod installed;
