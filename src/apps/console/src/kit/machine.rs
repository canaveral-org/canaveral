//! Small drawings of machines, so that one is known at a glance.

use super::measure;
use gpui_kit::{
    App, BorderStyle, Bounds, ElementId, Hsla, IntoElement, ParentElement as _, Pixels,
    Styled as _, Window, canvas, component::ActiveTheme as _, div, fill, point,
    prelude::FluentBuilder as _, px, quad, size,
};

use super::hue;
use crate::model::{look::Tone, map::Shape};

/// The size that the drawings are made in, in points.
const WIDTH: f32 = measure::MACHINE_DRAWING;
const HEIGHT: f32 = measure::MACHINE_DRAWING_HEIGHT;

pub fn summary(
    id: impl Into<ElementId>,
    shape: Shape,
    description: super::Description,
    away: bool,
    cx: &App,
) -> impl IntoElement {
    let lamp = match description.state.as_ref().map(|(tone, _)| *tone) {
        Some(tone) if tone != Tone::Idle => super::mark::color(tone, cx),
        _ => super::colors(cx).strong,
    };
    let state = description
        .state
        .map(|(tone, words)| super::status("state", tone, words, cx));
    super::line(id, super::Gap::Related)
        .child(
            div()
                .flex_none()
                .when(away, |icon| icon.opacity(super::system::faded(0.5, cx)))
                .child(machine(shape, WIDTH, lamp)),
        )
        .child(
            super::column("machine-words", super::Gap::None)
                .child(super::card_title(description.name))
                .children(state),
        )
}

pub fn rollup(rings: impl IntoElement, machines: Vec<gpui_kit::AnyElement>) -> impl IntoElement {
    super::line("machine-rollup", super::Gap::Sections)
        .items_start()
        .child(rings)
        .child(
            div()
                .flex_grow(1.)
                .flex_basis(measure::MACHINE_GRID)
                .min_w_0()
                .child(super::grid(
                    "machine-cards",
                    "Machines",
                    machines,
                    super::GridSize::Machines,
                )),
        )
}

/// A drawing of a machine, `width` points wide. Its lamp is lit in `lamp`.
pub fn machine(shape: Shape, width: f32, lamp: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let mut pen = Pen {
                bounds,
                scale: f32::from(bounds.size.width) / WIDTH,
                window,
            };
            let ink = Ink::new(cx, lamp);
            match shape {
                Shape::Board => board(&mut pen, &ink),
                Shape::SmallPc => small_pc(&mut pen, &ink),
                Shape::Server => server(&mut pen, &ink),
                Shape::Mac => mac(&mut pen, &ink),
                Shape::Plain => plain(&mut pen, &ink),
            }
        },
    )
    .flex_none()
    .w(super::points(width))
    .h(super::points(width / WIDTH * HEIGHT))
}

struct Ink {
    case: Hsla,
    edge: Hsla,
    detail: Hsla,
    dark: Hsla,
    board: Hsla,
    board_edge: Hsla,
    pins: Hsla,
    metal: Hsla,
    lamp: Hsla,
}

impl Ink {
    fn new(cx: &App, lamp: Hsla) -> Self {
        let theme = cx.theme();
        let green = hue::hue(1, cx);
        let line = |usual| super::system::contrast(cx).line(usual);
        Self {
            case: theme.foreground.opacity(measure::MACHINE_CASE),
            edge: theme.foreground.opacity(line(0.38)),
            detail: theme.foreground.opacity(measure::MACHINE_DETAIL),
            dark: if theme.is_dark() {
                theme.background
            } else {
                theme.foreground.opacity(measure::MACHINE_PORT)
            },
            board: green.opacity(measure::MACHINE_BOARD),
            board_edge: green.opacity(line(0.7)),
            pins: hue::hue(6, cx),
            metal: theme.foreground.opacity(measure::MACHINE_METAL),
            lamp,
        }
    }
}

struct Pen<'a> {
    bounds: Bounds<Pixels>,
    scale: f32,
    window: &'a mut Window,
}

impl Pen<'_> {
    fn area(&self, [x, y, width, height]: [f32; 4]) -> Bounds<Pixels> {
        let scale = self.scale;
        Bounds {
            origin: self.bounds.origin + point(px(x * scale), px(y * scale)),
            size: size(px(width * scale), px(height * scale)),
        }
    }

    fn fill(&mut self, area: [f32; 4], radius: f32, color: Hsla) {
        let bounds = self.area(area);
        let radius = px(radius * self.scale);
        self.window
            .paint_quad(fill(bounds, color).corner_radii(radius));
    }

    fn case(&mut self, area: [f32; 4], radius: f32, inside: Hsla, edge: Hsla) {
        let bounds = self.area(area);
        let radius = px(radius * self.scale);
        self.window.paint_quad(quad(
            bounds,
            radius,
            inside,
            measure::EDGE,
            edge,
            BorderStyle::Solid,
        ));
    }
}

fn board(pen: &mut Pen, ink: &Ink) {
    pen.case([1., 2., 52., 34.], 4., ink.board, ink.board_edge);
    for pin in 0..8 {
        pen.fill([7. + pin as f32 * 4., 5.5, 2., 2.], 1., ink.pins);
    }
    pen.fill([16., 13., 14., 14.], 2., ink.dark);
    pen.fill([42., 11., 9., 7.], 1., ink.metal);
    pen.fill([42., 21., 9., 7.], 1., ink.metal);
    pen.fill([7., 29.5, 3., 3.], 1.5, ink.lamp);
}

fn small_pc(pen: &mut Pen, ink: &Ink) {
    pen.case([1., 5., 52., 29.], 5., ink.case, ink.edge);
    for line in 0..3 {
        pen.fill([9., 12.5 + line as f32 * 6., 18., 1.5], 0.75, ink.detail);
    }
    pen.fill([42.5, 17.5, 4., 4.], 2., ink.lamp);
}

fn server(pen: &mut Pen, ink: &Ink) {
    for unit in 0..3 {
        let top = 1. + unit as f32 * 12.5;
        pen.case([1., top, 52., 11.], 2.5, ink.case, ink.edge);
        for bay in 0..4 {
            pen.fill([6. + bay as f32 * 7., top + 3.5, 5., 4.], 1., ink.detail);
        }
        pen.fill([44.5, top + 4., 3., 3.], 1.5, ink.lamp);
    }
}

fn mac(pen: &mut Pen, ink: &Ink) {
    pen.case([5., 5., 44., 26.], 6., ink.case, ink.edge);
    pen.fill([12., 31., 30., 2.], 1., ink.edge);
    pen.fill([12., 23., 2.5, 4.5], 1.2, ink.detail);
    pen.fill([17., 23., 2.5, 4.5], 1.2, ink.detail);
    pen.fill([39.5, 23.5, 3., 3.], 1.5, ink.lamp);
}

fn plain(pen: &mut Pen, ink: &Ink) {
    pen.case([5., 3., 44., 32.], 5., ink.case, ink.edge);
    pen.fill([25., 17., 4., 4.], 2., ink.lamp);
}
