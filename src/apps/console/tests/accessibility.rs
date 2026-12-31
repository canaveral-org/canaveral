//! Every screen and every dialog, used with only a keyboard and read as a
//! screen reader reads it. A screen joins by being a [`Route`]: the walk
//! opens each dialog and menu that a button of the screen opens.

mod common;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use canaveral_console::{
    api::Session,
    canvas::{
        Action, BlockColor, BlockId, BlockKind, BlockPosition, BlockVisual, Canvas, CanvasEvent,
        CanvasView, Direction, Endpoint, GroupId, Port, PortType, Provider, Refusal, Registry, Rgb,
        Side, Zoom,
    },
    kit,
    model::{route::Route, text},
    shell::Shell,
    window_options,
};
use canaveral_sdk::testing::FakeResponse;
use common::{
    BOARD, BUILDER, Fixture, LAB, NODE_ONE, PROJECT, SERVICE, WAITING, WEB, click, nginx, open,
    press, settle,
    shop::Shop,
    visit,
    walk::{self, Node, Tree},
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ElementId, Entity, Focusable as _, InputEvent as _,
    Pixels, Point, Role, ScrollDelta, ScrollEvent, TestAppContext, TouchPhase, VisualTestContext,
    point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};

/// The screen to walk after `route`. A new screen does not compile until it
/// has its place here, and its data in `Fixture::answer_every_read`.
fn next(route: Route) -> Option<Route> {
    let id = |id: &str| id.parse().unwrap();
    let (lab, project) = (id(LAB), id(PROJECT));
    Some(match route {
        Route::Home => Route::Connection,
        Route::Connection => Route::Account,
        Route::Account => Route::Invitations,
        Route::Invitations => Route::Appearance,
        Route::Appearance => Route::Installation,
        Route::Installation => Route::Organisations,
        Route::Organisations => Route::Organisation(lab),
        Route::Organisation(_) => Route::Nodes,
        Route::Nodes => Route::Node(id(NODE_ONE)),
        Route::Node(_) => Route::ClusterSummary,
        Route::ClusterSummary => Route::Placement,
        Route::Placement => Route::Settings,
        Route::Settings => Route::Projects,
        Route::Projects => Route::ProjectCanvas(lab, project),
        Route::ProjectCanvas(..) => Route::ProjectCharts(lab, project),
        Route::ProjectCharts(..) => Route::ProjectLogs(lab, project),
        Route::ProjectLogs(..) => Route::Project(lab, project),
        Route::Project(..) => Route::Services,
        Route::Services => Route::NewService(lab, project),
        Route::NewService(..) => Route::Service(lab, project, id(SERVICE)),
        Route::Service(..) => Route::VirtualMachines,
        Route::VirtualMachines => Route::Vm(lab, project, id(BUILDER)),
        Route::Vm(..) => Route::Limits,
        Route::Limits => Route::Queue,
        Route::Queue => Route::Ephemeral(lab, project, id(WAITING)),
        Route::Ephemeral(..) => Route::Routes,
        Route::Routes => Route::RouteDetail(lab, project, id(WEB)),
        Route::RouteDetail(..) => Route::Databases,
        Route::Databases => Route::Database(lab, project, id(common::ORDERS)),
        Route::Database(..) => Route::Dashboard,
        Route::Dashboard => return None,
    })
}

fn every_screen() -> impl Iterator<Item = Route> {
    std::iter::successors(Some(Route::Connection), |route| next(*route))
}

async fn signed_in(cx: &mut TestAppContext) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(150);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    smallest(cx, window);
    (fixture, window, shell)
}

/// Makes the window as small as it gets, where the least is in view.
fn smallest(cx: &mut TestAppContext, window: AnyWindowHandle) {
    let size = window_options().window_min_size.unwrap();
    VisualTestContext::from_window(window, cx).simulate_resize(size);
    settle(cx);
}

/// Goes to each screen in turn and walks it.
fn walk_screens(cx: &mut TestAppContext, window: AnyWindowHandle, shell: &Entity<Shell>) {
    let mut problems = Vec::new();
    for route in every_screen() {
        visit(cx, window, shell, route);
        let mut found = walk::problems(cx, window);
        found.extend(walk::too_low(cx, window));
        problems.extend(found.iter().map(|it| format!("{}: {it}", route.title())));
    }
    report(problems);
}

fn report(problems: Vec<String>) {
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn the_walk_visits_every_screen_of_the_navigation() {
    let walked: Vec<_> = every_screen().collect();
    for route in Route::all() {
        assert!(walked.contains(&route), "{route:?} is not walked");
    }
}

#[gpui_kit::test]
async fn every_screen_works_with_only_a_keyboard(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = signed_in(cx).await;
    walk_screens(cx, window, &shell);
}

/// Nothing may end up out of reach or out of sight when the text is twice as
/// large, not even in the smallest window.
fn largest_text(cx: &mut TestAppContext) {
    let largest = *kit::text_size::STEPS.last().unwrap();
    assert_eq!(largest, 200);
    cx.update(|cx| kit::text_size::set(largest, cx));
    settle(cx);
}

#[gpui_kit::test]
async fn every_screen_works_with_the_largest_text(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = signed_in(cx).await;
    largest_text(cx);
    walk_screens(cx, window, &shell);
}

#[gpui_kit::test]
async fn project_settings_and_invitation_menus_are_reachable_at_both_text_sizes(
    cx: &mut TestAppContext,
) {
    let (_fixture, window, shell) = signed_in(cx).await;
    let lab = LAB.parse().unwrap();
    let project = PROJECT.parse().unwrap();
    let mut problems = Vec::new();
    for percent in [100, 200] {
        cx.update(|cx| kit::text_size::set(percent, cx));
        settle(cx);
        for route in [Route::Organisation(lab), Route::Project(lab, project)] {
            visit(cx, window, &shell, route);
            let mut found = walk::problems(cx, window);
            found.extend(walk::too_low(cx, window));
            problems.extend(
                found
                    .into_iter()
                    .map(|problem| format!("{} at {percent}%: {problem}", route.title())),
            );
        }
    }
    report(problems);
}

#[gpui_kit::test]
async fn every_signed_out_screen_works_with_the_largest_text(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    smallest(cx, window);
    largest_text(cx);
    walk_screens(cx, window, &shell);
}

#[gpui_kit::test]
async fn every_signed_out_screen_works_with_only_a_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    smallest(cx, window);
    walk_screens(cx, window, &shell);
}

fn is_there(cx: &mut TestAppContext, window: AnyWindowHandle, button: &Node) -> bool {
    let buttons = walk::buttons(&Tree::read(cx, window));
    buttons
        .iter()
        .any(|it| it.element == button.element && it.name == button.name)
}

/// Brings back a button of the screen that another choice took away, such as
/// a list that is shown now in place of a canvas. A choice changes the names
/// of its buttons, so this presses those until the button is there. A page in
/// place of the screen's own has a button that goes back.
fn back_to(cx: &mut TestAppContext, window: AnyWindowHandle, at_first: &[Node], button: &Node) {
    let now = walk::buttons(&Tree::read(cx, window));
    if !now.iter().any(|it| it.element == button.element) {
        if let Some(back) = now.iter().find(|it| it.name == text::start::BACK) {
            walk::go_to(cx, window, back);
            press(cx, window, &["enter"]);
        }
    }
    for choice in at_first {
        let now = walk::buttons(&Tree::read(cx, window));
        if now.iter().any(|it| it.element == button.element) {
            return;
        }
        let changed = |it: &&Node| it.element == choice.element && it.name != choice.name;
        if let Some(choice) = now.iter().find(changed) {
            walk::go_to(cx, window, choice);
            press(cx, window, &["enter"]);
        }
    }
}

/// Buttons that end what the walk needs: the second removes the profile in
/// use. `tests/sign_in.rs` and `tests/profiles.rs` cover them.
const NOT_PRESSED: &[&str] = &[text::SIGN_OUT];
const NOT_PRESSED_ID: &str = "confirm-remove";

#[gpui_kit::test]
async fn every_dialog_and_menu_works_and_closes_with_only_a_keyboard(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = signed_in(cx).await;
    walk_dialogs(cx, window, &shell);
}

#[gpui_kit::test]
async fn every_dialog_and_menu_works_with_the_largest_text(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = signed_in(cx).await;
    largest_text(cx);
    walk_dialogs(cx, window, &shell);
}

/// Opens each dialog and menu of each screen and walks it.
fn walk_dialogs(cx: &mut TestAppContext, window: AnyWindowHandle, shell: &Entity<Shell>) {
    let mut problems = Vec::new();
    let (mut dialogs, mut menus, mut on_choices) = (0, 0, 0);
    for route in every_screen() {
        visit(cx, window, shell, route);
        let at_first = walk::buttons(&Tree::read(cx, window));
        let mut waiting = VecDeque::from(at_first.clone());
        let mut known: HashSet<_> = waiting.iter().map(|it| it.element.clone()).collect();
        // The button that showed each of the ones that were not there at first.
        let mut shown_by: HashMap<String, Node> = HashMap::new();
        while let Some(button) = waiting.pop_front() {
            // The action switches tabs. The log controls have their own keyboard test.
            if button.name == canaveral_console::service_panel::model::text::VIEW_LOGS
                || NOT_PRESSED.contains(&button.name.as_str())
                || button.element.contains(NOT_PRESSED_ID)
            {
                continue;
            }
            let place = format!("{}, {}", route.title(), button.name);
            if cx.update(|cx| shell.read(cx).route()) != route {
                visit(cx, window, shell, route);
            }
            let opener = shown_by.get(&button.element);
            if let Some(opener) = opener.filter(|_| !is_there(cx, window, &button)) {
                walk::go_to(cx, window, opener);
                press(cx, window, &["enter"]);
            } else if opener.is_none() {
                back_to(cx, window, &at_first, &button);
            }
            if !walk::go_to(cx, window, &button) {
                problems.push(format!("{place}: Tab does not reach it"));
                continue;
            }
            press(cx, window, &["enter"]);
            let tree = Tree::read(cx, window);
            if tree.focused().is_none() {
                problems.push(format!("{place}: the focus is lost after it"));
            }
            if tree.menu().is_some() {
                menus += 1;
                let found = walk::menu_problems(cx, window, &button, "enter");
                problems.extend(found.iter().map(|it| format!("{place}: {it}")));
                continue;
            }
            if tree.dialog().is_none() {
                // It can have shown more of the same screen.
                if cx.update(|cx| shell.read(cx).route()) == route {
                    let mut more = walk::buttons(&tree);
                    more.retain(|button| known.insert(button.element.clone()));
                    if !more.is_empty() {
                        let found = walk::problems(cx, window);
                        problems.extend(found.iter().map(|it| format!("{place}: {it}")));
                        // Now, because another button can take them away.
                        for shown in more.into_iter().rev() {
                            shown_by.insert(shown.element.clone(), button.clone());
                            waiting.push_front(shown);
                        }
                    }
                }
                continue;
            }
            dialogs += 1;
            // A choice does nothing with Enter, so the dialog gets it.
            if tree
                .focused()
                .is_some_and(|node| node.role == "RadioButton")
            {
                on_choices += 1;
                press(cx, window, &["enter"]);
                if !common::dialog_open(cx, window) {
                    problems.push(format!("{place}: Enter closes it without an answer"));
                    continue;
                }
            }
            let found = walk::problems(cx, window);
            problems.extend(found.iter().map(|it| format!("{place}: {it}")));
            press(cx, window, &["escape"]);
            if common::dialog_open(cx, window) {
                problems.push(format!("{place}: Escape does not close the dialog"));
                cx.update_window(window, |_, window, cx| {
                    canaveral_console::kit::close_dialog(window, cx);
                    window.render_frame(cx);
                })
                .unwrap();
                continue;
            }
            let tree = Tree::read(cx, window);
            let back = tree.focused().map(|node| node.name.clone());
            // To its button, or the one that showed it when that is gone.
            let stays = match shown_by.get(&button.element) {
                Some(opener) if !is_there(cx, window, &button) => opener,
                _ => &button,
            };
            if back.as_deref() != Some(&stays.name) {
                problems.push(format!("{place}: closing leaves the focus on {back:?}"));
            }
        }
        assert!(
            cx.update(|cx| Session::global(cx).read(cx).state().me().is_some()),
            "{route:?} ended the session"
        );
    }
    report(problems);
    assert!(dialogs > 20, "only {dialogs} dialogs were opened");
    assert!(on_choices > 0, "no dialog opened on a choice");
    assert!(menus > 5, "only {menus} menus were opened");
}

#[gpui_kit::test]
async fn the_form_of_a_new_service_works_with_only_a_keyboard(cx: &mut TestAppContext) {
    let (fixture, window, shell) = signed_in(cx).await;
    walk_new_service(cx, &fixture, window, &shell);
}

#[gpui_kit::test]
async fn the_form_of_a_new_service_works_with_the_largest_text(cx: &mut TestAppContext) {
    let (fixture, window, shell) = signed_in(cx).await;
    largest_text(cx);
    walk_new_service(cx, &fixture, window, &shell);
}

/// The form shows most of itself once an image is looked up.
fn walk_new_service(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
) {
    let found = FakeResponse::new(200, nginx());
    fixture.api.reply("lookupImage", found);
    let (lab, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
    visit(cx, window, shell, Route::NewService(lab, project));
    report(fill_in(cx, window));
}

/// Walks the form with each of its parts open, and answers what is wrong.
fn fill_in(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let tree = Tree::read(cx, window);
    let image = tree.nodes.iter().find(|node| node.role == "TextInput");
    let image = image.expect("a field for the image");
    assert!(walk::go_to(cx, window, image), "Tab does not reach it");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("nginx:1.29", cx);
    })
    .unwrap();
    press(cx, window, &["enter"]);
    let tree = Tree::read(cx, window);
    let names: Vec<_> = tree.nodes.iter().map(|node| &node.name).collect();
    let chosen = tree.nodes.iter().any(|node| node.role == "RadioButton");
    assert!(chosen, "nothing was found: {names:?}");
    let mut problems = walk::problems(cx, window);

    // Each part of the settings opens by itself, the last one stays open.
    for part in ["size", "ports", "command", "variables"] {
        let buttons = walk::buttons(&Tree::read(cx, window));
        let named = format!("\"{part}\"");
        let head = buttons.iter().find(|it| it.element.contains(&named));
        let head = head.unwrap_or_else(|| panic!("no {part}: {buttons:?}"));
        assert!(walk::go_to(cx, window, head), "Tab does not reach {part}");
        press(cx, window, &["enter"]);
        let found = walk::problems(cx, window);
        problems.extend(found.iter().map(|it| format!("with {part} open: {it}")));
    }
    for _ in 0..2 {
        let buttons = walk::buttons(&Tree::read(cx, window));
        let add = buttons
            .iter()
            .find(|it| it.element.contains("add-variable"));
        assert!(walk::go_to(cx, window, add.expect("a variable is added")));
        press(cx, window, &["enter"]);
    }
    let found = walk::problems(cx, window);
    problems.extend(found.iter().map(|it| format!("with variables: {it}")));
    problems.extend(walk::too_low(cx, window));
    problems
}

/// The same form in a panel, opened from the canvas.
#[gpui_kit::test]
async fn the_form_on_the_canvas_works_with_only_a_keyboard(cx: &mut TestAppContext) {
    walk_form_on_canvas(100, cx).await;
}

#[gpui_kit::test]
async fn the_form_on_the_canvas_works_with_larger_text(cx: &mut TestAppContext) {
    walk_form_on_canvas(125, cx).await;
}

#[gpui_kit::test]
async fn the_form_on_the_canvas_works_with_the_largest_text(cx: &mut TestAppContext) {
    walk_form_on_canvas(200, cx).await;
}

async fn walk_form_on_canvas(text: u16, cx: &mut TestAppContext) {
    let (fixture, window, _shell) = canvas_of_shop(text, cx).await;
    let found = FakeResponse::new(200, nginx());
    fixture.api.reply("lookupImage", found);
    let buttons = walk::buttons(&Tree::read(cx, window));
    let add = buttons.iter().find(|it| it.element.contains("add-service"));
    assert!(walk::go_to(cx, window, add.expect("a service is added")));
    press(cx, window, &["enter"]);
    report(fill_in(cx, window));

    press(cx, window, &["escape"]);
    let tree = Tree::read(cx, window);
    let canvas = tree.nodes.iter().find(|node| node.name == "Canvas");
    let canvas = canvas.expect("the canvas is back").clone();
    assert!(on_canvas(cx, window, &canvas), "the focus is elsewhere");
}

/// Tab leads to the canvas as a whole. The keys within it are its own, so this
/// uses what the walk of the screen leaves alone.
#[gpui_kit::test]
async fn the_canvas_of_a_project_works_with_only_a_keyboard(cx: &mut TestAppContext) {
    walk_canvas(100, cx).await;
}

/// The first size at which the bars leave little room for the rest.
#[gpui_kit::test]
async fn the_canvas_of_a_project_works_with_larger_text(cx: &mut TestAppContext) {
    walk_canvas(125, cx).await;
}

#[gpui_kit::test]
async fn the_canvas_of_a_project_works_with_the_largest_text(cx: &mut TestAppContext) {
    walk_canvas(200, cx).await;
}

#[gpui_kit::test]
async fn service_logs_work_with_a_keyboard_and_the_largest_text(cx: &mut TestAppContext) {
    let (fixture, window, _) = canvas_of_shop(200, cx).await;
    for page in common::sample_log_pages() {
        fixture
            .api
            .reply("getServiceLogs", FakeResponse::new(200, page));
    }
    let find = |cx: &mut TestAppContext, name: &str| {
        Tree::read(cx, window)
            .nodes
            .into_iter()
            .find(|node| node.name == name)
    };
    let canvas = find(cx, "Canvas").expect("the canvas is on screen");
    assert!(walk::go_to(cx, window, &canvas));
    select_web(cx, window);
    press(cx, window, &["enter"]);
    open_service_logs(cx, window);
    assert!(find(cx, "Log lines").is_some());
    report(walk::problems(cx, window));

    let lines = find(cx, "Log lines").expect("the lines have a name");
    assert_eq!(lines.role, "List");
    assert!(walk::go_to(cx, window, &lines), "Tab reaches the lines");
    assert!(walk::hidden_focus(cx, window).is_none());
    press(cx, window, &["home", "down", "pagedown", "end"]);
    let fully_visible = |cx: &mut TestAppContext, text: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let elements = window.elements();
            let viewport = elements
                .iter()
                .find(|it| it.label() == Some("Log lines"))
                .unwrap()
                .bounds();
            let row = elements.iter().find(|it| {
                it.role() == Some(Role::ListItem)
                    && it.label().is_some_and(|label| label.contains(text))
            });
            assert!(
                row.is_some_and(|row| row.bounds().top() >= viewport.top()
                    && row.bounds().bottom() <= viewport.bottom()),
                "{text} is not fully visible in {viewport:?}. Row {:?}",
                row.map(|row| row.bounds())
            );
        })
        .unwrap();
    };
    fully_visible(cx, "Connection released");
    press(cx, window, &["up"]);
    fully_visible(cx, "Request complete");
    press(cx, window, &["up"]);
    fully_visible(cx, "Health check passed");
    press(cx, window, &["end"]);
    fully_visible(cx, "Connection released");
    press(cx, window, &["escape"]);
    assert!(on_canvas(cx, window, &canvas));
    assert!(find(cx, "Log lines").is_none());
}

fn open_service_logs(cx: &mut TestAppContext, window: AnyWindowHandle) {
    let deployments = Tree::read(cx, window)
        .nodes
        .into_iter()
        .find(|node| node.name == "Deployments" && node.role == "Tab")
        .expect("the service offers deployments");
    assert!(walk::go_to(cx, window, &deployments));
    press(cx, window, &["right", "right", "right", "enter"]);
}

/// Opens the canvas of a small project in the smallest window.
async fn canvas_of_shop(
    text: u16,
    cx: &mut TestAppContext,
) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    // An address, the service behind it and the volume of that service.
    let shop = Shop::new(3);
    for _ in 0..40 {
        shop.answer(&fixture);
        shop.answer_panel(&fixture);
        fixture.answer_projects();
        fixture.answer_project();
    }
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    smallest(cx, window);
    cx.update(|cx| kit::text_size::set(text, cx));
    settle(cx);
    let (lab, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
    visit(cx, window, &shell, Route::ProjectCanvas(lab, project));
    (fixture, window, shell)
}

async fn walk_canvas(text: u16, cx: &mut TestAppContext) {
    let (_fixture, window, shell) = canvas_of_shop(text, cx).await;
    let mut problems = Vec::new();
    let tree = Tree::read(cx, window);
    let canvas = tree.nodes.iter().find(|node| node.name == "Canvas");
    let canvas = canvas.expect("a canvas is on screen").clone();
    assert!(walk::go_to(cx, window, &canvas), "Tab does not reach it");
    press(cx, window, &["m"]);
    let found = walk::menu_problems(cx, window, &canvas, "m");
    problems.extend(found.iter().map(|it| format!("the canvas's menu: {it}")));

    let (mut blocks, mut lines) = (HashSet::new(), HashSet::new());
    for wanted in ["web", "shop.example.com", "web-data"] {
        find_on_canvas(cx, window, wanted);
        let block = said(cx, window);
        assert!(blocks.insert(block.clone()), "{block}");
        assert!(block.starts_with(wanted), "{block}");
        // Details share the window when there is room. At larger sizes,
        // selection keeps the canvas on screen for its keyboard commands.
        let details = Tree::read(cx, window);
        let details = details
            .nodes
            .iter()
            .find(|node| node.role == "Complementary");
        let name = details.map_or("", |node| &node.name);
        let narrow = text > 100;
        if narrow && !name.is_empty() {
            problems.push(format!("{block}: its panel opened on selection"));
        } else if !narrow && (name.is_empty() || !block.starts_with(name)) {
            problems.push(format!("{block}: its details are called {name:?}"));
        }
        if !on_canvas(cx, window, &canvas) {
            problems.push(format!("{block}: selecting it takes the focus away"));
        }
        let mut found = walk::problems(cx, window);
        found.extend(walk::too_low(cx, window));
        problems.extend(found.iter().map(|it| format!("{block}: {it}")));
        assert!(walk::go_to(cx, window, &canvas), "{block}: no way back");
        press(cx, window, &["m"]);
        let found = walk::menu_problems(cx, window, &canvas, "m");
        problems.extend(found.iter().map(|it| format!("the menu of {block}: {it}")));

        if wanted != "web" {
            press(cx, window, &["l"]);
            let line = said(cx, window);
            if !line.starts_with("Line from ") {
                problems.push(format!("{block}: L says {line:?}"));
            } else if lines.insert(line.clone()) {
                press(cx, window, &["m"]);
                let found = walk::menu_problems(cx, window, &canvas, "m");
                problems.extend(found.iter().map(|it| format!("the menu of {line}: {it}")));
            }
        }
        if narrow && wanted != "web" {
            find_on_canvas(cx, window, wanted);
            press(cx, window, &["enter"]);
            let tree = Tree::read(cx, window);
            assert!(
                tree.nodes
                    .iter()
                    .any(|node| { node.role == "Complementary" && node.name == wanted }),
                "{wanted}: Enter did not open its details"
            );
            let buttons = walk::buttons(&tree);
            let close = buttons.iter().find(|it| it.name == text::CLOSE).unwrap();
            assert!(
                walk::go_to(cx, window, close),
                "{wanted}: Tab could not reach Close"
            );
            press(cx, window, &["escape"]);
            assert!(
                on_canvas(cx, window, &canvas),
                "{wanted}: Escape did not return to the canvas"
            );
        }
    }
    report(problems);
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    assert_eq!(lines.len(), 2, "{lines:?}");

    // On a narrow canvas, Enter opens the selected service's panel.
    select_web(cx, window);
    if text > 100 {
        press(cx, window, &["enter"]);
        let tree = Tree::read(cx, window);
        assert!(
            tree.nodes
                .iter()
                .any(|node| node.role == "Complementary" && node.name == "web")
        );
        assert_eq!(
            cx.update(|cx| shell.read(cx).route()),
            Route::ProjectCanvas(LAB.parse().unwrap(), PROJECT.parse().unwrap())
        );
    }
    // Escape leaves the details, and goes back to the canvas.
    let tree = Tree::read(cx, window);
    let buttons = walk::buttons(&tree);
    let close = buttons.iter().find(|it| it.name == text::CLOSE);
    let close = close.expect("the details can be closed");
    assert!(walk::go_to(cx, window, close), "Tab does not reach it");
    press(cx, window, &["escape"]);
    assert!(on_canvas(cx, window, &canvas), "the focus is elsewhere");
    let tree = Tree::read(cx, window);
    assert!(!tree.nodes.iter().any(|node| node.role == "Complementary"));

    if text == 100 {
        // With room for the panel, Enter opens the service's own screen.
        select_web(cx, window);
        press(cx, window, &["enter"]);
        let route = cx.update(|cx| shell.read(cx).route());
        assert!(matches!(route, Route::Service(..)), "{route:?}");
    }
}

fn select_web(cx: &mut TestAppContext, window: AnyWindowHandle) {
    find_on_canvas(cx, window, "web");
    assert!(said(cx, window).starts_with("web,"));
}

fn find_on_canvas(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    press(cx, window, &["/"]);
    cx.update_window(window, |_, window, cx| {
        window.input(name, cx);
        window.render_frame(cx);
    })
    .unwrap();
    press(cx, window, &["enter"]);
}

/// What the canvas announced last or, when it said nothing about the last key,
/// the block or line that this key led to.
fn said(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let tree = Tree::read(cx, window);
    let region = tree
        .nodes
        .iter()
        .find(|node| node.element.contains("canvas-announcement"));
    let said = region.map(|node| node.name.clone()).unwrap_or_default();
    if !said.is_empty() {
        return said;
    }
    let marked = tree.marked.as_deref().and_then(|id| tree.node(id));
    marked.map(|node| node.name.clone()).unwrap_or_default()
}

fn on_canvas(cx: &mut TestAppContext, window: AnyWindowHandle, canvas: &Node) -> bool {
    Tree::read(cx, window).focus.as_ref() == Some(&canvas.id)
}

struct Lamp;

impl Provider for Lamp {
    fn visual(&self, block: BlockId, _: Zoom) -> BlockVisual {
        BlockVisual {
            label: format!("Lamp {}", block.0 % 10),
            ..Default::default()
        }
    }

    fn action(&self, _: BlockId, _: Action) -> Option<Result<(), Refusal>> {
        Some(Ok(()))
    }
}

/// Lamps 1 and 2 are in a collapsed group, and lamp 3 is beside it.
fn canvas_with_a_collapsed_group() -> Canvas {
    let mut registry = Registry::default();
    let kind = BlockKind {
        name: "lamp",
        icon: "icons/sun.svg",
        color: BlockColor::Fixed {
            light: Rgb(0x6b4fa0),
            dark: Rgb(0xb9a2e8),
        },
        ports: &[
            Port {
                name: "power",
                side: Side::Left,
                kind: PortType("power"),
                direction: Direction::Input,
                capacity: None,
            },
            Port {
                name: "next",
                side: Side::Right,
                kind: PortType("power"),
                direction: Direction::Output,
                capacity: None,
            },
        ],
    };
    registry.register(kind, Lamp).unwrap();
    let mut canvas = Canvas::new(registry);
    for (id, x, y) in [(1, 0., 0.), (2, 0., 200.), (3, 400., 0.)] {
        canvas
            .observe_block_at(BlockId(id), "lamp", BlockPosition { x, y })
            .unwrap();
    }
    canvas.create_group(GroupId(1), "Shelf").unwrap();
    for id in [1, 2] {
        canvas
            .set_block_group(BlockId(id), Some(GroupId(1)))
            .unwrap();
    }
    canvas.set_group_collapsed(GroupId(1), true).unwrap();
    canvas
}

/// Everything that the arrow keys lead to on a canvas.
fn blocks_by_arrow(cx: &mut TestAppContext, window: AnyWindowHandle) -> BTreeSet<String> {
    let ways = ["right", "down", "left", "up"].repeat(3);
    ways.into_iter()
        .map(|way| {
            press(cx, window, &[way]);
            said(cx, window)
        })
        .collect()
}

/// To the keyboard and a screen reader a collapsed group is one block, and
/// the blocks in it are not there until it is expanded.
#[gpui_kit::test]
async fn a_collapsed_group_is_one_block_for_the_keyboard(cx: &mut TestAppContext) {
    let (window, canvas, _) = on_a_canvas(cx, canvas_with_a_collapsed_group()).await;
    let mut problems = walk::problems(cx, window);

    let names = |names: &[&str]| -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    };
    let collapsed = names(&["Lamp 3", "Shelf, 2 blocks"]);
    assert_eq!(blocks_by_arrow(cx, window), collapsed);

    // The menu of the group is reached and left like that of a block.
    press(cx, window, &["left"]);
    assert!(said(cx, window).starts_with("Shelf"));
    press(cx, window, &["m"]);
    let found = walk::menu_problems(cx, window, &canvas, "m");
    problems.extend(found.iter().map(|it| format!("the menu of a group: {it}")));

    press(cx, window, &["g"]);
    assert_eq!(said(cx, window), "Shelf expanded, 2 blocks.");
    let expanded = names(&["Lamp 1", "Lamp 2", "Lamp 3"]);
    assert_eq!(blocks_by_arrow(cx, window), expanded);
    problems.extend(walk::problems(cx, window));

    press(cx, window, &["left", "g"]);
    assert_eq!(said(cx, window), "Shelf collapsed, 2 blocks.");
    assert!(on_canvas(cx, window, &canvas), "the focus is elsewhere");
    assert_eq!(blocks_by_arrow(cx, window), collapsed);
    report(problems);
}

/// A window with only a canvas, before a screen reader is on.
async fn open_canvas(
    cx: &mut TestAppContext,
    canvas: Canvas,
) -> (AnyWindowHandle, Entity<CanvasView>) {
    // Only what draws, and the runtime that a key press waits for, with nothing
    // to do. The whole program would open the stored profile on a thread of
    // that runtime, which wakes this test at any time.
    let opened = cx.update(|cx| {
        canaveral_console::kit::init(cx);
        canaveral_console::bridge::init(cx);
        cx.set_reduce_motion(true);
        gpui_kit::open_window(window_options(), cx, |window, cx| {
            cx.new(|cx| CanvasView::new(canvas, window, cx))
        })
    });
    opened.await.unwrap()
}

/// The same with the focus on the canvas.
async fn on_a_canvas(
    cx: &mut TestAppContext,
    canvas: Canvas,
) -> (AnyWindowHandle, Node, Entity<CanvasView>) {
    let (window, view) = open_canvas(cx, canvas).await;
    let tree = Tree::read(cx, window);
    let canvas = tree.nodes.iter().find(|node| node.name == "Canvas");
    let canvas = canvas.expect("a canvas is on screen").clone();
    assert!(walk::go_to(cx, window, &canvas), "Tab does not reach it");
    (window, canvas, view)
}

fn items(tree: &Tree) -> Vec<&Node> {
    let nodes = tree.nodes.iter();
    nodes.filter(|node| node.role == "TreeItem").collect()
}

/// The canvas is a picture, so a screen reader gets an item for each block and
/// line of it, and is told which one the keys are at.
#[gpui_kit::test]
async fn the_blocks_and_lines_of_a_canvas_can_be_read(cx: &mut TestAppContext) {
    let mut canvas = canvas_with_a_collapsed_group();
    // Its name is there twice.
    let place = BlockPosition { x: 400., y: 200. };
    canvas.observe_block_at(BlockId(13), "lamp", place).unwrap();
    let end = |block, port: &str| Endpoint {
        block: BlockId(block),
        port: port.into(),
    };
    let ends = (end(1, "next"), end(3, "power"));
    canvas.observe_connection(ends.0, ends.1).unwrap();
    let (window, canvas, _) = on_a_canvas(cx, canvas).await;

    let tree = Tree::read(cx, window);
    let read = |tree: &Tree| -> Vec<(String, String, Option<u64>)> {
        let nodes = items(tree).into_iter();
        let read = nodes.map(|it| (it.name.clone(), it.description.clone(), it.level));
        read.collect()
    };
    let item = |name: &str, description: &str, level| {
        (name.to_owned(), description.to_owned(), Some(level))
    };
    let first = "Lamp 3 (1 of 2 with this name)";
    let second = "Lamp 3 (2 of 2 with this name)";
    assert_eq!(
        read(&tree),
        [
            item("Shelf, 2 blocks", &format!("Connected to {first}"), 1),
            item(first, "Connected to Shelf", 1),
            item(second, "Not connected", 1),
            item(&format!("Line from Shelf to {first}"), "", 1),
        ]
    );
    assert_eq!(items(&tree)[0].expanded, Some(false));
    assert!(items(&tree)[0].actions.iter().any(|it| it == "Expand"));
    assert_eq!(tree.marked, None);
    let mut problems = walk::problems(cx, window);

    // One item has the mark, says that it is selected, and nothing is said
    // twice. The focus stays on the canvas.
    let mut read_out = BTreeSet::new();
    for key in ["right", "left", "right", "down", "up", "l"] {
        press(cx, window, &[key]);
        let tree = Tree::read(cx, window);
        let marked = tree.marked.as_deref().and_then(|id| tree.node(id));
        let marked = marked.unwrap_or_else(|| panic!("{key} marks nothing"));
        assert!(marked.selected, "{key}: {marked:?}");
        read_out.insert(marked.name.clone());
        let region = |node: &&Node| node.element.contains("canvas-announcement");
        let region = tree.nodes.iter().find(region);
        assert_eq!(region.map_or("", |node| &node.name), "", "{key}");
        assert!(on_canvas(cx, window, &canvas), "{key} takes the focus away");
    }
    let every: BTreeSet<_> = read(&tree).into_iter().map(|(name, ..)| name).collect();
    assert_eq!(read_out, every);

    // What was in the group is one level below it.
    press(cx, window, &["escape", "left", "left", "g"]);
    let tree = Tree::read(cx, window);
    assert_eq!(
        read(&tree),
        [
            item("Shelf, 2 blocks", "", 1),
            item("Lamp 1", &format!("Connected to {first}"), 2),
            item("Lamp 2", "Not connected", 2),
            item(first, "Connected to Lamp 1", 1),
            item(second, "Not connected", 1),
            item(&format!("Line from Lamp 1 to {first}"), "", 1),
        ]
    );
    assert_eq!(items(&tree)[0].expanded, Some(true));
    assert!(items(&tree)[0].actions.iter().any(|it| it == "Collapse"));
    problems.extend(walk::problems(cx, window));
    report(problems);
}

/// The field keeps the focus, so what the keys mark in its list is said.
#[gpui_kit::test]
async fn the_search_of_a_canvas_works_with_only_a_keyboard(cx: &mut TestAppContext) {
    let (window, canvas, _) = on_a_canvas(cx, canvas_with_a_collapsed_group()).await;
    press(cx, window, &["/"]);
    let tree = Tree::read(cx, window);
    let field = tree.focused().expect("the field has the focus").clone();
    assert_eq!(
        (&*field.role, &*field.name),
        ("SearchInput", "Find a block")
    );
    cx.update_window(window, |_, window, cx| {
        window.input("lamp", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(said(cx, window), "3 blocks found. Lamp 1, in Shelf");
    let mut marked = BTreeSet::new();
    for _ in 0..3 {
        press(cx, window, &["down"]);
        let tree = Tree::read(cx, window);
        assert_eq!(tree.focus.as_ref(), Some(&field.id));
        let options = tree.nodes.iter().filter(|it| it.role == "ListBoxOption");
        let chosen: Vec<_> = options.filter(|it| it.selected).collect();
        assert_eq!(chosen.len(), 1, "{chosen:?}");
        assert_eq!(said(cx, window), chosen[0].name);
        marked.insert(chosen[0].name.clone());
    }
    let every = ["Lamp 1, in Shelf", "Lamp 2, in Shelf", "Lamp 3"];
    assert!(marked.iter().eq(&every), "{marked:?}");
    press(cx, window, &["escape"]);
    assert!(on_canvas(cx, window, &canvas), "Escape goes elsewhere");

    // Tab leads out of the field, which closes it.
    press(cx, window, &["/", "tab"]);
    let tree = Tree::read(cx, window);
    assert!(!tree.nodes.iter().any(|node| node.role == "SearchInput"));
}

/// Where a screen reader draws its frame for each block, and where it is.
fn frames(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    view: &Entity<CanvasView>,
) -> Vec<(Bounds<Pixels>, Bounds<Pixels>)> {
    // The frame that moves the canvas asks for one that moves the items.
    Tree::read(cx, window);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let elements = window.elements();
        let of = |id: u64| {
            let path = ElementId::from(("block", id));
            let mut elements = elements.iter();
            let item = elements.find(|it| it.path().last() == Some(&path));
            let item = item.unwrap_or_else(|| panic!("no item for block {id}"));
            (
                item.bounds(),
                view.read(cx).block_bounds(BlockId(id)).unwrap(),
            )
        };
        [1, 2, 3].map(of).into()
    })
    .unwrap()
}

/// The items follow the picture, also out of view, and those of an open group
/// are within another one.
#[gpui_kit::test]
async fn the_items_of_a_canvas_are_where_the_blocks_are(cx: &mut TestAppContext) {
    let mut canvas = canvas_with_a_collapsed_group();
    canvas.set_group_collapsed(GroupId(1), false).unwrap();
    // These two are side by side, so the line between them is straight.
    let end = |block, port: &str| Endpoint {
        block: BlockId(block),
        port: port.into(),
    };
    let ends = (end(1, "next"), end(3, "power"));
    canvas.observe_connection(ends.0, ends.1).unwrap();
    let (window, _, view) = on_a_canvas(cx, canvas).await;
    let mut seen = Vec::new();
    for key in ["f", "right", "secondary-=", "secondary-=", "secondary--"] {
        press(cx, window, &[key]);
        let frames = frames(cx, window, &view);
        for (item, block) in &frames {
            let near = |a: Pixels, b: Pixels| (a - b).abs() <= px(1.);
            assert!(near(item.left(), block.left()), "{key}: {item:?} {block:?}");
            assert!(near(item.top(), block.top()), "{key}: {item:?} {block:?}");
            assert!(near(item.size.width, block.size.width), "{key}: {item:?}");
        }
        seen.push(frames[0].1);
        let empty = cx.update_window(window, |_, window, _| {
            let items = window.elements().into_iter();
            let items = items.filter(|it| it.role() == Some(Role::TreeItem));
            let sizes: Vec<_> = items.map(|it| it.bounds().size).collect();
            assert_eq!(sizes.len(), 5, "a group, its two, one more and a line");
            sizes
                .iter()
                .any(|it| it.width < px(8.) || it.height < px(8.))
        });
        assert!(!empty.unwrap(), "{key}: an item has no size");
    }
    assert_ne!(seen[1], seen[3], "the canvas never moved");
}

/// Also a group and a block, which are in one list.
#[gpui_kit::test]
async fn groups_of_a_canvas_with_one_name_are_told_apart(cx: &mut TestAppContext) {
    let mut canvas = canvas_with_a_collapsed_group();
    canvas.set_group_collapsed(GroupId(1), false).unwrap();
    for (id, block, label) in [(2, 3, "Shelf"), (3, 14, "Lamp 1")] {
        let place = BlockPosition { x: 800., y: 0. };
        if block == 14 {
            canvas.observe_block_at(BlockId(14), "lamp", place).unwrap();
        }
        canvas.create_group(GroupId(id), label).unwrap();
        canvas
            .set_block_group(BlockId(block), Some(GroupId(id)))
            .unwrap();
    }
    let (window, ..) = on_a_canvas(cx, canvas).await;
    let tree = Tree::read(cx, window);
    let names: Vec<_> = items(&tree).into_iter().map(|it| &*it.name).collect();
    assert_eq!(
        names,
        [
            "Shelf (1 of 2 with this name), 2 blocks",
            "Lamp 1 (1 of 2 with this name)",
            "Lamp 2",
            "Shelf (2 of 2 with this name), 1 block",
            "Lamp 3",
            "Lamp 1 (2 of 2 with this name), 1 block",
            "Lamp 4",
        ]
    );
    report(walk::problems(cx, window));
}

/// A screen reader that starts later finds the mark where it is.
#[gpui_kit::test]
async fn a_screen_reader_can_start_with_a_block_selected(cx: &mut TestAppContext) {
    let (window, view) = open_canvas(cx, canvas_with_a_collapsed_group()).await;
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |view, cx| view.select(Some(BlockId(3)), cx));
        window.focus(&view.focus_handle(cx), cx);
        window.render_frame(cx);
    })
    .unwrap();
    // The first tree that it gets.
    let tree = Tree::read(cx, window);
    let marked = tree.marked.as_deref().and_then(|id| tree.node(id));
    assert_eq!(marked.map(|node| &*node.name), Some("Lamp 3"));
}

/// A change of an app reads them again for the dashboard and for the canvas
/// that stays behind it, at the same time. The walks above need the tiles to
/// be there after that.
#[gpui_kit::test]
async fn the_apps_stay_while_two_screens_read_them(cx: &mut TestAppContext) {
    let (fixture, window, shell) = signed_in(cx).await;
    let (lab, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
    visit(cx, window, &shell, Route::ProjectCanvas(lab, project));
    visit(cx, window, &shell, Route::Dashboard);
    let star = format!("favourite-{BOARD}");
    let stars = |cx: &mut TestAppContext| -> Vec<String> {
        let buttons = walk::buttons(&Tree::read(cx, window)).into_iter();
        let stars = buttons.filter(|it| it.element.contains("favourite-"));
        stars.map(|it| it.name).collect()
    };
    let at_first = stars(cx);
    assert!(!at_first.is_empty());
    for turn in 0..20 {
        common::click_far(cx, window, star.clone());
        assert_eq!(stars(cx), at_first, "after {turn}");
    }
    let sent = common::operations(&fixture);
    assert_eq!(
        sent.iter().filter(|op| *op == "setAppFavourite").count(),
        20
    );
}

#[gpui_kit::test]
async fn a_waiting_change_keeps_the_narrow_service_panel_usable(cx: &mut TestAppContext) {
    let (_fixture, window, _) = canvas_of_shop(200, cx).await;
    open_service_with_a_waiting_change(cx, window);
    let deployments = Tree::read(cx, window)
        .nodes
        .into_iter()
        .find(|node| node.name == "Deployments")
        .expect("the selected service has deployments");
    assert!(walk::go_to(cx, window, &deployments));
    press(cx, window, &["tab"]);
    let body_control = Tree::read(cx, window)
        .focused()
        .map(|node| node.name.clone());
    assert!(body_control.is_some_and(|name| name.starts_with("Copy ")));
    assert_eq!(walk::hidden_focus(cx, window), None);
    assert!(
        Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.name == "Review changes")
    );
}

fn open_service_with_a_waiting_change(cx: &mut TestAppContext, window: AnyWindowHandle) {
    let find = |cx: &mut TestAppContext, name: &str| {
        Tree::read(cx, window)
            .nodes
            .into_iter()
            .find(|node| node.name == name)
    };
    let canvas = find(cx, "Canvas").expect("the canvas is on screen");
    assert!(walk::go_to(cx, window, &canvas));
    draft_volume_removal(cx, window);
    assert!(find(cx, "Review changes").is_some());

    select_web(cx, window);
    press(cx, window, &["enter"]);
    press(cx, window, &["tab"]);
    assert_eq!(common::focused(cx, window), "Review changes");
    assert_eq!(walk::hidden_focus(cx, window), None);
    let deployments = find(cx, "Deployments").expect("the selected service has deployments");
    assert!(walk::go_to(cx, window, &deployments));
    press(cx, window, &["tab"]);
    let body_control = Tree::read(cx, window)
        .focused()
        .map(|node| node.name.clone());
    assert!(body_control.is_some_and(|name| name.starts_with("Copy ")));
    assert_eq!(walk::hidden_focus(cx, window), None);
    assert!(find(cx, "Review changes").is_some());
}

fn draft_volume_removal(cx: &mut TestAppContext, window: AnyWindowHandle) {
    find_on_canvas(cx, window, "web-data");
    assert!(said(cx, window).contains("web-data"));
    press(cx, window, &["l"]);
    assert!(said(cx, window).contains("Line from web to web-data"));
    press(cx, window, &["delete"]);
}

#[gpui_kit::test]
async fn a_trackpad_scrolls_service_logs_with_a_waiting_change(cx: &mut TestAppContext) {
    let (fixture, window, _) = canvas_of_shop(125, cx).await;
    VisualTestContext::from_window(window, cx).simulate_resize(gpui_kit::size(px(720.), px(480.)));
    settle(cx);
    let lines = (0..100)
        .map(|index| {
            common::log_line(
                1_798_500_000_000 + index,
                "web",
                "stdout",
                &format!("Message {index:05}"),
            )
        })
        .collect();
    let copy = common::log_copy(0, NODE_ONE, "available", vec![common::log_run(1, lines)]);
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::log_page("next", false, vec![copy])),
    );
    open_service_with_a_waiting_change(cx, window);
    open_service_logs(cx, window);
    settle(cx);
    let tree = Tree::read(cx, window);
    assert!(tree.nodes.iter().any(|node| node.name == "Review changes"));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let logs = window.find("log-lines");
        let path = logs.path();
        assert!(
            path.contains(&ElementId::Name("narrow-service-details".into())),
            "expected the narrow service panel's scroll area in {path:?}",
        );
    })
    .unwrap();
    let before = common::first_visible_log_line(cx, window, "log-lines").0;
    common::swipe_back_in_logs(cx, window, "log-lines");
    let after = common::first_visible_log_line(cx, window, "log-lines").0;
    assert!(
        after < before,
        "A swipe should reveal earlier lines: {before} -> {after}"
    );
}

fn stage_volume_removal(cx: &mut TestAppContext, shell: &Entity<Shell>) {
    let view = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project_canvas(LAB.parse().unwrap(), PROJECT.parse().unwrap())
            .unwrap()
            .read(cx)
            .view()
            .unwrap()
            .clone()
    });
    view.update(cx, |view, cx| {
        let line = view
            .canvas()
            .visible_connections()
            .find(|(_, line)| line.start.port == "keeps data in")
            .expect("the service is connected to its volume")
            .0;
        let draft = view
            .update(cx, |canvas| canvas.draft_removal(line))
            .unwrap();
        cx.emit(CanvasEvent::Removing(draft));
    });
    settle(cx);
}

fn open_selected_service(cx: &mut TestAppContext, window: AnyWindowHandle) {
    let canvas = Tree::read(cx, window)
        .nodes
        .into_iter()
        .find(|node| node.name == "Canvas")
        .unwrap();
    assert!(walk::go_to(cx, window, &canvas));
    select_web(cx, window);
    press(cx, window, &["enter"]);
}

#[gpui_kit::test]
async fn the_first_focus_names_the_service_and_a_waiting_change_is_said_once(
    cx: &mut TestAppContext,
) {
    for (waiting, role) in [(true, "Group"), (false, "Complementary")] {
        let (_fixture, window, shell) = canvas_of_shop(200, cx).await;
        if waiting {
            stage_volume_removal(cx, &shell);
        }
        open_selected_service(cx, window);
        let tree = Tree::read(cx, window);
        let focus = tree
            .focused()
            .expect("the opening focus has a screen-reader node");
        assert_eq!((focus.role.as_str(), focus.name.as_str()), (role, "web"));
        let said = tree
            .nodes
            .iter()
            .filter(|node| node.element.contains("changes-said"))
            .count();
        assert_eq!(said, usize::from(waiting), "the bar says what waits");
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
}

#[gpui_kit::test]
async fn the_service_panel_keeps_keyboard_focus_when_waiting_changes_come_and_go(
    cx: &mut TestAppContext,
) {
    for (width, height) in [(720., 480.), (1058., 690.)] {
        for (settings, name) in [
            (false, "View logs"),
            (true, "Change ports and health check"),
        ] {
            let (_fixture, window, shell) = canvas_of_shop(200, cx).await;
            VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
            settle(cx);
            open_selected_service(cx, window);
            if settings {
                let tree = Tree::read(cx, window);
                let deployments = tree
                    .nodes
                    .iter()
                    .find(|node| node.role == "Tab" && node.name == "Deployments")
                    .unwrap();
                assert!(walk::go_to(cx, window, deployments));
                press(cx, window, &["end", "enter"]);
            }
            let button = walk::buttons(&Tree::read(cx, window))
                .into_iter()
                .find(|node| node.name == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert!(walk::go_to(cx, window, &button));
            let handle = cx
                .update_window(window, |_, window, cx| window.focused(cx).unwrap())
                .unwrap();
            let case = format!("{width}x{height} at 200%, {name}");
            let check_focus = |cx: &mut TestAppContext, change: &str| {
                let tree = Tree::read(cx, window);
                assert_eq!(
                    tree.focused().map(|it| &it.id),
                    Some(&button.id),
                    "{case}: focus changed when the bar {change}",
                );
                assert_eq!(walk::hidden_focus(cx, window), None, "{case}, bar {change}");
            };
            press(cx, window, &["tab"]);
            let next = Tree::read(cx, window).focus.unwrap();
            assert_ne!(next, button.id);
            press(cx, window, &["shift-tab"]);

            stage_volume_removal(cx, &shell);
            assert!(
                Tree::read(cx, window)
                    .nodes
                    .iter()
                    .any(|node| node.name == "Review changes")
            );
            check_focus(cx, "appeared");
            press(cx, window, &["tab"]);
            assert_eq!(Tree::read(cx, window).focus, Some(next.clone()), "{case}");
            press(cx, window, &["shift-tab"]);

            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let tabs = window.find("service-views").bounds();
                let event = ScrollEvent {
                    position: tabs.center(),
                    delta: ScrollDelta::Lines(point(0., 1000.)),
                    ..Default::default()
                };
                window.dispatch_event(event.to_platform_input(), cx);
                window.render_frame(cx);
                window.click("review", cx);
            })
            .unwrap();
            settle(cx);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click("take-back", cx);
                window.focus(&handle, cx);
            })
            .unwrap();
            settle(cx);
            assert!(
                !Tree::read(cx, window)
                    .nodes
                    .iter()
                    .any(|node| node.name == "Review changes")
            );
            check_focus(cx, "disappeared");
            press(cx, window, &["tab"]);
            assert_eq!(Tree::read(cx, window).focus, Some(next), "{case}");
            assert_eq!(walk::hidden_focus(cx, window), None, "{case}");
            cx.update_window(window, |_, window, _| window.remove_window())
                .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn every_service_tab_remains_visible_to_the_keyboard_when_text_grows(
    cx: &mut TestAppContext,
) {
    walk_enlarged_service_tabs(cx, false).await;
}

#[gpui_kit::test]
async fn every_service_tab_remains_visible_with_a_waiting_change_when_text_grows(
    cx: &mut TestAppContext,
) {
    walk_enlarged_service_tabs(cx, true).await;
}

async fn walk_enlarged_service_tabs(cx: &mut TestAppContext, waiting: bool) {
    let (fixture, window) = service_panel_on_canvas(cx, waiting).await;
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::sample_logs()),
    );
    for tab in ["Settings", "Deployments", "Variables", "Metrics", "Logs"] {
        cx.update(|cx| kit::text_size::set(100, cx));
        click(cx, window, tab);
        if tab == "Settings" {
            for id in ["setting-link", "toggle"] {
                let tree = Tree::read(cx, window);
                let item = tree
                    .nodes
                    .iter()
                    .find(|node| node.element.contains(id) && node.name == "Technical details")
                    .expect("the technical section and its disclosure are available");
                assert!(walk::go_to(cx, window, item));
                press(cx, window, &["enter"]);
            }
            let image = Tree::read(cx, window)
                .nodes
                .into_iter()
                .find(|node| node.element.contains("setting-link") && node.name == "Image")
                .expect("the image is in the index");
            assert!(walk::go_to(cx, window, &image));
            press(cx, window, &["enter"]);
            click(cx, window, tab);
        }
        largest_text(cx);
        assert_eq!(common::focused(cx, window), tab);
        if tab == "Settings" {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert!(
                    window.find("settings-scroll").bounds().size.height > px(0.),
                    "the Settings viewport has no height"
                );
            })
            .unwrap();
        }

        let visited = walk_service_tab(cx, window, tab);
        if tab == "Settings" {
            for name in ["Edit as JSON", "Restart", "Stop", "Remove"] {
                assert!(
                    visited.contains(name),
                    "Tab did not reach {name}: {visited:?}"
                );
            }
        }
    }
}

async fn service_panel_on_canvas(
    cx: &mut TestAppContext,
    waiting: bool,
) -> (Fixture, AnyWindowHandle) {
    let (fixture, window, _) = canvas_of_shop(100, cx).await;
    let canvas = Tree::read(cx, window)
        .nodes
        .into_iter()
        .find(|node| node.name == "Canvas")
        .unwrap();
    assert!(walk::go_to(cx, window, &canvas));
    if waiting {
        draft_volume_removal(cx, window);
    }
    assert_eq!(
        Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.name == "Review changes"),
        waiting
    );

    select_web(cx, window);
    (fixture, window)
}

fn walk_service_tab(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    tab: &str,
) -> BTreeSet<String> {
    let mut visited = BTreeSet::new();
    let mut focus_ids = HashSet::new();
    for _ in 0..100 {
        press(cx, window, &["tab"]);
        let in_panel = cx
            .update_window(window, |_, window, _| {
                window.find("service-panel").focused() == Some(true)
            })
            .unwrap();
        if !in_panel {
            return visited;
        }
        assert_eq!(walk::hidden_focus(cx, window), None, "{tab}");
        let tree = Tree::read(cx, window);
        let focused = tree.focused().unwrap();
        assert!(
            focus_ids.insert(focused.id.clone()),
            "{tab}: focus looped inside the panel"
        );
        visited.insert(focused.name.clone());
    }
    panic!("{tab}: Tab did not leave the panel");
}

fn swipe(cx: &mut TestAppContext, window: AnyWindowHandle, at: Point<Pixels>, dy: f32) {
    cx.update_window(window, |_, window, cx| {
        for (delta, touch_phase) in [
            (0., TouchPhase::Started),
            (dy, TouchPhase::Moved),
            (dy, TouchPhase::Moved),
            (0., TouchPhase::Ended),
        ] {
            let event = ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                touch_phase,
                ..Default::default()
            };
            window.dispatch_event(event.to_platform_input(), cx);
            window.render_frame(cx);
        }
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(cx);
}

fn within(bounds: Bounds<Pixels>, area: Bounds<Pixels>) -> bool {
    bounds.top() >= area.top() - px(1.)
        && bounds.bottom() <= area.bottom() + px(1.)
        && bounds.left() >= area.left() - px(1.)
        && bounds.right() <= area.right() + px(1.)
}

#[gpui_kit::test]
async fn a_short_service_panel_shows_waiting_changes_before_the_tabs(cx: &mut TestAppContext) {
    for (width, height, text) in [(720., 480., 150), (720., 480., 200), (1058., 690., 200)] {
        for tab in ["Deployments", "Variables", "Metrics", "Logs", "Settings"] {
            let (fixture, window) = service_panel_on_canvas(cx, true).await;
            fixture.api.reply(
                "getServiceLogs",
                FakeResponse::new(200, common::sample_logs()),
            );
            VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
            click(cx, window, tab);
            cx.update(|cx| kit::text_size::set(text, cx));
            settle(cx);
            let case = format!("{width}x{height} at {text}%, {tab}");
            let at = cx
                .update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let visible = Bounds::new(Point::default(), window.viewport_size())
                        .intersect(&window.find("work-frame").bounds());
                    let bar = window.find("waiting-changes").bounds();
                    let review = window.find("review");
                    assert!(
                        within(bar, visible) && review.visible() && within(review.bounds(), bar),
                        "{case}: waiting changes at {bar:?} lie outside {visible:?}"
                    );
                    assert!(
                        bar.bottom() <= window.find("service-panel").bounds().top(),
                        "{case}"
                    );
                    let tabs = window.find("service-views").bounds().intersect(&visible);
                    assert!(
                        tabs.size.height > px(0.),
                        "{case}: the tabs are out of reach"
                    );
                    tabs.center()
                })
                .unwrap();
            // Only macOS glides on after a swipe, so it goes all the way itself.
            swipe(cx, window, at, -height);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let visible = Bounds::new(Point::default(), window.viewport_size())
                    .intersect(&window.find("work-frame").bounds());
                let panel = window.find("service-panel").bounds();
                assert!(
                    within(panel, visible),
                    "{case}: a swipe left the panel at {panel:?} outside {visible:?}"
                );
            })
            .unwrap();
            assert_eq!(walk::hidden_focus(cx, window), None, "{case}");
            walk_service_tab(cx, window, &case);
            cx.update_window(window, |_, window, _| window.remove_window())
                .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn the_side_index_of_service_settings_scrolls_inside_the_panel(cx: &mut TestAppContext) {
    use canaveral_console::service_panel::model::text::SETTING_NAMES;

    for (width, height, text) in [(720., 480., 100), (1440., 900., 200)] {
        for waiting in [false, true] {
            let (_fixture, window) = service_panel_on_canvas(cx, waiting).await;
            VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
            click(cx, window, "Settings");
            cx.update(|cx| kit::text_size::set(text, cx));
            settle(cx);
            let case = format!("{width}x{height} at {text}%, waiting={waiting}");
            for (index, name) in SETTING_NAMES.into_iter().enumerate() {
                press(cx, window, &["tab"]);
                assert_eq!(common::focused(cx, window), name, "{case}");
                assert_eq!(walk::hidden_focus(cx, window), None, "{case}, {name}");
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let link = window.find(ElementId::named_usize("setting-link", index));
                    let panel = window.find("service-panel").bounds();
                    assert!(
                        link.visible() && within(link.bounds(), panel),
                        "{case}, {name}"
                    );
                })
                .unwrap();
            }

            // A name that is wider than the index goes on below itself.
            cx.update_window(window, |_, window, _| {
                let height = |index| {
                    let link = window.find(ElementId::named_usize("setting-link", index));
                    link.bounds().size.height
                };
                assert_eq!(SETTING_NAMES[7], "Start, stop and restart");
                assert!(height(7) > height(0), "{case}: a name is cut off");
            })
            .unwrap();

            let index_area = cx
                .update_window(window, |_, window, _| {
                    window.find("settings-index").bounds()
                })
                .unwrap();
            swipe(cx, window, index_area.center(), 600.);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let first = window.find(ElementId::named_usize("setting-link", 0));
                assert!(
                    first.visible() && within(first.bounds(), index_area),
                    "{case}"
                );
            })
            .unwrap();

            for _ in 0..12 {
                let at = cx
                    .update_window(window, |_, window, _| {
                        window.find("settings-scroll").bounds().center()
                    })
                    .unwrap();
                swipe(cx, window, at, -150.);
            }
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let remove = window.find(ElementId::named_usize(
                    "setting-link",
                    SETTING_NAMES.len() - 1,
                ));
                assert_eq!(
                    remove.checked(),
                    Some(true),
                    "{case}: Remove was not marked"
                );
                assert!(
                    remove.visible()
                        && within(remove.bounds(), window.find("settings-index").bounds()),
                    "{case}: the marked entry at {:?} is out of sight in {:?}",
                    remove.bounds(),
                    window.find("settings-index").bounds(),
                );
            })
            .unwrap();
            cx.update_window(window, |_, window, _| window.remove_window())
                .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn the_settings_index_keeps_its_marked_entry_visible_when_resized(cx: &mut TestAppContext) {
    use canaveral_console::service_panel::model::text::SETTING_NAMES;

    let (_fixture, window) = service_panel_on_canvas(cx, false).await;
    let resize = |cx: &mut TestAppContext, height| {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(1440.), px(height)));
        settle(cx);
    };
    resize(cx, 900.);
    click(cx, window, "Settings");
    let last = SETTING_NAMES.len() - 1;
    let remove = Tree::read(cx, window)
        .nodes
        .into_iter()
        .find(|node| node.name == SETTING_NAMES[last] && node.element.contains("setting-link"))
        .unwrap();
    assert!(walk::go_to(cx, window, &remove));
    press(cx, window, &["enter"]);

    let check = |cx: &mut TestAppContext, change| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let area = window.find("settings-index").bounds();
            let entry = window.find(ElementId::named_usize("setting-link", last));
            assert_eq!(entry.checked(), Some(true), "{change}");
            assert!(
                entry.visible() && within(entry.bounds(), area),
                "{change}: the marked entry at {:?} is outside {area:?}",
                entry.bounds(),
            );
        })
        .unwrap();
    };
    check(cx, "before resizing");
    largest_text(cx);
    check(cx, "after enlarging the text");
    cx.update(|cx| kit::text_size::set(100, cx));
    settle(cx);
    resize(cx, 480.);
    check(cx, "after shortening the window");
}

#[gpui_kit::test]
async fn the_inline_settings_index_marks_the_section_at_the_top(cx: &mut TestAppContext) {
    use canaveral_console::service_panel::model::text::{SETTING_NAMES, SETTINGS_INDEX};

    let (_fixture, window) = service_panel_on_canvas(cx, false).await;
    click(cx, window, "Settings");
    largest_text(cx);
    for _ in 0..10 {
        let at = cx
            .update_window(window, |_, window, _| {
                let area = window
                    .find("settings-scroll")
                    .bounds()
                    .intersect(&Bounds::new(Point::default(), window.viewport_size()));
                area.center()
            })
            .unwrap();
        swipe(cx, window, at, -75.);
        let reached = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let top = window.find("settings-scroll").bounds().top();
                let first = SETTING_NAMES.iter().enumerate().find(|&(index, _)| {
                    window
                        .find(ElementId::named_usize("setting", index))
                        .bounds()
                        .bottom()
                        >= top
                });
                let Some((index, title)) = first else {
                    panic!("no Settings section reaches the top of the viewport");
                };
                let expected = format!("{SETTINGS_INDEX}, {title}");
                assert_eq!(
                    window.find("settings-index").label(),
                    Some(expected.as_str())
                );
                index > 0
            })
            .unwrap();
        if reached {
            return;
        }
    }
    panic!("a swipe never reached the next Settings section");
}
