//! The Nodes and Node screens, with a fake API and an opt-in local daemon.

mod common;
#[cfg(feature = "daemon-integration")]
#[path = "nodes/revocation.rs"]
mod revocation;

use canaveral_console::{
    model::{
        errors,
        route::Route,
        text::{map, nodes as words},
    },
    screens::{change_dialog::Stage, node::NodeScreen},
    shell::Shell,
};
use canaveral_sdk::{ErrorCode, testing::FakeResponse};
use common::{
    Fixture, NODE_ONE, NODE_TWO, click, dialog_open, open, operations, press, retype, settle,
    spoken, visit,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::json;

fn node_one() -> Route {
    Route::Node(NODE_ONE.parse().unwrap())
}

async fn on_nodes(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    (window, shell)
}

async fn on_node_one(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_operator();
    fixture.answer_nodes();
    fixture.answer_node();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, node_one());
    (window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<NodeScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .node(NODE_ONE.parse().unwrap())
            .unwrap()
            .clone()
    })
}

fn stage(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Stage {
    let screen = screen(cx, shell);
    cx.update(|cx| {
        let dialog = screen.read(cx).dialog().expect("the dialog is open");
        dialog.read(cx).stage().clone()
    })
}

/// How often `operation` was sent.
fn reads(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|asked| *asked == operation)
        .count()
}

/// The request of `operation`, the last one sent.
fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rev()
        .find(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation} in {:?}", operations(fixture)))
}

#[gpui_kit::test]
async fn an_operator_lists_the_nodes_and_opens_one(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_nodes();
    let (window, shell) = on_nodes(cx, &fixture).await;
    let tree = spoken(cx, window);
    for expected in [
        "Node One. Runs the cluster · 8 CPUs · 16 GB. Healthy. Processor 19% reserved. Memory 13% reserved. Disk 100 of 200 GB used",
        "Node Two. 8 CPUs · 16 GB. Healthy.",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    fixture.answer_node();
    click(cx, window, format!("open-{NODE_ONE}"));
    // The new screen reads once it is drawn.
    spoken(cx, window);
    settle(cx);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), node_one());
    let tree = spoken(cx, window);
    for expected in [
        // How full it is, a few facts and what one can do.
        "Healthy. Runs the cluster · 8 CPUs · 16 GB",
        "Processor: Use not known, 1.5 of 8 CPUs reserved",
        "Memory: Use not known, 2 of 16 GB reserved",
        "ARM, 64-bit",
        "Disk: 100 of 200 GB",
        "Debian 12",
        "Every organisation",
        words::EDIT,
        words::REMOVE,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    for technical in ["mesh-key-one", "192.0.2.10:7000", words::ROTATE] {
        assert!(!tree.contains(technical), "has {technical}: {tree}");
    }

    click(cx, window, "toggle");
    let tree = spoken(cx, window);
    for expected in [
        NODE_ONE,
        "Debian 12",
        "16 GB",
        "100 GB free of 200 GB",
        "Shared by every organisation",
        "mesh-key-one",
        "192.0.2.10:7000",
        "4 CPUs, 8 GB memory, 100 GB disk, 0 bytes GPU memory",
        // The capacity, each budget beside its use.
        "1.5 CPUs reserved of 4 CPUs, 2.5 CPUs free",
        "2 GB reserved of 8 GB, 6 GB free",
        "0 bytes reserved of 4 GB, 4 GB free",
        words::CAPACITY_INTRO,
        words::ROTATE,
        words::FORCE_REMOVE,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn only_an_operator_reads_the_nodes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_nodes(cx, &fixture).await;
    for route in [Route::Nodes, node_one(), Route::Placement] {
        visit(cx, window, &shell, route);
        let tree = spoken(cx, window);
        assert!(tree.contains(&words::operator_only()[0]), "{tree}");
        for action in [words::EDIT, words::REMOVE, map::ADD, "Explain"] {
            assert!(!tree.contains(&format!(r#""label": "{action}""#)), "{tree}");
        }
    }
    assert_eq!(operations(&fixture), ["getMe"]);
}

#[gpui_kit::test]
async fn an_edit_sends_only_what_changed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    click(cx, window, "edit");
    let fields = {
        let screen = screen(cx, &shell);
        cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields().to_vec())
    };
    // The fields start with what the node has.
    let values: Vec<_> = fields
        .iter()
        .map(|field| common::value(cx, field))
        .collect();
    assert_eq!(
        values,
        [
            "Node One",
            "control, vm, container",
            "4",
            "8 GB",
            "100 GB",
            "0",
            "2",
            "4 GB",
            "50 GB",
            "0",
            "0.5",
            "1 GB",
            "10 GB",
            "0",
        ]
    );

    // Nothing changed is refused before anything is sent.
    press(cx, window, &["enter"]);
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::NOTHING_CHANGED))
    );

    retype(cx, window, &fields[0], "Rack One");
    retype(cx, window, &fields[1], "control, container, browser");
    let mut renamed = common::node(NODE_ONE, "Rack One", true);
    renamed["version"] = json!(6);
    fixture
        .api
        .reply("editNode", FakeResponse::new(200, renamed.clone()));
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, renamed));
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::new(200, common::node_usage()));
    let usage_reads = reads(&fixture, "getNodeUsage");
    // Enter in a field sends the form, as Submit does.
    press(cx, window, &["enter"]);
    // The Capacity section reports the budgets, so it is read again too.
    assert_eq!(reads(&fixture, "getNodeUsage"), usage_reads + 1);

    let edit = request(&fixture, "editNode");
    assert_eq!(edit.path, format!("/nodes/{NODE_ONE}"));
    assert_eq!(edit.expected_version, Some(5));
    assert_eq!(
        edit.body,
        json!({
            "name": "Rack One",
            "roles": { "control": true, "host": ["container", "browser"] },
        })
    );
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Rack One"));
}

#[gpui_kit::test]
async fn a_machine_form_reveals_its_problem_and_actions_at_large_text(cx: &mut TestAppContext) {
    use gpui_kit::{
        AppContext as _, VisualTestContext, px, size,
        test::{TestQueryExt as _, TestWindowExt as _},
    };

    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    click(cx, window, "edit");
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    let node = screen(cx, &shell);
    let gpu = cx.update(|cx| node.read(cx).dialog().unwrap().read(cx).fields()[13].clone());
    retype(cx, window, &gpu, "many");
    let name = cx.update(|cx| node.read(cx).dialog().unwrap().read(cx).fields()[0].clone());
    cx.update_window(window, |_, window, cx| name.focus(window, cx))
        .unwrap();
    press(cx, window, &["enter"]);
    assert_eq!(common::focused(cx, window), "GPU memory, such as 8 GB");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let problem = window.find("problem");
        let body = window
            .elements()
            .into_iter()
            .find(|element| {
                element.path().last() == Some(&"scroll-area".into())
                    && problem.path().starts_with(element.path())
            })
            .expect("problem is inside the scrolling body");
        assert!(problem.visible());
        assert!(problem.bounds().top() >= body.bounds().top() - px(1.));
        assert!(problem.bounds().bottom() <= body.bounds().bottom() + px(1.));
        assert!(window.find("submit").visible());
        assert!(window.find("cancel").visible());
    })
    .unwrap();
    assert_eq!(common::walk::hidden_focus(cx, window), None);
    assert_eq!(
        common::said_aloud(cx, window)
            .iter()
            .filter(|text| text.contains("Type the GPU memory for headroom as a size"))
            .count(),
        1
    );
}

#[gpui_kit::test]
async fn a_refusal_of_a_machine_leaves_the_focus_in_its_field(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, VisualTestContext, px, size};

    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    click(cx, window, "edit");
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    let node = screen(cx, &shell);
    let gpu = cx.update(|cx| node.read(cx).dialog().unwrap().read(cx).fields()[13].clone());
    for text_size in [100, 200] {
        cx.update(|cx| canaveral_console::kit::text_size::set(text_size, cx));
        retype(cx, window, &gpu, &format!("{text_size} GB"));
        // It is about all the budgets, and names no field of the form.
        let mut refusal = FakeResponse::problem(422, "budget_gpu_memory_exceeded");
        refusal.body["field"] = json!("/budgets");
        fixture.api.reply("editNode", refusal);
        press(cx, window, &["enter"]);
        request(&fixture, "editNode");
        assert!(dialog_open(cx, window));
        assert_eq!(common::focused(cx, window), "GPU memory, such as 8 GB");
        assert_eq!(common::walk::hidden_focus(cx, window), None);
    }

    // One amount of one group, whose name is also in that of another amount.
    for (group, index) in [("permanent", 3), ("ephemeral", 7), ("headroom", 11)] {
        let mut refusal = FakeResponse::problem(422, "invalid_request");
        refusal.body["field"] = json!(format!("/budgets/{group}/memoryBytes"));
        fixture.api.reply("editNode", refusal);
        click(cx, window, "submit");
        let memory =
            cx.update(|cx| node.read(cx).dialog().unwrap().read(cx).fields()[index].clone());
        cx.update_window(window, |_, window, cx| {
            assert!(memory.is_focused(window, cx), "{group}");
        })
        .unwrap();
        assert_eq!(common::walk::hidden_focus(cx, window), None);
    }
}

#[gpui_kit::test]
async fn an_edit_on_an_old_version_says_so_and_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    click(cx, window, "edit");
    let name = {
        let screen = screen(cx, &shell);
        cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[0].clone())
    };
    retype(cx, window, &name, "Rack One");
    fixture.answer_operator();
    fixture.answer_nodes();
    fixture.answer_unmeasured();
    let mut changed = common::node(NODE_ONE, "Rack Nine", true);
    changed["version"] = json!(6);
    changed["cluster"]["budgets"]["permanent"]["cpuMillicores"] = json!(5000);
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, changed.clone()));
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::new(200, common::node_usage()));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(15));
    settle(cx);
    assert!(spoken(cx, window).contains("Rack Nine"));
    fixture
        .api
        .reply("editNode", FakeResponse::problem(412, "version_conflict"));
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, changed));
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::new(200, common::node_usage()));
    press(cx, window, &["enter"]);
    assert_eq!(stage(cx, &shell), Stage::Stale);
    let sent = request(&fixture, "editNode");
    assert_eq!(sent.expected_version, Some(5));
    assert_eq!(sent.body, json!({ "name": "Rack One" }));
    assert!(spoken(cx, window).contains("Rack Nine"));

    // Taking away a role that work uses is refused, in words.
    common::press(cx, window, &["escape"]);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert!(!dialog_open(cx, window));
    click(cx, window, "edit");
    let roles = {
        let screen = screen(cx, &shell);
        cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields()[1].clone())
    };
    retype(cx, window, &roles, "control");
    fixture.api.reply(
        "editNode",
        FakeResponse::problem(409, "role_has_reservations"),
    );
    press(cx, window, &["enter"]);
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::code(&ErrorCode::RoleHasReservations)))
    );
    // A role the API does not define is refused before anything is sent.
    retype(cx, window, &roles, "control, gpu");
    let sent = operations(&fixture).len();
    press(cx, window, &["enter"]);
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::ROLES_INVALID))
    );
    assert_eq!(operations(&fixture).len(), sent);
}

/// Lets a dialog close, or the SDK send a change once more.
fn wait_for_answer(cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(cx);
}

#[gpui_kit::test]
async fn a_machine_is_emptied_and_used_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    click(cx, window, "empty");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::EMPTY_INTRO), "{tree}");
    assert!(tree.contains("Machine: Node One"), "{tree}");

    // A refusal says why.
    let refused = FakeResponse::problem(409, "node_fenced");
    fixture.api.reply("setNodePlacement", refused);
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::code(&ErrorCode::NodeFenced)))
    );
    // As a version before this one does for a machine with apps.
    let refused = FakeResponse::problem(409, "no_role");
    fixture.api.reply("setNodePlacement", refused);
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(words::EMPTY_NEEDS_UPDATE))
    );
    // The SDK sends the same change once more before it gives up.
    for _ in 0..2 {
        let away = FakeResponse::problem(503, "unavailable");
        fixture.api.reply("setNodePlacement", away);
    }
    click(cx, window, "submit");
    wait_for_answer(cx);
    assert_eq!(
        stage(cx, &shell),
        Stage::Uncertain(words::EMPTY_UNAVAILABLE)
    );
    click(cx, window, "cancel");
    wait_for_answer(cx);
    click(cx, window, "empty");

    // Each change is on the version that was read last.
    let steps = [(true, 5, "use-again"), (false, 6, "empty")];
    for (draining, version, next) in steps {
        let mut node = common::node(NODE_ONE, "Node One", true);
        node["version"] = json!(version + 1);
        node["cluster"]["placement"]["draining"] = json!(draining);
        for operation in ["setNodePlacement", "getNode"] {
            let reply = FakeResponse::new(200, node.clone());
            fixture.api.reply(operation, reply);
        }
        let mut list = common::nodes();
        list["items"][0] = node;
        let reply = FakeResponse::new(200, list);
        fixture.api.reply("listNodes", reply);
        click(cx, window, "submit");
        let sent = request(&fixture, "setNodePlacement");
        assert_eq!(sent.path, format!("/nodes/{NODE_ONE}/placement"));
        assert_eq!(sent.expected_version, Some(version));
        assert_eq!(sent.body, json!({ "draining": draining }));
        wait_for_answer(cx);
        assert!(!dialog_open(cx, window));
        let tree = spoken(cx, window);
        assert_eq!(tree.contains("Takes no new work"), draining, "{tree}");
        click(cx, window, next);
        assert!(dialog_open(cx, window));
    }
}

#[gpui_kit::test]
async fn a_removal_says_why_it_was_refused(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    for code in [
        "node_has_reservations",
        "node_has_direct_reservations",
        "last_control_node",
    ] {
        click(cx, window, "remove");
        fixture
            .api
            .reply("removeNode", FakeResponse::problem(409, code));
        click(cx, window, "submit");
        assert_eq!(
            stage(cx, &shell),
            Stage::Editing(Some(errors::code(&ErrorCode::from(code))))
        );
        let removal = request(&fixture, "removeNode");
        assert_eq!(removal.expected_version, Some(5));
        assert_eq!(removal.query, [("force".to_owned(), "false".to_owned())]);
        let tree = spoken(cx, window);
        let wording = errors::code(&ErrorCode::from(code));
        assert!(tree.contains(wording.what.as_ref()), "{tree}");
        click(cx, window, "cancel");
    }

    // Removal with reservations says so, and then reads the node again.
    click(cx, window, "toggle");
    click(cx, window, "force-remove");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::FORCE_REMOVE_INTRO), "{tree}");
    // The panel may be scrolled past its name by then.
    assert!(tree.contains("Machine: Node One"), "{tree}");
    fixture
        .api
        .reply("removeNode", FakeResponse::new(204, json!(null)));
    let mut removed = common::node(NODE_ONE, "Node One", true);
    removed["cluster"]["state"] = json!("removed");
    fixture
        .api
        .reply("getNode", FakeResponse::new(200, removed));
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    click(cx, window, "submit");
    let removal = request(&fixture, "removeNode");
    assert_eq!(removal.query, [("force".to_owned(), "true".to_owned())]);
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Removed"));
}

#[cfg(feature = "daemon-integration")]
#[path = "nodes/installed.rs"]
mod installed;

#[gpui_kit::test]
async fn an_operator_chooses_the_runtimes_of_a_machine(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_node_one(cx, &fixture).await;
    // The answer of another system, which has none to choose, comes first.
    click(cx, window, "toggle");
    assert!(!spoken(cx, window).contains(words::RUNTIMES));

    let system = |containers: &str, chosen: bool| {
        json!({
            "name": "Canaveral OS", "version": "7", "bootId": NODE_TWO, "restarting": false,
            "health": { "state": "healthy" }, "actions": ["runtimes"],
            "updates": { "state": "idle", "track": "dev" },
            "runtimes": [
                { "id": "containers", "title": "Containers", "state": containers, "chosen": chosen },
                { "id": "old", "title": "Old one", "state": "failed", "chosen": true,
                  "reason": "Its check failed." },
                { "id": "vms", "title": "Virtual machines", "state": "available", "chosen": false,
                  "unavailable": "It needs hardware virtualization." },
            ],
        })
    };
    let node = screen(cx, &shell);
    let runtimes = cx.update(|cx| node.read(cx).runtimes().unwrap().clone());
    let read_again = |cx: &mut TestAppContext| {
        cx.update(|cx| runtimes.update(cx, |screen, cx| screen.reload(cx)));
        settle(cx);
    };
    fixture.answer_system(Some(system("available", false)));
    read_again(cx);
    let tree = spoken(cx, window);
    for said in [
        "Containers, Not chosen",
        "Old one, Does not work",
        "Its check failed.",
        "Virtual machines, Not available",
        "It needs hardware virtualization.",
    ] {
        assert!(tree.contains(said), "{said}: {tree}");
    }

    // What the machine lacks can be why the check failed, so it comes first.
    let mut lacks = system("available", false);
    lacks["runtimes"][1]["unavailable"] = "It needs more.".into();
    fixture.answer_system(Some(lacks));
    read_again(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("Old one, Not available"), "{tree}");
    assert!(tree.contains("It needs more. Its check failed."), "{tree}");
    fixture.answer_system(Some(system("available", false)));
    read_again(cx);

    // What the machine cannot have has no box.
    common::click_far_in_panel(cx, window, "choose-runtimes");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::CHOOSE_RUNTIMES_INTRO), "{tree}");
    let dialog = cx.update(|cx| runtimes.read(cx).dialog().unwrap());
    cx.update(|cx| dialog.update(cx, |dialog, cx| dialog.tick(0, true, cx)));
    cx.update(|cx| dialog.update(cx, |dialog, cx| dialog.tick(1, false, cx)));
    let refused = json!({ "outcome": "in_use", "message": "Old one: drain it first." });
    fixture
        .api
        .reply("setNodeRuntimes", FakeResponse::new(200, refused));
    fixture.answer_system(Some(system("available", false)));
    click(cx, window, "submit");
    let sent = request(&fixture, "setNodeRuntimes");
    assert_eq!(sent.path, format!("/nodes/{NODE_ONE}/system/runtimes"));
    assert_eq!(
        sent.body,
        json!({ "bootId": NODE_TWO, "replaces": ["old"], "runtimes": ["containers"] })
    );
    // The dialog stays open with the reason.
    assert!(dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Old one: drain it first."));

    let done = json!({ "outcome": "accepted", "message": "The machine does it now." });
    fixture
        .api
        .reply("setNodeRuntimes", FakeResponse::new(200, done));
    fixture.answer_system(Some(system("available", true)));
    click(cx, window, "submit");
    wait_for_answer(cx);
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Containers, Chosen, not downloaded yet"));
    fixture.answer_system(Some(system("chosen", true)));
    read_again(cx);
    assert!(spoken(cx, window).contains("Containers, Starts with the next restart"));

    // Nobody knows what became of it, so the same dialog does not send it twice.
    common::click_far_in_panel(cx, window, "choose-runtimes");
    let lost = json!({ "outcome": "unknown", "message": "The machine did not answer in time." });
    fixture
        .api
        .reply("setNodeRuntimes", FakeResponse::new(200, lost));
    fixture.answer_system(Some(system("chosen", true)));
    click(cx, window, "submit");
    wait_for_answer(cx);
    assert!(!dialog_open(cx, window));
}
