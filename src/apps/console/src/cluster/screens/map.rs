//! The map of the cluster, at the top of the Nodes screen: a card for each
//! machine, and beside them the work that no machine has.

use crate::kit::{ButtonKind, ButtonState};
use std::{
    collections::HashMap,
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use canaveral_sdk::types::{Id, Node, NodeMetrics, NodeUsage};
use gpui_kit::{
    canvas, div, ease_in_out, prelude::FluentBuilder as _, px, transparent_black, Animation,
    AnimationExt as _, AnyElement, App, Context, ElementId, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
};

use crate::{
    api::{self, Live},
    kit::{
        self,
        card::{outline, surface},
        gauge::gauge,
        hue,
        machine::machine,
        mark::mark,
        meter::meter,
        tile::{square, tile},
        Icon,
    },
    model::{
        errors::Wording,
        live::LiveState,
        look::Tone,
        map::{
            self, ClusterMap, Condition, Kind, Layout, Machine, Tile, Waiting, Work, BESIDE, GAP,
        },
        route::Route,
        text::map as words,
    },
};

use super::Navigate;

/// The least width of the line that sums up the map, and the width of the key
/// after it.
const LEAST: f32 = 280.;
const KEY: f32 = 210.;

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
        let tile = div()
            .id(ElementId::Name(id.clone()))
            .test_support()
            .max_w_full()
            .on_hover(cx.listener(move |this, over, _, cx| {
                this.point(at.clone(), app, *over, cx);
            }))
            .child(tile);
        let from = kit::system::faded(strength(item, self.light.before), cx);
        let to = kit::system::faded(strength(item, self.light.on()), cx);
        if self.light.changes == 0 || from == to || cx.reduce_motion() {
            return tile.opacity(to).into_any_element();
        }
        let id = ElementId::NamedInteger(id, self.light.changes as u64);
        let change = Animation::new(Duration::from_millis(140)).with_easing(ease_in_out);
        tile.with_animation(id, change, move |tile, done| {
            tile.opacity(from + (to - from) * done)
        })
        .into_any_element()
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
        canvas(
            move |bounds, _, cx| {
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
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(0.))
    }

    fn head(&self, map: &ClusterMap, width: f32, cx: &Context<Self>) -> impl IntoElement {
        let work = self.work.read(cx).state();
        let known = work.loaded().is_some_and(|work| work.hidden == 0);
        let (tone, text) = words::summary(map, known);
        let hidden = work.loaded().and_then(|work| words::hidden(work.hidden));
        // An app that is lit up says where it is, in the place of the key.
        let lit = self.light.on().and_then(|app| map.spread(app));
        let lit = lit.map(|(tile, machines)| words::spread(tile, machines));
        let said = lit.as_ref().map(|lit| SharedString::from(lit.join(" ")));
        let key = said.clone().unwrap_or_else(|| words::RINGS.into());
        // A long name gives way to where the app is.
        let [name, place] = lit.unwrap_or_else(|| [String::new(), words::RINGS.into()]);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_4()
            .gap_y_1()
            .child(
                div()
                    .id("cluster-summary")
                    .role(Role::Status)
                    .aria_label(SharedString::from(text.clone()))
                    .flex_1()
                    // Beside an open panel there may be less than that.
                    .min_w(kit::points(width.min(LEAST)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(mark(tone, 9.))
                    .child(div().min_w_0().text_sm().child(text)),
            )
            .children(hidden.map(|text| note("map-hidden", text, cx)))
            .child(
                // As wide for each text, so that the map does not move away
                // from the pointer when an app is lit up.
                div()
                    .w(kit::points(width.min(KEY)))
                    .flex()
                    .gap_1()
                    .when(width >= LEAST + 16. + KEY, |this| this.justify_end())
                    .text_size(kit::points(12.))
                    .text_color(kit::colors(cx).quiet)
                    .id("ring-key")
                    .role(Role::Label)
                    .aria_label(key)
                    .map(|this| match name.is_empty() {
                        true => this.child(div().min_w_0().truncate().child(place)),
                        false => this
                            .child(div().min_w_0().truncate().child(name))
                            .child(div().flex_none().child(place)),
                    }),
            )
            // Only the app is read out, and not the key each time it is back.
            .child(kit::announcement("lit-app", said.unwrap_or_default()))
    }

    fn card(
        &mut self,
        machine: &Machine,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let gone = machine.condition.is_gone();
        let navigate = self.navigate.clone();
        let route = Route::Node(machine.id);
        let selected = self.selected == Some(machine.id);
        let focus = self
            .cards
            .entry(machine.id)
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let surface = if gone { outline(cx) } else { surface(cx) };
        let id = ElementId::Name(format!("open-{}", machine.id).into());
        let name = words::machine_name(machine);
        let surface = surface
            .when(selected, |this| this.border_color(kit::colors(cx).ink))
            .w(kit::points(layout.card))
            .flex()
            .flex_col()
            .hover(|style| style.border_color(kit::colors(cx).strong))
            .map(|this| {
                if layout.dense {
                    this.p(kit::points(10.))
                        .gap(kit::points(9.))
                        .child(self.small(machine, cx))
                } else {
                    this.p(kit::points(16.))
                        .gap(kit::points(14.))
                        .child(self.roomy(machine, cx))
                }
            });
        kit::pressable(id, name, surface, move |_, window, cx| {
            navigate(route, window, cx);
        })
        .expanded(selected)
        .focus(focus)
    }

    /// The drawing, the name and how the machine is.
    fn title(&self, machine: &Machine, dense: bool, cx: &Context<Self>) -> impl IntoElement {
        let colors = kit::colors(cx);
        let tone = machine.condition.tone();
        let lamp = match tone {
            Tone::Idle => colors.strong,
            tone => kit::mark::color(tone, cx),
        };
        let gone = machine.condition.is_gone();
        let said = words::condition(machine.condition);
        let below = said.unwrap_or_else(|| {
            // The rest of what it is has its place below.
            if machine.only_control || (dense && machine.control) {
                words::CONTROL.into()
            } else {
                words::about(machine)
            }
        });
        let (drawing, name, small) = if dense {
            (34., 12., 10.5)
        } else {
            (54., 14., 12.)
        };
        div()
            .flex()
            .items_center()
            .gap(kit::points(if dense { 8. } else { 12. }))
            .child(
                div()
                    .flex_none()
                    .when(gone, |this| this.opacity(kit::system::faded(0.5, cx)))
                    .child(self::machine(machine.shape, drawing, lamp)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(kit::points(name))
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(gone, |this| this.text_color(colors.quiet))
                            .child(machine.name.clone()),
                    )
                    .child(
                        div()
                            .when(dense, |this| this.truncate())
                            .text_size(kit::points(small))
                            .text_color(match tone {
                                Tone::Warning | Tone::Danger => kit::mark::color(tone, cx),
                                _ => colors.quiet,
                            })
                            .child(words::unbroken(&below)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .self_start()
                    .pt(kit::points(4.))
                    .child(mark(tone, if dense { 7. } else { 9. })),
            )
    }

    fn roomy(&self, machine: &Machine, cx: &Context<Self>) -> AnyElement {
        let colors = kit::colors(cx);
        let gauge = |name, of: map::Gauge, color| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(kit::points(6.))
                .child(gauge(name, part(of.used), part(of.reserved), 54., color))
                .child(
                    div()
                        .text_size(kit::points(11.))
                        .text_color(colors.quiet)
                        .child(name),
                )
        };
        let disk = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .justify_end()
            .gap(kit::points(6.))
            .map(|this| match machine.disk {
                Some(share) => this
                    .child(
                        div()
                            .truncate()
                            .text_size(kit::points(12.))
                            .child(words::disk(share)),
                    )
                    .child(meter(Some(share.fraction()), colors.strong, cx)),
                None => this.child(
                    div()
                        .text_size(kit::points(12.))
                        .text_color(colors.quiet)
                        .child(words::NOT_REPORTED),
                ),
            })
            .child(
                div()
                    .text_size(kit::points(11.))
                    .text_color(colors.quiet)
                    .child(words::DISK),
            );
        let gone = machine.condition.is_gone();
        let gauges = div()
            .flex()
            .gap(kit::points(16.))
            .when(gone, |this| this.opacity(kit::system::faded(0.65, cx)))
            .child(gauge(
                words::PROCESSOR,
                machine.processor,
                hue::processor(cx),
            ))
            .child(gauge(words::MEMORY, machine.memory, hue::memory(cx)))
            .when(machine.disk.is_some() || !machine.only_control, |this| {
                this.child(disk)
            });
        div()
            .flex()
            .flex_col()
            .gap(kit::points(14.))
            .child(self.title(machine, false, cx))
            .when(!machine.only_control || measured(machine), |this| {
                this.child(gauges)
            })
            .children(machine.unmeasured.as_ref().filter(|_| !gone).map(|why| {
                div()
                    .text_size(kit::points(12.))
                    .text_color(colors.quiet)
                    .child(words::unmeasured(why))
            }))
            .when(machine.only_control, |this| {
                this.child(
                    div()
                        .text_size(kit::points(12.))
                        .text_color(kit::colors(cx).quiet)
                        .child(words::no_apps(machine)),
                )
            })
            .when(!machine.only_control || !machine.tiles.is_empty(), |this| {
                this.child(self.tiles(machine, cx))
            })
            .when(
                !machine.takes_apps && !machine.only_control && !gone,
                |this| {
                    this.child(
                        div()
                            .text_size(kit::points(12.))
                            .text_color(kit::colors(cx).quiet)
                            .child(words::NO_ROOM_SET),
                    )
                },
            )
            .into_any_element()
    }

    fn tiles(&self, machine: &Machine, cx: &Context<Self>) -> impl IntoElement {
        let tiles = &machine.tiles;
        let gone = machine.condition.is_gone();
        let quiet = kit::colors(cx).quiet;
        let lit = self.light.on();
        let (shown, more) = map::shown(tiles, false, lit);
        // The app that is lit up is behind the number.
        let behind = map::hides(tiles, &shown, lit);
        let ink = kit::colors(cx).ink;
        let on = machine.id.to_string();
        div()
            .flex()
            .flex_wrap()
            .gap(kit::points(6.))
            .min_h(kit::points(24.))
            .items_center()
            .when(gone, |this| this.opacity(kit::system::faded(0.75, cx)))
            .children(
                placed(&on, shown)
                    .into_iter()
                    .map(|(place, item)| self.lit(place, item, tile_of(item, cx), cx)),
            )
            .when(more > 0, |this| {
                this.child(
                    div()
                        .text_size(kit::points(11.))
                        .text_color(if behind { ink } else { quiet })
                        .child(words::more(more)),
                )
            })
            .when(machine.empty, |this| {
                this.child(
                    div()
                        .text_size(kit::points(12.))
                        .text_color(quiet)
                        .child(words::NOTHING_HERE),
                )
            })
    }

    /// A card among many: two small rings and a square for each thing.
    fn small(&self, machine: &Machine, cx: &Context<Self>) -> AnyElement {
        let colors = kit::colors(cx);
        let gone = machine.condition.is_gone();
        let gauge = |name, of: map::Gauge, color| {
            let text = of.used.map(|share| format!("{}%", share.percent()));
            let text = text.unwrap_or_else(|| "–".into());
            div()
                .flex()
                .items_center()
                .gap(kit::points(5.))
                .child(gauge(name, part(of.used), part(of.reserved), 18., color))
                .child(div().text_size(kit::points(11.)).child(text))
        };
        let tiles = &machine.tiles;
        let (shown, more) = map::shown(tiles, true, self.light.on());
        let on = machine.id.to_string();
        div()
            .flex()
            .flex_col()
            .gap(kit::points(9.))
            .child(self.title(machine, true, cx))
            .child(
                div()
                    .flex()
                    .gap(kit::points(14.))
                    .when(gone, |this| this.opacity(kit::system::faded(0.65, cx)))
                    .map(|this| {
                        if machine.only_control && !measured(machine) {
                            // As high as the rings of the others.
                            return this.child(
                                div()
                                    .h(kit::points(18.))
                                    .text_size(kit::points(11.))
                                    .text_color(colors.quiet)
                                    .child(words::NO_APPS),
                            );
                        }
                        this.child(gauge(
                            words::PROCESSOR,
                            machine.processor,
                            hue::processor(cx),
                        ))
                        .child(gauge(
                            words::MEMORY,
                            machine.memory,
                            hue::memory(cx),
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(kit::points(4.))
                    .h(kit::points(12.))
                    .when(gone, |this| this.opacity(kit::system::faded(0.75, cx)))
                    .children(placed(&on, shown).into_iter().map(|(place, item)| {
                        let square = square(hue::hue(item.colour, cx), item.tone);
                        self.lit(place, item, square.into_any_element(), cx)
                    }))
                    .when(more > 0, |this| {
                        this.child(
                            div()
                                .text_size(kit::points(10.))
                                .text_color(colors.quiet)
                                .child(words::more(more)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The place where the next machine goes.
    fn add_card(&self, layout: Layout, cx: &Context<Self>) -> impl IntoElement {
        let colors = kit::colors(cx);
        let add = self.add.clone();
        let surface = outline(cx)
            .w(kit::points(layout.card))
            .min_h(kit::points(if layout.dense { 88. } else { 120. }))
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .text_sm()
            .text_color(colors.quiet)
            .hover(|style| style.text_color(colors.ink).border_color(colors.strong))
            .child(format!("+ {}", words::ADD));
        kit::pressable("add-machine", words::ADD, surface, move |_, window, cx| {
            add(window, cx);
        })
        .focus(self.add_focus.clone())
    }

    /// Which colour is which app, where the cards have no room for names.
    fn legend(&self, map: &ClusterMap, cx: &Context<Self>) -> AnyElement {
        div()
            .id("apps")
            .role(Role::List)
            .aria_label(words::APPS)
            .flex()
            .flex_wrap()
            // The edge of each button, so that the first is where the cards are.
            .ml(px(-7.))
            .gap_x(kit::points(2.))
            .gap_y(kit::points(2.))
            .children(map.apps().into_iter().map(|item| {
                let name = words::tile(item);
                let app = item.app;
                let kept = self.light.kept == Some(app);
                let surface = div()
                    .flex()
                    .items_center()
                    .gap(kit::points(6.))
                    .px(kit::points(6.))
                    .py(kit::points(2.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if kept {
                        kit::colors(cx).strong
                    } else {
                        transparent_black()
                    })
                    .text_size(kit::points(12.))
                    .child(square(hue::hue(item.colour, cx), Tone::Active))
                    .child(name);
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
                // Of the app too, so that its button keeps the keyboard while
                // others come and go.
                div()
                    .id(ElementId::Name(format!("app-{app}").into()))
                    .role(Role::ListItem)
                    .child(button)
            }))
            .into_any_element()
    }

    fn waiting(&self, waiting: &[Waiting], cx: &Context<Self>) -> impl IntoElement {
        let quiet = kit::colors(cx).quiet;
        let tiles = waiting.iter().map(|item| &item.tile).collect();
        let places = placed(WAITING, tiles).into_iter();
        let rows = waiting.iter().zip(places).enumerate();
        let rows = rows.map(|(index, (item, (place, tile)))| {
            div()
                .id(index)
                .role(Role::ListItem)
                .aria_label(SharedString::from(words::waiting_name(item)))
                .flex()
                .flex_col()
                .items_start()
                .gap(kit::points(4.))
                .child(self.lit(place, tile, tile_of(tile, cx), cx))
                .child(
                    div()
                        .text_size(kit::points(12.))
                        .text_color(quiet)
                        .child(words::reason(&item.reason)),
                )
        });
        self.aside(WAITING, words::WAITING, cx)
            .child(div().flex().flex_col().gap(kit::points(12.)).children(rows))
    }

    fn elsewhere(&self, tiles: &[Tile], cx: &Context<Self>) -> impl IntoElement {
        let quiet = kit::colors(cx).quiet;
        let tiles = placed(ELSEWHERE, tiles.iter().collect());
        let tiles = tiles.into_iter().enumerate();
        let tiles = tiles.map(|(index, (place, item))| {
            div()
                .id(index)
                .role(Role::ListItem)
                .aria_label(SharedString::from(words::tile_name(item)))
                .max_w_full()
                .child(self.lit(place, item, tile_of(item, cx), cx))
        });
        self.aside(ELSEWHERE, words::ELSEWHERE, cx)
            .child(
                div()
                    .text_size(kit::points(12.))
                    .text_color(quiet)
                    .child(words::ELSEWHERE_WHY),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(kit::points(6.))
                    .children(tiles),
            )
    }

    /// A group of what is on no machine.
    fn aside(
        &self,
        id: &'static str,
        name: &'static str,
        cx: &Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        outline(cx)
            .id(id)
            .role(Role::List)
            .aria_label(name)
            .p(kit::points(14.))
            .flex()
            .flex_col()
            .gap(kit::points(12.))
            .child(
                div()
                    .text_size(kit::points(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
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
            LiveState::Loading => {
                Some(note("map-note", words::WORK_LOADING.into(), cx).into_any_element())
            }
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
        usage.into_iter().chain(metrics).chain(work).collect()
    }
}

fn part(share: Option<map::Share>) -> Option<f32> {
    share.map(map::Share::fraction)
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

fn note(id: impl Into<ElementId>, text: String, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(SharedString::from(text.clone()))
        .text_size(kit::points(12.))
        .text_color(kit::colors(cx).quiet)
        .child(text)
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
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(kit::announcement((retry, 1_usize), text.clone()))
        .child(note((retry, 0_usize), text, cx))
        .child(kit::button_of(
            retry,
            crate::model::text::TRY_AGAIN,
            ButtonKind::Usual,
            ButtonState::Ready,
            move |_, _, cx| live.update(cx, |live, cx| live.reload(cx)),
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
            return div()
                .relative()
                .child(measure)
                .child(kit::live(
                    "nodes-data",
                    self.nodes.read(cx).state(),
                    kit::LiveText {
                        loading: words::LOADING,
                        empty: vec![words::EMPTY.into()],
                    },
                    move |_, _, cx| nodes.update(cx, |live, cx| live.reload(cx)),
                    |_| div().into_any_element(),
                    cx,
                ))
                .into_any_element();
        };
        let on_none = !map.waiting.is_empty() || !map.elsewhere.is_empty();
        // Before the first frame the window is all there is to go by.
        let width = self
            .width
            .unwrap_or_else(|| window.viewport_size().width - px(260.));
        let width = kit::in_points(width, cx);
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
        let machines = div()
            .id("nodes")
            .role(Role::List)
            .aria_label(words::MAP)
            .on_key_down(kit::between_cards(handles, layout.columns))
            .flex_1()
            .min_w_0()
            .flex()
            .flex_wrap()
            .gap(kit::points(GAP))
            .children(cards)
            .child(self.add_card(layout, cx))
            .children(removed);
        let waiting = (!map.waiting.is_empty()).then(|| self.waiting(&map.waiting, cx));
        let elsewhere = (!map.elsewhere.is_empty()).then(|| self.elsewhere(&map.elsewhere, cx));
        let body = div().flex().gap(kit::points(GAP * 2.));
        let body = if layout.beside {
            let aside = div()
                .flex()
                .flex_col()
                .gap(kit::points(GAP))
                .w(kit::points(BESIDE))
                .flex_none();
            body.child(machines)
                .child(aside.children(waiting).children(elsewhere))
        } else {
            // Before the machines, which may be many.
            body.flex_col()
                .children(waiting)
                .child(machines)
                .children(elsewhere)
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .gap_4()
            .child(measure)
            .child(self.head(&map, width, cx))
            .when(layout.dense, |this| this.child(self.legend(&map, cx)))
            .child(body)
            .children(self.notes(cx))
            .into_any_element()
    }
}
