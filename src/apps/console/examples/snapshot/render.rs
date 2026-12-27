//! Draws the application's real shell into an image, without a display. The
//! session comes from a fake API, so nothing reaches a network.

use std::{cell::RefCell, rc::Rc, sync::Arc, thread, time::Duration};

#[path = "../../tests/common/fixture.rs"]
#[allow(dead_code)]
mod fixture;

use canaveral_console::{
    bridge, init, kit,
    model::{palette::Appearance, route::Route},
    screens::Navigate,
    service_panel::{self, ServicePanel},
    shell::Shell,
    window_options,
};
use canaveral_sdk::testing::FakeResponse;
use fixture::Fixture;
use gpui_kit::{
    div, platform, px, size, test::TestWindowExt as _, AppContext as _, Bounds, Context, Entity,
    Focusable as _, HeadlessAppContext, IntoElement, ParentElement as _, Render, Result,
    Styled as _, Window, WindowBounds,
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
}

/// How the service of the fake API does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FakeService {
    /// One copy does well, one starts, one is broken and one has no node.
    Mixed,
    Healthy,
    Starting,
    Broken,
    /// No node can take its copies.
    Waiting,
}

impl FakeService {
    /// What `getService` answers, without and with what the copies wrote.
    fn answers(self) -> [serde_json::Value; 2] {
        match self {
            Self::Mixed => [fixture::api_service(), fixture::api_service_output()],
            Self::Healthy => [fixture::healthy_service(), fixture::healthy_service()],
            Self::Starting => [fixture::starting_service(), fixture::starting_service()],
            Self::Broken => [fixture::broken_service(), fixture::broken_service_output()],
            Self::Waiting => [fixture::stuck_service(), fixture::stuck_service()],
        }
    }
}

/// What to draw.
pub struct Snapshot {
    pub route: Route,
    pub appearance: Appearance,
    pub session: FakeSession,
    pub service: FakeService,
    /// Draw only the panel of the service, as it is beside a canvas.
    pub panel: bool,
    /// Width and height of the window's content, in points.
    pub size: (u16, u16),
    /// Pixels for each point. A Retina display has 2.
    pub scale: f32,
    /// Keys to press on the screen first, to show the focus for example.
    pub keys: Vec<String>,
}

/// Call this on the main thread, where GPUI expects the code for macOS to run.
/// A screen of one thing of the fake API, by name: `organisation` is Example
/// Lab, `project` is Example Website, `service` its API, `vm` its builder, `request` its waiting
/// ephemeral request and `route` its HTTPS route.
pub fn detail(name: &str) -> Option<Route> {
    let lab = fixture::LAB.parse().ok()?;
    let project = fixture::PROJECT.parse().ok()?;
    match name {
        "organisation" => Some(Route::Organisation(lab)),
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
        FakeSession::SignedIn => {
            fixture.answer_operator();
            fixture.answer_nodes();
            fixture.api.reply(
                "getOrganisation",
                FakeResponse::new(200, fixture::organisation()),
            );
            fixture.answer_owner_reads();
            fixture.answer_projects();
            fixture.answer_project();
            // The workloads of Example Website, for whichever screen is drawn.
            fixture.answer_services();
            for answer in snapshot.service.answers() {
                fixture
                    .api
                    .reply("getService", FakeResponse::new(200, answer));
            }
            fixture
                .api
                .reply("listVolumes", FakeResponse::new(200, fixture::volumes()));
            fixture.answer_vms();
            fixture.answer_queue(true);
            fixture.answer_routes();
            fixture.answer_databases();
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
    }

    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(gpui_kit::assets::Assets),
        platform::current_headless_renderer,
    );
    // The SDK's runtime has threads of its own.
    cx.allow_parking();
    let opened = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        init(fixture.connection(), cx);
        let (width, height) = snapshot.size;
        let mut options = window_options();
        options.window_bounds = Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(width.into()), px(height.into())),
        }));
        let window = gpui_kit::open_window(options, cx, Drawn::build);
        let opened = opened.clone();
        cx.spawn(async move |_| *opened.borrow_mut() = Some(window.await))
            .detach();
    });
    cx.run_until_parked();
    let (window, drawn) = opened.take().expect("the window has opened")?;
    settle(&mut cx);

    cx.simulate_window_scale_factor_change(window, snapshot.scale);
    cx.update(|cx| kit::theme::apply(snapshot.appearance, cx));
    cx.update_window(window, |_, window, cx| {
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
    // A key acts on what is on screen, such as a button that a read brought.
    for key in &snapshot.keys {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.press(key, cx);
        })?;
        settle(&mut cx);
    }
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    if !snapshot.keys.is_empty() {
        // A dialog that a key opened fades in by the clock of the context.
        cx.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    }
    cx.capture_screenshot(window)
}

/// The root of the window: the shell, or a panel alone.
struct Drawn {
    shell: Entity<Shell>,
    panel: Option<Entity<ServicePanel>>,
}

impl Drawn {
    fn build(window: &mut Window, cx: &mut gpui_kit::App) -> Entity<Self> {
        let shell = Shell::build(window, cx);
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
