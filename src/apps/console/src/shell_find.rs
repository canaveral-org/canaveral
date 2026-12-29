//! Finds the screens and things that the current session can use.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, time::Duration};

use canaveral_sdk::types::{
    DatabaseResource, Id, Node, OrganisationListItem, Project, VmResource, VolumeResource,
};
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    Render, ScrollHandle, Styled as _, Subscription, Task, WeakEntity, Window,
};

use super::{api, apps, kit, step_text, Audience, Live, LiveState, Route, Shell, State};
use crate::{
    kit::search::{SearchField, SearchKey},
    model::{
        apps::ProjectApps,
        databases::ServiceName,
        find::Query,
        text::{self, frame as words},
    },
    project_canvas::map::Thing,
};

const QUIET: Duration = Duration::from_millis(240);

impl Shell {
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if kit::has_dialog(window, cx) {
            return;
        }
        if self.frame_menu.take().is_some() {
            self.project_choices = None;
            window.focus(&self.find_button, cx);
        }
        let shell = cx.weak_entity();
        let find = cx.new(|cx| Find::new(shell, self.audience, window, cx));
        kit::open_dialog(words::FIND, find.into(), true, window, cx);
        cx.notify();
    }

    fn perform_find(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Route(route) => self.go_to(route, window, cx),
            Target::Volume(organisation, project, volume) => {
                let route = Route::ProjectCanvas(organisation, project);
                self.go_to(route, window, cx);
                let canvas = self.screens.open_canvas(organisation, project, cx);
                if canvas.read(cx).view().is_some() {
                    canvas.update(cx, |canvas, cx| canvas.select(Thing::Volume(volume), cx));
                } else {
                    self.find_volume = Some(cx.observe_in(
                        &canvas,
                        window,
                        move |shell, canvas, window, cx| {
                            if shell.route() != route
                                || shell.session.read(cx).state().me().is_none()
                            {
                                shell.find_volume = None;
                                return;
                            }
                            let shell = cx.weak_entity();
                            window.on_next_frame(move |_, cx| {
                                let _ = shell.update(cx, |shell, cx| {
                                    if shell.route() == route && canvas.read(cx).view().is_some() {
                                        shell.find_volume = None;
                                        canvas.update(cx, |canvas, cx| {
                                            canvas.select(Thing::Volume(volume), cx)
                                        });
                                    }
                                });
                            });
                        },
                    ));
                }
            }
            Target::App(url) => {
                if let Some(url) = url {
                    cx.open_url(&url);
                } else {
                    self.go_to(Route::Dashboard, window, cx);
                }
            }
            Target::Text(larger) => step_text(larger, cx),
            Target::UsualText => super::set_text(100, cx),
            Target::SignOut => self.sign_out(window, cx),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Route(Route),
    Volume(Id, Id, Id),
    App(Option<String>),
    Text(bool),
    UsualText,
    SignOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResultRow {
    name: String,
    detail: String,
    target: Target,
}

impl ResultRow {
    fn new(name: impl Into<String>, detail: impl Into<String>, target: Target) -> Self {
        Self {
            name: name.into(),
            detail: detail.into(),
            target,
        }
    }
}

type Remembered<T> = Rc<RefCell<Option<(u64, Rc<[T]>)>>>;

struct Read<T: 'static> {
    live: Entity<Live<Vec<T>>>,
    known: Remembered<T>,
    _subscription: Subscription,
}

impl<T: Clone + Send + 'static> Read<T> {
    fn new(live: Entity<Live<Vec<T>>>, cx: &mut Context<Find>) -> Self {
        let known = Rc::new(RefCell::new(None));
        let latest = known.clone();
        let subscription = cx.observe(&live, move |find, live, cx| {
            Self::remember(live.read(cx), &mut latest.borrow_mut(), cx);
            find.refresh(cx);
        });
        Self::remember(live.read(cx), &mut known.borrow_mut(), cx);
        Self {
            live,
            known,
            _subscription: subscription,
        }
    }

    fn remember(live: &Live<Vec<T>>, known: &mut Option<(u64, Rc<[T]>)>, cx: &App) {
        let session = api::Session::global(cx);
        let epoch = session.read(cx).confirmed_sign_in().map(|(_, epoch)| epoch);
        if known.as_ref().is_some_and(|(kept, _)| Some(*kept) != epoch) || live.refused() {
            *known = None;
        }
        if let Some((epoch, items)) = epoch.zip(live.state().items()) {
            if live.for_current_session(cx) {
                *known = Some((epoch, items.into()));
            }
        }
    }

    fn items(&self, progress: &mut Progress, cx: &App) -> Rc<[T]> {
        let live = self.live.read(cx);
        match live.state() {
            LiveState::Loading => progress.reading = true,
            LiveState::Failed(_) => progress.failed = true,
            _ => {}
        }
        let session = api::Session::global(cx);
        let epoch = session.read(cx).confirmed_sign_in().map(|(_, epoch)| epoch);
        self.known
            .borrow()
            .as_ref()
            .filter(|(kept, _)| Some(*kept) == epoch && !live.refused())
            .map_or_else(Rc::default, |(_, items)| items.clone())
    }
}

#[derive(Default)]
struct Progress {
    reading: bool,
    failed: bool,
}

struct Workloads {
    services: Read<ServiceName>,
    databases: Read<DatabaseResource>,
    volumes: Read<VolumeResource>,
    vms: Read<VmResource>,
}

impl Workloads {
    fn read(organisation: Id, project: Id, cx: &mut Context<Find>) -> Self {
        Self {
            services: Read::new(api::live::services(organisation, project, cx), cx),
            databases: Read::new(api::live::databases(organisation, project, cx), cx),
            volumes: Read::new(api::live::volumes(organisation, project, cx), cx),
            vms: Read::new(api::live::vms(organisation, project, cx), cx),
        }
    }

    fn append(
        &self,
        (organisation, project): (Id, Id),
        name: &str,
        rows: &mut Vec<ResultRow>,
        progress: &mut Progress,
        cx: &App,
    ) {
        let mut route =
            |label: &str, target| rows.push(ResultRow::new(label, name, Target::Route(target)));
        for item in self.services.items(progress, cx).iter() {
            route(&item.name, Route::Service(organisation, project, item.id));
        }
        for item in self.databases.items(progress, cx).iter() {
            route(
                &item.spec.name,
                Route::Database(organisation, project, item.id),
            );
        }
        for item in self.vms.items(progress, cx).iter() {
            route(&item.spec.name, Route::Vm(organisation, project, item.id));
        }
        for item in self.volumes.items(progress, cx).iter() {
            rows.push(ResultRow::new(
                &item.spec.name,
                name,
                Target::Volume(organisation, project, item.id),
            ));
        }
    }
}

struct Directory {
    organisations: Option<Read<OrganisationListItem>>,
    projects: BTreeMap<Id, Read<Project>>,
    workloads: BTreeMap<(Id, Id), Workloads>,
    nodes: Option<Read<Node>>,
    apps: Read<ProjectApps>,
}

impl Directory {
    fn read(audience: Audience, cx: &mut Context<Find>) -> Self {
        Self {
            organisations: (audience != Audience::Members)
                .then(|| Read::new(api::live::organisations(cx), cx)),
            projects: BTreeMap::new(),
            workloads: BTreeMap::new(),
            nodes: (audience == Audience::Operators).then(|| Read::new(api::live::nodes(cx), cx)),
            apps: Read::new(api::shown_apps(cx), cx),
        }
    }

    fn expand(&mut self, cx: &mut Context<Find>) {
        let mut progress = Progress::default();
        let organisations: Vec<_> = self
            .organisations
            .iter()
            .flat_map(|read| {
                read.items(&mut progress, cx)
                    .iter()
                    .map(|item| item.id)
                    .collect::<Vec<_>>()
            })
            .collect();
        self.projects
            .retain(|organisation, _| organisations.contains(organisation));
        for organisation in organisations {
            self.projects
                .entry(organisation)
                .or_insert_with(|| Read::new(api::live::projects(organisation, cx), cx));
        }
        let projects: Vec<_> = self
            .projects
            .iter()
            .flat_map(|(&organisation, read)| {
                read.items(&mut progress, cx)
                    .iter()
                    .map(move |item| (organisation, item.id))
                    .collect::<Vec<_>>()
            })
            .collect();
        self.workloads
            .retain(|project, _| projects.contains(project));
        for (organisation, project) in projects {
            self.workloads
                .entry((organisation, project))
                .or_insert_with(|| Workloads::read(organisation, project, cx));
        }
    }

    fn rows(&self, cx: &App) -> (Vec<ResultRow>, Progress) {
        let mut progress = Progress::default();
        let mut rows = Vec::new();
        if let Some(read) = &self.organisations {
            // Include the first read in the status even before there are projects.
            read.items(&mut progress, cx);
        }
        for (&organisation, read) in &self.projects {
            for project in read.items(&mut progress, cx).iter() {
                rows.push(ResultRow::new(
                    &project.name,
                    "",
                    Target::Route(Route::ProjectCanvas(organisation, project.id)),
                ));
                if let Some(workloads) = self.workloads.get(&(organisation, project.id)) {
                    workloads.append(
                        (organisation, project.id),
                        &project.name,
                        &mut rows,
                        &mut progress,
                        cx,
                    );
                }
            }
        }
        if let Some(nodes) = &self.nodes {
            for node in nodes.items(&mut progress, cx).iter() {
                rows.push(ResultRow::new(
                    &node.name,
                    "",
                    Target::Route(Route::Node(node.id)),
                ));
            }
        }
        for project in self.apps.items(&mut progress, cx).iter() {
            for app in &project.apps.items {
                let url = match apps::opening(app) {
                    apps::Opening::Address(url) => Some(url.to_owned()),
                    _ => None,
                };
                rows.push(ResultRow::new(&app.name, &project.name, Target::App(url)));
            }
        }
        rows.sort_by(|a, b| (&a.name, &a.detail).cmp(&(&b.name, &b.detail)));
        (rows, progress)
    }
}

struct Find {
    shell: WeakEntity<Shell>,
    field: SearchField,
    directory: Option<Directory>,
    audience: Audience,
    account: Option<(Id, u64)>,
    first: bool,
    selected: Option<ResultRow>,
    scroll: ScrollHandle,
    said: String,
    pause: Option<Task<()>>,
    _session: Subscription,
}

impl Find {
    fn new(
        shell: WeakEntity<Shell>,
        audience: Audience,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = api::Session::global(cx);
        let subscription = cx.observe(&session, |find, _, cx| find.refresh(cx));
        let mut find = Self {
            shell,
            field: SearchField::new(words::FIND, words::FIND_HINT, Self::changed, window, cx),
            directory: None,
            audience,
            account: session.read(cx).confirmed_sign_in(),
            first: true,
            selected: None,
            scroll: ScrollHandle::new(),
            said: String::new(),
            pause: None,
            _session: subscription,
        };
        find.read(cx);
        find
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let session = api::Session::global(cx);
        let session = session.read(cx);
        let account = session.confirmed_sign_in();
        let audience = self
            .shell
            .upgrade()
            .map_or(Audience::Members, |shell| shell.read(cx).audience);
        if self.account != account || self.audience != audience {
            self.directory = None;
            self.selected = None;
            self.account = account;
            self.audience = audience;
        }
        self.read(cx);
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        if api::Session::global(cx).read(cx).epoch().is_some() {
            let audience = self.audience;
            self.directory
                .get_or_insert_with(|| Directory::read(audience, cx))
                .expand(cx);
        }
        self.announce_soon(cx);
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.scroll.scroll_to_item(0);
        self.said.clear();
        self.announce_soon(cx);
        cx.notify();
    }

    fn announce_soon(&mut self, cx: &mut Context<Self>) {
        self.pause = Some(cx.spawn(async move |find, cx| {
            cx.background_executor().timer(QUIET).await;
            let _ = find.update(cx, |find, cx| {
                let (things, actions, _) = find.matches(cx);
                let said = words::results(things.len() + actions.len());
                if said != find.said {
                    find.said = said;
                    cx.notify();
                }
            });
        }));
    }

    fn actions(&self, cx: &App) -> Vec<ResultRow> {
        let mut actions: Vec<_> = Route::all()
            .filter(|route| route.is_offered(self.audience))
            .map(|route| ResultRow::new(route.title(), "", Target::Route(route)))
            .collect();
        let can_sign_out = {
            let session = api::Session::global(cx);
            let session = session.read(cx);
            matches!(session.state(), State::SignedIn(_)) && !session.attempt().is_sending()
        };
        if can_sign_out {
            actions.push(ResultRow::new(text::SIGN_OUT, "", Target::SignOut));
        }
        if kit::text_size::step(true, cx).is_some() {
            actions.push(ResultRow::new(text::LARGER_TEXT, "", Target::Text(true)));
        }
        if kit::text_size::step(false, cx).is_some() {
            actions.push(ResultRow::new(text::SMALLER_TEXT, "", Target::Text(false)));
            actions.push(ResultRow::new(text::USUAL_TEXT, "", Target::UsualText));
        }
        if let Some(directory) = &self.directory {
            let mut progress = Progress::default();
            for project in directory.apps.items(&mut progress, cx).iter() {
                if can_sign_out && !progress.failed && project.apps.manages {
                    let route = Route::NewService(project.organisation, project.project);
                    actions.push(ResultRow::new(
                        route.title(),
                        &project.name,
                        Target::Route(route),
                    ));
                }
            }
        }
        actions
    }

    fn matches(&self, cx: &App) -> (Vec<ResultRow>, Vec<ResultRow>, Progress) {
        let (mut things, mut progress) = self.directory.as_ref().map_or_else(
            || (Vec::new(), Progress::default()),
            |directory| directory.rows(cx),
        );
        let session = api::Session::global(cx);
        if matches!(session.read(cx).state(), State::ConnectionLost(_)) {
            progress.failed = true;
            progress.reading = false;
        }
        let query = Query::new(&self.field.value(cx));
        let matching = |row: &ResultRow| query.matches(&row.name, &row.detail);
        things.retain(matching);
        let mut actions = self.actions(cx);
        actions.retain(matching);
        (things, actions, progress)
    }

    fn key(&mut self, key: SearchKey, window: &mut Window, cx: &mut Context<Self>) {
        if key == SearchKey::Close {
            kit::close_dialog(window, cx);
            return;
        }
        let (things, actions, _) = self.matches(cx);
        let thing_count = things.len();
        let rows: Vec<_> = things.into_iter().chain(actions).collect();
        if rows.is_empty() {
            return;
        }
        let selected = rows
            .iter()
            .position(|row| self.selected.as_ref() == Some(row))
            .unwrap_or(0);
        let selected = match key {
            SearchKey::Next => (selected + 1).min(rows.len() - 1),
            SearchKey::Previous => selected.saturating_sub(1),
            SearchKey::Choose => {
                self.choose(rows[selected].target.clone(), window, cx);
                return;
            }
            SearchKey::Close => unreachable!(),
        };
        self.selected = Some(rows[selected].clone());
        let headers = usize::from(thing_count > 0) + usize::from(selected >= thing_count);
        self.scroll.scroll_to_item(selected + headers);
        cx.notify();
    }

    fn choose(&self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        kit::close_dialog(window, cx);
        let _ = shell.update(cx, |shell, cx| shell.perform_find(target, window, cx));
    }
}

impl Render for Find {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.first) {
            let find = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                let _ = find.update(cx, |find, cx| find.field.focus(window, cx));
            });
        }
        let (things, actions, progress) = self.matches(cx);
        let count = things.len() + actions.len();
        let mut rows: Vec<AnyElement> = Vec::new();
        let selected = things
            .iter()
            .chain(&actions)
            .position(|row| self.selected.as_ref() == Some(row))
            .unwrap_or(0);
        let mut index = 0;
        for (title, items) in [(words::THINGS, things), (words::ACTIONS, actions)] {
            if items.is_empty() {
                continue;
            }
            rows.push(kit::find::group(title).into_any_element());
            for ResultRow {
                name,
                detail,
                target,
            } in items
            {
                let on_click = cx.listener(move |find, _, window, cx| {
                    let (things, actions, _) = find.matches(cx);
                    if things
                        .into_iter()
                        .chain(actions)
                        .any(|row| row.target == target)
                    {
                        find.choose(target.clone(), window, cx);
                    }
                });
                rows.push(
                    kit::find::result(index, name, detail, index == selected, on_click, cx)
                        .into_any_element(),
                );
                index += 1;
            }
        }
        let height =
            (window.viewport_size().height * 0.48).min(px(300. * kit::text_size::scale(cx)));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.field.render(Self::key, cx))
            .children(
                progress
                    .reading
                    .then(|| kit::note("find-reading", vec![words::READING.into()], cx)),
            )
            .children(
                progress
                    .failed
                    .then(|| kit::note("find-incomplete", vec![words::INCOMPLETE.into()], cx)),
            )
            .children(
                (count == 0 && !progress.reading)
                    .then(|| kit::note("find-empty", vec![words::NO_RESULTS.into()], cx)),
            )
            .child(kit::find::results(words::FIND, rows, &self.scroll, height))
            .child(kit::announcement("find-count", self.said.clone()))
    }
}
