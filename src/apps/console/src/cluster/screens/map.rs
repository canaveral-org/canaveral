//! The map of the cluster, at the top of the Nodes screen: a card for each
//! machine, and beside them the work that no machine has.

use crate::kit::{ButtonKind, ButtonState};
use std::{
    collections::HashMap,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use canaveral_sdk::types::{Id, Node, NodeMetrics, NodeUsage};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div,
};

use crate::{
    api::{self, Live},
    kit::{self, Icon, hue, machine_map, tile::tile},
    model::{
        errors::Wording,
        live::LiveState,
        look::Tone,
        map::{self, ClusterMap, Condition, Kind, Layout, Machine, Tile, Waiting, Work},
        route::Route,
        text::map as words,
    },
};

use super::Navigate;

/// The groups of what is on no machine.
const WAITING: &str = "waiting";
const ELSEWHERE: &str = "elsewhere";

/// Opens the dialog that adds a machine.
pub type Add = Rc<dyn Fn(&mut Window, &mut gpui_kit::App)>;

/// What is reserved on the machines in `of`.
struct Usage {
    of: Vec<Id>,
    live: Entity<Live<HashMap<Id, NodeUsage>>>,
    _observing: Subscription,
}

/// What can be pointed at to light up an app.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum At {
    /// A tile on the map, by its place.
    Tile(SharedString),
    /// The button of the app above the map.
    Legend,
    /// Its tile in the panel of the machine that is open.
    Panel,
}

/// Which app is lit up on every machine, while the others fade.
#[derive(Default)]
struct Light {
    /// Under the pointer, or under the keyboard on a button.
    pointed: Option<(At, Id)>,
    /// Kept by its button.
    kept: Option<Id>,
    /// The one before, which the change starts from.
    before: Option<Id>,
    /// How often it changed. Nothing moves before the first time.
    changes: usize,
}

impl Light {
    fn on(&self) -> Option<Id> {
        self.pointed.as_ref().map(|(_, app)| *app).or(self.kept)
    }

    fn change(&mut self, to: impl FnOnce(&mut Self)) -> bool {
        let before = self.on();
        to(self);
        let changed = self.on() != before;
        if changed {
            self.before = before;
            self.changes += 1;
        }
        changed
    }
}

/// How much of a tile is left while `lit` is lit up. What is wrong stays easy
/// to see.
fn strength(item: &Tile, lit: Option<Id>) -> f32 {
    match (lit, item.tone) {
        (Some(lit), Tone::Warning | Tone::Danger) if lit != item.app => 0.6,
        (Some(lit), _) if lit != item.app => 0.25,
        _ => 1.,
    }
}

/// Each of the `tiles` on a machine or in a group, with its place, which stays
/// the same while others come and go.
pub(super) fn placed<'a>(on: &str, tiles: Vec<&'a Tile>) -> Vec<(SharedString, &'a Tile)> {
    let place = |(index, item): (usize, &&'a Tile)| {
        // An app can have two volumes on one machine.
        let same = |other: &&&Tile| (other.app, other.kind) == (item.app, item.kind);
        let before = tiles[..index].iter().filter(same).count();
        let place = format!("tile-{on}-{}-{:?}-{before}", item.app, item.kind);
        (place.into(), *item)
    };
    tiles.iter().enumerate().map(place).collect()
}

pub struct MapView {
    navigate: Navigate,
    add: Add,
    nodes: Entity<Live<Vec<Node>>>,
    usage: Option<Usage>,
    /// What the machines use now.
    metrics: Entity<Live<HashMap<Id, NodeMetrics>>>,
    work: Entity<Live<Work>>,
    /// The machine whose panel is open.
    pub(super) selected: Option<Id>,
    light: Light,
    /// Of the card of each machine that was drawn.
    cards: HashMap<Id, FocusHandle>,
    /// Of the card that adds a machine.
    add_focus: FocusHandle,
    /// The width that the map was drawn in last.
    width: Option<Pixels>,
    _observing: [Subscription; 3],
}

impl MapView {
    pub fn new(
        nodes: Entity<Live<Vec<Node>>>,
        navigate: Navigate,
        add: Add,
        cx: &mut Context<Self>,
    ) -> Self {
        let work = api::cluster_work(cx);
        let metrics = api::node_metrics(cx);
        let mut this = Self {
            _observing: [
                cx.observe(&nodes, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
                cx.observe(&work, |_, _, cx| cx.notify()),
                cx.observe(&metrics, |_, _, cx| cx.notify()),
            ],
            navigate,
            add,
            nodes,
            usage: None,
            metrics,
            work,
            selected: None,
            light: Light::default(),
            cards: HashMap::new(),
            add_focus: cx.focus_handle(),
            width: None,
        };
        this.follow(cx);
        this
    }

    /// Reads what is reserved on the machines there are, and starts anew only
    /// when one came or went.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(nodes) = self.nodes.read(cx).state().loaded() else {
            return;
        };
        let mut of: Vec<_> = nodes.iter().map(|node| node.id).collect();
        of.sort_unstable();
        if self.usage.as_ref().is_some_and(|usage| usage.of == of) {
            return;
        }
        let live = api::node_usages(of.clone(), cx);
        self.usage = Some(Usage {
            of,
            _observing: cx.observe(&live, |_, _, cx| cx.notify()),
            live,
        });
    }

    /// Lights up `app` while the pointer or the keyboard is on it.
    pub(super) fn point(&mut self, at: At, app: Id, on: bool, cx: &mut Context<Self>) {
        let this = Some((at, app));
        let changed = self.light.change(|light| {
            if on {
                light.pointed = this;
            } else if light.pointed == this {
                light.pointed = None;
            }
        });
        if changed {
            cx.notify();
        }
    }

    /// Nothing is under the pointer any more. What is gone does not say so
    /// itself, as when the panel or the whole screen makes room for another.
    pub(super) fn unpoint(&mut self, cx: &mut Context<Self>) {
        if self.light.change(|light| light.pointed = None) {
            cx.notify();
        }
    }

    /// Forgets an app that was lit up by something that is not drawn any more,
    /// because nothing would be left to stop it with.
    fn settle(&mut self, map: &ClusterMap, layout: Layout, cx: &Context<Self>) {
        let lit = self.light.on();
        let legend = |app| layout.dense && map.apps().iter().any(|tile| tile.app == app);
        let pointed = self.light.pointed.as_ref().is_none_or(|(at, app)| {
            let has = |on: &str, tiles: Vec<&Tile>| {
                let mut places = placed(on, tiles).into_iter();
                places.any(|(place, _)| *at == At::Tile(place))
            };
            match at {
                At::Legend => legend(*app),
                At::Panel => {
                    let mut open = map.machines.iter();
                    open.find(|machine| self.selected == Some(machine.id))
                        .is_some_and(|open| open.tiles.iter().any(|tile| tile.app == *app))
                }
                At::Tile(_) => {
                    let on_machine = map.machines.iter().any(|machine| {
                        let (shown, _) = map::shown(&machine.tiles, layout.dense, lit);
                        has(&machine.id.to_string(), shown)
                    });
                    let waiting = map.waiting.iter().map(|item| &item.tile);
                    on_machine
                        || has(WAITING, waiting.collect())
                        || has(ELSEWHERE, map.elsewhere.iter().collect())
                }
            }
        });
        // Until the work is read there is nothing to miss the app in.
        let known = self.work.read(cx).state().loaded().is_some();
        let kept = layout.dense && self.light.kept.is_none_or(|app| !known || legend(app));
        self.light.change(|light| {
            if !pointed {
                light.pointed = None;
            }
            if !kept {
                light.kept = None;
            }
        });
    }

    fn keep(&mut self, app: Id, cx: &mut Context<Self>) {
        self.light.change(|light| {
            // The pointer or the keyboard is still on the button.
            light.pointed = None;
            light.kept = (light.kept != Some(app)).then_some(app);
        });
        cx.notify();
    }

    /// `tile`, which draws `item` at the place `id`, faded while another app is
    /// lit up.
    fn lit(
        &self,
        id: SharedString,
        item: &Tile,
        tile: AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (at, app) = (At::Tile(id.clone()), item.app);
        let hover = cx.listener(move |this, over, _, cx| {
            this.point(at.clone(), app, *over, cx);
        });
        let from = strength(item, self.light.before);
        let to = strength(item, self.light.on());
        machine_map::fade_tile(id, tile, hover, from, to, self.light.changes, cx)
    }

    /// What the map knows of one machine.
    pub(super) fn machine(&self, id: Id, cx: &App) -> Option<Machine> {
        let machines = self.map(cx)?.machines;
        machines.into_iter().find(|machine| machine.id == id)
    }

    pub(super) fn card_focus(&self, id: Id) -> Option<FocusHandle> {
        self.cards.get(&id).cloned()
    }

    /// The map as it is known now, once the machines are.
    pub fn map(&self, cx: &gpui_kit::App) -> Option<ClusterMap> {
        let nodes = self.nodes.read(cx).state().loaded()?;
        let none = HashMap::new();
        let usage = self.usage.as_ref();
        let usage = usage.and_then(|usage| usage.live.read(cx).state().loaded());
        let unmeasured = HashMap::new();
        let metrics = self.metrics.read(cx).state().loaded();
        let metrics = metrics.unwrap_or(&unmeasured);
        let work = self.work.read(cx).state().loaded();
        let clock = SystemTime::now().duration_since(UNIX_EPOCH);
        let clock = clock.map_or(0, |time| time.as_secs());
        Some(map::map(
            nodes,
            usage.unwrap_or(&none),
            metrics,
            work,
            clock,
        ))
    }

    /// Draws nothing, and finds out how wide the map may be.
    fn measure(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        machine_map::width_probe(move |bounds, _, cx| {
            let width = bounds.size.width;
            // After this frame, which is already laid out.
            cx.defer(move |cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.width != Some(width) {
                        view.width = Some(width);
                        cx.notify();
                    }
                });
            });
        })
    }

    fn head(&self, map: &ClusterMap, width: f32, cx: &Context<Self>) -> impl IntoElement {
        let work = self.work.read(cx).state();
        let known = work.loaded().is_some_and(|work| work.hidden == 0);
        let (tone, summary) = words::summary(map, known);
        let hidden = work.loaded().and_then(|work| words::hidden(work.hidden));
        let lit = self.light.on().and_then(|app| map.spread(app));
        let lit = lit.map(|(tile, machines)| words::spread(tile, machines));
        machine_map::summary(tone, summary, hidden, lit, width, cx)
    }

    fn card(
        &mut self,
        machine: &Machine,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let navigate = self.navigate.clone();
        let route = Route::Node(machine.id);
        let selected = self.selected == Some(machine.id);
        let focus = self
            .cards
            .entry(machine.id)
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let id = ElementId::Name(format!("open-{}", machine.id).into());
        let name = words::machine_name(machine);
        let lit = self.light.on();
        let (shown, count) = map::shown(&machine.tiles, layout.dense, lit);
        let behind = !layout.dense && map::hides(&machine.tiles, &shown, lit);
        let more = (count > 0).then(|| (words::more(count), behind));
        let tiles = placed(&machine.id.to_string(), shown)
            .into_iter()
            .map(|(place, item)| {
                let tile = if layout.dense {
                    machine_map::compact_tile(item, cx)
                } else {
                    tile_of(item, cx)
                };
                self.lit(place, item, tile, cx)
            })
            .collect();
        let surface = machine_map::machine_card_surface(machine, layout, selected, tiles, more, cx);
        kit::pressable(id, name, surface, move |_, window, cx| {
            navigate(route, window, cx);
        })
        .expanded(selected)
        .focus(focus)
    }

    /// Which colour is which app, where the cards have no room for names.
    fn legend(&self, map: &ClusterMap, cx: &Context<Self>) -> AnyElement {
        let items = map.apps().into_iter().map(|item| {
            let app = item.app;
            let kept = self.light.kept == Some(app);
            let surface = machine_map::legend_button_surface(item, kept, cx);
            let (keep, point) = (cx.weak_entity(), cx.weak_entity());
            let button = kit::pressable(
                ElementId::Name(format!("light-{app}").into()),
                words::light(item, kept),
                surface,
                move |_, _, cx| {
                    let _ = keep.update(cx, |this, cx| this.keep(app, cx));
                },
            )
            .on_point(move |on, _, cx| {
                let _ = point.update(cx, |this, cx| this.point(At::Legend, app, on, cx));
            });
            // Of the app too, so that its button keeps focus as others come and go.
            div()
                .id(ElementId::Name(format!("app-{app}").into()))
                .role(Role::ListItem)
                .child(button)
                .into_any_element()
        });
        machine_map::legend(items).into_any_element()
    }

    fn waiting(&self, waiting: &[Waiting], cx: &Context<Self>) -> impl IntoElement {
        let tiles = waiting.iter().map(|item| &item.tile).collect();
        let places = placed(WAITING, tiles);
        let rows = waiting
            .iter()
            .zip(places)
            .enumerate()
            .map(|(index, (item, (place, tile)))| {
                machine_map::waiting_row(
                    index,
                    words::waiting_name(item),
                    self.lit(place, tile, tile_of(tile, cx), cx),
                    words::reason(&item.reason),
                    cx,
                )
                .into_any_element()
            });
        machine_map::aside(WAITING, words::WAITING, None, rows, cx)
    }

    fn elsewhere(&self, tiles: &[Tile], cx: &Context<Self>) -> impl IntoElement {
        let tiles = placed(ELSEWHERE, tiles.iter().collect());
        let tiles = tiles.into_iter().enumerate().map(|(index, (place, item))| {
            div()
                .id(index)
                .role(Role::ListItem)
                .aria_label(words::tile_name(item))
                .child(self.lit(place, item, tile_of(item, cx), cx))
                .into_any_element()
        });
        machine_map::aside(
            ELSEWHERE,
            words::ELSEWHERE,
            Some(words::ELSEWHERE_WHY),
            tiles,
            cx,
        )
    }

    /// What could not be read, below the map.
    fn notes(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let usage = self.usage.as_ref().map(|usage| &usage.live);
        let usage = usage.and_then(|live| match live.read(cx).state() {
            LiveState::Failed(why) => {
                Some(failed("retry-usage", words::USAGE_FAILED, why, live, cx))
            }
            _ => None,
        });
        let work = match self.work.read(cx).state() {
            LiveState::Loading => Some(
                machine_map::note("map-note", words::WORK_LOADING.into(), cx).into_any_element(),
            ),
            LiveState::Failed(why) => Some(failed(
                "retry-work",
                words::WORK_FAILED,
                why,
                &self.work,
                cx,
            )),
            _ => None,
        };
        let metrics = match self.metrics.read(cx).state() {
            LiveState::Failed(why) => {
                let (what, live) = (words::METRICS_FAILED, &self.metrics);
                Some(failed("retry-metrics", what, why, live, cx))
            }
            _ => None,
        };
        let before = self.work.read(cx).catching_up()
            || self.metrics.read(cx).catching_up()
            || (self.usage.as_ref()).is_some_and(|usage| usage.live.read(cx).catching_up());
        let before = before.then(|| {
            machine_map::note("map-before", words::CATCHING_UP.into(), cx).into_any_element()
        });
        (before.into_iter().chain(usage).chain(metrics).chain(work)).collect()
    }
}

/// Whether there is a number to fill a ring with.
pub(super) fn measured(machine: &Machine) -> bool {
    machine.processor.used.is_some() || machine.memory.used.is_some()
}

/// The tile of what runs somewhere, as the map and the panel draw it.
pub(super) fn tile_of(item: &Tile, cx: &App) -> AnyElement {
    let glyph = match item.kind {
        Kind::App => None,
        Kind::Vm => Some(Icon::Cpu),
        Kind::Volume => Some(Icon::HardDrive),
    };
    let color = hue::hue(item.colour, cx);
    tile(words::tile(item), color, glyph, item.copies, item.tone, cx).into_any_element()
}

/// That something could not be read, why, and the button `retry`.
pub(super) fn failed<T: Send + 'static>(
    retry: &'static str,
    what: &str,
    why: &Wording,
    live: &Entity<Live<T>>,
    cx: &App,
) -> AnyElement {
    let live = live.clone();
    let text = format!("{what} {} {}", why.what, why.then);
    kit::column(retry, kit::Gap::Small)
        .child(kit::announcement((retry, 1_usize), text.clone()))
        .child(machine_map::note((retry, 0_usize), text, cx))
        .child(kit::button_of(
            retry,
            crate::model::text::TRY_AGAIN,
            ButtonKind::Usual,
            ButtonState::Ready,
            move |_, _, cx| live.update(cx, |live, cx| live.try_again(cx)),
        ))
        .into_any_element()
}

impl MapView {
    /// Says that what the map knows is on screen now. Two of its reads take
    /// many requests, so they rest while another screen is open.
    pub(super) fn seen(&mut self, cx: &mut Context<Self>) {
        self.metrics.update(cx, |live, cx| live.seen(cx));
        self.work.update(cx, |live, cx| live.seen(cx));
        if let Some(usage) = &self.usage {
            usage.live.update(cx, |live, cx| live.seen(cx));
        }
    }
}

impl Render for MapView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.seen(cx);
        let measure = self.measure(cx);
        let Some(map) = self.map(cx) else {
            let nodes = self.nodes.clone();
            return kit::column("unread-map", kit::Gap::None)
                .relative()
                .child(measure)
                .child(kit::live(
                    "nodes-data",
                    self.nodes.read(cx).state(),
                    kit::LiveText {
                        loading: words::LOADING,
                        empty: vec![words::EMPTY.into()],
                    },
                    move |_, _, cx| nodes.update(cx, |live, cx| live.try_again(cx)),
                    |_| div().into_any_element(),
                    cx,
                ))
                .into_any_element();
        };
        let on_none = !map.waiting.is_empty() || !map.elsewhere.is_empty();
        let width = machine_map::available_space(self.width, window, cx);
        let layout = map::layout(width, map.machines.len(), on_none);
        self.settle(&map, layout, cx);
        let removed = |machine: &&Machine| machine.condition == Condition::Removed;
        let (gone, there): (Vec<_>, Vec<_>) = map.machines.iter().partition(removed);
        let cards: Vec<_> = there
            .iter()
            .map(|machine| self.card(machine, layout, cx).into_any_element())
            .collect();
        let removed: Vec<_> = gone
            .iter()
            .map(|machine| self.card(machine, layout, cx).into_any_element())
            .collect();
        // In the order of the cards below.
        let focus = |machine: &&Machine| self.card_focus(machine.id);
        let handles = there.iter().filter_map(focus);
        let handles = handles.chain([self.add_focus.clone()]);
        let handles = handles.chain(gone.iter().filter_map(focus)).collect();
        let add = self.add.clone();
        let add = machine_map::add_machine(
            layout,
            self.add_focus.clone(),
            move |_, window, cx| {
                add(window, cx);
            },
            cx,
        )
        .into_any_element();
        let cards = cards.into_iter().chain([add]).chain(removed);
        let waiting =
            (!map.waiting.is_empty()).then(|| self.waiting(&map.waiting, cx).into_any_element());
        let elsewhere = (!map.elsewhere.is_empty())
            .then(|| self.elsewhere(&map.elsewhere, cx).into_any_element());
        kit::column("cluster-map", kit::Gap::Group)
            .relative()
            .child(measure)
            .child(self.head(&map, width, cx))
            .children(layout.dense.then(|| self.legend(&map, cx)))
            .child(machine_map::grid(
                layout, handles, cards, waiting, elsewhere,
            ))
            .children(self.notes(cx))
            .into_any_element()
    }
}
