//! A path around blocks when the usual short route is obstructed.

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
};

use gpui_kit::point;

use super::{
    geometry::{End, Place, Rect, Route, GRID, STUB},
    Side,
};

pub(super) fn route(start: End, end: End, lane: f32, blocks: impl Iterator<Item = Rect>) -> Route {
    let direct = Route::new(start, end, lane);
    let boundary = direct.bounds();
    let blocks: Vec<_> = blocks.collect();
    let crosses = |block: &Rect| {
        block.meets(&boundary)
            && direct
                .places()
                .windows(2)
                .any(|line| runs_inside(line[0], line[1], *block))
    };
    if !blocks.iter().any(crosses) {
        return direct;
    }
    let (a, b) = (stub(start), stub(end));
    if blocks
        .iter()
        .any(|&block| runs_inside(start.at, a, block) || runs_inside(b, end.at, block))
    {
        return direct;
    }

    // Work in the nearby grid first. Add the entire scene only if a detour
    // needs to travel farther than the local obstacles.
    let nearby = boundary.grown(4. * GRID);
    let local: Vec<_> = blocks
        .iter()
        .filter(|block| block.meets(&nearby))
        .copied()
        .collect();
    let path = find(a, b, &local, [start.block, end.block]).filter(|path| {
        path.windows(2).all(|line| {
            !blocks
                .iter()
                .any(|&block| runs_inside(line[0], line[1], block))
        })
    });
    let path = path.or_else(|| find(a, b, &blocks, [start.block, end.block]));
    let Some(path) = path else {
        return direct;
    };
    let mut places: Vec<Place> = Vec::new();
    for next in [start.at].into_iter().chain(path).chain([end.at]) {
        if places.last() == Some(&next) {
            continue;
        }
        if let [.., a, b] = places.as_slice() {
            if (a.x == b.x && b.x == next.x) || (a.y == b.y && b.y == next.y) {
                places.pop();
            }
        }
        places.push(next);
    }
    direct.with_detour(places)
}

fn stub(end: End) -> Place {
    let (x, y) = match end.side {
        Side::Left => (-STUB, 0.),
        Side::Right => (STUB, 0.),
        Side::Top => (0., -STUB),
        Side::Bottom => (0., STUB),
    };
    end.at + point(x, y)
}

fn runs_inside(a: Place, b: Place, block: Rect) -> bool {
    let span = Rect::between(a, b);
    span.x < block.right()
        && span.right() > block.x
        && span.y < block.bottom()
        && span.bottom() > block.y
}

fn distance(a: Place, b: Place) -> f32 {
    (a.x - b.x).abs() + (a.y - b.y).abs()
}

type Cell = (usize, usize);

struct Grid {
    xs: Vec<f32>,
    ys: Vec<f32>,
}

impl Grid {
    fn new(a: Place, b: Place, blocks: &[Rect]) -> Self {
        let mut xs = vec![a.x, b.x];
        let mut ys = vec![a.y, b.y];
        for block in blocks {
            xs.extend([before(block.x), after(block.right())]);
            ys.extend([before(block.y), after(block.bottom())]);
        }
        for coordinates in [&mut xs, &mut ys] {
            coordinates.sort_unstable_by(f32::total_cmp);
            coordinates.dedup();
        }
        Self { xs, ys }
    }

    fn at(&self, (x, y): Cell) -> Place {
        point(self.xs[x], self.ys[y])
    }

    fn cell(&self, at: Place) -> Cell {
        let lookup =
            |axis: &[f32], at| axis.binary_search_by(|value| value.total_cmp(&at)).unwrap();
        (lookup(&self.xs, at.x), lookup(&self.ys, at.y))
    }

    fn adjacent(&self, (x, y): Cell) -> impl Iterator<Item = (Cell, bool)> {
        [
            x.checked_sub(1).map(|x| ((x, y), false)),
            (x + 1 < self.xs.len()).then_some(((x + 1, y), false)),
            y.checked_sub(1).map(|y| ((x, y), true)),
            (y + 1 < self.ys.len()).then_some(((x, y + 1), true)),
        ]
        .into_iter()
        .flatten()
    }
}

fn before(value: f32) -> f32 {
    ((value - GRID / 2.) / GRID).floor() * GRID
}

fn after(value: f32) -> f32 {
    ((value + GRID / 2.) / GRID).ceil() * GRID
}

type Step = (Cell, bool);

#[derive(Clone, Copy)]
struct Pending {
    estimated: f32,
    walked: f32,
    step: Step,
}

impl Ord for Pending {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .estimated
            .total_cmp(&self.estimated)
            .then(self.walked.total_cmp(&other.walked))
            .then(self.step.cmp(&other.step))
    }
}

impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Pending {}

fn find(a: Place, b: Place, blocks: &[Rect], ends: [Rect; 2]) -> Option<Vec<Place>> {
    let blocks: Vec<_> = blocks.iter().copied().chain(ends).collect();
    let grid = Grid::new(a, b, &blocks);
    let (first, last) = (grid.cell(a), grid.cell(b));
    let mut open = BinaryHeap::new();
    let mut best: HashMap<Step, (f32, Option<Step>)> = HashMap::new();
    for upright in [false, true] {
        let step = (first, upright);
        open.push(Pending {
            estimated: distance(a, b),
            walked: 0.,
            step,
        });
        best.insert(step, (0., None));
    }
    while let Some(Pending { walked, step, .. }) = open.pop() {
        if walked > best[&step].0 {
            continue;
        }
        let (cell, upright) = step;
        if cell == last {
            let mut path = vec![b];
            let mut previous = best[&step].1;
            while let Some(step) = previous {
                path.push(grid.at(step.0));
                previous = best[&step].1;
            }
            path.reverse();
            return Some(path);
        }
        let from = grid.at(cell);
        for next in grid.adjacent(cell) {
            let to = grid.at(next.0);
            let turn = if next.1 == upright { 0. } else { GRID / 4. };
            let walked = walked + distance(from, to) + turn;
            if best.get(&next).is_some_and(|(known, _)| *known <= walked)
                || blocks.iter().any(|&block| runs_inside(from, to, block))
            {
                continue;
            }
            best.insert(next, (walked, Some(step)));
            open.push(Pending {
                estimated: walked + distance(to, b),
                walked,
                step: next,
            });
        }
    }
    None
}
