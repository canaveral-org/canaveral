//! The window's content: the navigation, the current screen and the way back.

use std::rc::Rc;

use gpui_kit::{
    div, prelude::FluentBuilder as _, Action as _, AnyElement, App, AppContext as _, Context,
    Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding,
    KeyBindingContextPredicate, Menu, MenuItem, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
};

use crate::{
    api::Session,
    kit::{self, Icon, Place, Symbol},
    model::{
        history::History,
        look::Tone,
        route::{Area, Route, AREAS},
        session::Session as State,
        text,
    },
    screens::{account::AccountScreen, connection::ConnectionScreen, Screens},
};

gpui_kit::actions!(console, [GoBack, GoForward, Quit]);

/// Goes to a screen.
#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(namespace = console, no_json)]
pub struct GoTo(pub Route);

const CONTEXT: &str = "Shell";

/// Binds the keys and sets the application menu. The menu shows each key.
/// `secondary` is Command on macOS and Control elsewhere.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    let mut keys = vec![
        ("secondary-q".into(), Quit.boxed_clone(), None),
        ("secondary-[".into(), GoBack.boxed_clone(), Some(CONTEXT)),
        ("secondary-]".into(), GoForward.boxed_clone(), Some(CONTEXT)),
    ];
    if !cfg!(target_os = "macos") {
        keys.push(("alt-left".into(), GoBack.boxed_clone(), Some(CONTEXT)));
        keys.push(("alt-right".into(), GoForward.boxed_clone(), Some(CONTEXT)));
    }
    for (digit, area) in (1..=9).zip(AREAS) {
        let key = format!("secondary-{digit}");
        keys.push((key, GoTo(area.main()).boxed_clone(), Some(CONTEXT)));
    }
    let bindings: Vec<_> = keys
        .into_iter()
        .map(|(key, action, context)| {
            let context =
                context.map(|context| KeyBindingContextPredicate::parse(context).unwrap().into());
            KeyBinding::load(&key, action, context, true, None, cx).unwrap()
        })
        .collect();
    cx.bind_keys(bindings);
    // The main places first, and then what is inside them.
    let main = AREAS
        .iter()
        .map(|area| MenuItem::action(area.title, GoTo(area.main())));
    let deeper = AREAS.iter().flat_map(|area| &area.routes[1..]);
    let deeper = deeper.map(|route| MenuItem::action(route.title(), GoTo(*route)));
    cx.set_menus([
        Menu::new(text::APP_NAME).items([MenuItem::action(text::QUIT, Quit)]),
        Menu::new(text::GO_MENU).items(
            [
                MenuItem::action(text::BACK, GoBack),
                MenuItem::action(text::FORWARD, GoForward),
                MenuItem::separator(),
            ]
            .into_iter()
            .chain(main)
            .chain([MenuItem::separator()])
            .chain(deeper),
        ),
    ]);
}

pub struct Shell {
    session: Entity<Session>,
    screens: Screens,
    history: History,
    back: FocusHandle,
    forward: FocusHandle,
    content: FocusHandle,
    /// One for each place in the side bar.
    places: Vec<FocusHandle>,
    /// One for each screen that a tab leads to, in the order of the places.
    tabs: Vec<FocusHandle>,
    _appearance: Subscription,
    _session: Subscription,
}

impl Shell {
    pub fn build(window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self::new(window, cx))
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |_, _, cx| cx.notify());
        let content = cx.focus_handle();
        // Keys reach the window's actions only while something has focus.
        window.focus(&content, cx);
        let shell = cx.entity().downgrade();
        let navigate: crate::screens::Navigate = Rc::new(move |route, window, cx| {
            let _ = shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
        });
        Self {
            session,
            screens: Screens::new(navigate, window, cx),
            history: History::new(Route::Connection),
            back: cx.focus_handle(),
            forward: cx.focus_handle(),
            content,
            places: AREAS.iter().map(|_| cx.focus_handle()).collect(),
            tabs: Route::all().map(|_| cx.focus_handle()).collect(),
            _appearance: kit::theme::follow_system(window, cx),
            _session: observing,
        }
    }

    /// The current screen.
    pub fn route(&self) -> Route {
        self.history.current()
    }

    /// The screens, each made on its first visit.
    pub fn screens(&self) -> &Screens {
        &self.screens
    }

    /// The Account screen, once it has been visited.
    pub fn account(&self) -> Option<&Entity<AccountScreen>> {
        self.screens.account()
    }

    pub fn connection(&self) -> &Entity<ConnectionScreen> {
        self.screens.connection()
    }

    pub fn go_to(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.history.visit(route);
        self.moved(moved, window, cx);
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.history.back();
        self.moved(moved, window, cx);
    }

    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.history.forward();
        self.moved(moved, window, cx);
    }

    fn moved(&mut self, moved: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !moved {
            return;
        }
        // A button at the end of the history is disabled and cannot keep the
        // focus. The other one leads back, so it takes over.
        if self.back.is_focused(window) && !self.history.can_go_back() {
            window.focus(&self.forward, cx);
        } else if self.forward.is_focused(window) && !self.history.can_go_forward() {
            window.focus(&self.back, cx);
        }
        // Keys reach the window's actions only while something has the focus.
        // What had it on the last screen is gone, and so may be its tab.
        if !self.keeps_focus(window) {
            window.focus(&self.content, cx);
        }
        cx.notify();
    }

    /// Whether the focus is on something that is still there on this screen.
    fn keeps_focus(&self, window: &Window) -> bool {
        let shown = self.tab_routes();
        let tabs = Route::all().zip(&self.tabs);
        let tabs = tabs.filter(|(tab, _)| shown.contains(tab));
        [&self.back, &self.forward]
            .into_iter()
            .chain(&self.places)
            .chain(tabs.map(|(_, focus)| focus))
            .any(|focus| focus.is_focused(window))
    }

    /// A place that a bar leads to.
    fn place(
        &self,
        title: &'static str,
        symbol: Option<Symbol>,
        route: Route,
        current: bool,
        focus: &FocusHandle,
        cx: &mut Context<Self>,
    ) -> Place {
        let shell = cx.entity();
        Place {
            title,
            symbol,
            current,
            focus: focus.clone(),
            on_select: Rc::new(move |window, cx| {
                shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
            }),
        }
    }

    fn navigation(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.route().area();
        let places = AREAS
            .iter()
            .zip(&self.places)
            .map(|(area, focus)| {
                let symbol = Some(symbol(area));
                self.place(area.title, symbol, area.main(), area == current, focus, cx)
            })
            .collect();
        let session = self.session.read(cx);
        let status = text::session_status(session.state(), session.profile());
        kit::side_bar(text::NAVIGATION, places, status, window, cx)
    }

    /// The screens beside this one in its place. A screen of one thing has
    /// none: Back leads from it to where it was opened.
    fn tab_routes(&self) -> &'static [Route] {
        let route = self.route();
        let routes = route.area().routes;
        if routes.len() > 1 && routes.contains(&route) {
            routes
        } else {
            &[]
        }
    }

    fn tabs(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let route = self.route();
        let area = route.area();
        let shown = self.tab_routes();
        if shown.is_empty() {
            return None;
        }
        let places = Route::all()
            .zip(&self.tabs)
            .filter(|(tab, _)| shown.contains(tab))
            .map(|(tab, focus)| self.place(tab.tab(), None, tab, tab == route, focus, cx))
            .collect();
        Some(kit::tabs(area.title, places, window, cx).into_any_element())
    }

    /// The name of the place or of the one thing on screen.
    fn title(&self, cx: &App) -> String {
        let route = self.route();
        self.screens.name(route, cx).unwrap_or_else(|| {
            let area = route.area();
            if area.routes.contains(&route) {
                area.title.into()
            } else {
                route.title().into()
            }
        })
    }

    /// How the connection is doing, while that needs attention.
    fn notice(&self, cx: &App) -> Option<AnyElement> {
        let session = self.session.read(cx);
        let tone = match session.state() {
            State::SignedIn(_) => return None,
            State::Connecting => Tone::Busy,
            State::SignedOut(_) => Tone::Idle,
            State::Expired => Tone::Warning,
            State::ConnectionLost(_) => Tone::Danger,
        };
        let word = text::session_status(session.state(), session.profile());
        Some(kit::status("session", tone, word, cx).into_any_element())
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let back = kit::icon_button(
            "back",
            Icon::ChevronLeft,
            text::BACK,
            self.history.can_go_back(),
            &self.back,
            cx.listener(|shell, _, window, cx| shell.go_back(window, cx)),
        );
        let forward = kit::icon_button(
            "forward",
            Icon::ChevronRight,
            text::FORWARD,
            self.history.can_go_forward(),
            &self.forward,
            cx.listener(|shell, _, window, cx| shell.go_forward(window, cx)),
        );
        kit::top_bar(
            vec![back.into_any_element(), forward.into_any_element()],
            self.title(cx),
            self.notice(cx),
            self.screens.main_action(self.route(), cx),
        )
    }

    fn screen(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let route = self.route();
        // The screen is made first: the bar above it shows its name.
        let content = self.content(route, cx);
        div()
            .id("main")
            .test_support()
            .role(Role::Main)
            .aria_label(route.title())
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.top_bar(cx))
            .children(
                self.tabs(window, cx)
                    .map(|tabs| div().flex_none().px_6().child(tabs)),
            )
            .child(
                div()
                    .id("content")
                    .test_support()
                    .role(Role::ScrollView)
                    .aria_label(route.title())
                    // Below the bars, so the first stop for Tab is on the screen.
                    .track_focus(&self.content)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_6()
                    .child(content),
            )
            .child(kit::announcement("screen", route.title()))
    }
}

impl Shell {
    /// What the current screen shows below its title.
    fn content(&mut self, route: Route, cx: &mut Context<Self>) -> AnyElement {
        self.screens.content(route, cx)
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .key_context(CONTEXT)
            .on_action(cx.listener(|shell, GoTo(route), window, cx| {
                shell.go_to(*route, window, cx);
            }))
            // An action without a handler is also disabled in the menu.
            .when(self.history.can_go_back(), |this| {
                this.on_action(cx.listener(|shell, _: &GoBack, window, cx| {
                    shell.go_back(window, cx);
                }))
            })
            .when(self.history.can_go_forward(), |this| {
                this.on_action(cx.listener(|shell, _: &GoForward, window, cx| {
                    shell.go_forward(window, cx);
                }))
            })
            .child(self.navigation(window, cx))
            .child(self.screen(window, cx))
    }
}

fn symbol(area: &Area) -> Symbol {
    match area.main() {
        Route::Nodes => Symbol::Cluster,
        Route::Databases => Symbol::Storage,
        Route::Account => Symbol::Account,
        _ => Symbol::Projects,
    }
}
