//! A new place for every block at once. What lines join stands together, from
//! left to right in the way the lines go, with what has no line in rows below.
//! It starts from where the blocks are, so doing it again changes nothing.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{Context, point};

use super::{
    Action, BlockId, BlockPosition, Direction, Refusal,
    geometry::{GRID, Place, Rect},
    scene::{Scene, count},
    view::{CanvasEvent, CanvasView},
};

/// Between two blocks that a line joins, side by side.
const BESIDE: f32 = 100.;
/// Between two blocks, one above the other.
const BELOW: f32 = 40.;
/// Between blocks that nothing joins.
const APART: f32 = 60.;
/// Around the blocks of a group, a little more than its frame takes.
const MARGIN: f32 = 2. * GRID;
const TOP: f32 = 3. * GRID;
/// The width of the whole for each unit of its height, as a window has it.
const SHAPE: f32 = 1.5;
/// How often the order in the columns is tried again for fewer crossings.
const SWEEPS: usize = 8;

/// From one block to another, by index.
type Join = (usize, usize);

impl CanvasView {
    /// Gives every block that may move a new place, as one step to undo, and
    /// shows them all. The others stay where they are, also those in a group
    /// with one that may not move.
    pub fn arrange(&mut self, cx: &mut Context<Self>) {
        match self.may_arrange() {
            Some(Ok(())) => {}
            Some(Err(refusal)) => {
                cx.notify();
                return self.refuse(refusal);
            }
            None => return,
        }
        let mut moves = Vec::new();
        let fixed = self.fixed();
        for (node, to) in self.scene.nodes.iter().zip(places(&self.scene, &fixed)) {
            let by = point(to.x - node.area.x, to.y - node.area.y);
            if by == Place::default() {
                continue;
            }
            // The blocks of a collapsed group keep their places in it.
            moves.extend(node.blocks.iter().filter_map(|&id| {
                let from = self.canvas().block_position(id)?;
                let (x, y) = (from.x + by.x, from.y + by.y);
                Some((id, BlockPosition { x, y }))
            }));
        }
        if moves.is_empty() {
            self.say("The blocks are arranged already.");
            return self.fit(cx);
        }
        match self.update(cx, |canvas| canvas.move_blocks(&moves)) {
            Ok(()) => {
                let nodes = self.scene.nodes.iter().zip(&fixed);
                let kept = nodes.filter(|(_, fixed)| **fixed);
                let kept: usize = kept.map(|(node, _)| node.blocks.len()).sum();
                let stayed = match kept {
                    0 => String::new(),
                    kept => format!(" {} cannot move.", count(kept)),
                };
                self.say(format!("{} moved.{stayed}", count(moves.len())));
                let blocks = moves.into_iter().map(|(id, _)| id).collect();
                cx.emit(CanvasEvent::Moved(blocks));
                self.fit(cx);
            }
            Err(refusal) => self.refuse(refusal),
        }
    }

    /// For each node of the scene, whether it stays where it is.
    fn fixed(&self) -> Vec<bool> {
        let may = |&id: &BlockId| self.canvas().action(id, Action::Move).is_ok();
        let nodes = self.scene.nodes.iter();
        let mut fixed: Vec<_> = nodes.map(|node| !node.blocks.iter().all(may)).collect();
        for frame in &self.scene.frames {
            if frame.nodes.iter().any(|&node| fixed[node]) {
                frame.nodes.iter().for_each(|&node| fixed[node] = true);
            }
        }
        fixed
    }

    /// None if there is nothing to arrange, or no block that can ever move
    /// here. Otherwise why none of them may.
    pub(super) fn may_arrange(&self) -> Option<Result<(), Refusal>> {
        let blocks = || self.scene.nodes.iter().flat_map(|node| &node.blocks);
        let canvas = self.canvas();
        let offered = |&id| canvas.offered(id, Action::Move).is_some();
        (self.scene.nodes.len() > 1 && blocks().any(offered)).then(|| {
            match self.fixed().contains(&false) {
                true => Ok(()),
                false => blocks().try_for_each(|&id| canvas.action(id, Action::Move)),
            }
        })
    }
}

/// The new place of each node of the scene.
fn places(scene: &Scene, fixed: &[bool]) -> Vec<Place> {
    let areas: Vec<_> = scene.nodes.iter().map(|node| node.area).collect();
    let joins: Vec<_> = scene
        .lines
        .iter()
        .map(|line| match scene.dot(line.start).port.direction {
            Direction::Output => (line.start.node, line.end.node),
            Direction::Input => (line.end.node, line.start.node),
        })
        .collect();
    let groups: Vec<_> = scene.frames.iter().map(|frame| &frame.nodes[..]).collect();
    arrange(&areas, fixed, &joins, &groups)
}

/// The `fixed` areas keep their place, and nothing comes over them or into the
/// frame of their group.
pub(super) fn arrange(
    areas: &[Rect],
    fixed: &[bool],
    joins: &[Join],
    groups: &[&[usize]],
) -> Vec<Place> {
    let free: Vec<_> = (0..areas.len()).filter(|&index| !fixed[index]).collect();
    let at: BTreeMap<_, _> = free.iter().enumerate().map(|(at, &of)| (of, at)).collect();
    let own: Vec<_> = free.iter().map(|&index| areas[index]).collect();
    let joins = joins.iter();
    let joins = joins.filter_map(|(from, to)| Some((*at.get(from)?, *at.get(to)?)));
    let (mut kept, mut moving) = (Vec::new(), Vec::new());
    for group in groups {
        let stays = group.iter().copied().filter(|&index| fixed[index]);
        kept.push(stays.collect::<Vec<_>>());
        let moves = group.iter().filter_map(|index| at.get(index).copied());
        moving.push(moves.collect::<Vec<_>>());
    }
    kept.retain(|group| !group.is_empty());
    moving.retain(|group| !group.is_empty());
    let mut placed = arrange_free(&own, &joins.collect::<Vec<_>>(), &moving);

    let stays = (0..areas.len()).filter(|&index| fixed[index]);
    let mut stays: Vec<_> = stays.map(|index| areas[index]).collect();
    stays.extend(kept.iter().map(|group| framed(group, areas)));
    let mut comes: Vec<_> = own
        .iter()
        .zip(&placed)
        .map(|(area, at)| put(area, *at))
        .collect();
    let frames: Vec<_> = moving.iter().map(|group| framed(group, &comes)).collect();
    comes.extend(frames);
    let near = |area: &Rect| stays.iter().any(|other| area.grown(BELOW).meets(other));
    if comes.iter().any(near) {
        // All of it goes below what stays.
        let top = around(comes.iter().copied()).y;
        let below = after(around(stays.iter().copied()).bottom() + APART - top);
        placed.iter_mut().for_each(|at| at.y += below);
    }
    let mut places: Vec<_> = areas.iter().map(|area| point(area.x, area.y)).collect();
    for (index, at) in free.into_iter().zip(placed) {
        places[index] = at;
    }
    places
}

/// Each group is arranged by itself first, and is one large block after that.
fn arrange_free(areas: &[Rect], joins: &[Join], groups: &[Vec<usize>]) -> Vec<Place> {
    let within = |members: &[usize]| {
        let at: BTreeMap<_, _> = members
            .iter()
            .enumerate()
            .map(|(at, &of)| (of, at))
            .collect();
        let own: Vec<_> = members.iter().map(|&index| areas[index]).collect();
        let joins: Vec<_> = joins
            .iter()
            .filter_map(|(from, to)| Some((*at.get(from)?, *at.get(to)?)))
            .collect();
        (flow(&own, &joins), own)
    };
    // The box that each block is in, and its place in that box.
    let mut places = vec![(usize::MAX, Place::default()); areas.len()];
    let mut boxes = Vec::new();
    for members in groups {
        let (inner, own) = within(members);
        for (&index, at) in members.iter().zip(&inner) {
            places[index] = (boxes.len(), point(at.x + MARGIN, at.y + TOP));
        }
        let now = framed(members, areas);
        let new = around(own.iter().zip(&inner).map(|(area, at)| put(area, *at)));
        boxes.push(Rect {
            width: new.width + MARGIN * 2.,
            height: new.height + TOP + MARGIN,
            ..now
        });
    }
    for (index, area) in areas.iter().enumerate() {
        if places[index].0 == usize::MAX {
            places[index].0 = boxes.len();
            boxes.push(*area);
        }
    }
    let between: Vec<_> = joins
        .iter()
        .map(|&(from, to)| (places[from].0, places[to].0))
        .collect();
    let outer = flow(&boxes, &between);
    // The whole stays where it was.
    let start = around(boxes.iter().copied());
    let start = point(on_grid(start.x), on_grid(start.y));
    places
        .into_iter()
        .map(|(of, at)| point(start.x + outer[of].x + at.x, start.y + outer[of].y + at.y))
        .collect()
}

fn on_grid(length: f32) -> f32 {
    (length / GRID).round() * GRID
}

/// The next place on the grid.
fn after(length: f32) -> f32 {
    (length / GRID).ceil() * GRID
}

/// The area that a group needs, with its label.
fn framed(group: &[usize], areas: &[Rect]) -> Rect {
    let area = around(group.iter().map(|&index| areas[index]));
    Rect {
        x: area.x - MARGIN,
        y: area.y - TOP,
        width: area.width + MARGIN * 2.,
        height: area.height + TOP + MARGIN,
    }
}

fn put(area: &Rect, at: Place) -> Rect {
    Rect {
        x: at.x,
        y: at.y,
        ..*area
    }
}

fn around(areas: impl Iterator<Item = Rect>) -> Rect {
    areas
        .reduce(|all, area| all.joined(&area))
        .unwrap_or_default()
}

/// Sorts what is higher first, and then what is further to the left.
fn reading(a: Place, b: Place) -> std::cmp::Ordering {
    a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x))
}

/// Places for blocks without groups, from zero on.
fn flow(areas: &[Rect], joins: &[Join]) -> Vec<Place> {
    let joins: BTreeSet<_> = joins
        .iter()
        .copied()
        .filter(|(from, to)| from != to)
        .collect();
    let mut parts = parts(areas.len(), &joins);
    let corner = |part: &[usize]| {
        let area = around(part.iter().map(|&index| areas[index]));
        point(area.x, area.y)
    };
    parts.sort_by(|a, b| {
        b.len()
            .cmp(&a.len())
            .then_with(|| reading(corner(a), corner(b)))
    });
    let mut places = vec![Place::default(); areas.len()];
    let mut sizes = Vec::new();
    for part in &parts {
        columns(part, areas, &joins, &mut places);
        let area = around(part.iter().map(|&index| put(&areas[index], places[index])));
        sizes.push(point(area.width, area.height));
    }
    let joined = parts.iter().filter(|part| part.len() > 1).count();
    for (part, by) in parts.iter().zip(rows(&sizes, joined)) {
        for &index in part {
            places[index] = point(places[index].x + by.x, places[index].y + by.y);
        }
    }
    places
}

/// The blocks that lines join, directly or through others.
fn parts(blocks: usize, joins: &BTreeSet<Join>) -> Vec<Vec<usize>> {
    let mut beside = vec![Vec::new(); blocks];
    for &(from, to) in joins {
        beside[from].push(to);
        beside[to].push(from);
    }
    let mut seen = vec![false; blocks];
    let mut parts = Vec::new();
    for start in 0..blocks {
        let (mut part, mut next) = (Vec::new(), vec![start]);
        while let Some(block) = next.pop() {
            if !std::mem::replace(&mut seen[block], true) {
                part.push(block);
                next.extend(&beside[block]);
            }
        }
        if !part.is_empty() {
            parts.push(part);
        }
    }
    parts
}

/// Puts the blocks of one part in columns, from its own corner on.
fn columns(part: &[usize], areas: &[Rect], joins: &BTreeSet<Join>, places: &mut [Place]) {
    let own: BTreeSet<_> = part.iter().copied().collect();
    let joins: Vec<_> = joins
        .iter()
        .filter(|(from, _)| own.contains(from))
        .collect();
    let mut before: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut behind: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for &&(from, to) in &joins {
        before.entry(to).or_default().push(from);
        behind.entry(from).or_default().push(to);
    }
    let column = ranks(part, &before, &behind);
    let last = column.values().copied().max().unwrap_or_default();
    let mut order = vec![Vec::new(); last + 1];
    for &block in part {
        order[column[&block]].push(block);
    }
    for blocks in &mut order {
        let corner = |&index: &usize| point(areas[index].x, areas[index].y);
        blocks.sort_by(|a, b| reading(corner(a), corner(b)));
    }
    let order = untangled(order, &column, &joins, &before, &behind);

    let mut left = 0.;
    for blocks in &order {
        let (mut free, mut width) = (0., 0_f32);
        for &block in blocks {
            // Level with what leads to it, so that a line runs straight.
            let from = before.get(&block).into_iter().flatten();
            let from: Vec<_> = from
                .filter(|from| column[from] < column[&block])
                .map(|&from| places[from].y)
                .collect();
            let level = from.iter().sum::<f32>() / from.len().max(1) as f32;
            let y = after(level).max(free);
            places[block] = point(left, y);
            free = after(y + areas[block].height + BELOW);
            width = width.max(areas[block].width);
        }
        left = after(left + width + BESIDE);
    }
    // What leads to blocks further down goes down as well, if there is room.
    for blocks in order.iter().rev() {
        let mut end = f32::MAX;
        for &block in blocks.iter().rev() {
            let to = behind.get(&block).into_iter().flatten();
            let level = to
                .filter(|to| column[to] > column[&block])
                .map(|&to| places[to].y)
                .reduce(f32::min);
            if let Some(level) = level {
                let room = ((end - BELOW - areas[block].height) / GRID).floor() * GRID;
                places[block].y = places[block].y.max(level.min(room));
            }
            end = places[block].y;
        }
    }
    let top = part
        .iter()
        .map(|&block| places[block].y)
        .fold(f32::MAX, f32::min);
    for &block in part {
        places[block].y -= top;
    }
}

type Neighbours = BTreeMap<usize, Vec<usize>>;

/// The column of each block: behind everything that leads to it. In a circle,
/// the line back to where it was entered does not count.
fn ranks(part: &[usize], before: &Neighbours, behind: &Neighbours) -> BTreeMap<usize, usize> {
    let none = Vec::new();
    let to = |block| behind.get(&block).unwrap_or(&none);
    // Where a circle is entered must not depend on the places, which are other
    // ones the next time.
    let mut starts = part.to_vec();
    starts.sort_by_key(|block| (before.contains_key(block), *block));
    // Depth first, with a list of its own: a long chain must not fill the
    // stack of the thread. What is finished first comes last.
    let (mut open, mut done) = (BTreeSet::new(), BTreeSet::new());
    let (mut finished, mut back) = (Vec::new(), BTreeSet::new());
    for start in starts {
        let mut path = vec![(start, 0)];
        while let Some((block, next)) = path.pop() {
            if next == 0 && (done.contains(&block) || !open.insert(block)) {
                continue;
            }
            match to(block).get(next) {
                Some(&other) => {
                    path.push((block, next + 1));
                    if open.contains(&other) {
                        back.insert((block, other));
                    } else if !done.contains(&other) {
                        path.push((other, 0));
                    }
                }
                None => {
                    open.remove(&block);
                    done.insert(block);
                    finished.push(block);
                }
            }
        }
    }
    let mut column: BTreeMap<_, _> = part.iter().map(|&block| (block, 0_usize)).collect();
    for block in finished.iter().rev() {
        for other in to(*block) {
            if !back.contains(&(*block, *other)) {
                let least = column[block] + 1;
                let of = column.get_mut(other).expect("it is in this part");
                *of = (*of).max(least);
            }
        }
    }
    // What nothing leads to stands right before the first it leads to.
    for block in part.iter().filter(|block| !before.contains_key(block)) {
        if let Some(first) = to(*block).iter().map(|other| column[other]).min() {
            column.insert(*block, first.saturating_sub(1));
        }
    }
    column
}

/// The order in each column with the fewest crossings that was found. The
/// order from the start stays unless another one is better. It goes on until
/// nothing better is found from there, so the next time finds nothing either.
fn untangled(
    mut order: Vec<Vec<usize>>,
    column: &BTreeMap<usize, usize>,
    joins: &[&Join],
    before: &Neighbours,
    behind: &Neighbours,
) -> Vec<Vec<usize>> {
    let mut least = crossings(&order, column, joins);
    while least > 0 {
        let found = sweeps(order.clone(), before, behind)
            .into_iter()
            .map(|order| (crossings(&order, column, joins), order))
            .min_by_key(|(crossings, _)| *crossings);
        match found {
            Some((crossings, better)) if crossings < least => (least, order) = (crossings, better),
            _ => break,
        }
    }
    order
}

/// Other orders: each block goes to the middle of what leads to it, or the
/// other way round, column by column.
fn sweeps(
    mut order: Vec<Vec<usize>>,
    before: &Neighbours,
    behind: &Neighbours,
) -> Vec<Vec<Vec<usize>>> {
    let mut orders = Vec::new();
    for sweep in 0..SWEEPS {
        let forward = sweep % 2 == 0;
        let beside = if forward { before } else { behind };
        for step in 0..order.len() {
            let index = if forward {
                step
            } else {
                order.len() - 1 - step
            };
            let row = positions(&order);
            let mut blocks: Vec<_> = order[index]
                .iter()
                .map(|&block| {
                    let of = beside.get(&block).into_iter().flatten();
                    let of: Vec<_> = of.map(|other| row[other]).collect();
                    let middle = match of.len() {
                        0 => row[&block],
                        count => of.iter().sum::<f32>() / count as f32,
                    };
                    (middle, block)
                })
                .collect();
            blocks.sort_by(|a, b| a.0.total_cmp(&b.0));
            order[index] = blocks.into_iter().map(|(_, block)| block).collect();
        }
        orders.push(order.clone());
    }
    orders
}

/// How far down its column each block stands, from 0 to 1.
fn positions(order: &[Vec<usize>]) -> BTreeMap<usize, f32> {
    let rows = order.iter().flat_map(|blocks| {
        let all = blocks.len() as f32;
        let share = move |(row, &block)| (block, (row as f32 + 0.5) / all);
        blocks.iter().enumerate().map(share)
    });
    rows.collect()
}

/// How many pairs of lines between the same two columns cross.
fn crossings(order: &[Vec<usize>], column: &BTreeMap<usize, usize>, joins: &[&Join]) -> usize {
    let row = positions(order);
    let mut lines: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (from, to) in joins {
        let between = (column[from], column[to]);
        lines.entry(between).or_default().push((row[from], row[to]));
    }
    let pairs = lines.values().map(|lines| {
        let crossed = |(index, a): (usize, &(f32, f32))| {
            let others = lines[index + 1..].iter();
            others.filter(|b| (a.0 - b.0) * (a.1 - b.1) < 0.).count()
        };
        lines.iter().enumerate().map(crossed).sum::<usize>()
    });
    pairs.sum()
}

/// Places for areas of these sizes in rows, in this order. The first `joined`
/// have rows of their own. Of the widths it tries, it takes the one that shows
/// everything largest in a window.
fn rows(sizes: &[Place], joined: usize) -> Vec<Place> {
    let widest = sizes.iter().map(|size| size.x).fold(0., f32::max);
    let whole: f32 = sizes.iter().map(|size| size.x + APART).sum();
    let mut width = widest;
    let mut best: Option<(f32, Vec<Place>)> = None;
    loop {
        let (mut at, mut tall, mut right) = (Place::default(), 0_f32, 0_f32);
        let mut places = Vec::new();
        for (index, size) in sizes.iter().enumerate() {
            if at.x > 0. && (at.x + size.x > width || index == joined) {
                at = point(0., after(at.y + tall + APART));
                tall = 0.;
            }
            places.push(at);
            right = right.max(at.x + size.x);
            tall = tall.max(size.y);
            at.x = after(at.x + size.x + APART);
        }
        let room = (right / SHAPE).max(at.y + tall);
        if best.as_ref().is_none_or(|(least, _)| room < *least) {
            best = Some((room, places));
        }
        if width > whole {
            break;
        }
        width = width * 1.1 + 1.;
    }
    best.map(|(_, places)| places).unwrap_or_default()
}
