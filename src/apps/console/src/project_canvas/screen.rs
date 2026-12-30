//! A project as its admins see it first: everything in it on a canvas, or in
//! a list. What the canvas shows is what the API answered last. When the API
//! stops answering, that stays, dimmed and with the time it is from. It goes
//! as soon as the API says that this person may not see it any more.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use canaveral_sdk::types::{
    CanvasPlace, DatabaseResource, Id, Node, Project, ProjectMember, ProjectRole, ShownApps,
};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, AppContext as _, ClickEvent, Context,
    ElementId, Entity, FocusHandle, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Role, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, TestSupportExt as _, WeakEntity, Window,
};

use super::{
    adding::Adding,
    applying::Waiting,
    details::{self, Joined},
    layout::covers,
    map::{uses_volume, Answers, Map, Thing},
    places::Places,
    provider::{ProjectBlocks, COPY},
    text as words,
};
use crate::{
    api::{
        self,
        live::{self, ProjectThings},
        Live, MutationId, MutationState, Mutations, Session,
    },
    canvas::{BlockPosition, BlockRow, CanvasEvent, CanvasView, Command, Refusal, Tone},
    kit::{self, bars},
    model::{
        errors::{self, Wording},
        live::LiveState,
        look::Kind,
        palette::Appearance,
        route::Route,
        secrets,
        session::Session as SessionState,
        text::{self, secrets as secret_words, volumes as volume_words},
        volumes,
    },
    screens::{
        self,
        new_service::{NewServiceScreen, Plan},
        Navigate,
    },
    service_panel::{self, ServicePanel, Tab},
};

/// The entry in the menu of an empty spot that adds a service there.
const ADD: &str = "add-service";

/// Opens a dialog that changes a volume.
type VolumeDialog = fn(screens::volume::Subject, &mut Window, &mut App);

/// The canvas once it has been drawn, and what it knows of the project.
struct Drawn {
    blocks: ProjectBlocks,
    view: Entity<CanvasView>,
    appearance: Option<Appearance>,
    _events: Subscription,
}

pub struct ProjectCanvas {
    place: (Id, Id),
    session: Entity<Session>,
    project: Entity<Live<Project>>,
    /// Only an admin may read them, which tells who is one.
    members: Entity<Live<Vec<ProjectMember>>>,
    admin: Option<bool>,
    access_generation: u64,
    things: Entity<Live<ProjectThings>>,
    databases: Option<(Entity<Live<Vec<DatabaseResource>>>, Subscription)>,
    known_databases: Option<Vec<DatabaseResource>>,
    database_details: Option<(Entity<screens::databases::DatabasesScreen>, Subscription)>,
    close_dialogs: bool,
    /// What the project shows to its members, which tells what they report.
    apps: Entity<Live<ShownApps>>,
    /// The services that a member said do not work, by the last answer.
    reported: BTreeSet<Id>,
    /// The nodes, for their names. Only an operator may list them.
    nodes: Option<(Entity<Live<Vec<Node>>>, Subscription)>,
    /// The last answer about them.
    known_nodes: Vec<Node>,
    /// The person that everything below was read for.
    account: Option<Id>,
    /// The last name of the project.
    name: Option<String>,
    /// The last answer, and when it came.
    known: Option<(ProjectThings, u64)>,
    /// The last read failed, so what is known may be old.
    lost: bool,
    /// The list was chosen over the canvas.
    list: bool,
    drawn: Option<Drawn>,
    /// Where the project keeps its blocks, and whether that has been asked.
    /// A canvas drawn before would jump.
    saved: Entity<Live<Option<Vec<CanvasPlace>>>>,
    asked: bool,
    /// The panel of the service selected, which reads that service by itself.
    panel: Option<(Id, Entity<ServicePanel>)>,
    panel_tab: Tab,
    narrow_details: Option<Thing>,
    narrow_waiting_focus: FocusHandle,
    pub(super) adding: Adding,
    pub(super) waiting: Waiting,
    /// Where the keyboard is when the form of an empty project closes.
    empty: FocusHandle,
    /// Where blocks were put. Before the first move there are none, and the
    /// layout decides.
    places: Places,
    saving: Option<MutationId>,
    /// Runs until the moves stop for a moment. Nothing is saved before.
    pause: Option<Task<()>>,
    /// Why the last save failed, and whether it may work by itself later.
    unsaved: Option<(Wording, bool)>,
    navigate: Navigate,
    /// Hears of a service that was made while its form was out of sight.
    _observing: [Subscription; 9],
}

/// Moves that follow each other this closely are saved together, such as
/// those of a key held down.
const PAUSE: Duration = Duration::from_millis(500);

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

pub(super) fn project_admin(members: &[ProjectMember], membership: Option<Id>) -> bool {
    members
        .iter()
        .find(|member| Some(member.organisation_member_id) == membership)
        .is_some_and(|member| member.role == ProjectRole::Admin)
}

impl ProjectCanvas {
    pub fn new(organisation: Id, id: Id, navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let project = live::project(organisation, id, cx);
        let members = live::project_members(organisation, id, cx);
        let things = live::project_things(organisation, id, cx);
        let saved = live::project_places(organisation, id, cx);
        let apps = api::project_apps(organisation, id, cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| this.follow(cx)),
                cx.observe(&project, |this, _, cx| this.read_name(cx)),
                cx.observe(&members, |this, _, cx| this.follow(cx)),
                cx.observe(&things, |this, _, cx| this.read(cx)),
                cx.observe(&apps, |this, _, cx| this.read_apps(cx)),
                cx.observe(&saved, |this, _, cx| this.read_places(cx)),
                cx.observe(&Mutations::global(cx), |this, _, cx| {
                    this.settle(cx);
                    this.settle_changes(cx);
                }),
                cx.observe_self(|this, cx| this.keep_changes(cx)),
                cx.on_release(Self::save_rest),
            ],
            place: (organisation, id),
            session,
            project,
            members,
            admin: None,
            access_generation: 0,
            things,
            databases: None,
            known_databases: None,
            database_details: None,
            close_dialogs: false,
            apps,
            reported: BTreeSet::new(),
            nodes: None,
            known_nodes: Vec::new(),
            account: None,
            name: None,
            known: None,
            lost: false,
            list: false,
            drawn: None,
            panel: None,
            panel_tab: Tab::default(),
            narrow_details: None,
            narrow_waiting_focus: cx.focus_handle(),
            adding: Adding::default(),
            waiting: Waiting::default(),
            empty: cx.focus_handle(),
            saved,
            asked: false,
            places: Places::default(),
            saving: None,
            pause: None,
            unsaved: None,
            navigate,
        };
        this.follow(cx);
        // Another screen may have read them already.
        this.read_name(cx);
        this.read(cx);
        this.read_apps(cx);
        this.read_places(cx);
        this
    }

    /// The name of the project, once it is read.
    pub fn name(&self) -> Option<String> {
        self.name.clone()
    }

    /// Find may reuse what this canvas has already read. It does not start
    /// another request for an address or a secret.
    pub(crate) fn find_parts(&self, cx: &App) -> Vec<(Thing, String)> {
        let Some(things) = self
            .known_things()
            .filter(|_| self.admin == Some(true) && self.owner(cx).is_some())
        else {
            return Vec::new();
        };
        let addresses = things.routes.iter().map(|route| {
            let name = match &route.spec.workload.config.listener {
                canaveral_sdk::types::PermanentRouteConfigListener::Https(listener) => {
                    listener.hostname.clone()
                }
                _ => route.spec.name.clone(),
            };
            (Thing::Route(route.id), name)
        });
        let secrets = things
            .secrets
            .iter()
            .map(|secret| (Thing::Secret(secret.id), secret.name.clone()));
        addresses.chain(secrets).collect()
    }

    fn read_name(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        if let Some(project) = project.state().loaded() {
            self.name = Some(project.name.clone());
        } else if project.refused() {
            self.name = None;
        }
        cx.notify();
    }

    /// Whether a remembered visit can be restored, once the project answers.
    pub fn can_restore(&self, cx: &App) -> Option<bool> {
        let project = self.project.read(cx);
        if self.members.read(cx).refused()
            && !self.members.read(cx).forbidden()
            && matches!(project.state(), LiveState::Loading)
        {
            return None;
        }
        if self.project_gone(cx) || self.admin == Some(false) {
            return Some(false);
        }
        (self.admin == Some(true) && project.state().has_answered()).then_some(true)
    }

    pub(crate) fn project_gone(&self, cx: &App) -> bool {
        let project = self.project.read(cx);
        project.refused() && !project.forbidden()
    }

    pub fn things(&self) -> &Entity<Live<ProjectThings>> {
        &self.things
    }

    pub(super) fn project_place(&self) -> (Id, Id) {
        self.place
    }

    /// The machines, for an operator.
    pub(super) fn nodes(&self) -> &[Node] {
        &self.known_nodes
    }

    /// Whether the machines are for this person to see.
    pub(super) fn sees_nodes(&self) -> bool {
        self.nodes.is_some()
    }

    /// Whether the machines are for this person to see, and not read yet.
    pub(super) fn nodes_unread(&self) -> bool {
        self.sees_nodes() && self.known_nodes.is_empty()
    }

    /// What was read last.
    pub(super) fn known_things(&self) -> Option<&ProjectThings> {
        self.known.as_ref().map(|(things, _)| things)
    }

    /// Whose this canvas is, unless they are not signed in any more. The same
    /// person goes on after a lost connection.
    pub(super) fn owner(&self, cx: &App) -> Option<Id> {
        let session = self.session.read(cx);
        let here = match session.state().me() {
            Some(me) => Some(me.account.id) == self.account,
            None => session.is_reconnecting(),
        };
        self.account.filter(|_| here)
    }

    /// Whether what is known may be old.
    pub(super) fn is_lost(&self) -> bool {
        self.lost
    }

    fn access_note(&self, cx: &App) -> Option<&'static str> {
        let session = self.session.read(cx);
        let members = self.members.read(cx);
        match members.state() {
            _ if session.is_reconnecting() => Some(words::ACCESS_UNKNOWN),
            _ if !members.for_current_session(cx) => Some(words::ACCESS_LOADING),
            LiveState::Loading => Some(words::ACCESS_LOADING),
            LiveState::Loaded(roles)
                if session.state().me().is_some_and(|me| {
                    let membership = me
                        .memberships
                        .iter()
                        .find(|member| member.organisation_id == self.place.0)
                        .map(|member| member.id);
                    project_admin(roles, membership)
                }) =>
            {
                None
            }
            _ => Some(words::ACCESS_UNKNOWN),
        }
    }

    pub(crate) fn change_unavailable(&self, cx: &App) -> Option<&'static str> {
        self.access_note(cx).or(self.lost.then_some(words::STALE))
    }

    pub(crate) fn access_generation(&self) -> u64 {
        self.access_generation
    }

    pub(crate) fn can_change(&self, cx: &App) -> bool {
        self.admin == Some(true) && self.change_unavailable(cx).is_none()
    }

    pub(super) fn blocks(&self) -> Option<(&ProjectBlocks, &Entity<CanvasView>)> {
        let drawn = self.drawn.as_ref();
        drawn.map(|drawn| (&drawn.blocks, &drawn.view))
    }

    /// The canvas, once it has been drawn.
    pub fn view(&self) -> Option<&Entity<CanvasView>> {
        self.drawn.as_ref().map(|drawn| &drawn.view)
    }

    pub(super) fn reveal_thing(&self, thing: Thing, cx: &mut Context<Self>) {
        if let Some((blocks, view)) = self.blocks() {
            if let Some(block) = blocks.block(thing) {
                view.update(cx, |view, cx| view.reveal(block, cx));
            }
        }
    }

    /// Shows one thing selected on the canvas, beside the panel that opens for
    /// it.
    pub fn select(&mut self, thing: Thing, cx: &mut Context<Self>) {
        if let Some(drawn) = &self.drawn {
            let block = drawn.blocks.block(thing);
            drawn.view.update(cx, |view, cx| {
                view.select(block, cx);
                if let Some(block) = block {
                    view.reveal(block, cx);
                }
            });
        }
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.narrow_details = None;
        if let Some(drawn) = &self.drawn {
            drawn.view.update(cx, |view, cx| view.select(None, cx));
        }
    }

    /// Closes the details. The keyboard goes on at the canvas, where they were
    /// opened from.
    fn close(canvas: &WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        let _ = canvas.update(cx, |canvas, cx| {
            canvas.clear(cx);
            if let Some(drawn) = &canvas.drawn {
                window.focus(&drawn.view.focus_handle(cx), cx);
            }
        });
    }

    /// The form for a new service, once it was opened.
    pub fn form(&self) -> Option<&Entity<NewServiceScreen>> {
        self.adding.form()
    }

    /// Someone goes to another screen.
    pub fn leave(&self, cx: &mut App) {
        self.things.update(cx, |things, _| things.release_reads());
        if let Some((_, panel)) = &self.panel {
            panel.update(cx, |panel, cx| panel.pause_logs(true, cx));
            let tile = panel.read(cx).service().read(cx).tile().clone();
            tile.update(cx, |tile, cx| tile.leave(cx));
        }
    }

    pub(crate) fn showing_service_logs(&self, cx: &App) -> bool {
        self.shows_canvas(cx)
            && self
                .panel
                .as_ref()
                .is_some_and(|(_, panel)| panel.read(cx).showing_logs(cx))
    }

    /// Whether the form for a new service can be beside what is shown.
    fn may_add(&self) -> bool {
        self.admin == Some(true) && !self.list && self.known.is_some()
    }

    /// Opens the form for a service, whose block goes to `at` or else to a
    /// free place. It stays open while blocks are selected.
    fn add(&mut self, at: Option<BlockPosition>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_change(cx) {
            return;
        }
        let id = match self.adding.unfinished() {
            Some(id) => {
                self.adding.open(id, Some(window), cx);
                id
            }
            None => self.plan_service(window, cx),
        };
        let thing = Thing::Service(id);
        let (map, _) = super::presentation::drawing(&self.map(cx));
        let taken = self.shown(cx);
        let at = at.filter(|at| !covers(&map, &taken, thing, *at));
        self.adding.at = at.map(|at| (id, at));
        self.draw(cx);
        self.select(thing, cx);
    }

    /// Opens an empty form for a service that is not in the project.
    fn plan_service(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Id {
        let id = api::new_id();
        let canvas = cx.weak_entity();
        let elsewhere = self.navigate.clone();
        let closing = canvas.clone();
        let navigate: Navigate = Rc::new(move |to, window, cx| match to {
            // Where the form goes when it is given up.
            Route::Services => Self::close_form(&closing, window, cx),
            to => elsewhere(to, window, cx),
        });
        let dropping = canvas.clone();
        let plan = Plan {
            add: Rc::new(move |window, cx| {
                let _ = canvas.update(cx, |canvas, cx| {
                    if canvas.can_change(cx) {
                        canvas.adding.add(id, cx);
                    }
                });
                Self::close_form(&canvas, window, cx);
            }),
            drop: Rc::new(move |window, cx| {
                let _ = dropping.update(cx, |canvas, cx| {
                    if canvas.can_change(cx) {
                        canvas.adding.take_back(id);
                    }
                });
                Self::close_form(&dropping, window, cx);
            }),
            added: false,
        };
        let place = self.place;
        let form =
            cx.new(|cx| NewServiceScreen::new(place, navigate, window, cx).beside_canvas(plan));
        let changed = cx.observe(&form, |_, _, cx| cx.notify());
        self.adding.plan(id, form, changed, cx);
        self.adding.open(id, None, cx);
        id
    }

    /// The form of a planned service is open while its block is selected.
    fn follow_selection(&mut self, cx: &mut Context<Self>) {
        let selected = match self.selected(cx) {
            Some(Thing::Service(id)) if self.adding.is_added(id) => Some(id),
            _ => None,
        };
        let opened = self.adding.opened();
        if let Some(id) = selected {
            self.adding.open(id, None, cx);
        } else if opened.is_some_and(|id| self.adding.is_added(id)) {
            self.adding.close();
        }
        // The block of one that was not added goes with its form.
        if self.adding.opened() != opened {
            self.draw(cx);
        }
    }

    /// Closes the form. The keyboard goes on at what the form was beside.
    fn close_form(canvas: &WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        let _ = canvas.update(cx, |canvas, cx| {
            canvas.adding.close();
            // Selecting its block opens it again.
            canvas.clear(cx);
            canvas.draw(cx);
            if !canvas.shows_canvas(cx) {
                canvas.close_canvas();
            }
            let beside = match &canvas.drawn {
                Some(drawn) => drawn.view.focus_handle(cx),
                None => canvas.empty.clone(),
            };
            window.focus(&beside, cx);
        });
    }

    fn add_button(&self, cx: &Context<Self>) -> AnyElement {
        let add = cx.listener(|this, _, window, cx| this.add(None, window, cx));
        kit::action(ADD, words::NEW_SERVICE, None, self.can_change(cx), add).into_any_element()
    }

    /// Forgets what is in the project, and everything made from it.
    fn forget(&mut self, cx: &mut App) {
        self.known = None;
        self.reported.clear();
        self.lost = false;
        self.adding = Adding::default();
        self.forget_changes(cx);
        self.asked = false;
        self.places = Places::default();
        self.saving = None;
        self.pause = None;
        self.unsaved = None;
        self.close_canvas();
    }

    fn close_canvas(&mut self) {
        self.drawn = None;
        self.panel = None;
        self.narrow_details = None;
        self.database_details = None;
    }

    /// Follows who is signed in and what they may read.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let me = session.state().me();
        let me = me.map(|me| {
            let membership = me
                .memberships
                .iter()
                .find(|member| member.organisation_id == self.place.0)
                .map(|member| member.id);
            (me.account.id, me.account.operator, membership)
        });
        if me.is_none() && session.is_reconnecting() {
            self.lost = true;
            self.draw(cx);
            return;
        }
        let account = me.map(|(id, ..)| id);
        if self.account != account {
            // Someone else may sign in, so nothing of this person stays.
            self.access_generation += 1;
            self.close_dialogs |= self.admin == Some(true);
            self.account = account;
            self.forget(cx);
            self.nodes = None;
            self.name = None;
            self.admin = None;
            self.databases = None;
            self.known_databases = None;
            if let Some(draft) =
                account.and_then(|id| self.session.read(cx).last_moves(id, self.place))
            {
                self.places.restore(&draft);
            }
        }
        if !me.is_some_and(|(_, operator, _)| operator) {
            self.nodes = None;
            self.known_nodes.clear();
        } else if self.nodes.is_none() {
            let nodes = live::nodes(cx);
            let observing = cx.observe(&nodes, |this, _, cx| this.read_nodes(cx));
            self.nodes = Some((nodes, observing));
            self.read_nodes(cx);
        }
        if let Some((_, _, membership)) = me {
            let members = self.members.read(cx);
            let admin = match members.state() {
                _ if !members.for_current_session(cx) => None,
                LiveState::Loaded(members) => Some(project_admin(members, membership)),
                LiveState::Empty => Some(false),
                LiveState::Failed(_) if members.refused() => Some(false),
                LiveState::Failed(_) | LiveState::Loading | LiveState::SignedOut => None,
            };
            if self.admin == Some(true) && admin == Some(false) {
                self.cancel_deploy(cx);
                self.keep_changes(cx);
                self.access_generation += 1;
                self.close_dialogs = true;
                self.close_canvas();
                self.adding.close();
                self.pause = None;
            }
            let granted = self.admin != Some(true) && admin == Some(true);
            if admin.is_some() {
                self.admin = admin;
            }
            if admin == Some(true) && self.databases.is_none() {
                let (organisation, project) = self.place;
                let databases = live::databases(organisation, project, cx);
                let observe = cx.observe(&databases, |this, _, cx| this.read_databases(cx));
                self.databases = Some((databases, observe));
                self.read_databases(cx);
            } else if admin == Some(false) {
                self.databases = None;
                self.known_databases = None;
            }
            if granted {
                if let Some((databases, _)) = &self.databases {
                    if databases.read(cx).refused() {
                        databases.update(cx, |databases, cx| databases.reload(cx));
                    }
                }
                if self.things.read(cx).refused() {
                    self.things.update(cx, |things, cx| things.reload(cx));
                    self.saved.update(cx, |saved, cx| saved.reload(cx));
                }
                if self.places.waiting_for_layout() {
                    self.read_places(cx);
                }
            }
            if self.can_change(cx) {
                self.resume_save(cx);
            }
        }
        self.draw(cx);
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let things = self.things.read(cx);
        let finished = matches!(
            things.state(),
            LiveState::Loaded(_) | LiveState::Empty | LiveState::Failed(_)
        );
        match things.state() {
            LiveState::Loaded(things) => {
                self.known = Some((things.clone(), now()));
                self.lost = false;
                self.settle_planned(cx);
                self.resume_save(cx);
            }
            LiveState::Failed(_) if things.refused() => {
                // Access can change while this screen is open. Keep local drafts.
                self.known = None;
                self.lost = true;
                self.close_canvas();
            }
            LiveState::Failed(_) => self.lost = true,
            _ => {}
        }
        self.draw(cx);
        if finished {
            self.deploy_read(false, cx);
        }
    }

    /// Takes in what members report. A read that fails says nothing new.
    fn read_apps(&mut self, cx: &mut Context<Self>) {
        let apps = self.apps.read(cx);
        if let Some(shown) = apps.state().loaded() {
            let reported = shown.items.iter().filter(|app| app.reported_at.is_some());
            self.reported = reported.map(|app| app.id).collect();
        } else if apps.refused() {
            self.reported.clear();
        }
        self.draw(cx);
    }

    fn read_nodes(&mut self, cx: &mut Context<Self>) {
        if let Some((nodes, _)) = &self.nodes {
            let nodes = nodes.read(cx);
            if let Some(current) = nodes.state().loaded() {
                self.known_nodes.clone_from(current);
            } else if nodes.refused() || matches!(nodes.state(), LiveState::Empty) {
                self.known_nodes.clear();
            }
        }
        self.draw(cx);
    }

    /// Where the project's blocks already stand.
    fn shown(&self, cx: &App) -> BTreeMap<Thing, BlockPosition> {
        let Some(drawn) = &self.drawn else {
            return BTreeMap::new();
        };
        let canvas = drawn.view.read(cx).canvas();
        let blocks = drawn.blocks.all();
        blocks
            .filter(|(thing, block)| !self.is_planned(*thing) && !drawn.blocks.is_part(*block))
            .filter_map(|(thing, block)| Some((thing, canvas.block_position(block)?)))
            .collect()
    }

    fn read_places(&mut self, cx: &mut Context<Self>) {
        if self.admin != Some(true) {
            return;
        }
        match self.saved.read(cx).state() {
            LiveState::Loaded(places) => {
                let places = places.clone();
                self.asked = true;
                let shown = self.shown(cx);
                self.places.read(places.as_deref(), &shown);
                self.keep_moves(cx);
                if !self.places.unsaved() {
                    self.unsaved = None;
                }
                self.resume_save(cx);
                self.draw(cx);
            }
            LiveState::Failed(_) => {
                self.asked = true;
                self.places.delayed();
                cx.notify();
            }
            _ => {}
        }
    }

    /// Picks up a pending save once both access and the shared layout are known.
    fn resume_save(&mut self, cx: &mut Context<Self>) {
        if self.saved.read(cx).state().has_answered()
            && self.unsaved.as_ref().is_none_or(|(_, later)| *later)
        {
            self.send(cx);
        }
    }

    /// Saves once the moves have stopped for a moment.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.pause = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = this.update(cx, |this, cx| {
                this.pause = None;
                this.save(cx);
            });
        }));
    }

    fn keep_moves(&self, cx: &App) {
        if let Some(account) = self.owner(cx) {
            self.session
                .read(cx)
                .keep_moves(account, self.place, self.places.draft().as_deref());
        }
    }

    /// Saves what still waits when this screen goes away.
    fn save_rest(&mut self, cx: &mut App) {
        if self.unsaved.is_some() || !self.can_change(cx) {
            return;
        }
        let (organisation, project) = self.place;
        self.places.leave();
        while let Some(places) = self.places.send() {
            if api::place_blocks(organisation, project, places, |_| {}, cx).is_err() {
                return;
            }
            self.places.leave();
        }
    }

    /// Saves what was moved. Where that could undo what others arranged, the
    /// places are read again first, and [`Self::read_places`] sends it.
    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.can_change(cx) {
            return;
        }
        if self.pause.is_none() && self.places.unsure() {
            self.saved.update(cx, |saved, cx| saved.reload(cx));
        } else {
            self.send(cx);
        }
    }

    /// Sends what was moved, unless a save is on its way or more moves may
    /// follow. The next one then takes along what moved meanwhile.
    fn send(&mut self, cx: &mut Context<Self>) {
        if self.pause.is_some() || !self.can_change(cx) {
            return;
        }
        let Some(places) = self.places.send() else {
            return;
        };
        let (organisation, project) = self.place;
        let saved = self.saved.downgrade();
        let reload = move |cx: &mut App| {
            let _ = saved.update(cx, |saved, cx| saved.reload(cx));
        };
        match api::place_blocks(organisation, project, places, reload, cx) {
            Ok(id) => self.saving = Some(id),
            Err(wording) => {
                self.places.sent(false);
                self.unsaved = Some((wording, false));
            }
        }
        cx.notify();
    }

    /// Follows the save that is on its way.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let mutations = Mutations::global(cx);
        let Some(id) = self.saving else {
            return;
        };
        let failed = match mutations.read(cx).state(id) {
            Some(MutationState::Sending) => return,
            Some(MutationState::Failed(error)) => {
                Some((errors::describe(error), error.is_transient()))
            }
            Some(MutationState::Done(_)) | None => None,
        };
        self.saving = None;
        self.places.sent(failed.is_none());
        self.keep_moves(cx);
        self.unsaved = failed;
        mutations.update(cx, |mutations, _| mutations.forget(id));
        if self.unsaved.is_none() {
            self.draw(cx);
            self.save(cx);
        }
        cx.notify();
    }

    fn read_databases(&mut self, cx: &mut Context<Self>) {
        let mut finished = false;
        if let Some((databases, _)) = &self.databases {
            let databases = databases.read(cx);
            finished = matches!(
                databases.state(),
                LiveState::Loaded(_) | LiveState::Empty | LiveState::Failed(_)
            );
            match databases.state() {
                _ if !databases.for_current_session(cx) => {}
                LiveState::Loaded(items) => self.known_databases = Some(items.clone()),
                LiveState::Empty => self.known_databases = Some(Vec::new()),
                _ if databases.refused() => self.known_databases = None,
                _ => {}
            }
        }
        self.draw(cx);
        if finished {
            self.deploy_read(true, cx);
        }
    }

    pub(super) fn databases(&self) -> Option<&[DatabaseResource]> {
        self.known_databases.as_deref()
    }

    pub(super) fn databases_current(&self, cx: &App) -> bool {
        self.databases.as_ref().is_some_and(|(databases, _)| {
            let databases = databases.read(cx);
            databases.for_current_session(cx) && databases.state().has_answered()
        })
    }

    /// What the canvas shows, including a service that is being planned.
    pub(super) fn map(&self, cx: &App) -> Map {
        let Some((things, _)) = &self.known else {
            return Map::default();
        };
        let mut map = Map::new(Answers {
            services: &things.services,
            vms: &things.vms,
            volumes: &things.volumes,
            databases: self.databases().unwrap_or_default(),
            databases_unknown: !self.databases_current(cx),
            routes: &things.routes,
            secrets: &things.secrets,
            hostnames: Some(&things.hostnames),
            nodes: &self.known_nodes,
        });
        for service in &self.reported {
            map.report(*service);
        }
        for (id, block) in self.adding.blocks() {
            map.blocks.insert(Thing::Service(id), block.clone());
            map.planned.insert(Thing::Service(id));
        }
        map.mark_new(self.places.saved());
        map
    }

    fn is_planned(&self, thing: Thing) -> bool {
        matches!(thing, Thing::Service(id) if self.adding.has(id))
    }

    /// The project was read. A planned service that it has now is one like the
    /// others, and its place is saved with theirs.
    fn settle_planned(&mut self, cx: &mut Context<Self>) {
        let Some((things, _)) = &self.known else {
            return;
        };
        let services = things.services.iter().map(|one| one.id);
        let there = self.adding.read(services, cx);
        if there.is_empty() {
            return;
        }
        let shown = self.shown(cx);
        self.places
            .moved(there.iter().map(|(id, _)| Thing::Service(*id)), &shown);
        self.keep_moves(cx);
        self.save_soon(cx);
        self.tell_made(&there, cx);
    }

    /// Makes the canvas the same as what is known.
    pub(super) fn draw(&mut self, cx: &mut Context<Self>) {
        self.draw_after_move(&BTreeMap::new(), cx);
    }

    fn draw_after_move(&mut self, moved: &BTreeMap<Thing, BlockPosition>, cx: &mut Context<Self>) {
        let unavailable = self.change_unavailable(cx);
        let allowed = self.can_change(cx);
        if allowed {
            self.find_changes(cx);
        }
        if let Some((_, panel)) = &self.panel {
            panel.update(cx, |panel, cx| {
                panel.set_change_unavailable(unavailable, cx)
            });
        }
        if let Some(form) = self.adding.form() {
            form.update(cx, |form, cx| form.set_canvas_changes(allowed, cx));
        }
        let map = self.map(cx);
        let shows = map.clone();
        let bases_known = self
            .databases
            .as_ref()
            .is_none_or(|(databases, _)| !matches!(databases.read(cx).state(), LiveState::Loading));

        if let Some(drawn) = &mut self.drawn {
            drawn.blocks.set_stale_reason(unavailable);
            let add = Command {
                name: ADD,
                label: words::NEW_SERVICE.into(),
                answer: unavailable.map_or(Ok(()), |why| Err(Refusal::new(why))),
            };
            let view = &drawn.view;
            view.update(cx, |view, _| view.set_commands(vec![add]));
            let (blocks, mut places) = (&mut drawn.blocks, self.places.all());
            let chosen = self.adding.at.take();
            places.extend(chosen.map(|(id, at)| (Thing::Service(id), at)));
            let shown = drawn.view.update(cx, |view, cx| {
                view.update(cx, |canvas| {
                    blocks.show_after_move(map, &places, moved, canvas)?;
                    if bases_known {
                        blocks.keep_layout(canvas);
                    }
                    Ok::<_, crate::canvas::Refusal>(())
                })
            });
            // The canvas and what it knows differ, so it starts again.
            if shown.is_err() {
                self.drawn = None;
            }
        }
        self.finish_removals(cx);
        if self.can_change(cx) && self.databases_current(cx) {
            self.draw_changes(&shows, cx);
        }
        cx.notify();
    }

    /// The canvas, made when it is first on screen.
    fn canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<CanvasView> {
        if self.drawn.is_none() {
            let (blocks, canvas) = ProjectBlocks::canvas();
            let view = cx.new(|cx| {
                let mut view = CanvasView::new(canvas, window, cx);
                view.report_clicks = true;
                view.reflows_vertical_overlaps = true;
                view.start_inset(kit::measure::CANVAS_START, kit::measure::CANVAS_START);
                view
            });
            let events = cx.subscribe_in(&view, window, Self::on_canvas);
            // The first service was made, and the keyboard was beside its form.
            if self.empty.is_focused(window) {
                window.focus(&view.focus_handle(cx), cx);
            }
            self.drawn = Some(Drawn {
                blocks,
                view,
                appearance: None,
                _events: events,
            });
            self.draw(cx);
            if let Some(id) = self.adding.opened() {
                self.select(Thing::Service(id), cx);
            }
        }
        let progress = self.block_progress();
        let drawn = self.drawn.as_mut().expect("an empty canvas shows any map");
        drawn
            .blocks
            .set_details_in_canvas(kit::is_narrow(window, cx));
        let shown = kit::theme::shown(cx);
        if drawn.appearance.replace(shown) != Some(shown) {
            let view = &drawn.view;
            view.update(cx, |view, cx| view.set_appearance(shown, cx));
        }
        if drawn.blocks.set_progress(progress) {
            drawn.view.update(cx, |view, cx| view.refresh(cx));
        }
        drawn.view.clone()
    }

    fn on_canvas(
        &mut self,
        _: &Entity<CanvasView>,
        event: &CanvasEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.admin != Some(true) {
            return;
        }
        let Some(drawn) = &self.drawn else {
            return;
        };
        match event {
            CanvasEvent::Open(block) | CanvasEvent::Clicked(block) => {
                let clicked = matches!(event, CanvasEvent::Clicked(_));
                let to = drawn.blocks.thing(*block);
                if kit::is_narrow(window, cx) {
                    if let Some(thing) = to.filter(|thing| !self.is_planned(*thing)) {
                        self.select(thing, cx);
                        self.narrow_details = Some(thing);
                        cx.notify();
                        return;
                    }
                }
                if clicked {
                    return;
                }
                if let Some(Thing::Service(id)) = to.filter(|thing| self.is_planned(*thing)) {
                    self.adding.open(id, Some(window), cx);
                    cx.notify();
                    return;
                }
                if let Some(to) = to.and_then(|thing| self.screen(thing)) {
                    (self.navigate)(to, window, cx);
                }
            }
            CanvasEvent::Moved(blocks) | CanvasEvent::Placed(blocks) => {
                if !self.can_change(cx) {
                    self.draw(cx);
                    return;
                }
                let canvas = drawn.view.read(cx).canvas();
                let requested: BTreeMap<_, _> = blocks
                    .iter()
                    .filter_map(|&block| {
                        Some((drawn.blocks.thing(block)?, canvas.block_position(block)?))
                    })
                    .collect();
                self.draw_after_move(&requested, cx);
                let shown = self.shown(cx);
                // A service being planned has a place on this canvas before
                // it has one in the project.
                let moved: Vec<_> = requested
                    .keys()
                    .copied()
                    .filter(|thing| shown.contains_key(thing))
                    .collect();
                if !moved.is_empty() {
                    self.places.moved(moved, &shown);
                    self.keep_moves(cx);
                    self.save_soon(cx);
                }
                if let (CanvasEvent::Placed(_), Some(drawn)) = (event, &self.drawn) {
                    drawn
                        .view
                        .update(cx, |view, cx| view.say_placed(blocks, cx));
                }
                cx.notify();
            }
            CanvasEvent::BlockCommand { name, block } if *name == COPY => {
                let thing = drawn.blocks.thing(*block);
                let map = self.map(cx);
                if let Some(address) = thing.and_then(|thing| map.addresses.get(&thing)) {
                    kit::copy(&address.copied, cx);
                }
            }
            CanvasEvent::Command { name, at } if *name == ADD => self.add(Some(*at), window, cx),
            CanvasEvent::Drafted(line) => self.drafted(*line, window, cx),
            CanvasEvent::Removing(_) | CanvasEvent::Withdrawn
                if self.can_change(cx) && self.databases_current(cx) =>
            {
                self.redrawn(cx)
            }
            CanvasEvent::Removing(_) | CanvasEvent::Withdrawn => cx.notify(),
            CanvasEvent::Selected => {
                if self.selected(cx) != self.narrow_details {
                    self.narrow_details = None;
                }
                self.follow_selection(cx);
                cx.notify();
            }
            CanvasEvent::Remove(block) => {
                if let Some(thing) = drawn.blocks.thing(*block) {
                    if let Thing::Service(id) = thing {
                        if self.adding.is_added(id) && self.can_change(cx) {
                            self.adding.take_back(id);
                            self.draw(cx);
                            return;
                        }
                    }
                    self.open_removal(thing, window, cx);
                }
            }
            CanvasEvent::Folded { .. }
            | CanvasEvent::Change(_)
            | CanvasEvent::BlockCommand { .. }
            | CanvasEvent::Command { .. } => cx.notify(),
        }
    }

    /// The screen of one thing, for what has one.
    fn screen(&self, thing: Thing) -> Option<Route> {
        let (organisation, project) = self.place;
        match thing {
            Thing::Service(id) => Some(Route::Service(organisation, project, id)),
            Thing::Route(id) => Some(Route::RouteDetail(organisation, project, id)),
            Thing::Vm(id) => Some(Route::Vm(organisation, project, id)),
            Thing::Database(id) => Some(Route::Database(organisation, project, id)),
            Thing::Volume(id) if self.managed_version(Thing::Volume(id)).is_some() => {
                Some(Route::Databases)
            }
            Thing::Volume(_) | Thing::Secret(_) => None,
        }
    }

    fn open_target(&self, thing: Thing) -> Option<(Id, Route)> {
        let to = self.screen(thing).filter(|_| !self.is_planned(thing))?;
        let id = match thing {
            Thing::Route(id)
            | Thing::Service(id)
            | Thing::Vm(id)
            | Thing::Volume(id)
            | Thing::Database(id) => id,
            Thing::Secret(_) => return None,
        };
        Some((id, to))
    }

    fn open(&self, thing: Thing, label: &str) -> Option<AnyElement> {
        let (id, to) = self.open_target(thing)?;
        let navigate = self.navigate.clone();
        let storage = matches!(to, Route::Databases | Route::Database(..));
        let button = kit::action(
            ElementId::Name(format!("open-{id}").into()),
            if storage {
                words::OPEN_STORAGE
            } else {
                words::OPEN
            },
            Some(if storage {
                format!("Open {label} in Storage")
            } else {
                words::open(label)
            }),
            true,
            move |_, window, cx| navigate(to, window, cx),
        );
        Some(button.into_any_element())
    }

    fn views(&self, cx: &Context<Self>) -> AnyElement {
        kit::views(
            "views",
            words::SHOW_AS,
            [words::CANVAS, words::LIST],
            usize::from(self.list),
            cx.listener(|this, chosen: &usize, _, cx| {
                this.list = *chosen == 1;
                cx.notify();
            }),
        )
        .into_any_element()
    }

    /// The switch is beside the drawing, or below the list when it is open.
    pub fn tools(&mut self, cx: &mut Context<Self>) -> AnyElement {
        kit::bar("project-views")
            .when(
                self.list && self.admin == Some(true) && self.known.is_some(),
                |bar| bar.child(self.views(cx)),
            )
            .into_any_element()
    }

    fn canvas_actions(&self, cx: &Context<Self>) -> kit::canvas_controls::Actions {
        let for_list = cx.weak_entity();
        let for_add = for_list.clone();
        kit::canvas_controls::Actions {
            views: words::SHOW_AS,
            canvas: words::CANVAS,
            list: words::LIST,
            new: words::NEW,
            new_name: words::NEW_SERVICE,
            enabled: self.can_change(cx),
            primary: !self.has_waiting(),
            show_list: Rc::new(move |_, cx| {
                let _ = for_list.update(cx, |this, cx| {
                    this.list = true;
                    cx.notify();
                });
            }),
            add: Rc::new(move |window, cx| {
                let _ = for_add.update(cx, |this, cx| this.add(None, window, cx));
            }),
        }
    }

    fn canvas_tools(view: &Entity<CanvasView>, cx: &App) -> Vec<Vec<kit::canvas_controls::Tool>> {
        use gpui_kit::assets::IconName;
        use kit::canvas_controls::Tool;
        let tool = |id, name, icon, change: fn(&mut CanvasView, &mut Context<CanvasView>)| {
            let view = view.clone();
            Tool {
                id,
                name,
                icon,
                on_press: Rc::new(move |_, cx| view.update(cx, change)),
            }
        };
        let zoom = vec![
            tool("zoom-in", words::ZOOM_IN, IconName::Plus, |view, cx| {
                view.zoom_by(1.25, cx)
            }),
            tool("zoom-out", words::ZOOM_OUT, IconName::Minus, |view, cx| {
                view.zoom_by(0.8, cx)
            }),
            tool(
                "show-all",
                words::SHOW_ALL,
                IconName::Maximize,
                CanvasView::fit,
            ),
        ];
        let undo = view.read(cx).canvas().can_undo().then(|| {
            vec![tool(
                "undo-canvas",
                words::UNDO,
                IconName::Undo,
                CanvasView::undo,
            )]
        });
        std::iter::once(zoom).chain(undo).collect()
    }

    /// Whether the canvas is on screen, and not the list or a message.
    fn shows_canvas(&self, _cx: &App) -> bool {
        let known = self.known.as_ref();
        let coming = self.adding.blocks().next().is_some();
        let has_databases = self
            .databases()
            .is_some_and(|databases| !databases.is_empty());
        let filled = known.is_some_and(|(things, _)| coming || has_databases || !things.is_empty());
        self.admin == Some(true) && !self.list && filled
    }

    /// Said while a move is not saved, or not kept on this cluster.
    fn unsaved(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A save waits until it is known where others put the blocks.
        let unread = match self.saved.read(cx).state() {
            LiveState::Failed(wording) if self.places.waiting() => Some(wording),
            _ => None,
        };
        let failed = self.unsaved.as_ref().map(|(wording, _)| wording).or(unread);
        let texts = match failed {
            Some(wording) => vec![words::NOT_SAVED.into(), wording.what.to_string()],
            None if self.places.only_here() => vec![words::NOT_KEPT.into()],
            None => return None,
        };
        let again = failed.is_some().then(|| {
            let again = cx.listener(|this, _, _, cx| {
                this.unsaved = None;
                this.pause = None;
                if this.places.waiting() {
                    this.saved.update(cx, |saved, cx| saved.reload(cx));
                } else {
                    this.save(cx);
                }
                cx.notify();
            });
            kit::button("save-again", text::TRY_AGAIN, again)
        });
        let note = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_4()
            .px_6()
            .pb_4()
            .child(kit::note("unsaved", texts, cx))
            .children(again);
        Some(note.into_any_element())
    }

    /// Said above what is known while the API does not answer.
    fn old(&self, since: u64, cx: &mut Context<Self>) -> impl IntoElement {
        let what = match (self.session.read(cx).state(), self.things.read(cx).state()) {
            (SessionState::ConnectionLost(wording), _) | (_, LiveState::Failed(wording)) => {
                wording.what.to_string()
            }
            _ => words::READING_AGAIN.into(),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_4()
            .px_6()
            .pb_4()
            .child(kit::announcement("old-said", what.clone()))
            .child(kit::note("old", vec![words::old(since), what], cx))
            .child(kit::button(
                "read-again",
                text::TRY_AGAIN,
                cx.listener(|this, _, _, cx| this.read_again(cx)),
            ))
    }

    /// Reads again what did not answer.
    fn read_again(&mut self, cx: &mut Context<Self>) {
        if self.session.read(cx).is_reconnecting() {
            // Everything is read again once the session is back.
            let session = self.session.clone();
            session.update(cx, |session, cx| session.retry_connection(cx));
            return;
        }
        if self.admin != Some(true) || self.access_note(cx).is_some() {
            self.ask_again(cx);
            return;
        }
        self.things.update(cx, |things, cx| things.reload(cx));
        if self.known.is_none() {
            // Drawn before the places are known, the blocks would jump.
            self.asked = false;
            self.saved.update(cx, |saved, cx| saved.reload(cx));
        }
        self.ask_again(cx);
    }

    /// Asks again for what this person was refused: they may have been let in
    /// since. A refused read is not repeated by itself.
    fn ask_again(&mut self, cx: &mut Context<Self>) {
        if self.admin != Some(true) || self.access_note(cx).is_some() {
            self.members.update(cx, |members, cx| members.reload(cx));
        }
        if self.project.read(cx).refused() {
            self.project.update(cx, |project, cx| project.reload(cx));
        }
    }

    /// Someone comes back to this project from another screen.
    pub fn reopened(&mut self, cx: &mut Context<Self>) {
        self.members.update(cx, |members, cx| members.reload(cx));
        self.follow(cx);
    }

    /// Everything in the project, by what it is.
    fn rows(&self, cx: &App) -> AnyElement {
        let map = self.map(cx);
        let part = |id, title, belongs: fn(&Thing) -> bool| {
            let rows: Vec<_> = map
                .blocks
                .iter()
                .filter(|(thing, _)| belongs(thing))
                .map(|(thing, block)| {
                    let facts = block.rows.iter().filter_map(|row| match row {
                        BlockRow::Text { name, value } => Some(format!("{name}: {value}")),
                        BlockRow::Meter { .. } | BlockRow::Chart(_) => None,
                    });
                    let detail = block
                        .detail
                        .iter()
                        .cloned()
                        .chain(facts)
                        .collect::<Vec<_>>()
                        .join(". ");
                    let status = block
                        .state
                        .as_ref()
                        .map(|state| (state.tone, state.text.clone()));
                    let open = self.open_target(*thing);
                    let row_id = match open {
                        Some((id, _)) => format!("open-{id}"),
                        None => format!("row-{thing:?}"),
                    };
                    let state = block.state.iter().map(|state| state.text.as_str());
                    let spoken = state
                        .chain(std::iter::once(detail.as_str()))
                        .filter(|text| !text.is_empty())
                        .collect::<Vec<_>>()
                        .join(". ");
                    let spoken = format!("{}. {spoken}", block.label);
                    let description = kit::Description {
                        identity: kit::Identity::Symbol(details::symbol(*thing)),
                        name: block.label.clone(),
                        detail,
                        state: status,
                    };
                    let row = kit::Item::described(row_id, description).named(spoken);
                    if let Some((_, to)) = open {
                        let navigate = self.navigate.clone();
                        let label = if matches!(to, Route::Databases | Route::Database(..)) {
                            format!("Open {} in Storage", block.label)
                        } else {
                            words::open(&block.label)
                        };
                        row.open_as(label, Rc::new(move |window, cx| navigate(to, window, cx)))
                    } else {
                        row
                    }
                })
                .collect();
            (!rows.is_empty()).then(|| {
                let rows = kit::items(id, title, rows, cx);
                kit::section(id, title, rows, cx)
            })
        };
        kit::column("canvas-list", kit::Gap::Sections)
            .children(part("addresses", words::ADDRESSES, |thing| {
                matches!(thing, Thing::Route(_))
            }))
            .children(part("services", words::SERVICES, |thing| {
                matches!(thing, Thing::Service(_))
            }))
            .children(part("vms", words::VMS, |thing| {
                matches!(thing, Thing::Vm(_))
            }))
            .children(part("volumes", words::VOLUMES, |thing| {
                matches!(thing, Thing::Volume(_))
            }))
            .children(part("databases", words::DATABASES, |thing| {
                matches!(thing, Thing::Database(_))
            }))
            .children(part("secrets", words::SECRETS, |thing| {
                matches!(thing, Thing::Secret(_))
            }))
            .into_any_element()
    }

    /// The only thing selected on the canvas.
    fn selected(&self, cx: &App) -> Option<Thing> {
        let drawn = self.drawn.as_ref()?;
        let mut selection = drawn.view.read(cx).selection();
        let block = selection.next().filter(|_| selection.next().is_none())?;
        drawn.blocks.thing(block)
    }

    /// How full a volume is, and what a person can do with it.
    fn volume(&self, thing: Thing, name: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Thing::Volume(id) = thing else {
            return None;
        };
        let (things, _) = self.known.as_ref()?;
        let volume = things.volumes.iter().find(|volume| volume.id == id)?;
        let manager = words::manager(&volume.managed_by);
        let database = self.databases().is_some_and(|databases| {
            databases
                .iter()
                .any(|database| database.id == id && database.runtime.is_some())
        });
        let unknown = !self.databases_current(cx);
        let used = self.uses(id, things);
        let space = screens::volume::space(volume, cx);
        let (organisation, project) = self.place;
        let button =
            |key: &'static str, label, spoken: String, dialog: VolumeDialog, unused: bool| {
                let things = self.things.clone();
                let subject = screens::volume::Subject {
                    volume: volume.clone(),
                    name: name.into(),
                    newest: Self::newest(id, unused, cx),
                    reload: Rc::new(move |cx: &mut App| {
                        things.update(cx, |things, cx| things.reload(cx));
                        live::reload_volumes(organisation, project, cx);
                    }),
                };
                let open = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    dialog(subject.clone(), window, cx);
                };
                let reason = manager
                    .map(words::changed_there)
                    .or_else(|| database.then(|| words::DATABASE_DATA.into()))
                    .or_else(|| unknown.then(|| words::VOLUME_DATABASE_UNKNOWN.into()));
                let spoken = reason.map_or(spoken.clone(), |reason| format!("{spoken}. {reason}"));
                kit::action(
                    key,
                    label,
                    Some(spoken),
                    self.can_change(cx) && manager.is_none() && !database && !unknown,
                    open,
                )
                .into_any_element()
            };
        let mut buttons = Vec::new();
        if volumes::grows(volume) || manager.is_some() || database || unknown {
            let spoken = volume_words::grow_name(name);
            let grow = screens::volume::grow;
            buttons.push(button("grow", volume_words::GROW, spoken, grow, false));
        }
        if volumes::changes(volume) || manager.is_some() || database || unknown {
            let spoken = volume_words::named(volume_words::RENAME, name);
            let rename = screens::volume::rename;
            buttons.push(button(
                "rename",
                volume_words::RENAME,
                spoken,
                rename,
                false,
            ));
        }
        let removes = volumes::removes(volume, used)
            || (volumes::changes(volume)
                && volume.drift.is_none()
                && self.uses_will_be_released(Thing::Volume(id), cx));
        if removes || manager.is_some() || database || unknown {
            let spoken = volume_words::named(volume_words::REMOVE, name);
            let remove = super::removals::open_volume_removal;
            buttons.push(button("remove", volume_words::REMOVE, spoken, remove, true));
        }
        let in_use =
            !database && !unknown && !removes && volumes::changes(volume) && volume.drift.is_none();
        let in_use =
            in_use.then(|| kit::paragraphs("in-use", vec![volume_words::IN_USE.into()], cx));
        let buttons = (!buttons.is_empty()).then(|| kit::row("volume-actions", buttons));
        let part = div().flex().flex_col().gap_3().children(space);
        Some(part.children(buttons).children(in_use).into_any_element())
    }

    /// Whether something names a volume, or is about to: the edit of a service
    /// does not ask whether the volume is still there.
    pub(super) fn uses(&self, volume: Id, things: &ProjectThings) -> bool {
        uses_volume(volume, &things.services, &things.vms) || self.waiting.attaches(volume)
    }

    /// Reads a volume as it is by then. With `unused`, there is none once
    /// something uses it.
    fn newest(id: Id, unused: bool, cx: &Context<Self>) -> screens::volume::Newest {
        let canvas = cx.weak_entity();
        Rc::new(move |cx| {
            let canvas = canvas.upgrade()?;
            let canvas = canvas.read(cx);
            if !canvas.can_change(cx) {
                return None;
            }
            let (things, _) = canvas.known.as_ref()?;
            let used = !canvas.databases_current(cx)
                || canvas
                    .databases()
                    .is_some_and(|dbs| dbs.iter().any(|db| db.id == id && db.runtime.is_some()))
                || (unused && canvas.uses(id, things));
            let volume = things.volumes.iter().find(|volume| volume.id == id);
            volume.filter(|_| !used).cloned()
        })
    }

    /// The panel of a service. It stays as long as the service is selected,
    /// with what was opened in it.
    fn service(
        &mut self,
        id: Id,
        full: bool,
        first: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.panel.as_ref().is_none_or(|(shown, _)| *shown != id) {
            self.remember_panel_tab(cx);
            let (organisation, project) = self.place;
            let canvas = cx.weak_entity();
            let close = move |window: &mut Window, cx: &mut App| Self::close(&canvas, window, cx);
            let place = (organisation, project, id);
            let panel = service_panel::open(place, self.navigate.clone(), Rc::new(close), cx);
            let canvas = cx.weak_entity();
            let access = canvas.clone();
            panel.update(cx, |panel, _| {
                panel.restore_tab(self.panel_tab);
                panel.check_access(Rc::new(move |cx| {
                    access
                        .upgrade()
                        .is_some_and(|canvas| canvas.read(cx).can_change(cx))
                }));
                panel.offer_takeover(Rc::new(move |window, cx| {
                    let _ = canvas.update(cx, |canvas, cx| {
                        canvas.take_over(Thing::Service(id), window, cx)
                    });
                }))
            });
            if full {
                let focus = first.unwrap_or_else(|| panel.read(cx).focus_handle(cx));
                window.defer(cx, move |window, cx| window.focus(&focus, cx));
            }
            self.panel = Some((id, panel));
        }
        let (_, panel) = self.panel.as_ref().expect("just opened");
        let change_unavailable = self.change_unavailable(cx);
        let data_volumes = self.databases_current(cx).then(|| {
            self.databases()
                .unwrap_or_default()
                .iter()
                .filter(|database| database.runtime.is_some())
                .map(|database| database.id)
                .collect()
        });
        panel.update(cx, |panel, cx| {
            panel.set_change_unavailable(change_unavailable, cx);
            panel.set_database_volumes(data_volumes, cx);
        });
        kit::detail_panel::inset_panel(panel.clone(), full).into_any_element()
    }

    fn form_panel(&self, low: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let canvas = cx.weak_entity();
        let close = move |window: &mut Window, cx: &mut App| Self::close_form(&canvas, window, cx);
        self.adding.panel(close, low, cx)
    }

    /// What is beside the canvas: the form that is open, or what is known of
    /// the one block selected.
    fn remember_panel_tab(&mut self, cx: &App) {
        if let Some((_, panel)) = self.panel.take() {
            self.panel_tab = panel.read(cx).tab();
        }
    }

    fn details(
        &mut self,
        low: bool,
        first: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(form) = self.form_panel(low, cx) {
            self.remember_panel_tab(cx);
            return Some(form);
        }
        let Some(selected) = self.selected(cx) else {
            self.remember_panel_tab(cx);
            self.database_details = None;
            return None;
        };
        let narrow = kit::is_narrow(window, cx);
        if narrow && self.narrow_details != Some(selected) {
            self.remember_panel_tab(cx);
            self.database_details = None;
            return None;
        }
        self.narrow_details = Some(selected);
        if let Thing::Service(id) = selected {
            self.database_details = None;
            return Some(self.service(id, narrow, first, window, cx));
        }
        self.remember_panel_tab(cx);
        if matches!(selected, Thing::Database(_)) {
            if self.database_details.is_none() {
                let canvas = cx.weak_entity();
                let may_change = Rc::new(move |cx: &App| {
                    canvas.upgrade().is_some_and(|canvas| {
                        let canvas = canvas.read(cx);
                        canvas.can_change(cx) && canvas.databases_current(cx)
                    })
                });
                let details =
                    screens::databases::DatabasesScreen::beside_canvas(self.place, may_change, cx);
                let observe = cx.observe(&details, |_, _, cx| cx.notify());
                self.database_details = Some((details, observe));
            }
        } else {
            self.database_details = None;
        }
        self.known_details(selected, narrow, cx)
    }

    /// What can be done with a secret: it gets a new value, and one that no
    /// service uses can be deleted.
    fn secret(&self, id: Id, cx: &App) -> Option<AnyElement> {
        let (things, _) = self.known.as_ref()?;
        let secret = things.secrets.iter().find(|secret| secret.id == id)?;
        let readers = secrets::readers_of(id, &things.services);
        let (organisation, project) = self.place;
        let (place, version) = ((organisation, project, id), secret.version);
        let reload: screens::secrets::Reload =
            Rc::new(move |cx| live::reload_secrets(organisation, project, cx));
        let label = |words| Some(secret_words::named(words, &secret.name));
        let replace = {
            let note = secret_words::replacing_for_all(&secret.name, &readers);
            let reload = reload.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let (note, reload) = (note.clone(), reload.clone());
                screens::secrets::replace(place, version, note, reload, window, cx);
            }
        };
        let words = secret_words::REPLACE;
        let replace = kit::action("replace", words, label(words), self.can_change(cx), replace);
        let mut actions = vec![replace.into_any_element()];
        let removes = readers.is_empty() || self.uses_will_be_released(Thing::Secret(id), cx);
        if removes {
            let delete = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                screens::change_dialog::open_canvas_removal(Thing::Secret(id), window, cx);
            };
            let words = secret_words::DELETE;
            let delete = kit::action("delete", words, label(words), self.can_change(cx), delete);
            actions.push(delete.into_any_element());
        }
        let later =
            (!removes).then(|| kit::quiet_line("delete-later", secret_words::DELETE_LATER, cx));
        let part = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::row("secret-actions", actions))
            .children(later);
        Some(part.into_any_element())
    }

    /// What the canvas itself knows of anything but a service.
    fn known_details(
        &self,
        thing: Thing,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let map = self.map(cx);
        let shown = map.blocks.get(&thing)?;
        let rows = shown.rows.iter().filter_map(|row| match row {
            // The space of a volume is drawn by itself.
            BlockRow::Meter { .. } if matches!(thing, Thing::Volume(_)) => None,
            BlockRow::Text { name, value } | BlockRow::Meter { name, value, .. } => {
                Some((name.clone(), value.clone()))
            }
            BlockRow::Chart(_) => None,
        });
        let facts = map.facts.get(&thing).into_iter().flatten();
        let facts = facts.map(|(name, value)| ((*name).to_owned(), value.clone()));
        let facts: Vec<_> = rows.chain(facts).collect();
        let joined: Vec<_> = map
            .lines
            .iter()
            .filter_map(|line| match thing {
                from if line.from == from => Some(line.to),
                to if line.to == to => Some(line.from),
                _ => None,
            })
            .map(|other| {
                let label = map.blocks[&other].label.clone();
                let show = kit::action(
                    ElementId::Name(format!("joined-{other:?}").into()),
                    words::SHOW,
                    Some(words::show(&label)),
                    true,
                    cx.listener(move |this, _, _, cx| this.select(other, cx)),
                );
                Joined {
                    thing: other,
                    label,
                    show: show.into_any_element(),
                }
            })
            .collect();
        let about = words::about(thing, shown.detail.as_deref());
        let open = self.open(thing, &shown.label);
        let address = map.addresses.get(&thing);
        let database = match thing {
            Thing::Database(id) => {
                let (details, _) = self.database_details.as_ref()?;
                let database = self
                    .databases()?
                    .iter()
                    .find(|database| database.id == id)?;
                Some(details.read(cx).card_for(
                    database,
                    details,
                    self.can_change(cx) && self.databases_current(cx),
                    cx,
                ))
            }
            _ => None,
        };
        let standard = database.is_none();
        let parts = [
            standard.then(|| details::about(about, shown.state.as_ref(), cx)),
            database,
            address.map(details::address),
            self.volume(thing, &shown.label, cx),
            map.managed
                .get(&thing)
                .map(|manager| self.management(thing, manager, cx)),
            details::facts(facts, cx),
            details::joined(joined, cx),
            open.map(|open| div().flex().child(open).into_any_element()),
            match thing {
                Thing::Secret(id) => self.secret(id, cx),
                _ => None,
            },
        ];
        let parts = parts.into_iter().flatten().collect();
        let canvas = cx.weak_entity();
        let close = move |window: &mut Window, cx: &mut App| Self::close(&canvas, window, cx);
        let panel = kit::side_panel("details", shown.label.clone(), close, parts, cx);
        Some(kit::panel_width(div().child(panel), narrow).into_any_element())
    }

    fn managed_version(&self, thing: Thing) -> Option<(u64, bool)> {
        let things = self.known_things()?;
        let (version, manager, ready) = match thing {
            Thing::Service(id) => {
                let item = things.services.iter().find(|item| item.id == id)?;
                (
                    item.version,
                    &item.managed_by,
                    item.state == canaveral_sdk::types::PermanentState::Desired,
                )
            }
            Thing::Vm(id) => {
                let item = things.vms.iter().find(|item| item.id == id)?;
                (
                    item.version,
                    &item.managed_by,
                    item.state == canaveral_sdk::types::PermanentState::Desired,
                )
            }
            Thing::Route(id) => {
                let item = things.routes.iter().find(|item| item.id == id)?;
                (
                    item.version,
                    &item.managed_by,
                    item.state == canaveral_sdk::types::PermanentState::Desired,
                )
            }
            Thing::Volume(id) => {
                let item = things.volumes.iter().find(|item| item.id == id)?;
                (
                    item.version,
                    &item.managed_by,
                    item.state == canaveral_sdk::types::VolumeState::Desired,
                )
            }
            Thing::Database(_) | Thing::Secret(_) => return None,
        };
        words::manager(manager).map(|_| (version, ready))
    }

    fn management(&self, thing: Thing, manager: &str, cx: &Context<Self>) -> AnyElement {
        let why = words::changed_there(manager);
        let mut actions = Vec::new();
        if matches!(thing, Thing::Vm(_) | Thing::Route(_)) {
            for (id, label) in [("edit-managed", "Edit"), ("remove-managed", "Remove")] {
                let spoken = format!("{label}. {why}");
                actions.push(
                    kit::action(id, label, Some(spoken), false, |_, _, _| {}).into_any_element(),
                );
            }
        }
        let available =
            self.can_change(cx) && self.managed_version(thing).is_some_and(|(_, ready)| ready);
        actions.push(
            kit::action(
                "take-over",
                words::TAKE_OVER,
                None,
                available,
                cx.listener(move |this, _, window, cx| this.take_over(thing, window, cx)),
            )
            .into_any_element(),
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(kit::paragraphs("managed-reason", vec![why], cx))
            .child(kit::row("managed-actions", actions))
            .into_any_element()
    }

    fn managed_revision(&self, thing: Thing) -> Option<api::Revision> {
        let (version, true) = self.managed_version(thing)? else {
            return None;
        };
        let things = self.known_things()?;
        match thing {
            Thing::Service(id) => things
                .services
                .iter()
                .find(|item| item.id == id)
                .map(|item| {
                    api::Revision::of(version, serde_json::json!(item), things.specs.get(&id))
                }),
            Thing::Vm(id) => things
                .vms
                .iter()
                .find(|item| item.id == id)
                .map(|item| api::Revision::of(version, serde_json::json!(item), None)),
            Thing::Route(id) => things
                .routes
                .iter()
                .find(|item| item.id == id)
                .map(|item| api::Revision::of(version, serde_json::json!(item), None)),
            Thing::Volume(id) => things
                .volumes
                .iter()
                .find(|item| item.id == id)
                .map(|item| api::Revision::of(version, serde_json::json!(item), None)),
            Thing::Database(_) | Thing::Secret(_) => None,
        }
    }

    fn take_over(&self, thing: Thing, window: &mut Window, cx: &mut Context<Self>) {
        use screens::{
            change_dialog,
            permanent::{self, ManagementTarget, Reload, Version},
        };

        let Some(revision) = self.managed_revision(thing).filter(|_| self.can_change(cx)) else {
            return;
        };
        let (target, id) = match thing {
            Thing::Service(id) => (ManagementTarget::Workload(api::Kind::Service), id),
            Thing::Vm(id) => (ManagementTarget::Workload(api::Kind::Vm), id),
            Thing::Route(id) => (ManagementTarget::Workload(api::Kind::Route), id),
            Thing::Volume(id) => (ManagementTarget::Volume, id),
            Thing::Database(_) | Thing::Secret(_) => return,
        };
        let canvas = cx.weak_entity();
        let version: Version = Rc::new(move |cx| {
            let canvas = canvas.upgrade().ok_or(errors::REOPEN_CHANGED)?;
            let canvas = canvas.read(cx);
            canvas
                .managed_revision(thing)
                .filter(|current| canvas.can_change(cx) && revision.same_settings(current))
                .ok_or(errors::REOPEN_CHANGED)
        });
        let (organisation, project) = self.place;
        let opened_service = self
            .panel
            .as_ref()
            .filter(|(shown, _)| matches!(thing, Thing::Service(id) if *shown == id))
            .map(|(_, panel)| panel.read(cx).service().read(cx).service().downgrade());
        let reload: Reload = Rc::new(move |cx| {
            match target {
                ManagementTarget::Workload(api::Kind::Service) => {
                    live::reload_services(organisation, project, cx)
                }
                ManagementTarget::Workload(api::Kind::Vm) => {
                    live::reload_vms(organisation, project, cx)
                }
                ManagementTarget::Workload(api::Kind::Route) => {
                    live::reload_routes(organisation, project, cx)
                }
                ManagementTarget::Volume => live::reload_volumes(organisation, project, cx),
            }
            if let Some(service) = &opened_service {
                let _ = service.update(cx, |service, cx| service.reload(cx));
            }
            live::reload_things(organisation, project, cx);
        });
        let change = permanent::take_over(target, (organisation, project, id), version, reload);
        let dialog = change_dialog::open_versioned(change, Default::default(), window, cx);
        if let Some(block) = self.map(cx).blocks.get(&thing) {
            change_dialog::about(&Some(dialog.downgrade()), block.label.clone(), cx);
        }
    }

    fn access(&self, cx: &mut Context<Self>) -> AnyElement {
        let members = self.members.read(cx);
        let loading = matches!(members.state(), LiveState::Loading);
        if self.admin.is_none() && loading {
            return kit::paragraphs("checking-access", vec![words::ACCESS_LOADING.into()], cx)
                .into_any_element();
        }
        let denied = self.admin == Some(false);
        let (title, info) = if denied {
            let admins = self
                .apps
                .read(cx)
                .state()
                .loaded()
                .map(|apps| apps.admins.clone())
                .or_else(|| {
                    let members = members.state().loaded()?;
                    Some(
                        members
                            .iter()
                            .filter(|member| member.role == ProjectRole::Admin)
                            .map(|member| member.display_name.clone())
                            .collect(),
                    )
                });
            let names = if let Some(names) = admins.filter(|names| !names.is_empty()) {
                format!("Project admins: {}.", names.join(", "))
            } else {
                words::ADMIN_NAMES_UNKNOWN.into()
            };
            (words::ADMIN_ONLY, names)
        } else {
            let info = match members.state() {
                LiveState::Failed(wording) => wording.what.to_string(),
                _ => words::ADMIN_NAMES_UNKNOWN.into(),
            };
            (words::ACCESS_UNKNOWN, info)
        };
        let navigate = self.navigate.clone();
        let actions = vec![
            kit::action(
                "go-to-apps",
                words::GO_TO_APPS,
                None,
                true,
                move |_, window, cx| {
                    navigate(Route::Dashboard, window, cx);
                },
            )
            .into_any_element(),
            kit::action(
                "check-access",
                text::TRY_AGAIN,
                None,
                true,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.empty, cx);
                    this.read_again(cx);
                }),
            )
            .into_any_element(),
        ];
        div()
            .id("project-access")
            .role(Role::Group)
            .aria_label(title)
            .flex()
            .flex_col()
            .items_start()
            .w_full()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .w_full()
                    .child(kit::symbol_tile(kit::Symbol::Locked, cx))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .whitespace_normal()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(kit::paragraphs("access-details", vec![info], cx))
            .child(kit::row("access-actions", actions))
            .into_any_element()
    }
}

impl Render for ProjectCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = div().size_full().flex().flex_col();
        let padded = |content| {
            kit::scrolling(
                "content-below",
                bars::screen_inset(kit::page("canvas-content").child(content), true),
            )
        };
        // A panel that nobody sees must not go on reading.
        if !self.shows_canvas(cx) {
            self.remember_panel_tab(cx);
            self.database_details = None;
        }
        if std::mem::take(&mut self.close_dialogs) {
            if kit::has_dialog(window, cx) {
                kit::close_dialog(window, cx);
            }
            if self.admin != Some(true) {
                window.focus(&self.empty, cx);
            }
        }
        if self.adding.opened().is_some() && !self.may_add() {
            self.adding.close();
            self.draw(cx);
        }
        // What is typed in the form shows on the canvas at once.
        if self.adding.follow(cx) {
            self.draw(cx);
        }
        let session = self.session.read(cx);
        let kept = session.is_reconnecting() && self.known.is_some() && self.admin == Some(true);
        if session.state().me().is_none() && !kept {
            let content = screens::signed_out(&self.session, cx);
            return frame.child(padded(content));
        }
        self.project.read(cx).displayed();
        self.members.read(cx).displayed();
        if self.admin != Some(true) {
            return frame.child(
                div()
                    .id("access-panel")
                    .track_focus(&self.empty)
                    .child(padded(self.access(cx))),
            );
        }
        self.things.read(cx).displayed();
        self.apps.read(cx).displayed();
        if let Some((nodes, _)) = &self.nodes {
            nodes.read(cx).displayed();
        }
        if self.shows_canvas(cx) {
            self.saved.read(cx).displayed();
        }
        let (known, since) = match &self.known {
            Some((things, since)) if self.asked => (things, *since),
            _ => {
                let state = match self.things.read(cx).state() {
                    LiveState::Failed(wording) => LiveState::<()>::Failed(wording.clone()),
                    _ => LiveState::Loading,
                };
                let content = kit::live(
                    "project-things",
                    &state,
                    kit::LiveText {
                        loading: words::LOADING,
                        empty: Vec::new(),
                    },
                    cx.listener(|this, _, _, cx| this.read_again(cx)),
                    |()| div().into_any_element(),
                    cx,
                )
                .into_any_element();
                return frame.child(padded(content));
            }
        };
        let canvas = self.shows_canvas(cx);
        let empty = known.is_empty()
            && self.databases().is_none_or(<[DatabaseResource]>::is_empty)
            && self.adding.blocks().next().is_none();
        let frame = frame.when(self.lost, |frame| frame.child(self.old(since, cx)));
        let database_note = if self.databases_current(cx) {
            None
        } else if self.databases().is_some() {
            Some(words::DATABASES_OLD)
        } else {
            self.databases
                .as_ref()
                .map(|(databases, _)| match databases.read(cx).state() {
                    LiveState::Loading => words::DATABASES_LOADING,
                    _ => words::DATABASES_UNKNOWN,
                })
        };
        let frame = frame.children(self.access_note(cx).map(|note| {
            let again = (note == words::ACCESS_UNKNOWN).then(|| {
                kit::button(
                    "check-access",
                    text::TRY_AGAIN,
                    cx.listener(|this, _, _, cx| this.read_again(cx)),
                )
            });
            div()
                .px_6()
                .pb_2()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(kit::status("access-check", Tone::Warning, note, cx).wraps())
                .child(kit::announcement("project-access-said", note))
                .children(again)
        }));
        let frame = frame.children(
            database_note.map(|note| kit::note("databases-unknown", vec![note.into()], cx)),
        );
        if empty {
            let service = kit::Symbol::Kind(Kind::Service);
            let add = self.may_add().then(|| self.add_button(cx));
            let title = if self.databases().is_some() {
                words::EMPTY
            } else {
                words::EMPTY_WHILE_READING
            };
            let content = kit::empty("empty", service, title, words::EMPTY_THEN, add, cx);
            let content = div()
                .id("empty-project")
                .role(Role::Group)
                .aria_label(title)
                .track_focus(&self.empty)
                .size_full()
                .flex()
                .flex_col()
                .child(padded(content.into_any_element()));
            return frame.child(kit::split(content, None));
        }
        if !canvas {
            return frame.child(self.tools(cx)).child(padded(self.rows(cx)));
        }
        let frame = frame.children(self.unsaved(cx));
        let low = kit::is_low(window, cx);
        // The keys of the canvas are of no use while the form is filled in, and
        // it needs all the room there is.
        if self.adding.opened().is_some() && kit::is_narrow(window, cx) {
            self.remember_panel_tab(cx);
            let form = self.form_panel(low, cx);
            let form = div().size_full().flex().justify_center().children(form);
            return frame
                .children(kit::canvas_controls::over_panel(self.floating_changes(cx)))
                .child(kit::split(form, None));
        }
        let view = self.canvas(window, cx);
        let actions = self.canvas_actions(cx);
        let tools = Self::canvas_tools(&view, cx);
        let changes = self.floating_changes(cx);
        let overlay = view.downgrade();
        let view = div()
            .size_full()
            .when(!self.can_change(cx), |canvas| {
                canvas.opacity(kit::system::faded(0.5, cx))
            })
            .child(view);
        let narrow = kit::is_narrow(window, cx);
        let short_service = match self.narrow_details {
            Some(Thing::Service(id))
                if low && narrow && self.selected(cx) == self.narrow_details =>
            {
                Some(id)
            }
            _ => None,
        };
        let waiting = short_service
            .is_some()
            .then(|| kit::canvas_controls::over_panel(self.floating_changes(cx)))
            .flatten();
        let first = (low && waiting.is_some()).then(|| self.narrow_waiting_focus.clone());
        let details = self.details(low, first, window, cx);
        if let Some(id) = short_service {
            let canvas = cx.weak_entity();
            let bar = waiting.map(|bar| {
                let name = self.service_name(id);
                div()
                    .id("waiting-changes")
                    .test_support()
                    .role(Role::Group)
                    // The bar says by itself what waits, so only the service here.
                    .aria_label(name)
                    .track_focus(&self.narrow_waiting_focus)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            Self::close(&canvas, window, cx);
                            cx.stop_propagation();
                        }
                    })
                    .child(bar)
                    .into_any_element()
            });
            let panel_has_focus = self.panel.as_ref().is_some_and(|(_, panel)| {
                panel.read(cx).focus_handle(cx).contains_focused(window, cx)
            });
            return frame.child(kit::scrolling_page(
                "narrow-service-details",
                bar,
                div().size_full().children(details),
                panel_has_focus,
            ));
        }
        if narrow && details.is_some() {
            return frame
                .children(kit::canvas_controls::over_panel(changes))
                .child(div().flex_1().min_h_0().flex().children(details));
        }
        let drawing = kit::canvas_controls::viewport(
            view,
            actions,
            changes,
            tools,
            move |top, tools, cx| {
                let _ = overlay.update(cx, |view, cx| view.set_controls(top, tools, cx));
            },
            (details.is_some(), window),
            cx,
        );
        frame.child(kit::split(drawing, details))
    }
}
