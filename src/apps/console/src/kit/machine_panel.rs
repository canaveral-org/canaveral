//! The use of a machine and its apps, drawn beside the cluster map.

use gpui_kit::{
    AnyElement, App, Div, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, Stateful, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _, transparent_black,
};

use crate::model::{
    fills::Takes,
    look::Tone,
    map::{Gauge, Machine, Share},
    text::map as words,
};

use super::{Gap, colors, measure, system};

pub(crate) fn condition(machine: &Machine, cx: &App) -> impl IntoElement {
    let tone = machine.condition.tone();
    let lamp = match tone {
        Tone::Idle => colors(cx).strong,
        tone => super::mark::color(tone, cx),
    };
    let state = words::condition(machine.condition).unwrap_or_else(|| words::HEALTHY.into());
    let about = words::about_below(machine);
    super::line("machine-state", Gap::Related)
        .role(Role::Group)
        .aria_label(format!("{state}. {about}"))
        .child(
            div()
                .flex_none()
                .when(machine.condition.is_gone(), |icon| {
                    icon.opacity(system::faded(0.5, cx))
                })
                .child(super::machine::machine(
                    machine.shape,
                    measure::MACHINE_PANEL_DRAWING,
                    lamp,
                )),
        )
        .child(
            super::column("machine-description", Gap::None)
                .child(super::status("machine-health", tone, state, cx).wraps())
                .child(super::quiet(words::unbroken(&about), cx)),
        )
}

pub(crate) fn gauges(machine: &Machine, charts: Option<AnyElement>, cx: &App) -> impl IntoElement {
    let of = |gauge: Gauge| Gauge {
        reserved: gauge.reserved.filter(|_| !machine.only_control),
        ..gauge
    };
    let (processor, memory) = (of(machine.processor), of(machine.memory));
    let ring = |id, name, of: Gauge, amounts: words::Amounts, color| {
        let whole = format!("{name}: {}", amounts.spoken);
        let label = format!("{}-{name}", machine.id);
        let ring = super::gauge::gauge(
            label,
            of.used.map(Share::fraction),
            of.reserved.map(Share::fraction),
            measure::MACHINE_PANEL_GAUGE,
            color,
        );
        super::line(id, Gap::Small)
            .role(Role::Group)
            .aria_label(whole)
            .flex_1()
            .child(ring)
            .child(
                super::column("machine-amounts", Gap::None)
                    .child(super::card_title(name))
                    .children(
                        amounts
                            .drawn
                            .iter()
                            .map(|line| super::quiet(words::unbroken(line), cx)),
                    ),
            )
    };
    super::column("machine-gauges", Gap::Related)
        .when(machine.condition.is_gone(), |gauges| {
            gauges.opacity(system::faded(0.65, cx))
        })
        .child(
            super::line("machine-rings", Gap::Related)
                .items_start()
                .child(ring(
                    "machine-processor",
                    words::PROCESSOR,
                    processor,
                    words::processor(processor),
                    super::hue::processor(cx),
                ))
                .child(ring(
                    "machine-memory",
                    words::MEMORY,
                    memory,
                    words::memory_part(memory),
                    super::hue::memory(cx),
                )),
        )
        .children(charts)
        .children(machine.disk.map(|share| disk(share, cx)))
}

fn disk(share: Share, cx: &App) -> impl IntoElement {
    let amount = words::disk(share);
    super::column("machine-disk", Gap::Small)
        .role(Role::Group)
        .aria_label(format!("{}: {amount}", words::DISK))
        .child(
            super::line("disk-amount", Gap::Related)
                .justify_between()
                .child(super::card_title(words::DISK))
                .child(super::quiet(amount, cx)),
        )
        .child(super::meter::meter(
            Some(share.fraction()),
            colors(cx).strong,
            cx,
        ))
}

pub(crate) fn chart_pair(
    left: Option<AnyElement>,
    right: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    super::column("machine-charts", Gap::Small)
        .child(
            div()
                .flex()
                .gap(measure::MD)
                .child(div().flex_1().min_w_0().children(left))
                .child(div().flex_1().min_w_0().children(right)),
        )
        .child(super::quiet(words::HOUR, cx))
}

pub(crate) fn tile_surface(tile: AnyElement, opens: bool, cx: &App) -> Div {
    let edge = colors(cx).strong;
    div()
        .max_w_full()
        .rounded(measure::CONTROL_CORNER)
        .border_1()
        .border_color(transparent_black())
        .when(opens, |tile| {
            tile.hover(move |style| style.border_color(edge))
        })
        .child(tile)
}

pub(crate) fn work_group(
    id: &'static str,
    name: &'static str,
    items: Vec<AnyElement>,
) -> Option<AnyElement> {
    (!items.is_empty()).then(|| {
        super::column(name, Gap::Small)
            .child(super::card_title(name))
            .child(
                super::line(id, Gap::Small)
                    .role(Role::List)
                    .aria_label(name)
                    .children(items),
            )
            .into_any_element()
    })
}

pub(crate) fn work_item(id: impl Into<ElementId>, name: String) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::ListItem)
        .aria_label(name)
        .max_w_full()
}

pub(crate) fn running_app(
    id: impl Into<ElementId>,
    name: String,
    tile: AnyElement,
    takes: &Takes,
    cx: &App,
) -> AnyElement {
    let bar = |of: Gauge, color: Hsla| {
        let bar = super::meter::gauge_bar(
            of.used.map(Share::fraction),
            of.reserved.map(Share::fraction),
            color,
            cx,
        );
        let number = of
            .used
            .map_or_else(|| "–".into(), |share| format!("{}%", share.percent()));
        div()
            .flex()
            .items_center()
            .w(measure::MACHINE_PANEL_BAR)
            .flex_none()
            .child(div().flex_1().child(bar))
            .child(
                div()
                    .w(measure::MACHINE_BAR_NUMBER)
                    .flex_none()
                    .text_right()
                    .child(super::quiet(number, cx)),
            )
    };
    work_item(id, name)
        .child(
            super::line("app-usage", Gap::Related)
                .child(div().flex_1().min_w_0().child(tile))
                .child(bar(takes.processor, super::hue::processor(cx)))
                .child(bar(takes.memory, super::hue::memory(cx))),
        )
        .into_any_element()
}

pub(crate) fn running_apps(
    gone: bool,
    rows: Vec<AnyElement>,
    rest: Option<AnyElement>,
    others: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let heading = |label| {
        div()
            .w(measure::MACHINE_PANEL_BAR)
            .flex_none()
            .child(super::quiet(label, cx))
    };
    super::column("runs-here", Gap::Small)
        .role(Role::List)
        .aria_label(words::RUNS_HERE)
        .when(gone, |rows| rows.opacity(system::faded(0.75, cx)))
        .when(!rows.is_empty(), |list| {
            list.child(
                super::line("app-usage-labels", Gap::Related)
                    .child(div().flex_1())
                    .child(heading(words::PROCESSOR))
                    .child(heading(words::MEMORY)),
            )
        })
        .children(rows)
        .children(rest)
        .when(!others.is_empty(), |list| {
            list.child(super::line("other-work", Gap::Small).children(others))
        })
}
