//! The form that creates a service from an image, against a fake API with
//! made-up data.

mod common;

use std::time::Duration;

use canaveral_console::{
    api::Session,
    model::{errors, route::Route, session::Session as State, text::new_service as words},
    screens::{change_dialog::Stage, new_service::NewServiceScreen},
    shell::Shell,
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    types::Id,
};
use common::{
    Fixture, LAB, PROJECT, SERVICE, click, click_far, found_image, open, press, press_far, retype,
    running_service, settle, spoken, value, visit,
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, test::TestWindowExt as _,
};
use serde_json::{Value, json};

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn expect(tree: &str, texts: &[&str]) {
    for expected in texts {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

fn sent(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    let requests = fixture.api.requests().into_iter();
    requests
        .filter(|request| request.operation == operation)
        .collect()
}

/// Ada Example, signed in, on the form for a service of Example Website.
async fn on_form(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>, Entity<NewServiceScreen>) {
    fixture.answer_me();
    on_form_of(cx, fixture).await
}

/// The same, of whoever the API already knows.
async fn on_form_of(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>, Entity<NewServiceScreen>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_services();
    visit(cx, window, &shell, Route::Services);
    click(cx, window, "new-service");
    let route = Route::NewService(id(LAB), id(PROJECT));
    assert_eq!(cx.update(|cx| shell.read(cx).route()), route);
    spoken(cx, window);
    settle(cx);
    let screen = form(cx, &shell);
    (window, shell, screen)
}

fn form(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<NewServiceScreen> {
    cx.update(|cx| {
        let screens = shell.read(cx).screens();
        let screen = screens.new_service(id(LAB), id(PROJECT));
        screen.expect("the form is on screen").clone()
    })
}

/// Names an image and presses Enter.
fn look_up(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    screen: &Entity<NewServiceScreen>,
    name: &str,
) {
    let field = cx.update(|cx| screen.read(cx).image().clone());
    retype(cx, window, &field, name);
    press(cx, window, &["enter"]);
}

fn fields(cx: &mut TestAppContext, screen: &Entity<NewServiceScreen>) -> Vec<String> {
    let fields = cx.update(|cx| {
        screen
            .read(cx)
            .fields()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
    });
    fields.iter().map(|field| value(cx, field)).collect()
}

fn ports(cx: &mut TestAppContext, screen: &Entity<NewServiceScreen>) -> Vec<(String, u64)> {
    cx.update(|cx| screen.read(cx).ports().to_vec())
}

/// Types into field `index`: name, CPUs, memory, number of a port, its name,
/// or command.
fn fill(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    screen: &Entity<NewServiceScreen>,
    index: usize,
    text: &str,
) {
    let field = cx.update(|cx| screen.read(cx).fields()[index].clone());
    retype(cx, window, &field, text);
}

fn stage(cx: &mut TestAppContext, screen: &Entity<NewServiceScreen>) -> Stage {
    cx.update(|cx| screen.read(cx).stage().clone())
}

/// The version of the image for `architecture`.
fn version(architecture: &str, available: bool, ports: &[u64], problems: Value) -> Value {
    json!({ "architecture": architecture, "available": available, "downloadBytes": 67_108_864,
            "command": ["/docker-entrypoint.sh"], "args": ["nginx", "-g", "daemon off;"],
            "ports": ports, "problems": problems })
}

fn problem(code: &str, blocking: bool, detail: &str) -> Value {
    json!([{ "code": code, "blocking": blocking, "detail": detail }])
}

fn answer_image(fixture: &Fixture, platforms: Value) {
    let answer = FakeResponse::new(200, found_image(platforms));
    fixture.api.reply("lookupImage", answer);
}

fn made() -> FakeResponse {
    let service = running_service(SERVICE, "shop", 1, Vec::new(), Some(Vec::new()));
    FakeResponse::new(201, service)
}

/// What the screen of the new service and the list ask for.
fn answer_new_service(fixture: &Fixture) {
    let none = json!({ "items": [], "nextCursor": null, "watchCursor": "r" });
    for operation in ["listRoutes", "listVolumes"] {
        let none = FakeResponse::new(200, none.clone());
        fixture.api.reply(operation, none);
    }
    fixture.answer_secrets();
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::new(200, common::project_members()),
    );
    let used = FakeResponse::new(200, common::no_use());
    fixture.api.reply("getServiceMetrics", used);
    fixture.answer_no_choice();
    fixture.answer_services();
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::new(200, common::project_members()),
    );
    let starting = running_service(SERVICE, "shop", 1, Vec::new(), Some(Vec::new()));
    let answer = FakeResponse::new(200, starting);
    fixture.api.reply("getService", answer);
}

#[gpui_kit::test]
async fn a_service_is_created_from_an_image_and_watched(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell, screen) = on_form(cx, &fixture).await;
    let detail = "This image expects to run as root.";
    let web = version(
        "x86_64",
        true,
        &[8080],
        problem("runs_as_root", false, detail),
    );
    answer_image(
        &fixture,
        json!([web, version("aarch64", false, &[8080], json!([]))]),
    );
    look_up(cx, window, &screen, " nginx:1.29 ");
    assert_eq!(
        sent(&fixture, "lookupImage")[0].query,
        [("image".to_owned(), "nginx:1.29".to_owned())]
    );
    expect(
        &spoken(cx, window),
        &[
            "nginx:1.29 from docker.io/library",
            "Intel or AMD, 64-bit, 64 MB to download",
            "ARM, 64-bit, No machine here can run it, 64 MB to download",
            "May not work as it is",
            detail,
            "Size: 1 copy, 0.25 CPU, 256 MB",
            "Ports: http 8080",
            "Internet access: Off. It reaches only its own project.",
            r#"Command: The image starts: /docker-entrypoint.sh nginx -g \"daemon off;\""#,
            "Environment variables: None",
            "On the canvas: nginx, nginx:1.29, 1 copy, not created yet",
        ],
    );
    // What only few people need is closed.
    assert!(!spoken(cx, window).contains("sha256:"));
    click(cx, window, "toggle");
    expect(
        &spoken(cx, window),
        &["docker.io/library/nginx:1.29", "sha256:0123456789ab"],
    );
    assert_eq!(fields(cx, &screen)[0], "nginx");

    // Each part opens for a change, and the picture follows.
    fill(cx, window, &screen, 0, "shop");
    click_far(cx, window, "size");
    for id in ["more", "more", "fewer", "medium"] {
        click_far(cx, window, id);
    }
    expect(
        &spoken(cx, window),
        &[
            "Size: 2 copies, 1 CPU, 1 GB each",
            "On the canvas: shop, nginx:1.29, 2 copies, not created yet",
        ],
    );
    click_far(cx, window, "ports");
    click_far(cx, window, ("remove-port", 0_usize));
    expect(&spoken(cx, window), &[words::NO_PORTS]);
    fill(cx, window, &screen, 3, "9090");
    fill(cx, window, &screen, 4, "web");
    press(cx, window, &["enter"]);
    assert_eq!(ports(cx, &screen), [("web".to_owned(), 9090)]);
    click_far(cx, window, "variables");
    click_far(cx, window, "add-variable");
    click_far(cx, window, "add-variable");
    expect(&spoken(cx, window), &[words::VARIABLES_WARNING]);
    let rows = cx.update(|cx| {
        let rows = screen.read(cx).variables();
        rows.iter()
            .map(|row| row.map(Clone::clone))
            .collect::<Vec<_>>()
    });
    retype(cx, window, &rows[0][0], "LOG LEVEL");
    retype(cx, window, &rows[0][1], "info");
    // It cannot be created, and says why.
    let wrong = errors::variable_name("LOG LEVEL").what;
    expect(&spoken(cx, window), &[&wrong]);
    click_far(cx, window, "create");
    assert!(sent(&fixture, "createService").is_empty());
    // Closed, the part says so too.
    click_far(cx, window, "variables");
    let closed = format!("Environment variables: 1 variable. {wrong}");
    expect(&spoken(cx, window), &[&closed]);
    click_far(cx, window, "variables");

    retype(cx, window, &rows[0][0], "LOG_LEVEL");
    fixture.api.reply("createService", made());
    answer_new_service(&fixture);
    click_far(cx, window, "create");
    // Drawing the form once more goes to the service.
    spoken(cx, window);
    settle(cx);

    let operations = common::operations(&fixture);
    let request = |name| {
        operations
            .iter()
            .position(|operation| *operation == name)
            .unwrap()
    };
    assert!(
        request("createService") < request("listProjectMembers"),
        "the panel reads members after creation"
    );
    let created = &sent(&fixture, "createService")[0];
    let digest = found_image(json!([]))["image"]["digest"].clone();
    assert_eq!(
        created.body,
        json!({ "spec": { "schemaVersion": 1, "name": "shop", "workload": { "kind": "service",
            "config": { "architecture": "x86_64", "replicas": 2, "containers": [{
                "name": "shop",
                "image": { "registry": "docker.io", "repository": "library/nginx",
                           "digest": digest, "tag": "1.29" },
                "environment": [{ "name": "LOG_LEVEL", "value": "info" }],
                "resources": { "cpuMillicores": 1000, "memoryBytes": 1_073_741_824, "diskBytes": 0,
                               "gpuMemoryBytes": 0 },
                "ports": [{ "name": "web", "port": 9090 }],
                "healthCheck": { "port": "web", "intervalSeconds": 10, "timeoutSeconds": 5,
                                 "failureThreshold": 3 },
                "restartPolicy": "always", "volumes": [], "secrets": [] }] } } } })
    );
    let service = created.path.rsplit('/').next().unwrap();
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::Service(id(LAB), id(PROJECT), id(service))
    );
    assert_eq!(
        sent(&fixture, "listServices").len(),
        2,
        "the list is read again"
    );

    // The form is empty for the next service.
    visit(cx, window, &shell, Route::NewService(id(LAB), id(PROJECT)));
    assert_eq!(fields(cx, &screen), [""; 6]);
    assert!(cx.update(|cx| screen.read(cx).variables().is_empty()));
}

#[gpui_kit::test]
async fn a_service_gets_internet_access_only_when_someone_asks(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_form(cx, &fixture).await;
    let config = |index: usize| {
        let body = &sent(&fixture, "createService")[index].body;
        body["spec"]["workload"]["config"].clone()
    };
    for (index, asks) in [true, false].into_iter().enumerate() {
        answer_image(&fixture, json!([version("x86_64", true, &[], json!([]))]));
        look_up(cx, window, &screen, "nginx:1.29");
        expect(&spoken(cx, window), &["Internet access: Off."]);
        if asks {
            click_far(cx, window, "internet");
            let help = [words::INTERNET_HELP, words::INTERNET_WAITS];
            expect(&spoken(cx, window), &help);
            click_far(cx, window, "service-internet");
            expect(&spoken(cx, window), &["Internet access: On"]);
        }
        // It is refused, so the form stays.
        let refused = FakeResponse::problem(409, "permanent_quota");
        fixture.api.reply("createService", refused);
        click_far(cx, window, "create");
        let asked = asks.then_some(json!(true));
        assert_eq!(config(index).get("internetAccess"), asked.as_ref());
        if asks {
            click_far(cx, window, "service-internet");
        }
    }
}

#[gpui_kit::test]
async fn an_image_that_is_not_found_is_named_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_form(cx, &fixture).await;
    look_up(cx, window, &screen, "");
    expect(&spoken(cx, window), &[&errors::IMAGE_MISSING.what]);
    assert!(sent(&fixture, "lookupImage").is_empty());

    let missing = FakeResponse::problem(404, "image_not_found");
    fixture.api.reply("lookupImage", missing);
    look_up(cx, window, &screen, "nginx:9");
    let tree = spoken(cx, window);
    expect(&tree, &["The registry has no image with this name."]);
    assert!(!tree.contains("Size: "), "{tree}");
    let refusal = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("lookupImage", refusal);
    look_up(cx, window, &screen, "nginx:1.29");
    let admins = &errors::SERVICE_CHANGE_FOR_ADMINS.what;
    expect(&spoken(cx, window), &[admins]);

    // What was found is not what the field names any more.
    answer_image(&fixture, json!([version("x86_64", true, &[], json!([]))]));
    look_up(cx, window, &screen, "nginx:1.29");
    expect(&spoken(cx, window), &["Ready to run", "Size: 1 copy"]);
    let field = cx.update(|cx| screen.read(cx).image().clone());
    retype(cx, window, &field, "redis:8");
    let tree = spoken(cx, window);
    expect(&tree, &[&errors::IMAGE_RENAMED.what]);
    click(cx, window, "create");
    assert!(sent(&fixture, "createService").is_empty());
}

#[gpui_kit::test]
async fn another_version_fills_in_what_the_person_left(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_form(cx, &fixture).await;
    let versions = [("x86_64", 8080), ("aarch64", 9000)];
    let versions = versions.map(|(name, port)| version(name, true, &[port], json!([])));
    answer_image(&fixture, json!(versions));
    look_up(cx, window, &screen, "nginx:1.29");
    assert_eq!(ports(cx, &screen), [("http".to_owned(), 8080)]);
    fill(cx, window, &screen, 0, "web");
    click(cx, window, "aarch64");
    assert_eq!(fields(cx, &screen)[0], "web");
    assert_eq!(ports(cx, &screen), [("port-9000".to_owned(), 9000)]);
    fixture.api.reply(
        "createService",
        FakeResponse::problem(409, "permanent_quota"),
    );
    click_far(cx, window, "ports");
    click_far(cx, window, "service-check");
    click_far(cx, window, "create");
    let created = &sent(&fixture, "createService")[0];
    let config = &created.body["spec"]["workload"]["config"];
    assert_eq!(config["architecture"], "aarch64");
    assert_eq!(config["containers"][0]["healthCheck"], Value::Null);
    // The refusal leaves the form as it is.
    assert!(matches!(stage(cx, &screen), Stage::Editing(Some(_))));
    assert_eq!(fields(cx, &screen)[0], "web");
}

#[gpui_kit::test]
async fn an_image_that_cannot_start_is_not_created(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_form(cx, &fixture).await;
    let detail = "This image keeps its data in /data. Add a volume there.";
    let problems = problem("image_volumes", true, detail);
    answer_image(&fixture, json!([version("x86_64", true, &[], problems)]));
    look_up(cx, window, &screen, "nginx:1.29");
    let tree = spoken(cx, window);
    let blocked = &errors::IMAGE_BLOCKED.what;
    expect(&tree, &["Cannot start with this form", detail, blocked]);
    click(cx, window, "create");

    // A command is what this one needs.
    let problems = problem("start_command", true, "Set the command.");
    answer_image(&fixture, json!([version("x86_64", false, &[], problems)]));
    look_up(cx, window, &screen, "nginx:1.29");
    let waits = words::WAITS;
    let missing = &errors::COMMAND_MISSING.what;
    expect(
        &spoken(cx, window),
        &["Needs a command", "Set the command.", waits, missing],
    );
    click(cx, window, "create");
    assert!(sent(&fixture, "createService").is_empty());
    // The button leads to what helps.
    click(cx, window, "help-command");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("app --port 8080", cx);
    })
    .unwrap();
    let tree = spoken(cx, window);
    expect(&tree, &["Waits for a machine", "Command: app --port 8080"]);
    fixture.api.reply("createService", made());
    answer_new_service(&fixture);
    click_far(cx, window, "create");
    let created = &sent(&fixture, "createService")[0].body;
    assert_eq!(
        created["spec"]["workload"]["config"]["containers"][0]["command"],
        json!(["app", "--port", "8080"])
    );
}

#[gpui_kit::test]
async fn a_size_of_ones_own_and_a_port_that_was_only_typed_are_sent(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_form(cx, &fixture).await;
    answer_image(&fixture, json!([version("x86_64", true, &[], json!([]))]));
    look_up(cx, window, &screen, "nginx:1.29");
    click_far(cx, window, "size");
    click_far(cx, window, "large");
    click_far(cx, window, "own");
    // It starts at the step before it.
    assert_eq!(fields(cx, &screen)[1..3], ["2", "4 GB"]);
    fill(cx, window, &screen, 1, "lots");
    let wrong = &errors::CPUS_INVALID.what;
    expect(&spoken(cx, window), &[wrong]);

    // Something else that is wrong is said on its own card as well.
    click_far(cx, window, "variables");
    click_far(cx, window, "add-variable");
    expect(&spoken(cx, window), &["Environment variables: None"]);
    let row = cx.update(|cx| screen.read(cx).variables()[0].map(Clone::clone));
    retype(cx, window, &row[0], "A B");
    let size = format!("Size: 1 copy, lots CPU, 4 GB. {wrong}");
    let name = &errors::variable_name("A B").what;
    let variables = format!("Environment variables: 1 variable. {name}");
    expect(&spoken(cx, window), &[&size, &variables]);
    retype(cx, window, &row[0], "");
    click_far(cx, window, "size");
    fill(cx, window, &screen, 1, "0.5");

    click_far(cx, window, "ports");
    click_far(cx, window, "add-port");
    let refused = &errors::PORT_NOT_ADDED.what;
    expect(&spoken(cx, window), &[refused]);
    assert!(!spoken(cx, window).contains(words::CHECK_FIELD));
    fill(cx, window, &screen, 3, "3000");
    // It counts from here on, so the card says it and offers to check it.
    let tree = spoken(cx, window);
    expect(&tree, &["Ports: http 3000", words::CHECK_FIELD]);
    assert!(!tree.contains(refused.as_ref()), "{tree}");
    click_far(cx, window, "ports");
    let tree = spoken(cx, window);
    expect(&tree, &["Ports: http 3000"]);
    assert!(!tree.contains(words::NO_PORTS), "{tree}");
    fixture.api.reply("createService", made());
    answer_new_service(&fixture);
    click_far(cx, window, "create");
    let created = &sent(&fixture, "createService")[0].body;
    let container = &created["spec"]["workload"]["config"]["containers"][0];
    assert_eq!(container["resources"]["cpuMillicores"], 500);
    assert_eq!(container["resources"]["memoryBytes"], 4_294_967_296_u64);
    assert_eq!(
        container["ports"],
        json!([{ "name": "http", "port": 3000 }])
    );
    assert_eq!(container["healthCheck"]["port"], "http");
    assert_eq!(container.get("environment"), None);
}

#[gpui_kit::test]
async fn the_form_works_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_form(cx, &fixture).await;
    let versions = ["x86_64", "aarch64"].map(|name| version(name, true, &[80], json!([])));
    answer_image(&fixture, json!(versions));
    look_up(cx, window, &screen, "nginx:1.29");
    // Look up, both kinds of machine, technical details, the name.
    press(cx, window, &["tab", "tab", "tab", "enter"]);
    fixture.api.reply("createService", made());
    answer_new_service(&fixture);
    press(cx, window, &["tab", "tab", "tab", "enter"]);
    // One copy less is no stop while there is one copy.
    press(cx, window, &["tab", "enter"]);
    expect(&spoken(cx, window), &["Size: 2 copies"]);
    click_far(cx, window, "create");
    let config = &sent(&fixture, "createService")[0].body["spec"]["workload"]["config"];
    assert_eq!(config["architecture"], "aarch64");
    assert_eq!(config["replicas"], 2);
}

#[gpui_kit::test]
async fn an_operator_sees_how_many_machines_there_are(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let me = FakeResponse::new(200, common::operator());
    fixture.api.reply("getMe", me);
    let organisations = FakeResponse::new(200, common::organisations());
    fixture.api.reply("listOrganisations", organisations);
    let (window, _, screen) = on_form_of(cx, &fixture).await;
    let machines = common::machines(5);
    let count = |kind: &str| {
        let all = machines["items"].as_array().unwrap().iter();
        all.filter(|one| one["inventory"]["architecture"] == kind)
            .count()
    };
    let said = [
        format!("Intel or AMD, 64-bit, {}", words::machines(count("x86_64"))),
        format!("ARM, 64-bit, {}", words::machines(count("aarch64"))),
    ];
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, machines.clone()));
    let versions = ["x86_64", "aarch64"].map(|name| version(name, true, &[80], json!([])));
    answer_image(&fixture, json!(versions));
    look_up(cx, window, &screen, "nginx:1.29");
    settle(cx);
    let said = said.each_ref().map(String::as_str);
    expect(&spoken(cx, window), &said);
}

#[gpui_kit::test]
async fn what_no_machine_can_take_cannot_be_chosen(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let me = FakeResponse::new(200, common::operator());
    fixture.api.reply("getMe", me);
    let organisations = FakeResponse::new(200, common::organisations());
    fixture.api.reply("listOrganisations", organisations);
    let (window, _, screen) = on_form_of(cx, &fixture).await;
    let mut machines = common::machines(1);
    machines["items"][0]["cluster"]["budgets"]["permanent"]["cpuMillicores"] = json!(1100);
    let machines = FakeResponse::new(200, machines);
    fixture.api.reply("listNodes", machines);
    let versions = [("aarch64", false), ("x86_64", true)]
        .map(|(name, available)| version(name, available, &[], json!([])));
    answer_image(&fixture, json!(versions));
    look_up(cx, window, &screen, "nginx:1.29");
    settle(cx);
    click(cx, window, "aarch64");
    click_far(cx, window, "size");
    click_far(cx, window, "large");
    let too_large = format!("Large, 2 CPUs, 4 GB, {}", words::TOO_LARGE);
    expect(
        &spoken(cx, window),
        &[
            "Intel or AMD, 64-bit, 1 machine, 64 MB to download",
            "Size: 1 copy, 0.25 CPU, 256 MB",
            &too_large,
        ],
    );

    // One's own size is held against the machines as well. A copy takes a
    // little more there than its own size.
    click_far(cx, window, "own");
    fill(cx, window, &screen, 1, "1.001");
    let wrong = &errors::NO_MACHINE_FITS.what;
    expect(&spoken(cx, window), &[wrong]);
    click(cx, window, "create");
    assert!(sent(&fixture, "createService").is_empty());
    fill(cx, window, &screen, 1, "1");
    fixture.api.reply("createService", made());
    answer_new_service(&fixture);
    click(cx, window, "create");
    let config = &sent(&fixture, "createService")[0].body["spec"]["workload"]["config"];
    assert_eq!(config["architecture"], "x86_64");
}

#[gpui_kit::test]
async fn a_lost_answer_does_not_make_the_service_twice(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell, screen) = on_form(cx, &fixture).await;
    answer_image(&fixture, json!([version("x86_64", true, &[], json!([]))]));
    look_up(cx, window, &screen, "nginx:1.29");
    // The SDK tries once more by itself.
    fixture.api.disconnect("createService");
    fixture.api.disconnect("createService");
    click_far(cx, window, "create");
    assert!(matches!(stage(cx, &screen), Stage::Uncertain(_)));

    // Someone who goes elsewhere before the answer comes stays there.
    let answer = fixture.api.reply_later("createService");
    press_far(cx, window, "retry");
    cx.run_until_parked();
    fixture.answer_services();
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Connection, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    answer.send(made());
    settle(cx);
    spoken(cx, window);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Connection);
    // The next service starts with an empty form, not at the one just made.
    let form = Route::NewService(id(LAB), id(PROJECT));
    visit(cx, window, &shell, form);
    spoken(cx, window);
    settle(cx);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), form);
    assert_eq!(fields(cx, &screen), [""; 6]);
    let tries = sent(&fixture, "createService");
    assert_eq!(tries.len(), 3);
    assert!(tries.iter().all(|one| one.path == tries[0].path
        && one.operation_id == tries[0].operation_id
        && one.body == tries[0].body));
}

fn session(cx: &mut TestAppContext) -> State {
    cx.update(|cx| Session::global(cx).read(cx).state().clone())
}

/// Finds an image and types a variable with a value that is nobody else's.
fn fill_in_a_secret(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    fixture: &Fixture,
    screen: &Entity<NewServiceScreen>,
) {
    answer_image(fixture, json!([version("x86_64", true, &[], json!([]))]));
    look_up(cx, window, screen, "nginx:1.29");
    click_far(cx, window, "variables");
    click_far(cx, window, "add-variable");
    let row = cx.update(|cx| screen.read(cx).variables()[0].map(Clone::clone));
    retype(cx, window, &row[0], "TOKEN");
    retype(cx, window, &row[1], "only-for-ada");
}

/// Creates the service, whose answer never comes.
fn lose_the_answer(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    fixture: &Fixture,
    screen: &Entity<NewServiceScreen>,
) {
    fixture.api.disconnect("createService");
    fixture.api.disconnect("createService");
    click_far(cx, window, "create");
    assert!(matches!(stage(cx, screen), Stage::Uncertain(_)));
}

fn expect_blank(cx: &mut TestAppContext, screen: &Entity<NewServiceScreen>) {
    assert_eq!(fields(cx, screen), [""; 6]);
    let image = cx.update(|cx| screen.read(cx).image().clone());
    assert_eq!(value(cx, &image), "");
    assert!(cx.update(|cx| screen.read(cx).variables().is_empty()));
    assert!(ports(cx, screen).is_empty());
    assert_eq!(cx.update(|cx| screen.read(cx).copies()), 1);
    assert_eq!(stage(cx, screen), Stage::Editing(None));
}

/// Signs out with a filled in form. With a `newer` session of someone else on
/// this computer, that leads straight to it.
async fn sign_out_of_a_form(cx: &mut TestAppContext, newer: bool) {
    let fixture = Fixture::signed_in();
    let (window, shell, screen) = on_form(cx, &fixture).await;
    fill_in_a_secret(cx, window, &fixture, &screen);
    lose_the_answer(cx, window, &fixture, &screen);
    visit(cx, window, &shell, Route::Connection);
    let signed_out = FakeResponse::new(204, Value::Null);
    fixture.api.reply("signOut", signed_out);
    if newer {
        let origin = fixture.api.client().origin().clone();
        fixture.save_session_for(&origin);
        let other = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f6";
        let me = common::me().to_string().replace(common::ADA, other);
        let me = serde_json::from_str(&me).unwrap();
        fixture.api.reply("getMe", FakeResponse::new(200, me));
        let organisations = FakeResponse::new(200, common::organisations());
        fixture.api.reply("listOrganisations", organisations);
        fixture.answer_services();
    }
    click(cx, window, "sign-out");
    assert_eq!(matches!(session(cx), State::SignedIn(_)), newer);
    expect_blank(cx, &screen);
    visit(cx, window, &shell, Route::NewService(id(LAB), id(PROJECT)));
    let tree = spoken(cx, window);
    assert!(!tree.contains("only-for-ada"), "{tree}");
    assert!(
        !tree.contains(&*errors::SERVICE_MAY_EXIST.what),
        "nobody else hears of it: {tree}"
    );
    // Nothing of the old form was asked for again.
    assert_eq!(sent(&fixture, "lookupImage").len(), 1);
}

#[gpui_kit::test]
async fn what_someone_typed_is_gone_after_they_sign_out(cx: &mut TestAppContext) {
    sign_out_of_a_form(cx, false).await;
}

#[gpui_kit::test]
async fn what_someone_typed_is_gone_when_another_person_takes_over(cx: &mut TestAppContext) {
    sign_out_of_a_form(cx, true).await;
}

#[gpui_kit::test]
async fn a_form_that_waits_to_retry_is_free_again_after_the_session_ended(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell, screen) = on_form(cx, &fixture).await;
    fill_in_a_secret(cx, window, &fixture, &screen);
    lose_the_answer(cx, window, &fixture, &screen);
    let ended = FakeResponse::problem(401, "unauthenticated");
    fixture.api.reply("createService", ended);
    click_far(cx, window, "retry");
    assert_eq!(session(cx), State::Expired);
    expect_blank(cx, &screen);

    // Signed in again with the command line tool, which the Console notices by
    // itself, the same form takes the next service.
    fixture.answer_me();
    fixture.answer_services();
    visit(cx, window, &shell, Route::Connection);
    fixture.save_session_for(fixture.api.client().origin());
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
    assert!(matches!(session(cx), State::SignedIn(_)));
    visit(cx, window, &shell, Route::NewService(id(LAB), id(PROJECT)));
    expect(
        &spoken(cx, window),
        &[
            &errors::SERVICE_MAY_EXIST.what,
            &errors::SERVICE_MAY_EXIST.then,
        ],
    );
    answer_image(&fixture, json!([version("x86_64", true, &[], json!([]))]));
    look_up(cx, window, &screen, "nginx:1.29");
    fixture.api.reply("createService", made());
    answer_new_service(&fixture);
    click_far(cx, window, "create");
    assert_eq!(sent(&fixture, "createService").len(), 4);
    assert!(matches!(session(cx), State::SignedIn(_)));
}
