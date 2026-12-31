//! What a project keeps: its managed databases and its volumes, each with the
//! service that it belongs to. The screen creates a database on an engine that
//! the installation offers, starts, stops and deletes one, and connects one to a service of
//! the same project or disconnects it. Volumes come and go with what the
//! services ask for.
//!
//! A connection is saved intent: the screen shows whether the database runs,
//! never whether the service uses it, and no credential.

use std::rc::Rc;

use canaveral_sdk::types::{DatabaseResource, Id, Node, Plugin, VolumeResource};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle, IntoElement,
    ParentElement as _, Render, Subscription, WeakEntity, Window, div,
};

use crate::{
    api::{self, Live, Session, live},
    kit::{self, ButtonKind, ButtonState, MainAction, Symbol},
    model::{
        databases::{self, ServiceName},
        errors,
        live::LiveState,
        look::{Kind, Tone},
        route::Route,
        text::{databases as words, volumes as volume_words},
        volumes::{VolumeRow, volume_rows},
    },
    screens::Navigate,
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Form},
    permanent::field,
    scope::ProjectChoice,
};

/// The project chosen, what it keeps and the services that use it.
struct Chosen {
    key: (Id, Id),
    databases: Entity<Live<Vec<DatabaseResource>>>,
    volumes: Option<Entity<Live<Vec<VolumeResource>>>>,
    services: Entity<Live<Vec<ServiceName>>>,
    plugins: Entity<Live<Vec<Plugin>>>,
    /// Only an operator may read these, for the names on the volumes.
    nodes: Option<Entity<Live<Vec<Node>>>>,
    _observing: Vec<Subscription>,
}

pub struct DatabasesScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    chosen: Option<Chosen>,
    canvas: Option<((Id, Id), MayChange)>,
    target: Option<api::Place>,
    navigate: Option<Navigate>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    refresh_focus: FocusHandle,
    _observing: [Subscription; 2],
}

/// What a change of a database reads again: the project's databases.
type Reload = Rc<dyn Fn(&mut App)>;
type MayChange = Rc<dyn Fn(&App) -> bool>;

fn reload_databases(organisation: Id, project: Id) -> Reload {
    Rc::new(move |cx| live::reload_databases(organisation, project, cx))
}

impl DatabasesScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        Self::with_project(None, Some(navigate), cx)
    }

    pub(crate) fn beside_canvas(
        key: (Id, Id),
        may_change: MayChange,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| Self::with_project(Some((key, may_change)), None, cx))
    }

    fn with_project(
        canvas: Option<((Id, Id), MayChange)>,
        navigate: Option<Navigate>,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let choice = ProjectChoice::shared(cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&choice, |this, _, cx| this.follow(cx)),
            ],
            session,
            choice,
            chosen: None,
            canvas,
            target: None,
            navigate,
            dialog: None,
            refresh_focus: cx.focus_handle(),
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// The databases of the project chosen.
    pub fn databases(&self) -> Option<&Entity<Live<Vec<DatabaseResource>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.databases)
    }

    /// The services of the project chosen, by name.
    pub fn services(&self) -> Option<&Entity<Live<Vec<ServiceName>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.services)
    }

    /// The dialog that changes a database, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    pub(crate) fn show(&mut self, target: Option<api::Place>, cx: &mut Context<Self>) {
        if self.target != target {
            self.target = target;
            self.follow(cx);
            cx.notify();
        }
    }

    /// Reads what the project chosen keeps, once it changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let chosen = self
            .canvas
            .as_ref()
            .map(|(key, _)| *key)
            .or_else(|| {
                self.target
                    .map(|(organisation, project, _)| (organisation, project))
            })
            .or_else(|| self.choice.read(cx).chosen());
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let databases = live::databases(organisation, project, cx);
            let volumes = self
                .canvas
                .is_none()
                .then(|| live::volumes(organisation, project, cx));
            let services = live::services(organisation, project, cx);
            let plugins = live::plugins(cx);
            let me = self.session.read(cx).state().me();
            let operator = me.is_some_and(|me| me.account.operator);
            let nodes = (operator && volumes.is_some()).then(|| live::nodes(cx));
            let mut observing = vec![
                cx.observe(&databases, |_, _, cx| cx.notify()),
                cx.observe(&services, |_, _, cx| cx.notify()),
                cx.observe(&plugins, |_, _, cx| cx.notify()),
            ];
            observing.extend(
                volumes
                    .iter()
                    .map(|volumes| cx.observe(volumes, |_, _, cx| cx.notify())),
            );
            observing.extend(
                nodes
                    .iter()
                    .map(|nodes| cx.observe(nodes, |_, _, cx| cx.notify())),
            );
            Chosen {
                key,
                databases,
                volumes,
                services,
                plugins,
                nodes,
                _observing: observing,
            }
        });
        cx.notify();
    }

    /// Reads the databases, the volumes and the services again. A read that is on its way
    /// is replaced.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        chosen.databases.update(cx, |live, cx| live.reload(cx));
        if let Some(volumes) = &chosen.volumes {
            volumes.update(cx, |live, cx| live.reload(cx));
        }
        chosen.services.update(cx, |live, cx| live.reload(cx));
        chosen.plugins.update(cx, |live, cx| live.reload(cx));
    }

    /// Asks again what can be plugged in when that is not known.
    fn look_for_plugins(&self, cx: &mut Context<Self>) {
        if let Some(chosen) = &self.chosen {
            chosen.plugins.update(cx, |live, cx| {
                if live::known_plugins(live).is_empty() && !live.state().is_loading() {
                    live.reload(cx);
                }
            });
        }
    }

    /// "New database", once a project is chosen.
    pub fn main_action(this: &Entity<Self>, cx: &App) -> Option<MainAction> {
        let chosen = this.read(cx).chosen.as_ref()?;
        // The form offers what the installation lists, so it waits for that.
        let waiting = chosen.plugins.read(cx).state().is_loading();
        let this = this.clone();
        Some(MainAction {
            id: "new-database",
            label: words::NEW,
            enabled: !waiting,
            on_click: Rc::new(move |window, cx| {
                this.update(cx, |this, cx| this.create(window, cx));
            }),
        })
    }

    /// Refresh, for the bar above.
    pub fn tools(this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let screen = this.read(cx);
        screen.chosen.as_ref()?;
        Some(screen.refresh_control(this.clone()))
    }

    fn refresh_control(&self, this: Entity<Self>) -> AnyElement {
        let focus = self.refresh_focus.clone().tab_stop(true);
        kit::icon_button(
            "refresh-databases",
            kit::Icon::RefreshCw,
            words::REFRESH_NAME,
            true,
            &focus,
            move |_, _, cx| this.update(cx, |this, cx| this.refresh(cx)),
        )
        .into_any_element()
    }

    /// The database `id` as it was read, and the services as they were read,
    /// if they have been.
    fn read(&self, id: Id, cx: &App) -> Option<(DatabaseResource, Option<Vec<ServiceName>>)> {
        if !self.may_change(cx) {
            return None;
        }
        let chosen = self.chosen.as_ref()?;
        let database = chosen
            .databases
            .read(cx)
            .state()
            .loaded()?
            .iter()
            .find(|database| database.id == id)?
            .clone();
        let services = loaded_services(chosen.services.read(cx).state());
        Some((database, services))
    }

    fn may_change(&self, cx: &App) -> bool {
        self.canvas
            .as_ref()
            .is_none_or(|(_, may_change)| may_change(cx))
    }

    fn guarded(&self, change: Change) -> Change {
        match &self.canvas {
            Some((_, may_change)) => {
                let may_change = may_change.clone();
                change.guarded(move |cx| may_change(cx).then_some(()).ok_or(errors::REOPEN_CHANGED))
            }
            None => change,
        }
    }

    pub(crate) fn card_for(
        &self,
        database: &DatabaseResource,
        this: &Entity<Self>,
        may_change: bool,
        cx: &App,
    ) -> AnyElement {
        let Some(chosen) = &self.chosen else {
            return div().into_any_element();
        };
        let names = loaded_services(chosen.services.read(cx).state());
        let can_connect = names
            .as_ref()
            .is_some_and(|names| !ServiceName::offered(names).is_empty());
        let card = card(
            database,
            names.as_deref(),
            live::known_plugins(chosen.plugins.read(cx)),
            may_change,
            can_connect,
            &this.downgrade(),
            cx,
        );
        kit::column("database-details", kit::Gap::Related)
            .child(card)
            .children((!can_connect).then(|| self.services_state(chosen, cx)))
            .into_any_element()
    }

    /// Opens the dialog that creates a database.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        let (organisation, project) = chosen.key;
        let plugins = live::known_plugins(chosen.plugins.read(cx)).to_vec();
        self.look_for_plugins(cx);
        let options = words::engine_options(&plugins);
        let note = words::new_note(&plugins);
        let reload = reload_databases(organisation, project);
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            vec![field("database-name", words::DATABASE_NAME, String::new())],
            words::CREATE,
            Box::new(move |values, cx| {
                let entry = databases::database(&values.text[0], values.choices[0], &plugins)?;
                let reload = reload.clone();
                api::create_database(organisation, project, &entry, move |cx| reload(cx), cx)
            }),
        );
        let form = Form {
            choices: vec![ChoiceSpec {
                id: "database-engine",
                name: words::ENGINE,
                selected: (!options.is_empty()).then_some(0),
                options,
            }],
            note,
            ..Form::default()
        };
        let dialog = change_dialog::open_form(change, form, None, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that connects database `id` to a service of the
    /// project, the one it is connected to chosen first. It needs the
    /// services read.
    pub fn connect(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let Some((database, Some(services))) = self.read(id, cx) else {
            return;
        };
        let services = ServiceName::offered(&services);
        if services.is_empty() {
            return;
        }
        let current = database.service_id;
        let selected = current
            .and_then(|current| services.iter().position(|service| service.id == current))
            .or(Some(0));
        let options = services
            .iter()
            .map(|service| (format!("service-{}", service.id), service.name.clone()))
            .collect();
        let reload = reload_databases(organisation, project);
        let version = database.version;
        let change = Change::new(
            words::CONNECT_TITLE,
            words::CONNECT_INTRO,
            Vec::new(),
            words::CONNECT,
            Box::new(move |values, cx| {
                let service = databases::binding(values.choices[0], &services, current)?;
                let reload = reload.clone();
                api::bind_database(
                    (organisation, project, id),
                    version,
                    Some(service),
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        let form = Form {
            choices: vec![ChoiceSpec {
                id: "database-service",
                name: words::SERVICE,
                options,
                selected,
            }],
            ..Form::default()
        };
        let dialog = change_dialog::open_versioned(self.guarded(change), form, window, cx);
        self.dialog = Some(dialog.downgrade());
        change_dialog::about(&self.dialog, database.spec.name, cx);
    }

    /// Opens the dialog that disconnects database `id` from its service.
    pub fn disconnect(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let Some((database, _)) = self.read(id, cx) else {
            return;
        };
        if database.service_id.is_none() {
            return;
        }
        let reload = reload_databases(organisation, project);
        let version = database.version;
        let change = Change::new(
            words::DISCONNECT_TITLE,
            words::DISCONNECT_INTRO,
            Vec::new(),
            words::DISCONNECT,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::bind_database(
                    (organisation, project, id),
                    version,
                    None,
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        let dialog =
            change_dialog::open_versioned(self.guarded(change), Form::default(), window, cx);
        self.dialog = Some(dialog.downgrade());
        change_dialog::takes_away(&self.dialog, database.spec.name, cx);
    }

    /// Opens the dialog that starts database `id`, or stops it when it was
    /// last asked to run.
    pub fn run(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        let (organisation, project) = chosen.key;
        let Some((database, _)) = self.read(id, cx) else {
            return;
        };
        let plugins = live::known_plugins(chosen.plugins.read(cx));
        let Some(running) = databases::can_run(&database, plugins) else {
            return;
        };
        let note = running.then(|| words::start_note(&database, plugins));
        let note = note.flatten().into_iter().collect();
        let (title, intro, submit) = if running {
            (
                words::START_TITLE,
                words::start_intro(&database),
                words::START,
            )
        } else {
            (words::STOP_TITLE, words::STOP_INTRO, words::STOP)
        };
        let reload = reload_databases(organisation, project);
        let version = database.version;
        let change = Change::new(
            title,
            intro,
            Vec::new(),
            submit,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::set_database_running(
                    (organisation, project, id),
                    version,
                    running,
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        self.open(&database, change, note, window, cx);
    }

    /// Opens the dialog that deletes database `id` and its data, once its
    /// name is typed.
    pub fn delete(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let Some((database, _)) = self.read(id, cx) else {
            return;
        };
        let reload = reload_databases(organisation, project);
        let version = database.version;
        let name = database.spec.name.clone();
        let mut form = Form::default();
        let mut change = Change::new(
            words::DELETE_TITLE,
            "",
            Vec::new(),
            words::DELETE_SUBMIT,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::delete_database(
                    (organisation, project, id),
                    version,
                    move |cx| reload(cx),
                    cx,
                )
            }),
        )
        .losing_data(
            kit::Removal {
                name,
                lost: words::DELETE_INTRO.into(),
                kept: Some(words::DELETE_KEPT),
            },
            &mut form,
        );
        change.describe = errors::describe_database_deletion;
        let dialog = change_dialog::open_versioned(self.guarded(change), form, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog of a change to `database`, which it names.
    fn open(
        &mut self,
        database: &DatabaseResource,
        change: Change,
        note: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form {
            note,
            ..Form::default()
        };
        let dialog = change_dialog::open_versioned(self.guarded(change), form, window, cx);
        self.dialog = Some(dialog.downgrade());
        change_dialog::about(&self.dialog, database.spec.name.clone(), cx);
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let chosen = self.chosen.as_ref()?;
        if let Some((_, _, id)) = self.target {
            return Some(self.database_detail(chosen, id, cx));
        }
        let databases = chosen.databases.read(cx).state();
        let volumes = chosen.volumes.as_ref()?;
        let volumes = volumes.read(cx).state();
        if matches!((databases, volumes), (LiveState::Empty, LiveState::Empty)) {
            return Some(
                kit::empty(
                    "storage-empty",
                    Symbol::Storage,
                    words::EMPTY,
                    words::EMPTY_THEN,
                    None,
                    cx,
                )
                .into_any_element(),
            );
        }
        // A kind that the project has none of takes no room.
        let has_databases = !matches!(databases, LiveState::Empty);
        let has_volumes = !matches!(volumes, LiveState::Empty);
        let databases = has_databases.then(|| self.databases_section(chosen, cx));
        let volumes = has_volumes.then(|| self.volumes_section(chosen, !has_databases, cx));
        Some(
            kit::page("storage-resources")
                .children(databases)
                .children(volumes)
                .into_any_element(),
        )
    }

    /// Why there are no services to name or to choose, with Try again when they
    /// could not be read.
    fn services_state(&self, chosen: &Chosen, cx: &App) -> AnyElement {
        let services = chosen.services.clone();
        // Services that are all being removed leave nothing to choose.
        let state = match services.read(cx).state() {
            LiveState::Loaded(_) => &LiveState::Empty,
            state => state,
        };
        let reload = services.clone();
        kit::live(
            "services-data",
            state,
            kit::LiveText {
                loading: words::SERVICES_LOADING,
                empty: vec![words::NO_SERVICE.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |_| div().into_any_element(),
            cx,
        )
        .into_any_element()
    }

    pub(crate) fn heading(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let (_, _, id) = self.target?;
        let chosen = self.chosen.as_ref()?;
        let database = chosen
            .databases
            .read(cx)
            .state()
            .loaded()?
            .iter()
            .find(|database| database.id == id)?;
        let names = loaded_services(chosen.services.read(cx).state());
        let can_connect = names
            .as_ref()
            .is_some_and(|names| !ServiceName::offered(names).is_empty());
        let plugins = live::known_plugins(chosen.plugins.read(cx));
        let mut commands =
            database_actions(database, plugins, true, can_connect, &cx.weak_entity()).into_iter();
        let mut actions = Vec::new();
        if let Some(connect) = commands.next() {
            let button = kit::button_of(
                connect.id,
                connect.label,
                ButtonKind::Usual,
                connect
                    .unavailable
                    .map_or(ButtonState::Ready, ButtonState::Off),
                move |_, window, cx| (connect.invoke)(window, cx),
            )
            .named(connect.name);
            actions.push(button.into_any_element());
        }
        let entries: Vec<_> = commands
            .map(|action| (action.label.to_owned(), action.invoke))
            .collect();
        if !entries.is_empty() {
            actions.push(
                kit::more(
                    "database-more",
                    crate::model::text::row_actions(&database.spec.name),
                    true,
                    entries,
                )
                .into_any_element(),
            );
        }
        actions.push(self.refresh_control(cx.entity()));
        Some(
            kit::detail_heading(
                Kind::Database,
                database.spec.name.clone(),
                words::server(database),
                actions,
                cx,
            )
            .into_any_element(),
        )
    }

    fn database_detail(&self, chosen: &Chosen, id: Id, cx: &Context<Self>) -> AnyElement {
        let reload = chosen.databases.clone();
        let names = loaded_services(chosen.services.read(cx).state());
        let plugins = live::known_plugins(chosen.plugins.read(cx));
        kit::live(
            "database-data",
            chosen.databases.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::DATABASE_GONE.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |databases| {
                let Some(database) = databases.iter().find(|database| database.id == id) else {
                    return kit::paragraphs("database-gone", vec![words::DATABASE_GONE.into()], cx)
                        .into_any_element();
                };
                let mut rows = vec![
                    kit::SettingRow::new("engine", "Engine", words::version(database, plugins)),
                    kit::SettingRow::new(
                        "connection",
                        "Connection",
                        words::connection(database, names.as_deref()),
                    ),
                ];
                let problem = match words::disk(database) {
                    Some(words::Disk::NearlyFull(used)) => Some(kit::page_note(
                        "disk-almost-full",
                        vec![used, words::NEARLY_FULL.into()],
                        cx,
                    )),
                    Some(words::Disk::Roomy(used)) => {
                        rows.push(kit::SettingRow::new("disk", "Disk space", used));
                        None
                    }
                    None => None,
                };
                let services = names
                    .as_ref()
                    .filter(|names| !ServiceName::offered(names).is_empty())
                    .is_none()
                    .then(|| self.services_state(chosen, cx));
                kit::page("database-page")
                    .children(problem)
                    .child(kit::setting_rows("database-settings", "Settings", rows, cx))
                    .children(services)
                    .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }

    fn databases_section(&self, chosen: &Chosen, cx: &Context<Self>) -> AnyElement {
        let names = loaded_services(chosen.services.read(cx).state());
        // Connecting needs a service to choose.
        let can_connect = names
            .as_ref()
            .is_some_and(|names| !ServiceName::offered(names).is_empty());
        let this = cx.weak_entity();
        let plugins = live::known_plugins(chosen.plugins.read(cx));
        let reload = chosen.databases.clone();
        let list = kit::live(
            "databases-data",
            chosen.databases.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |databases| {
                let cards: Vec<_> = databases
                    .iter()
                    .map(|database| {
                        let row =
                            database_row(database, names.as_deref(), plugins, can_connect, &this);
                        if let Some(navigate) = self.navigate.clone() {
                            let (organisation, project) = chosen.key;
                            let route = Route::Database(organisation, project, database.id);
                            row.open(Rc::new(move |window, cx| navigate(route, window, cx)))
                        } else {
                            row
                        }
                    })
                    .collect();
                kit::items("databases", words::LIST, cards, cx).into_any_element()
            },
            cx,
        );
        let services_state = (!can_connect).then(|| self.services_state(chosen, cx));
        let content = kit::column("storage-section-content", kit::Gap::Group)
            .child(list)
            .children(services_state);
        kit::wide_section("databases-section", words::LIST, content, cx).into_any_element()
    }

    /// The volumes. They stand `alone` without the databases, which otherwise say
    /// why the services are not known.
    fn volumes_section(&self, chosen: &Chosen, alone: bool, cx: &Context<Self>) -> AnyElement {
        let services = loaded_services(chosen.services.read(cx).state());
        let nodes = chosen.nodes.as_ref();
        let nodes = nodes.and_then(|nodes| nodes.read(cx).state().loaded());
        let volumes = chosen.volumes.as_ref().expect("Storage reads volumes");
        let reload = volumes.clone();
        let list = kit::live(
            "volumes-data",
            volumes.read(cx).state(),
            kit::LiveText {
                loading: volume_words::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |volumes| {
                let nodes = nodes.map(Vec::as_slice).unwrap_or_default();
                let cards = volume_rows(volumes, services.as_deref(), nodes)
                    .iter()
                    .map(volume_card)
                    .collect();
                kit::items("volumes", volume_words::LIST, cards, cx).into_any_element()
            },
            cx,
        );
        let services_state = (alone && services.is_none()).then(|| self.services_state(chosen, cx));
        let content = kit::column("storage-section-content", kit::Gap::Group)
            .child(list)
            .children(services_state);
        kit::wide_section("volumes-section", volume_words::LIST, content, cx).into_any_element()
    }
}

/// A volume by its folder, joined to the services that use it, with how it does
/// and where it is.
fn volume_card(row: &VolumeRow) -> kit::Item {
    let detail = std::iter::once(row.size.clone())
        .chain(row.node.as_deref().map(volume_words::on))
        .chain([volume_words::users(row).unwrap_or_else(|| volume_words::nobody(row).into())])
        .collect::<Vec<_>>()
        .join(" · ");
    kit::Item::new(
        ElementId::Name(format!("volume-{}", row.id).into()),
        Symbol::Kind(Kind::Volume),
        row.name.clone(),
        detail,
    )
    .named(volume_words::row_name(row))
    .state(Some((row.tone, row.state.clone())))
}

/// The services, once they have been read: none is a read that found none.
fn loaded_services(state: &LiveState<Vec<ServiceName>>) -> Option<Vec<ServiceName>> {
    match state {
        LiveState::Loaded(services) => Some(services.clone()),
        LiveState::Empty => Some(Vec::new()),
        _ => None,
    }
}

/// The same commands run from the row and its open details.
fn action(
    id: &str,
    label: &'static str,
    database: &DatabaseResource,
    unavailable: Option<&'static str>,
    this: &WeakEntity<DatabasesScreen>,
    open: fn(&mut DatabasesScreen, Id, &mut Window, &mut Context<DatabasesScreen>),
) -> kit::RowAction {
    let this = this.clone();
    let database_id = database.id;
    kit::RowAction {
        id: ElementId::Name(format!("{id}-{database_id}").into()),
        label,
        name: words::action_name(label, database),
        unavailable,
        invoke: Rc::new(move |window, cx| {
            let _ = this.update(cx, |this, cx| open(this, database_id, window, cx));
        }),
    }
}

fn database_row(
    database: &DatabaseResource,
    services: Option<&[ServiceName]>,
    plugins: &[Plugin],
    can_connect: bool,
    this: &WeakEntity<DatabasesScreen>,
) -> kit::Item {
    let (usage, nearly_full) = match words::disk(database) {
        Some(words::Disk::NearlyFull(used)) => (Some(used), true),
        Some(words::Disk::Roomy(used)) => (Some(used), false),
        None => (None, false),
    };
    let state = words::row_state(database, nearly_full);
    let detail = [
        words::version(database, plugins),
        words::connection(database, services),
    ]
    .into_iter()
    .chain(usage)
    .collect::<Vec<_>>()
    .join(" · ");
    kit::Item::new(
        ElementId::Name(format!("database-{}", database.id).into()),
        Symbol::Kind(Kind::Database),
        database.spec.name.clone(),
        detail,
    )
    .named(words::row_name(database, services, plugins))
    .state(state)
    .actions(database_actions(database, plugins, true, can_connect, this))
}

/// One database, what its server does, and the service it is meant for, joined
/// by a line. With Connect or Change service, Disconnect while it is
/// connected, Start or Stop when it has a server, and Delete. One that is
/// being deleted has no buttons.
fn card(
    database: &DatabaseResource,
    services: Option<&[ServiceName]>,
    plugins: &[Plugin],
    may_change: bool,
    can_connect: bool,
    this: &WeakEntity<DatabasesScreen>,
    cx: &App,
) -> AnyElement {
    let id = database.id;
    let actions = database_actions(database, plugins, may_change, can_connect, this)
        .into_iter()
        .map(|action| {
            kit::button_of(
                action.id,
                action.label,
                ButtonKind::Usual,
                action
                    .unavailable
                    .map_or(ButtonState::Ready, ButtonState::Off),
                move |_, window, cx| (action.invoke)(window, cx),
            )
            .named(action.name)
            .into_any_element()
        });
    let service = words::service(database, services);
    let nothing = service.as_ref().err().copied().unwrap_or_default();
    let state = words::server(database).map(|(tone, words)| {
        let id = ElementId::Name(format!("database-state-{id}").into());
        kit::status(id, tone, words, cx).wraps().into_any_element()
    });
    let mut parts = vec![
        kit::card_head(
            Symbol::Kind(Kind::Database),
            database.spec.name.clone(),
            words::version(database, plugins),
            cx,
        )
        .into_any_element(),
    ];
    parts.extend(state);
    match words::disk(database) {
        None => {}
        Some(words::Disk::Roomy(used)) => parts.push(kit::quiet(used, cx).into_any_element()),
        Some(words::Disk::NearlyFull(used)) => parts.extend([
            kit::status(
                ElementId::Name(format!("database-disk-{id}").into()),
                Tone::Warning,
                used,
                cx,
            )
            .into_any_element(),
            kit::card_text("nearly-full", words::NEARLY_FULL, cx).into_any_element(),
        ]),
    }
    parts.extend([
        kit::joined(Kind::Service, service.ok(), nothing, cx).into_any_element(),
        kit::line("database-actions", kit::Gap::Small)
            .children(actions)
            .into_any_element(),
    ]);
    kit::card(
        ElementId::Name(format!("database-{id}").into()),
        words::row_name(database, services, plugins),
        None,
        parts,
    )
    .into_any_element()
}

impl Render for DatabasesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let list = self.list(cx);
        kit::page("storage")
            .children(
                self.target
                    .is_none()
                    .then(|| ProjectChoice::instead(&self.choice, cx))
                    .flatten(),
            )
            .children(list)
            .into_any_element()
    }
}

fn database_actions(
    database: &DatabaseResource,
    plugins: &[Plugin],
    may_change: bool,
    can_connect: bool,
    this: &WeakEntity<DatabasesScreen>,
) -> Vec<kit::RowAction> {
    let mut actions = Vec::new();
    let denied = (!may_change).then_some(words::WRITE_REFUSED);
    if !databases::deleting(database) {
        let connected = database.service_id.is_some();
        let connect = if connected {
            words::CHANGE_SERVICE
        } else {
            words::CONNECT
        };
        actions.push(action(
            "connect",
            connect,
            database,
            denied.or((!can_connect).then_some(words::SERVICE_REQUIRED)),
            this,
            DatabasesScreen::connect,
        ));
        if connected {
            actions.push(action(
                "disconnect",
                words::DISCONNECT,
                database,
                denied,
                this,
                DatabasesScreen::disconnect,
            ));
        }
        if let Some(start) = databases::can_run(database, plugins) {
            let label = if start { words::START } else { words::STOP };
            actions.push(action(
                "run",
                label,
                database,
                denied,
                this,
                DatabasesScreen::run,
            ));
        }
        actions.push(action(
            "delete",
            words::DELETE,
            database,
            denied,
            this,
            DatabasesScreen::delete,
        ));
    }
    actions
}
