//! The managed databases of a project. The screen first offers the
//! organisations and their projects, then lists the databases of the project
//! chosen: each one's engine and the service it is connected to, by name. It
//! creates a PostgreSQL or SQLite database, starts, stops and deletes one,
//! and connects one to a service of the same project or disconnects it.
//!
//! A connection is saved intent, and the screen says so: it shows whether the
//! database runs, never whether the service uses it, and no credential.

use std::rc::Rc;

use canaveral_sdk::types::{DatabaseResource, Id};
use gpui_kit::{
    div, px, AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, ListRow},
    model::{
        databases::{self, ServiceName},
        errors,
        live::LiveState,
        text::databases as words,
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Form},
    permanent::field,
    scope::ProjectChoice,
};

/// The project chosen, its databases and the services they can be connected
/// to.
struct Chosen {
    key: (Id, Id),
    databases: Entity<Live<Vec<DatabaseResource>>>,
    services: Entity<Live<Vec<ServiceName>>>,
    _observing: [Subscription; 2],
}

pub struct DatabasesScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    chosen: Option<Chosen>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

/// What a change of a database reads again: the project's databases.
type Reload = Rc<dyn Fn(&mut App)>;

fn reload_databases(organisation: Id, project: Id) -> Reload {
    Rc::new(move |cx| live::reload_databases(organisation, project, cx))
}

impl DatabasesScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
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
            dialog: None,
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

    /// Reads the databases and services of the project chosen, once it
    /// changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let databases = live::databases(organisation, project, cx);
            let services = live::services(organisation, project, cx);
            Chosen {
                key,
                _observing: [
                    cx.observe(&databases, |_, _, cx| cx.notify()),
                    cx.observe(&services, |_, _, cx| cx.notify()),
                ],
                databases,
                services,
            }
        });
        cx.notify();
    }

    /// Reads the databases and the services again. A read that is on its way
    /// is replaced.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        chosen.databases.update(cx, |live, cx| live.reload(cx));
        chosen.services.update(cx, |live, cx| live.reload(cx));
    }

    /// The database `id` as it was read, and the services as they were read,
    /// if they have been.
    fn read(&self, id: Id, cx: &App) -> Option<(DatabaseResource, Option<Vec<ServiceName>>)> {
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

    /// Opens the dialog that creates a database.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let reload = reload_databases(organisation, project);
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            vec![field("database-name", words::DATABASE_NAME, String::new())],
            words::CREATE,
            Box::new(move |values, cx| {
                let entry = databases::database(&values.text[0], values.choices[0])?;
                let reload = reload.clone();
                api::create_database(organisation, project, &entry, move |cx| reload(cx), cx)
            }),
        );
        let form = Form {
            choices: vec![ChoiceSpec {
                id: "database-engine",
                name: words::ENGINE,
                options: words::engine_options(),
                selected: Some(0),
            }],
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
        let dialog = change_dialog::open_versioned(change, form, window, cx);
        self.dialog = Some(dialog.downgrade());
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
        let dialog = change_dialog::open_versioned(change, Form::default(), window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that starts database `id`, or stops it when it was
    /// last asked to run.
    pub fn run(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((organisation, project)) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let Some((database, _)) = self.read(id, cx) else {
            return;
        };
        let Some(running) = databases::can_run(&database) else {
            return;
        };
        let (title, intro, submit) = if running {
            (words::START_TITLE, words::START_INTRO, words::START)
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
        self.open(&database, change, window, cx);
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
        let mut change = Change::new(
            words::DELETE_TITLE,
            words::DELETE_INTRO,
            vec![field("database-name", words::DELETE_NAME, String::new())],
            words::DELETE_SUBMIT,
            Box::new(move |values, cx| {
                databases::confirmed(&values.text[0], &name)?;
                let reload = reload.clone();
                api::delete_database(
                    (organisation, project, id),
                    version,
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        change.describe = errors::describe_database_deletion;
        self.open(&database, change, window, cx);
    }

    /// Opens the dialog of a change to `database`, which it names.
    fn open(
        &mut self,
        database: &DatabaseResource,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form {
            note: vec![words::of_database(database)],
            ..Form::default()
        };
        let dialog = change_dialog::open_versioned(change, form, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Chosen {
            databases,
            services,
            ..
        } = self.chosen.as_ref()?;
        let names = loaded_services(services.read(cx).state());
        // Connecting needs a service to choose.
        let can_connect = names.as_ref().is_some_and(|names| !names.is_empty());
        let this = cx.entity().downgrade();
        let actions = kit::row(
            "database-actions",
            vec![
                kit::action(
                    "new-database",
                    words::NEW,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.create(window, cx)),
                )
                .into_any_element(),
                kit::action(
                    "refresh-databases",
                    words::REFRESH,
                    Some(words::REFRESH_NAME.into()),
                    true,
                    cx.listener(|this, _, _, cx| this.refresh(cx)),
                )
                .into_any_element(),
            ],
        );
        let reload_services = services.clone();
        let services_state = kit::live(
            "services-data",
            services.read(cx).state(),
            kit::LiveText {
                loading: words::SERVICES_LOADING,
                empty: vec![words::NO_SERVICE.into()],
            },
            move |_, _, cx| reload_services.update(cx, |live, cx| live.reload(cx)),
            |_| div().into_any_element(),
            cx,
        );
        let reload = databases.clone();
        let list = kit::live(
            "databases-data",
            databases.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into(), words::EMPTY_THEN.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |databases| {
                let rows = databases
                    .iter()
                    .map(|database| row(database, names.as_deref(), can_connect, &this))
                    .collect();
                kit::rows("databases", words::LIST, rows, cx).into_any_element()
            },
            cx,
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::note(
                    "database-intent",
                    vec![words::INTENT.into(), words::INTENT_THEN.into()],
                    cx,
                ))
                .child(actions)
                .child(services_state)
                .child(list)
                .into_any_element(),
        )
    }
}

/// The services, once they have been read: none is a read that found none.
fn loaded_services(state: &LiveState<Vec<ServiceName>>) -> Option<Vec<ServiceName>> {
    match state {
        LiveState::Loaded(services) => Some(services.clone()),
        LiveState::Empty => Some(Vec::new()),
        _ => None,
    }
}

/// A button of the row of `database`: its id, its words, whether it can be
/// used and what it opens.
fn action(
    id: &str,
    label: &'static str,
    database: &DatabaseResource,
    enabled: bool,
    this: &WeakEntity<DatabasesScreen>,
    open: fn(&mut DatabasesScreen, Id, &mut Window, &mut Context<DatabasesScreen>),
) -> AnyElement {
    let this = this.clone();
    let database_id = database.id;
    kit::action(
        ElementId::Name(format!("{id}-{database_id}").into()),
        label,
        Some(words::action_name(label, database)),
        enabled,
        move |_, window, cx| {
            let _ = this.update(cx, |this, cx| open(this, database_id, window, cx));
        },
    )
    .into_any_element()
}

/// The row of one database, with Connect or Change service, Disconnect while
/// it is connected, Start or Stop when it has a server, and Delete. One that
/// is being deleted has no buttons.
fn row(
    database: &DatabaseResource,
    services: Option<&[ServiceName]>,
    can_connect: bool,
    this: &WeakEntity<DatabasesScreen>,
) -> ListRow {
    let mut actions = Vec::new();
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
            can_connect,
            this,
            DatabasesScreen::connect,
        ));
        if connected {
            actions.push(action(
                "disconnect",
                words::DISCONNECT,
                database,
                true,
                this,
                DatabasesScreen::disconnect,
            ));
        }
        if let Some(start) = databases::can_run(database) {
            let label = if start { words::START } else { words::STOP };
            actions.push(action(
                "run",
                label,
                database,
                true,
                this,
                DatabasesScreen::run,
            ));
        }
        actions.push(action(
            "delete",
            words::DELETE,
            database,
            true,
            this,
            DatabasesScreen::delete,
        ));
    }
    ListRow {
        main: database.spec.name.clone(),
        beside: words::row_detail(database, services),
        name: words::row_name(database, services),
        current: false,
        actions,
    }
}

impl Render for DatabasesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let list = self.list(cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            // Room for a row's text beside its four buttons.
            .max_w(px(800.))
            .child(self.choice.clone())
            .children(list)
            .into_any_element()
    }
}
