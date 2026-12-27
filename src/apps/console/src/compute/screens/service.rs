//! One service, reached from the Services screen: what it runs, how each of
//! its copies does and on which node, what stands in the way of one that has
//! no node, and what a copy that stopped wrote last.

use canaveral_sdk::types::{Id, Node, ServiceReplicaOutput, ServiceResource};
use gpui_kit::{
    div, AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window,
};

use crate::{
    api::{live, Live, Session, WithSpec},
    kit::{self, ListRow},
    model::{
        services::{self, Copy, CopyState},
        text::services as words,
    },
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
    _observing: [Subscription; 2],
}

impl ServiceScreen {
    pub fn new(organisation: Id, project: Id, id: Id, cx: &mut Context<Self>) -> Self {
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
        };
        this.follow(cx);
        this
    }

    pub fn service(&self) -> &Entity<Live<WithSpec<ServiceResource>>> {
        &self.service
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

    /// What the nodes answered of the copies that stopped, if they did.
    fn output<'a>(&self, cx: &'a Context<Self>) -> &'a [ServiceReplicaOutput] {
        self.last_exit
            .as_ref()
            .and_then(|last_exit| last_exit.live.read(cx).state().loaded())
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
        kit::section(
            "copies",
            words::COPIES_SECTION,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .children(blocked)
                .child(kit::rows("copy-rows", words::COPIES_LIST, rows, cx)),
            cx,
        )
        .into_any_element()
    }

    /// What the copies that stopped wrote last.
    fn last_error(&self, copies: &[Copy], cx: &Context<Self>) -> Option<AnyElement> {
        let last_exit = &self.last_exit.as_ref()?.live;
        let errors = services::last_errors(copies, self.output(cx));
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
                let copies = services::with_output(services::copies(service), self.output(cx));
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(kit::section(
                        "details",
                        words::DETAILS_SECTION,
                        kit::fields("service-fields", words::details(service, &copies), cx),
                        cx,
                    ))
                    .child(self.copies(service, &copies, cx))
                    .children(self.last_error(&copies, cx))
                    .child(self.logs(cx))
                    .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }
}
