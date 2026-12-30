//! A place for every block, the same for everyone who opens the project.
//!
//! What is connected stays together, from left to right in the direction of
//! the traffic: addresses, services and virtual machines, and what those use. These groups are stacked beside
//! each other in the shape of a window, with what has no line in rows below.

use std::collections::{BTreeMap, BTreeSet};

use super::map::{Map, Thing};
use crate::{
    canvas::{BlockPosition, BlockVisual},
    kit::measure::{CANVAS_BLOCK as WIDTH, CANVAS_GRID as GRID, CANVAS_START as START},
};

/// Between the left edges of two blocks that a line joins.
pub(super) const STEP: f32 = WIDTH + 2. * GRID;
/// The width of a block, and the space to a block beside it without a line.
const BESIDE: f32 = STEP - WIDTH;
const BELOW: f32 = 2. * GRID;
/// Between two groups, one above the other.
const APART: f32 = 2. * GRID;
/// The width of the whole for each unit of its height.
const SHAPE: f32 = 1.5;

/// Where the things stand from left to right.
fn rank(thing: Thing) -> usize {
    match thing {
        Thing::Route(_) => 0,
        Thing::Service(_) | Thing::Vm(_) => 1,
        Thing::Database(_) => 2,
        Thing::Volume(_) | Thing::Secret(_) => 3,
    }
}

/// About how tall a block is drawn, on the grid of the canvas.
pub(super) fn height(block: &BlockVisual) -> f32 {
    block.canvas_height()
}

/// Things that lines join, by rank and then in order.
struct Group {
    columns: [Vec<Thing>; 4],
    height: f32,
}

impl Group {
    fn len(&self) -> usize {
        self.columns.iter().map(Vec::len).sum()
    }
}

/// Every group of the map: the largest first, and those of the same size by
/// the name of what they start with.
fn groups(map: &Map) -> Vec<Group> {
    let mut neighbours: BTreeMap<Thing, Vec<Thing>> = BTreeMap::new();
    for line in &map.lines {
        neighbours.entry(line.from).or_default().push(line.to);
        neighbours.entry(line.to).or_default().push(line.from);
    }
    let name = |thing: &Thing| (map.blocks[thing].label.clone(), *thing);
    let mut names: Vec<_> = map.blocks.keys().copied().collect();
    names.sort_by_key(|thing| (rank(*thing), name(thing)));
    let mut seen = BTreeSet::new();
    let mut groups = Vec::new();
    for start in names {
        let mut columns = [const { Vec::new() }; 4];
        let mut next = vec![start];
        while let Some(thing) = next.pop() {
            if !seen.insert(thing) {
                continue;
            }
            columns[rank(thing)].push(thing);
            let mut found = neighbours.get(&thing).cloned().unwrap_or_default();
            // The first by name is taken first, so what belongs to a block
            // comes in the order of the blocks themselves.
            found.sort_by_key(|thing| std::cmp::Reverse(name(thing)));
            next.append(&mut found);
        }
        let tall = |column: &Vec<Thing>| {
            let blocks: f32 = column
                .iter()
                .map(|thing| above_grid(height(&map.blocks[thing])))
                .sum();
            blocks + BELOW * column.len().saturating_sub(1) as f32
        };
        let group = Group {
            height: columns.iter().map(tall).fold(0., f32::max),
            columns,
        };
        if group.len() > 0 {
            groups.push(group);
        }
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group.len()));
    groups
}

/// The ranks that a group uses, each of which needs a column.
fn ranks(group: &Group) -> impl Iterator<Item = usize> + '_ {
    (0..group.columns.len()).filter(|&rank| !group.columns[rank].is_empty())
}

/// Groups that stand below each other, in columns that they share.
#[derive(Clone, Default)]
struct Stack<'a> {
    groups: Vec<&'a Group>,
    height: f32,
    ranks: BTreeSet<usize>,
}

impl Stack<'_> {
    fn width(&self) -> f32 {
        STEP * self.ranks.len().saturating_sub(1) as f32 + WIDTH
    }
}

fn stacks(groups: &[Group], tall: f32) -> Vec<Stack<'_>> {
    let mut stacks: Vec<Stack> = Vec::new();
    for group in groups {
        let fits = stacks
            .last()
            .is_some_and(|stack| stack.height + APART + group.height <= tall);
        if !fits {
            stacks.push(Stack::default());
        }
        let stack = stacks.last_mut().expect("there is one now");
        if !stack.groups.is_empty() {
            stack.height += APART;
        }
        stack.height += group.height;
        stack.ranks.extend(ranks(group));
        stack.groups.push(group);
    }
    stacks
}

fn size(stacks: &[Stack]) -> (f32, f32) {
    let width: f32 = stacks.iter().map(Stack::width).sum();
    let gaps = BESIDE * stacks.len().saturating_sub(1) as f32;
    let height = stacks.iter().map(|stack| stack.height).fold(0., f32::max);
    (width + gaps, height)
}

/// How many blocks beside each other fit in this width.
fn columns(width: f32) -> usize {
    (((width + BESIDE) / STEP) as usize).max(1)
}

/// A place for each block of the map, when none of them has one yet: the
/// groups in stacks, and below them rows of what has no line. Of all the ways
/// to do that, it takes the one that shows the blocks largest in a window.
fn layout(map: &Map) -> BTreeMap<Thing, BlockPosition> {
    let (joined, alone): (Vec<_>, Vec<_>) =
        groups(map).into_iter().partition(|group| group.len() > 1);
    let row = alone.iter().map(|group| group.height).fold(0., f32::max) + BELOW;
    let mut tall = joined.iter().map(|group| group.height).fold(0., f32::max);
    let mut best: Option<(f32, Vec<Stack>, usize)> = None;
    loop {
        let stacks = stacks(&joined, tall);
        let (width, height) = size(&stacks);
        let fit = columns(width);
        for beside in fit..=alone.len().max(fit) {
            let rows = alone.len().div_ceil(beside) as f32;
            let width = width.max(STEP * beside.min(alone.len()) as f32 - BESIDE);
            let room = (width / SHAPE).max(height + rows * row);
            if best.as_ref().is_none_or(|(least, ..)| room < *least) {
                best = Some((room, stacks.clone(), beside));
            }
        }
        // Taller stacks are fewer, so this ends with one at the latest.
        if stacks.len() <= 1 {
            break;
        }
        tall = tall * 1.1 + 1.;
    }
    let (_, stacks, beside) = best.expect("there is at least one way");
    let mut places = BTreeMap::new();
    let mut left = START;
    for stack in &stacks {
        let mut top = START;
        for group in &stack.groups {
            for (column, rank) in stack.ranks.iter().enumerate() {
                let mut y = top;
                for thing in &group.columns[*rank] {
                    let x = left + STEP * column as f32;
                    places.insert(*thing, BlockPosition { x, y });
                    y += above_grid(height(&map.blocks[thing])) + BELOW;
                }
            }
            top += group.height + APART;
        }
        left += stack.width() + BESIDE;
    }
    let top = START
        + match size(&stacks) {
            (_, height) if height > 0. => height + APART,
            _ => 0.,
        };
    for (index, thing) in alone
        .iter()
        .flat_map(|group| group.columns.iter().flatten())
        .enumerate()
    {
        let place = BlockPosition {
            x: START + STEP * (index % beside) as f32,
            y: top + row * (index / beside) as f32,
        };
        places.insert(*thing, place);
    }
    places
}

/// A place for each block of the map. An overlap is resolved in the drawing
/// without editing the saved places. What has no place yet comes beside a
/// block it is joined to, or below what is already there.
pub fn arrange(
    map: &Map,
    saved: &BTreeMap<Thing, BlockPosition>,
) -> BTreeMap<Thing, BlockPosition> {
    let mut fixed: Vec<_> = saved
        .iter()
        .filter(|(thing, _)| map.blocks.contains_key(thing))
        .map(|(thing, place)| (*thing, *place))
        .collect();
    if fixed.is_empty() {
        return layout(map);
    }
    fixed.sort_by(|(first, a), (second, b)| {
        a.y.total_cmp(&b.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| first.cmp(second))
    });
    let mut places = BTreeMap::new();
    for (thing, mut at) in fixed {
        while let Some(bottom) = covered(map, &places, thing, at) {
            at.y = above_grid(bottom);
        }
        places.insert(thing, at);
    }
    let mut rest = Map {
        blocks: map.blocks.clone(),
        lines: map.lines.clone(),
        ..Map::default()
    };
    // Each block that gets a place may be what the next one is joined to.
    loop {
        rest.blocks.retain(|thing, _| !places.contains_key(thing));
        let beside = rest.blocks.keys().find_map(|&thing| {
            map.lines.iter().find_map(|line| {
                let (other, step) = match (line.from == thing, line.to == thing) {
                    (true, _) => (line.to, -STEP),
                    (_, true) => (line.from, STEP),
                    _ => return None,
                };
                let at = places.get(&other)?;
                Some((
                    thing,
                    BlockPosition {
                        x: at.x + step,
                        y: at.y,
                    },
                ))
            })
        });
        let Some((thing, start)) = beside else {
            break;
        };
        let place = free(map, &places, thing, start);
        places.insert(thing, place);
    }
    if rest.blocks.is_empty() {
        return places;
    }
    rest.lines
        .retain(|line| rest.blocks.contains_key(&line.from) && rest.blocks.contains_key(&line.to));
    let left = above_grid(places.values().map(|at| at.x).fold(f32::MAX, f32::min));
    let bottom = places
        .iter()
        .map(|(thing, at)| at.y + height(&map.blocks[thing]))
        .fold(f32::MIN, f32::max);
    for (thing, at) in layout(&rest) {
        let place = BlockPosition {
            x: left + at.x - START,
            y: above_grid(bottom) + APART + at.y - START,
        };
        places.insert(thing, place);
    }
    places
}

fn above_grid(position: f32) -> f32 {
    (position / GRID).ceil() * GRID
}

/// The first place at or below `start` where the block covers no other.
fn free(
    map: &Map,
    places: &BTreeMap<Thing, BlockPosition>,
    thing: Thing,
    start: BlockPosition,
) -> BlockPosition {
    let mut place = BlockPosition {
        x: above_grid(start.x),
        y: above_grid(start.y),
    };
    while let Some(bottom) = covered(map, places, thing, place) {
        place.y = above_grid(bottom) + BELOW;
    }
    place
}

/// Whether the block would cover one of `places` at `at`.
pub fn covers(
    map: &Map,
    places: &BTreeMap<Thing, BlockPosition>,
    thing: Thing,
    at: BlockPosition,
) -> bool {
    covered(map, places, thing, at).is_some()
}

/// The bottom of a block in `places` that this one would cover at `place`.
fn covered(
    map: &Map,
    places: &BTreeMap<Thing, BlockPosition>,
    thing: Thing,
    place: BlockPosition,
) -> Option<f32> {
    let tall = height(map.blocks.get(&thing)?);
    places
        .iter()
        .filter(|(_, at)| (at.x - place.x).abs() < WIDTH)
        .filter_map(|(other, at)| Some((at.y, at.y + height(map.blocks.get(other)?))))
        .find(|(top, bottom)| *top < place.y + tall && place.y < *bottom)
        .map(|(_, bottom)| bottom)
}
