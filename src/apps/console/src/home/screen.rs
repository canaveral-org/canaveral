//! Health and attention shared by Projects and the cluster summary.

use std::{
    collections::HashMap,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use canaveral_sdk::types::{Id, Node, NodeMetrics};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Subscription, Window,
};

use super::{
    model::{self, Concern},
    text as words,
};
use crate::{
    api::{self, live, Live, Session},
    kit::{self, hue, Gap, Symbol},
    model::{
        live::LiveState,
        map::{ClusterMap, Machine, Work},
        route::Route,
        text::map as map_words,
    },
    screens::{signed_out, Navigate},
};

/// What only an operator can read.
struct Machines {
    nodes: Entity<Live<Vec<Node>>>,
    metrics: Entity<Live<HashMap<Id, NodeMetrics>>>,
    _observing: [Subscription; 2],
}

#[derive(Clone, Copy)]
pub enum Summary {
    Projects,
    Cluster,
}

pub struct HealthScreen {
    summary: Summary,
    session: Entity<Session>,
    navigate: Navigate,
    work: Entity<Live<Work>>,
    machines: Option<Machines>,
    _observing: [Subscription; 2],
}

impl HealthScreen {
    pub fn new(summary: Summary, navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let work = api::all_work(cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
                cx.observe(&work, |_, _, cx| cx.notify()),
            ],
            summary,
            session,
            navigate,
            work,
            machines: None,
        };
        this.follow(cx);
        this
    }

    /// Reads the machines for an operator, and for nobody else.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(me) = self.session.read(cx).state().me() else {
            return;
        };
        if !me.account.operator {
            self.machines = None;
        } else if self.machines.is_none() {
            let (nodes, metrics) = (live::nodes(cx), api::node_metrics(cx));
            self.machines = Some(Machines {
                _observing: [
                    cx.observe(&nodes, |_, _, cx| cx.notify()),
                    cx.observe(&metrics, |_, _, cx| cx.notify()),
                ],
                nodes,
                metrics,
            });
        }
    }

    fn map(&self, nodes: Option<&[Node]>, work: &Work, cx: &App) -> ClusterMap {
        let unmeasured = HashMap::new();
        let machines = self.machines.as_ref();
        let metrics = machines.and_then(|it| it.metrics.read(cx).state().loaded());
        let clock = SystemTime::now().duration_since(UNIX_EPOCH);
        let clock = clock.map_or(0, |time| time.as_secs());
        let metrics = metrics.unwrap_or(&unmeasured);
        model::map(nodes, metrics, work, clock)
    }

    fn open(&self, route: Route) -> kit::OnSelect {
        let navigate = self.navigate.clone();
        Rc::new(move |window, cx| navigate(route, window, cx))
    }

    /// How everything does, once all of it is read.
    fn everything(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let machines = self.machines.as_ref();
        // What was read before someone was away may be hours old, and this says
        // how everything does now.
        let before = self.work.read(cx).catching_up()
            || machines.is_some_and(|it| it.nodes.read(cx).catching_up());
        if before {
            return kit::quiet_line("health-before", map_words::WORK_LOADING, cx)
                .into_any_element();
        }
        if let Some(nodes) = machines.map(|machines| &machines.nodes) {
            // Without them nobody can say that everything is healthy.
            if !matches!(nodes.read(cx).state(), LiveState::Loaded(_)) {
                return state_of(
                    "home-machines",
                    nodes,
                    |_| kit::column("health-pending", Gap::None).into_any_element(),
                    cx,
                );
            }
        }
        let nodes = machines.and_then(|it| it.nodes.read(cx).state().loaded());
        let nodes = nodes.map(Vec::as_slice);
        let state = self.work.read(cx).state();
        if let Some(work) = state.loaded().cloned() {
            return self.shown(&self.map(nodes, &work, cx), &work, window, cx);
        }
        state_of(
            "home-data",
            &self.work,
            |_| kit::column("health-pending", Gap::None).into_any_element(),
            cx,
        )
    }

    fn shown(
        &self,
        map: &ClusterMap,
        work: &Work,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let concerns = model::concerns(map, work);
        let (tone, says) = model::headline(map, work, &concerns);
        let counts = model::amounts(map, work);
        if matches!(self.summary, Summary::Projects) && concerns.is_empty() {
            let summary = if counts.is_empty() {
                says
            } else {
                format!("{says}. {counts}")
            };
            return kit::quiet_line("project-health", summary, cx).into_any_element();
        }
        let headline = kit::health_heading(tone, says, counts, cx);
        match self.summary {
            Summary::Projects => kit::column("project-health", Gap::Group)
                .child(headline)
                .child(self.concerns(&concerns, window, cx))
                .into_any_element(),
            Summary::Cluster => kit::column("cluster-health", Gap::Sections)
                .child(
                    kit::column("cluster-attention", Gap::Group)
                        .child(headline)
                        .children(
                            (!concerns.is_empty()).then(|| self.concerns(&concerns, window, cx)),
                        ),
                )
                .children((!map.machines.is_empty()).then(|| self.cluster(map, cx)))
                .into_any_element(),
        }
    }

    fn concerns(
        &self,
        concerns: &[Concern],
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let rows = concerns
            .iter()
            .map(|concern| self.concern(concern))
            .collect();
        kit::leading_items(
            "concerns",
            words::CONCERNS,
            words::MORE_CONCERNS,
            rows,
            5,
            window,
            cx,
        )
    }

    fn concern(&self, concern: &Concern) -> kit::Item {
        let symbol = concern.kind.map_or(Symbol::Cluster, Symbol::Kind);
        let place = concern.place();
        let name = format!("{}, {place}, {}", concern.name, concern.what);
        kit::Item::new(
            ElementId::Name(format!("look-at-{}", concern.id).into()),
            symbol,
            concern.name.clone(),
            place,
        )
        .named(name)
        .state(Some((concern.tone, concern.what.clone())))
        .open(self.open(concern.opens))
    }

    /// The machines in small, and how full they are together.
    fn cluster(&self, map: &ClusterMap, cx: &App) -> impl IntoElement {
        let full = model::fullness(map);
        let rings = kit::line("cluster-rings", Gap::Group)
            .child(kit::ring(
                "all-processors",
                map_words::PROCESSOR,
                full.processor,
                hue::processor(cx),
                cx,
            ))
            .child(kit::ring(
                "all-memory",
                map_words::MEMORY,
                full.memory,
                hue::memory(cx),
                cx,
            ));
        let rings = kit::column("cluster-usage", Gap::Small)
            .child(rings)
            .children(words::measured(&full).map(|words| kit::quiet(words, cx)));
        let machines = map.machines.iter();
        let machines = machines.map(|it| machine(it, cx).into_any_element());
        let inside = kit::machine::rollup(rings, machines.collect()).into_any_element();
        let names: Vec<_> = map.machines.iter().map(map_words::machine_name).collect();
        let card = kit::card(
            "open-cluster",
            words::open_cluster(&full, &names),
            Some(self.open(Route::Nodes)),
            vec![inside],
        );
        kit::wide_section("machines", words::MACHINES, card, cx)
    }
}

/// `live` in whatever state it is, with `shown` for what it read.
fn state_of<T: Send + 'static>(
    id: &'static str,
    live: &Entity<Live<T>>,
    shown: impl FnOnce(&T) -> AnyElement,
    cx: &App,
) -> AnyElement {
    let reload = live.clone();
    kit::live(
        id,
        live.read(cx).state(),
        kit::LiveText {
            loading: words::LOADING,
            empty: Vec::new(),
        },
        move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
        shown,
        cx,
    )
    .into_any_element()
}

/// One machine in small: its drawing, its name and how it is.
fn machine(machine: &Machine, cx: &App) -> impl IntoElement {
    let says = map_words::condition(machine.condition).unwrap_or_else(|| map_words::HEALTHY.into());
    let id = ElementId::Name(format!("machine-{}", machine.id).into());
    let description = kit::Description::machine(
        machine.name.clone(),
        String::new(),
        (machine.condition.tone(), says),
    );
    kit::machine::summary(
        id,
        machine.shape,
        description,
        machine.condition.is_gone(),
        cx,
    )
}

impl Render for HealthScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return signed_out(&self.session, cx);
        }
        self.work.update(cx, |live, cx| live.seen(cx));
        if let Some(machines) = &self.machines {
            machines.metrics.update(cx, |live, cx| live.seen(cx));
        }
        self.everything(window, cx)
    }
}
