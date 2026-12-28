//! Lines between services and volumes: drawn or taken away on the canvas,
//! reviewed, and applied. Everything goes through the keyboard.

use std::thread;

use canaveral_console::canvas::ConnectionState;
use canaveral_sdk::testing::FakeRequest;

use super::*;

/// A service called api, a volume that nothing uses, and their canvas.
struct Drawing {
    fixture: Fixture,
    shop: Shop,
    window: AnyWindowHandle,
    screen: Entity<ProjectCanvas>,
    volume: String,
}

impl Drawing {
    async fn new(cx: &mut TestAppContext, prepare: impl FnOnce(&mut Shop, &str)) -> Self {
        let fixture = Fixture::signed_in();
        let mut shop = Shop::default();
        shop.service("api", 1);
        let volume = shop.free_volume();
        prepare(&mut shop, &volume);
        let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
        spoken(cx, window);
        Self {
            fixture,
            shop,
            window,
            screen,
            volume,
        }
    }

    fn volume(&self) -> Thing {
        Thing::Volume(parsed(&self.volume))
    }

    fn at_volume(&self, cx: &mut TestAppContext) {
        self.at(cx, self.volume());
    }

    /// Selects a block, with the keyboard on the canvas.
    fn at(&self, cx: &mut TestAppContext, thing: Thing) {
        cx.update_window(self.window, |_, window, cx| {
            let view = self.screen.read(cx).view().unwrap().clone();
            window.focus(&view.focus_handle(cx), cx);
        })
        .unwrap();
        choose(cx, self.window, &self.screen, thing);
    }

    /// Draws a line from the volume to the service, which is left of it.
    fn draw(&self, cx: &mut TestAppContext) {
        self.at_volume(cx);
        press(cx, self.window, &["c", "left", "enter"]);
    }

    fn says(&self, cx: &mut TestAppContext) -> String {
        spoken(cx, self.window)
    }

    /// How each line of the canvas is.
    fn lines(&self, cx: &mut TestAppContext) -> Vec<ConnectionState> {
        cx.update(|cx| {
            let view = self.screen.read(cx).view().unwrap().read(cx);
            let lines = view.canvas().visible_connections();
            lines.map(|(_, line)| line.state.clone()).collect()
        })
    }

    fn edits(&self) -> Vec<FakeRequest> {
        let mut requests = self.fixture.api.requests();
        requests.retain(|request| request.operation == "editService");
        requests
    }

    /// Presses a button that sends an edit, and does not wait for the answer.
    fn send(&self, cx: &mut TestAppContext, button: &'static str) -> FakeRequest {
        let before = self.edits().len();
        cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(button, cx);
        })
        .unwrap();
        cx.run_until_parked();
        // The request goes out on a thread of the SDK.
        let sent = (0..5_000).find_map(|_| {
            thread::sleep(Duration::from_millis(1));
            self.edits().into_iter().nth(before)
        });
        sent.expect("an edit is sent")
    }
}

const WAITS: &str = "1 change is not applied yet.";

#[gpui_kit::test]
async fn a_line_can_start_at_the_service_too(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    let service = drawing.shop.services[0]["id"].as_str().unwrap();
    drawing.shop.answer_panel(&drawing.fixture, 0);
    drawing.at(cx, Thing::Service(parsed(service)));
    // The first point is for addresses, and the next one for volumes.
    press(cx, drawing.window, &["c", "c", "right", "enter"]);
    let tree = drawing.says(cx);
    assert!(
        tree.contains("api finds the volume in this folder"),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn a_drawn_line_becomes_real_once_it_is_applied(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |_, _| {}).await;
    let window = drawing.window;
    drawing.draw(cx);
    let tree = drawing.says(cx);
    assert!(
        tree.contains("api finds the volume in this folder"),
        "{tree}"
    );
    // The folder that is offered is free.
    press(cx, window, &["enter"]);
    let tree = drawing.says(cx);
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);

    click(cx, window, "review");
    let tree = drawing.says(cx);
    for said in ["Gets the volume", "in /data.", "It restarts"] {
        assert!(tree.contains(said), "{tree} lacks {said}");
    }
    assert!(
        drawing.edits().is_empty(),
        "nothing changes before it is applied"
    );

    let answer = drawing.fixture.api.reply_later("editService");
    let asked = drawing.send(cx, "apply");
    assert_eq!(asked.expected_version, Some(1));
    let volumes = json!([{ "id": drawing.volume, "destination": "/data" }]);
    let mut wanted = drawing.shop.services[0]["spec"].clone();
    wanted["workload"]["config"]["containers"][0]["volumes"] = volumes.clone();
    assert_eq!(asked.body["spec"], wanted, "the rest of the service stays");
    assert_eq!(drawing.lines(cx), [ConnectionState::Busy]);
    assert!(drawing.says(cx).contains("The changes are being applied."));

    drawing.shop.attach(0, volumes);
    drawing.shop.answer(&drawing.fixture);
    answer.send(FakeResponse::new(200, drawing.shop.services[0].clone()));
    settle(cx);
    let tree = drawing.says(cx);
    assert!(!tree.contains("applied"), "{tree}");
    assert!(tree.contains("Every change is made."), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
    assert_eq!(drawing.edits().len(), 1);
}

#[gpui_kit::test]
async fn an_applied_edit_does_not_touch_the_next_draft(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |_, _| {}).await;
    let window = drawing.window;
    drawing.draw(cx);
    press(cx, window, &["enter"]);
    click(cx, window, "review");
    let answer = drawing.fixture.api.reply_later("editService");
    drawing.send(cx, "apply");
    let volumes = json!([{ "id": drawing.volume, "destination": "/data" }]);
    drawing.shop.attach(0, volumes);
    // The project is read before the answer to the edit is there.
    drawing.shop.answer(&drawing.fixture);
    cx.update(|cx| {
        let things = drawing.screen.read(cx).things().clone();
        things.update(cx, |things, cx| things.reload(cx));
    });
    for _ in 0..5_000 {
        thread::sleep(Duration::from_millis(1));
        cx.run_until_parked();
        if drawing.lines(cx) == [ConnectionState::Real] {
            break;
        }
    }
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
    drawing.shop.answer(&drawing.fixture);
    answer.send(FakeResponse::new(200, drawing.shop.services[0].clone()));
    settle(cx);

    drawing.at_volume(cx);
    press(cx, window, &["l", "delete"]);
    assert!(drawing.says(cx).contains(WAITS));
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    assert!(drawing.says(cx).contains(WAITS), "the next draft is gone");
}

#[gpui_kit::test]
async fn a_line_without_a_folder_goes_away(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    drawing.draw(cx);
    press(cx, drawing.window, &["escape"]);
    let tree = drawing.says(cx);
    assert!(
        !tree.contains("finds the volume"),
        "it is still asked: {tree}"
    );
    assert!(!tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), []);
}

#[gpui_kit::test]
async fn a_refused_edit_leaves_the_line_as_a_draft(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |_, _| {}).await;
    let window = drawing.window;
    drawing.draw(cx);
    press(cx, window, &["enter"]);
    click(cx, window, "review");
    let answer = drawing.fixture.api.reply_later("editService");
    drawing.send(cx, "apply");
    // Someone else gave it a new version, which is read then.
    drawing.shop.attach(0, json!([]));
    drawing.shop.answer(&drawing.fixture);
    answer.send(FakeResponse::problem(412, "version_conflict"));
    settle(cx);
    let tree = drawing.says(cx);
    assert!(
        tree.contains("api did not change. Someone changed this"),
        "{tree}"
    );
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);

    // It goes out again on that version.
    click(cx, window, "review");
    let answer = drawing.fixture.api.reply_later("editService");
    let again = drawing.send(cx, "apply");
    assert_eq!(again.expected_version, Some(2));
    let volumes = json!([{ "id": drawing.volume, "destination": "/data" }]);
    drawing.shop.attach(0, volumes);
    drawing.shop.answer(&drawing.fixture);
    answer.send(FakeResponse::new(200, drawing.shop.services[0].clone()));
    settle(cx);
    assert!(!drawing.says(cx).contains("did not change"));
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
}

#[gpui_kit::test]
async fn a_line_is_taken_away_once_that_is_applied(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |shop, volume| {
        shop.attach(0, json!([{ "id": volume, "destination": "/data" }]));
    })
    .await;
    let window = drawing.window;
    drawing.at_volume(cx);
    press(cx, window, &["l", "delete"]);
    assert!(drawing.says(cx).contains(WAITS));
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
    // Taken back, the line stays as it is.
    click(cx, window, "take-back");
    assert!(!drawing.says(cx).contains(WAITS));

    drawing.at_volume(cx);
    press(cx, window, &["l", "delete"]);
    click(cx, window, "review");
    let tree = drawing.says(cx);
    assert!(tree.contains("What is in the volume stays."), "{tree}");
    let answer = drawing.fixture.api.reply_later("editService");
    let asked = drawing.send(cx, "apply");
    assert_eq!(asked.expected_version, Some(2));
    let volumes = asked
        .body
        .pointer("/spec/workload/config/containers/0/volumes");
    assert_eq!(volumes, Some(&json!([])));
    drawing.shop.attach(0, json!([]));
    drawing.shop.answer(&drawing.fixture);
    answer.send(FakeResponse::new(200, drawing.shop.services[0].clone()));
    settle(cx);
    assert_eq!(drawing.lines(cx), []);
    assert!(!drawing.says(cx).contains("applied"));
}

#[gpui_kit::test]
async fn a_draft_goes_when_someone_else_takes_the_volume(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |shop, _| {
        shop.service("web", 1);
    })
    .await;
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    assert!(drawing.says(cx).contains(WAITS));
    let drawn = cx.update(|cx| {
        let view = drawing.screen.read(cx).view().unwrap().read(cx);
        let canvas = view.canvas();
        let (_, line) = canvas.visible_connections().next().expect("a draft");
        let service = canvas.view(line.end.block, Zoom::Normal);
        let Some(BlockView::Known(service)) = service else {
            panic!("the service is on the canvas");
        };
        service.label
    });
    let (taker, loser) = match drawn.as_str() {
        "api" => (1, "api"),
        _ => (0, "web"),
    };
    let volumes = json!([{ "id": drawing.volume, "destination": "/files" }]);
    drawing.shop.attach(taker, volumes);
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    let tree = drawing.says(cx);
    assert!(
        tree.contains(&format!("A change of {loser} was taken back.")),
        "{tree}"
    );
    assert!(tree.contains("already uses this volume"), "{tree}");
    assert!(!tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
    assert!(drawing.edits().is_empty());
}
