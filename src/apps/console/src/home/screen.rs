//! The first screen: how everything does, what needs a look, the machines and
//! the last projects. Each of them opens where the person can do something.

use std::{
    collections::HashMap,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use canaveral_sdk::types::{Id, Node, NodeMetrics};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, AppContext as _, Context, ElementId,
    Entity, FontWeight, IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window,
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
        map::{self, ClusterMap, Condition, Machine, Work},
        route::Route,
        text::map as map_words,
    },
    screens::{project_cards::ProjectCards, scope::ProjectChoice, signed_out, Navigate},
};

/// The most projects and things to look at that are here. The rest is one step
/// away.
const PROJECTS: usize = 3;
const CONCERNS: usize = 6;

/// What only an operator can read.
struct Machines {
    nodes: Entity<Live<Vec<Node>>>,
    metrics: Entity<Live<HashMap<Id, NodeMetrics>>>,
    _observing: [Subscription; 2],
}

pub struct HomeScreen {
    session: Entity<Session>,
    navigate: Navigate,
    work: Entity<Live<Work>>,
    machines: Option<Machines>,
    choice: Entity<ProjectChoice>,
    cards: Entity<ProjectCards>,
    _observing: [Subscription; 4],
}

impl HomeScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let work = api::all_work(cx);
        let choice = ProjectChoice::shared(cx);
        let cards = cx.new(|_| ProjectCards::new(navigate.clone()));
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, session, cx| {
                    // Someone else may see less.
                    if session.read(cx).state().me().is_none() {
                        this.cards.update(cx, |cards, _| cards.forget());
                    }
                    this.follow(cx);
                    cx.notify();
                }),
                cx.observe(&work, |_, _, cx| cx.notify()),
                cx.observe(&choice, |_, _, cx| cx.notify()),
                cx.observe(&cards, |_, _, cx| cx.notify()),
            ],
            session,
            navigate,
            work,
            machines: None,
            choice,
            cards,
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

    /// Stops reading what only this screen shows while another one does.
    pub fn rest(&self, cx: &mut App) {
        self.cards.update(cx, |cards, _| cards.rest());
    }

    fn map(&self, nodes: &[Node], work: &Work, cx: &App) -> ClusterMap {
        let unmeasured = HashMap::new();
        let machines = self.machines.as_ref();
        let metrics = machines.and_then(|it| it.metrics.read(cx).state().loaded());
        let clock = SystemTime::now().duration_since(UNIX_EPOCH);
        let clock = clock.map_or(0, |time| time.as_secs());
        let metrics = metrics.unwrap_or(&unmeasured);
        let mut map = map::map(nodes, &HashMap::new(), metrics, Some(work), clock);
        // The map keeps one that was removed. It is not part of how things are.
        let machines = &mut map.machines;
        machines.retain(|machine| machine.condition != Condition::Removed);
        map
    }

    fn open(&self, route: Route) -> kit::OnSelect {
        let navigate = self.navigate.clone();
        Rc::new(move |window, cx| navigate(route, window, cx))
    }

    /// How everything does, once all of it is read.
    fn everything(&self, cx: &Context<Self>) -> AnyElement {
        let machines = self.machines.as_ref();
        if let Some(nodes) = machines.map(|machines| &machines.nodes) {
            // Without them nobody can say that everything is healthy.
            if !matches!(nodes.read(cx).state(), LiveState::Loaded(_)) {
                return state_of("home-machines", nodes, |_| div().into_any_element(), cx);
            }
        }
        let nodes = machines.and_then(|it| it.nodes.read(cx).state().loaded());
        let nodes = nodes.map(Vec::as_slice).unwrap_or_default();
        state_of(
            "home-data",
            &self.work,
            |work| self.shown(&self.map(nodes, work, cx), work, cx),
            cx,
        )
    }

    fn shown(&self, map: &ClusterMap, work: &Work, cx: &App) -> AnyElement {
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
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::spoken("headline", said, headline))
            .when(!concerns.is_empty(), |this| {
                this.child(self.concerns(&concerns, cx))
            })
            .when(!map.machines.is_empty(), |this| {
                this.child(self.cluster(map, cx))
            })
            .into_any_element()
    }

    fn concerns(&self, concerns: &[Concern], cx: &App) -> impl IntoElement {
        let shown = concerns.iter().take(CONCERNS);
        let cards = shown.map(|concern| self.concern(concern, cx)).collect();
        let more = concerns.len().saturating_sub(CONCERNS);
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::cards("concerns", words::CONCERNS, cards))
            .when(more > 0, |this| {
                this.child(kit::card_text("more-concerns", words::more(more), cx))
            });
        kit::wide_section("needs-a-look", words::CONCERNS, content, cx)
    }

    fn concern(&self, concern: &Concern, cx: &App) -> AnyElement {
        let symbol = concern.kind.map_or(Symbol::Cluster, Symbol::Kind);
        let place = concern.place();
        let name = format!("{}, {place}, {}", concern.name, concern.what);
        let id = |part: &str| ElementId::Name(format!("{part}-{}", concern.id).into());
        let inside = vec![
            kit::card_head(symbol, concern.name.clone(), place, cx).into_any_element(),
            kit::status(id("what"), concern.tone, concern.what.clone(), cx)
                .wraps()
                .into_any_element(),
        ];
        kit::card(id("look-at"), name, Some(self.open(concern.opens)), inside).into_any_element()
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

    /// The last projects, each with a picture of what is in it.
    fn projects(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choice = self.choice.read(cx);
        let (organisation, projects) = (choice.organisation()?, choice.projects()?);
        let last = choice.chosen().map(|(_, project)| project);
        let content = match projects.read(cx).state() {
            LiveState::Loaded(projects) => {
                let ids = projects.iter().map(|project| project.id).collect();
                let ids = model::last_first(ids, last, PROJECTS);
                let shown: Vec<_> = ids
                    .iter()
                    .filter_map(|id| projects.iter().find(|project| project.id == *id))
                    .cloned()
                    .collect();
                let all = projects.len() > shown.len();
                self.cards
                    .update(cx, |cards, cx| cards.look_into(organisation, ids, cx));
                let read = self.cards.read(cx);
                let cards = shown.iter();
                let cards = cards.map(|project| read.card(organisation, project, true, cx));
                let unread = read.unread(shown.iter().map(|project| project.id));
                let open = self.open(Route::Projects);
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(kit::large_cards(
                        "last-projects",
                        words::PROJECTS,
                        cards.collect(),
                    ))
                    .children(unread)
                    .when(all, |this| {
                        this.child(kit::button(
                            "all-projects",
                            words::ALL_PROJECTS,
                            move |_, window, cx| open(window, cx),
                        ))
                    })
                    .into_any_element()
            }
            LiveState::Empty => kit::empty(
                "no-projects",
                Symbol::Projects,
                words::NO_PROJECTS,
                words::NO_PROJECTS_THEN,
                None,
                cx,
            )
            .into_any_element(),
            _ => state_of("home-projects", projects, |_| div().into_any_element(), cx),
        };
        Some(kit::wide_section("projects", words::PROJECTS, content, cx).into_any_element())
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

impl Render for HomeScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return signed_out(&self.session, cx);
        }
        self.work.update(cx, |live, cx| live.seen(cx));
        if let Some(machines) = &self.machines {
            machines.metrics.update(cx, |live, cx| live.seen(cx));
        }
        let projects = self.projects(cx);
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(self.everything(cx))
            .children(projects)
            .into_any_element()
    }
}
