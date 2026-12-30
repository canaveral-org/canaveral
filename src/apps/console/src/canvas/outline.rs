//! What a screen reader gets for the picture that is painted: an item for each
//! block, group and line, in its place. The canvas keeps the focus, and the
//! item with the mark of the keys is read as if it had it.

use std::collections::HashMap;

use gpui_kit::{
    div, point, px, AccessibleAction, App, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement, Role, Stateful, StatefulInteractiveElement, Styled, TestSupportExt as _,
    WeakEntity, Window,
};

use super::{
    geometry::{Place, Rect},
    scene::{count, Frame, Item, Line, Node},
    view::{CanvasView, Gesture},
    BlockRow, BlockView, ConnectionId, ConnectionState, Zoom,
};

/// Adds to each name that is there more than once which one of them it is.
pub(super) fn told_apart(mut names: Vec<String>) -> Vec<String> {
    let mut all: HashMap<String, usize> = HashMap::new();
    for name in &names {
        *all.entry(name.clone()).or_default() += 1;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    for name in &mut names {
        let of = all[name.as_str()];
        if of > 1 {
            let number = seen.entry(name.clone()).or_default();
            *number += 1;
            *name = format!("{name} ({number} of {of} with this name)");
        }
    }
    names
}

/// An item, which tests can find by its id.
trait ItemElement: StatefulInteractiveElement + ParentElement + Styled + IntoElement {}

impl<E: StatefulInteractiveElement + ParentElement + Styled + IntoElement> ItemElement for E {}

/// How each block and group is called, in every item that names it.
struct Names {
    /// For the nodes of the scene, in their order.
    nodes: Vec<String>,
    /// For the groups that are not collapsed.
    frames: Vec<String>,
}

/// A line that runs straight is an item with a size as well.
const LEAST: f32 = 8.;

/// The items of one level, with their place among each other.
struct Level {
    /// Where the element that holds them is in the viewport.
    origin: Place,
    level: usize,
    size: usize,
}

impl CanvasView {
    /// Only made for a screen reader. Nobody else pays for it in each frame.
    pub(super) fn outline(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !window.is_a11y_active() || self.scene.nodes.is_empty() {
            return None;
        }
        let nodes = &self.scene.nodes;
        let names = self.names();
        let framed = |index: &usize| {
            let mut frames = self.scene.frames.iter();
            frames.any(|frame| frame.nodes.contains(index))
        };
        let single: Vec<_> = (0..nodes.len()).filter(|index| !framed(index)).collect();
        let top = Level {
            origin: Place::default(),
            level: 1,
            size: self.scene.frames.len() + single.len(),
        };
        let frames = self.scene.frames.iter().enumerate();
        let frames = frames.map(|(index, frame)| self.frame_item((index, frame), &names, &top, cx));
        let position = self.scene.frames.len() + 1;
        let single = single
            .iter()
            .enumerate()
            .map(|(place, &index)| self.node_item(index, &names, &top, position + place, cx));
        let blocks = tree("blocks", "Blocks").children(frames).children(single);

        let lines = &self.scene.lines;
        let words = lines.iter().map(|line| self.line_words(line, &names));
        let words = told_apart(words.collect());
        let top = Level {
            size: lines.len(),
            ..top
        };
        let items = lines.iter().zip(&words).enumerate();
        let items = items.map(|(place, (line, name))| {
            let end = |tip| self.scene.end(tip, |id| self.moved(id)).at;
            let marked = self.selected_line == Some(line.id);
            let id = line.id;
            let item = self.item(
                ("line", id.number()),
                name,
                Rect::between(end(line.start), end(line.end)),
                &top,
                place + 1,
            );
            let item = item.aria_selected(marked);
            let item = with_actions(item, cx.weak_entity(), move |view, cx| {
                view.select_line(id, cx);
            });
            if marked {
                item.aria_active_descendant()
            } else {
                item
            }
        });
        let lines = (!lines.is_empty()).then(|| tree("lines", "Lines").children(items));
        let parts: Vec<_> = self
            .canvas
            .parts()
            .filter_map(|(part, parent)| {
                let area = self.scene.node_for(parent)?.area;
                let BlockView::Known(visual) = self.canvas.view(part, Zoom::Normal)? else {
                    return None;
                };
                let state = visual.state.map(|state| state.text);
                let words = [Some(visual.label), visual.detail, state]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(", ");
                let details = visual
                    .rows
                    .iter()
                    .filter_map(|row| match row {
                        BlockRow::Text { name, value } | BlockRow::Meter { name, value, .. } => {
                            Some(format!("{name}: {value}. "))
                        }
                        BlockRow::Chart(_) => None,
                    })
                    .collect::<String>();
                Some((part, area, words, details))
            })
            .collect();
        let top = Level {
            size: parts.len(),
            ..top
        };
        let parts = (!parts.is_empty()).then(|| {
            tree("canvas-parts", "Parts").children(parts.into_iter().enumerate().map(
                |(position, (part, area, words, details))| {
                    let marked = self.selected_part == Some(part);
                    let item = self
                        .item(("part", part.0), &words, area, &top, position + 1)
                        .aria_description(details)
                        .aria_selected(marked);
                    let item = with_actions(item, cx.weak_entity(), move |view, cx| {
                        view.select(Some(part), cx);
                    });
                    if marked {
                        item.aria_active_descendant()
                    } else {
                        item
                    }
                },
            ))
        });
        Some(
            div()
                .absolute()
                .size_full()
                .child(blocks)
                .children(lines)
                .children(parts),
        )
    }

    fn names(&self) -> Names {
        let nodes = self.scene.nodes.iter().map(|node| &node.visual.label);
        let frames = self.scene.frames.iter().map(|frame| &frame.label);
        let mut nodes = told_apart(nodes.chain(frames).cloned().collect());
        let frames = nodes.split_off(self.scene.nodes.len());
        Names { nodes, frames }
    }

    /// All that the picture of a block says at a glance.
    fn glance(node: &Node, name: &str) -> String {
        let visual = &node.visual;
        let state = visual.state.as_ref().map(|state| state.text.as_str());
        let change = visual.change().map(|change| change.label.as_str());
        let parts = [
            Some(name),
            visual.detail.as_deref(),
            visual.detail_tail(),
            change,
            state,
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
    }

    /// What its picture says on a closer look: its rows and its lines.
    fn details(&self, index: usize, names: &Names) -> String {
        let visual = &self.scene.nodes[index].visual;
        let rows = visual.rows.iter().filter_map(|row| match row {
            BlockRow::Text { name, value } | BlockRow::Meter { name, value, .. } => {
                Some(format!("{name}: {value}. "))
            }
            // Its values have no unit here to say them with.
            BlockRow::Chart(_) => None,
        });
        let footer = visual.footer().iter().map(|row| {
            if row.value.is_empty() {
                format!("{}. ", row.label)
            } else {
                format!("{}: {}. ", row.label, row.value)
            }
        });
        let notes = visual
            .decoration
            .iter()
            .flat_map(|part| &part.notes)
            .map(|note| format!("{note}. "));
        rows.chain(footer)
            .chain(notes)
            .chain([self.connected_to(index, names)])
            .collect()
    }

    fn connected_to(&self, index: usize, names: &Names) -> String {
        let lines = self.scene.lines.iter();
        let ends = lines.map(|line| (line.start.node, line.end.node));
        let others = ends.filter_map(|(start, end)| {
            let other = match (start == index, end == index) {
                (true, _) => end,
                (_, true) => start,
                _ => return None,
            };
            Some(names.nodes[other].as_str())
        });
        let others: Vec<_> = others.collect();
        if others.is_empty() {
            "Not connected".into()
        } else {
            format!("Connected to {}", others.join(", "))
        }
    }

    fn line_words(&self, line: &Line, names: &Names) -> String {
        let state = match (&line.drawn, line.removal) {
            (ConnectionState::Draft, None) => ", draft",
            (ConnectionState::Draft, Some(_)) => ", to be removed",
            (ConnectionState::Busy, None) => ", being changed",
            (ConnectionState::Busy, Some(_)) => ", being removed",
            _ => "",
        };
        let [start, end] = [line.start, line.end].map(|tip| &names.nodes[tip.node]);
        format!("Line from {start} to {end}{state}")
    }

    fn item(
        &self,
        id: (&'static str, u64),
        name: &str,
        area: Rect,
        within: &Level,
        position: usize,
    ) -> impl ItemElement + use<> {
        let place = self.camera.project(area);
        let (wide, high) = (place.width.max(LEAST), place.height.max(LEAST));
        let place = Rect {
            x: place.x - (wide - place.width) / 2.,
            y: place.y - (high - place.height) / 2.,
            width: wide,
            height: high,
        };
        div()
            .id(id)
            .test_support()
            .role(Role::TreeItem)
            .aria_label(name.to_owned())
            .aria_level(within.level)
            .aria_position_in_set(position)
            .aria_size_of_set(within.size)
            .absolute()
            .left(px(place.x - within.origin.x))
            .top(px(place.y - within.origin.y))
            .w(px(place.width))
            .h(px(place.height))
    }

    fn node_item(
        &self,
        index: usize,
        names: &Names,
        within: &Level,
        position: usize,
        cx: &Context<Self>,
    ) -> impl ItemElement + use<> {
        let node = &self.scene.nodes[index];
        let name = Self::glance(node, &names.nodes[index]);
        let area = node.area.moved(self.moved(node.id));
        let id = match node.id {
            Item::Block(id) => ("block", id.0),
            Item::Group(id) => ("group", id.0),
        };
        let item = self
            .item(id, &name, area, within, position)
            .aria_description(self.details(index, names))
            .aria_selected(self.selection.contains(&node.id));
        let id = node.id;
        let item = with_actions(item, cx.weak_entity(), move |view, cx| {
            view.select_item(Some(id), cx);
        });
        let item = match id {
            Item::Group(group) => {
                let view = cx.weak_entity();
                item.aria_expanded(false).on_a11y_action(
                    AccessibleAction::Expand,
                    move |_, window, cx| {
                        act(&view, window, cx, |view, _, cx| {
                            view.fold(group, false, cx);
                        });
                    },
                )
            }
            Item::Block(_) => item,
        };
        if self.selected_line.is_none() && self.selected_part.is_none() && self.current == Some(id)
        {
            item.aria_active_descendant()
        } else {
            item
        }
    }

    /// A group that is not collapsed, around its blocks.
    fn frame_item(
        &self,
        (place, frame): (usize, &Frame),
        names: &Names,
        within: &Level,
        cx: &Context<Self>,
    ) -> impl ItemElement + use<> {
        let area = self.scene.frame_area(frame, |id| self.moved(id));
        let origin = self.camera.project(area);
        let inner = Level {
            origin: point(origin.x, origin.y),
            level: within.level + 1,
            size: frame.nodes.len(),
        };
        let nodes = frame.nodes.iter().enumerate();
        let nodes =
            nodes.map(|(place, &index)| self.node_item(index, names, &inner, place + 1, cx));
        let name = format!("{}, {}", names.frames[place], count(frame.nodes.len()));
        let (group, view) = (frame.id, cx.weak_entity());
        self.item(("group", group.0), &name, area, within, place + 1)
            .aria_expanded(true)
            .on_a11y_action(AccessibleAction::Collapse, move |_, window, cx| {
                act(&view, window, cx, |view, _, cx| view.fold(group, true, cx));
            })
            .children(nodes)
    }

    /// Does what a screen reader asks for, the way a press does it: an open
    /// menu only closes. While a line is drawn or something is dragged,
    /// nothing happens.
    pub(super) fn answer_reader(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        what: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
            window.focus(&self.focus, cx);
        } else if matches!(self.gesture, Gesture::Idle) {
            window.focus(&self.focus, cx);
            self.search = None;
            self.notice = None;
            cx.notify();
            what(self, window, cx);
        }
    }

    /// Selects a line and shows it.
    pub(super) fn select_line(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        let area = if let Some(line) = self.scene.lines.iter().find(|line| line.id == id) {
            let area = Rect::between(self.scene.dot(line.start).at, self.scene.dot(line.end).at);
            self.say("");
            area
        } else {
            let Some([start, end]) = self.canvas.connection_ends(id) else {
                return;
            };
            let [from, to] =
                [start, end].map(|end| match self.canvas.view(end.block, Zoom::Normal) {
                    Some(BlockView::Known(visual)) => visual.label,
                    _ => end.port.clone(),
                });
            let Some(node) = self
                .selected_part
                .and_then(|part| self.scene.node_for(part))
            else {
                return;
            };
            let area = node.area;
            self.say(format!("Line from {from} to {to}"));
            area
        };
        self.selected_line = Some(id);
        self.reveal_area(area, cx);
        cx.emit(super::CanvasEvent::Selected);
        cx.notify();
    }
}

#[cfg(test)]
impl CanvasView {
    /// What a screen reader reads out for the item with the mark.
    pub fn read_out(&self) -> String {
        let line = self.selected_line;
        let line = line.and_then(|id| self.scene.lines.iter().find(|line| line.id == id));
        let nodes = &self.scene.nodes;
        let current = nodes.iter().position(|node| self.current == Some(node.id));
        let names = self.names();
        match (line, current) {
            (Some(line), _) => self.line_words(line, &names),
            (None, Some(index)) => {
                let glance = Self::glance(&nodes[index], &names.nodes[index]);
                format!("{glance}. {}", self.details(index, &names))
            }
            (None, None) => String::new(),
        }
    }
}

fn tree(id: &'static str, name: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Tree)
        .aria_label(name)
        .absolute()
        .size_full()
}

fn act(
    view: &WeakEntity<CanvasView>,
    window: &mut Window,
    cx: &mut App,
    what: impl FnOnce(&mut CanvasView, &mut Window, &mut Context<CanvasView>),
) {
    let _ = view.update(cx, |view, cx| view.answer_reader(window, cx, what));
}

/// Selecting it, and opening its menu.
fn with_actions<E: StatefulInteractiveElement>(
    item: E,
    view: WeakEntity<CanvasView>,
    select: impl Fn(&mut CanvasView, &mut Context<CanvasView>) + Clone + 'static,
) -> E {
    let (for_menu, select_first) = (view.clone(), select.clone());
    item.on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
        act(&view, window, cx, |view, _, cx| select(view, cx));
    })
    .on_a11y_action(AccessibleAction::ShowContextMenu, move |_, window, cx| {
        act(&for_menu, window, cx, |view, window, cx| {
            select_first(view, cx);
            view.open_menu_with_keys(window, cx);
        });
    })
}
