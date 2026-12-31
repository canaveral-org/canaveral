//! How a service gets a volume in its panel, and loses it.

use common::{NODE_ONE, NODE_TWO, UPLOADS, single_service as one_copy};
use gpui_kit::{AppContext as _, test::TestWindowExt as _};

use super::*;

const GB: u64 = 1 << 30;
const FREE: &str = "7a000000-0000-4000-8000-000000000003";
const TAKEN: &str = "7a000000-0000-4000-8000-000000000004";

/// A volume of 10 GB that nobody named, once its machine has made it.
fn volume(id: &str, node: &str, made: bool) -> Value {
    let mut volume = common::volumes()["items"][0].clone();
    volume["id"] = json!(id);
    volume["spec"]["name"] = json!(format!("volume-{}", id.replace('-', "")));
    volume["spec"]["placement"]["nodeId"] = json!(node);
    volume["observed"]["attached"] = json!(false);
    if !made {
        volume["observed"] = Value::Null;
        volume["conditions"] = json!(["provision_pending"]);
    }
    volume
}

fn listed(volumes: &[Value]) -> FakeResponse {
    let page = json!({ "items": volumes, "nextCursor": null, "watchCursor": "v1" });
    FakeResponse::new(200, page)
}

/// The machines, which can all run the service, and of which these take
/// volumes.
fn machines(holding: &[&str]) -> Value {
    let mut nodes = common::nodes();
    for node in nodes["items"].as_array_mut().unwrap() {
        node["inventory"]["architecture"] = json!("x86_64");
        node["cluster"]["tenancy"] = json!({ "kind": "dedicated", "organisationId": LAB });
        node["cluster"]["identity"]["enrolmentPublicKey"] = json!("made-up");
        if holding.iter().any(|id| node["id"] == *id) {
            node["cluster"]["roles"]["host"] = json!(["container", "volume"]);
        }
    }
    nodes
}

/// The panel of `service` in a project that has `volumes`.
async fn with_volumes(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    (service, volumes): (Value, &[Value]),
    machines: Value,
) -> AnyWindowHandle {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    fixture.api.reply("listVolumes", listed(volumes));
    answer_service_list(fixture, &service);
    answer("listNodes", machines);
    answer("listVms", common::vms());
    fixture.answer_secrets();
    // Read again and again while the panel is open.
    for _ in 0..16 {
        answer("getServiceMetrics", common::no_use());
    }
    let window = beside_project(cx, fixture, service).await.0;
    settings(cx, window, 4);
    window
}

/// The services of the project: this one, and one that uses the uploads.
fn services(service: &Value) -> Value {
    let mut services = common::service_resources();
    let mut one = service.clone();
    one.as_object_mut().unwrap().remove("replicaSteps");
    services["items"][0] = one;
    services["items"][1]["spec"]["workload"]["config"]["containers"][0]["volumes"] =
        json!([{ "id": UPLOADS, "destination": "/uploads" }]);
    services
}

fn answer_service_list(fixture: &Fixture, service: &Value) {
    let response = services(service);
    fixture.api.reply_by("listServices", move |_| {
        FakeResponse::new(200, response.clone())
    });
}

/// Types over what the field with the focus has.
fn typed(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    press(cx, window, &["secondary-a"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input(text, cx);
    })
    .unwrap();
}

fn sent(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    let mut requests = fixture.api.requests();
    requests.retain(|request| request.operation == operation);
    requests
}

/// Sends the change in the dialog, which makes the service into this.
fn change(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    fixture: &Fixture,
    (service, volumes): (Value, &[Value]),
) -> FakeRequest {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("editService", service.clone());
    answer("getService", service.clone());
    answer_service_list(fixture, &service);
    fixture.api.reply("listVolumes", listed(volumes));
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    // The first read after it can still get an answer from before.
    for _ in 0..2 {
        fixture.answer_empty_history();
        fixture.answer_operator();
        answer("listRoutes", common::routes());
        fixture.api.reply("listVolumes", listed(volumes));
        answer("listServices", services(&service));
        answer("listNodes", machines(&[NODE_ONE, NODE_TWO]));
        answer("listVms", common::vms());
        fixture.answer_secrets();
        answer("getService", service.clone());
        cx.executor().advance_clock(Duration::from_secs(16));
        settle(cx);
    }
    sent(fixture, "editService").pop().unwrap()
}

fn volumes_of(edit: &FakeRequest) -> &Value {
    &edit.body["spec"]["workload"]["config"]["containers"][0]["volumes"]
}

#[gpui_kit::test]
async fn a_new_volume_goes_where_the_service_runs_and_is_given_once_it_is_ready(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let service = one_copy(json!([]));
    let taken = volume(UPLOADS, NODE_ONE, true);
    let nodes = machines(&[NODE_ONE, NODE_TWO]);
    let read = (service.clone(), &[taken.clone()][..]);
    let window = with_volumes(cx, &fixture, read, nodes).await;
    let tree = said(cx, window);
    expect(&tree, &[volume_words::NONE, volume_words::NEW]);
    assert!(!tree.contains(volume_words::USE), "{tree}");

    click(cx, window, "new-volume");
    expect(
        &said(cx, window),
        &["It goes on Node One, where the service is."],
    );
    typed(cx, window, "My photos");
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::VOLUME_NAME_INVALID.what]);
    typed(cx, window, "photos");
    press(cx, window, &["tab"]);
    typed(cx, window, "0");
    click(cx, window, "submit");
    assert!(sent(&fixture, "createVolume").is_empty());
    expect(&said(cx, window), &[&errors::VOLUME_SIZE_INVALID.what]);
    assert_eq!(common::focused(cx, window), volume_words::SIZE_FIELD);
    press(cx, window, &["secondary-a"]);
    typed(cx, window, "20");
    let made = FakeResponse::new(201, volume(FREE, NODE_ONE, false));
    fixture.api.reply("createVolume", made);
    let waiting = [taken.clone(), volume(FREE, NODE_ONE, false)];
    fixture.api.reply("listVolumes", listed(&waiting));
    click(cx, window, "submit");
    let create = sent(&fixture, "createVolume").pop().unwrap();
    let place = json!({ "kind": "local", "nodeId": NODE_ONE });
    assert_eq!(
        create.body,
        json!({ "name": "photos", "sizeBytes": 20 * GB, "placement": place })
    );
    let id = create.path.rsplit('/').next().unwrap().to_owned();

    // Then it is given to the service, which asks where the app finds it.
    let tree = said(cx, window);
    expect(
        &tree,
        &["photos, 20 GB, on Node One", volume_words::GIVE_INTRO],
    );
    assert!(!tree.contains(volume_words::FOLLOWS), "{tree}");
    // A second Enter closes it instead of replacing the copy unread.
    assert_eq!(common::focused(cx, window), "Cancel");
    press(cx, window, &["shift-tab", "shift-tab"]);
    typed(cx, window, "/etc");
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::FOLDER_OF_SYSTEM.what]);

    // The copy that runs stays until the machine has made the volume.
    typed(cx, window, "/uploads");
    let ready = [taken, volume(&id, NODE_ONE, true)];
    fixture.api.reply("listVolumes", listed(&ready));
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::VOLUME_NOT_FREE.what]);
    assert!(sent(&fixture, "editService").is_empty());

    let given = json!([{ "id": id, "destination": "/uploads" }]);
    let after = (one_copy(given.clone()), &ready[..]);
    let edit = change(cx, window, &fixture, after);
    assert_eq!(edit.expected_version, Some(6));
    assert_eq!(volumes_of(&edit), &given);
    // What this Console does not know of the settings stays.
    assert_eq!(edit.body["spec"]["future"], "kept");
    let tree = said(cx, window);
    expect(&tree, &["/uploads", "10 GB", "Take away: /uploads"]);
    assert!(!tree.contains(volume_words::NONE), "{tree}");
}

#[gpui_kit::test]
async fn a_volume_of_the_project_is_given_and_taken_away(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let volumes = [
        volume(UPLOADS, NODE_ONE, true),
        volume(FREE, NODE_TWO, true),
    ];
    let nodes = machines(&[NODE_ONE, NODE_TWO]);
    let read = (one_copy(json!([])), &volumes[..]);
    let window = with_volumes(cx, &fixture, read, nodes).await;
    click(cx, window, "use-volume");
    // Only the one that nothing uses, and it is on another machine.
    let tree = said(cx, window);
    let offer = "volume-7a000000000040008000000000000003, 10 GB, on Node Two";
    expect(&tree, &[offer, volume_words::FOLLOWS, volume_words::HIDES]);
    assert!(
        !tree.contains("volume-7a000000000040008000000000000001"),
        "{tree}"
    );
    let given = json!([{ "id": FREE, "destination": "/data" }]);
    let after = (one_copy(given.clone()), &volumes[..]);
    let edit = change(cx, window, &fixture, after);
    assert_eq!(volumes_of(&edit), &given);

    click(cx, window, "take");
    expect(
        &said(cx, window),
        &["/data", volume_words::TAKE_INTRO, volume_words::KEPT],
    );
    let after = (one_copy(json!([])), &volumes[..]);
    let edit = change(cx, window, &fixture, after);
    assert_eq!(volumes_of(&edit), &json!([]));
    expect(&said(cx, window), &[volume_words::NONE]);
    assert!(sent(&fixture, "deleteVolume").is_empty());
}

#[gpui_kit::test]
async fn a_volume_that_something_else_got_is_not_given(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let volumes = [volume(FREE, NODE_ONE, true), volume(TAKEN, NODE_ONE, true)];
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    // A virtual machine that does not run has the other one.
    let mut vms = common::vms();
    vms["items"][1]["spec"]["workload"]["config"]["volumes"] =
        json!([{ "id": TAKEN, "destination": "/data" }]);
    answer("listVms", vms);
    let service = one_copy(json!([]));
    let nodes = machines(&[NODE_ONE, NODE_TWO]);
    let window = with_volumes(cx, &fixture, (service.clone(), &volumes), nodes).await;
    click(cx, window, "use-volume");
    let tree = said(cx, window);
    expect(
        &tree,
        &["volume-7a000000000040008000000000000003, 10 GB, on Node One"],
    );
    assert!(
        !tree.contains("volume-7a000000000040008000000000000004"),
        "{tree}"
    );

    // Meanwhile someone gives it to a service that does not run either.
    let mut others = services(&service);
    others["items"][1]["spec"]["workload"]["config"]["containers"][0]["volumes"] =
        json!([{ "id": FREE, "destination": "/data" }]);
    fixture.api.reply_by("listServices", move |_| {
        FakeResponse::new(200, others.clone())
    });
    for _ in 0..2 {
        fixture.answer_operator();
        answer("listRoutes", common::routes());
        fixture.api.reply("listVolumes", listed(&volumes));
        answer("listNodes", machines(&[NODE_ONE, NODE_TWO]));
        answer("listVms", common::vms());
        fixture.answer_secrets();
        answer("getService", service.clone());
        cx.executor().advance_clock(Duration::from_secs(16));
        settle(cx);
    }
    fixture.api.reply("listVolumes", listed(&volumes));
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::VOLUME_NOT_FREE.what]);
    assert!(sent(&fixture, "editService").is_empty());
}

#[gpui_kit::test]
async fn a_machine_that_cannot_run_the_service_gets_no_volume_for_it(cx: &mut TestAppContext) {
    // Node One runs the service and takes no volumes. Node Two takes them and
    // has another processor.
    let fixture = Fixture::signed_in();
    let volumes = [volume(FREE, NODE_TWO, true)];
    let mut nodes = machines(&[NODE_TWO]);
    nodes["items"][1]["inventory"]["architecture"] = json!("aarch64");
    let read = (one_copy(json!([])), &volumes[..]);
    let window = with_volumes(cx, &fixture, read, nodes).await;
    let tree = said(cx, window);
    expect(&tree, &[&errors::NO_MACHINE_HOLDS.what]);
    assert!(!tree.contains(volume_words::NEW), "{tree}");
    assert!(!tree.contains(volume_words::USE), "{tree}");
}

#[gpui_kit::test]
async fn who_does_not_see_the_machines_is_offered_what_is_where_the_service_runs(
    cx: &mut TestAppContext,
) {
    // Ada is no operator here.
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let volumes = [volume(FREE, NODE_ONE, true), volume(TAKEN, NODE_TWO, true)];
    let read = (one_copy(json!([])), &volumes[..]);
    let window = with_volumes(cx, &fixture, read, machines(&[])).await;
    click(cx, window, "use-volume");
    let tree = said(cx, window);
    expect(&tree, &["volume-7a000000000040008000000000000003, 10 GB"]);
    assert!(
        !tree.contains("volume-7a000000000040008000000000000004"),
        "{tree}"
    );
    assert!(!tree.contains(volume_words::FOLLOWS), "{tree}");
    assert!(sent(&fixture, "listNodes").is_empty());
}

#[gpui_kit::test]
async fn who_does_not_see_the_machines_is_told_that_the_volume_may_need_an_operator(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let used = one_copy(json!([{ "id": FREE, "destination": "/data" }]));
    let read = (used, &[volume(FREE, NODE_ONE, true)][..]);
    let window = with_volumes(cx, &fixture, read, machines(&[])).await;
    click(cx, window, "take");
    let tree = said(cx, window);
    expect(&tree, &["/data", volume_words::KEPT_THERE]);
    assert!(!tree.contains(volume_words::KEPT), "{tree}");
}

#[gpui_kit::test]
async fn the_machine_is_chosen_only_when_it_is_not_known(cx: &mut TestAppContext) {
    // Node One runs the service and takes no volumes.
    let fixture = Fixture::signed_in();
    let read = (one_copy(json!([])), &[][..]);
    let window = with_volumes(cx, &fixture, read, machines(&[NODE_TWO])).await;
    click(cx, window, "new-volume");
    click(cx, window, "submit");
    assert!(sent(&fixture, "createVolume").is_empty());
    expect(&said(cx, window), &[&errors::MACHINE_MISSING.what]);
    click(cx, window, NODE_TWO);
    let made = FakeResponse::new(201, volume(FREE, NODE_TWO, false));
    fixture.api.reply("createVolume", made);
    fixture.api.reply("listVolumes", listed(&[]));
    click(cx, window, "submit");
    let create = sent(&fixture, "createVolume").pop().unwrap();
    assert_eq!(create.body["placement"]["nodeId"], NODE_TWO);
    // The API makes up a name for a volume that nobody named.
    assert_eq!(create.body.get("name"), None);
    expect(&said(cx, window), &[volume_words::FOLLOWS]);
}

#[gpui_kit::test]
async fn placement_fills_an_empty_machine_choice(cx: &mut TestAppContext) {
    placement_after_opening(cx, None, NODE_ONE).await;
}

#[gpui_kit::test]
async fn placement_keeps_the_machine_someone_chose(cx: &mut TestAppContext) {
    placement_after_opening(cx, Some(NODE_TWO), NODE_TWO).await;
}

async fn placement_after_opening(cx: &mut TestAppContext, chosen: Option<&str>, expected: &str) {
    let fixture = Fixture::signed_in();
    let placed = one_copy(json!([]));
    let mut waiting = placed.clone();
    waiting["observed"] = json!([]);
    waiting.as_object_mut().unwrap().remove("replicaSteps");
    let nodes = machines(&[NODE_ONE, NODE_TWO]);
    for _ in 0..2 {
        fixture
            .api
            .reply("listNodes", FakeResponse::new(200, nodes.clone()));
    }
    let window = with_volumes(cx, &fixture, (waiting, &[]), nodes).await;
    click(cx, window, "new-volume");
    typed(cx, window, "photos");
    if let Some(chosen) = chosen {
        click(cx, window, chosen.to_owned());
    }
    // The setup also queues the last-exit read, which a waiting copy does
    // not use. Consume that answer before the one that has its placement.
    for _ in 0..2 {
        fixture
            .api
            .reply("listVms", FakeResponse::new(200, common::vms()));
        read_again(cx, &fixture, placed.clone());
    }
    let made = FakeResponse::new(201, volume(FREE, expected, false));
    fixture.api.reply("createVolume", made);
    fixture.api.reply("listVolumes", listed(&[]));
    click(cx, window, "submit");
    let create = sent(&fixture, "createVolume")
        .pop()
        .unwrap_or_else(|| panic!("no volume was sent: {}", said(cx, window)));
    assert_eq!(create.body["placement"]["nodeId"], expected);
    assert_eq!(create.body["name"], "photos");
}

#[gpui_kit::test]
async fn without_a_machine_for_volumes_the_panel_says_what_helps(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let read = (one_copy(json!([])), &[][..]);
    let window = with_volumes(cx, &fixture, read, machines(&[])).await;
    let tree = said(cx, window);
    expect(&tree, &[&errors::NO_MACHINE_HOLDS.what]);
    assert!(!tree.contains(volume_words::NEW), "{tree}");
}
