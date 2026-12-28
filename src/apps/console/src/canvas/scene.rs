//! What the view draws: the blocks and lines that may be seen, laid out. It is
//! made again when the graph or an answer changes, not for each frame, so
//! moving around never asks a provider anything.

use std::{cell::OnceCell, collections::HashMap};

use gpui_kit::point;

use super::{
    geometry::{End, Place, Rect, Route, GRID},
    paint::Texts,
    BlockColor, BlockId, BlockKind, BlockRow, BlockState, BlockView, BlockVisual, Canvas,
    ConnectionId, ConnectionState, DisplayEndpoint, DisplayNode, Endpoint, Port, RemovalDraftId,
    RemovalState, Side, Tone, Zoom,
};

/// The measures of a block, in canvas units.
pub(super) const WIDTH: f32 = 240.;
pub(super) const HEAD: f32 = 56.;
pub(super) const FOOT: f32 = 30.;
/// The space below the rows.
pub(super) const PAD: f32 = 10.;
const PORT_GAP: f32 = 24.;

pub(super) fn row_height(row: &BlockRow) -> f32 {
    match row {
        BlockRow::Text { .. } => 20.,
        BlockRow::Meter { .. } => 28.,
        BlockRow::Chart(_) => 44.,
    }
}

/// A connection point in its place on the canvas.
pub(super) struct Dot {
    pub port: Port,
    pub at: Place,
    pub connected: bool,
}

pub(super) struct Node {
    pub id: BlockId,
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
}

#[derive(Default)]
pub(super) struct Scene {
    pub nodes: Vec<Node>,
    pub lines: Vec<Line>,
    index: HashMap<BlockId, usize>,
}

impl Scene {
    /// `previous` lends the shaped text of the blocks that did not change.
    pub fn new(canvas: &Canvas, previous: Self) -> Self {
        let mut before: HashMap<_, _> = previous
            .nodes
            .into_iter()
            .map(|node| (node.id, node))
            .collect();
        let mut scene = Self::default();
        for shown in canvas.display_nodes(Zoom::Normal) {
            let DisplayNode::Block { id, view, .. } = shown else {
                continue;
            };
            let Some(node) = node(canvas, id, view, before.remove(&id)) else {
                continue;
            };
            scene.index.insert(id, scene.nodes.len());
            scene.nodes.push(node);
        }
        for line in canvas.display_connections() {
            let (DisplayEndpoint::Port(start), DisplayEndpoint::Port(end)) = (line.start, line.end)
            else {
                continue;
            };
            let (Some(start), Some(end)) = (scene.tip(start), scene.tip(end)) else {
                continue;
            };
            for tip in [start, end] {
                scene.nodes[tip.node].dots[tip.dot].connected = true;
            }
            let removal = canvas.removal_of(line.id);
            scene.lines.push(Line {
                id: line.id,
                start,
                end,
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

    pub fn node(&self, id: BlockId) -> Option<&Node> {
        self.index.get(&id).map(|&index| &self.nodes[index])
    }

    pub fn tip(&self, endpoint: &Endpoint) -> Option<Tip> {
        let node = *self.index.get(&endpoint.block)?;
        let dot = self.nodes[node]
            .dots
            .iter()
            .position(|dot| dot.port.name == endpoint.port)?;
        Some(Tip { node, dot })
    }

    pub fn endpoint(&self, tip: Tip) -> Endpoint {
        let node = &self.nodes[tip.node];
        Endpoint {
            block: node.id,
            port: node.dots[tip.dot].port.name.into(),
        }
    }

    pub fn dot(&self, tip: Tip) -> &Dot {
        &self.nodes[tip.node].dots[tip.dot]
    }

    /// The area of everything, or None on an empty canvas.
    pub fn area(&self) -> Option<Rect> {
        self.nodes
            .iter()
            .map(|node| node.area)
            .reduce(|all, area| all.joined(&area))
    }

    /// The end of a line at this port, on a block that is `moved` for now.
    pub fn end(&self, tip: Tip, moved: impl Fn(BlockId) -> Place) -> End {
        let node = &self.nodes[tip.node];
        let dot = &node.dots[tip.dot];
        let by = moved(node.id);
        End {
            at: point(dot.at.x + by.x, dot.at.y + by.y),
            side: dot.port.side,
            block: node.area.moved(by),
        }
    }

    pub fn route(&self, line: &Line, moved: impl Fn(BlockId) -> Place) -> Route {
        Route::new(
            self.end(line.start, &moved),
            self.end(line.end, &moved),
            self.lane(line.start),
        )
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

fn height(visual: &BlockVisual) -> f32 {
    let rows: f32 = visual.rows.iter().map(row_height).sum();
    HEAD + if rows > 0. { rows + PAD } else { 0. } + if visual.state.is_some() { FOOT } else { 0. }
}

/// A block that is on no canvas, for a picture of it.
pub(super) fn alone(kind: &BlockKind, visual: BlockVisual) -> Node {
    Node {
        id: BlockId(0),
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

fn node(canvas: &Canvas, id: BlockId, view: BlockView, before: Option<Node>) -> Option<Node> {
    let position = canvas.block_position(id)?;
    // Asked before the ports: a provider that fails here loses them.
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
    let ports = canvas.ports(id).unwrap_or_default();
    let texts = before
        .filter(|before| before.visual == visual && before.overview == overview)
        .map_or_else(OnceCell::new, |before| before.texts);
    Some(Node {
        id,
        icon,
        color: kind.map(|kind| kind.color),
        area,
        dots: dots(ports, area),
        visual,
        overview,
        texts,
    })
}

/// Ports start level with the name of their block, so that a line between
/// two blocks side by side runs straight. When there are too many for that,
/// they share the whole edge.
fn dots(ports: &[Port], area: Rect) -> Vec<Dot> {
    let on = |side| ports.iter().filter(move |port| port.side == side);
    [Side::Left, Side::Right, Side::Top, Side::Bottom]
        .into_iter()
        .flat_map(|side| {
            let count = on(side).count();
            on(side).enumerate().map(move |(index, &port)| {
                let share = (index + 1) as f32 / (count + 1) as f32;
                let first = HEAD / 2.;
                let down = if first + (count - 1) as f32 * PORT_GAP <= area.height - PAD {
                    first + index as f32 * PORT_GAP
                } else {
                    area.height * share
                };
                let at = match side {
                    Side::Left => point(area.x, area.y + down),
                    Side::Right => point(area.right(), area.y + down),
                    Side::Top => point(area.x + area.width * share, area.y),
                    Side::Bottom => point(area.x + area.width * share, area.bottom()),
                };
                Dot {
                    port,
                    at,
                    connected: false,
                }
            })
        })
        .collect()
}
