//! What is read of one service, and the dialogs that change it: each part that
//! can change has its own. [`crate::service_panel`] draws it.

use std::rc::Rc;

use canaveral_sdk::types::{Id, Node, ServiceReplicaOutput, ServiceResource};
use gpui_kit::{App, Context, Entity, Subscription, WeakEntity, Window};

use crate::{
    api::{self, live, Kind, Live, Session, WithSpec},
    model::{
        errors::{self, Wording},
        route::Route,
        secrets,
        service_forms::{self, ContainerForm},
        services::{self, Copy, CopyState},
        text::{permanent as shared, secrets as secret_words, services as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Done, Form, Values},
    permanent::{self, field, Reload, Version},
    Navigate,
};

/// Something this screen reads only for some, or only at times.
struct Extra<T> {
    live: Entity<Live<T>>,
    _observing: Subscription,
}

pub struct ServiceScreen {
    place: (Id, Id, Id),
    session: Entity<Session>,
    service: Entity<Live<WithSpec<ServiceResource>>>,
    /// The nodes, for their names. Only an operator may list them.
    nodes: Option<Extra<Vec<Node>>>,
    /// What the copies wrote before they stopped, once one is not well.
    last_exit: Option<Extra<ServiceResource>>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl ServiceScreen {
    pub fn new(
        organisation: Id,
        project: Id,
        id: Id,
        navigate: Navigate,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let service = live::service(organisation, project, id, cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| this.follow(cx)),
                cx.observe(&service, |this, _, cx| this.follow(cx)),
            ],
            place: (organisation, project, id),
            session,
            service,
            nodes: None,
            last_exit: None,
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn service(&self) -> &Entity<Live<WithSpec<ServiceResource>>> {
        &self.service
    }

    /// The dialog that changes the service, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn loaded(&self, cx: &Context<Self>) -> Option<WithSpec<ServiceResource>> {
        self.service.read(cx).state().loaded().cloned()
    }

    /// Reads the service again, and the lists it is in.
    fn reload(&self) -> Reload {
        let (organisation, project, _) = self.place;
        let service = self.service.clone();
        Rc::new(move |cx| {
            service.update(cx, |live, cx| live.reload(cx));
            live::reload_services(organisation, project, cx);
        })
    }

    /// The newest version read, for a change of the service as `read`. The
    /// reports of the nodes raise the version too, and are no reason to refuse
    /// a change. Other settings or another manager are: someone changed them,
    /// and the dialog has to open again.
    fn version(&self, read: &WithSpec<ServiceResource>) -> Version {
        let (service, read) = (self.service.clone(), read.clone());
        Rc::new(move |cx| {
            let now = service.read(cx).state().loaded().unwrap_or(&read);
            if now.spec != read.spec || now.resource.managed_by != read.resource.managed_by {
                return Err(errors::REOPEN_CHANGED);
            }
            Ok(now.resource.version)
        })
    }

    fn open(
        &mut self,
        mut change: Change,
        form: Form,
        done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        change.describe = match done {
            Some(_) => errors::describe_service_removal,
            None => errors::describe_service_change,
        };
        let dialog = change_dialog::open_form(change, form, done, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that stops the service, or starts it when it is
    /// stopped.
    pub fn stop_or_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let stop = services::rest(&read.resource).is_none();
        let (title, intro, submit) = match stop {
            true => (words::STOP_TITLE, words::STOP_INTRO, words::STOP),
            false => (words::START_TITLE, words::START_INTRO, words::START),
        };
        let mut note = match stop {
            true => words::stopping(),
            false => words::starting(&read.resource),
        };
        note.extend(words::managed(&read.resource));
        let (place, version, reload) = (self.place, self.version(&read), self.reload());
        let send = Box::new(move |_: &Values, cx: &mut App| {
            let (version, reload) = (version(cx)?, reload.clone());
            api::set_stopped(place, version, &read.spec, stop, move |cx| reload(cx), cx)
        });
        let change = Change::new(title, intro, Vec::new(), submit, send);
        let form = Form {
            note,
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that changes how many copies there are.
    pub fn change_copies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (place, version, reload) = (self.place, self.version(&read), self.reload());
        let WithSpec { resource, spec } = read;
        let form = Form {
            note: words::managed(&resource),
            ..Form::default()
        };
        let copies = resource.spec.workload.config.replicas.to_string();
        let intro = match services::rest(&resource) {
            None => words::COPIES_INTRO,
            Some(_) => words::COPIES_LATER_INTRO,
        };
        let change = Change::new(
            words::CHANGE_COPIES,
            intro,
            vec![field("service-copies", words::COPIES_FIELD, copies)],
            shared::SAVE,
            Box::new(move |values, cx| {
                let copies = service_forms::copies(&values.text[0], &resource.spec)?;
                let (version, reload) = (version(cx)?, reload.clone());
                api::edit_copies(place, version, &spec, copies, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that changes what container `index` asks for, listens
    /// on and is checked by.
    pub fn change_container(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let version = self.version(&read);
        let WithSpec { resource, spec } = read;
        let Some(fill) = service_forms::container_fill(&resource.spec, index) else {
            return;
        };
        let containers = &resource.spec.workload.config.containers;
        let mut note = match containers.as_slice() {
            [_] => Vec::new(),
            several => vec![format!("{} {}", words::CONTAINER, several[index].name)],
        };
        note.extend(words::managed(&resource));
        let (place, reload) = (self.place, self.reload());
        let intro = match services::rest(&resource) {
            None => words::CONTAINER_INTRO,
            Some(_) => words::CONTAINER_LATER_INTRO,
        };
        let change = Change::new(
            words::CHANGE_CONTAINER,
            intro,
            vec![
                field("service-resources", words::RESOURCES_FIELD, fill.resources),
                field("service-ports", words::PORTS_FIELD, fill.ports),
                field("service-check", words::CHECK_FIELD, fill.check),
                field("service-interval", words::INTERVAL_FIELD, fill.interval),
                field("service-timeout", words::TIMEOUT_FIELD, fill.timeout),
                field("service-failures", words::FAILURES_FIELD, fill.failures),
                field("service-successes", words::SUCCESSES_FIELD, fill.successes),
            ],
            shared::SAVE,
            Box::new(move |values, cx| {
                let form = ContainerForm {
                    resources: &values.text[0],
                    ports: &values.text[1],
                    check: &values.text[2],
                    interval: &values.text[3],
                    timeout: &values.text[4],
                    failures: &values.text[5],
                    successes: &values.text[6],
                };
                let entry = service_forms::container(&form, &resource.spec, index)?;
                let (version, reload) = (version(cx)?, reload.clone());
                let changed = (index, &entry);
                api::edit_container(place, version, &spec, changed, move |cx| reload(cx), cx)
            }),
        );
        let form = Form {
            note,
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that gives a container of the service one of these
    /// secrets. What there is only one of is not asked.
    pub fn give_secret(
        &mut self,
        offers: Vec<(Id, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let readers = secrets::readers(&read.resource);
        let only = match offers.as_slice() {
            [(_, name)] => Some(name.as_str()),
            _ => None,
        };
        let note = secret_words::moving(only, &read.resource);
        let mut choices = Vec::new();
        let asks_secret = only.is_none();
        if asks_secret {
            let options = offers
                .iter()
                .map(|(id, name)| (id.to_string(), name.clone()));
            choices.push(ChoiceSpec {
                id: "secret-choice",
                name: secret_words::SECRET_CHOICE,
                options: options.collect(),
                selected: None,
            });
        }
        let asks_reader = readers.len() > 1;
        if asks_reader {
            let options = readers.iter().map(|(_, name)| (name.clone(), name.clone()));
            choices.push(ChoiceSpec {
                id: "reader-choice",
                name: secret_words::READER_CHOICE,
                options: options.collect(),
                selected: None,
            });
        }
        let intro = match services::rest(&read.resource) {
            None => secret_words::GIVE_INTRO,
            Some(_) => secret_words::GIVE_LATER_INTRO,
        };
        let (place, version, reload) = (self.place, self.version(&read), self.reload());
        let send = Box::new(move |values: &Values, cx: &mut App| {
            let mut chosen = values.choices.iter().copied();
            let mut choose = |asked: bool| if asked { chosen.next()? } else { Some(0) };
            let secret = choose(asks_secret).and_then(|index| offers.get(index));
            let reader = choose(asks_reader).and_then(|index| readers.get(index));
            let (secret, _) = secret.ok_or(errors::SECRET_MISSING)?;
            let (container, _) = reader.ok_or(errors::READER_MISSING)?;
            let given = (*container, *secret, true);
            let (version, reload) = (version(cx)?, reload.clone());
            api::edit_secrets(place, version, &read.spec, given, move |cx| reload(cx), cx)
        });
        let title = secret_words::GIVE_TITLE;
        let change = Change::new(title, intro, Vec::new(), secret_words::GIVE, send);
        let form = Form {
            note,
            choices,
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that takes a secret from a container of the service.
    /// The project keeps it.
    pub fn take_secret(
        &mut self,
        container: usize,
        (secret, name): (Id, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let note = secret_words::moving(Some(&name), &read.resource);
        let intro = match services::rest(&read.resource) {
            None => secret_words::TAKE_INTRO,
            Some(_) => secret_words::TAKE_LATER_INTRO,
        };
        let (place, version, reload) = (self.place, self.version(&read), self.reload());
        let send = Box::new(move |_: &Values, cx: &mut App| -> Result<_, Wording> {
            let (version, reload) = (version(cx)?, reload.clone());
            let taken = (container, secret, false);
            api::edit_secrets(place, version, &read.spec, taken, move |cx| reload(cx), cx)
        });
        let title = secret_words::TAKE_TITLE;
        let change = Change::new(title, intro, Vec::new(), secret_words::TAKE, send);
        let form = Form {
            note,
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that edits the spec as JSON.
    pub fn edit_as_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let change = permanent::edit_as_json(
            Kind::Service,
            words::EDIT_JSON_TITLE,
            self.place,
            self.version(&read),
            api::spec_text(&read.spec),
            self.reload(),
        );
        let form = Form {
            note: words::managed(&read.resource),
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that changes who manages the service.
    pub fn manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let version = self.version(&read);
        let (change, form) = permanent::manage(Kind::Service, self.place, version, self.reload());
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that removes the service, which says what is lost,
    /// then goes back to the list.
    pub fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (mut change, done) = permanent::delete(
            Kind::Service,
            (words::REMOVE_TITLE, words::REMOVE_INTRO),
            self.place,
            self.version(&read),
            self.reload(),
            (self.navigate.clone(), Route::Services),
        );
        change.submit = words::REMOVE;
        let form = Form {
            note: words::removal(&read.resource),
            ..Form::default()
        };
        self.open(change, form, Some(done), window, cx);
    }

    /// Reads the nodes for an operator, and what the copies wrote before they
    /// stopped once one of them is not well, which asks the nodes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let operator = self
            .session
            .read(cx)
            .state()
            .me()
            .is_some_and(|me| me.account.operator);
        if !operator {
            self.nodes = None;
        } else if self.nodes.is_none() {
            let nodes = live::nodes(cx);
            self.nodes = Some(Extra {
                _observing: cx.observe(&nodes, |_, _, cx| cx.notify()),
                live: nodes,
            });
        }
        // Once read it stays: a copy without a health check is healthy again
        // as soon as it starts, however often it stops.
        let trouble = self.last_exit.is_none()
            && self.service.read(cx).state().loaded().is_some_and(|read| {
                services::copies(&read.resource).iter().any(|copy| {
                    copy.stopped || copy.node.is_some() && copy.state != CopyState::Healthy
                })
            });
        if trouble {
            let (organisation, project, id) = self.place;
            let last_exit = live::service_last_exit(organisation, project, id, cx);
            self.last_exit = Some(Extra {
                _observing: cx.observe(&last_exit, |_, _, cx| cx.notify()),
                live: last_exit,
            });
        }
        cx.notify();
    }

    pub fn session(&self) -> &Entity<Session> {
        &self.session
    }

    pub fn signed_in(&self, cx: &App) -> bool {
        self.session.read(cx).state().me().is_some()
    }

    /// The nodes, for whoever may list them.
    pub fn nodes<'a>(&self, cx: &'a App) -> &'a [Node] {
        self.nodes
            .as_ref()
            .and_then(|nodes| nodes.live.read(cx).state().loaded())
            .map_or(&[], Vec::as_slice)
    }

    /// The read of what the copies wrote before they stopped, once one is
    /// not well.
    pub fn last_exit(&self) -> Option<&Entity<Live<ServiceResource>>> {
        self.last_exit.as_ref().map(|last_exit| &last_exit.live)
    }

    /// What the nodes answered of the copies that stopped, if they did. What
    /// copies with other settings wrote says nothing of these.
    pub fn output<'a>(&self, cx: &'a App) -> &'a [ServiceReplicaOutput] {
        let generation = self.service.read(cx).state().loaded();
        let generation = generation.map(|read| read.resource.generation);
        self.last_exit()
            .and_then(|last_exit| last_exit.read(cx).state().loaded())
            .filter(|read| Some(read.generation) == generation)
            .and_then(|read| read.replica_output.as_deref())
            .unwrap_or_default()
    }

    /// The service as it was read last, with how each of its copies does.
    pub fn known(&self, cx: &App) -> Option<(ServiceResource, Vec<Copy>)> {
        let service = &self.service.read(cx).state().loaded()?.resource;
        let copies = services::with_output(services::copies(service), self.output(cx));
        Some((service.clone(), copies))
    }
}
