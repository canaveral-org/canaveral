//! The map grid, machine cards and the work beside them.

use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, ClickEvent, Div, ElementId, FocusHandle,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    canvas, div, ease_in_out, prelude::FluentBuilder as _, transparent_black,
};

use crate::model::{
    look::Tone,
    map::{BESIDE, GAP, Gauge, Layout, Machine, Share, Tile},
    text::map as words,
};

use super::{Gap, colors, gauge::gauge, hue, mark::mark, measure, points, system};

const FADE: Duration = Duration::from_millis(140);

pub(crate) fn width_probe(
    report: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(report, |_, (), _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(measure::ORIGIN)
}

pub(crate) fn available_space(measured: Option<Pixels>, window: &Window, cx: &App) -> f32 {
    let width =
        measured.unwrap_or_else(|| window.viewport_size().width - measure::MAP_FALLBACK_INSET);
    super::in_points(width, cx)
}

pub(crate) fn fade_tile(
    id: SharedString,
    tile: AnyElement,
    on_hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
    from: f32,
    to: f32,
    changes: usize,
    cx: &App,
) -> AnyElement {
    let tile = div()
        .id(ElementId::Name(id.clone()))
        .test_support()
        .max_w_full()
        .on_hover(on_hover)
        .child(tile);
    let (from, to) = (system::faded(from, cx), system::faded(to, cx));
    if changes == 0 || from == to || cx.reduce_motion() {
        return tile.opacity(to).into_any_element();
    }
    let id = ElementId::NamedInteger(id, changes as u64);
    let animation = Animation::new(FADE).with_easing(ease_in_out);
    tile.with_animation(id, animation, move |tile, progress| {
        tile.opacity(from + (to - from) * progress)
    })
    .into_any_element()
}

pub(crate) fn summary(
    tone: Tone,
    summary: String,
    hidden: Option<String>,
    lit: Option<[String; 2]>,
    width: f32,
    cx: &App,
) -> impl IntoElement {
    let say_lit = lit.as_ref().map(|lit| lit.join(" "));
    let spoken = say_lit.clone().unwrap_or_else(|| words::RINGS.into());
    let [name, place] = lit.unwrap_or_else(|| [String::new(), words::RINGS.into()]);
    let key = div()
        .w(points(width.min(measure::MAP_KEY_WIDTH)))
        .flex()
        .items_center()
        .h(measure::LG)
        .gap(measure::XS)
        .when(
            width >= measure::MAP_SUMMARY_MIN + measure::MAP_SUMMARY_GAP + measure::MAP_KEY_WIDTH,
            |key| key.justify_end(),
        )
        .text_size(measure::DETAIL)
        .text_color(colors(cx).quiet)
        .when(!name.is_empty(), |key| {
            key.child(div().min_w_0().truncate().child(name))
        })
        .child(div().min_w_0().truncate().child(place));
    super::line("map-heading", Gap::Group)
        .gap_y(measure::XS)
        .child(
            div()
                .id("cluster-summary")
                .role(Role::Status)
                .aria_label(summary.clone())
                .flex_1()
                .flex_basis(points(width.min(measure::MAP_SUMMARY_MIN)))
                .min_w_0()
                .child(
                    super::line("map-status", Gap::Small)
                        .flex_nowrap()
                        .items_start()
                        .text_size(measure::BODY)
                        .child(super::look::mark_beside_line(tone))
                        .child(div().flex_1().min_w_0().whitespace_normal().child(summary)),
                ),
        )
        .children(hidden.map(|words| note("map-hidden", words, cx)))
        .child(super::spoken("ring-key", spoken, key))
        .child(super::announcement("lit-app", say_lit.unwrap_or_default()))
}

pub(crate) fn machine_card_surface(
    machine: &Machine,
    layout: Layout,
    selected: bool,
    tiles: Vec<AnyElement>,
    more: Option<(String, bool)>,
    cx: &App,
) -> Div {
    let gone = machine.condition.is_gone();
    let surface = if gone {
        super::card::outline(cx)
    } else {
        super::card::surface(cx)
    };
    let colors = colors(cx);
    let edge = colors.strong;
    let dense = layout.dense;
    let measured = machine.processor.used.is_some() || machine.memory.used.is_some();
    let has_applications = !machine.only_control || !machine.tiles.is_empty();
    surface
        .w(points(layout.card))
        .when(selected, |card| card.border_color(colors.ink))
        .hover(move |card| card.border_color(edge))
        .flex()
        .flex_col()
        .p(if dense {
            measure::SM
        } else {
            measure::CARD_PADDING
        })
        .gap(if dense { measure::SM } else { measure::MD })
        .child(machine_title(machine, dense, cx))
        .when(dense || !machine.only_control || measured, |card| {
            card.child(uses(machine, dense, measured, cx))
        })
        .when(!dense, |card| {
            card.children(
                machine
                    .unmeasured
                    .as_ref()
                    .filter(|_| !gone)
                    .map(|why| super::quiet(words::unmeasured(why), cx)),
            )
            .when(machine.only_control, |card| {
                card.child(super::quiet(words::no_apps(machine), cx))
            })
        })
        .when(dense || has_applications, |card| {
            card.child(machine_work(machine, tiles, more, dense, cx))
        })
        .when(
            !dense && !machine.takes_apps && !machine.only_control && !gone,
            |card| card.child(super::quiet(words::NO_ROOM_SET, cx)),
        )
}

fn machine_title(machine: &Machine, dense: bool, cx: &App) -> impl IntoElement {
    let colors = colors(cx);
    let tone = machine.condition.tone();
    let lamp = if tone == Tone::Idle {
        colors.strong
    } else {
        super::mark::color(tone, cx)
    };
    let detail = words::condition(machine.condition).unwrap_or_else(|| {
        if machine.only_control || (dense && machine.control) {
            words::CONTROL.into()
        } else {
            words::about(machine)
        }
    });
    let gone = machine.condition.is_gone();
    let width = if dense {
        measure::MAP_DENSE_DRAWING
    } else {
        measure::MACHINE_DRAWING
    };
    let detail_ink = match tone {
        Tone::Warning | Tone::Danger => super::mark::color(tone, cx),
        _ => colors.quiet,
    };
    div()
        .flex()
        .items_center()
        .gap(if dense { measure::SM } else { measure::MD })
        .child(
            div()
                .flex_none()
                .when(gone, |icon| icon.opacity(system::faded(0.5, cx)))
                .child(super::machine::machine(machine.shape, width, lamp)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(measure::BODY)
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(gone, |title| title.text_color(colors.quiet))
                        .child(machine.name.clone()),
                )
                .child(
                    div()
                        .when(dense, |detail| detail.truncate())
                        .text_size(measure::DETAIL)
                        .text_color(detail_ink)
                        .child(words::unbroken(&detail)),
                ),
        )
        .child(
            div()
                .flex_none()
                .self_start()
                .pt(measure::XS)
                .child(mark(tone, measure::STATUS_MARK)),
        )
}

fn uses(machine: &Machine, dense: bool, measured: bool, cx: &App) -> impl IntoElement {
    let gone = machine.condition.is_gone();
    let rings = div()
        .flex()
        .gap(measure::MD)
        .when(gone, |row| row.opacity(system::faded(0.65, cx)));
    if dense && machine.only_control && !measured {
        return rings.child(
            div()
                .h(measure::MAP_DENSE_GAUGE)
                .child(super::quiet(words::NO_APPS, cx)),
        );
    }
    rings
        .child(usage_ring(
            words::PROCESSOR,
            machine.processor,
            hue::processor(cx),
            dense,
            cx,
        ))
        .child(usage_ring(
            words::MEMORY,
            machine.memory,
            hue::memory(cx),
            dense,
            cx,
        ))
        .when(
            !dense && (machine.disk.is_some() || !machine.only_control),
            |row| {
                let colors = colors(cx);
                let summary = machine
                    .disk
                    .map_or_else(|| words::NOT_REPORTED.into(), words::disk);
                row.child(
                    super::column("machine-disk", Gap::Small)
                        .justify_end()
                        .flex_1()
                        .child(super::quiet(summary, cx))
                        .children(machine.disk.map(|share| {
                            super::meter::meter(Some(share.fraction()), colors.strong, cx)
                        }))
                        .child(super::quiet(words::DISK, cx)),
                )
            },
        )
}

fn usage_ring(
    name: &'static str,
    of: Gauge,
    color: Hsla,
    dense: bool,
    cx: &App,
) -> impl IntoElement {
    let (size, label) = if dense {
        let percentage = of
            .used
            .map_or_else(|| "–".into(), |share| format!("{}%", share.percent()));
        (measure::MAP_DENSE_GAUGE_POINTS, percentage)
    } else {
        (measure::MACHINE_DRAWING, name.into())
    };
    div()
        .flex()
        .items_center()
        .gap(measure::XS)
        .when(!dense, |ring| ring.flex_col())
        .child(gauge(
            name,
            of.used.map(Share::fraction),
            of.reserved.map(Share::fraction),
            size,
            color,
        ))
        .child(super::quiet(label, cx))
}

fn machine_work(
    machine: &Machine,
    tiles: Vec<AnyElement>,
    more: Option<(String, bool)>,
    dense: bool,
    cx: &App,
) -> Div {
    let colors = colors(cx);
    div()
        .flex()
        .items_center()
        .gap(measure::XS)
        .when(dense, |tiles| tiles.min_h(measure::MD))
        .when(!dense, |tiles| tiles.flex_wrap().min_h(measure::XL))
        .when(machine.condition.is_gone(), |tiles| {
            tiles.opacity(system::faded(0.75, cx))
        })
        .children(tiles)
        .children(more.map(|(words, lights_up)| {
            div()
                .text_size(measure::DETAIL)
                .text_color(if lights_up { colors.ink } else { colors.quiet })
                .child(words)
        }))
        .when(!dense && machine.empty, |tiles| {
            tiles.child(super::quiet(words::NOTHING_HERE, cx))
        })
}

pub(crate) fn compact_tile(item: &Tile, cx: &App) -> AnyElement {
    super::tile::square(hue::hue(item.colour, cx), item.tone).into_any_element()
}

pub(crate) fn add_machine(
    layout: Layout,
    focus: FocusHandle,
    add: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let colors = colors(cx);
    let height = if layout.dense {
        measure::OUTLINE_HEIGHT
    } else {
        measure::MAP_ADD_HEIGHT
    };
    let surface = super::card::outline(cx)
        .w(points(layout.card))
        .min_h(height)
        .flex()
        .items_center()
        .justify_center()
        .text_size(measure::BODY)
        .text_color(colors.quiet)
        .hover(move |tile| tile.text_color(colors.ink).border_color(colors.strong))
        .child(format!("+ {}", words::ADD));
    super::pressable("add-machine", words::ADD, surface, add).focus(focus)
}

pub(crate) fn legend(items: impl IntoIterator<Item = AnyElement>) -> impl IntoElement {
    super::line("apps", Gap::None)
        .role(Role::List)
        .aria_label(words::APPS)
        .ml(-(measure::DENSE_INSET + measure::EDGE_INSET))
        .gap(measure::XXS)
        .children(items)
}

pub(crate) fn legend_button_surface(item: &Tile, kept: bool, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap(measure::DENSE_INSET)
        .px(measure::DENSE_INSET)
        .py(measure::XXS)
        .rounded(measure::CONTROL_CORNER)
        .border_1()
        .border_color(if kept {
            colors(cx).strong
        } else {
            transparent_black()
        })
        .text_size(measure::DETAIL)
        .child(super::tile::square(hue::hue(item.colour, cx), Tone::Active))
        .child(words::tile(item))
}

pub(crate) fn waiting_row(
    id: usize,
    label: String,
    tile: AnyElement,
    reason: String,
    cx: &App,
) -> impl IntoElement {
    super::column(id, Gap::Small)
        .role(Role::ListItem)
        .aria_label(label)
        .items_start()
        .child(tile)
        .child(super::quiet(reason, cx))
}

pub(crate) fn aside(
    id: &'static str,
    name: &'static str,
    note: Option<&'static str>,
    tiles: impl IntoIterator<Item = AnyElement>,
    cx: &App,
) -> gpui_kit::Stateful<Div> {
    super::card::outline(cx)
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .p(measure::CARD_PADDING)
        .flex()
        .flex_col()
        .gap(measure::MD)
        .child(super::card_title(name))
        .children(note.map(|text| super::quiet(text, cx)))
        .child(if note.is_some() {
            super::line("aside-items", Gap::Small)
                .children(tiles)
                .into_any_element()
        } else {
            super::column("aside-items", Gap::Related)
                .children(tiles)
                .into_any_element()
        })
}

pub(crate) fn note(id: impl Into<ElementId>, text: String, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .child(super::quiet(text, cx))
}

pub(crate) fn grid(
    layout: Layout,
    handles: Vec<FocusHandle>,
    cards: impl IntoIterator<Item = AnyElement>,
    waiting: Option<AnyElement>,
    elsewhere: Option<AnyElement>,
) -> impl IntoElement {
    let machines = super::line("nodes", Gap::None)
        .role(Role::List)
        .aria_label(words::MAP)
        .on_key_down(super::between_cards(handles, layout.columns))
        .flex_1()
        .items_stretch()
        .gap(points(GAP))
        .children(cards);
    let body = div().flex().gap(points(GAP * 2.));
    if layout.beside {
        let aside = super::column("map-aside", Gap::None)
            .gap(points(GAP))
            .w(points(BESIDE))
            .flex_none()
            .children(waiting)
            .children(elsewhere);
        body.child(machines).child(aside)
    } else {
        // Waiting work is visible before a long list of machines.
        body.flex_col()
            .children(waiting)
            .child(machines)
            .children(elsewhere)
    }
}
