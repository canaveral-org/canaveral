//! The window's content: the navigation, the current screen and the way back.

use std::rc::Rc;

#[path = "shell_find.rs"]
mod find;
#[path = "shell_frame.rs"]
mod frame;

use canaveral_sdk::types::Id;
use gpui_kit::{
    div, prelude::FluentBuilder as _, Action as _, AnyElement, App, AppContext as _, Context,
    Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding,
    KeyBindingContextPredicate, Menu, MenuItem, ParentElement as _, PlatformTarget, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window,
};

use crate::{
    api::{self, displayed, followers::Scope, Live, Session},
    kit::{self, app_menu::AppMenus, bars, Icon, Place, Symbol},
    model::{
        apps::{self, ProjectApps},
        history::History,
        live::LiveState,
        look::Tone,
        route::{Area, Audience, Route, AREAS},
        session::Session as State,
        text,
    },
    screens::{
        account::AccountScreen, connection::ConnectionScreen, scope::ProjectChoice, Screens,
    },
};

gpui_kit::actions!(
    console,
    [
        GoBack,
        GoForward,
        FindOrDo,
        LargerText,
        OpenMenus,
        Quit,
        SmallerText,
        UsualText
    ]
);

/// Goes to a screen.
#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(namespace = console, no_json)]
pub struct GoTo(pub Route);

const CONTEXT: &str = "Shell";

/// Everywhere but on a canvas, where the same keys look closer.
const OFF_CANVAS: &str = "!Canvas";

/// Binds the keys and sets the application menu. The menu shows each key.
/// `secondary` is Command on macOS and Control elsewhere. A browser keeps its
/// own keys for leaving, for its tabs and for Back and Forward with Alt.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &LargerText, cx| step_text(true, cx));
    cx.on_action(|_: &SmallerText, cx| step_text(false, cx));
    cx.on_action(|_: &UsualText, cx| set_text(100, cx));
    let platform = cx.platform_info();
    let browser = platform.target == PlatformTarget::Web;
    let mut keys = vec![
        ("secondary-k".into(), FindOrDo.boxed_clone(), Some(CONTEXT)),
        ("f10".into(), OpenMenus.boxed_clone(), Some(CONTEXT)),
        ("secondary-[".into(), GoBack.boxed_clone(), Some(CONTEXT)),
        ("secondary-]".into(), GoForward.boxed_clone(), Some(CONTEXT)),
        (
            "secondary--".into(),
            SmallerText.boxed_clone(),
            Some(OFF_CANVAS),
        ),
        (
            "secondary-0".into(),
            UsualText.boxed_clone(),
            Some(OFF_CANVAS),
        ),
    ];
    // Plus needs Shift on many keyboards. The menu shows the last of these.
    for key in ["secondary-=", "secondary-shift-=", "secondary-+"] {
        keys.push((key.into(), LargerText.boxed_clone(), Some(OFF_CANVAS)));
    }
    if !browser {
        keys.push(("secondary-q".into(), Quit.boxed_clone(), None));
    }
    if !browser && !platform.is_mac() {
        keys.push(("alt-left".into(), GoBack.boxed_clone(), Some(CONTEXT)));
        keys.push(("alt-right".into(), GoForward.boxed_clone(), Some(CONTEXT)));
    }
    let shortcuts = [
        Route::Projects,
        Route::Projects,
        Route::Nodes,
        Route::Databases,
        Route::Dashboard,
        Route::Settings,
        Route::Placement,
        Route::Organisations,
    ];
    for (digit, route) in (1..).zip(shortcuts).filter(|_| !browser) {
        let key = format!("secondary-{digit}");
        keys.push((key, GoTo(route).boxed_clone(), Some(CONTEXT)));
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
    cx.set_menus(menus(Audience::Operators, true, true));
}

fn step_text(larger: bool, cx: &mut App) {
    if let Some(percent) = kit::text_size::step(larger, cx) {
        set_text(percent, cx);
    }
}

fn set_text(percent: u16, cx: &mut App) {
    if percent != kit::text_size::percent(cx) {
        kit::text_size::set(percent, cx);
        kit::announce(&text::text_size(percent), cx);
    }
}

/// The application's menus, with what these people are offered and whether there
/// is a screen to go back or forward to. macOS finds the latter out by itself.
fn menus(audience: Audience, back: bool, forward: bool) -> Vec<Menu> {
    // The main places first, and then what is inside them.
    let main = AREAS
        .iter()
        .filter(|area| area.entrance(audience).is_some())
        .map(|area| MenuItem::action(area.title, GoTo(area.main())));
    let deeper = AREAS.iter().flat_map(|area| &area.routes[1..]);
    let deeper = deeper
        .filter(|route| route.is_offered(audience))
        .map(|route| MenuItem::action(route.title(), GoTo(*route)));
    vec![
        Menu::new(text::APP_NAME).items([MenuItem::action(text::QUIT, Quit)]),
        Menu::new(text::GO_MENU).items(
            [
                MenuItem::action(text::BACK, GoBack).disabled(!back),
                MenuItem::action(text::FORWARD, GoForward).disabled(!forward),
                MenuItem::separator(),
            ]
            .into_iter()
            .chain(main)
            .chain([MenuItem::separator()])
            .chain(deeper),
        ),
        Menu::new(text::VIEW_MENU).items([
            MenuItem::action(text::frame::FIND, FindOrDo),
            MenuItem::separator(),
            MenuItem::action(text::LARGER_TEXT, LargerText),
            MenuItem::action(text::SMALLER_TEXT, SmallerText),
            MenuItem::action(text::USUAL_TEXT, UsualText),
        ]),
    ]
}

pub struct Shell {
    session: Entity<Session>,
    screens: Screens,
    menus: Entity<AppMenus>,
    history: History,
    back: FocusHandle,
    forward: FocusHandle,
    content: FocusHandle,
    rocket: FocusHandle,
    cluster: FocusHandle,
    person_menu: FocusHandle,
    project_menu: FocusHandle,
    project_places: [FocusHandle; 4],
    find_button: FocusHandle,
    frame_menu: Option<Entity<kit::menu::FrameMenu>>,
    frame_menu_from: Option<FocusHandle>,
    menu_refresh: Option<Subscription>,
    find_volume: Option<Subscription>,
    find_cache: Option<find::FindCache>,
    /// One for each place in the side bar.
    places: Vec<FocusHandle>,
    /// One for each screen that a tab leads to, in the order of the places.
    tabs: Vec<FocusHandle>,
    /// Whether the next sign-in leads from the Connection screen to where the
    /// person works. A connection that comes back does not move them.
    leads_home: bool,
    /// Whom the bars and the menu are for. While nobody is signed in they
    /// offer everything, and no screen shows anything.
    audience: Audience,
    /// Whether `audience` is an answer and not what holds until there is one.
    settled: bool,
    /// Whether a sign-in leads anywhere.
    follows: bool,
    /// The account that `audience` belongs to. It stays while the connection is
    /// lost, which comes back for the same person.
    account: Option<Id>,
    /// Who was signed in last, also once they are signed out.
    person: Option<Id>,
    /// Whether the projects have said before what this account may do.
    heard: bool,
    /// Whether the person is on the dashboard only because what they may do
    /// could not be read. Once it is, they go to where they work.
    waits: bool,
    /// What the projects show, which tells whom the window is for when the
    /// account does not.
    apps: Option<(Entity<Live<Vec<ProjectApps>>>, Subscription)>,
    /// Until it is known whether the project that opened at the start may still
    /// be opened.
    restored: Option<Subscription>,
    _announced: Subscription,
    _appearance: Subscription,
    _focus: Subscription,
    _session: Subscription,
}

impl Shell {
    /// The window as the application opens it: on the Connection screen until
    /// someone is signed in, then where they work.
    pub fn build(window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self::new(true, window, cx))
    }

    /// The window on the Connection screen, which a sign-in does not leave.
    pub fn build_on_connection(window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self::new(false, window, cx))
    }

    fn new(home: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        if home {
            session.update(cx, |session, _| session.follow_places());
        }
        let observing = cx.observe_in(&session, window, |shell, _, window, cx| {
            shell.follow_audience(window, cx);
        });
        let content = cx.focus_handle();
        // Keys reach the window's actions only while something has focus.
        window.focus(&content, cx);
        let shell = cx.entity().downgrade();
        let navigate: crate::screens::Navigate = Rc::new(move |route, window, cx| {
            let _ = shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
        });
        let mut this = Self {
            session,
            menus: cx.new(AppMenus::new),
            screens: Screens::new(navigate, window, cx),
            history: History::new(Route::Connection),
            back: cx.focus_handle(),
            forward: cx.focus_handle(),
            content,
            rocket: cx.focus_handle(),
            cluster: cx.focus_handle(),
            person_menu: cx.focus_handle(),
            project_menu: cx.focus_handle(),
            project_places: std::array::from_fn(|_| cx.focus_handle()),
            find_button: cx.focus_handle(),
            frame_menu: None,
            frame_menu_from: None,
            menu_refresh: None,
            find_volume: None,
            find_cache: None,
            places: AREAS.iter().map(|_| cx.focus_handle()).collect(),
            tabs: Route::all().map(|_| cx.focus_handle()).collect(),
            leads_home: home,
            audience: Audience::Operators,
            settled: true,
            follows: home,
            account: None,
            person: None,
            heard: false,
            waits: false,
            apps: None,
            restored: None,
            _announced: cx.observe_global::<kit::Announced>(|_, cx| cx.notify()),
            _appearance: kit::theme::follow_system(window, cx),
            // What had the focus can go away, such as the button that opened
            // another screen. Without a focus no key would reach the window.
            _focus: cx.on_focus_lost(window, |shell, window, cx| {
                let nearest = window.focus_lost_restore_target(cx);
                window.focus(nearest.as_ref().unwrap_or(&shell.content), cx);
            }),
            _session: observing,
        };
        #[cfg(target_arch = "wasm32")]
        if home {
            let mut changes = crate::address::changes();
            cx.spawn_in(window, async move |shell, cx| {
                while changes.recv().await.is_some() {
                    let _ = shell.update_in(cx, |shell, window, cx| {
                        shell.follow_address(window, cx);
                    });
                }
            })
            .detach();
        }
        this.follow_audience(window, cx);
        this.show_menus(cx);
        this
    }

    /// Offers the person the screens that are for them. Someone who signs in
    /// is a member until their account or a project says otherwise. The same
    /// person who comes back keeps what they had until then, and nobody is
    /// moved while it is not known.
    fn follow_audience(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let menus_before = self.menus_now();
        let session = self.session.read(cx);
        let waiting = session.is_reconnecting() || *session.state() == State::Connecting;
        if waiting && self.account.is_some() {
            cx.notify();
            return;
        }
        let account = session.state().me().map(|me| me.account.id);
        let arrived = account != std::mem::replace(&mut self.account, account);
        self.heard &= !arrived;
        let before = self.person;
        self.person = account.or(before);
        let someone_else = before.is_some() && before != self.person;
        let known = match session.state().me() {
            None => Some(Audience::Operators),
            // Nobody has a role in a project without one in its organisation.
            Some(me) if me.memberships.is_empty() && !me.account.operator => {
                Some(Audience::Members)
            }
            Some(me) => apps::runs(me),
        };
        let audience = if let Some(audience) = known {
            self.apps = None;
            self.settled = true;
            audience
        } else {
            let (live, _) = self.apps.get_or_insert_with(|| {
                let live = api::shown_apps(cx);
                let observing = cx.observe_in(&live, window, |shell, _, window, cx| {
                    shell.follow_audience(window, cx);
                });
                (live, observing)
            });
            let state = live.read(cx).state();
            // Only a cluster from before the dashboard has none of it. It cannot
            // say who only uses apps, so everyone keeps the screens of then. Once
            // it answered, a refusal means that something of the person is gone.
            let unheard = live.read(cx).refused() && !self.heard;
            self.heard |= state.has_answered();
            self.settled = state.has_answered() || live.read(cx).refused();
            match state {
                LiveState::Loaded(projects) => apps::audience(projects),
                LiveState::Empty => Audience::Members,
                _ if unheard => Audience::Builders,
                // A read that fails takes no screen away.
                _ if arrived => Audience::Members,
                _ => self.audience,
            }
        };
        if audience != std::mem::replace(&mut self.audience, audience) {
            cx.set_menus(menus(audience, true, true));
        }
        if self.follows {
            self.follow_sign_in(window, cx);
        }
        // Nothing that they may not see stays on screen or behind Back. It waits
        // for an answer, unless it was someone else who went there.
        let may_visit = |route| audience.may_visit(route);
        if (self.settled || someone_else) && self.history.retain(may_visit, Route::Dashboard) {
            self.waits = !self.settled;
            self.moved(true, window, cx);
        }
        let back = self.back.is_focused(window) && !self.history.can_go_back();
        let forward = self.forward.is_focused(window) && !self.history.can_go_forward();
        if back || forward || self.on_hidden_place(window) {
            window.focus(&self.content, cx);
        }
        // Showing them closes one that is open.
        if menus_before != self.menus_now() {
            self.show_menus(cx);
        }
        cx.notify();
    }

    /// What the menus are made of: whom they are for, and whether there is a
    /// screen to go back or forward to.
    fn menus_now(&self) -> (Audience, bool, bool) {
        let history = &self.history;
        (
            self.audience,
            history.can_go_back(),
            history.can_go_forward(),
        )
    }

    /// Shows the menus of the window as they are now.
    fn show_menus(&self, cx: &mut Context<Self>) {
        let (audience, back, forward) = self.menus_now();
        let menus = menus(audience, back, forward);
        self.menus.update(cx, |bar, cx| bar.show(menus, cx));
    }

    /// Goes from the Connection screen to where the person left off, once each
    /// time they sign in and it is known whom the window is for. Someone who went
    /// elsewhere meanwhile stays there.
    fn follow_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        // The Connection screen shows the ID of an account just set up, which
        // the person needs to sign in again.
        let stays = session.new_account().is_some();
        let start = match session.state() {
            State::SignedIn(_) if !self.settled => {
                let apps = self.apps.as_ref();
                let failed = apps.is_some_and(|(apps, _)| {
                    let state = apps.read(cx).state();
                    matches!(state, LiveState::Failed(_))
                });
                if failed && self.leads_home && !stays && self.route() == Route::Connection {
                    // The dashboard says what went wrong and tries again.
                    self.waits = true;
                    self.history = History::new(Route::Dashboard);
                    self.show_menus(cx);
                    window.focus(&self.content, cx);
                }
                return;
            }
            State::SignedIn(me) => {
                #[cfg(not(target_arch = "wasm32"))]
                let left = session.last_place();
                // A link or a reload says where to go.
                #[cfg(target_arch = "wasm32")]
                let left = crate::address::current()
                    .filter(|route| *route != Route::Connection)
                    .or_else(|| session.last_place());
                Route::start(me, self.audience, left)
            }
            State::SignedOut(_) | State::Expired => {
                self.leads_home = true;
                self.waits = false;
                return;
            }
            State::Connecting | State::ConnectionLost(_) => return,
        };
        let waits = std::mem::take(&mut self.waits) && self.route() == Route::Dashboard;
        let from_here = waits || self.route() == Route::Connection;
        if std::mem::take(&mut self.leads_home) && !stays && from_here {
            // Back leads from a project to all of them, but not to a form that is
            // no longer there.
            self.history = History::new(start.parent());
            self.history.visit(start);
            #[cfg(target_arch = "wasm32")]
            // A link opens without the screen above it, which Back leads to.
            if crate::address::current() != Some(start) || !crate::address::has_before() {
                crate::address::replace(start.parent());
                crate::address::visit(start);
            }
            self.show_menus(cx);
            window.focus(&self.content, cx);
            if let Route::ProjectCanvas(organisation, project) = start {
                let canvas = self.screens.open_canvas(organisation, project, cx);
                let restored = cx.observe_in(&canvas, window, move |shell, canvas, window, cx| {
                    let Some(can_restore) = canvas.read(cx).can_restore(cx) else {
                        return;
                    };
                    shell.restored = None;
                    if !can_restore && shell.route() == start {
                        let destination = if canvas.read(cx).project_gone(cx) {
                            Route::Projects
                        } else {
                            Route::Dashboard
                        };
                        shell.leave_restored(destination, window, cx);
                    }
                });
                self.restored = Some(restored);
            }
        }
    }

    /// Goes to all projects instead of one that is gone, or that the person may
    /// no longer look into. Back does not lead there.
    fn leave_restored(&mut self, destination: Route, window: &mut Window, cx: &mut Context<Self>) {
        self.history = History::new(destination);
        #[cfg(target_arch = "wasm32")]
        crate::address::replace(destination);
        self.moved(true, window, cx);
    }

    /// The current screen.
    pub fn route(&self) -> Route {
        self.history.current()
    }

    fn watch_scope(&self, cx: &App) -> Option<Scope> {
        let session = self.session.read(cx);
        let me = session.state().me()?;
        let choice = ProjectChoice::existing(cx).map(|choice| choice.read(cx));
        let organisation = choice
            .and_then(ProjectChoice::organisation)
            .or_else(|| me.memberships.first().map(|member| member.organisation_id));
        Some(match self.route() {
            Route::Organisation(organisation) => Scope::Organisation(organisation),
            Route::Services
            | Route::VirtualMachines
            | Route::Queue
            | Route::Routes
            | Route::Databases => match choice.and_then(ProjectChoice::chosen) {
                Some((organisation, project)) => Scope::Project(organisation, project),
                None => Scope::Organisation(organisation?),
            },
            Route::Projects => Scope::Organisation(organisation?),
            route => match route.project_scope() {
                Some((organisation, project)) => Scope::Project(organisation, project),
                None if me.account.operator => Scope::Installation,
                None => Scope::Organisation(organisation?),
            },
        })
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
        let route = route.canonical();
        if !self.audience.may_visit(route) {
            return;
        }
        let moved = self.history.visit(route);
        self.moved(moved, window, cx);
    }

    /// Goes where the browser went. A dialog stays open over its own screen.
    #[cfg(target_arch = "wasm32")]
    fn follow_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Nobody is signed in yet, or still. The address waits for them.
        if self.session.read(cx).state().me().is_none() {
            return;
        }
        let route = crate::address::current().filter(|route| self.audience.may_visit(*route));
        match route {
            Some(route) if !kit::has_dialog(window, cx) => {
                let moved = self.history.arrive(route);
                self.moved(moved, window, cx);
            }
            _ => crate::address::visit(self.route()),
        }
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The browser goes back, and the screen follows its address.
        #[cfg(target_arch = "wasm32")]
        if self.history.can_go_back() && self.session.read(cx).state().me().is_some() {
            crate::address::back();
            return;
        }
        let moved = self.history.back();
        self.moved(moved, window, cx);
    }

    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_arch = "wasm32")]
        if self.history.can_go_forward() && self.session.read(cx).state().me().is_some() {
            crate::address::forward();
            return;
        }
        let moved = self.history.forward();
        self.moved(moved, window, cx);
    }

    fn moved(&mut self, moved: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !moved {
            return;
        }
        // The workload screens open on the project someone came from, each
        // time they come from it.
        if let Some((organisation, project)) = self.route().project_scope() {
            ProjectChoice::shared(cx).update(cx, |choice, cx| {
                choice.choose_organisation(organisation, cx);
                choice.choose_project(project, cx);
            });
        }
        #[cfg(target_arch = "wasm32")]
        crate::address::visit(self.route());
        self.find_volume = None;
        self.frame_menu = None;
        self.menu_refresh = None;
        self.screens.reopened(self.route(), cx);
        self.screens.left_for(self.route(), cx);
        // Where they work is not where they are only for now.
        if self.settled {
            self.session.read(cx).keep_place(self.route());
        }
        // A button at the end of the history is disabled and cannot keep the
        // focus. The other one leads back, so it takes over.
        if self.back.is_focused(window) && !self.history.can_go_back() {
            window.focus(&self.forward, cx);
        } else if self.forward.is_focused(window) && !self.history.can_go_forward() {
            window.focus(&self.back, cx);
        }
        // Keys reach the window's actions only while something has the focus.
        // What had it on the last screen is gone, and so may be its tab or place.
        if !self.keeps_focus(window) {
            window.focus(&self.content, cx);
        }
        self.show_menus(cx);
        cx.notify();
    }

    /// Whether the focus is on something that is still there on this screen.
    fn keeps_focus(&self, window: &Window) -> bool {
        let mut bars = [&self.back, &self.forward, &self.find_button]
            .into_iter()
            .chain(&self.places)
            .chain(&self.tabs)
            .chain(&self.project_places);
        bars.any(|focus| focus.is_focused(window)) && !self.on_hidden_place(window)
    }

    /// Whether a place or a tab that the bars do not show has the focus.
    fn on_hidden_place(&self, window: &Window) -> bool {
        let shown = self.tab_routes();
        let mut tabs = Route::all().zip(&self.tabs);
        let mut places = AREAS.iter().zip(&self.places);
        (self.route().project_scope().is_none()
            && self
                .project_places
                .iter()
                .any(|focus| focus.is_focused(window)))
            || tabs.any(|(tab, focus)| focus.is_focused(window) && !shown.contains(&tab))
            || places.any(|(area, focus)| {
                focus.is_focused(window)
                    && (self.route().project_scope().is_some() || self.place_route(area).is_none())
            })
    }

    /// Where a place in the side bar leads. A place that this person is not
    /// offered is left out, except while they are in it.
    fn place_route(&self, area: &Area) -> Option<Route> {
        let current = self.route();
        let entrance = area.entrance(self.audience);
        entrance.or_else(|| (area == current.area()).then_some(current))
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

    fn navigation(
        &self,
        narrow: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let route = self.route();
        let places = if let Some((organisation, project)) = route.project_scope() {
            let canvas = Route::ProjectCanvas(organisation, project);
            let settings = Route::Project(organisation, project);
            let charts = Route::ProjectCharts(organisation, project);
            let logs = Route::ProjectLogs(organisation, project);
            [
                (canvas, Symbol::Canvas, text::frame::CANVAS),
                (charts, Symbol::Charts, text::frame::CHARTS),
                (logs, Symbol::Logs, text::frame::LOGS),
                (settings, Symbol::Settings, settings.title()),
            ]
            .into_iter()
            .zip(&self.project_places)
            .filter(|((route, _, _), _)| self.audience.may_visit(*route))
            .map(|((target, symbol, title), focus)| {
                self.place(title, Some(symbol), target, target == route, focus, cx)
            })
            .collect()
        } else {
            AREAS
                .iter()
                .zip(&self.places)
                .filter(|(area, _)| area.in_side_bar(self.audience))
                .filter_map(|(area, focus)| {
                    let entrance = self.place_route(area)?;
                    Some(self.place(
                        area.title,
                        Some(symbol(area)),
                        entrance,
                        area == route.area() && (!route.is_personal() || entrance == route),
                        focus,
                        cx,
                    ))
                })
                .collect()
        };
        let cluster = route
            .project_scope()
            .is_none()
            .then(|| self.cluster(narrow, window, cx).into_any_element());
        let account = self.person_button(narrow, window, cx).into_any_element();
        bars::side_bar(
            text::NAVIGATION,
            places,
            cluster,
            account,
            narrow,
            window,
            cx,
        )
    }

    /// The screens beside this one in its place. A screen of one thing has
    /// none: Back leads from it to where it was opened.
    fn tab_routes(&self) -> Vec<Route> {
        let current = self.route();
        let routes = current.area().routes;
        if current.project_scope().is_some() || !routes.contains(&current) {
            return Vec::new();
        }
        // The current screen keeps its tab, so it is clear where one is.
        let offered = |route: &Route| *route == current || route.is_offered(self.audience);
        let shown: Vec<_> = routes.iter().copied().filter(offered).collect();
        if shown.len() > 1 {
            shown
        } else {
            Vec::new()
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
        if matches!(route, Route::Project(..)) {
            return route.title().into();
        }
        self.screens
            .name(route, cx)
            .unwrap_or_else(|| route.title().into())
    }

    fn connection_mark(&self, cx: &App) -> (Tone, &'static str) {
        use text::frame;
        match self.session.read(cx).state() {
            State::SignedIn(_) => (Tone::Active, frame::CONNECTED),
            State::Connecting => (Tone::Busy, text::CONNECTING),
            State::SignedOut(_) => (Tone::Idle, frame::SIGNED_OUT),
            State::Expired => (Tone::Warning, frame::SESSION_ENDED),
            State::ConnectionLost(_) => (Tone::Danger, frame::CONNECTION_LOST),
        }
    }

    fn session_status(&self, cx: &App) -> String {
        let session = self.session.read(cx);
        text::session_status(session.state(), session.profile())
    }

    fn top_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = bars::narrow_bar(window, cx);
        let may_choose_projects = self.audience.may_visit(Route::Projects);
        let destination = if !may_choose_projects {
            Route::Dashboard
        } else {
            Route::Projects
        };
        let name = if destination == Route::Projects {
            text::frame::ALL_PROJECTS
        } else {
            destination.title()
        };
        let (tone, status) = self.connection_mark(cx);
        let shows_status = self.route().project_scope().is_some() && tone != Tone::Active;
        let rocket = bars::rocket_button(
            name,
            shows_status.then_some((tone, status)),
            &self.rocket,
            window,
            cx.listener(move |shell, _, window, cx| shell.go_to(destination, window, cx)),
            cx,
        );
        let back = bars::history_button(
            "back",
            (Icon::ChevronLeft, text::BACK),
            self.history.can_go_back(),
            &self.back,
            window,
            cx.listener(|shell, _, window, cx| shell.go_back(window, cx)),
            cx,
        );
        let forward = bars::history_button(
            "forward",
            (Icon::ChevronRight, text::FORWARD),
            self.history.can_go_forward(),
            &self.forward,
            window,
            cx.listener(|shell, _, window, cx| shell.go_forward(window, cx)),
            cx,
        );
        let project = self.route().project_scope().map(|(organisation, project)| {
            self.project_button(organisation, project, window, cx)
                .into_any_element()
        });
        let find = bars::find_button(
            compact,
            &self.find_button,
            window,
            cx.listener(|shell, _, window, cx| {
                window.focus(&shell.find_button, cx);
                shell.open_find(window, cx);
            }),
            cx,
        );

        bars::top_bar(
            rocket.into_any_element(),
            project,
            vec![back.into_any_element(), forward.into_any_element()],
            bars::reveal_control(find).into_any_element(),
            cx,
        )
    }

    fn screen(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let route = self.route();
        // The screen is made first: the bar above it shows its name.
        let content = self.content(route, window, cx);
        let service_logs = self.screens.showing_service_logs(route, cx);
        let service_settings = self.screens.showing_service_settings(route, cx);
        // A service has its own heading and fills the frame on every tab.
        let service_page = matches!(route, Route::Service(..)) && !self.lacks(route, cx);
        let small_height = kit::is_low(window, cx);
        let service_owns_scroll =
            service_logs || service_settings || (service_page && !small_height);
        let low = small_height
            && !matches!(
                route,
                Route::Project(..) | Route::ProjectLogs(..) | Route::ProjectCharts(..)
            );
        let in_project = route.project_scope().is_some();
        // A canvas reaches the edges and moves by itself. The form keeps its
        // buttons in sight below what moves. The map and the panel beside it
        // each scroll by themselves.
        let scrolls = !service_owns_scroll
            && !matches!(
                route,
                Route::ProjectCanvas(..)
                    | Route::Project(..)
                    | Route::ProjectLogs(..)
                    | Route::NewService(..)
                    | Route::Nodes
                    | Route::Node(_)
            );
        let is_canvas = matches!(route, Route::ProjectCanvas(..));
        let compact_heading = matches!(route, Route::ProjectLogs(..)) && small_height;
        let heading = (!is_canvas && !service_page).then(|| {
            let detail = self.screens.detail_heading(route, cx);
            bars::screen_heading(
                route
                    .project_view_title()
                    .map_or_else(|| self.title(cx), str::to_owned),
                self.screens.place(route, cx),
                if service_logs {
                    (None, None)
                } else {
                    (
                        self.screens.tools(route, cx),
                        self.screens.main_action(route, cx),
                    )
                },
                (!compact_heading).then(|| self.tabs(window, cx)).flatten(),
                in_project,
                if compact_heading {
                    bars::HeadingSpace::Line
                } else if small_height {
                    bars::HeadingSpace::Low
                } else {
                    bars::HeadingSpace::Usual
                },
                detail,
            )
        });
        let around = div()
            .id("content")
            .test_support()
            .role(Role::ScrollView)
            .aria_label(route.title())
            // Below the bars, so the first stop for Tab is on the screen.
            .track_focus(&self.content)
            .flex()
            .flex_col();
        let place = SharedString::from(format!("{route:?}"));
        let inset = |content| {
            if matches!(route, Route::ProjectCharts(..)) {
                bars::chart_inset(content)
            } else if service_page {
                div().child(content)
            } else {
                bars::screen_inset(content, in_project)
            }
        };
        let screen = if low && !service_owns_scroll && !is_canvas {
            // No bar stays in its place. A screen that scrolls by itself keeps
            // most of the window, which the keyboard brings into view.
            let around = around.child(match route {
                _ if scrolls => inset(content),
                Route::NewService(..) => div().child(content),
                _ => div().h(kit::height(window, cx) * 0.75).child(content),
            });
            div()
                .flex()
                .flex_col()
                .children(heading)
                .child(around)
                .into_any_element()
        } else {
            let around = around.flex_1().min_h_0().map(|this| {
                if scrolls {
                    this.child(kit::scrolling(place, inset(content)))
                } else {
                    this.child(content)
                }
            });
            let whole = div().flex().flex_col().flex_1().min_h_0();
            whole.children(heading).child(around).into_any_element()
        };
        div()
            .id("main")
            .test_support()
            .role(Role::Main)
            .aria_label(route.title())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(!low || service_owns_scroll || is_canvas, |main| {
                main.h_full()
            })
            .flex()
            .flex_col()
            .child(screen)
            .child(kit::announcement("screen", route.title()))
            .child(kit::announcement("session-said", self.session_status(cx)))
            .child(kit::announced(cx))
    }
}

impl Shell {
    /// Whether the cluster is too old for this screen.
    fn lacks(&self, route: Route, cx: &App) -> bool {
        let session = self.session.read(cx);
        session
            .compatibility()
            .is_some_and(|found| found.lacks(route))
    }

    /// What the current screen shows below its title.
    fn content(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        if let Some(found) = session.compatibility().filter(|found| found.lacks(route)) {
            let texts = text::compatibility::missing_screen(route, found);
            return kit::paragraphs("missing-screen", texts, cx).into_any_element();
        }
        self.screens.content(route, window, cx)
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity_id();
        let scope = self.watch_scope(cx);
        let route = self.route();
        let draw = || self.render_shell(window, cx).into_any_element();
        match route {
            Route::Home | Route::Projects | Route::ClusterSummary => {
                displayed::overview(owner, scope, draw)
            }
            Route::Nodes => displayed::map(owner, scope, draw),
            _ => displayed::surface(owner, scope, draw),
        }
    }
}

impl Shell {
    fn render_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The visible places and menus rely on the project roles when the
        // account itself does not say which screens it may use.
        if let Some((apps, _)) = &self.apps {
            apps.read(cx).displayed();
        }
        let screen = self.screen(window, cx).into_any_element();
        let top = self.top_bar(window, cx);
        let narrow = self.route().project_scope().is_some() || bars::narrow_bar(window, cx);
        let small_height = kit::is_low(window, cx);
        let compact_logs = small_height && self.screens.showing_service_logs(self.route(), cx);
        // Project settings, logs and charts keep their scrolling inside the frame.
        let low = small_height
            && !compact_logs
            && !self.screens.showing_service_settings(self.route(), cx)
            && !matches!(
                self.route(),
                Route::Project(..)
                    | Route::ProjectLogs(..)
                    | Route::ProjectCharts(..)
                    | Route::ProjectCanvas(..)
            );
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .when(low, |body| body.flex_none().min_h(kit::height(window, cx)))
            .pr(bars::INSET)
            .child(self.navigation(narrow, window, cx))
            .child(bars::frame(screen, !compact_logs, cx));
        let surround = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .bg(bars::chrome(cx));
        let surround = if low {
            surround.child(kit::scrolling("whole-frame", div().child(top).child(body)))
        } else {
            surround.child(top).child(body)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .key_context(CONTEXT)
            .on_action(cx.listener(|shell, GoTo(route), window, cx| {
                // The key of a place opens it where its button does, and does
                // nothing where there is no button.
                let area = route.area();
                let route = if *route == area.main() {
                    shell.place_route(area)
                } else {
                    Some(*route)
                };
                if let Some(route) = route {
                    shell.go_to(route, window, cx);
                }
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
            .when(AppMenus::is_shown(window), |this| {
                this.on_action(cx.listener(|shell, _: &OpenMenus, window, cx| {
                    shell.menus.update(cx, |menus, cx| menus.focus(window, cx));
                }))
                .child(self.menus.clone())
            })
            .on_action(cx.listener(|shell, _: &FindOrDo, window, cx| shell.open_find(window, cx)))
            .child(surround)
            .children(self.frame_menu.clone())
    }
}

fn symbol(area: &Area) -> Symbol {
    match area.main() {
        Route::Nodes => Symbol::Cluster,
        Route::Databases => Symbol::Storage,
        Route::Dashboard => Symbol::Apps,
        Route::Placement => Symbol::Charts,
        Route::Organisations => Symbol::People,
        Route::Settings => Symbol::Settings,
        _ => Symbol::Projects,
    }
}
