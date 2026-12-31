//! What the view draws: the blocks and lines that may be seen, laid out. It is
//! made again when the graph or an answer changes, not for each frame, so
//! moving around never asks a provider anything.

use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

use gpui_kit::point;

use super::{
    Action, BlockColor, BlockId, BlockKind, BlockPosition, BlockRow, BlockState, BlockView,
    BlockVisual, Canvas, ConnectionId, ConnectionState, DisplayEndpoint, DisplayNode, Endpoint,
    GroupId, Port, RemovalDraftId, RemovalState, Side, Tone, Zoom,
    geometry::{End, GRID, Place, Rect, Route},
    paint::Texts,
};

/// The measures of a block, in canvas units.
use crate::kit::measure;
pub(super) const WIDTH: f32 = measure::CANVAS_BLOCK;
pub(super) const HEAD: f32 = measure::CANVAS_HEAD;
pub(super) const FOOT: f32 = measure::CANVAS_STATE;
/// The space below the rows.
pub(super) const PAD: f32 = GRID / 2.;
const PORT_GAP: f32 = GRID;
/// The space for the label of a group.
pub(super) const LABEL: f32 = 20.;

pub(super) fn row_height(row: &BlockRow) -> f32 {
    match row {
        BlockRow::Text { .. } => 20.,
        BlockRow::Meter { .. } => 28.,
        BlockRow::Chart(_) => 44.,
    }
}

/// What stands on the canvas and can be selected.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) enum Item {
    Block(BlockId),
    /// A collapsed group.
    Group(GroupId),
}

impl From<BlockId> for Item {
    fn from(id: BlockId) -> Self {
        Self::Block(id)
    }
}

/// A connection point in its place on the canvas.
pub(super) struct Dot {
    /// The block that has it, which may be in a collapsed group.
    pub block: BlockId,
    pub port: Port,
    pub at: Place,
    pub connected: bool,
    /// A line can start here, unless its block has a reason why not now.
    pub starts: bool,
    pub start_disabled: bool,
}

pub(super) struct Node {
    pub id: Item,
    /// The blocks it stands for: itself, or those of the group.
    pub blocks: Vec<BlockId>,
    pub icon: &'static str,
    /// None for a kind that is not registered.
    pub color: Option<BlockColor>,
    pub area: Rect,
    pub visual: BlockVisual,
    /// Its name when it is small.
    pub overview: String,
    pub dots: Vec<Dot>,
    pub texts: OnceCell<Texts>,
}

impl Node {
    pub(super) fn part_at(&self, at: Place, zoom: f32) -> Option<BlockId> {
        if zoom < super::paint::OVERVIEW || !self.area.contains(at) {
            return None;
        }
        let rows = self.visual.footer();
        let height = measure::CANVAS_PART_ROW;
        let start = self.area.bottom() - height * rows.len() as f32;
        let index = ((at.y - start) / height).floor();
        (index >= 0.)
            .then(|| rows.get(index as usize)?.part)
            .flatten()
    }
}

/// One port of one block in this scene.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Tip {
    pub node: usize,
    pub dot: usize,
}

pub(super) struct Line {
    pub id: ConnectionId,
    pub start: Tip,
    pub end: Tip,
    /// It is to be removed: as a draft, or on its way.
    pub removal: Option<RemovalDraftId>,
    /// How it is drawn: its state, or that of its removal.
    pub drawn: ConnectionState,
    route: OnceCell<LaidRoute>,
}

#[derive(Clone)]
pub(super) struct LaidRoute {
    pub route: Route,
    pub bounds: Rect,
}

/// What is drawn around the blocks of a group that is not collapsed.
pub(super) struct Frame {
    pub id: GroupId,
    pub label: String,
    pub nodes: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Scene {
    pub nodes: Vec<Node>,
    pub lines: Vec<Line>,
    pub frames: Vec<Frame>,
    /// The lines within collapsed groups, which are not drawn, with the
    /// removal of each.
    pub inner: Vec<(ConnectionId, Option<RemovalDraftId>)>,
    index: HashMap<Item, usize>,
    /// Which node stands for a block.
    shown: HashMap<BlockId, usize>,
}

impl Scene {
    /// `previous` lends the shaped text of the blocks that did not change.
    pub(super) fn new(canvas: &Canvas, mut previous: Self) -> Self {
        let still = |_| Place::default();
        let laid: BTreeMap<_, _> = previous
            .lines
            .iter()
            .filter_map(|line| {
                let route = line.route.get()?.clone();
                let ends = [line.start, line.end].map(|tip| previous.end(tip, still));
                Some((line.id, (ends, previous.lane(line.start), route)))
            })
            .collect();
        let old_areas: Vec<_> = previous
            .nodes
            .iter()
            .map(|node| (node.id, node.area))
            .collect();
        let mut before: HashMap<_, _> = std::mem::take(&mut previous.nodes)
            .into_iter()
            .map(|node| (node.id, node))
            .collect();
        let mut scene = Self::default();
        let lines: Vec<_> = canvas
            .display_connections()
            .filter_map(|line| Some((canvas.connection_ends(line.id)?, line)))
            .collect();
        let mut peers = HashMap::<_, Vec<_>>::new();
        for ([start, end], _) in &lines {
            for (here, there) in [(start, end), (end, start)] {
                if let Some(position) = canvas.block_position(there.block) {
                    peers
                        .entry((here.block, here.port.as_str()))
                        .or_default()
                        .push(position);
                }
            }
        }
        let drawn: BTreeSet<_> = lines.iter().map(|(_, line)| line.id).collect();
        let others = canvas.visible_connections().map(|(id, _)| id);
        let others = others.filter(|id| !drawn.contains(id));
        let removal = |id| canvas.removal_of(id).map(|(removal, _)| removal);
        scene.inner = others.map(|id| (id, removal(id))).collect();
        for shown in canvas.display_nodes(Zoom::Normal) {
            let node = match shown {
                DisplayNode::Block { id, view, .. } => {
                    node(canvas, id, view, &peers, before.remove(&id.into()))
                }
                DisplayNode::Group { id, label } => {
                    // A line that leaves the group ends at its edge.
                    let ends: HashSet<_> = lines
                        .iter()
                        .flat_map(|(ends, line)| ends.iter().zip([&line.start, &line.end]))
                        .filter(|(_, shown)| **shown == DisplayEndpoint::Group(id))
                        .map(|(end, _)| (end.block, end.port.as_str()))
                        .collect();
                    group(canvas, id, label, &ends, before.remove(&Item::Group(id)))
                }
            };
            let Some(node) = node else {
                continue;
            };
            let index = scene.nodes.len();
            scene.index.insert(node.id, index);
            scene
                .shown
                .extend(node.blocks.iter().map(|&block| (block, index)));
            scene.nodes.push(node);
        }
        for (part, parent) in canvas.parts() {
            if let Some(&node) = scene.shown.get(&parent) {
                scene.shown.insert(part, node);
            }
        }
        for (id, label, collapsed) in canvas.groups() {
            let members = canvas.group_members(id);
            let nodes: Vec<_> = members
                .filter_map(|block| scene.shown.get(&block).copied())
                .collect();
            if !collapsed && !nodes.is_empty() {
                scene.frames.push(Frame {
                    id,
                    label: label.into(),
                    nodes,
                });
            }
        }
        let stable = scene
            .nodes
            .iter()
            .map(|node| (node.id, node.area))
            .eq(old_areas);
        let lines: Vec<_> = lines
            .into_iter()
            .filter_map(|([start, end], line)| Some((scene.tip(start)?, scene.tip(end)?, line)))
            .collect();
        let mut aligned = HashSet::new();
        for &(start, end, _) in &lines {
            scene.align_ports(start, end, &mut aligned);
        }
        for (start, end, line) in lines {
            for tip in [start, end] {
                scene.nodes[tip.node].dots[tip.dot].connected = true;
            }
            let removal = canvas.removal_of(line.id);
            let route = laid
                .get(&line.id)
                .filter(|(ends, lane, _)| {
                    stable
                        && *ends == [start, end].map(|tip| scene.end(tip, still))
                        && *lane == scene.lane(start)
                })
                .map(|(_, _, route)| route.clone());
            scene.lines.push(Line {
                id: line.id,
                start,
                end,
                route: route.map_or_default(OnceCell::from),
                removal: removal.map(|(id, _)| id),
                drawn: match removal {
                    Some((_, RemovalState::Draft)) => ConnectionState::Draft,
                    Some(_) => ConnectionState::Busy,
                    None => line.state.clone(),
                },
            });
        }
        scene
    }

    fn align_ports(&mut self, start: Tip, end: Tip, aligned: &mut HashSet<Tip>) {
        let a = self.dot(start);
        let b = self.dot(end);
        if !matches!(
            (a.port.side, b.port.side),
            (Side::Right, Side::Left) | (Side::Left, Side::Right)
        ) {
            return;
        }
        let first = &self.nodes[start.node].area;
        let second = &self.nodes[end.node].area;
        if first.y != second.y && (a.at.y - b.at.y).abs() >= GRID {
            return;
        }
        let clear = |tip: Tip, y: f32| {
            let node = &self.nodes[tip.node];
            let port = &node.dots[tip.dot];
            y >= node.area.y + GRID
                && y <= node.area.bottom() - GRID
                && (!aligned.contains(&tip) || port.at.y == y)
                && node.dots.iter().enumerate().all(|(index, other)| {
                    index == tip.dot
                        || other.port.side != port.port.side
                        || (other.at.y - y).abs() >= GRID
                })
        };
        let top = first.y.max(second.y);
        let rows = ((first.bottom().min(second.bottom()) - top) / GRID) as usize;
        let middle = (first.y == second.y).then_some(top + HEAD);
        let usual = [a.at.y.max(b.at.y), a.at.y.min(b.at.y)];
        let candidates = middle
            .into_iter()
            .chain(usual)
            .chain((1..rows).map(|row| top + row as f32 * GRID));
        if let Some(y) = candidates
            .into_iter()
            .find(|&y| clear(start, y) && clear(end, y))
        {
            for tip in [start, end] {
                self.nodes[tip.node].dots[tip.dot].at.y = y;
                aligned.insert(tip);
            }
        }
    }

    pub(super) fn node(&self, id: impl Into<Item>) -> Option<&Node> {
        self.index.get(&id.into()).map(|&index| &self.nodes[index])
    }

    /// The node that stands for a block: its own, or that of its group.
    pub(super) fn node_for(&self, block: BlockId) -> Option<&Node> {
        self.shown.get(&block).map(|&index| &self.nodes[index])
    }

    pub(super) fn tip(&self, endpoint: &Endpoint) -> Option<Tip> {
        let node = *self.shown.get(&endpoint.block)?;
        let dot = self.nodes[node]
            .dots
            .iter()
            .position(|dot| dot.block == endpoint.block && dot.port.name == endpoint.port)?;
        Some(Tip { node, dot })
    }

    pub(super) fn endpoint(&self, tip: Tip) -> Endpoint {
        let dot = self.dot(tip);
        Endpoint {
            block: dot.block,
            port: dot.port.name.into(),
        }
    }

    pub(super) fn dot(&self, tip: Tip) -> &Dot {
        &self.nodes[tip.node].dots[tip.dot]
    }

    /// The area of everything, or None on an empty canvas.
    pub(super) fn area(&self) -> Option<Rect> {
        let frames = self
            .frames
            .iter()
            .map(|frame| self.frame_area(frame, |_| Place::default()));
        self.nodes
            .iter()
            .map(|node| node.area)
            .chain(frames)
            .reduce(|all, area| all.joined(&area))
    }

    /// Around the blocks of a group, with room for its label above them.
    pub(super) fn frame_area(&self, frame: &Frame, moved: impl Fn(Item) -> Place) -> Rect {
        let nodes = frame.nodes.iter().map(|&index| &self.nodes[index]);
        let area = nodes
            .map(|node| node.area.moved(moved(node.id)))
            .reduce(|all, area| all.joined(&area))
            .unwrap_or_default()
            .grown(16.);
        Rect {
            y: area.y - LABEL,
            height: area.height + LABEL,
            ..area
        }
    }

    /// The end of a line at this port, on a block that is `moved` for now.
    pub(super) fn end(&self, tip: Tip, moved: impl Fn(Item) -> Place) -> End {
        let node = &self.nodes[tip.node];
        let dot = &node.dots[tip.dot];
        let by = moved(node.id);
        End {
            at: point(dot.at.x + by.x, dot.at.y + by.y),
            side: dot.port.side,
            block: node.area.moved(by),
        }
    }

    pub(super) fn route<'a>(
        &self,
        line: &'a Line,
        moving: &[(usize, Rect)],
        moved: impl Fn(Item) -> Place,
    ) -> Cow<'a, LaidRoute> {
        let layout = |route: Route| LaidRoute {
            bounds: route.bounds(),
            route,
        };
        let rested = line.route.get_or_init(|| {
            layout(
                self.route_around(line.start, line.end, self.lane(line.start), |_| {
                    Place::default()
                }),
            )
        });
        if moving.iter().any(|(node, area)| {
            *node == line.start.node || *node == line.end.node || area.meets(&rested.bounds)
        }) {
            return Cow::Owned(layout(self.route_around(
                line.start,
                line.end,
                self.lane(line.start),
                moved,
            )));
        }
        Cow::Borrowed(rested)
    }

    pub(super) fn route_around(
        &self,
        start: Tip,
        end: Tip,
        lane: f32,
        moved: impl Fn(Item) -> Place,
    ) -> Route {
        let blocks = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != start.node && *index != end.node)
            .map(|(_, node)| node.area.moved(moved(node.id)));
        super::routing::route(self.end(start, &moved), self.end(end, &moved), lane, blocks)
    }

    /// Lines from different ports of one block turn at different places.
    fn lane(&self, tip: Tip) -> f32 {
        let dots = &self.nodes[tip.node].dots;
        let side = dots[tip.dot].port.side;
        let same = |dot: &&Dot| dot.port.side == side;
        let before = dots[..tip.dot].iter().filter(same).count();
        let all = dots.iter().filter(same).count();
        (before as f32 - (all - 1) as f32 / 2.) * GRID
    }
}

pub(super) fn height(visual: &BlockVisual) -> f32 {
    let rows: f32 = visual.rows.iter().map(row_height).sum();
    HEAD + FOOT
        + if rows > 0. { rows + PAD } else { 0. }
        + measure::CANVAS_PART_ROW * visual.footer().len() as f32
}

/// A block that is on no canvas, for a picture of it.
pub(super) fn alone(kind: &BlockKind, visual: BlockVisual) -> Node {
    Node {
        id: BlockId(0).into(),
        blocks: Vec::new(),
        icon: kind.icon,
        color: Some(kind.color),
        area: Rect {
            x: 0.,
            y: 0.,
            width: WIDTH,
            height: height(&visual),
        },
        overview: visual.label.clone(),
        visual,
        dots: Vec::new(),
        texts: OnceCell::new(),
    }
}

fn node(
    canvas: &Canvas,
    id: BlockId,
    view: BlockView,
    peers: &HashMap<(BlockId, &str), Vec<BlockPosition>>,
    before: Option<Node>,
) -> Option<Node> {
    let position = canvas.block_position(id)?;
    // Asked before the ports: a provider that fails here loses them.
    let starting = starting(canvas, &[id]);
    let small = canvas.view(id, Zoom::Overview)?;
    let kind = canvas.kind(id);
    let mut icon = kind.map_or("icons/info.svg", |kind| kind.icon);
    let trouble = |label: String, tone, text: String| BlockVisual {
        label,
        state: Some(BlockState { tone, text }),
        ..Default::default()
    };
    let (visual, overview) = match (view, small) {
        (BlockView::Known(visual), BlockView::Known(small)) => (visual, small.label),
        (BlockView::Unknown { kind }, _) | (_, BlockView::Unknown { kind }) => (
            trouble(
                kind.clone(),
                Tone::Idle,
                "This version cannot show it.".into(),
            ),
            kind,
        ),
        (BlockView::Failed { kind, refusal }, _) | (_, BlockView::Failed { kind, refusal }) => {
            icon = "icons/triangle-alert.svg";
            (trouble(kind.clone(), Tone::Danger, refusal.reason), kind)
        }
    };
    let area = Rect {
        x: position.x,
        y: position.y,
        width: WIDTH,
        height: height(&visual),
    };
    let mut ports = canvas.ports(id).unwrap_or_default().to_vec();
    for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
        let mut connected = ports
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(index, port)| {
                let peers = peers.get(&(id, port.name)).filter(|_| port.side == side)?;
                let along = |at: &BlockPosition| match side {
                    Side::Left | Side::Right => at.y,
                    Side::Top | Side::Bottom => at.x,
                };
                let middle = peers.iter().map(along).sum::<f32>() / peers.len() as f32;
                Some((index, port, middle))
            })
            .collect::<Vec<_>>();
        let places: Vec<_> = connected.iter().map(|(index, _, _)| *index).collect();
        connected.sort_by(|(_, _, a), (_, _, b)| a.total_cmp(b));
        for (index, (_, port, _)) in places.into_iter().zip(connected) {
            ports[index] = port;
        }
    }
    let texts = before
        .filter(|before| before.visual == visual && before.overview == overview)
        .map_or_else(OnceCell::new, |before| before.texts);
    Some(Node {
        id: id.into(),
        blocks: vec![id],
        icon,
        color: kind.map(|kind| kind.color),
        area,
        dots: dots(
            &starting,
            ports.iter().map(|&port| (id, port)).collect(),
            area,
        ),
        visual,
        overview,
        texts,
    })
}

pub(super) fn count(blocks: usize) -> String {
    match blocks {
        1 => "1 block".into(),
        count => format!("{count} blocks"),
    }
}

/// A collapsed group, where the first of its blocks was. It has only the ports
/// of its blocks where one of these lines `ends`.
fn group(
    canvas: &Canvas,
    id: GroupId,
    label: &str,
    ends: &HashSet<(BlockId, &str)>,
    before: Option<Node>,
) -> Option<Node> {
    let blocks: Vec<_> = canvas.group_members(id).collect();
    let places = || blocks.iter().filter_map(|&id| canvas.block_position(id));
    let (x, y) = (
        places().map(|place| place.x).reduce(f32::min)?,
        places().map(|place| place.y).reduce(f32::min)?,
    );
    let starting = starting(canvas, &blocks);
    // What needs attention still shows, the worst first.
    let mut troubles: Vec<_> = blocks
        .iter()
        .filter_map(|&id| match canvas.view(id, Zoom::Normal)? {
            BlockView::Known(visual) => Some((visual.state?, visual.label)),
            BlockView::Failed { kind, refusal } => {
                let (tone, text) = (Tone::Danger, refusal.reason);
                Some((BlockState { tone, text }, kind))
            }
            BlockView::Unknown { .. } => None,
        })
        .filter(|(state, _)| matches!(state.tone, Tone::Busy | Tone::Warning | Tone::Danger))
        .collect();
    troubles.sort_by_key(|(state, _)| match state.tone {
        Tone::Danger => 0,
        Tone::Warning => 1,
        _ => 2,
    });
    let more = match troubles.len() {
        0 | 1 => String::new(),
        count => format!(", and {} more", count - 1),
    };
    let visual = BlockVisual {
        label: label.into(),
        detail: Some(count(blocks.len())),
        state: troubles.first().map(|(state, label)| BlockState {
            tone: state.tone,
            text: format!("{label}: {}{more}", state.text),
        }),
        ..Default::default()
    };
    let area = Rect {
        x,
        y,
        width: WIDTH,
        height: HEAD + if visual.state.is_some() { FOOT } else { 0. },
    };
    let ports = blocks
        .iter()
        .flat_map(|&id| {
            let ports = canvas.ports(id).unwrap_or_default();
            ports.iter().map(move |&port| (id, port))
        })
        .filter(|(id, port)| ends.contains(&(*id, port.name)))
        .collect();
    let texts = before
        .filter(|before| before.visual == visual)
        .map_or_else(OnceCell::new, |before| before.texts);
    Some(Node {
        id: Item::Group(id),
        blocks,
        icon: "icons/gallery-vertical-end.svg",
        color: None,
        area,
        dots: dots(&starting, ports, area),
        overview: visual.label.clone(),
        visual,
        texts,
    })
}

/// The ports of these blocks that a line can start at.
fn starting(canvas: &Canvas, blocks: &[BlockId]) -> HashMap<(BlockId, &'static str), bool> {
    let ports = blocks.iter().flat_map(|&id| {
        let ports = canvas.ports(id).unwrap_or_default();
        ports.iter().map(move |port| (id, port))
    });
    ports
        .filter(|(id, port)| matches!(canvas.starts_at(*id, port), Some(Ok(()))))
        .map(|(id, port)| {
            let disabled = canvas.action(id, Action::ConnectFrom).is_err();
            ((id, port.name), disabled)
        })
        .collect()
}

/// Ports start level with the name of their block, so that a line between
/// two blocks side by side runs straight. When there are too many for that,
/// they share the whole edge.
fn dots(
    starting: &HashMap<(BlockId, &'static str), bool>,
    ports: Vec<(BlockId, Port)>,
    area: Rect,
) -> Vec<Dot> {
    let on = |side| ports.iter().filter(move |(_, port)| port.side == side);
    [Side::Left, Side::Right, Side::Top, Side::Bottom]
        .into_iter()
        .flat_map(|side| {
            let count = on(side).count();
            on(side).enumerate().map(move |(index, &(block, port))| {
                let share = (index + 1) as f32 / (count + 1) as f32;
                let across = if count == 1 {
                    area.width / 2.
                } else {
                    (area.width * share / GRID).round() * GRID
                };
                let first = 2. * GRID;
                let down = if first + (count - 1) as f32 * PORT_GAP <= area.height - PAD {
                    first + index as f32 * PORT_GAP
                } else {
                    area.height * share
                };
                let at = match side {
                    Side::Left => point(area.x, area.y + down),
                    Side::Right => point(area.right(), area.y + down),
                    Side::Top => point(area.x + across, area.y),
                    Side::Bottom => point(area.x + across, area.bottom()),
                };
                Dot {
                    block,
                    port,
                    at,
                    connected: false,
                    starts: starting.contains_key(&(block, port.name)),
                    start_disabled: starting.get(&(block, port.name)).copied().unwrap_or(false),
                }
            })
        })
        .collect()
}
