//! Health and attention shared by Projects and the cluster summary.

use std::{
    collections::HashMap,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use canaveral_sdk::types::{Id, Node, NodeMetrics};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, Context, ElementId, Entity, FontWeight,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window,
};

use super::{
    model::{self, Concern},
    text as words,
};
use crate::{
    api::{self, live, Live, Session},
    kit::{self, hue, mark::mark, Symbol},
    model::{
        live::LiveState,
        look::Tone,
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
        if let Some(nodes) = machines.map(|machines| &machines.nodes) {
            // Without them nobody can say that everything is healthy.
            if !matches!(nodes.read(cx).state(), LiveState::Loaded(_)) {
                return state_of("home-machines", nodes, |_| div().into_any_element(), cx);
            }
        }
        let nodes = machines.and_then(|it| it.nodes.read(cx).state().loaded());
        let nodes = nodes.map(Vec::as_slice);
        let state = self.work.read(cx).state();
        if let Some(work) = state.loaded().cloned() {
            return self.shown(&self.map(nodes, &work, cx), &work, window, cx);
        }
        state_of("home-data", &self.work, |_| div().into_any_element(), cx)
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
        let amounts = model::amounts(map, work);
        let said = format!("{says}. {amounts}");
        let headline = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    // Capitals and digits are higher than the middle of the line.
                    .child(
                        div()
                            .flex_none()
                            .relative()
                            .top(px(2.))
                            .child(mark(tone, 14.)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_size(kit::points(24.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(says),
                    ),
            )
            .when(!amounts.is_empty(), |this| {
                this.child(kit::quiet(amounts, cx))
            });
        let headline = kit::spoken("headline", said, headline);
        match self.summary {
            Summary::Projects if concerns.is_empty() => {
                kit::disclosure("project-health", words::OVERVIEW, headline, window, cx)
                    .into_any_element()
            }
            Summary::Projects => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(headline)
                .child(self.concerns(&concerns, window, cx))
                .into_any_element(),
            Summary::Cluster => div()
                .flex()
                .flex_col()
                .gap_6()
                .child(headline)
                .when(!map.machines.is_empty(), |this| {
                    this.child(self.cluster(map, cx))
                })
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
            2,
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
        let rings = div()
            .flex()
            .flex_none()
            .gap_4()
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
        let rings = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .child(rings)
            .children(words::measured(&full).map(|words| kit::quiet(words, cx)));
        let machines = map.machines.iter();
        let machines = machines.map(|it| machine(it, cx).into_any_element());
        // Two beside each other at least, or they go below the rings.
        let machines = div()
            .flex_grow(1.)
            .flex_basis(kit::points(420.))
            .min_w_0()
            .child(kit::columns(machines.collect(), 188., 280.));
        let inside = div()
            .flex()
            .flex_wrap()
            .items_start()
            .gap_x_8()
            .gap_y_6()
            .child(rings)
            .child(machines)
            .into_any_element();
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
        move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
        shown,
        cx,
    )
    .into_any_element()
}

/// One machine in small: its drawing, its name and how it is.
fn machine(machine: &Machine, cx: &App) -> impl IntoElement {
    let colors = kit::colors(cx);
    let tone = machine.condition.tone();
    let lamp = match tone {
        Tone::Idle => colors.strong,
        tone => kit::mark::color(tone, cx),
    };
    let says = map_words::condition(machine.condition);
    let says = says.unwrap_or_else(|| map_words::HEALTHY.into());
    let id = ElementId::Name(format!("machine-{}", machine.id).into());
    div()
        .flex()
        .items_center()
        .gap_3()
        .w_full()
        // As high as a ring.
        .min_h(kit::points(54.))
        .child(
            div()
                .flex_none()
                .when(machine.condition.is_gone(), |this| {
                    this.opacity(kit::system::faded(0.5, cx))
                })
                .child(kit::machine::machine(machine.shape, 54., lamp)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(kit::card_title(machine.name.clone()))
                .child(kit::status(id, tone, says, cx)),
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
