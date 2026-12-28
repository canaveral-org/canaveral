//! One service, reached from the Services screen: what it runs, how each of
//! its copies does and on which node, what stands in the way of one that has
//! no node, and what a copy that stopped wrote last. Each part of it that can
//! change has its own dialog.

use std::rc::Rc;

use canaveral_sdk::types::{Id, Node, PermanentState, ServiceReplicaOutput, ServiceResource};
use gpui_kit::{
    div, AnyElement, App, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, Session, WithSpec},
    kit::{self, ListRow},
    model::{
        errors,
        route::Route,
        service_forms::{self, ContainerForm},
        services::{self, Copy, CopyState, Rest},
        text::{permanent as shared, services as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, Done, Form, Values},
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

    /// The buttons that change the service, and with several containers a row
    /// for each. A service that is being removed takes no change any more.
    fn actions(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let enabled = service.state != PermanentState::Deleting;
        type Open = fn(&mut ServiceScreen, &mut Window, &mut Context<ServiceScreen>);
        let action = |id: &'static str, label: &'static str, open: Open| {
            let open = cx.listener(move |this, _, window, cx| open(this, window, cx));
            kit::action(id, label, None, enabled, open).into_any_element()
        };
        let (id, label) = match services::rest(service) {
            None => ("stop", words::STOP),
            Some(_) => ("start", words::START),
        };
        let mut actions = vec![
            action(id, label, Self::stop_or_start),
            action("change-copies", words::CHANGE_COPIES, Self::change_copies),
        ];
        let containers = &service.spec.workload.config.containers;
        let rows = (containers.len() > 1).then(|| {
            let rows = containers.iter().enumerate().map(|(index, container)| {
                let open = cx.listener(move |this, _, window, cx| {
                    this.change_container(index, window, cx);
                });
                ListRow {
                    main: container.name.clone(),
                    beside: words::container_row(container),
                    name: container.name.clone(),
                    current: false,
                    actions: vec![kit::action(
                        ElementId::Name(format!("change-container-{index}").into()),
                        words::CHANGE,
                        Some(words::change_container(&container.name)),
                        enabled,
                        open,
                    )
                    .into_any_element()],
                }
            });
            kit::rows("container-rows", words::CONTAINERS, rows.collect(), cx)
        });
        if rows.is_none() {
            actions.push(action(
                "change-container",
                words::CHANGE_CONTAINER,
                |this, window, cx| this.change_container(0, window, cx),
            ));
        }
        actions.extend([
            action("edit-json", shared::EDIT_JSON, Self::edit_as_json),
            action("manage", shared::MANAGE, Self::manage),
            action("remove", words::REMOVE, Self::remove),
        ]);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::row("service-changes", actions))
            .children(rows)
            .into_any_element()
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

    /// What the nodes answered of the copies of `service` that stopped, if
    /// they did. What copies with other settings wrote says nothing of these.
    fn output<'a>(
        &self,
        service: &ServiceResource,
        cx: &'a Context<Self>,
    ) -> &'a [ServiceReplicaOutput] {
        self.last_exit
            .as_ref()
            .and_then(|last_exit| last_exit.live.read(cx).state().loaded())
            .filter(|read| read.generation == service.generation)
            .and_then(|read| read.replica_output.as_deref())
            .unwrap_or_default()
    }

    fn copies(&self, service: &ServiceResource, copies: &[Copy], cx: &Context<Self>) -> AnyElement {
        let nodes = self
            .nodes
            .as_ref()
            .and_then(|nodes| nodes.live.read(cx).state().loaded())
            .map_or(&[][..], Vec::as_slice);
        let blocked = words::blocked(service, copies);
        let rows = copies
            .iter()
            .map(|copy| {
                let (main, beside) = (words::copy_main(copy), words::copy_detail(copy, nodes));
                ListRow {
                    name: format!("{main}. {beside}"),
                    main,
                    beside,
                    current: false,
                    actions: Vec::new(),
                }
            })
            .collect();
        let blocked = (!blocked.is_empty()).then(|| kit::note("blocked", blocked, cx));
        let rest = services::rest(service).filter(|_| copies.is_empty());
        let none = rest.map(|rest| match rest {
            Rest::Stopping => words::NO_COPY_REPORTED,
            Rest::Stopped(_) => words::NO_COPY,
        });
        kit::section(
            "copies",
            words::COPIES_SECTION,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .children(blocked)
                .child(match none {
                    Some(none) => {
                        kit::paragraphs("no-copy", vec![none.into()], cx).into_any_element()
                    }
                    None => kit::rows("copy-rows", words::COPIES_LIST, rows, cx).into_any_element(),
                }),
            cx,
        )
        .into_any_element()
    }

    /// What the copies that stopped wrote last.
    fn last_error(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let last_exit = &self.last_exit.as_ref()?.live;
        let errors = services::last_errors(copies, self.output(service, cx));
        // A copy that only starts for the first time wrote nothing before.
        let expected = copies.iter().any(|copy| {
            copy.stopped || matches!(copy.state, CopyState::Unhealthy | CopyState::Stopped)
        });
        let loaded = last_exit.read(cx).state().loaded().is_some();
        if errors.is_empty() && (loaded || !expected) {
            return None;
        }
        let reload = last_exit.clone();
        let content = kit::live(
            "last-error-data",
            last_exit.read(cx).state(),
            kit::LiveText {
                loading: words::LAST_ERROR_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |_| {
                let notes = errors.iter().enumerate().map(|(index, (error, copies))| {
                    let texts = vec![words::error_of(copies), words::last_error(error)];
                    div().id(index).child(kit::note("error", texts, cx))
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(notes)
                    .into_any_element()
            },
            cx,
        );
        Some(kit::section("last-error", words::LAST_ERROR_SECTION, content, cx).into_any_element())
    }

    /// Where the logs of the copies go, once the API gives them.
    fn logs(&self, cx: &Context<Self>) -> AnyElement {
        kit::section(
            "logs",
            words::LOGS_SECTION,
            kit::paragraphs("logs-later", vec![words::LOGS_LATER.into()], cx),
            cx,
        )
        .into_any_element()
    }
}

impl Render for ServiceScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let reload = self.service.clone();
        kit::live(
            "service-data",
            self.service.read(cx).state(),
            kit::LiveText {
                loading: words::SERVICE_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |read| {
                let service = &read.resource;
                let copies =
                    services::with_output(services::copies(service), self.output(service, cx));
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(kit::section(
                        "details",
                        words::DETAILS_SECTION,
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(self.actions(service, cx))
                            .child(kit::fields(
                                "service-fields",
                                words::details(service, &copies),
                                cx,
                            )),
                        cx,
                    ))
                    .child(self.copies(service, &copies, cx))
                    .children(self.last_error(service, &copies, cx))
                    .child(self.logs(cx))
                    .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }
}
