//! What is read of one service, and the dialogs that change it: each part that
//! can change has its own. [`crate::service_panel`] draws it.

use std::{rc::Rc, time::Duration};

use canaveral_sdk::types::{Id, Node, ServiceReplicaOutput, ServiceResource};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement as _, Subscription, Task, WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, Session, WithSpec},
    model::{
        errors::{self, Wording},
        live::LiveState,
        route::Route,
        secrets,
        service_forms::{self, ContainerForm},
        services::{self, Copy, CopyState},
        text::{
            permanent as shared, secrets as secret_words, services as words,
            volume_use as volume_words,
        },
        volume_use::{self, Around, Offer},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, Content, Done, Form, Values},
    permanent::{self, field, Reload, Version},
    service_size::SizeForm,
    show_app::ServiceTile,
    Navigate,
};

/// How long the service from before a change is shown without a word. Most
/// answers are there sooner, and a line that comes and goes would only flicker.
const PATIENCE: Duration = Duration::from_millis(500);

/// Something this screen reads only for some, or only at times.
struct Extra<T> {
    live: Entity<Live<T>>,
    _observing: Subscription,
}

pub struct ServiceScreen {
    place: (Id, Id, Id),
    session: Entity<Session>,
    service: Entity<Live<WithSpec<ServiceResource>>>,
    /// The service from before a change made here, and for which session it was
    /// read. It is shown until the changed one is read: without it everything
    /// would go for a moment, and the focus with the button that has it.
    before: Option<(u64, WithSpec<ServiceResource>)>,
    /// Runs while the changed one is read, and says when that takes long.
    waiting: Option<Task<()>>,
    late: bool,
    /// The nodes, for their names. Only an operator may list them.
    nodes: Option<Extra<Vec<Node>>>,
    /// What the copies wrote before they stopped, once one is not well.
    last_exit: Option<Extra<ServiceResource>>,
    /// What members see of it.
    tile: Entity<ServiceTile>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 3],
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
        let tile = cx.new(|cx| ServiceTile::new(organisation, project, id, cx));
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| this.follow(cx)),
                cx.observe(&service, |this, _, cx| this.follow(cx)),
                cx.observe(&tile, |_, _, cx| cx.notify()),
            ],
            place: (organisation, project, id),
            session,
            service,
            before: None,
            waiting: None,
            late: false,
            nodes: None,
            last_exit: None,
            tile,
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn service(&self) -> &Entity<Live<WithSpec<ServiceResource>>> {
        &self.service
    }

    pub fn tile(&self) -> &Entity<ServiceTile> {
        &self.tile
    }

    /// The dialog that changes the service, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn loaded(&self, cx: &Context<Self>) -> Option<WithSpec<ServiceResource>> {
        self.service.read(cx).state().loaded().cloned()
    }

    /// The service as it was read last, also while it is read again after a
    /// change made here. Only what [`Self::loaded`] gives can be changed.
    pub fn shown<'a>(&'a self, cx: &'a App) -> Option<&'a WithSpec<ServiceResource>> {
        match self.service.read(cx).state() {
            LiveState::Loading => {
                let (epoch, before) = self.before.as_ref()?;
                (self.session.read(cx).epoch() == Some(*epoch)).then_some(before)
            }
            state => state.loaded(),
        }
    }

    /// Whether the service that is shown is from before a change made here, and
    /// the changed one takes long to come. Nothing can be changed until then.
    pub fn late(&self, cx: &App) -> bool {
        self.late && self.service.read(cx).state().is_loading()
    }

    /// Keeps what is shown until the service is read again. When that starts
    /// anew before the last read ended, the service from before that one stays.
    fn keep(&mut self, cx: &mut Context<Self>) {
        let epoch = self.session.read(cx).epoch();
        if let Some(before) = epoch.zip(self.loaded(cx)) {
            self.before = Some(before);
        }
        if self.waiting.is_none() {
            self.waiting = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PATIENCE).await;
                let _ = this.update(cx, |this, cx| {
                    this.late = true;
                    cx.notify();
                });
            }));
        }
    }

    /// Reads the service again, and the lists it is in.
    fn reload(&self, cx: &Context<Self>) -> Reload {
        let (organisation, project, _) = self.place;
        let (screen, service) = (cx.weak_entity(), self.service.clone());
        Rc::new(move |cx| {
            let _ = screen.update(cx, |screen, cx| {
                screen.keep(cx);
            });
            service.update(cx, |live, cx| live.reload(cx));
            live::reload_services(organisation, project, cx);
            live::reload_things(organisation, project, cx);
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
            if !read.revision.same_settings(&now.revision) {
                return Err(errors::REOPEN_CHANGED);
            }
            Ok(now.revision.clone())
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
        self.show(change, form, done, window, cx);
    }

    fn show(
        &mut self,
        change: Change,
        form: Form,
        done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let removes = done.is_some();
        let dialog = change_dialog::open_form(change, form, done, window, cx);
        self.dialog = Some(dialog.downgrade());
        // The note of a removal says which service it is, with what is lost.
        if let Some(read) = self.loaded(cx).filter(|_| !removes) {
            change_dialog::about(&self.dialog, read.resource.spec.name, cx);
        }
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
        let (place, version, reload) = (self.place, self.version(&read), self.reload(cx));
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
        if stop {
            change_dialog::start_at_cancel(&self.dialog, window, cx);
        }
    }

    /// Opens the dialog that lets the service open connections to the internet,
    /// or that takes this away again.
    pub fn change_internet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let on = !services::internet(&read.resource.spec);
        let (title, intro, submit) = match on {
            true => (
                words::INTERNET_ON_TITLE,
                words::INTERNET_ON_INTRO,
                words::INTERNET_ON,
            ),
            false => (
                words::INTERNET_OFF_TITLE,
                words::INTERNET_OFF_INTRO,
                words::INTERNET_OFF,
            ),
        };
        let mut note = words::internet(&read.resource, on);
        note.extend(words::managed(&read.resource));
        let (place, version, reload) = (self.place, self.version(&read), self.reload(cx));
        let send = Box::new(move |_: &Values, cx: &mut App| {
            let (version, reload) = (version(cx)?, reload.clone());
            api::set_internet(place, version, &read.spec, on, move |cx| reload(cx), cx)
        });
        let change = Change::new(title, intro, Vec::new(), submit, send);
        let form = Form {
            note,
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that replaces every copy.
    pub fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (place, reload) = (self.place, self.reload(cx));
        let send = Box::new(move |_: &Values, cx: &mut App| {
            let reload = reload.clone();
            api::restart(place, move |cx| reload(cx), cx)
        });
        let (title, intro) = (words::RESTART_TITLE, words::RESTART_INTRO);
        let mut change = Change::new(title, intro, Vec::new(), words::RESTART, send);
        change.describe = errors::describe_restart;
        let form = Form {
            note: words::restarting(),
            ..Form::default()
        };
        self.show(change, form, None, window, cx);
    }

    /// Opens the dialog that changes how many copies there are and how much
    /// each of them gets.
    pub fn change_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (place, version, reload) = (self.place, self.version(&read), self.reload(cx));
        let WithSpec { resource, spec, .. } = read;
        let nodes = self.nodes.as_ref().map(|nodes| nodes.live.clone());
        let size = cx.new(|cx| SizeForm::new(&resource.spec, place.0, nodes, window, cx));
        let intro = match services::rest(&resource) {
            None => words::SIZE_INTRO,
            Some(_) => words::SIZE_LATER_INTRO,
        };
        let drawn = size.clone();
        let form = Form {
            note: words::managed(&resource),
            content: Some(Content {
                fields: size.read(cx).fields(),
                draw: Rc::new(move |editing, cx| {
                    drawn.update(cx, |size, _| size.edit(editing));
                    drawn.clone().into_any_element()
                }),
            }),
            ..Form::default()
        };
        let change = Change::new(
            words::CHANGE_SIZE,
            intro,
            Vec::new(),
            shared::SAVE,
            Box::new(move |_, cx| {
                let entry = size.read(cx).entry(cx)?;
                let (version, reload) = (version(cx)?, reload.clone());
                api::edit_size(place, version, &spec, &entry, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that changes what container `index` listens on and is
    /// checked by.
    pub fn change_container(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let version = self.version(&read);
        let WithSpec { resource, spec, .. } = read;
        let Some(fill) = service_forms::container_fill(&resource.spec, index) else {
            return;
        };
        let containers = &resource.spec.workload.config.containers;
        let mut note = match containers.as_slice() {
            [_] => Vec::new(),
            several => vec![format!("{} {}", words::CONTAINER, several[index].name)],
        };
        note.extend(words::managed(&resource));
        let (place, reload) = (self.place, self.reload(cx));
        let intro = match services::rest(&resource) {
            None => words::CONTAINER_INTRO,
            Some(_) => words::CONTAINER_LATER_INTRO,
        };
        let change = Change::new(
            words::CHANGE_CONTAINER,
            intro,
            vec![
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
                    ports: &values.text[0],
                    check: &values.text[1],
                    interval: &values.text[2],
                    timeout: &values.text[3],
                    failures: &values.text[4],
                    successes: &values.text[5],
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
        let (place, version, reload) = (self.place, self.version(&read), self.reload(cx));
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

    /// Gives the service a secret that was just made, as the next step.
    pub fn give_new_secret(
        &mut self,
        made: (Id, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.give_secret(vec![made], window, cx);
        change_dialog::start_at_cancel(&self.dialog, window, cx);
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
        let (place, version, reload) = (self.place, self.version(&read), self.reload(cx));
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

    /// Opens the dialog that gives a container of the service one of these
    /// volumes. What there is only one of is not asked.
    pub fn give_volume(&mut self, offers: Vec<Offer>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let service = read.resource.clone();
        let writers = volume_use::writers(&service);
        let named = |offer| volume_words::offer(offer, self.nodes(cx));
        let mut note = Vec::new();
        let mut choices = Vec::new();
        let asks_volume = offers.len() > 1;
        if asks_volume {
            let options = offers
                .iter()
                .map(|offer| (offer.id.to_string(), named(offer)));
            choices.push(ChoiceSpec {
                id: "volume-choice",
                name: volume_words::VOLUME_CHOICE,
                options: options.collect(),
                selected: None,
            });
        } else {
            note.extend(offers.first().map(named));
        }
        let asks_writer = writers.len() > 1;
        if asks_writer {
            let options = writers.iter().map(|(_, name)| (name.clone(), name.clone()));
            choices.push(ChoiceSpec {
                id: "writer-choice",
                name: volume_words::WRITER_CHOICE,
                options: options.collect(),
                selected: None,
            });
        }
        if volume_use::moves(&service, &offers) {
            note.push(volume_words::FOLLOWS.into());
        }
        note.push(volume_words::HIDES.into());
        note.extend(words::managed(&service));
        let intro = match services::rest(&service) {
            None => volume_words::GIVE_INTRO,
            Some(_) => volume_words::GIVE_LATER_INTRO,
        };
        let (place, version, reload) = (self.place, self.version(&read), self.reload(cx));
        let screen = cx.weak_entity();
        let send = Box::new(move |values: &Values, cx: &mut App| {
            let mut chosen = values.choices.iter().copied();
            let mut choose = |asked: bool| if asked { chosen.next()? } else { Some(0) };
            let offer = choose(asks_volume).and_then(|index| offers.get(index));
            let writer = choose(asks_writer).and_then(|index| writers.get(index));
            let offer = offer.ok_or(errors::VOLUME_MISSING)?;
            let (container, _) = writer.ok_or(errors::WRITER_MISSING)?;
            let folder = volume_use::folder(&values.text[0], &service, *container)?;
            let (organisation, project, _) = place;
            // Much may have changed since the dialog opened.
            if let Err(why) = still_free(place, offer.id, &service, &screen, cx) {
                live::reload_volumes(organisation, project, cx);
                return Err(why);
            }
            let given = (offer.id, Some((*container, folder)));
            let (version, reload) = (version(cx)?, reload.clone());
            let reload = move |cx: &mut App| {
                reload(cx);
                live::reload_volumes(organisation, project, cx);
            };
            api::edit_volumes(place, version, &read.spec, given, reload, cx)
        });
        let folder = field(
            "volume-folder",
            volume_words::FOLDER_FIELD,
            volume_words::FOLDER.into(),
        );
        let title = volume_words::GIVE_TITLE;
        let change = Change::new(title, intro, vec![folder], volume_words::GIVE, send);
        let form = Form {
            note,
            choices,
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Gives the service a volume that was just made, as the next step.
    pub fn give_new_volume(&mut self, made: Offer, window: &mut Window, cx: &mut Context<Self>) {
        self.give_volume(vec![made], window, cx);
        change_dialog::start_at_cancel(&self.dialog, window, cx);
    }

    /// Opens the dialog that takes a volume, which the app has at `folder`,
    /// from the service. The project keeps it with its data.
    pub fn take_volume(
        &mut self,
        (volume, folder): (Id, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let note = volume_words::taking(&folder, &read.resource, self.nodes(cx));
        let intro = match services::rest(&read.resource) {
            None => volume_words::TAKE_INTRO,
            Some(_) => volume_words::TAKE_LATER_INTRO,
        };
        let (place, version, reload) = (self.place, self.version(&read), self.reload(cx));
        let send = Box::new(move |_: &Values, cx: &mut App| -> Result<_, Wording> {
            let (version, reload) = (version(cx)?, reload.clone());
            let (organisation, project, _) = place;
            let reload = move |cx: &mut App| {
                reload(cx);
                live::reload_volumes(organisation, project, cx);
            };
            api::edit_volumes(place, version, &read.spec, (volume, None), reload, cx)
        });
        let title = volume_words::TAKE_TITLE;
        let change = Change::new(title, intro, Vec::new(), volume_words::TAKE, send);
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
            self.reload(cx),
        );
        let form = Form {
            note: words::managed(&read.resource),
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    pub(crate) fn roll_back(
        &mut self,
        earlier: canaveral_sdk::types::ServiceVersion,
        refresh_history: Reload,
        may_change: Rc<dyn Fn(&App) -> bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::service_panel::model::{deployments, text as panel};
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let newest = self.service.clone();
        let opened = read.resource.generation;
        let version = move |cx: &App| {
            if !may_change(cx) {
                return Err(errors::SERVICE_CHANGE_FOR_ADMINS);
            }
            match newest.read(cx).state() {
                LiveState::Failed(problem) => Err(problem.clone()),
                LiveState::Loaded(now)
                    if now.resource.generation != opened
                        || !now.revision.same_settings(&read.revision) =>
                {
                    Err(errors::REOPEN_CHANGED)
                }
                LiveState::Loaded(now) => Ok(now.revision.clone()),
                _ => Ok(read.revision.clone()),
            }
        };
        let generation = earlier.generation;
        let reload = self.reload(cx);
        let place = self.place;
        let mut change = Change::new(
            panel::ROLLBACK_TITLE,
            panel::ROLLBACK_INTRO,
            Vec::new(),
            panel::ROLLBACK,
            Box::new(move |_, cx| {
                let version = version(cx)?;
                let (reload, refresh_history) = (reload.clone(), refresh_history.clone());
                api::roll_back_service(
                    place,
                    version,
                    generation,
                    move |cx| {
                        reload(cx);
                        refresh_history(cx);
                    },
                    cx,
                )
            }),
        );
        change.describe = errors::describe_service_rollback;
        let mut note = vec![
            panel::version(generation),
            panel::deployment_images(&earlier.spec),
        ];
        if !earlier.was_ready {
            note.push(panel::NEVER_READY.into());
        }
        if crate::model::services::rest(&read.resource).is_none() {
            note.push(panel::ROLLBACK_RESTARTS.into());
            if read.resource.spec.workload.config.replicas == 1 {
                note.push(panel::ROLLBACK_ONE_AWAY.into());
            }
        }
        note.extend([panel::ROLLBACK_KEPT.into(), panel::ROLLBACK_PORTS.into()]);
        let ports = deployments::restored_ports(&earlier.spec, &read.resource.spec);
        if !ports.is_empty() {
            note.push(panel::restored_ports(&ports));
        }
        let form = Form {
            note,
            ..Form::default()
        };
        self.show(change, form, None, window, cx);
    }

    /// Opens the dialog that changes who manages the service.
    pub fn manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let version = self.version(&read);
        let (change, form) = permanent::manage(Kind::Service, self.place, version, self.reload(cx));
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
            self.reload(cx),
            (self.navigate.clone(), Route::Services),
        );
        change.submit = words::REMOVE;
        let form = Form {
            note: words::removal(&read.resource),
            ..Form::default()
        };
        self.open(change, form, Some(done), window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    /// Reads the nodes for an operator, and what the copies wrote before they
    /// stopped once one of them is not well, which asks the nodes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if !self.service.read(cx).state().is_loading() {
            self.before = None;
            self.waiting = None;
            self.late = false;
        }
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
        let generation = self.shown(cx).map(|read| read.resource.generation);
        self.last_exit()
            .and_then(|last_exit| last_exit.read(cx).state().loaded())
            .filter(|read| Some(read.generation) == generation)
            .and_then(|read| read.replica_output.as_deref())
            .unwrap_or_default()
    }

    /// The service as it was read last, with how each of its copies does.
    pub fn known(&self, cx: &App) -> Option<(ServiceResource, Vec<Copy>)> {
        let service = &self.shown(cx)?.resource;
        let copies = services::with_output(services::copies(service), self.output(cx));
        Some((service.clone(), copies))
    }
}

/// Whether the service of `screen` can have a volume, by what was read last.
fn still_free(
    (organisation, project, _): (Id, Id, Id),
    volume: Id,
    service: &ServiceResource,
    screen: &WeakEntity<ServiceScreen>,
    cx: &mut App,
) -> Result<(), Wording> {
    let volumes = live::volumes(organisation, project, cx);
    let services = live::service_resources(organisation, project, cx);
    // Nothing read them for a volume that was just made, which none has.
    let known_vms = live::known_vms(organisation, project, cx);
    let vms = match &known_vms {
        Some(vms) => vms.read(cx).state().items(),
        None => Some(&[][..]),
    };
    let volumes = volumes.read(cx).state().items();
    let services = services.read(cx).state().items();
    let (Some(volumes), Some(services), Some(vms)) = (volumes, services, vms) else {
        return Err(errors::VOLUME_NOT_FREE);
    };
    let screen = screen.upgrade();
    let screen = screen.as_ref().map(|screen| screen.read(cx));
    let now = screen.and_then(|screen| screen.service.read(cx).state().loaded());
    let around = Around {
        volumes,
        services,
        vms,
        nodes: screen.map_or(&[], |screen| screen.nodes(cx)),
    };
    let service = now.map_or(service, |now| &now.resource);
    let unread = screen.is_some_and(|screen| {
        let nodes = screen.nodes.as_ref();
        nodes.is_some_and(|nodes| !nodes.live.read(cx).state().has_answered())
    });
    match around.check(service, volume) {
        Err(why) if unread && why == errors::VOLUME_ELSEWHERE => Err(errors::MACHINES_UNREAD),
        checked => checked.map(|_| ()),
    }
}
