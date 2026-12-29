//! A project as its admins see it first: everything in it on a canvas, or in
//! a list. What the canvas shows is what the API answered last. When the API
//! stops answering, that stays, dimmed and with the time it is from. It goes
//! as soon as the API says that this person may not see it any more.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    time::Duration,
};
use web_time::{SystemTime, UNIX_EPOCH};

use canaveral_sdk::types::{CanvasPlace, Id, Node, Project, ProjectMember, ShownApps};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, AppContext as _, ClickEvent, Context,
    ElementId, Entity, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, WeakEntity, Window,
};

use super::{
    adding::Adding,
    applying::Waiting,
    details::{self, Joined},
    layout::covers,
    map::{uses_volume, Answers, Map, Thing},
    places::{self, Places},
    provider::{ProjectBlocks, COPY},
    text as words,
};
use crate::{
    api::{
        self,
        live::{self, ProjectThings},
        Live, MutationId, MutationState, Mutations, Session,
    },
    canvas::{BlockPosition, BlockRow, CanvasEvent, CanvasView, Command, Refusal},
    kit::{self, ListRow},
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
    service_panel::{self, ServicePanel},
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
    things: Entity<Live<ProjectThings>>,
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
    pub(super) adding: Adding,
    pub(super) waiting: Waiting,
    /// Where the keyboard is when the form of an empty project closes.
    empty: FocusHandle,
    /// Where blocks were put. Before the first move there are none, and the
    /// layout decides.
    places: Places,
    /// Someone moved only secrets, of which the project keeps no place.
    strayed: bool,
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
            things,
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
            adding: Adding::default(),
            waiting: Waiting::default(),
            empty: cx.focus_handle(),
            saved,
            asked: false,
            places: Places::default(),
            strayed: false,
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

    fn read_name(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        if let Some(project) = project.state().loaded() {
            self.name = Some(project.name.clone());
        } else if project.refused() {
            self.name = None;
        }
        cx.notify();
    }

    /// Whether this person may look into the project, once that is known.
    pub fn is_open(&self, cx: &App) -> Option<bool> {
        let (project, things) = (self.project.read(cx), self.things.read(cx));
        if project.refused() || things.refused() {
            return Some(false);
        }
        (project.state().has_answered() && things.state().has_answered()).then_some(true)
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

    pub(super) fn blocks(&self) -> Option<(&ProjectBlocks, &Entity<CanvasView>)> {
        let drawn = self.drawn.as_ref();
        drawn.map(|drawn| (&drawn.blocks, &drawn.view))
    }

    /// The canvas, once it has been drawn.
    pub fn view(&self) -> Option<&Entity<CanvasView>> {
        self.drawn.as_ref().map(|drawn| &drawn.view)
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
        if let Some((_, panel)) = &self.panel {
            panel.update(cx, |panel, cx| panel.leave(cx));
            let tile = panel.read(cx).service().read(cx).tile().clone();
            tile.update(cx, |tile, cx| tile.leave(cx));
        }
    }

    pub(crate) fn showing_service_logs(&self, cx: &App) -> bool {
        self.shows_canvas()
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
        let id = match self.adding.unfinished() {
            Some(id) => {
                self.adding.open(id, Some(window), cx);
                id
            }
            None => self.plan_service(window, cx),
        };
        let thing = Thing::Service(id);
        let (map, taken) = (self.map(), self.taken(cx));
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
                let _ = canvas.update(cx, |canvas, cx| canvas.adding.add(id, cx));
                Self::close_form(&canvas, window, cx);
            }),
            drop: Rc::new(move |window, cx| {
                let _ = dropping.update(cx, |canvas, _| canvas.adding.take_back(id));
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
            if !canvas.shows_canvas() {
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
        kit::action(ADD, words::NEW_SERVICE, None, !self.lost, add).into_any_element()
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
        self.strayed = false;
        self.saving = None;
        self.pause = None;
        self.unsaved = None;
        self.close_canvas();
    }

    fn close_canvas(&mut self) {
        self.drawn = None;
        self.panel = None;
    }

    /// Follows who is signed in and what they may read.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let me = session.state().me();
        let me = me.map(|me| (me.account.id, me.account.operator));
        if me.is_none() && session.is_reconnecting() {
            self.lost = true;
            self.draw(cx);
            return;
        }
        let account = me.map(|(id, _)| id);
        if self.account != account {
            // Someone else may sign in, so nothing of this person stays.
            self.account = account;
            self.forget(cx);
            self.nodes = None;
            self.name = None;
            self.admin = None;
        }
        if !me.is_some_and(|(_, operator)| operator) {
            self.nodes = None;
            self.known_nodes.clear();
        } else if self.nodes.is_none() {
            let nodes = live::nodes(cx);
            let observing = cx.observe(&nodes, |this, _, cx| this.read_nodes(cx));
            self.nodes = Some((nodes, observing));
            self.read_nodes(cx);
        }
        let members = self.members.read(cx);
        if members.state().has_answered() {
            self.admin = Some(true);
        } else if members.refused() {
            self.admin = Some(false);
            self.close_canvas();
        } else if matches!(members.state(), LiveState::Failed(_)) && self.admin.is_none() {
            // Later it may only mean that nothing answers.
            self.admin = Some(false);
        }
        cx.notify();
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let things = self.things.read(cx);
        match things.state() {
            LiveState::Loaded(things) => {
                self.known = Some((things.clone(), now()));
                self.lost = false;
                self.settle_planned(cx);
            }
            LiveState::Failed(_) if things.refused() => self.forget(cx),
            LiveState::Failed(_) => self.lost = true,
            _ => {}
        }
        self.draw(cx);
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
        let nodes = self.nodes.as_ref();
        if let Some(nodes) = nodes.and_then(|(nodes, _)| nodes.read(cx).state().loaded()) {
            self.known_nodes.clone_from(nodes);
        }
        self.draw(cx);
    }

    /// Where every block is drawn now of which the project keeps the place.
    fn shown(&self, cx: &App) -> BTreeMap<Thing, BlockPosition> {
        let mut shown = self.taken(cx);
        shown.retain(|thing, _| places::is_kept(*thing));
        shown
    }

    /// Where a new block can't go: at every block of the project, also one
    /// of which the project does not keep the place.
    fn taken(&self, cx: &App) -> BTreeMap<Thing, BlockPosition> {
        let Some(drawn) = &self.drawn else {
            return BTreeMap::new();
        };
        let canvas = drawn.view.read(cx).canvas();
        let blocks = drawn.blocks.all();
        blocks
            .filter(|(thing, _)| !self.is_planned(*thing))
            .filter_map(|(thing, block)| Some((thing, canvas.block_position(block)?)))
            .collect()
    }

    fn read_places(&mut self, cx: &mut Context<Self>) {
        match self.saved.read(cx).state() {
            LiveState::Loaded(places) => {
                let places = places.clone();
                self.asked = true;
                let shown = self.shown(cx);
                self.places.read(places.as_deref(), &shown);
                if !self.places.unsaved() {
                    self.unsaved = None;
                }
                // The API answers, so a save that failed may work now.
                if self.unsaved.as_ref().is_none_or(|(_, later)| *later) {
                    self.send(cx);
                }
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

    /// Saves what still waits when this screen goes away.
    fn save_rest(&mut self, cx: &mut App) {
        if self.unsaved.is_some() {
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
        if self.pause.is_none() && self.places.unsure() {
            self.saved.update(cx, |saved, cx| saved.reload(cx));
        } else {
            self.send(cx);
        }
    }

    /// Sends what was moved, unless a save is on its way or more moves may
    /// follow. The next one then takes along what moved meanwhile.
    fn send(&mut self, cx: &mut Context<Self>) {
        if self.pause.is_some() {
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
        self.unsaved = failed;
        mutations.update(cx, |mutations, _| mutations.forget(id));
        if self.unsaved.is_none() {
            self.save(cx);
        }
        cx.notify();
    }

    /// What the canvas shows: all that is in the project, and the service that
    /// is being made.
    pub(super) fn map(&self) -> Map {
        let Some((things, _)) = &self.known else {
            return Map::default();
        };
        let mut map = Map::new(Answers {
            services: &things.services,
            vms: &things.vms,
            volumes: &things.volumes,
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
        self.save_soon(cx);
        self.tell_made(&there, cx);
    }

    /// Makes the canvas the same as what is known.
    pub(super) fn draw(&mut self, cx: &mut Context<Self>) {
        let map = self.map();
        let shows = map.clone();

        if let Some(drawn) = &mut self.drawn {
            drawn.blocks.set_stale(self.lost);
            let add = Command {
                name: ADD,
                label: words::NEW_SERVICE.into(),
                answer: match self.lost {
                    true => Err(Refusal::new(words::STALE)),
                    false => Ok(()),
                },
            };
            let view = &drawn.view;
            view.update(cx, |view, _| view.set_commands(vec![add]));
            let (blocks, mut places) = (&mut drawn.blocks, self.places.all());
            let chosen = self.adding.at.take();
            places.extend(chosen.map(|(id, at)| (Thing::Service(id), at)));
            let shown = drawn.view.update(cx, |view, cx| {
                view.update(cx, |canvas| blocks.show(map, &places, canvas))
            });
            // The canvas and what it knows differ, so it starts again.
            if shown.is_err() {
                self.drawn = None;
            }
        }
        if self.drawn.is_some() {
            self.draw_changes(&shows, cx);
        }
        cx.notify();
    }

    /// The canvas, made when it is first on screen.
    fn canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<CanvasView> {
        if self.drawn.is_none() {
            let (blocks, canvas) = ProjectBlocks::canvas();
            let view = cx.new(|cx| CanvasView::new(canvas, window, cx));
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
        let drawn = self.drawn.as_mut().expect("an empty canvas shows any map");
        let shown = kit::theme::shown(cx);
        if drawn.appearance.replace(shown) != Some(shown) {
            let view = &drawn.view;
            view.update(cx, |view, cx| view.set_appearance(shown, cx));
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
        let Some(drawn) = &self.drawn else {
            return;
        };
        match event {
            CanvasEvent::Open(block) => {
                let to = drawn.blocks.thing(*block);
                if let Some(Thing::Service(id)) = to.filter(|thing| self.is_planned(*thing)) {
                    self.adding.open(id, Some(window), cx);
                    cx.notify();
                    return;
                }
                if let Some(to) = to.and_then(|thing| self.screen(thing)) {
                    (self.navigate)(to, window, cx);
                }
            }
            CanvasEvent::Moved(blocks) => {
                let moved = blocks.iter().filter_map(|block| drawn.blocks.thing(*block));
                let moved: Vec<_> = moved.collect();
                let secret = |thing: &Thing| matches!(thing, Thing::Secret(_));
                // Beside a service that moved along, it stands well next time too.
                self.strayed |= !moved.is_empty() && moved.iter().all(secret);
                // The block of a service that is being made has no place in the
                // project yet.
                let moved = moved.into_iter().filter(|thing| places::is_kept(*thing));
                let moved: Vec<_> = moved.filter(|thing| !self.is_planned(*thing)).collect();
                if !moved.is_empty() {
                    let shown = self.shown(cx);
                    self.places.moved(moved, &shown);
                    self.save_soon(cx);
                }
                cx.notify();
            }
            CanvasEvent::BlockCommand { name, block } if *name == COPY => {
                let thing = drawn.blocks.thing(*block);
                let map = self.map();
                if let Some(address) = thing.and_then(|thing| map.addresses.get(&thing)) {
                    kit::copy(&address.copied, cx);
                }
            }
            CanvasEvent::Command { name, at } if *name == ADD => self.add(Some(*at), window, cx),
            CanvasEvent::Drafted(line) => self.drafted(*line, window, cx),
            CanvasEvent::Removing(_) | CanvasEvent::Withdrawn => self.redrawn(cx),
            CanvasEvent::Selected => {
                self.follow_selection(cx);
                cx.notify();
            }
            // A block itself may not be changed here yet: it refuses it.
            CanvasEvent::Folded { .. }
            | CanvasEvent::Change(_)
            | CanvasEvent::Remove(_)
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
            Thing::Volume(_) | Thing::Secret(_) => None,
        }
    }

    fn open(&self, thing: Thing, label: &str) -> Option<AnyElement> {
        let to = self.screen(thing).filter(|_| !self.is_planned(thing))?;
        let navigate = self.navigate.clone();
        let id = match thing {
            Thing::Route(id) | Thing::Service(id) | Thing::Vm(id) | Thing::Volume(id) => id,
            Thing::Secret(_) => return None,
        };
        let button = kit::action(
            ElementId::Name(format!("open-{id}").into()),
            words::OPEN,
            Some(words::open(label)),
            true,
            move |_, window, cx| navigate(to, window, cx),
        );
        Some(button.into_any_element())
    }

    /// What stands beside the name of the project, at the top.
    pub fn tools(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let canvas = self.shows_canvas();
        let (organisation, project) = self.place;
        let navigate = self.navigate.clone();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .when(self.admin == Some(true) && self.known.is_some(), |bar| {
                bar.child(kit::views(
                    "views",
                    words::SHOW_AS,
                    [words::CANVAS, words::LIST],
                    usize::from(self.list),
                    cx.listener(|this, chosen: &usize, _, cx| {
                        this.list = *chosen == 1;
                        cx.notify();
                    }),
                ))
            })
            .when(canvas, |bar| {
                bar.child(self.add_button(cx)).child(kit::action(
                    "show-all",
                    words::SHOW_ALL,
                    None,
                    true,
                    cx.listener(|this, _, _, cx| {
                        if let Some(drawn) = &this.drawn {
                            drawn.view.update(cx, |view, cx| view.fit(cx));
                        }
                    }),
                ))
            })
            .child(kit::action(
                "project-settings",
                words::SETTINGS,
                None,
                true,
                move |_, window, cx| {
                    navigate(Route::Project(organisation, project), window, cx);
                },
            ))
            .into_any_element()
    }

    /// Whether the canvas is on screen, and not the list or a message.
    fn shows_canvas(&self) -> bool {
        let known = self.known.as_ref();
        let coming = self.adding.blocks().next().is_some();
        let filled = known.is_some_and(|(things, _)| coming || !things.is_empty());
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
            None if self.strayed => vec![words::SECRET_NOT_KEPT.into()],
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
        if self.members.read(cx).refused() {
            self.members.update(cx, |members, cx| members.reload(cx));
        }
        if self.project.read(cx).refused() {
            self.project.update(cx, |project, cx| project.reload(cx));
        }
    }

    /// Someone comes back to this project from another screen.
    pub fn reopened(&mut self, cx: &mut Context<Self>) {
        if self.things.read(cx).refused() {
            self.read_again(cx);
        } else {
            self.ask_again(cx);
        }
    }

    /// Everything in the project, by what it is.
    fn rows(&self, cx: &App) -> AnyElement {
        let map = self.map();
        let part = |id, title, belongs: fn(&Thing) -> bool| {
            let rows: Vec<_> = map
                .blocks
                .iter()
                .filter(|(thing, _)| belongs(thing))
                .map(|(thing, block)| {
                    let state = block.state.as_ref().map(|state| state.text.as_str());
                    let rows = block.rows.iter().filter_map(|row| match row {
                        BlockRow::Text { name, value } => Some(format!("{name}: {value}")),
                        BlockRow::Meter { .. } | BlockRow::Chart(_) => None,
                    });
                    let state = state.into_iter().chain(block.detail.as_deref());
                    let beside: Vec<_> = state.map(str::to_owned).chain(rows).collect();
                    let beside = beside.join(". ");
                    ListRow {
                        main: block.label.clone(),
                        name: format!("{}. {beside}", block.label),
                        beside,
                        current: false,
                        actions: self.open(*thing, &block.label).into_iter().collect(),
                    }
                })
                .collect();
            (!rows.is_empty()).then(|| {
                let rows = kit::rows(id, title, rows, cx);
                kit::section(id, title, rows, cx)
            })
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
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
        let used = self.uses(id, things);
        let space = screens::volume::space(volume, cx);
        let (organisation, project) = self.place;
        let button = |key: &'static str, label, spoken, dialog: VolumeDialog, unused: bool| {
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
            kit::action(key, label, Some(spoken), !self.lost, open).into_any_element()
        };
        let mut buttons = Vec::new();
        if volumes::grows(volume) {
            let spoken = volume_words::grow_name(name);
            let grow = screens::volume::grow;
            buttons.push(button("grow", volume_words::GROW, spoken, grow, false));
        }
        if volumes::changes(volume) {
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
        let removes = volumes::removes(volume, used);
        if removes {
            let spoken = volume_words::named(volume_words::REMOVE, name);
            let remove = screens::volume::remove;
            buttons.push(button("remove", volume_words::REMOVE, spoken, remove, true));
        }
        let in_use = !removes && volumes::changes(volume) && volume.drift.is_none();
        let in_use =
            in_use.then(|| kit::paragraphs("in-use", vec![volume_words::IN_USE.into()], cx));
        let buttons = (!buttons.is_empty()).then(|| kit::row("volume-actions", buttons));
        let part = div().flex().flex_col().gap_3().children(space);
        Some(part.children(buttons).children(in_use).into_any_element())
    }

    /// Whether something names a volume, or is about to: the edit of a service
    /// does not ask whether the volume is still there.
    fn uses(&self, volume: Id, things: &ProjectThings) -> bool {
        uses_volume(volume, &things.services, &things.vms) || self.waiting.attaches(volume)
    }

    /// Reads a volume as it is by then. With `unused`, there is none once
    /// something uses it.
    fn newest(id: Id, unused: bool, cx: &Context<Self>) -> screens::volume::Newest {
        let canvas = cx.weak_entity();
        Rc::new(move |cx| {
            let canvas = canvas.upgrade()?;
            let canvas = canvas.read(cx);
            let (things, _) = canvas.known.as_ref()?;
            let used = unused && canvas.uses(id, things);
            let volume = things.volumes.iter().find(|volume| volume.id == id);
            volume.filter(|_| !used).cloned()
        })
    }

    /// The panel of a service. It stays as long as the service is selected,
    /// with what was opened in it.
    fn service(&mut self, id: Id, low: bool, cx: &mut Context<Self>) -> AnyElement {
        if self.panel.as_ref().is_none_or(|(shown, _)| *shown != id) {
            let (organisation, project) = self.place;
            let canvas = cx.weak_entity();
            let close = move |window: &mut Window, cx: &mut App| Self::close(&canvas, window, cx);
            let place = (organisation, project, id);
            let panel = service_panel::open(place, self.navigate.clone(), Rc::new(close), cx);
            self.panel = Some((id, panel));
        }
        let (_, panel) = self.panel.as_ref().expect("just opened");
        let wide_logs = low && panel.read(cx).showing_logs(cx);
        div()
            .flex_none()
            .w(kit::points(service_panel::WIDTH))
            .max_w(if wide_logs {
                gpui_kit::relative(0.8)
            } else {
                kit::most_beside()
            })
            .h_full()
            .child(panel.clone())
            .into_any_element()
    }

    fn form_panel(&self, low: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let canvas = cx.weak_entity();
        let close = move |window: &mut Window, cx: &mut App| Self::close_form(&canvas, window, cx);
        self.adding.panel(close, low, cx)
    }

    /// What is beside the canvas: the form that is open, or what is known of
    /// the one block selected.
    fn details(&mut self, low: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(form) = self.form_panel(low, cx) {
            self.panel = None;
            return Some(form);
        }
        let selected = self.selected(cx);
        if let Some(Thing::Service(id)) = selected {
            return Some(self.service(id, low, cx));
        }
        self.panel = None;
        self.known_details(selected?, cx)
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
        let replace = kit::action("replace", words, label(words), !self.lost, replace);
        let mut actions = vec![replace.into_any_element()];
        if readers.is_empty() {
            let name = secret.name.clone();
            let delete = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let (name, reload) = (name.clone(), reload.clone());
                screens::secrets::delete(place, version, name, reload, window, cx);
            };
            let words = secret_words::DELETE;
            let delete = kit::action("delete", words, label(words), !self.lost, delete);
            actions.push(delete.into_any_element());
        }
        let later = (!readers.is_empty())
            .then(|| details::quiet("delete-later", secret_words::DELETE_LATER, cx));
        let part = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::row("secret-actions", actions))
            .children(later);
        Some(part.into_any_element())
    }

    /// What the canvas itself knows of anything but a service.
    fn known_details(&self, thing: Thing, cx: &mut Context<Self>) -> Option<AnyElement> {
        let map = self.map();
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
        let parts = [
            Some(details::about(about, shown.state.as_ref(), cx)),
            address.map(details::address),
            self.volume(thing, &shown.label, cx),
            details::facts(facts, cx),
            details::joined(joined, cx),
            open.map(|open| div().flex().child(open).into_any_element()),
            match thing {
                Thing::Secret(id) => self.secret(id, cx),
                _ => None,
            },
        ];
        let parts = div()
            .flex()
            .flex_col()
            .gap_6()
            .text_sm()
            .children(parts.into_iter().flatten());
        let parts = vec![parts.into_any_element()];
        let canvas = cx.weak_entity();
        let close = move |window: &mut Window, cx: &mut App| Self::close(&canvas, window, cx);
        let panel = kit::side_panel("details", shown.label.clone(), close, parts, cx);
        Some(
            div()
                .flex()
                .flex_none()
                .max_w(kit::most_beside())
                .h_full()
                .child(panel)
                .into_any_element(),
        )
    }
}

impl Render for ProjectCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = div().size_full().flex().flex_col().when(
            !kit::is_low(window, cx) || !self.showing_service_logs(cx),
            |frame| frame.pt_4(),
        );
        let padded = |content: AnyElement| {
            kit::scrolling("content-below", div().px_6().pb_6().child(content))
        };
        // A panel that nobody sees must not go on reading.
        if !self.shows_canvas() {
            self.panel = None;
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
        let kept = session.is_reconnecting() && self.known.is_some() && self.admin.is_some();
        if session.state().me().is_none() && !kept {
            let content = screens::signed_out(&self.session, cx);
            return frame.child(padded(content));
        }
        let (known, since) = match &self.known {
            Some((things, since)) if self.admin.is_some() && self.asked => (things, *since),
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
        let empty = known.is_empty() && self.adding.blocks().next().is_none();
        let canvas = self.shows_canvas();
        let frame = frame.when(self.lost, |frame| frame.child(self.old(since, cx)));
        if empty {
            let service = kit::Symbol::Kind(Kind::Service);
            let add = self.may_add().then(|| self.add_button(cx));
            let content = kit::empty("empty", service, words::EMPTY, words::EMPTY_THEN, add, cx);
            let content = div()
                .id("empty-project")
                .role(Role::Group)
                .aria_label(words::EMPTY)
                .track_focus(&self.empty)
                .size_full()
                .flex()
                .flex_col()
                .child(padded(content.into_any_element()));
            return frame.child(kit::beside(content, None, cx));
        }
        if !canvas {
            return frame.child(padded(self.rows(cx)));
        }
        let frame = frame.children(self.unsaved(cx));
        let low = kit::is_low(window, cx);
        // The keys of the canvas are of no use while the form is filled in, and
        // it needs all the room there is.
        if self.adding.opened().is_some() && kit::is_narrow(window, cx) {
            self.panel = None;
            let form = self.form_panel(low, cx);
            let form = div().size_full().flex().justify_center().children(form);
            return frame.child(kit::beside(form, None, cx));
        }
        let view = self.canvas(window, cx);
        let focus = view.focus_handle(cx);
        let view = kit::focus_frame(view, &focus, window, cx);
        let view = div()
            .size_full()
            .when(self.lost, |canvas| {
                canvas.opacity(kit::system::faded(0.5, cx))
            })
            .child(view);
        let details = self.details(low, cx);
        frame
            .child(kit::beside(view, details, cx))
            .children(self.changes_bar(cx))
    }
}
