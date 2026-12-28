//! A canvas in small, for a card that opens it. It is only a picture: the
//! card says in words what matters of it.

use gpui_kit::{
    div, fill, point, px, size, App, Bounds, Hsla, IntoElement, ParentElement as _, PathBuilder,
    Pixels, SharedString, Styled as _, TextAlign, Window,
};

use super::{
    cards::outline,
    look::{hsla, kind_color, palette, symbol_tile, Symbol},
};
use crate::model::look::{Miniature, Tone};

/// Around the drawing.
const EDGE: f32 = 16.;
/// A few blocks do not grow beyond these shares of their size on the canvas.
const WIDEST: f32 = 0.5;
const TALLEST: f32 = 0.36;
/// Between a block and the next one at its right.
const APART: f32 = 12.;
/// The size of a name. A block too small for it goes without.
const LETTERS: f32 = 10.;

/// What a card has a picture of.
pub enum Picture {
    /// It is not known yet, or could not be read.
    Unknown,
    /// This person may not see what is in it.
    Locked,
    Of(Miniature),
}

/// A picture in the space of a card. While it is not known the space stays
/// empty, so nothing moves once it is, and a project with nothing in it shows
/// where its blocks will be.
pub fn miniature(picture: Picture, cx: &App) -> impl IntoElement {
    let frame = div()
        .flex()
        .items_center()
        .justify_center()
        .w_full()
        .h(super::points(160.))
        .rounded(px(6.))
        .overflow_hidden()
        .bg(hsla(palette(cx).canvas));
    match picture {
        Picture::Unknown => frame,
        Picture::Locked => frame.child(symbol_tile(Symbol::Locked, cx)),
        Picture::Of(map) if map.blocks.is_empty() => frame.child(outline(Symbol::Projects, cx)),
        Picture::Of(map) => frame.child(
            gpui_kit::canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| paint(&map, bounds, window, cx),
            )
            .size_full(),
        ),
    }
}

fn paint(map: &Miniature, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let extent = |start: fn(&_) -> f32, end: fn(&_) -> f32| {
        let least = map.blocks.iter().map(start).fold(f32::MAX, f32::min);
        let most = map.blocks.iter().map(end).fold(f32::MIN, f32::max);
        (least, most - least)
    };
    let (left, width) = extent(|block| block.x, |block| block.x + block.width);
    let (top, height) = extent(|block| block.y, |block| block.y + block.height);
    let room = |side: Pixels| f32::from(side) - 2. * EDGE;
    // Wide and high are not in proportion to the canvas: a name needs width.
    let across = ((room(bounds.size.width) + APART) / width).min(WIDEST);
    let down = (room(bounds.size.height) / height).min(TALLEST);
    let middle = bounds.center();
    let places: Vec<Bounds<Pixels>> = map
        .blocks
        .iter()
        .map(|block| Bounds {
            origin: middle
                + point(
                    px((block.x - left - width / 2.) * across + APART / 2.),
                    px((block.y - top - height / 2.) * down),
                ),
            size: size(
                px((block.width * across - APART).max(6.)),
                px(block.height * down),
            ),
        })
        .collect();

    let edge = hsla(palette(cx).control_edge);
    let mut lines = PathBuilder::stroke(px(1.));
    for (from, to) in &map.lines {
        let (from, to) = (places[*from].right_center(), places[*to].left_center());
        let half = (from.x + to.x) / 2.;
        lines.move_to(from);
        lines.cubic_bezier_to(to, point(half, from.y), point(half, to.y));
    }
    if let Ok(lines) = lines.build() {
        window.paint_path(lines, edge);
    }

    for (block, place) in map.blocks.iter().zip(places) {
        let color = kind_color(block.kind, cx);
        let radius = px((8. * down).max(2.));
        window.paint_quad(fill(place, hsla(palette(cx).tile)).corner_radii(radius));
        let mut side = place;
        side.size.width = px((10. * down).clamp(2., 3.));
        window.paint_quad(fill(side, color).corner_radii(px(1.5)));
        // Only what someone has to look at has a mark. Of the others the card
        // says in words what is known.
        let marked = matches!(block.tone, Tone::Warning | Tone::Danger);
        if marked {
            let dot = Bounds::centered_at(
                point(place.right() - px(1.), place.top() + px(1.)),
                size(px(8.), px(8.)),
            );
            let around = Bounds::centered_at(dot.center(), size(px(12.), px(12.)));
            let mark = hsla(block.tone.mark(palette(cx)));
            window.paint_quad(fill(around, hsla(palette(cx).canvas)).corner_radii(px(6.)));
            window.paint_quad(fill(dot, mark).corner_radii(px(4.)));
        }
        name(&block.name, place, window, cx);
    }
}

/// The name in its block, when there is room for a few letters of it.
fn name(text: &str, place: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let room = f32::from(place.size.width) - 8. - 4.;
    if f32::from(place.size.height) < LETTERS + 1. {
        return;
    }
    let color: Hsla = hsla(palette(cx).ink);
    let mut style = window.text_style();
    style.color = color;
    let line = |text: String| {
        let run = style.to_run(text.len());
        let text = SharedString::from(text);
        let system = window.text_system();
        system.shape_line(text, px(LETTERS), &[run], None)
    };
    let whole = line(text.replace(['\n', '\r'], " "));
    let shown = if f32::from(whole.width) <= room {
        whole
    } else if room < 36. {
        return;
    } else {
        let end = whole.index_for_x(px(room - 8.)).unwrap_or(0);
        line(format!("{}…", text[..end].trim_end()))
    };
    let height = px(LETTERS * 1.4);
    let start = point(place.left() + px(8.), place.center().y - height / 2.);
    let _ = shown.paint(start, height, TextAlign::Left, None, window, cx);
}
