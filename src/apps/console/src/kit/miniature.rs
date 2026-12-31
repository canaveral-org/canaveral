//! A canvas in small, for a card that opens it. The card supplies its words.

use gpui_kit::{
    App, Bounds, IntoElement, ParentElement as _, PathBuilder, Pixels, Styled as _,
    TransformationMatrix, Window, div, fill, point, size,
};

use super::{
    cards::outline,
    look::{Symbol, hsla, kind_color, palette, symbol_tile},
    mark, measure, paint,
};
use crate::model::look::{Miniature, Tone};

/// What a card has a picture of.
pub enum Picture {
    Unknown,
    Locked,
    Of(Miniature),
}

/// While a project is read the picture keeps its room. An empty project shows
/// where its first block will go.
pub(super) fn miniature(picture: Picture, cx: &App) -> impl IntoElement {
    let frame = div()
        .flex()
        .items_center()
        .justify_center()
        .w_full()
        .h(measure::PREVIEW_HEIGHT)
        .rounded(measure::CONTROL_CORNER)
        .overflow_hidden()
        .bg(hsla(palette(cx).canvas));
    match picture {
        Picture::Unknown => frame,
        Picture::Locked => frame.child(symbol_tile(Symbol::Locked, cx)),
        Picture::Of(map) if map.blocks.is_empty() => frame.child(outline(Symbol::Projects, cx)),
        Picture::Of(map) => frame.child(
            gpui_kit::canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| draw(&map, bounds, window, cx),
            )
            .size_full(),
        ),
    }
}

fn draw(map: &Miniature, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let extent = |start: fn(&_) -> f32, end: fn(&_) -> f32| {
        let start = map.blocks.iter().map(start).fold(f32::MAX, f32::min);
        let end = map.blocks.iter().map(end).fold(f32::MIN, f32::max);
        (start, end - start)
    };
    let (left, width) = extent(|block| block.x, |block| block.x + block.width);
    let (top, height) = extent(|block| block.y, |block| block.y + block.height);
    let rem = window.rem_size();
    let inset = measure::SM.to_pixels(rem);
    let scale = |available: Pixels, length: f32| (available - inset - inset).max(inset) / length;
    let across = scale(bounds.size.width, width);
    let down = scale(bounds.size.height, height);
    let shortest = map
        .blocks
        .iter()
        .map(|block| down * block.height)
        .fold(bounds.size.height, Pixels::min);
    let tile = shortest.clamp(
        measure::PREVIEW_TILE_MIN.to_pixels(rem),
        measure::PREVIEW_TILE.to_pixels(rem),
    );
    let icon = measure::ICON
        .to_pixels(rem)
        .min(tile - measure::PREVIEW_GAP.to_pixels(rem))
        .max(measure::PREVIEW_ICON_MIN.to_pixels(rem));
    let origin = bounds.origin + point(inset, inset);
    let places: Vec<_> = map
        .blocks
        .iter()
        .map(|block| {
            let centre = origin
                + point(
                    across * (block.x - left + block.width / 2.),
                    down * (block.y - top + block.height / 2.),
                );
            Bounds::centered_at(centre, size(tile, tile))
        })
        .collect();
    let edge = hsla(palette(cx).edge);
    let mut lines = PathBuilder::stroke(measure::EDGE);
    for &(from, to) in &map.lines {
        let (from, to) = (places[from], places[to]);
        let overlap = from.intersect(&to).size;
        if overlap.width > measure::ORIGIN && overlap.height > measure::ORIGIN {
            continue;
        }
        let (from, to) = (from.right_center(), to.left_center());
        let half = (from.x + to.x) / 2.;
        lines.move_to(from);
        lines.cubic_bezier_to(to, point(half, from.y), point(half, to.y));
    }
    if let Ok(lines) = lines.build() {
        window.paint_path(lines, hsla(palette(cx).control_edge));
    }

    for (block, place) in map.blocks.iter().zip(places) {
        window.paint_quad(fill(place, edge).corner_radii(measure::CONTROL_CORNER));
        let inside = place.inset(measure::EDGE);
        window.paint_quad(
            fill(inside, hsla(palette(cx).raised)).corner_radii(measure::CONTROL_CORNER),
        );
        let at = Bounds::centered_at(place.center(), size(icon, icon));
        let _ = window.paint_svg(
            at,
            Symbol::Kind(block.kind).picture().path(),
            None,
            TransformationMatrix::unit(),
            kind_color(block.kind, cx),
            cx,
        );
        if matches!(block.tone, Tone::Warning | Tone::Danger) {
            let at = point(place.right(), place.top());
            paint::circle(
                at,
                measure::PREVIEW_MARK_SURROUND,
                hsla(palette(cx).canvas),
                window,
            );
            mark::draw(
                block.tone,
                at,
                measure::PREVIEW_MARK,
                mark::color(block.tone, cx),
                window,
            );
        }
    }
}
