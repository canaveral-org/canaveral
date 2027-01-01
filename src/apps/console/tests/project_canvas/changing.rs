//! Lines between services and volumes: drawn or taken away on the canvas,
//! reviewed, and applied. Everything goes through the keyboard.

use std::{fs, thread};

use canaveral_console::canvas::ConnectionState;
use canaveral_sdk::testing::FakeRequest;

use super::{
    common::{ADA, GRACE},
    *,
};

/// A service called api, a volume that nothing uses, and their canvas.
struct Drawing {
    fixture: Fixture,
    shop: Shop,
    window: AnyWindowHandle,
    shell: Entity<Shell>,
    screen: Entity<ProjectCanvas>,
    volume: String,
}

impl Drawing {
    async fn new(cx: &mut TestAppContext, prepare: impl FnOnce(&mut Shop, &str)) -> Self {
        let fixture = Fixture::signed_in();
        fixture.answer_me();
        Self::of(fixture, cx, prepare).await
    }

    /// The same for an operator, who sees two machines that can run anything.
    async fn of_operator(cx: &mut TestAppContext, prepare: impl FnOnce(&mut Shop, &str)) -> Self {
        let fixture = Fixture::signed_in();
        fixture.answer_operator();
        let mut nodes = common::nodes();
        for node in nodes["items"].as_array_mut().unwrap() {
            node["cluster"]["tenancy"] = json!({ "kind": "dedicated", "organisationId": LAB });
            node["cluster"]["identity"]["enrolmentPublicKey"] = json!("made-up");
        }
        fixture
            .api
            .reply("listNodes", FakeResponse::new(200, nodes));
        Self::of(fixture, cx, prepare).await
    }

    async fn of(
        fixture: Fixture,
        cx: &mut TestAppContext,
        prepare: impl FnOnce(&mut Shop, &str),
    ) -> Self {
        let mut shop = Shop::default();
        shop.service("api", 1);
        let volume = shop.free_volume();
        prepare(&mut shop, &volume);
        let (window, shell, screen) = open_canvas(cx, &fixture, &shop, admin()).await;
        spoken(cx, window);
        Self {
            fixture,
            shop,
            window,
            shell,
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

    /// Opens another project, whose canvas takes the place of this one, and
    /// comes back to a new canvas.
    fn open_again(&mut self, cx: &mut TestAppContext) {
        let old = self.screen.entity_id();
        let other = Route::ProjectCanvas(parsed(LAB), parsed(&id(0x9b, 2)));
        for route in [other, canvas_route()] {
            answer_again(&self.fixture, &self.shop);
            visit(cx, self.window, &self.shell, route);
        }
        self.screen = cx.update(|cx| {
            let screens = self.shell.read(cx).screens();
            let screen = screens.project_canvas(parsed(LAB), parsed(PROJECT));
            screen.expect("the project is on screen").clone()
        });
        assert_ne!(self.screen.entity_id(), old);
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

    /// Draws a line from a service to the nearest volume that is free, in the
    /// folder that is offered.
    fn draw_from(&self, cx: &mut TestAppContext, service: usize) {
        let id = self.shop.services[service]["id"].as_str().unwrap();
        self.shop.answer_panel(&self.fixture);
        self.at(cx, Thing::Service(parsed(id)));
        // No line starts at the point for addresses, so C takes the one for volumes.
        press(cx, self.window, &["c", "right", "enter"]);
        let tree = self.says(cx);
        assert!(tree.contains("finds the volume in this folder"), "{tree}");
        press(cx, self.window, &["enter"]);
    }

    /// Presses a button that sends an edit, and does not wait for the answer.
    fn send(&self, cx: &mut TestAppContext, button: &'static str) -> FakeRequest {
        self.send_all(cx, button, 1).remove(0)
    }

    fn send_all(
        &self,
        cx: &mut TestAppContext,
        button: &'static str,
        count: usize,
    ) -> Vec<FakeRequest> {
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
            let sent = self.edits().split_off(before);
            (sent.len() == count).then_some(sent)
        });
        sent.expect("the edits are sent")
    }
}

const WAITS: &str = "1 change is not applied yet.";

#[gpui_kit::test]
async fn losing_access_blocks_apply_and_keeps_the_local_draft(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    assert!(drawing.says(cx).contains(WAITS));
    click(cx, drawing.window, "review");

    drawing.fixture.api.reply(
        "listProjectMembers",
        FakeResponse::problem(403, "forbidden"),
    );
    answer_again(&drawing.fixture, &drawing.shop);
    wait(cx);
    press(cx, drawing.window, &["enter"]);
    assert!(drawing.says(cx).contains("Only project admins"));
    assert!(!common::dialog_open(cx, drawing.window));
    assert!(drawing.edits().is_empty());

    answer_again(&drawing.fixture, &drawing.shop);
    click(cx, drawing.window, "check-access");
    assert!(drawing.says(cx).contains(WAITS));
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);
    assert!(drawing.edits().is_empty());
}

#[gpui_kit::test]
async fn a_line_can_start_at_the_service_too(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    drawing.draw_from(cx, 0);
    assert!(drawing.says(cx).contains(WAITS));
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);
}

#[gpui_kit::test]
async fn a_volume_that_a_service_is_about_to_get_is_not_removed(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    drawing.at_volume(cx);
    let removes = |cx: &mut TestAppContext| {
        let tree = drawing.says(cx);
        let waits = tree.contains(volume_words::IN_USE);
        assert_ne!(tree.contains("Remove web-data"), waits, "{tree}");
        !waits
    };
    assert!(removes(cx));
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    assert!(drawing.says(cx).contains(WAITS));
    drawing.at_volume(cx);
    assert!(!removes(cx));
    click(cx, drawing.window, "review");
    click(cx, drawing.window, "take-back");
    drawing.at_volume(cx);
    assert!(removes(cx));
}

#[gpui_kit::test]
async fn a_draft_waits_until_the_project_opens_again(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |_, _| {}).await;
    let window = drawing.window;
    // Only the window of the app keeps anything.
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, _| session.follow_places());
    });
    drawing.draw(cx);
    press(cx, window, &["enter"]);
    assert!(drawing.says(cx).contains(WAITS));

    drawing.open_again(cx);
    let tree = drawing.says(cx);
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);
    click(cx, window, "review");
    assert!(drawing.says(cx).contains("in /data."));
    click(cx, window, "not-yet");

    // Someone made that line meanwhile.
    let volumes = json!([{ "id": drawing.volume, "destination": "/data" }]);
    drawing.shop.attach(0, volumes);
    drawing.open_again(cx);
    assert!(!drawing.says(cx).contains(WAITS));
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);

    drawing.at_volume(cx);
    press(cx, window, &["l", "delete"]);
    drawing.open_again(cx);
    assert!(drawing.says(cx).contains(WAITS));
    // Taken back, it does not come back.
    click(cx, window, "review");
    click(cx, window, "take-back");
    drawing.open_again(cx);
    assert!(!drawing.says(cx).contains(WAITS));
}

/// What is taken back while nothing can be reached is gone at the next start,
/// even when the connection does not come back before.
#[gpui_kit::test]
async fn a_draft_taken_back_without_a_connection_does_not_come_back(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, _| session.follow_places());
    });
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    let profile = drawing.fixture.folder().join("profiles/default");
    let file = profile.join(format!("console-drafts-{ADA}-{PROJECT}"));
    assert!(file.exists());

    drawing.fixture.api.disconnect("getMe");
    ask_who(cx);
    assert!(drawing.says(cx).contains(WAITS), "it waits all the same");
    assert!(file.exists());
    click(cx, drawing.window, "review");
    click(cx, drawing.window, "take-back");
    assert!(!drawing.says(cx).contains(WAITS));
    assert!(!file.exists());
}

/// A full disk or browser must not make the next save look done.
#[gpui_kit::test]
async fn a_draft_that_could_not_be_kept_is_kept_at_the_next_chance(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    let profile = drawing.fixture.folder().join("profiles/default");
    let name = format!("console-drafts-{ADA}-{PROJECT}");
    // The new text is written here first.
    let blocked = profile.join(format!("{name}.new"));
    fs::create_dir(&blocked).unwrap();
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, _| session.follow_places());
    });
    let keep = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let session = Session::global(cx).read(cx);
            session.keep_drafts(
                ADA.parse().unwrap(),
                PROJECT.parse().unwrap(),
                Some("a draft"),
            )
        })
    };
    assert!(!keep(cx));
    fs::remove_dir(&blocked).unwrap();
    assert!(keep(cx));
    assert_eq!(fs::read_to_string(profile.join(name)).unwrap(), "a draft");
}

/// Two people can use one profile, one after the other.
#[gpui_kit::test]
async fn what_someone_else_drew_waits_for_them_alone(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |_, _| {}).await;
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, _| session.follow_places());
    });
    let service = drawing.shop.services[0]["id"].as_str().unwrap();
    let draft = format!("attach {service} {} /data main\n", drawing.volume);
    let profile = drawing.fixture.folder().join("profiles/default");
    let file = |account| profile.join(format!("console-drafts-{account}-{PROJECT}"));
    fs::write(file(GRACE), &draft).unwrap();
    drawing.open_again(cx);
    assert!(!drawing.says(cx).contains(WAITS));

    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    assert_eq!(fs::read_to_string(file(ADA)).unwrap(), draft);
    click(cx, drawing.window, "review");
    click(cx, drawing.window, "take-back");
    assert!(!file(ADA).exists());
    assert_eq!(fs::read_to_string(file(GRACE)).unwrap(), draft);
}

async fn changes_to_two_services(cx: &mut TestAppContext) -> Drawing {
    let drawing = Drawing::new(cx, |shop, volume| {
        shop.service("web", 1);
        shop.runs_on(1, NODE_TWO);
        shop.attach(0, json!([{ "id": volume, "destination": "/data" }]));
        shop.free_volume();
        shop.free_volume();
    })
    .await;
    let window = drawing.window;
    // One service gets two changes, in one edit.
    drawing.at_volume(cx);
    press(cx, window, &["l", "delete"]);
    drawing.draw_from(cx, 0);
    drawing.draw_from(cx, 1);
    drawing.at_volume(cx);
    let tree = drawing.says(cx);
    assert!(tree.contains("3 changes are not applied yet."), "{tree}");
    drawing
}

#[gpui_kit::test]
async fn review_groups_align_each_sentence_with_its_own_take_back_action(cx: &mut TestAppContext) {
    use gpui_kit::{VisualTestContext, px, size};

    let drawing = changes_to_two_services(cx).await;
    let window = drawing.window;
    click(cx, window, "review");
    let tree = drawing.says(cx);
    for text in [
        "api",
        "web",
        "It restarts, so it is away for a moment.",
        "Take back all",
    ] {
        assert!(tree.contains(text), "{text}: {tree}");
    }

    for (width, height, percent, stacked) in [(1058., 690., 100, false), (520., 480., 200, true)] {
        cx.update(|cx| canaveral_console::kit::text_size::set(percent, cx));
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            for (index, count) in [(0_usize, 2_usize), (1, 1)] {
                let mut group = window.within(("review-group", index));
                let heading = group.find("review-group-heading").bounds();
                let note = group.find(("review-group-note", 0_usize)).bounds();
                let mut previous = note.bottom();
                assert!(note.top() >= heading.bottom());
                for entry in 0..count {
                    let row = group.within(("review-row", entry));
                    let sentence = row.find("review-sentence").bounds();
                    let action = row.find(("take-back-draft", entry)).bounds();
                    assert!(sentence.top() >= previous);
                    assert_eq!(action.right(), heading.right());
                    if stacked {
                        assert!(action.top() >= sentence.bottom());
                    } else {
                        assert!(sentence.right() < action.left());
                        assert!((sentence.center().y - action.center().y).abs() <= px(0.5));
                    }
                    previous = sentence.bottom().max(action.bottom());
                }
            }
            let footer_area = window.find("review-footer").bounds();
            assert!(footer_area.bottom() <= px(height));
            let footer = window.within("review-footer");
            let deploy = footer.find("apply");
            assert_eq!(deploy.label(), Some("Deploy"));
            let deploy = deploy.bounds();
            let later = footer.find("not-yet").bounds();
            let all = footer.find("take-back").bounds();
            assert_eq!(all.right(), footer_area.right());
            assert!(deploy.right() <= later.left());
            assert!(later.right() <= all.left() || later.bottom() <= all.top());
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn a_refused_service_leaves_the_others_applied(cx: &mut TestAppContext) {
    let mut drawing = changes_to_two_services(cx).await;
    let window = drawing.window;
    click(cx, window, "review");
    let answers = [(); 2].map(|()| drawing.fixture.api.reply_later("editService"));
    let asked = drawing.send_all(cx, "apply", 2);
    let api = drawing.shop.services[0]["id"].as_str().unwrap().to_owned();
    for (asked, answer) in asked.iter().zip(answers) {
        drawing.shop.answer(&drawing.fixture);
        if !asked.path.contains(&api) {
            answer.send(FakeResponse::problem(403, "forbidden"));
            continue;
        }
        let volumes = asked
            .body
            .pointer("/spec/workload/config/containers/0/volumes");
        let volumes = volumes.unwrap().as_array().unwrap();
        let [new] = &**volumes else {
            panic!("one goes and one comes: {volumes:?}");
        };
        assert_ne!(new["id"], json!(drawing.volume));
        assert_eq!(new["destination"], "/data", "the other makes room");
        drawing.shop.attach(0, json!([new]));
        answer.send(FakeResponse::new(200, drawing.shop.services[0].clone()));
    }
    settle(cx);
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    let tree = drawing.says(cx);
    assert!(tree.contains("web did not change."), "{tree}");
    assert!(!tree.contains("api did not change"), "{tree}");
    assert!(tree.contains(WAITS), "{tree}");
    let lines = drawing.lines(cx);
    let count = |state| lines.iter().filter(|line| **line == state).count();
    assert_eq!(count(ConnectionState::Real), 1, "{lines:?}");
    assert_eq!(count(ConnectionState::Draft), 1, "{lines:?}");
}

#[gpui_kit::test]
async fn a_lost_answer_is_not_called_a_refusal(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    let window = drawing.window;
    drawing.draw(cx);
    press(cx, window, &["enter"]);
    click(cx, window, "review");
    // The SDK tries once more by itself.
    drawing.fixture.api.disconnect("editService");
    drawing.fixture.api.disconnect("editService");
    drawing.shop.answer(&drawing.fixture);
    click(cx, window, "apply");
    let tree = drawing.says(cx);
    assert!(tree.contains("api may have changed"), "{tree}");
    assert!(!tree.contains("did not change"), "{tree}");
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);
}

#[gpui_kit::test]
async fn a_change_with_a_lost_answer_shows_when_it_was_made(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |_, _| {}).await;
    let window = drawing.window;
    drawing.draw(cx);
    press(cx, window, &["enter"]);
    click(cx, window, "review");
    // The cluster made it. Only a new reading of the project can tell.
    let volumes = json!([{ "id": drawing.volume, "destination": "/data" }]);
    drawing.shop.attach(0, volumes);
    drawing.shop.answer(&drawing.fixture);
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);
    drawing.fixture.api.disconnect("editService");
    drawing.fixture.api.disconnect("editService");
    click(cx, window, "apply");
    let tree = drawing.says(cx);
    assert!(!tree.contains("may have changed"), "{tree}");
    assert!(!tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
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
async fn an_expired_answer_to_an_old_canvas_edit_cannot_end_a_new_session(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    let answer = drawing.fixture.api.reply_later("editService");
    drawing.send(cx, "canvas-deploy");

    let new = drawing
        .fixture
        .save_profile("workshop", "https://workshop.example");
    drawing.fixture.sign_in_profile("workshop", &new);
    let mut me = common::me();
    let account = parsed("ab000000-0000-4000-8000-000000000001");
    me["account"]["id"] = json!(account);
    me["account"]["displayName"] = json!("Second account");
    for membership in me["memberships"].as_array_mut().unwrap() {
        membership["accountId"] = json!(account);
    }
    let response = FakeResponse::new(200, me);
    let api = &drawing.fixture.api;
    api.reply_by("getMe", move |_| response.clone());
    drawing.fixture.answer_organisations();
    drawing.fixture.answer_projects();
    api.reply("getProject", FakeResponse::new(200, project()));
    api.reply("listProjectMembers", admin());
    drawing.shop.answer(&drawing.fixture);
    let account_of = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            Session::global(cx)
                .read(cx)
                .state()
                .me()
                .map(|me| me.account.id)
        })
    };
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("workshop", cx));
    });
    for _ in 0..5_000 {
        cx.run_until_parked();
        if account_of(cx) == Some(account) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(account_of(cx), Some(account));
    answer.send(FakeResponse::problem(401, "unauthenticated"));
    settle(cx);
    assert_eq!(account_of(cx), Some(account));
}

#[gpui_kit::test]
async fn the_changes_are_reviewed_in_the_middle_of_the_window(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |_, _| {}).await;
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    click(cx, drawing.window, "review");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.update_window(drawing.window, |_, window, cx| {
        window.render_frame(cx);
        let center = window.find("surface").bounds().center();
        let size = window.viewport_size();
        assert_eq!(center.x, size.width / 2.);
        assert!((center.y - size.height / 2.).abs() <= gpui_kit::px(1.));
    })
    .unwrap();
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
    // Someone else changed its settings, which are read then.
    drawing.shop.attach(0, json!([]));
    let service = &mut drawing.shop.services[0];
    service["spec"]["workload"]["config"]["internetAccess"] = json!(true);
    drawing
        .fixture
        .api
        .reply("getService", FakeResponse::new(200, service.clone()));
    drawing.shop.answer(&drawing.fixture);
    answer.send(FakeResponse::problem(412, "version_conflict"));
    settle(cx);
    let tree = drawing.says(cx);
    assert!(
        tree.contains("api did not change. The service changed just before"),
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
    click(cx, window, "review");
    click(cx, window, "take-back");
    assert!(!drawing.says(cx).contains(WAITS));

    drawing.at_volume(cx);
    press(cx, window, &["l", "delete"]);
    click(cx, window, "review");
    let tree = drawing.says(cx);
    assert!(tree.contains("What is in the volume stays."), "{tree}");
    let stray = "Then only an operator can give this one back.";
    assert!(tree.contains(stray), "{tree}");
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
async fn a_volume_on_another_machine_gets_no_line(cx: &mut TestAppContext) {
    let drawing = Drawing::new(cx, |shop, _| shop.keeps_on(0, NODE_ONE)).await;
    drawing.draw(cx);
    let tree = drawing.says(cx);
    // Someone who does not see the machines is not told that it cannot.
    let why = "api cannot have this volume. Only an operator can see whether";
    assert!(tree.contains(why), "{tree}");
    assert!(!tree.contains("finds the volume in this folder"), "{tree}");
    assert!(!tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), []);
}

#[gpui_kit::test]
async fn an_operator_reads_that_a_machine_cannot_run_the_service(cx: &mut TestAppContext) {
    let drawing = Drawing::of_operator(cx, |shop, _| {
        shop.keeps_on(0, NODE_ONE);
        shop.services[0]["spec"]["workload"]["config"]["architecture"] = json!("x86_64");
    })
    .await;
    drawing.draw(cx);
    let tree = drawing.says(cx);
    let why =
        "api cannot have this volume. The service cannot run on the machine that has this volume.";
    assert!(tree.contains(why), "{tree}");
    assert_eq!(drawing.lines(cx), []);
}

#[gpui_kit::test]
async fn a_line_is_not_refused_for_what_is_wrong_with_another(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |shop, _| {
        shop.free_volume();
    })
    .await;
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    // The machine of the first one has trouble with it.
    drawing.shop.volumes[0]["observed"] = Value::Null;
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    let other = drawing.shop.volumes[1]["id"].as_str().unwrap().to_owned();
    drawing.at(cx, Thing::Volume(parsed(&other)));
    press(cx, drawing.window, &["c", "left", "enter"]);
    press(cx, drawing.window, &["enter"]);
    let tree = drawing.says(cx);
    assert!(tree.contains("2 changes are not applied yet."), "{tree}");
    assert!(!tree.contains("cannot have this volume"), "{tree}");
}

#[gpui_kit::test]
async fn a_draft_is_not_sent_once_its_service_keeps_data_elsewhere(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |shop, _| {
        shop.free_volume();
        shop.keeps_on(1, NODE_ONE);
    })
    .await;
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    let other = drawing.shop.volumes[1]["id"].clone();
    drawing
        .shop
        .attach(0, json!([{ "id": other, "destination": "/other" }]));
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    assert!(drawing.says(cx).contains(WAITS));
    click(cx, drawing.window, "review");
    click(cx, drawing.window, "apply");
    let tree = drawing.says(cx);
    let why = "api did not change. The service cannot run on the machine that has this volume.";
    assert!(tree.contains(why), "{tree}");
    assert!(tree.contains(WAITS), "{tree}");
    assert!(drawing.edits().is_empty());
}

#[gpui_kit::test]
async fn two_drafts_do_not_put_a_service_on_two_machines(cx: &mut TestAppContext) {
    let drawing = Drawing::of_operator(cx, |shop, _| {
        shop.free_volume();
        shop.keeps_on(1, NODE_ONE);
    })
    .await;
    let other = drawing.shop.volumes[1]["id"].as_str().unwrap();
    drawing.at(cx, Thing::Volume(parsed(other)));
    press(cx, drawing.window, &["c", "left", "enter"]);
    press(cx, drawing.window, &["enter"]);
    assert!(drawing.says(cx).contains(WAITS));
    click(cx, drawing.window, "review");
    let tree = drawing.says(cx);
    let moves = "The service then runs on the machine that has the volume.";
    assert!(tree.contains(moves), "{tree}");
    click(cx, drawing.window, "not-yet");

    drawing.draw(cx);
    let tree = drawing.says(cx);
    let why = "All volumes of a service have to be on one machine";
    assert!(tree.contains(why), "{tree}");
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Draft]);
}

#[gpui_kit::test]
async fn a_draft_can_be_taken_back_when_someone_else_takes_its_folder(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |shop, _| {
        shop.free_volume();
    })
    .await;
    drawing.draw(cx);
    press(cx, drawing.window, &["enter"]);
    assert!(drawing.says(cx).contains(WAITS));
    let other = drawing.shop.volumes[1]["id"].clone();
    let volumes = json!([{ "id": other, "destination": "/data" }]);
    drawing.shop.attach(0, volumes);
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    let tree = drawing.says(cx);
    let why = "Another volume is in this folder already.";
    assert!(tree.contains(why), "{tree}");
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
    click(cx, drawing.window, "review");
    let tree = drawing.says(cx);
    assert!(tree.contains(why), "{tree}");
    assert!(tree.contains("in /data."), "{tree}");
    click(cx, drawing.window, ("take-back-draft", 0_usize));
    assert!(!drawing.says(cx).contains(WAITS));
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
}

#[gpui_kit::test]
async fn a_draft_stays_with_its_container_when_others_come_before_it(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |_, _| {}).await;
    let window = drawing.window;
    drawing.draw(cx);
    press(cx, window, &["enter"]);
    drawing.shop.attach(0, json!([]));
    let config = &mut drawing.shop.services[0]["spec"]["workload"]["config"];
    let containers = config["containers"].as_array_mut().unwrap();
    let mut first = containers[0].clone();
    first["name"] = json!("before");
    containers.insert(0, first);
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    assert!(drawing.says(cx).contains(WAITS));

    click(cx, window, "review");
    let answer = drawing.fixture.api.reply_later("editService");
    let asked = drawing.send(cx, "apply");
    let volumes = |container: usize| {
        let config = &asked.body["spec"]["workload"]["config"];
        config["containers"][container]["volumes"].clone()
    };
    assert_eq!(volumes(0), json!([]));
    let wanted = json!([{ "id": drawing.volume, "destination": "/data" }]);
    assert_eq!(volumes(1), wanted);
    answer.send(FakeResponse::problem(403, "forbidden"));
    settle(cx);

    // Without its container there is nowhere to put it.
    let config = &mut drawing.shop.services[0]["spec"]["workload"]["config"];
    config["containers"].as_array_mut().unwrap().truncate(1);
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    let tree = drawing.says(cx);
    assert!(
        tree.contains("The container for it is not there any more."),
        "{tree}"
    );
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.edits().len(), 1);
}

#[gpui_kit::test]
async fn a_draft_waits_when_someone_else_takes_the_volume(cx: &mut TestAppContext) {
    let mut drawing = Drawing::new(cx, |shop, _| {
        shop.service("web", 1);
        shop.runs_on(1, NODE_TWO);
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
    let taker = usize::from(drawn == "api");
    let volumes = json!([{ "id": drawing.volume, "destination": "/files" }]);
    drawing.shop.attach(taker, volumes);
    drawing.shop.answer(&drawing.fixture);
    reload(cx, &drawing.screen);
    let tree = drawing.says(cx);
    assert!(tree.contains("already uses this volume"), "{tree}");
    assert!(tree.contains(WAITS), "{tree}");
    assert_eq!(drawing.lines(cx), [ConnectionState::Real]);
    assert!(drawing.edits().is_empty());
}
