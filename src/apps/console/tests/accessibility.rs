//! Every screen and every dialog, used with only a keyboard and read as a
//! screen reader reads it. A screen joins by being a [`Route`]: the walk
//! opens each dialog and menu that a button of the screen opens.

mod common;

use std::collections::{HashMap, HashSet, VecDeque};

use canaveral_console::{
    api::Session,
    model::{route::Route, text},
    shell::Shell,
    window_options,
};
use common::{
    open, settle, visit,
    walk::{self, Node, Tree},
    Fixture, BUILDER, LAB, NODE_ONE, PROJECT, SERVICE, WAITING, WEB,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
    VisualTestContext,
};

/// The screen to walk after `route`. A new screen does not compile until it
/// has its place here, and its data in `Fixture::answer_every_read`.
fn next(route: Route) -> Option<Route> {
    let id = |id: &str| id.parse().unwrap();
    let (lab, project) = (id(LAB), id(PROJECT));
    Some(match route {
        Route::Connection => Route::Account,
        Route::Account => Route::Installation,
        Route::Installation => Route::Organisations,
        Route::Organisations => Route::Organisation(lab),
        Route::Organisation(_) => Route::Nodes,
        Route::Nodes => Route::Node(id(NODE_ONE)),
        Route::Node(_) => Route::Placement,
        Route::Placement => Route::Projects,
        Route::Projects => Route::Project(lab, project),
        Route::Project(..) => Route::Services,
        Route::Services => Route::Service(lab, project, id(SERVICE)),
        Route::Service(..) => Route::VirtualMachines,
        Route::VirtualMachines => Route::Vm(lab, project, id(BUILDER)),
        Route::Vm(..) => Route::Queue,
        Route::Queue => Route::Ephemeral(lab, project, id(WAITING)),
        Route::Ephemeral(..) => Route::Routes,
        Route::Routes => Route::RouteDetail(lab, project, id(WEB)),
        Route::RouteDetail(..) => Route::Databases,
        Route::Databases => return None,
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
        let found = walk::problems(cx, window);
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

/// Buttons that end what the walk needs: the second removes the profile in
/// use. `tests/sign_in.rs` and `tests/profiles.rs` cover them.
const NOT_PRESSED: &[&str] = &[text::SIGN_OUT];
const NOT_PRESSED_ID: &str = "confirm-remove";

#[gpui_kit::test]
async fn every_dialog_and_menu_works_and_closes_with_only_a_keyboard(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = signed_in(cx).await;
    let mut problems = Vec::new();
    let (mut dialogs, mut menus, mut on_themselves) = (0, 0, 0);
    for route in every_screen() {
        visit(cx, window, &shell, route);
        let mut waiting = VecDeque::from(walk::buttons(&Tree::read(cx, window)));
        let mut known: HashSet<_> = waiting.iter().map(|it| it.element.clone()).collect();
        // The button that showed each of the ones that were not there at first.
        let mut shown_by: HashMap<String, Node> = HashMap::new();
        while let Some(button) = waiting.pop_front() {
            if NOT_PRESSED.contains(&button.name.as_str())
                || button.element.contains(NOT_PRESSED_ID)
            {
                continue;
            }
            let place = format!("{}, {}", route.title(), button.name);
            if cx.update(|cx| shell.read(cx).route()) != route {
                visit(cx, window, &shell, route);
            }
            let opener = shown_by.get(&button.element);
            if let Some(opener) = opener.filter(|_| !is_there(cx, window, &button)) {
                walk::go_to(cx, window, opener);
                common::press(cx, window, &["enter"]);
            }
            if !walk::go_to(cx, window, &button) {
                problems.push(format!("{place}: Tab does not reach it"));
                continue;
            }
            common::press(cx, window, &["enter"]);
            let tree = Tree::read(cx, window);
            if tree.focused().is_none() {
                problems.push(format!("{place}: the focus is lost after it"));
            }
            if tree.menu().is_some() {
                menus += 1;
                let found = walk::menu_problems(cx, window, &button);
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
            // Without a field the dialog itself has the focus, where Enter
            // does nothing.
            if tree.focus == tree.dialog().map(|dialog| dialog.id.clone()) {
                on_themselves += 1;
                common::press(cx, window, &["enter"]);
                if !common::dialog_open(cx, window) {
                    problems.push(format!("{place}: Enter closes it without an answer"));
                    continue;
                }
            }
            let found = walk::problems(cx, window);
            problems.extend(found.iter().map(|it| format!("{place}: {it}")));
            common::press(cx, window, &["escape"]);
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
    assert!(on_themselves > 0, "no dialog had the focus itself");
    assert!(menus > 5, "only {menus} menus were opened");
}
