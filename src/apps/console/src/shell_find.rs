//! Finds the screens and things that the current session can use.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, time::Duration};

use canaveral_sdk::types::{
    DatabaseResource, Id, Node, OrganisationListItem, Project, ShownApps, VmResource,
    VolumeResource,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    ScrollHandle, Subscription, Task, WeakEntity, Window,
};

use super::{api, apps, kit, step_text, Audience, Live, LiveState, Route, Shell, State};
use crate::{
    api::live::FindReads,
    kit::search::{SearchField, SearchKey},
    model::{
        databases::ServiceName,
        find::Query,
        text::{self, frame as words},
    },
    project_canvas::map::Thing,
};

const CACHE_AGE: Duration = Duration::from_secs(60);
const QUIET: Duration = Duration::from_millis(240);
/// Lists that are older than this can miss what was just made. Before Find says
/// that there is nothing, it reads them again.
const FRESH: Duration = Duration::from_secs(5);

pub(super) struct FindCache {
    started: std::time::Instant,
    index: Entity<SearchIndex>,
    _expiration: Task<()>,
}

impl Shell {
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if kit::has_dialog(window, cx) {
            return;
        }
        if self.frame_menu.take().is_some() {
            self.menu_refresh = None;
            window.focus(&self.find_button, cx);
        }
        let now = cx.background_executor().now();
        let shell = cx.weak_entity();
        let cached = self.find_cache.as_ref().and_then(|cache| {
            (now.duration_since(cache.started) < CACHE_AGE && !cache.index.read(cx).failed)
                .then(|| cache.index.clone())
        });
        let index = cached.unwrap_or_else(|| {
            let index = cx.new(|cx| SearchIndex::new(shell.clone(), self.audience, cx));
            let expiration = cx.spawn(async move |shell, cx| {
                cx.background_executor().timer(CACHE_AGE).await;
                let _ = shell.update(cx, |shell, _| {
                    if shell
                        .find_cache
                        .as_ref()
                        .is_some_and(|cache| cache.started == now)
                    {
                        shell.find_cache = None;
                    }
                });
            });
            self.find_cache = Some(FindCache {
                started: now,
                index: index.clone(),
                _expiration: expiration,
            });
            index
        });
        let find = cx.new(|cx| Find::new(shell, index, window, cx));
        kit::open_dialog(words::FIND, find.into(), true, window, cx);
        cx.notify();
    }

    fn perform_find(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Route(route) => self.go_to(route, window, cx),
            Target::Part(organisation, project, part) => {
                let route = Route::ProjectCanvas(organisation, project);
                self.go_to(route, window, cx);
                let canvas = self.screens.open_canvas(organisation, project, cx);
                if canvas.read(cx).view().is_some() {
                    canvas.update(cx, |canvas, cx| canvas.select(part, cx));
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
                                        canvas.update(cx, |canvas, cx| canvas.select(part, cx));
                                    }
                                });
                            });
                        },
                    ));
                }
            }
            Target::App(_, url) => {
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
    Part(Id, Id, Thing),
    App(Id, Option<String>),
    Text(bool),
    UsualText,
    SignOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResultRow {
    name: String,
    detail: String,
    target: Target,
    area: &'static str,
    words: &'static str,
}

type ResultGroups = [(&'static str, Vec<ResultRow>); 2];

impl Target {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::App(id, _), Self::App(other, _)) => id == other,
            _ => self == other,
        }
    }

    fn kind(&self) -> (&'static str, kit::Symbol) {
        use crate::model::look::Kind;
        match self {
            Self::Route(Route::ProjectCanvas(..)) => (words::PROJECT, kit::Symbol::Projects),
            Self::Route(Route::Service(..)) => {
                (Kind::Service.word(), kit::Symbol::Kind(Kind::Service))
            }
            Self::Route(Route::Database(..)) => {
                (Kind::Database.word(), kit::Symbol::Kind(Kind::Database))
            }
            Self::Route(Route::Vm(..)) => (Kind::Vm.word(), kit::Symbol::Kind(Kind::Vm)),
            Self::Route(Route::Node(..)) => (words::MACHINE, kit::Symbol::Cluster),
            Self::Part(_, _, part) => {
                let kind = match part {
                    Thing::Route(_) => Kind::Address,
                    Thing::Secret(_) => Kind::Secret,
                    _ => Kind::Volume,
                };
                (kind.word(), kit::Symbol::Kind(kind))
            }
            Self::App(..) => (words::APP, kit::Symbol::Apps),
            _ => (words::ACTION, kit::Symbol::Settings),
        }
    }
}

impl ResultRow {
    fn new(name: impl Into<String>, detail: impl Into<String>, target: Target) -> Self {
        Self {
            name: name.into(),
            detail: detail.into(),
            target,
            area: "",
            words: "",
        }
    }

    fn screen(route: Route, audience: Audience) -> Self {
        let area = route.area();
        let mut row = Self::new(route.title(), "", Target::Route(route));
        if area.in_side_bar(audience) && area.entrance(audience) == Some(route) {
            row.area = area.title;
        }
        row.words = route.find_words();
        row
    }

    fn rank(&self, query: &Query) -> Option<u8> {
        if self.area.is_empty() && self.words.is_empty() {
            query.rank(&self.name, &self.detail)
        } else {
            query.rank_with_words([&self.name, self.area], [&self.detail, self.words])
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
    fn new(live: Entity<Live<Vec<T>>>, cx: &mut Context<SearchIndex>) -> Self {
        let known = Rc::new(RefCell::new(None));
        let latest = known.clone();
        let subscription = cx.observe(&live, move |find, live, cx| {
            let live = live.read(cx);
            Self::remember(live, &mut latest.borrow_mut(), cx);
            find.failed |= matches!(live.state(), LiveState::Failed(_)) && !live.refused();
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
        let items = live
            .for_current_session(cx)
            .then(|| live.state().items())
            .flatten();
        Self::remember_answer(known, epoch, live.refused(), items);
    }

    fn remember_answer(
        known: &mut Option<(u64, Rc<[T]>)>,
        epoch: Option<u64>,
        refused: bool,
        items: Option<&[T]>,
    ) {
        if refused || known.as_ref().is_some_and(|(kept, _)| Some(*kept) != epoch) {
            *known = None;
        }
        if let Some((epoch, items)) = epoch.zip(items) {
            *known = Some((epoch, items.into()));
        }
    }

    /// What was read before stays until the answer.
    fn again(&self, cx: &mut Context<SearchIndex>) {
        self.live.update(cx, |live, cx| live.reload(cx));
    }

    fn items(&self, progress: &mut Progress, cx: &App) -> Rc<[T]> {
        let live = self.live.read(cx);
        match live.state() {
            LiveState::Loading => progress.reading = true,
            // Something that this person may not see is left out, not missing.
            LiveState::Failed(_) if !live.refused() => {
                progress.failed = true;
                progress.can_retry = true;
            }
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

    fn retry(&self, cx: &mut App) {
        self.live.update(cx, |live, cx| {
            if matches!(live.state(), LiveState::Failed(_)) && !live.refused() {
                live.reload(cx);
            }
        });
    }
}

#[derive(Default)]
struct Progress {
    reading: bool,
    failed: bool,
    can_retry: bool,
}

struct Workloads {
    services: Read<ServiceName>,
    databases: Read<DatabaseResource>,
    volumes: Read<VolumeResource>,
    vms: Read<VmResource>,
}

impl Workloads {
    fn retry(&self, cx: &mut App) {
        self.services.retry(cx);
        self.databases.retry(cx);
        self.volumes.retry(cx);
        self.vms.retry(cx);
    }

    fn read(
        reads: &FindReads,
        organisation: Id,
        project: Id,
        cx: &mut Context<SearchIndex>,
    ) -> Self {
        Self {
            services: Read::new(
                reads.list(
                    move |client, page| client.list_services(organisation, project, page),
                    cx,
                ),
                cx,
            ),
            databases: Read::new(
                reads.list(
                    move |client, page| client.list_databases(organisation, project, page),
                    cx,
                ),
                cx,
            ),
            volumes: Read::new(
                reads.list(
                    move |client, page| client.list_volumes(organisation, project, page),
                    cx,
                ),
                cx,
            ),
            vms: Read::new(
                reads.list(
                    move |client, page| client.list_vms(organisation, project, page),
                    cx,
                ),
                cx,
            ),
        }
    }

    fn again(&self, cx: &mut Context<SearchIndex>) {
        self.services.again(cx);
        self.databases.again(cx);
        self.volumes.again(cx);
        self.vms.again(cx);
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
                Target::Part(organisation, project, Thing::Volume(item.id)),
            ));
        }
    }
}

struct Directory {
    reads: FindReads,
    organisations: Read<OrganisationListItem>,
    can_manage: bool,
    projects: BTreeMap<Id, Read<Project>>,
    workloads: BTreeMap<(Id, Id), Workloads>,
    nodes: Option<Read<Node>>,
    apps: BTreeMap<(Id, Id), Read<ShownApps>>,
}

impl Directory {
    fn retry(&self, cx: &mut App) {
        self.organisations.retry(cx);
        if let Some(nodes) = &self.nodes {
            nodes.retry(cx);
        }
        for read in self.projects.values() {
            read.retry(cx);
        }
        for read in self.workloads.values() {
            read.retry(cx);
        }
        for read in self.apps.values() {
            read.retry(cx);
        }
    }

    fn read(audience: Audience, cx: &mut Context<SearchIndex>) -> Self {
        let reads = FindReads::default();
        Self {
            organisations: Read::new(
                reads.list(|client, page| client.list_organisations(page), cx),
                cx,
            ),
            can_manage: audience != Audience::Members,
            projects: BTreeMap::new(),
            workloads: BTreeMap::new(),
            nodes: (audience == Audience::Operators)
                .then(|| Read::new(reads.list(|client, page| client.list_nodes(page), cx), cx)),
            apps: BTreeMap::new(),
            reads,
        }
    }

    fn expand(&mut self, cx: &mut Context<SearchIndex>) {
        let mut progress = Progress::default();
        let organisations = self.organisations.items(&mut progress, cx);
        self.projects
            .retain(|organisation, _| organisations.iter().any(|item| item.id == *organisation));
        for organisation in organisations.iter().map(|item| item.id) {
            self.projects
                .entry(organisation)
                .or_insert_with(|| Read::new(self.reads.projects(organisation, cx), cx));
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
        self.apps.retain(|project, _| projects.contains(project));
        for (organisation, project) in projects {
            if self.can_manage {
                self.workloads
                    .entry((organisation, project))
                    .or_insert_with(|| Workloads::read(&self.reads, organisation, project, cx));
            }
            self.apps
                .entry((organisation, project))
                .or_insert_with(|| Read::new(self.reads.apps(organisation, project, cx), cx));
        }
    }

    fn again(&self, cx: &mut Context<SearchIndex>) {
        self.organisations.again(cx);
        self.projects.values().for_each(|read| read.again(cx));
        self.workloads.values().for_each(|read| read.again(cx));
        self.apps.values().for_each(|read| read.again(cx));
        if let Some(nodes) = &self.nodes {
            nodes.again(cx);
        }
    }

    fn rows(&self, cx: &App) -> (Vec<ResultRow>, Progress) {
        let mut progress = Progress::default();
        let mut rows = Vec::new();
        // Include the first read in the status even before there are projects.
        self.organisations.items(&mut progress, cx);
        for (&organisation, read) in &self.projects {
            for project in read.items(&mut progress, cx).iter() {
                if self.can_manage {
                    rows.push(ResultRow::new(
                        &project.name,
                        "",
                        Target::Route(Route::ProjectCanvas(organisation, project.id)),
                    ));
                }
                if let Some(workloads) = self.workloads.get(&(organisation, project.id)) {
                    workloads.append(
                        (organisation, project.id),
                        &project.name,
                        &mut rows,
                        &mut progress,
                        cx,
                    );
                }
                if let Some(apps) = self.apps.get(&(organisation, project.id)) {
                    for app in apps
                        .items(&mut progress, cx)
                        .iter()
                        .flat_map(|shown| &shown.items)
                    {
                        let url = match apps::opening(app) {
                            apps::Opening::Address(url) => Some(url.to_owned()),
                            _ => None,
                        };
                        rows.push(ResultRow::new(
                            &app.name,
                            &project.name,
                            Target::App(app.id, url),
                        ));
                    }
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
        rows.sort_by(|a, b| (&a.name, &a.detail).cmp(&(&b.name, &b.detail)));
        (rows, progress)
    }
}

/// Only API data survives the dialog. Its field, focus and result selection
/// belong to a single presentation of Find.
pub(super) struct SearchIndex {
    shell: WeakEntity<Shell>,
    directory: Option<Directory>,
    audience: Audience,
    account: Option<(Id, u64)>,
    failed: bool,
    read_at: std::time::Instant,
    _session: Subscription,
}

impl SearchIndex {
    fn new(shell: WeakEntity<Shell>, audience: Audience, cx: &mut Context<Self>) -> Self {
        let session = api::Session::global(cx);
        let subscription = cx.observe(&session, |index, _, cx| index.refresh(cx));
        let mut index = Self {
            shell,
            directory: None,
            audience,
            account: session.read(cx).confirmed_sign_in(),
            failed: false,
            read_at: cx.background_executor().now(),
            _session: subscription,
        };
        index.read(cx);
        index
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let session = api::Session::global(cx);
        let account = session.read(cx).confirmed_sign_in();
        let audience = self
            .shell
            .upgrade()
            .map_or(Audience::Members, |shell| shell.read(cx).audience);
        if self.account != account || self.audience != audience {
            self.directory = None;
            self.account = account;
            self.audience = audience;
        }
        self.read(cx);
    }

    fn is_old(&self, cx: &App) -> bool {
        let now = cx.background_executor().now();
        self.directory.is_some() && now.duration_since(self.read_at) >= FRESH
    }

    fn read_again(&mut self, cx: &mut Context<Self>) {
        self.read_at = cx.background_executor().now();
        self.failed = false;
        if let Some(directory) = &self.directory {
            directory.again(cx);
        }
        cx.notify();
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        if self.account.is_some() && api::Session::global(cx).read(cx).epoch().is_some() {
            if self.directory.is_none() {
                self.read_at = cx.background_executor().now();
            }
            let audience = self.audience;
            self.directory
                .get_or_insert_with(|| Directory::read(audience, cx))
                .expand(cx);
        }
        cx.notify();
    }
}

struct Find {
    shell: WeakEntity<Shell>,
    field: SearchField,
    index: Entity<SearchIndex>,
    account: Option<(Id, u64)>,
    first: bool,
    selected: Option<Target>,
    scroll: ScrollHandle,
    said: String,
    active: String,
    pause: Option<Task<()>>,
    /// Nobody has looked again yet for the words that were typed last.
    doubts: bool,
    _index_changed: Subscription,
}

impl Find {
    fn new(
        shell: WeakEntity<Shell>,
        index: Entity<SearchIndex>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let account = index.read(cx).account;
        let index_changed = cx.observe(&index, |find, _, cx| find.updated(cx));
        let mut find = Self {
            shell,
            field: SearchField::new(words::FIND, words::FIND_HINT, Self::changed, window, cx),
            index,
            account,
            first: true,
            selected: None,
            scroll: ScrollHandle::new(),
            said: String::new(),
            active: String::new(),
            pause: None,
            doubts: false,
            _index_changed: index_changed,
        };
        find.announce_soon(cx);
        find
    }

    fn updated(&mut self, cx: &mut Context<Self>) {
        let account = self.index.read(cx).account;
        if self.account != account {
            self.account = account;
            self.changed(cx);
        } else {
            if let Some(selected) = &self.selected {
                let (groups, _) = self.matches(cx);
                let mut offset = 0;
                for (_, rows) in groups.into_iter().filter(|(_, rows)| !rows.is_empty()) {
                    offset += 1;
                    if let Some(index) = rows.iter().position(|row| selected.same(&row.target)) {
                        self.scroll.scroll_to_item(offset + index);
                        break;
                    }
                    offset += rows.len();
                }
            }
            self.announce_soon(cx);
            cx.notify();
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.scroll.scroll_to_item(0);
        self.said.clear();
        self.active.clear();
        self.doubts = true;
        self.announce_soon(cx);
        cx.notify();
    }

    fn announce_soon(&mut self, cx: &mut Context<Self>) {
        self.pause = Some(cx.spawn(async move |find, cx| {
            cx.background_executor().timer(QUIET).await;
            let _ = find.update(cx, |find, cx| {
                let (groups, progress) = find.matches(cx);
                let count = groups.iter().map(|(_, rows)| rows.len()).sum();
                if count == 0 {
                    // Each answer comes here again. What is on its way is not
                    // asked for twice.
                    if progress.reading {
                        return;
                    }
                    if std::mem::take(&mut find.doubts) && find.index.read(cx).is_old(cx) {
                        find.index.update(cx, SearchIndex::read_again);
                        return;
                    }
                }
                let said = words::results(count);
                if said != find.said {
                    find.said = said;
                    cx.notify();
                }
            });
        }));
    }

    fn actions(&self, cx: &App) -> Vec<ResultRow> {
        let index = self.index.read(cx);
        let mut actions: Vec<_> = Route::all()
            .filter(|route| route.is_offered(index.audience))
            .map(|route| ResultRow::screen(route, index.audience))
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
        if let Some(directory) = index.directory.as_ref().filter(|_| can_sign_out) {
            let mut progress = Progress::default();
            for (&organisation, projects) in &directory.projects {
                for project in projects.items(&mut progress, cx).iter() {
                    let managed =
                        directory
                            .apps
                            .get(&(organisation, project.id))
                            .is_some_and(|read| {
                                read.items(&mut progress, cx)
                                    .iter()
                                    .any(|shown| shown.manages)
                            });
                    if managed {
                        let route = Route::NewService(organisation, project.id);
                        actions.push(ResultRow::new(
                            route.title(),
                            &project.name,
                            Target::Route(route),
                        ));
                    }
                }
            }
        }
        actions
    }

    fn matches(&self, cx: &App) -> (ResultGroups, Progress) {
        let (mut things, mut progress) = self.index.read(cx).directory.as_ref().map_or_else(
            || (Vec::new(), Progress::default()),
            |directory| directory.rows(cx),
        );
        if let Some(shell) = self.shell.upgrade() {
            let shell = shell.read(cx);
            if let Some((organisation, project)) = shell.route().project_scope() {
                if let Some(canvas) = shell.screens.project_canvas(organisation, project) {
                    let canvas = canvas.read(cx);
                    let project_name = canvas.name().unwrap_or_default();
                    things.extend(canvas.find_parts(cx).into_iter().map(|(part, name)| {
                        ResultRow::new(
                            name,
                            &project_name,
                            Target::Part(organisation, project, part),
                        )
                    }));
                }
            }
        }
        let session = api::Session::global(cx);
        if matches!(session.read(cx).state(), State::ConnectionLost(_)) {
            progress.failed = true;
            progress.reading = false;
        }
        let query = Query::new(&self.field.value(cx));
        let rank = |row: &ResultRow| row.rank(&query);
        let mut actions = self.actions(cx);
        for rows in [&mut things, &mut actions] {
            rows.retain(|row| rank(row).is_some());
            rows.sort_by_cached_key(rank);
        }
        let action_first = actions
            .first()
            .and_then(rank)
            .zip(things.first().and_then(rank))
            .is_some_and(|(action, thing)| action < thing);
        let groups = if action_first {
            [(words::ACTIONS, actions), (words::THINGS, things)]
        } else {
            [(words::THINGS, things), (words::ACTIONS, actions)]
        };
        (groups, progress)
    }

    fn key(&mut self, key: SearchKey, window: &mut Window, cx: &mut Context<Self>) {
        if key == SearchKey::Close {
            kit::close_dialog(window, cx);
            return;
        }
        let (groups, _) = self.matches(cx);
        let rows: Vec<_> = groups.iter().flat_map(|(_, rows)| rows).collect();
        if rows.is_empty() {
            return;
        }
        let selected = rows
            .iter()
            .position(|row| {
                self.selected
                    .as_ref()
                    .is_some_and(|selected| selected.same(&row.target))
            })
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
        self.selected = Some(rows[selected].target.clone());
        self.active = words::result(
            &rows[selected].name,
            rows[selected].target.kind().0,
            &rows[selected].detail,
        );
        let first_count = groups[0].1.len();
        let headers = usize::from(first_count > 0) + usize::from(selected >= first_count);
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
        let (groups, mut progress) = self.matches(cx);
        let count: usize = groups.iter().map(|(_, items)| items.len()).sum();
        progress.reading |= count == 0 && self.doubts && self.index.read(cx).is_old(cx);
        let mut rows: Vec<AnyElement> = Vec::new();
        let selected = groups
            .iter()
            .flat_map(|(_, rows)| rows)
            .position(|row| {
                self.selected
                    .as_ref()
                    .is_some_and(|selected| selected.same(&row.target))
            })
            .unwrap_or(0);
        let mut index = 0;
        for (title, items) in groups {
            if items.is_empty() {
                continue;
            }
            rows.push(kit::find::group(title).into_any_element());
            for ResultRow {
                name,
                detail,
                target,
                ..
            } in items
            {
                let kind = target.kind();
                let on_click = cx.listener(move |find, _, window, cx| {
                    let (groups, _) = find.matches(cx);
                    if groups
                        .into_iter()
                        .flat_map(|(_, rows)| rows)
                        .any(|row| row.target == target)
                    {
                        find.choose(target.clone(), window, cx);
                    }
                });
                rows.push(
                    kit::find::result(index, name, (kind, detail), index == selected, on_click, cx)
                        .into_any_element(),
                );
                index += 1;
            }
        }
        let notices = [
            progress.reading.then(|| {
                kit::paragraphs("find-reading", vec![words::READING.into()], cx).into_any_element()
            }),
            progress.failed.then(|| {
                let retry = self.index.clone();
                kit::column("find-incomplete", kit::Gap::Small)
                    .child(kit::paragraphs("why", vec![words::INCOMPLETE.into()], cx))
                    .children(progress.can_retry.then(|| {
                        kit::button("retry-find", text::TRY_AGAIN, move |_, _, cx| {
                            retry.update(cx, |index, cx| {
                                if let Some(directory) = &index.directory {
                                    directory.retry(cx);
                                }
                            });
                        })
                    }))
                    .into_any_element()
            }),
            (count == 0 && !progress.reading).then(|| {
                let clear = kit::button(
                    "clear-find",
                    words::CLEAR_SEARCH,
                    cx.listener(|find, _, window, cx| {
                        find.field.clear(window, cx);
                        find.field.focus(window, cx);
                        find.changed(cx);
                    }),
                );
                kit::nothing_found(
                    "find-empty",
                    words::no_results(self.field.value(cx).trim()),
                    Some(clear.into_any_element()),
                    cx,
                )
                .into_any_element()
            }),
        ];
        kit::find::panel(
            self.field.render(Self::key, cx),
            notices.into_iter().flatten(),
            (words::FIND, rows, &self.scroll),
            [
                ("find-count", self.said.clone()),
                ("find-active", self.active.clone()),
            ],
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::route::AREAS;

    #[test]
    fn find_forgets_a_previously_read_list_when_access_is_refused() {
        let mut known = None;
        Read::remember_answer(&mut known, Some(1), false, Some(&["a private project"]));
        Read::remember_answer(&mut known, Some(1), false, None);
        assert_eq!(
            known.as_ref().map(|(_, rows)| rows.as_ref()),
            Some(&["a private project"][..])
        );
        Read::remember_answer(&mut known, Some(1), true, None);
        assert!(known.is_none());
    }

    #[test]
    fn find_matches_each_side_bar_place_and_the_words_on_its_screens() {
        for audience in [Audience::Operators, Audience::Builders, Audience::Members] {
            for area in AREAS {
                if let Some(entrance) = area
                    .entrance(audience)
                    .filter(|_| area.in_side_bar(audience))
                {
                    let row = ResultRow::screen(entrance, audience);
                    assert_eq!(row.rank(&Query::new(area.title)), Some(0), "{area:?}");
                }
                for &route in area
                    .routes
                    .iter()
                    .filter(|route| route.is_offered(audience))
                {
                    let row = ResultRow::screen(route, audience);
                    for word in route.find_words().split_whitespace() {
                        assert!(row.rank(&Query::new(word)).is_some(), "{route:?}, {word}");
                    }
                }
            }
        }
        for (phrase, route) in [
            ("storage volumes", Route::Databases),
            ("use placement", Route::Placement),
            ("people members", Route::Organisations),
            ("limits", Route::Limits),
        ] {
            let row = ResultRow::screen(route, Audience::Operators);
            assert!(row.rank(&Query::new(phrase)).is_some(), "{phrase}");
        }
        let account = ResultRow::screen(Route::Account, Audience::Members);
        assert!(account.rank(&Query::new("Settings")).is_none());
    }
}
