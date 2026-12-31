//! Draws the application's real shell into an image, without a display. The
//! session comes from a fake API, so nothing reaches a network.

use std::{cell::RefCell, rc::Rc, sync::Arc, thread, time::Duration};

#[path = "../../tests/common/fixture.rs"]
#[allow(dead_code, reason = "each test program and example uses a part of it")]
mod fixture;
#[path = "../../tests/common/shop.rs"]
#[allow(dead_code, reason = "each test program and example uses a part of it")]
mod shop;

#[path = "canvas_reference.rs"]
mod canvas_reference;
#[path = "parts.rs"]
mod parts;
#[path = "pieces.rs"]
mod pieces;

use canaveral_console::project_canvas::map::Thing;
use canaveral_console::{
    api::Connection,
    bridge, init, kit,
    model::{
        palette::{Appearance, Contrast},
        route::Route,
    },
    screens::Navigate,
    service_panel::{self, ServicePanel},
    shell::Shell,
    window_options,
};
use canaveral_sdk::{
    testing::{FakeNetworkStream, FakeResponse, FakeStream},
    types::Id,
};
use fixture::Fixture;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Focusable as _,
    HeadlessAppContext, InputEvent as _, IntoElement, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, Result, ScrollDelta,
    ScrollEvent, Styled as _, Window, WindowBounds, div, platform, point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use image::RgbaImage;

/// The session to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FakeSession {
    /// There is no profile and no account on this computer yet.
    FirstUse,
    /// Nobody has signed in to the profile in use. Two profiles are saved.
    SignedOut,
    /// Ada Example, a member of two organisations.
    SignedIn,
    /// Ben Example, who only uses apps.
    Member,
    PrivateApp(FakeApp),
    /// Ben Example, as an admin of one of the two projects.
    ProjectAdmin,
    /// The API is still answering.
    Connecting,
    /// The API no longer accepts the saved session.
    Expired,
    /// The API cannot be reached.
    Unreachable,
    /// No fake API: the sign-in and the installation that the application
    /// itself would use, from the environment.
    Saved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FakeApp {
    Closed,
    Connecting,
    Open,
    Failed,
}

/// One thing that a person does on the screen before it is drawn.
#[cfg_attr(
    test,
    allow(
        dead_code,
        reason = "The separate snapshot test uses additional actions."
    )
)]
#[derive(Clone, Debug)]
pub(crate) enum Step {
    Press(String),
    /// Clicks the last control with this name.
    Click(String),
    Focus(String),
    #[cfg(test)]
    DamagedAppearance,
    Theme(canaveral_console::model::themes::BuiltIn),
    CanvasReference,
    LongPanelWords,
    CanvasDrafts(usize),
    CanvasSavedPlaces,
    DetailRead(DetailRead),
    /// Opens the menu of what is at this point.
    RightClick(f32, f32),
    /// Applies the changes in the review, which make one service.
    Create,
    #[cfg(test)]
    SelectDatabase,
    #[cfg(test)]
    SelectManagedService,
    #[cfg(test)]
    SelectVolumeBlock,
    #[cfg(test)]
    MenuItem(&'static str),
    #[cfg(test)]
    ClickTab(&'static str),
    #[cfg(test)]
    RecheckAccess,
    /// Types into what has the focus. `@file` types what the file holds, so
    /// that a password is on no command line.
    Type(String),
}

/// A read or a larger fixture for one of the resource detail pages.
#[cfg_attr(
    test,
    allow(dead_code, reason = "The renderer CLI supplies these states.")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DetailRead {
    Loading,
    Missing,
    Refused,
    Failed,
    Ready,
    Trouble,
    Long,
    Many,
}

fn detail_read(snapshot: &Snapshot) -> Option<DetailRead> {
    snapshot.steps.iter().rev().find_map(|step| match step {
        Step::DetailRead(read) => Some(*read),
        _ => None,
    })
}

const LONG_HOST: &str =
    "api.for-verifying-workshop-projects-and-all-their-releases.apps.example.com";

fn answer_detail(
    fixture: &Fixture,
    operation: &'static str,
    mut data: serde_json::Value,
    read: Option<DetailRead>,
) {
    let response = match read {
        Some(DetailRead::Loading) => {
            fixture.api.hang(operation);
            return;
        }
        Some(DetailRead::Missing) => FakeResponse::problem(404, "not_found"),
        Some(DetailRead::Refused) => FakeResponse::problem(403, "forbidden"),
        Some(DetailRead::Failed) => FakeResponse::problem(500, "internal"),
        Some(DetailRead::Long) => {
            match operation {
                "getRoute" => {
                    data["spec"]["workload"]["config"]["listener"]["hostname"] = LONG_HOST.into();
                }
                "getVm" => {
                    data["spec"]["name"] = "Example service testing and delivery for the workshop and all its projects".into();
                }
                _ => {
                    data["spec"]["image"] = "images.example.com/team/software/long-lived-environment-for-tests-and-releases:2026-12-30".into();
                }
            }
            FakeResponse::new(200, data)
        }
        Some(DetailRead::Trouble) if operation == "getVm" => {
            data["conditions"] = serde_json::json!([{
                "type": "placement_blocked",
                "reason": "insufficient_budget",
            }]);
            data["observed"] = serde_json::json!([]);
            FakeResponse::new(200, data)
        }
        Some(DetailRead::Ready) if operation == "getVm" => {
            data["replicaSteps"] = serde_json::json!([{
                "replica": 0,
                "remotePlacement": { "state": "placed", "nodeId": fixture::NODE_ONE },
            }]);
            fixture
                .api
                .reply("listNodes", FakeResponse::new(200, fixture::nodes()));
            FakeResponse::new(200, data)
        }
        Some(DetailRead::Many) => {
            if let Some(first) = data["observed"]
                .as_array()
                .and_then(|reports| reports.first())
            {
                let reports: Vec<_> = (0..12)
                    .map(|replica| {
                        let mut report = first.clone();
                        report["replica"] = replica.into();
                        report
                    })
                    .collect();
                data["observed"] = reports.into();
            }
            FakeResponse::new(200, data)
        }
        None | Some(DetailRead::Ready | DetailRead::Trouble) => FakeResponse::new(200, data),
    };
    fixture.api.reply(operation, response);
}

fn answer_settings_view(fixture: &Fixture, route: Route, read: Option<DetailRead>) {
    use serde_json::json;

    let (operation, mut body) = match route {
        Route::Settings => {
            let mut settings = fixture::settings();
            let mut budget = fixture::budget_setting();
            budget["value"]["permanent"]["diskBytes"] = 9_007_199_254_740_991_u64.into();
            settings["items"].as_array_mut().unwrap().push(budget);
            ("listSettings", settings)
        }
        Route::Database(..) | Route::Databases => {
            let mut databases = fixture::databases();
            if read == Some(DetailRead::Ready) {
                databases["items"][0] =
                    fixture::served_orders("running", "running", Some(fixture::SERVICE));
            }
            ("listDatabases", databases)
        }
        Route::Projects if read.is_some() => ("listProjects", fixture::projects()),
        Route::Project(..) => ("getProject", fixture::project()),
        Route::Organisation(..) if read.is_some() => ("getOrganisation", fixture::organisation()),
        Route::Dashboard => ("listOrganisations", fixture::organisations()),
        _ => return,
    };
    if route == Route::Dashboard && read.is_none() {
        return;
    }
    if matches!(route, Route::Project(..)) && read.is_none() {
        fixture.api.reply(
            "listGrantCandidates",
            FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
        );
        return;
    }

    let response = match read {
        Some(DetailRead::Loading) => {
            fixture.api.hang(operation);
            return;
        }
        Some(DetailRead::Refused) => FakeResponse::problem(403, "forbidden"),
        Some(DetailRead::Failed | DetailRead::Trouble) => FakeResponse::problem(500, "internal"),
        Some(DetailRead::Missing) if body["items"].is_null() => {
            FakeResponse::problem(404, "not_found")
        }
        Some(DetailRead::Missing) => {
            body["items"] = json!([]);
            FakeResponse::new(200, body)
        }
        Some(DetailRead::Long) => {
            let long = "Example settings for the workshop and all its delivery projects";
            if let Some(first) = body["items"]
                .as_array_mut()
                .and_then(|items| items.first_mut())
            {
                if operation == "listDatabases" {
                    first["spec"]["name"] = long.into();
                } else {
                    first["name"] = long.into();
                }
            } else {
                body["name"] = long.into();
            }
            FakeResponse::new(200, body)
        }
        Some(DetailRead::Many) => {
            match route {
                Route::Settings => {
                    let settings = body["items"].as_array_mut().unwrap();
                    let first = settings[0].clone();
                    settings.extend((1..=16).map(|index| {
                        let mut setting = first.clone();
                        setting["name"] = format!("Example setting {index}").into();
                        setting["key"] = format!("example.setting{index}").into();
                        setting
                    }));
                }
                Route::Project(..) => {
                    let mut page = fixture::project_members();
                    let members = page["items"].as_array_mut().unwrap();
                    let first = members[1].clone();
                    members.extend((3..=18).map(|index| {
                        let mut member = first.clone();
                        member["id"] = format!("8c000000-0000-4000-8000-{index:012}").into();
                        member["displayName"] = format!("Workshop Member {index}").into();
                        member
                    }));
                    fixture
                        .api
                        .reply("listProjectMembers", FakeResponse::new(200, page));
                }
                Route::Database(..) | Route::Databases => {
                    let records = body["items"].as_array_mut().unwrap();
                    let first = records[0].clone();
                    records.extend((3..=18).map(|index| {
                        let mut record = first.clone();
                        record["id"] = format!("12000000-0000-4000-8000-{index:012}").into();
                        record["spec"]["name"] = format!("database-{index}").into();
                        record
                    }));
                }
                _ => {}
            }
            FakeResponse::new(200, body)
        }
        None | Some(DetailRead::Ready) => FakeResponse::new(200, body),
    };
    fixture.api.reply(operation, response);
}

fn long_project_log() -> serde_json::Value {
    let at = 1_798_500_000_000;
    let lines = (0..32)
        .map(|index| {
            fixture::log_line(
                at + index,
                "web",
                "stdout",
                "A request finished successfully",
            )
        })
        .collect();
    let mut copies = vec![fixture::log_copy(
        0,
        fixture::NODE_ONE,
        "available",
        vec![fixture::log_run(1, lines)],
    )];
    copies.extend(
        (1..=5).map(|copy| fixture::log_copy(copy, fixture::NODE_TWO, "host_unreachable", vec![])),
    );
    fixture::log_page("long-log", false, copies)
}

/// How the service of the fake API does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FakeService {
    /// One copy does well, one starts, one is broken and one has no node.
    Mixed,
    Healthy,
    /// All its copies do well, and one of its volumes is almost full.
    Filling,
    /// Its one copy does well, and it has a volume.
    Single,
    Starting,
    Broken,
    /// No node can take its copies.
    Waiting,
    /// Someone stopped it, and a copy still has to.
    Stopping,
    Stopped,
}

impl FakeService {
    /// What `getService` answers, without and with what the copies wrote.
    fn answers(self) -> [serde_json::Value; 2] {
        match self {
            Self::Mixed => [fixture::api_service(), fixture::api_service_output()],
            // It also reads a password.
            Self::Healthy => {
                let password = [fixture::DATABASE_PASSWORD];
                let service = fixture::with_secrets(fixture::healthy_service(), &password);
                [service.clone(), service]
            }
            Self::Filling => [fixture::healthy_service(), fixture::healthy_service()],
            Self::Single => {
                let volume =
                    serde_json::json!([{ "id": fixture::UPLOADS, "destination": "/data" }]);
                [
                    fixture::single_service(volume.clone()),
                    fixture::single_service(volume),
                ]
            }
            Self::Starting => [fixture::starting_service(), fixture::starting_service()],
            Self::Broken => [fixture::broken_service(), fixture::broken_service_output()],
            Self::Waiting => [fixture::stuck_service(), fixture::stuck_service()],
            Self::Stopping => [fixture::stopping_service(), fixture::stopping_service()],
            Self::Stopped => [fixture::stopped_service(), fixture::stopped_service()],
        }
    }

    /// What `getServiceMetrics` answers.
    fn used(self) -> serde_json::Value {
        match self {
            Self::Mixed => fixture::full_use(),
            Self::Healthy | Self::Filling => fixture::healthy_use(),
            Self::Starting => fixture::first_use(),
            Self::Broken => fixture::ended_use(),
            // One that is stopped has no copies, so the API names none. Of the
            // single one nothing is measured.
            Self::Single | Self::Waiting | Self::Stopping | Self::Stopped => fixture::no_use(),
        }
    }
}

/// What to draw.
pub(crate) struct Snapshot {
    pub route: Route,
    pub appearance: Appearance,
    pub contrast: Contrast,
    pub session: FakeSession,
    pub service: FakeService,
    /// Draw only the panel of the service, as it is beside a canvas.
    pub panel: bool,
    pub logs: bool,
    pub offline_logs: bool,
    pub text_size: u16,
    /// Width and height of the window's content, in points.
    pub size: (u16, u16),
    /// Pixels for each point. A Retina display has 2.
    pub scale: f32,
    /// Shows a cluster of so many machines, for the Cluster screen.
    pub machines: Option<usize>,
    /// Shows so many projects of all sizes, for the Projects screen.
    pub projects: Option<usize>,
    /// What to do on the screen first, to show the focus or a dialog for
    /// example.
    pub steps: Vec<Step>,
    /// How many blocks the project has on its canvas.
    pub blocks: usize,
    /// A member said that one of its services does not work.
    pub reported: bool,
    /// The virtual machines beside them.
    pub vms: usize,
    /// Also a service without a volume, and a volume that nothing uses.
    pub lone: bool,
    /// Two databases, one saved connection, and a service kept by a stack.
    pub canvas_databases: bool,
    /// Show what happens when the fake API refuses a service edit.
    pub refuse_edit: bool,
}

/// Call this on the main thread, where GPUI expects the code for macOS to run.
/// A screen of one thing of the fake API, by name: `organisation` is Example
/// Lab, `project` is Example Website, `service` its API, `vm` its builder,
/// `request` its waiting ephemeral request, `simulator` the one it borrowed and
/// `route` its HTTPS route. With
/// the identifiers of an organisation, a project and a thing after the name,
/// such as `node:ID` or `vm:ID/ID/ID`, it is a screen of a real installation.
pub(crate) fn detail(name: &str) -> Option<Route> {
    if let Some((name, ids)) = name.split_once(':') {
        let ids: Vec<_> = ids
            .split('/')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        return match (name, ids.as_slice()) {
            ("organisation", &[id]) => Some(Route::Organisation(id)),
            ("node", &[id]) => Some(Route::Node(id)),
            ("project", &[organisation, id]) => Some(Route::Project(organisation, id)),
            ("project-charts", &[organisation, id]) => Some(Route::ProjectCharts(organisation, id)),
            ("project-logs", &[organisation, id]) => Some(Route::ProjectLogs(organisation, id)),
            ("canvas", &[organisation, id]) => Some(Route::ProjectCanvas(organisation, id)),
            ("service", &[organisation, project, id]) => {
                Some(Route::Service(organisation, project, id))
            }
            ("vm", &[organisation, project, id]) => Some(Route::Vm(organisation, project, id)),
            ("database", &[organisation, project, id]) => {
                Some(Route::Database(organisation, project, id))
            }
            ("request", &[organisation, project, id]) => {
                Some(Route::Ephemeral(organisation, project, id))
            }
            ("route", &[organisation, project, id]) => {
                Some(Route::RouteDetail(organisation, project, id))
            }
            _ => None,
        };
    }
    let lab = fixture::LAB.parse().ok()?;
    let project = fixture::PROJECT.parse().ok()?;
    match name {
        "placement" => Some(Route::Placement),
        "organisation" => Some(Route::Organisation(lab)),
        "canvas" => Some(Route::ProjectCanvas(lab, project)),
        "project" => Some(Route::Project(lab, project)),
        "project-charts" => Some(Route::ProjectCharts(lab, project)),
        "project-logs" => Some(Route::ProjectLogs(lab, project)),
        "home" => Some(Route::Projects),
        "service" => Some(Route::Service(lab, project, fixture::SERVICE.parse().ok()?)),
        "new-service" => Some(Route::NewService(lab, project)),
        "vm" => Some(Route::Vm(lab, project, fixture::BUILDER.parse().ok()?)),
        "database" => Some(Route::Database(lab, project, fixture::ORDERS.parse().ok()?)),
        "request" => Some(Route::Ephemeral(
            lab,
            project,
            fixture::WAITING.parse().ok()?,
        )),
        "simulator" => Some(Route::Ephemeral(lab, project, borrowed())),
        "route" => Some(Route::RouteDetail(lab, project, fixture::WEB.parse().ok()?)),
        _ => None,
    }
}

/// Draws every shared piece of the kit on one sheet, instead of a screen.
pub(crate) fn render_pieces(snapshot: &Snapshot) -> Result<RgbaImage> {
    let fixture = Fixture::signed_out();
    let (mut cx, window, _) = open(fixture.connection(), snapshot, pieces::Pieces::build)?;
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    cx.capture_screenshot(window)
}

pub(crate) fn render_parts(snapshot: &Snapshot) -> Result<RgbaImage> {
    let fixture = Fixture::signed_out();
    let (mut cx, window, _) = open(fixture.connection(), snapshot, parts::Parts::build)?;
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    for action in &snapshot.steps {
        step(&mut cx, window, action)?;
    }
    cx.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    cx.capture_screenshot(window)
}

fn reference_image(tag: &str) -> serde_json::Value {
    serde_json::json!({
        "registry": "docker.io", "repository": "example/web", "tag": tag,
        "digest": format!("sha256:{}", "a".repeat(64)),
    })
}

fn reference_logs() -> serde_json::Value {
    let events = [
        ("stdout", "Listening on 0.0.0.0:8080"),
        ("stdout", "Health check passed"),
        ("stdout", "GET /cart 200 18ms"),
        ("stdout", "POST /orders 201 64ms"),
        ("stderr", "Slow query: orders 812ms"),
        ("stdout", "GET /products 200 9ms"),
        ("stderr", "Mail service refused the request"),
        ("stdout", "Retrying in 5s"),
        ("stdout", "Mail queued"),
    ];
    let lines = events
        .into_iter()
        .enumerate()
        .map(|(index, (stream, text))| {
            fixture::log_line(
                1_798_500_000_000 + (index as u64) * 1_000,
                "main",
                stream,
                text,
            )
        })
        .collect();
    fixture::log_page(
        "reference",
        false,
        vec![fixture::log_copy(
            0,
            fixture::NODE_ONE,
            "available",
            vec![fixture::log_run(1, lines)],
        )],
    )
}

pub(crate) fn render(snapshot: &Snapshot) -> Result<RgbaImage> {
    let read = detail_read(snapshot);
    if read.is_some()
        && (!matches!(snapshot.session, FakeSession::SignedIn)
            || snapshot.machines.is_some()
            || snapshot.projects.is_some()
            || !matches!(
                snapshot.route,
                Route::Vm(..)
                    | Route::RouteDetail(..)
                    | Route::Ephemeral(..)
                    | Route::Database(..)
                    | Route::Databases
                    | Route::Project(..)
                    | Route::ProjectLogs(..)
                    | Route::Projects
                    | Route::Organisation(..)
                    | Route::Dashboard
                    | Route::Settings
            ))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Read cases need a supported screen and a fake signed-in session.",
        )
        .into());
    }
    let reference = snapshot
        .steps
        .iter()
        .any(|step| matches!(step, Step::CanvasReference));
    if reference
        && (snapshot.session != FakeSession::SignedIn
            || snapshot.panel
            || !matches!(snapshot.route, Route::ProjectCanvas(..)))
    {
        return Err(std::io::Error::other(
            "The reference uses the canvas route with the signed-in test session.",
        )
        .into());
    }
    let opens = |tab: &str| {
        snapshot
            .steps
            .iter()
            .any(|step| matches!(step, Step::Click(name) if name == tab))
    };
    let long = snapshot
        .steps
        .iter()
        .any(|step| matches!(step, Step::LongPanelWords));
    let broken_reference = reference && matches!(snapshot.service, FakeService::Broken);
    let mut shop = shop::Shop::new(if reference { 8 } else { snapshot.blocks });
    if broken_reference {
        let output = fixture::broken_service_output();
        let web = &mut shop.services[0];
        for field in ["observed", "replicaSteps", "replicaOutput"] {
            web[field] = output[field].clone();
        }
        web["spec"]["workload"]["config"]["replicas"] = 1.into();
    }
    if reference && opens("Variables") {
        shop = shop.with_secrets().with_databases();
        shop.secrets[0]["name"] = "SESSION_KEY".into();
        shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"] = serde_json::json!([
            { "name": "LOG_LEVEL", "value": "info" },
            { "name": "PUBLIC_URL", "value": "https://shop.example.com" },
        ]);
    }
    if long {
        shop.routes[0]["spec"]["workload"]["config"]["listener"]["hostname"] =
            "checkout-public-preview.europe-west.service-management.example.com".into();
    }
    if !reference && snapshot.blocks > 0 {
        shop = shop.with_secrets();
    }
    let restored_drafts = reference
        .then(|| {
            let volumes = shop.volumes.len();
            let api = shop.services[1]["id"].as_str().unwrap().to_owned();
            let first = shop.free_volume();
            let second = shop.free_volume();
            shop.services[1]["spec"]["workload"]["config"]["replicas"] = 1.into();
            shop.keeps_on(volumes, fixture::NODE_ONE);
            shop.keeps_on(volumes + 1, fixture::NODE_ONE);
            format!("attach {api} {first} /first main\nattach {api} {second} /second main\n")
        })
        .or_else(|| {
            let count = snapshot.steps.iter().find_map(|step| match step {
                Step::CanvasDrafts(count) => Some(*count),
                _ => None,
            })?;
            let service = shop
                .services
                .iter()
                .position(|service| service["spec"]["workload"]["config"]["replicas"] == 1)
                .expect("the project fixture has a service with one copy");
            let service = shop.services[service]["id"].as_str().unwrap().to_owned();
            let mut drafts = String::new();
            for one in 1..=count {
                use std::fmt::Write as _;
                let volume = shop.free_volume();
                let index = shop.volumes.len() - 1;
                shop.volumes[index]["spec"]["name"] = format!("draft-data-{one}").into();
                shop.keeps_on(index, fixture::NODE_ONE);
                writeln!(drafts, "attach {service} {volume} /draft-{one} main").unwrap();
            }
            Some(drafts)
        });
    if snapshot.canvas_databases {
        shop = shop.with_databases();
        let stack = shop::id(0x7c, 1);
        shop.services[0]["managedBy"] = serde_json::json!({ "kind": "stack", "id": stack });
        for (kind, id, x, y) in [
            ("route", &shop.routes[0]["id"], -340, 0),
            ("service", &shop.services[0]["id"], 0, 0),
            ("volume", &shop.volumes[0]["id"], 340, -140),
            ("database", &shop.databases[0]["id"], 340, 24),
            ("volume", &shop.volumes[1]["id"], 680, 24),
        ] {
            shop.places
                .push(serde_json::json!({ "kind": kind, "id": id, "x": x, "y": y }));
        }
    }
    if snapshot
        .steps
        .iter()
        .any(|step| matches!(step, Step::CanvasSavedPlaces))
    {
        shop.places.clear();
        for (index, service) in shop.services.iter().take(3).enumerate() {
            shop.places.push(serde_json::json!({
                "kind": "service", "id": service["id"], "x": 64, "y": 64 + 80 * index,
            }));
        }
    }
    if snapshot.reported {
        shop.report(1.min(shop.services.len() - 1));
    }
    if snapshot.lone {
        shop.service("notes", 1);
        shop.free_volume();
    }
    for (name, state) in VMS.into_iter().cycle().take(snapshot.vms) {
        shop.vm(name, state, None);
    }
    let on_canvas = matches!(snapshot.route, Route::ProjectCanvas(..));
    let canvas_service = on_canvas && !snapshot.panel;
    if canvas_service && !shop.services.is_empty() {
        let generation = if reference { 4 } else { 3 };
        shop.services[0]["generation"] = serde_json::json!(generation);
        for copy in shop.services[0]["observed"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            copy["generation"] = serde_json::json!(generation);
        }
    }
    if reference {
        let config = &mut shop.services[0]["spec"]["workload"]["config"];
        config["containers"][0]["image"] = reference_image("2.8.0");
        if long {
            config["containers"][0]["image"]["repository"] =
                "example-commerce/fulfilment/europe-west/checkout-preview-web-container".into();
        }
        config["containers"][0]["healthCheck"] = serde_json::json!({
            "port": "http", "intervalSeconds": 10, "timeoutSeconds": 3, "failureThreshold": 3,
        });
    }
    let answers = || {
        if canvas_service && !shop.services.is_empty() {
            let service = shop.services[0].clone();
            [service.clone(), service]
        } else {
            snapshot.service.answers()
        }
    };
    let creates = snapshot
        .steps
        .iter()
        .any(|step| matches!(step, Step::Create));
    let mut screen = None;
    let fixture = match snapshot.session {
        FakeSession::FirstUse | FakeSession::SignedOut => Fixture::signed_out(),
        _ => Fixture::signed_in(),
    };
    if snapshot.refuse_edit {
        fixture
            .api
            .reply_by("editService", |_| FakeResponse::problem(403, "forbidden"));
    }
    if snapshot.panel
        || matches!(
            snapshot.route,
            Route::Service(..) | Route::ProjectCanvas(..)
        )
    {
        let [service, _] = answers();
        let mut earlier = service["spec"].clone();
        earlier["workload"]["config"]["containers"][0]["image"] = serde_json::json!({
            "registry": "docker.io", "repository": "example/web", "tag": "1.0",
            "digest": format!("sha256:{}", "a".repeat(64)),
        });
        if canvas_service {
            earlier["workload"]["config"]["containers"][0]["volumes"] = serde_json::json!([]);
        }
        let ada = serde_json::json!({
            "kind": "person", "accountId": fixture::ADA, "displayName": "Ada Example"
        });
        let (changed, versions) = if reference {
            let now = canaveral_console::model::format::now();
            let version = |generation, tag, changed, actor| {
                let mut spec = earlier.clone();
                spec["workload"]["config"]["containers"][0]["image"] = reference_image(tag);
                if generation == 2 {
                    spec["workload"]["config"]["replicas"] = serde_json::json!(2);
                }
                serde_json::json!({
                    "generation": generation, "spec": spec, "wasReady": true, "missingVolumes": [],
                    "changedAt": changed, "changedBy": actor,
                })
            };
            (
                now.saturating_sub(12 * 60),
                vec![
                    version(3, "2.7.3", now.saturating_sub(86_400), ada.clone()),
                    version(
                        2,
                        "2.7.3",
                        now.saturating_sub(3 * 86_400),
                        serde_json::json!({
                            "kind": "person", "accountId": fixture::ADA, "displayName": "Sam Example"
                        }),
                    ),
                    version(
                        1,
                        "2.6.0",
                        now.saturating_sub(7 * 86_400),
                        serde_json::json!({
                            "kind": "project_key", "keyId": fixture::PROJECT
                        }),
                    ),
                ],
            )
        } else {
            (
                1_798_403_412,
                vec![serde_json::json!({
                    "generation": 2, "spec": earlier, "wasReady": true, "missingVolumes": [],
                    "changedAt": 1_798_403_012, "changedBy": ada,
                })],
            )
        };
        fixture.api.reply(
            "listServiceVersions",
            FakeResponse::new(
                200,
                serde_json::json!({
                    "generation": service["generation"], "wasReady": true, "changedAt": changed,
                    "changedBy": ada, "versions": versions,
                }),
            ),
        );
    }
    if !on_canvas
        && snapshot
            .steps
            .iter()
            .any(|step| matches!(step, Step::Click(name) if name == "Variables"))
    {
        fixture.answer_databases();
    }
    if snapshot.logs || (reference && opens("Logs")) {
        let pages = if reference {
            vec![reference_logs()]
        } else if snapshot.offline_logs {
            vec![fixture::offline_logs()]
        } else {
            fixture::sample_log_pages().to_vec()
        };
        for page in pages {
            fixture
                .api
                .reply("getServiceLogs", FakeResponse::new(200, page));
        }
    }
    let mut private_connection: Option<FakeNetworkStream> = None;
    match snapshot.session {
        // Two made-up profiles, one of them signed in.
        FakeSession::SignedOut => {
            fixture.save_profile("default", "http://localhost");
            let lab = fixture.save_profile("lab", "http://127.0.0.1:9");
            fixture.sign_in_profile("lab", &lab);
        }
        // An operator, so the Installation and Nodes screens have data too,
        // who owns Example Lab, so its screen and its projects have data as
        // well.
        FakeSession::SignedIn if snapshot.machines.is_some() => {
            let count = snapshot.machines.unwrap_or(1);
            if let Route::Node(id) = snapshot.route {
                // The panel asks before the map does.
                fixture.answer_machine(count, &id.to_string());
            }
            fixture.answer_cluster(count);
            fixture.answer_settings("listNodeSettings", None);
            if matches!(snapshot.route, Route::Projects | Route::ClusterSummary) {
                // Its project cards read what is in the projects once more.
                fixture.answer_cluster(count);
                for _ in 0..2 {
                    let routes = FakeResponse::new(200, fixture::routes());
                    fixture.api.reply("listRoutes", routes);
                }
                let claim = FakeResponse::new(200, fixture::hostname());
                fixture.api.reply("getHostname", claim);
                let places = FakeResponse::new(200, serde_json::json!({ "places": [] }));
                fixture.api.reply("getProjectCanvas", places);
                fixture
                    .api
                    .reply_by("getVm", |_| FakeResponse::new(200, fixture::builder()));
            }
        }
        FakeSession::SignedIn
            if read == Some(DetailRead::Many)
                && matches!(snapshot.route, Route::Dashboard | Route::Projects) =>
        {
            answer_projects(&fixture, 19);
        }
        FakeSession::SignedIn if snapshot.projects.is_some() => {
            answer_projects(&fixture, snapshot.projects.unwrap_or(1));
        }
        FakeSession::SignedIn => {
            answer_settings_view(&fixture, snapshot.route, read);
            fixture.answer_operator();
            if matches!(snapshot.route, Route::RouteDetail(..)) {
                let mut claim = fixture::hostname();
                match read {
                    Some(DetailRead::Long) => {
                        claim["hostname"] = LONG_HOST.into();
                        claim["txtName"] = format!("_canaveral.{LONG_HOST}").into();
                    }
                    Some(DetailRead::Ready | DetailRead::Many) => {
                        claim["state"] = "active".into();
                        claim["certificate"]["state"] = "ready".into();
                        claim["readyNodes"] =
                            serde_json::json!([fixture::NODE_ONE, fixture::NODE_TWO]);
                        if read == Some(DetailRead::Many) {
                            claim["nodes"] = (1..=12)
                                .map(|index| format!("4d000000-0000-4000-8000-{index:012}"))
                                .collect::<Vec<_>>()
                                .into();
                            claim["readyNodes"] = claim["nodes"].clone();
                        }
                        fixture
                            .api
                            .reply("listNodes", FakeResponse::new(200, fixture::nodes()));
                    }
                    Some(DetailRead::Trouble) => {
                        claim["state"] = "verified".into();
                        claim["certificate"]["state"] = "failed".into();
                    }
                    _ => {}
                }
                fixture
                    .api
                    .reply("getHostname", FakeResponse::new(200, claim));
            }
            if on_canvas {
                shop.answer(&fixture);
                // Only the shop answers for a service that is made, first
                // without it.
                if !creates && !shop.services.is_empty() {
                    if reference {
                        // Each tab reads the use again, how often is not fixed.
                        let used = snapshot.service.used();
                        fixture.api.reply_by("getServiceMetrics", move |_| {
                            FakeResponse::new(200, used.clone())
                        });
                    } else if snapshot
                        .steps
                        .iter()
                        .any(|step| matches!(step, Step::Click(name) if name == "Metrics"))
                    {
                        fixture.api.reply(
                            "getServiceMetrics",
                            FakeResponse::new(200, snapshot.service.used()),
                        );
                    }
                    if reference {
                        fixture.answer_no_choice();
                    } else {
                        shop.answer_panel(&fixture);
                    }
                }
                // A move is not saved, which is the only outcome that shows. The
                // places are read again before.
                let places = FakeResponse::new(200, serde_json::json!({ "places": [] }));
                fixture.api.reply("getProjectCanvas", places);
                let failure = FakeResponse::problem(403, "forbidden");
                fixture.api.reply("placeCanvasBlocks", failure);
            }
            fixture.api.reply(
                "getOrganisation",
                FakeResponse::new(200, fixture::organisation()),
            );
            fixture.answer_owner_reads();
            fixture.answer_projects();
            fixture.answer_project();
            fixture.answer_settings("listSettings", Some("listSettingChanges"));
            // The details of a key and of an invitation, once someone opens them.
            for (operation, body) in [
                ("getProjectKey", &fixture::project_keys()["items"][0]),
                ("getSetupAudit", &fixture::setup_audit()["items"][0]),
            ] {
                let answer = FakeResponse::new(200, body.clone());
                fixture.api.reply(operation, answer);
            }
            if snapshot.route == Route::Projects {
                fixture.answer_empty_projects();
            }
            if matches!(
                snapshot.route,
                Route::ProjectCharts(..) | Route::ProjectLogs(..)
            ) {
                fixture.api.reply_by("getServiceMetrics", |_| {
                    FakeResponse::new(200, fixture::healthy_use())
                });
                let logs = if read == Some(DetailRead::Many) {
                    long_project_log()
                } else {
                    fixture::sample_logs()
                };
                fixture.api.reply_by("getServiceLogs", move |_| {
                    FakeResponse::new(200, logs.clone())
                });
            }
            // The workloads of Example Website, for whichever screen is drawn. Two
            // screens read the services, each with other made-up ones.
            if matches!(snapshot.route, Route::Databases | Route::Database(..)) {
                fixture.answer_databases();
            }
            // The canvas and its panel share the standing answers of the shop. A
            // queued one for another screen would come before those.
            if !on_canvas && !creates {
                fixture.answer_services();
                for answer in answers() {
                    fixture
                        .api
                        .reply("getService", FakeResponse::new(200, answer));
                }
                let volumes = match snapshot.service {
                    FakeService::Filling => fixture::filling_volumes(96 << 20, 2),
                    _ => fixture::volumes(),
                };
                fixture
                    .api
                    .reply("listVolumes", FakeResponse::new(200, volumes));
                fixture.api.reply(
                    "getServiceMetrics",
                    FakeResponse::new(200, snapshot.service.used()),
                );
                fixture.answer_routes();
                fixture
                    .api
                    .reply("getHostname", FakeResponse::new(200, fixture::hostname()));
            }
            if !on_canvas {
                let secrets = FakeResponse::new(200, fixture::secrets(1));
                fixture.api.reply("listSecrets", secrets);
            }
            if matches!(
                snapshot.route,
                Route::NewService(..) | Route::ProjectCanvas(..)
            ) {
                // One machine of each kind that the image is for.
                let mut nodes = fixture::nodes();
                nodes["items"][0]["inventory"]["architecture"] = "x86_64".into();
                let nodes = FakeResponse::new(200, nodes);
                fixture.api.reply("listNodes", nodes);
            }
            // The healthy one is an image with nothing in its way, and the
            // broken one is not there.
            let mut image = fixture::nginx();
            let version = &mut image["platforms"][0];
            version["problems"] = serde_json::json!([]);
            version["ports"] = serde_json::json!([8080]);
            let ready = serde_json::json!([version.clone()]);
            let answer = match snapshot.service {
                FakeService::Healthy => FakeResponse::new(200, fixture::found_image(ready)),
                FakeService::Broken => FakeResponse::problem(404, "image_not_found"),
                _ => FakeResponse::new(200, fixture::nginx()),
            };
            fixture.api.reply("lookupImage", answer);
            fixture.answer_queue(true);
            if on_canvas {
                for _ in 0..2 {
                    fixture.answer_projects();
                }
                if !reference {
                    let apps = FakeResponse::new(200, fixture::shown_apps(true));
                    fixture.api.reply("listShownApps", apps);
                }
            } else {
                fixture.answer_vms();
                fixture.answer_routes();
                if !creates {
                    fixture.answer_databases();
                }
                fixture.api.reply_by("listShownApps", |request| {
                    let apps = if request.path.contains(fixture::PROJECT) {
                        fixture::shown_apps(true)
                    } else {
                        fixture::no_apps(&["Ada Example"])
                    };
                    FakeResponse::new(200, apps)
                });
                // The dialog that changes the tile of the service.
                fixture
                    .api
                    .reply("getService", FakeResponse::new(200, fixture::api_service()));
            }
            // Last, because the map reads some of the above too.
            fixture.answer_nodes();
            // The Console asks for it when it does not understand an answer.
            fixture
                .api
                .reply("getOpenApi", FakeResponse::problem(503, "unavailable"));
            answer_detail(
                &fixture,
                "getVm",
                fixture::builder(),
                read.filter(|_| matches!(snapshot.route, Route::Vm(..))),
            );
            answer_detail(
                &fixture,
                "getRoute",
                fixture::web(),
                read.filter(|_| matches!(snapshot.route, Route::RouteDetail(..))),
            );
            let mut request = fixture::waiting_request();
            if matches!(snapshot.route, Route::Ephemeral(..)) {
                match read {
                    Some(DetailRead::Ready | DetailRead::Many) => {
                        request = fixture::leased_request();
                        request["id"] = fixture::WAITING.into();
                        if read == Some(DetailRead::Many) {
                            request["lease"]["startupMillis"] = 1_234.into();
                            request["lease"]["noticeDeadline"] = 1_765_760_550.into();
                        }
                    }
                    Some(DetailRead::Trouble) => {
                        request["state"] = "refused".into();
                        request["refusal"] = "ephemeral_unsatisfiable".into();
                    }
                    _ => {}
                }
            }
            if matches!(snapshot.route, Route::Ephemeral(_, _, id) if id == borrowed()) {
                request = fixture::borrowed_simulator();
                fixture.answer_lease_key();
                fixture.answer_screen(fixture::PROJECT, false, snapshot.steps.len());
                screen = Some(answer_picture(&fixture));
            }
            answer_detail(
                &fixture,
                "getEphemeral",
                request,
                read.filter(|_| matches!(snapshot.route, Route::Ephemeral(..))),
            );
            fixture.api.reply(
                "explainEphemeral",
                FakeResponse::new(
                    200,
                    serde_json::json!({ "fits": false, "reason": "ephemeral_quota" }),
                ),
            );
        }
        FakeSession::Member => {
            fixture.answer_member([
                fixture::shown_apps(false),
                fixture::no_apps(&["Ada Example", "Lin Example"]),
            ]);
            if matches!(snapshot.route, Route::ProjectCanvas(..)) {
                fixture
                    .api
                    .reply("getProject", FakeResponse::new(200, fixture::project()));
                for _ in 0..2 {
                    fixture.answer_apps([fixture::shown_apps(false), fixture::other_apps()]);
                }
                for operation in ["listProjectMembers", "listRoutes", "getProjectCanvas"] {
                    fixture
                        .api
                        .reply(operation, FakeResponse::problem(403, "forbidden"));
                }
                fixture.api.reply(
                    "listShownApps",
                    FakeResponse::new(200, fixture::shown_apps(false)),
                );
            }
        }
        FakeSession::PrivateApp(state) => {
            fixture.answer_member([fixture::private_apps(), fixture::no_apps(&[])]);
            match state {
                FakeApp::Closed => {}
                FakeApp::Connecting => fixture.api.hang("connectService"),
                FakeApp::Open => {
                    let stream = fixture.api.accept_service_connection();
                    stream.open();
                    private_connection = Some(stream);
                }
                FakeApp::Failed => fixture.api.reply(
                    "connectService",
                    FakeResponse::problem(503, "client_no_healthy_copy"),
                ),
            }
        }
        FakeSession::ProjectAdmin => {
            let mut apps = fixture::shown_apps(true);
            apps["items"][2]["reportedAt"] = serde_json::json!(1_880);
            apps["items"][2]["reportedBy"] = serde_json::json!("Lin Example");
            fixture.answer_member([apps, fixture::other_apps()]);
        }
        FakeSession::Connecting => fixture.api.hang("getMe"),
        FakeSession::Expired => fixture
            .api
            .reply("getMe", FakeResponse::problem(401, "unauthenticated")),
        FakeSession::Unreachable => fixture.api.disconnect("getMe"),
        FakeSession::FirstUse | FakeSession::Saved => {}
    }
    if !snapshot.panel && matches!(snapshot.route, Route::Service(..)) {
        fixture.api.reply(
            "listProjectMembers",
            FakeResponse::new(200, fixture::project_members()),
        );
    }
    let connection = match snapshot.session {
        FakeSession::FirstUse => {
            let api = fixture.api.clone();
            Connection::from_settings(canaveral_console::api::Settings {
                profiles_root: Some(fixture.folder().join("profiles")),
                ..Default::default()
            })
            .with_clients(move |options| Ok(api.client_with(options)))
        }
        FakeSession::Saved => Connection::from_environment(),
        _ => fixture.connection(),
    };

    #[cfg(test)]
    if snapshot
        .steps
        .iter()
        .any(|step| matches!(step, Step::DamagedAppearance))
    {
        use std::os::unix::fs::DirBuilderExt as _;
        assert_ne!(snapshot.session, FakeSession::Saved);
        let file = connection.appearance_file().unwrap();
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(file.parent().unwrap())?;
        std::fs::write(file, "{")?;
    }

    let (mut cx, window, drawn) = open(connection, snapshot, Drawn::build)?;
    cx.update_window(window, |_, window, cx| {
        if let Some(drafts) = &restored_drafts {
            use canaveral_console::api::Session;
            let account = fixture::ADA.parse().unwrap();
            let project = fixture::PROJECT.parse().unwrap();
            Session::global(cx).update(cx, |session, _| {
                session.follow_places();
                session.keep_drafts(account, project, Some(drafts));
            });
        }
        drawn.update(cx, |drawn, cx| {
            if snapshot.panel {
                let place = (fixture::LAB, fixture::PROJECT, fixture::SERVICE);
                let id = |id: &str| id.parse().expect("the fixture has IDs");
                let place = (id(place.0), id(place.1), id(place.2));
                let navigate: Navigate = Rc::new(|_, _, _| {});
                let close: service_panel::Close = Rc::new(|_, _| {});
                let panel = service_panel::open(place, navigate, close, cx);
                window.focus(&panel.focus_handle(cx), cx);
                drawn.panel = Some(panel);
                cx.notify();
            } else {
                drawn
                    .shell
                    .update(cx, |shell, cx| shell.go_to(snapshot.route, window, cx));
            }
        });
        window.render_frame(cx);
    })?;
    settle(&mut cx);
    if let FakeSession::PrivateApp(state) = snapshot.session {
        if state != FakeApp::Closed {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click(format!("open-{}", fixture::BOARD), cx);
            })?;
            if state != FakeApp::Connecting {
                settle(&mut cx);
            }
        }
    }
    let opens_logs = snapshot
        .steps
        .iter()
        .any(|step| matches!(step, Step::Click(name) if name == "Logs"));
    if snapshot.logs && !opens_logs {
        if !snapshot.panel && matches!(snapshot.route, Route::ProjectCanvas(..)) {
            for action in [
                Step::Press("tab".into()),
                Step::Press("/".into()),
                Step::Type("web".into()),
                Step::Press("enter".into()),
                Step::Press("enter".into()),
            ] {
                step(&mut cx, window, &action)?;
            }
        }
        cx.update_window(window, |_, window, cx| {
            for _ in 0..100 {
                window.render_frame(cx);
                let ready = window
                    .elements()
                    .into_iter()
                    .filter(|it| it.label() == Some("Deployments"))
                    .any(|it| it.focused() == Some(true));
                if ready {
                    for _ in 0..3 {
                        window.press("right", cx);
                        window.render_frame(cx);
                    }
                    window.press("enter", cx);
                    window.render_frame(cx);
                    return;
                }
                window.press("tab", cx);
            }
            panic!("Tab did not reach Logs");
        })?;
        settle(&mut cx);
    }
    // A step acts on what is on screen, such as a button that a read brought.
    #[cfg(test)]
    let mut access = None;
    for step in &snapshot.steps {
        if matches!(step, Step::CanvasReference) {
            let Route::ProjectCanvas(organisation, project) = snapshot.route else {
                panic!("this step needs a project canvas");
            };
            let view = cx.update(|cx| {
                let canvas = drawn
                    .read(cx)
                    .shell
                    .read(cx)
                    .screens()
                    .project_canvas(organisation, project)
                    .unwrap()
                    .clone();
                let web = Thing::Service(shop.services[0]["id"].as_str().unwrap().parse().unwrap());
                canvas.update(cx, |canvas, cx| {
                    canvas.select(web, cx);
                    canvas.view().unwrap().clone()
                })
            });
            settle(&mut cx);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("canvas-changes").is_some());
                let web = view.read(cx).selection().next().unwrap();
                view.update(cx, |view, cx| {
                    view.update(cx, |canvas| {
                        *canvas = canvas_reference::graph(web, broken_reference);
                    });
                    view.zoom_to(1., cx);
                });
                window.render_frame(cx);
                let first = view.read(cx).block_bounds(web).unwrap().origin;
                let below_actions = window.find("canvas-actions").bounds().bottom() + px(8.);
                let pan = ScrollEvent {
                    position: point(px(216.), px(480.)),
                    delta: ScrollDelta::Pixels(point(px(64.), px(144.).max(below_actions)) - first),
                    modifiers: Modifiers::default(),
                    ..Default::default()
                };
                window.dispatch_event(pan.to_platform_input(), cx);
                window.render_frame(cx);
            })?;
            continue;
        }
        #[cfg(test)]
        if matches!(
            step,
            Step::RecheckAccess
                | Step::SelectDatabase
                | Step::SelectManagedService
                | Step::SelectVolumeBlock
        ) {
            let Route::ProjectCanvas(organisation, project) = snapshot.route else {
                panic!("this step needs a project canvas");
            };
            if matches!(step, Step::RecheckAccess) {
                access = Some(fixture.api.reply_later("listProjectMembers"));
            }
            cx.update(|cx| {
                let canvas = drawn
                    .read(cx)
                    .shell
                    .read(cx)
                    .screens()
                    .project_canvas(organisation, project)
                    .expect("canvas is open")
                    .clone();
                canvas.update(cx, |canvas, cx| match step {
                    Step::SelectVolumeBlock => {
                        let volume = shop.volumes[0]["id"].as_str().unwrap();
                        canvas.select(Thing::Volume(volume.parse().unwrap()), cx);
                    }
                    Step::SelectDatabase => {
                        canvas.select(Thing::Database(fixture::ORDERS.parse().unwrap()), cx);
                    }
                    Step::SelectManagedService => {
                        canvas.select(Thing::Service(fixture::SERVICE.parse().unwrap()), cx);
                    }
                    Step::RecheckAccess => canvas.reopened(cx),
                    _ => unreachable!(),
                });
            });
            cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
            if matches!(step, Step::SelectManagedService | Step::SelectDatabase)
                && f32::from(snapshot.size.0) * 100. < 640. * f32::from(snapshot.text_size)
            {
                act(&mut cx, window, &Step::Focus("Canvas".into()))?;
                act(&mut cx, window, &Step::Press("enter".into()))?;
            }
            if access.is_some() {
                cx.run_until_parked();
            } else {
                settle(&mut cx);
            }
            continue;
        }
        let created =
            matches!(step, Step::Create).then(|| fixture.api.reply_later("createService"));
        act(&mut cx, window, step)?;
        if let Some(answer) = created {
            cx.run_until_parked();
            shop.create(&fixture, answer);
            // The dialog leaves when it is drawn again, and then all is read.
            for _ in 0..2 {
                settle(&mut cx);
                cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
            }
        }
        settle(&mut cx);
    }
    // A picture arrives without a request that ends.
    if screen.is_some() {
        for _ in 0..200 {
            cx.run_until_parked();
            let shown = cx.update_window(window, |_, window, _| {
                let mut elements = window.elements().into_iter();
                elements.any(|one| one.label() == Some("Projects") && one.disabled() == Some(false))
            })?;
            if shown {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    // What moves by the clock of the context, such as a dialog that fades in
    // or a canvas that glides, comes to rest.
    cx.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    let picture = cx.capture_screenshot(window);
    #[cfg(test)]
    drop(access);
    drop(private_connection);
    picture
}

fn act(cx: &mut HeadlessAppContext, window: AnyWindowHandle, step: &Step) -> Result<()> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        take(step, window, cx);
        window.render_frame(cx);
    })?;
    Ok(())
}

fn step(cx: &mut HeadlessAppContext, window: AnyWindowHandle, step: &Step) -> Result<()> {
    act(cx, window, step)?;
    settle(cx);
    Ok(())
}

/// The simulator that Ada Example borrowed.
fn borrowed() -> Id {
    fixture::LEASED.parse().expect("the fixture has IDs")
}

/// A made-up app on the simulator, for when its screen is opened.
fn answer_picture(fixture: &Fixture) -> FakeStream {
    let stream = fixture.api.accept("streamCapabilities");
    stream.send(serde_json::json!({ "type": "open" }));
    let (width, height) = (473, 1024);
    let app = image::RgbImage::from_fn(width, height, |x, y| {
        let row = y.saturating_sub(180) % 120;
        image::Rgb(match (x, y) {
            (_, 0..130) => [58, 94, 214],
            (24..449, 180..780) if row < 100 => [255, 255, 255],
            (60..413, 850..930) => [58, 94, 214],
            _ => [232, 235, 242],
        })
    });
    fixture::send_picture(&stream, 1, &app);
    stream
}

/// So many projects in Example Lab, from an empty one to a large shop. The
/// seventh may not be looked into.
/// Virtual machines and how they do.
const VMS: [(&str, &str); 3] = [
    ("builder", "ready"),
    ("desktop", "starting"),
    ("tester", "stopped"),
];

fn answer_projects(fixture: &Fixture, count: usize) {
    use serde_json::{Value, json};
    const NAMES: [&str; 8] = [
        "Website",
        "Docs",
        "Shop",
        "Tools",
        "Status page",
        "Reports",
        "Archive",
        "Playground",
    ];
    const BLOCKS: [usize; 8] = [12, 3, 8, 0, 2, 7, 1, 5];
    fixture.answer_operator();
    fixture.api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, fixture::organisations())
    });
    fixture
        .api
        .reply_by("listNodes", |_| FakeResponse::new(200, fixture::nodes()));
    fixture.answer_metrics(Vec::new());
    let mut shops = std::collections::BTreeMap::new();
    let projects: Vec<_> =
        (0..count)
            .map(|index| {
                let id = format!("9b000000-0000-4000-8000-{:012}", index + 1);
                let mut project = fixture::project();
                project["id"] = json!(id);
                project["project"]["projectId"] = json!(id);
                project["name"] = format!("Example {}", NAMES[index % NAMES.len()]).into();
                if index != 6 {
                    let mut shop = shop::Shop::new(BLOCKS[index % BLOCKS.len()]);
                    if index % 4 == 1 {
                        shop.vm("builder", "ready", None);
                    }
                    for thing in shop
                        .services
                        .iter_mut()
                        .chain(&mut shop.volumes)
                        .chain(&mut shop.vms)
                        .chain(&mut shop.routes)
                    {
                        thing["project"]["projectId"] = json!(id);
                    }
                    if index % 2 == 0 {
                        shop.places = shop.services.iter().enumerate().map(|(row, service)| json!({
                    "kind": "service", "id": service["id"], "x": 400, "y": 160 * row,
                })).collect();
                    }
                    shops.insert(id, shop);
                }
                project
            })
            .collect();
    let page =
        |items: &[Value]| FakeResponse::new(200, json!({ "items": items, "nextCursor": null }));
    fixture.api.reply_by("listProjects", move |request| {
        page(if request.path.contains(fixture::LAB) {
            &projects
        } else {
            &[]
        })
    });
    fixture.api.reply_by("listShownApps", |request| {
        let shown = if request.path.contains(fixture::PROJECT) {
            fixture::shown_apps(true)
        } else {
            let mut empty = fixture::no_apps(&["Ada Example"]);
            empty["manages"] = true.into();
            empty
        };
        FakeResponse::new(200, shown)
    });
    let shops = Arc::new(shops);
    type Resources = fn(&shop::Shop) -> &[Value];
    let lists: [(_, Resources); 4] = [
        ("listRoutes", |shop| &shop.routes),
        ("listServices", |shop| &shop.services),
        ("listVms", |shop| &shop.vms),
        ("listVolumes", |shop| &shop.volumes),
    ];
    for (operation, items) in lists {
        let shops = shops.clone();
        fixture.api.reply_by(operation, move |request| {
            let shop = request.path.split('/').find_map(|part| shops.get(part));
            match shop {
                Some(shop) => page(items(shop)),
                None => FakeResponse::problem(403, "forbidden"),
            }
        });
    }
    for (operation, resources) in [
        ("listDatabases", fixture::databases()),
        ("listSecrets", fixture::secrets(1)),
    ] {
        fixture.api.reply_by(operation, move |request| {
            if request.path.contains(fixture::PROJECT) {
                FakeResponse::new(200, resources.clone())
            } else {
                page(&[])
            }
        });
    }
    let all = shops.clone();
    fixture.api.reply_by("getProjectCanvas", move |request| {
        let shop = request.path.split('/').find_map(|part| all.get(part));
        FakeResponse::new(200, json!({ "places": shop.map(|shop| &shop.places) }))
    });
    let all = shops.clone();
    fixture.api.reply_by("getService", move |request| {
        let mut parts = request.path.split('/');
        let shop = parts.find_map(|part| all.get(part));
        let service = parts.next_back();
        let service = shop.and_then(|shop| {
            shop.services
                .iter()
                .find(|item| item["id"].as_str() == service)
        });
        service.map_or_else(
            || FakeResponse::problem(404, "not_found"),
            |item| FakeResponse::new(200, item.clone()),
        )
    });
    fixture.api.reply_by("getVm", move |request| {
        let mut parts = request.path.split('/');
        let shop = parts.find_map(|part| shops.get(part));
        let vm = parts.next_back();
        let vm = shop.and_then(|shop| shop.vms.iter().find(|item| item["id"].as_str() == vm));
        vm.map_or_else(
            || FakeResponse::problem(404, "not_found"),
            |item| FakeResponse::new(200, item.clone()),
        )
    });
    fixture
        .api
        .reply_by("getHostname", |_| FakeResponse::problem(404, "not_found"));
}

/// The root of the window: the shell, or a panel alone.
struct Drawn {
    shell: Entity<Shell>,
    panel: Option<Entity<ServicePanel>>,
}

impl Drawn {
    fn build(window: &mut Window, cx: &mut App) -> Entity<Self> {
        let shell = Shell::build_on_connection(window, cx);
        cx.new(|_| Self { shell, panel: None })
    }
}

impl Render for Drawn {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let drawn = div().size_full();
        match &self.panel {
            Some(panel) => drawn.child(panel.clone()),
            None => drawn.child(self.shell.clone()),
        }
    }
}

/// Opens a window without a display, in the size and appearance asked for.
fn open<V: Render>(
    connection: Connection,
    snapshot: &Snapshot,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Result<(HeadlessAppContext, AnyWindowHandle, Entity<V>)> {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(kit::Assets),
        platform::current_headless_renderer,
    );
    // The SDK's runtime has threads of its own.
    cx.allow_parking();
    let opened = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        init(connection, cx)?;
        // A dialog is drawn as it is after its entrance.
        cx.set_reduce_motion(true);
        kit::text_size::set(snapshot.text_size, cx);
        let (width, height) = snapshot.size;
        let mut options = window_options();
        options.window_bounds = Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(width.into()), px(height.into())),
        }));
        let window = gpui_kit::open_window(options, cx, build);
        let opened = opened.clone();
        cx.spawn(async move |_| *opened.borrow_mut() = Some(window.await))
            .detach();
        Ok::<(), canaveral_console::canvas::RegistrationError>(())
    })?;
    cx.run_until_parked();
    let (window, view) = opened.take().expect("the window has opened")?;
    settle(&mut cx);

    cx.simulate_window_scale_factor_change(window, snapshot.scale);
    cx.update(|cx| {
        kit::system::set_contrast(snapshot.contrast, cx);
        kit::theme::apply(snapshot.appearance, cx);
        kit::text_size::set(snapshot.text_size, cx);
    });
    Ok((cx, window, view))
}

fn take(step: &Step, window: &mut Window, cx: &mut App) {
    match step {
        Step::DetailRead(_) => {}
        #[cfg(test)]
        #[cfg(test)]
        Step::DamagedAppearance => {}
        Step::Theme(theme) => {
            let theme = *theme;
            kit::theme::kept_in(None, cx);
            kit::theme::change(cx, move |themes| {
                themes.select(canaveral_console::model::themes::Choice::BuiltIn(theme));
                kit::theme::Said::Heard(String::new())
            });
        }
        #[cfg(test)]
        Step::SelectDatabase
        | Step::SelectManagedService
        | Step::SelectVolumeBlock
        | Step::RecheckAccess => unreachable!(),
        #[cfg(test)]
        Step::ClickTab(name) => {
            let tab = window
                .elements()
                .into_iter()
                .find(|element| {
                    element.role() == Some(gpui_kit::Role::Tab)
                        && element.label() == Some(name)
                        && element.visible()
                })
                .unwrap_or_else(|| panic!("no visible tab is named {name}"));
            click(MouseButton::Left, tab.bounds().center(), window, cx);
        }
        #[cfg(test)]
        Step::MenuItem(name) => {
            for _ in 0..30 {
                window.render_frame(cx);
                let focused = window.elements().into_iter().any(|element| {
                    element.label() == Some(name) && element.selected() == Some(true)
                });
                if focused {
                    window.press("enter", cx);
                    return;
                }
                window.press("down", cx);
            }
            panic!("The menu did not offer {name}");
        }
        Step::Press(key) => window.press(key, cx),
        Step::Type(text) => match text.strip_prefix('@') {
            None => window.input(text, cx),
            Some(file) => {
                let text = std::fs::read_to_string(file).expect("a file to type");
                window.input(text.trim_end(), cx);
            }
        },
        Step::RightClick(x, y) => {
            click(MouseButton::Right, point(px(*x), px(*y)), window, cx);
        }
        Step::Create => take(&Step::Click("Deploy".into()), window, cx),
        Step::CanvasReference => unreachable!("the reference uses the project canvas"),
        Step::CanvasDrafts(_) | Step::CanvasSavedPlaces | Step::LongPanelWords => {}
        Step::Focus(name) => {
            for _ in 0..100 {
                window.render_frame(cx);
                let focused = window.elements().into_iter().any(|element| {
                    element.label() == Some(name) && element.focused() == Some(true)
                });
                if focused {
                    return;
                }
                window.press("tab", cx);
            }
            panic!("Tab did not reach {name}");
        }
        Step::Click(name) => {
            let target = window
                .elements()
                .into_iter()
                .rfind(|element| element.label() == Some(name) && element.visible())
                .unwrap_or_else(|| panic!("no control is named {name}"));
            click(MouseButton::Left, target.bounds().center(), window, cx);
        }
    }
}

fn click(button: MouseButton, position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let modifiers = Modifiers::default();
    for event in [
        MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers,
        }
        .to_platform_input(),
        MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }
        .to_platform_input(),
        MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        }
        .to_platform_input(),
    ] {
        window.dispatch_event(event, cx);
        window.render_frame(cx);
    }
}

/// Waits for the SDK's answers, or a second for one that never comes.
fn settle(cx: &mut HeadlessAppContext) {
    for _ in 0..1_000 {
        cx.run_until_parked();
        if cx.update(|cx| bridge::pending(cx)) == 0 {
            cx.run_until_parked();
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
}
