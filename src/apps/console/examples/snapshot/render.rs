//! Draws the application's real shell into an image, without a display. The
//! session comes from a fake API, so nothing reaches a network.

use std::{cell::RefCell, rc::Rc, sync::Arc, thread, time::Duration};

#[path = "../../tests/common/fixture.rs"]
#[allow(dead_code)]
mod fixture;
#[path = "../../tests/common/shop.rs"]
#[allow(dead_code)]
mod shop;

#[path = "pieces.rs"]
mod pieces;

use canaveral_console::{
    api::Connection,
    bridge, init, kit,
    model::{palette::Appearance, route::Route},
    shell::Shell,
    window_options,
};
use canaveral_sdk::testing::FakeResponse;
use fixture::Fixture;
use gpui_kit::{
    platform, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
    AnyWindowHandle, App, Bounds, Entity, HeadlessAppContext, InputEvent as _, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Result, Window,
    WindowBounds,
};
use image::RgbaImage;

/// The session to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FakeSession {
    /// Nobody has signed in to the profile in use. Two profiles are saved.
    SignedOut,
    /// Ada Example, a member of two organisations.
    SignedIn,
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

/// One thing that a person does on the screen before it is drawn.
#[derive(Clone, Debug)]
pub enum Step {
    Press(String),
    /// Clicks the last control with this name.
    Click(String),
    /// Types into what has the focus. `@file` types what the file holds, so
    /// that a password is on no command line.
    Type(String),
}

/// What to draw.
pub struct Snapshot {
    pub route: Route,
    pub appearance: Appearance,
    pub session: FakeSession,
    /// Width and height of the window's content, in points.
    pub size: (u16, u16),
    /// Pixels for each point. A Retina display has 2.
    pub scale: f32,
    /// Shows a cluster of so many machines, for the Cluster screen.
    pub machines: Option<usize>,
    /// What to do on the screen first, to show the focus or a dialog for
    /// example.
    pub steps: Vec<Step>,
    /// How many blocks the project has on its canvas.
    pub blocks: usize,
}

/// Call this on the main thread, where GPUI expects the code for macOS to run.
/// A screen of one thing of the fake API, by name: `organisation` is Example
/// Lab, `project` is Example Website, `service` its API, `vm` its builder,
/// `request` its waiting ephemeral request and `route` its HTTPS route. With
/// the identifiers of an organisation, a project and a thing after the name,
/// such as `node:ID` or `vm:ID/ID/ID`, it is a screen of a real installation.
pub fn detail(name: &str) -> Option<Route> {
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
            ("canvas", &[organisation, id]) => Some(Route::ProjectCanvas(organisation, id)),
            ("service", &[organisation, project, id]) => {
                Some(Route::Service(organisation, project, id))
            }
            ("vm", &[organisation, project, id]) => Some(Route::Vm(organisation, project, id)),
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
        "service" => Some(Route::Service(lab, project, fixture::SERVICE.parse().ok()?)),
        "vm" => Some(Route::Vm(lab, project, fixture::BUILDER.parse().ok()?)),
        "request" => Some(Route::Ephemeral(
            lab,
            project,
            fixture::WAITING.parse().ok()?,
        )),
        "route" => Some(Route::RouteDetail(lab, project, fixture::WEB.parse().ok()?)),
        _ => None,
    }
}

/// Draws every shared piece of the kit on one sheet, instead of a screen.
pub fn render_pieces(snapshot: &Snapshot) -> Result<RgbaImage> {
    let fixture = Fixture::signed_out();
    let (mut cx, window, _) = open(fixture.connection(), snapshot, pieces::Pieces::build)?;
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    cx.capture_screenshot(window)
}

pub fn render(snapshot: &Snapshot) -> Result<RgbaImage> {
    let fixture = match snapshot.session {
        FakeSession::SignedOut => Fixture::signed_out(),
        _ => Fixture::signed_in(),
    };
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
            fixture.answer_cluster(snapshot.machines.unwrap_or(1));
        }
        FakeSession::SignedIn => {
            fixture.answer_operator();
            if matches!(snapshot.route, Route::ProjectCanvas(..)) {
                shop::Shop::new(snapshot.blocks).answer(&fixture);
            }
            fixture.api.reply(
                "getOrganisation",
                FakeResponse::new(200, fixture::organisation()),
            );
            fixture.answer_owner_reads();
            fixture.answer_projects();
            fixture.answer_project();
            // The workloads of Example Website, for whichever screen is drawn.
            fixture.answer_services();
            fixture
                .api
                .reply("getService", FakeResponse::new(200, fixture::api_service()));
            fixture.api.reply(
                "getService",
                FakeResponse::new(200, fixture::api_service_output()),
            );
            fixture.answer_vms();
            fixture.answer_queue(true);
            fixture.answer_routes();
            fixture.answer_databases();
            // Last, because the map reads some of the above too.
            fixture.answer_nodes();
            fixture
                .api
                .reply("getVm", FakeResponse::new(200, fixture::builder()));
            fixture
                .api
                .reply("getRoute", FakeResponse::new(200, fixture::web()));
            fixture
                .api
                .reply("getHostname", FakeResponse::new(200, fixture::hostname()));
            fixture.api.reply(
                "getEphemeral",
                FakeResponse::new(200, fixture::waiting_request()),
            );
            fixture.api.reply(
                "explainEphemeral",
                FakeResponse::new(
                    200,
                    serde_json::json!({ "fits": false, "reason": "ephemeral_quota" }),
                ),
            );
        }
        FakeSession::Connecting => fixture.api.hang("getMe"),
        FakeSession::Expired => fixture
            .api
            .reply("getMe", FakeResponse::problem(401, "unauthenticated")),
        FakeSession::Unreachable => fixture.api.disconnect("getMe"),
        FakeSession::Saved => {}
    }
    let connection = match snapshot.session {
        FakeSession::Saved => Connection::from_environment(),
        _ => fixture.connection(),
    };

    let (mut cx, window, shell) = open(connection, snapshot, Shell::build_on_connection)?;
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(snapshot.route, window, cx));
        window.render_frame(cx);
    })?;
    settle(&mut cx);
    // A step acts on what is on screen, such as a button that a read brought.
    for step in &snapshot.steps {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            take(step, window, cx);
            window.render_frame(cx);
        })?;
        settle(&mut cx);
    }
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    // What moves by the clock of the context, such as a dialog that fades in
    // or a canvas that glides, comes to rest.
    cx.advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    cx.capture_screenshot(window)
}

/// Opens a window without a display, in the size and appearance asked for.
fn open<V: Render>(
    connection: Connection,
    snapshot: &Snapshot,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Result<(HeadlessAppContext, AnyWindowHandle, Entity<V>)> {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(gpui_kit::assets::Assets),
        platform::current_headless_renderer,
    );
    // The SDK's runtime has threads of its own.
    cx.allow_parking();
    let opened = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        init(connection, cx);
        // A dialog is drawn as it is after its entrance.
        cx.set_reduce_motion(true);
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
    });
    cx.run_until_parked();
    let (window, view) = opened.take().expect("the window has opened")?;
    settle(&mut cx);

    cx.simulate_window_scale_factor_change(window, snapshot.scale);
    cx.update(|cx| kit::theme::apply(snapshot.appearance, cx));
    Ok((cx, window, view))
}

fn take(step: &Step, window: &mut Window, cx: &mut App) {
    match step {
        Step::Press(key) => window.press(key, cx),
        Step::Type(text) => match text.strip_prefix('@') {
            None => window.input(text, cx),
            Some(file) => {
                let text = std::fs::read_to_string(file).expect("a file to type");
                window.input(text.trim_end(), cx);
            }
        },
        Step::Click(name) => {
            let target = window
                .elements()
                .into_iter()
                .rfind(|element| element.label() == Some(name) && element.visible())
                .unwrap_or_else(|| panic!("no control is named {name}"));
            let position = target.bounds().center();
            let modifiers = Modifiers::default();
            let button = MouseButton::Left;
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
